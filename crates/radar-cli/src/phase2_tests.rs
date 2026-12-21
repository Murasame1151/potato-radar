use crate::{
    capture::{self, Capture},
    feed::{LiveFeed, Plans},
    import,
};
use radar_core::{
    arena::{self, Arena},
    battle,
    cache::PlayerCache,
    expected,
    fetch::{Options, RawPlayer, Status},
    game::Region,
    history,
    live::{self, replay},
    log_pack,
    plan_a::{seat, Mode},
    research, seal,
    ships::Catalog,
};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Instant,
};

fn samples() -> Vec<PathBuf> {
    let list = std::env::var_os("RADAR_VERIFY_REPLAYS").expect("supply a list of isolated recordings");
    let files: Vec<_> = fs::read_to_string(list)
        .unwrap()
        .lines()
        .filter(|x| !x.is_empty())
        .map(PathBuf::from)
        .collect();
    assert!(!files.is_empty());
    files
}

fn work(label: &str) -> PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap();
    let out = root.join("target/verify2").join(format!(
        "{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
    ));
    assert!(radar_core::own::under(root, &out));
    fs::create_dir_all(out.parent().unwrap()).unwrap();
    fs::create_dir(&out).unwrap();
    out
}

fn count(v: &Value) -> usize {
    v.as_array().map_or(0, Vec::len)
}

fn bytes(v: &Value) -> usize {
    // Independent PRLOG1 compression of one field. Cross-field references and gzip dictionaries don't add linearly.
    log_pack::pack(&serde_json::to_vec(v).unwrap()).unwrap().len()
}

// A high entropy input, not an estimate of the natural event distribution.
// Use an actual sealed-ready log so the input revisions, battle and final labels
// must survive a size fallback. The perturbed copy is only used in memory.
fn pressure(log: &[u8]) {
    let mut x = 167u32;
    let mut next = || {
        x = x.wrapping_mul(1664525).wrapping_add(1013904223);
        (x as f32 / u32::MAX as f32) as f64
    };
    let mut motion = Vec::with_capacity(40_000);
    for i in 1..=40_000 {
        motion.push(json!([
            i / 40,
            i * 25,
            i,
            1 + i % 24,
            next() * 15000.,
            next() * 30000.,
            i % 16,
            next() * 45.,
            35. + next() * 10.
        ]));
    }
    let mut trace = json!({"ship_state":{"health":[[1001,1001000,40001,1,0,0]]},"combat_events":{"deaths":[[1001,1001000,40002,2,1,7,50]]}});
    trace["ship_state"]["motion"] = Value::Array(motion);
    let pivot = log.iter().position(|b| *b == b'\n').unwrap();
    let mut head: Value = serde_json::from_slice(&log[..pivot]).unwrap();
    let obs = research::encode_observations(trace.clone()).unwrap();
    let obs_bytes = obs.len();
    head["research"]["observations"] = obs.into();
    // This synthetic channel starts intact even if the carrier previously sampled motion.
    head["research"]["quality"]["channels"]["motion"] = json!({"supported":true,"truncated":false,"errors":0});
    let mut synthetic = serde_json::to_vec(&head).unwrap();
    synthetic.extend_from_slice(&log[pivot..]);
    let pack = log_pack::pack(&synthetic).unwrap();
    let original = seal::seal(&pack).unwrap().as_bytes().len();
    assert!(original > 1 << 20);
    let reduced = research::reduce_for_upload(&pack).unwrap();
    assert!(seal::closed(&reduced));
    let after = radar_core::upload::seal_for_upload(&pack).unwrap().as_bytes().len();
    assert!(after <= 1 << 20);
    let before = log_pack::unpack(&pack).unwrap();
    log_pack::same(&synthetic, &before).unwrap();
    let back = log_pack::unpack(&reduced).unwrap();
    let body = |v: &[u8]| v.iter().position(|b| *b == b'\n').unwrap();
    assert!(before[body(&before)..] == back[body(&back)..]);
    let a = research::read(&before).unwrap();
    let b = research::read(&back).unwrap();
    for key in ["battle_meta", "roster", "inputs", "results", "interactions", "combat_events"] {
        assert!(a[key] == b[key], "reduced {key} changed");
    }
    assert_eq!(b["quality"]["channels"]["motion"]["reason"], "upload_bytes");
    assert_eq!(count(&a["ship_state"]["motion"]), 40000);
    assert_eq!(count(&b["ship_state"]["motion"]), 0);
    assert_eq!(b["ship_state"]["health"][0][4], 0);
    // Apply a second, independent pressure to cross the 4 MiB uncompressed observation limit.
    for row in trace["ship_state"]["motion"].as_array_mut().unwrap() {
        for i in [4, 5, 7, 8] {
            row[i] = json!(next() * 1e-120);
        }
    }
    let mut quality = json!({});
    let _ = research::encode_trace(trace, &mut quality).unwrap();
    assert_eq!(quality["channels"]["motion"]["reason"], "observation_bytes");
    eprintln!("PRESSURE obs_bytes={obs_bytes} sealed={original} reduced_sealed={after}");
}

fn pack_sizes(log: &[u8]) -> Value {
    let started = Instant::now();
    let packed = log_pack::pack(log).unwrap();
    let pack_us = started.elapsed().as_micros();
    let unpacked = log_pack::unpack(&packed).unwrap();
    log_pack::same(log, &unpacked).unwrap();
    assert!(seal::closed(&packed));
    let sealed = seal::seal(&packed).unwrap();
    let r = research::read(&unpacked).expect("no research section");
    let head: Value = serde_json::from_slice(&log_pack::head(packed.as_slice()).unwrap()).unwrap();
    let obs = head["research"]["observations"].as_str().expect("no observations");
    let raw: Value = serde_json::from_str(obs).unwrap();
    let mut groups = json!({});
    for k in ["battle_meta", "roster", "quality", "model_events", "results", "interactions"] {
        groups[k] = json!(bytes(&r[k]));
    }
    groups["inputs"] = json!(bytes(&head["research"]["inputs"]));
    let mut rows = 0;
    for section in ["ship_state", "combat_events"] {
        for (name, v) in raw[section].as_object().unwrap() {
            groups[name] = json!(bytes(v));
            rows += count(v);
        }
    }
    let breakdowns = list(&r["inputs"][0]["stats"])
        .iter()
        .filter(|row| row[1]["nation_counts"].is_object() && row[1]["experience_counts"].is_array())
        .count();
    let damage_max = r["results"]["players"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["damage"].as_u64())
        .max();
    let cuts: Vec<_> = r["quality"]["channels"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(k, v)| (v["truncated"] == true).then_some((k, &v["reason"], &v["truncated_at_sec"])))
        .collect();
    json!({"pack":packed.len(),"sealed":sealed.as_bytes().len(),"pack_us":pack_us,
        "rows":rows,"positions":count(&r["ship_state"]["positions"]),"damage_events":count(&r["combat_events"]["damage"]),
        "inputs":count(&r["inputs"]),"input_bytes":head["research"]["inputs"].to_string().len(),"obs_bytes":obs.len(),"breakdowns":breakdowns,
        "gap":r["quality"]["input_gap"],"prediction_gap":r["quality"]["prediction_gap"],"last":r["inputs"].as_array().unwrap().last().unwrap()["before_frame"],
        "truncated":r["quality"]["truncated"],"cuts":cuts,"inputs_truncated":r["quality"]["inputs_truncated"],
        "result":r["quality"]["result_source"],"checks":r["quality"]["interaction_check"],
        "duration":r["results"]["duration_sec"],"damage_max":damage_max,"pairs":count(&r["interactions"]),
        "groups":groups,"errors":r["quality"]["decode_errors"]})
}

// Rebuilding from identical raw players can still perturb floating-point sums.
// Replay the read-side deltas and compare against all 49 snapshots, not only the last one.
fn stationary(arena: &Arena, region: Region, players: &[RawPlayer], catalog: &Catalog, expected: &expected::ExpectedMap) -> Value {
    let mut capture = Capture::new(arena, region, "import", Some(Mode::Full), false, catalog, expected);
    let stats = capture::history(players, arena, catalog);
    let mut want = Vec::new();
    for rev in 0..49 {
        let view = battle::build(arena, region, players.to_vec(), catalog, expected);
        let seats = serde_json::to_string(&seat::plan_view(&view, &seat::Session::default())).unwrap();
        capture.snapshot(&seats, stats.clone(), None, Some(rev as i64), rev, "full");
        let plan: Value = serde_json::from_str(&seats).unwrap();
        want.push(
            list(&plan["players"])
                .iter()
                .map(|p| json!([p["score"], p["ship_stats"]]))
                .collect::<Vec<_>>(),
        );
    }
    let input_bytes = capture.data["inputs"].to_string().len();
    let log = serde_json::to_vec(&json!({"research":capture.data})).unwrap();
    let read = research::read(&log_pack::unpack(&log_pack::pack(&log).unwrap()).unwrap()).unwrap();
    let want: Vec<Vec<Value>> = serde_json::from_slice(&serde_json::to_vec(&want).unwrap()).unwrap();
    let mut restored = vec![Value::Null; players.len()];
    let mut changed = 0;
    for rev in list(&read["inputs"]) {
        for pair in list(&rev["seats"]) {
            let p = &pair[1];
            restored[pair[0].as_u64().unwrap() as usize] = json!([p["score"], p["ship_stats"]]);
        }
        let frame = rev["before_frame"].as_u64().unwrap() as usize;
        assert!(restored == want[frame], "score or ship_stats lost at revision {frame}");
        changed += restored.iter().zip(&want[0]).filter(|(x, y)| x != y).count();
    }
    json!({"raw":input_bytes,"compressed":bytes(&capture.data["inputs"]),"changed":changed,"count":count(&read["inputs"]),"gap":read["quality"]["prediction_gap"]})
}

// Real cached counts; only the availability schedule is artificial. Never send or write this variant.
fn phased(
    log: &[u8],
    arena: &Arena,
    region: Region,
    players: &[RawPlayer],
    catalog: &Catalog,
    expected: &expected::ExpectedMap,
    staged: bool,
) -> Vec<u8> {
    let pivot = log.iter().position(|b| *b == b'\n').unwrap();
    let mut head: Value = serde_json::from_slice(&log[..pivot]).unwrap();
    let mut capture = Capture::new(arena, region, "import", Some(Mode::Full), false, catalog, expected);
    let mut partial: Vec<_> = players.iter().map(|p| RawPlayer::new(&p.name)).collect();
    let mut seats = String::new();
    for rev in 0..=48 {
        if rev > 0 {
            let i = (rev - 1) % 24;
            partial[i] = players[i].clone();
            if rev <= 24 {
                partial[i].deep = None;
                partial[i].clan = None;
            }
        }
        // 'staged' uses extras without rescoring and then the last full revision.
        // The other case rebuilds all seats on every update to stress the delta budget.
        let predicts = staged && (rev <= 24 || rev == 48);
        if !staged || predicts {
            let view = battle::build(arena, region, partial.clone(), catalog, expected);
            seats = serde_json::to_string(&seat::plan_view(&view, &seat::Session::default())).unwrap();
        }
        capture.snapshot(
            &seats,
            capture::history(&partial, arena, catalog),
            None,
            Some(rev as i64),
            rev,
            if predicts { "full" } else { "stats_only" },
        );
    }
    assert!(capture.data["inputs"][0]["stats"][0][1]["deep_applied"].is_null());
    if staged {
        assert!(list(&capture.data["inputs"])
            .iter()
            .filter(|row| row["before_frame"].as_u64().unwrap() < 25)
            .flat_map(|row| list(&row["stats"]))
            .all(|entry| entry[1]["deep_applied"].is_null()));
    }
    head["research"]["inputs"] = capture.data["inputs"].take();
    for key in ["inputs_truncated", "input_gap", "prediction_gap"] {
        head["research"]["quality"][key] = capture.data["quality"][key].take();
    }
    let mut altered = serde_json::to_vec(&head).unwrap();
    altered.extend_from_slice(&log[pivot..]);
    altered
}

#[test]
#[ignore = "requires a replay list and an isolated copy of players.json and expected.json"]
fn phase2_capacity() {
    measure(Scenario::Size);
}

#[test]
#[ignore = "requires one complete 24-player log to carry synthetic observations"]
fn phase2_pressure() {
    measure(Scenario::Pressure);
}

#[test]
#[ignore = "requires a long full-roster replay and an isolated copy of players.json, expected.json and clans.json"]
fn phase2_late_inputs() {
    measure(Scenario::Late);
}

enum Scenario {
    Size,
    Pressure,
    Late,
}

fn measure(scenario: Scenario) {
    let root = PathBuf::from(std::env::var_os("RADAR_VERIFY_DATA").expect("supply an isolated cache"));
    let data = work("capacity");
    let cache = PlayerCache::load(Some(root.join("players.json")));
    let models = crate::models_dir(&radar_core::data::dir());
    let expected_file = data.join("expected.json");
    fs::copy(root.join("expected.json"), &expected_file).unwrap();
    let expected = expected::cached(&expected_file).unwrap();
    let mut full = 0;
    for (index, file) in samples().into_iter().enumerate() {
        let id = radar_core::recent::store::replay_id(file.file_name().unwrap().to_str().unwrap())
            .unwrap()
            .to_owned();
        assert!(history::is_id(&id));
        let (header, stream) = replay::read(&file).unwrap();
        let Some(results) = replay::results(&stream) else {
            eprintln!("ABSENT {index}");
            continue;
        };
        let arena = arena::parse_arena_bytes(&serde_json::to_vec(&header).unwrap()).unwrap();
        assert!(arena.recorded());
        let region = import::replay_region(&file, Region::Asia, arena.lesta(), &id);
        let opts = Options {
            mode: Mode::Full,
            ..Options::default()
        };
        let names: Vec<_> = arena.vehicles.iter().map(|v| v.name.clone()).collect();
        let mut plan = cache.plan(region, &names, opts, u64::MAX);
        let defs = live::Defs::load(&models.join("defs"), arena.client_version_from_xml.as_ref().unwrap()).unwrap();
        let ids = replay::accounts(defs, &stream);
        for p in &mut plan.players {
            if let Some(id) = p.account_id.as_ref() {
                if id.parse::<i64>().ok() != ids.get(&p.name).and_then(|r| r.human) || results["playersPublicInfo"].get(id).is_none() {
                    *p = RawPlayer::new(&p.name);
                }
            }
        }
        plan.know(&arena, &ids);
        plan.mark_bots(&arena);
        let players = plan.players;
        let ready = players.iter().filter(|p| p.status == Status::Ready).count();
        let deep = players.iter().filter(|p| p.status == Status::Ready && p.deep.is_some()).count();
        let ship = players
            .iter()
            .zip(&arena.vehicles)
            .filter(|(p, v)| p.ships.contains_key(&v.ship_id))
            .count();
        if matches!(scenario, Scenario::Late) {
            assert!(ready == 24 && players.len() == 24 && deep == 24 && ship == 24);
            late_inputs(&root, &models, &expected_file, &arena, region, &players, &stream);
            return;
        }
        let cfg = import::Cfg {
            data: data.clone(),
            models: models.clone(),
            region,
            opts,
            personal: false,
            replays: vec![],
            plans: Some(Plans::load(Mode::Full).unwrap()),
            blame: live::model::Blame::load(),
            listing: Default::default(),
            view_busy: Default::default(),
        };
        let job = import::Job {
            id,
            file,
            region,
            players: players.clone(),
            full: None,
            missed: None,
            past: None,
            outcome: None,
            loaded: None,
            extra_past: vec![],
        };
        let timer = Instant::now();
        let import::Staged::File { path, .. } = import::fill(&cfg, &data.join("stage"), job).unwrap() else {
            panic!("no file")
        };
        let elapsed = timer.elapsed().as_micros();
        let log = fs::read(&path).unwrap();
        if matches!(scenario, Scenario::Pressure) {
            if ready == 24 && players.len() == 24 {
                pressure(&log);
                return;
            }
            continue;
        }
        let real = pack_sizes(&log);
        let (phased, staged, stationary) = if ready == 24 && players.len() == 24 {
            full += 1;
            let catalog = Catalog::load_for(None, arena.lesta());
            let size = |mode| Some(pack_sizes(&phased(&log, &arena, region, &players, &catalog, &expected, mode)));
            (size(false), size(true), stationary(&arena, region, &players, &catalog, &expected))
        } else {
            (None, None, Value::Null)
        };
        eprintln!(
            "SIZE {}",
            json!({"n":index,"version":arena.client_version_from_xml,"mode":arena.match_group,"region":region.code(),
            "ready":ready,"deep":deep,"ship":ship,"seats":players.len(),"import_us":elapsed,"real":real,"phased":phased,"staged":staged,"stationary":stationary})
        );
    }
    assert!(full > 0, "no complete real 24-player records");
}

fn list(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or(&[])
}

// A coordinate recorded on a visibility transition retains the original position time.
// Before the transition, an offline reader must not have access to that additional sample.
fn available(r: &Value, key: &str, row: &Value, cut: u64) -> bool {
    let mut clock = row[1].as_u64().unwrap();
    if key == "positions" {
        if let Some(f) = list(&r["quality"]["position_flush"]).iter().find(|f| f[0] == row[2]) {
            clock = f[1].as_u64().unwrap();
        }
    }
    clock <= cut
}

fn recorded_roster(r: &Value, cut: u64) -> Vec<Value> {
    list(&r["roster"])
        .iter()
        .filter_map(|s| {
            let before = |key: &str| s[key].as_u64().is_some_and(|t| t <= cut);
            let (hp, components) = (before("max_hp_observed_at"), before("components_clock_ms"));
            (hp || components).then(|| json!([s["seat_id"], hp.then_some(&s["max_hp"]), components.then_some(&s["ship_components"])]))
        })
        .collect()
}

#[test]
#[ignore = "RADAR_VERIFY_REPLAYS: selected WG and Lesta replays with definitions"]
fn phase2_causality() {
    use crate::feed::Poll;
    use std::io::Write;
    let models = crate::models_dir(&radar_core::data::dir());
    let dir = work("clock");
    let mut tested = [0usize; 8];
    let mut failures = 0;
    let mut count_files = 0;
    for (index, file) in samples().into_iter().enumerate() {
        let (header, stream) = replay::read(&file).unwrap();
        let arena = arena::parse_arena_bytes(&serde_json::to_vec(&header).unwrap()).unwrap();
        let (_, raw) = replay::read_raw(&file).unwrap();
        assert!(stream.len() >= raw.len());
        let catalog = Catalog::load_for(None, arena.lesta());
        let version = arena.client_version_from_xml.clone().unwrap();
        let region = import::replay_region(&file, Region::Asia, arena.lesta(), "offline");
        let players: Vec<_> = arena.vehicles.iter().map(|v| RawPlayer::new(&v.name)).collect();
        let view = battle::build(&arena, region, players, &catalog, &Default::default());
        let grown = dir.join(format!("{index}.stream"));
        let mut output = fs::File::create_new(&grown).unwrap();
        let open = |file| {
            LiveFeed::open(
                &arena,
                &view,
                &models,
                file,
                &dir.join("expected.json"),
                Some((Plans::load(Mode::Full).unwrap(), seat::Session::default(), None)),
            )
            .unwrap()
        };
        let (mut live, mut imported, mut disabled) = (open(Some(&grown)), open(None), open(None));
        live.capture();
        imported.capture();
        let mut timing = Vec::new();
        let (mut pos, mut start, mut due) = (0, 0, 0);
        let mut frames = 0;
        let mut clan = None;
        let mut retreats = 0;
        let mut last_ms = 0;
        while let Some(p) = replay::next_packet(&raw, &mut pos) {
            let now = ((p.time as f64) * 1000.).round() as u64;
            if now > 0 && now < last_ms {
                retreats += 1;
            }
            last_ms = now;
            if now < due && pos < raw.len() {
                continue;
            }
            due = now + 500;
            output.write_all(&raw[start..pos]).unwrap();
            let Poll::Line(mut got) = live.poll().unwrap() else {
                panic!("no live frame")
            };
            let Poll::Line(mut expected) = imported.push(&stream[start..pos]).unwrap() else {
                panic!("no imported frame")
            };
            let Poll::Line(mut control) = disabled.push(&stream[start..pos]).unwrap() else {
                panic!("no reference frame")
            };
            for obj in [&mut got, &mut expected, &mut control] {
                obj.as_object_mut().unwrap().remove("stake");
            }
            assert!(got == expected, "sample {index}, legacy frame {frames} diverged");
            assert!(expected == control, "sample {index}, capture changed frame {frames}");
            frames += 1;
            if clan.is_none() && live.plan.is_some() && live.second().is_some_and(|s| s >= 60) {
                for f in [&mut live, &mut imported, &mut disabled] {
                    f.full(
                        seat::FullInputs {
                            clans: Default::default(),
                            now_utc: 1_800_000_000.,
                        },
                        0,
                    );
                }
                clan = Some(frames);
            }
            timing.push((now, pos, live.second()));
            start = pos;
        }
        // Lesta's second header block becomes a synthetic result packet only on import.
        if stream.len() > raw.len() {
            imported.push(&stream[raw.len()..]).unwrap();
        }
        let complete = live.take_trace(false).unwrap();
        let after = imported.take_trace(false).unwrap();
        if complete["quality"]["truncated"] == true {
            eprintln!("CUT {index} {}", complete["quality"]["channels"]);
        }
        for section in ["roster", "ship_state", "combat_events", "model_events"] {
            assert!(
                complete[section] == after[section],
                "sample {index}: {section} differs from the file-backed feed"
            );
        }
        let labels = replay::results(&stream).and_then(|r| research::labels(&file, &header, &r, &complete["roster"]));
        let mut payload = json!({"battle_meta":{"schema_version":1},"quality":complete["quality"],"roster":complete["roster"],"model_events":complete["model_events"],
            "observations":research::encode_observations(complete.clone()).unwrap(),"time_deltas":true});
        if let Some(l) = labels {
            payload["labels"] = l;
        }
        let bytes = serde_json::to_vec(&json!({"research":payload})).unwrap();
        let restored = research::read(&log_pack::unpack(&log_pack::pack(&bytes).unwrap()).unwrap()).unwrap();
        let mut covered = Vec::new();
        for (i, target) in [-1, 0, 30, 60, 120, 180, 300, 600].into_iter().enumerate() {
            let cut = if target < 0 {
                timing.iter().position(|(_, _, s)| s.is_some()).and_then(|i| i.checked_sub(1))
            } else {
                timing.iter().position(|(_, _, s)| *s == Some(target))
            };
            let Some(k) = cut else { continue };
            let (clock, mut end, _) = timing[k];
            // Include all packets at this millisecond. The millisecond alone can't order simultaneous packets.
            while let Some(p) = replay::next_packet(&raw, &mut end) {
                if ((p.time as f64) * 1000.).round() as u64 != clock {
                    end -= 12 + p.data.len();
                    break;
                }
            }
            let defs = live::Defs::load(&models.join("defs"), &version).unwrap();
            let mut prefix = live::Follower::new(live::Decoder::new(defs));
            prefix.lesta = arena.lesta();
            prefix.decoder.enable_research();
            prefix.feed(&raw[..end]);
            let partial = prefix.decoder.take_research().unwrap();
            let partial: Value = serde_json::from_slice(&serde_json::to_vec(&partial).unwrap()).unwrap();
            let applied = |kind: &str| {
                list(&restored["model_events"])
                    .iter()
                    .rfind(|r| r["kind"] == kind && r["before_frame"].as_u64().is_some_and(|n| n <= k as u64))
            };
            // The injected clan response is applied after the frame in which sec first reaches 60.
            assert_eq!(applied("full_inputs").is_some(), clan.is_some_and(|n| n <= k));
            if let Some(event) = applied("divisions") {
                let mut rows: Vec<_> = prefix.decoder.in_division().into_iter().filter(|(id, _)| *id > 0).collect();
                rows.sort_unstable();
                assert!(event["by_account"] == json!(rows), "sample {index}: divisions at {target}");
            }
            for group in ["ship_state", "combat_events"] {
                for (key, arr) in restored[group].as_object().unwrap() {
                    let early = list(arr).iter().filter(|row| available(&restored, key, row, clock));
                    if !early.eq(list(&partial[group][key]).iter()) {
                        failures += 1;
                        eprintln!("DRIFT {index} {target} {key}");
                    }
                }
            }
            assert!(
                recorded_roster(&restored, clock) == recorded_roster(&partial, u64::MAX),
                "sample {index}: roster at {target}"
            );
            assert!(partial.get("results").is_none() && partial.get("interactions").is_none());
            if target == 120 {
                // Synthetic reset, replaying initialization and the first chunk. The prefix must not change.
                let mut reboot = live::Follower::new(live::Decoder::new(live::Defs::load(&models.join("defs"), &version).unwrap()));
                reboot.lesta = arena.lesta();
                reboot.decoder.enable_research();
                reboot.feed(&raw[..end]);
                reboot.feed(&raw[..timing[0].1]);
                let trace = reboot.decoder.take_research().unwrap();
                assert!(trace["quality"]["clock_discontinuities"].as_u64().unwrap() > 0);
                for section in ["ship_state", "combat_events"] {
                    for (key, rows) in partial[section].as_object().unwrap() {
                        let parsed: Value = serde_json::from_slice(&serde_json::to_vec(&trace[section][key]).unwrap()).unwrap();
                        assert!(list(&parsed).starts_with(list(rows)), "sample {index}: reset changed {key}");
                    }
                }
            }
            tested[i] += 1;
            covered.push(target);
        }
        count_files += 1;
        eprintln!(
            "CLOCK {}",
            json!({"n":index,"version":version,"mode":arena.match_group,"region":region.code(),"cuts":covered,
            "frames":frames,"retreats":retreats,"clan":clan,"flush":count(&complete["quality"]["position_flush"]),"truncated":complete["quality"]["truncated"]})
        );
    }
    eprintln!("CAUSAL files={count_files} cuts={tested:?} drift={failures}");
    assert!(tested.iter().all(|n| *n > 0));
    assert_eq!(failures, 0);
}

// Delivery, unlike values and membership, is simulated. Do not request missing clan records.
fn late_inputs(root: &Path, models: &Path, expected_file: &Path, arena: &Arena, region: Region, players: &[RawPlayer], stream: &[u8]) {
    use crate::feed::Poll;
    let catalog = Catalog::load_for(None, arena.lesta());
    let expected = expected::cached(expected_file).unwrap();
    let clans: Value = serde_json::from_slice(&fs::read(root.join("clans.json")).unwrap()).unwrap();
    let ids = players
        .iter()
        .filter_map(|p| p.clan.as_ref()?.clan_id)
        .filter(|id| *id > 0)
        .collect::<std::collections::BTreeSet<_>>();
    let mut ladder = std::collections::HashMap::new();
    for &id in &ids {
        let key = format!("{}:{id}", region.code());
        if let Ok(info) = serde_json::from_value::<radar_core::fetch::ClanInfo>(clans[&key]["info"].clone()) {
            assert_eq!(id, info.clan_id);
            ladder.insert(id, info);
        }
    }
    let n = ladder.len();
    assert!(n > 0 && ladder.values().any(|c| c.league.is_some() || c.public_rating.is_some()));
    let cold: Vec<_> = players.iter().map(|p| RawPlayer::new(&p.name)).collect();
    let mut basic = players.to_vec();
    for p in &mut basic {
        p.deep = None;
        p.clan = None;
    }
    let session = seat::Session::default();
    let mut capture = Capture::new(arena, region, "live", Some(Mode::Full), false, &catalog, &expected);
    let mut truth = vec![];
    let mut apply = |p: &[RawPlayer], sec, before| {
        let mut view = battle::build(arena, region, p.to_vec(), &catalog, &expected);
        let (win, branch) = crate::one_battle::prediction(Some(Mode::Full), &view, crate::map_id(arena), &session, None);
        view.win = win;
        let seats = serde_json::to_string(&seat::plan_view(&view, &session)).unwrap();
        let stats = capture::history(p, arena, &catalog);
        let plan: Value = serde_json::from_str(&seats).unwrap();
        let model: Vec<_> = list(&plan["players"])
            .iter()
            .map(|row| json!([row["account_id"], row["score"], row["deep"], row["clan"]["clan_id"]]))
            .collect();
        truth.push(json!([stats, model]));
        capture.snapshot(&seats, stats, view.win.margin, sec, before, branch);
        view
    };
    let initial = apply(&cold, None, 0);
    let mut feed = LiveFeed::open(
        arena,
        &initial,
        models,
        None,
        expected_file,
        Some((Plans::load(Mode::Full).unwrap(), session.clone(), None)),
    )
    .unwrap();
    feed.capture();
    let mut phases = vec![];
    let mut phase = 0;
    let (mut pos, mut start, mut due) = (0, 0, 0.);
    while let Some(packet) = replay::next_packet(stream, &mut pos) {
        if packet.time < due && pos < stream.len() {
            continue;
        }
        due = packet.time + 0.5;
        assert!(matches!(feed.push(&stream[start..pos]).unwrap(), Poll::Line(_)));
        start = pos;
        phases.push((phase, feed.second()));
        if phase == 0 && feed.second().is_some_and(|s| s >= 30) {
            feed.update(&apply(&basic, feed.second(), phases.len()));
            phase = 1;
        } else if phase == 1 && feed.second().is_some_and(|s| s >= 60) {
            feed.full(
                seat::FullInputs {
                    clans: std::mem::take(&mut ladder),
                    now_utc: 1_800_000_000.,
                },
                ids.len() - n,
            );
            feed.update(&apply(players, feed.second(), phases.len()));
            phase = 2;
        }
    }
    assert_eq!(phase, 2);
    capture.finish(&mut feed, &catalog, false);
    let payload = serde_json::to_vec(&json!({"research":capture.data})).unwrap();
    let restored = research::read(&log_pack::unpack(&log_pack::pack(&payload).unwrap()).unwrap()).unwrap();
    let expected: Vec<Value> = serde_json::from_slice(&serde_json::to_vec(&truth).unwrap()).unwrap();
    let mut stats = vec![Value::Null; 24];
    let mut model = stats.clone();
    let mut delivered = 0;
    let mut rev_count = 0;
    for (frame, (wanted, _)) in phases.iter().enumerate() {
        for rev in list(&restored["inputs"]).iter().filter(|v| v["before_frame"] == frame) {
            for pair in list(&rev["stats"]) {
                stats[pair[0].as_u64().unwrap() as usize] = pair[1].clone();
            }
            for pair in list(&rev["seats"]) {
                let p = &pair[1];
                model[pair[0].as_u64().unwrap() as usize] = json!([p["account_id"], p["score"], p["deep"], p["clan"]["clan_id"]]);
            }
            rev_count += 1;
        }
        for e in list(&restored["model_events"])
            .iter()
            .filter(|e| e["kind"] == "full_inputs" && e["before_frame"] == frame)
        {
            delivered = count(&e["clans"]);
        }
        assert_eq!(delivered, if *wanted == 2 { n } else { 0 });
        assert!(
            list(&expected[*wanted][0]) == stats && list(&expected[*wanted][1]) == model,
            "unexpected input at frame {frame}"
        );
    }
    assert_eq!(rev_count, 3);
    assert!(list(&expected[1][0]).iter().all(|p| p["pvp"].is_object() && p["deep_applied"].is_null()));
    assert!(list(&expected[2][0]).iter().all(|p| p["deep_applied"].is_object()));
    for second in [None, Some(0), Some(30), Some(60), Some(120), Some(180), Some(300), Some(600)] {
        assert!(phases.iter().any(|(_, s)| *s == second));
    }
    eprintln!(
        "LATE frames={} clans={n} phases={rev_count} before={:?}",
        phases.len(),
        list(&restored["inputs"])
            .iter()
            .map(|x| x["before_frame"].as_u64().unwrap())
            .collect::<Vec<_>>()
    );
}
