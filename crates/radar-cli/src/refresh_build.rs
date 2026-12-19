//! Offline, read-only, in-memory regeneration of a legacy battle log into a
//! schema-1 PRLOG1 pack using the original replay (never mutates files on disk).

use anyhow::{bail, Result};
use radar_core::live::model::{Estimate, PlayerNow};
use radar_core::{
    arena, game, history, live, log_pack, research, seal, ships, upload,
};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::io::{self, ErrorKind};
use std::path::Path;

const MAX_OLD_LOG: usize = 64 << 20;
const MAX_HEAD: usize = 16 << 20;
const MAX_RESEARCH: usize = 6 << 20;
const MAX_LABELS: usize = 1 << 20;
const MAX_REPLAY_BYTES: u64 = 256 << 20;
const MAX_SEATS: usize = 64;
const CANCEL_EVERY: usize = 256;
const ACCOUNT_COL: usize = 0;
#[cfg(test)]
const REPLAY_MAGIC: [u8; 4] = [0x12, 0x32, 0x34, 0x11];

enum Staking<'a> {
    Complete {
        trail: seal::Trail,
        staked_lines: Vec<&'a [u8]>,
        last_unsettled: Option<Value>,
        old_settled: Option<Value>,
    },
    Unstaked,
}

struct ParsedOld<'a> {
    first_raw: &'a [u8],
    head: Value,
    staking: Staking<'a>,
}

struct Verified<'a> {
    mode: &'a str,
    region: game::Region,
    arena: arena::Arena,
    catalog: ships::Catalog,
    persp_i64: i64,
    results: Option<Value>,
}

pub(crate) fn build(
    cfg: &crate::import::Cfg,
    file: &Path,
    id: &str,
    old: &[u8],
    modes: &[String],
    cancelled: impl Fn() -> bool,
) -> Result<Option<Vec<u8>>> {
    check_cancel(&cancelled)?;
    let Some((raw_header, header, stream, ident)) = read_replay(file)? else {
        return Ok(None);
    };
    build_decoded(
        cfg,
        file,
        id,
        old,
        modes,
        raw_header,
        header,
        &stream,
        ident,
        cancelled,
    )
}

fn build_decoded(
    cfg: &crate::import::Cfg,
    file: &Path,
    id: &str,
    old: &[u8],
    modes: &[String],
    raw_header: Value,
    mut header: Value,
    stream: &[u8],
    ident: (String, String),
    cancelled: impl Fn() -> bool,
) -> Result<Option<Vec<u8>>> {
    check_cancel(&cancelled)?;
    let Some(parsed) = parse_old_log(old) else {
        return Ok(None);
    };
    let old_battle = &parsed.head["battle"];
    let Some(verified) = validate_match_and_eligibility(
        cfg,
        id,
        &parsed.head,
        old_battle,
        modes,
        &raw_header,
        &mut header,
        stream,
        &ident,
    ) else {
        return Ok(None);
    };
    let version = verified
        .arena
        .client_version_from_xml
        .as_deref()
        .unwrap_or_default();
    let Ok(defs) = live::Defs::load(&cfg.models.join("defs"), version) else {
        return Ok(None);
    };

    let mut capture = crate::capture::Capture::new(
        &verified.arena,
        verified.region,
        "history_refresh",
        None,
        false,
        &verified.catalog,
        &Default::default(),
    );
    if capture.data.is_null() {
        return Ok(None);
    }
    capture.data["personal_enabled"] = Value::Null;
    // Version of the rebuilding client is known. Historical model, ratings and input table versions are not.
    for field in ["model_version", "rating_version", "ship_table_version", "expected_version", "static_refs"] {
        capture.data["battle_meta"][field] = Value::Null;
    }
    capture.data["quality"]["input_source"] = json!("legacy_head");
    let mut metadata = research::metadata(&raw_header, &ident.0, &ident.1);
    if let (Some(dst), Some(extra)) = (capture.data["battle_meta"].as_object_mut(), metadata.as_object_mut()) {
        dst.extend(std::mem::take(extra));
    }
    if parsed
        .head
        .get("seats")
        .is_some_and(|s| s.is_object() && s["players"].is_array())
    {
        let seats_str = parsed.head["seats"].to_string();
        let old_margin = old_battle["win"]["margin"].as_f64().filter(|p| p.is_finite());
        capture.snapshot(&seats_str, Vec::new(), old_margin, None, 0, "legacy_head");
    }

    let mut follower = live::Follower::new(live::Decoder::new(defs));
    follower.lesta = false;
    follower.decoder.enable_research();

    let (old_trail_opt, staked_lines, generated_lines, last_unsettled, old_settled) =
        match parsed.staking {
            Staking::Complete {
                trail,
                staked_lines,
                last_unsettled,
                old_settled,
            } => {
                feed_checked(&mut follower, stream, &cancelled)?;
                (Some(trail), staked_lines, Vec::new(), last_unsettled, old_settled)
            }
            Staking::Unstaked => {
                let Some(mut stakes) =
                    seal::Stakes::open(seal::identity(old_battle), seal::Origin::ImportedReplay)
                else {
                    return Ok(None);
                };
                let places = matches!(verified.mode, "clan" | "ranked");
                let mut lines = Vec::new();
                let mut bytes = 0usize;
                let mut first_staked = false;
                let mut max_clock: Option<f64> = None;
                let mut last_unsettled: Option<Value> = None;
                for piece in pieces_checked(stream, &cancelled)? {
                    check_cancel(&cancelled)?;
                    if follower.feed(piece) == 0 {
                        continue;
                    }
                    let est = factual_estimate(&follower.decoder, places);
                    let mut line = json!({ "clock": follower.clock, "live": est });
                    crate::one_battle::sanitize_live(&mut line);
                    if let Some(c) = line["clock"].as_f64() {
                        max_clock = Some(max_clock.map_or(c, |m| m.max(c)));
                    }
                    if line["live"]["players"]
                        .as_array()
                        .is_some_and(|a| !a.is_empty())
                    {
                        last_unsettled = Some(line.clone());
                    }
                    let parsed_line: Value =
                        serde_json::from_str(&line.to_string()).unwrap_or_default();
                    match stakes.frame(&seal::logged_frame(&parsed_line)) {
                        Ok(Some(seal::Stake(s))) => line["stake"] = seal::hex(&s).into(),
                        Ok(None) => {}
                        Err(_) => return Ok(None),
                    }
                    if lines.is_empty() {
                        first_staked = line.get("stake").is_some();
                    }
                    let text = line.to_string();
                    bytes = bytes.saturating_add(text.len());
                    if bytes > MAX_OLD_LOG { return Ok(None); }
                    lines.push(text);
                }
                if lines.is_empty() || !first_staked {
                    return Ok(None);
                }
                if let (Some(frame), Some(c)) = (last_unsettled.as_mut(), max_clock) {
                    frame["clock"] = json!(c);
                }
                let Ok(seal::ClosingStake(closing)) = stakes.close() else {
                    return Ok(None);
                };
                lines.push(json!({ "stake": seal::hex(&closing) }).to_string());
                (None, Vec::new(), lines, last_unsettled, None)
            }
        };

    check_cancel(&cancelled)?;
    if verified.mode == "pvp" && decoded_has_bots(follower.decoder.players()) {
        return Ok(None);
    }
    let Some(mut trace) = follower.decoder.take_research() else {
        return Ok(None);
    };
    if !research::valid_roster_for(&trace["roster"], verified.persp_i64) {
        return Ok(None);
    }

    let partial = follower.incomplete_packet();
    trace["quality"]["capture_end"] = json!("closed");
    trace["quality"]["partial_packet"] = json!(partial);
    trace["quality"]["model_events_truncated"] = json!(false);
    trace["quality"]["variant"] = Value::Null;
    trace["quality"]["input_source"] = json!("legacy_head");
    if partial {
        trace["quality"]["truncated"] = json!(true);
    }
    trace["model_events"] = json!([]);
    if let Some((winner @ (-1..=1), seconds)) = follower.decoder.ended() {
        if let Some(mine @ (0..=1)) = follower.decoder.me().and_then(|p| p.team) {
            trace["results"] = json!({
                "result_source": "BattleLogic",
                "winner_team": winner,
                "duration_sec": seconds.filter(|s| (0..=86400).contains(s)),
                "result": if winner == -1 { "draw" } else if winner == mine { "win" } else { "loss" }
            });
        }
    }
    capture.finish_trace(trace, &verified.catalog);

    check_cancel(&cancelled)?;
    let mut settled_line: Option<String> = None;
    if let Some(ref res) = verified.results {
        let Some(mut labels_val) =
            research::labels(file, &raw_header, res, &capture.data["roster"])
        else {
            return Ok(None);
        };
        let Some(labels_text) = bound_labels(&mut labels_val) else {
            return Ok(None);
        };
        if arena::operation(Some(verified.mode)) {
            capture.data["labels"] = labels_val;
        } else {
            let mut res_for_settle = res.clone();
            if live::lesta::is(&header) {
                live::lesta::add_sighted(
                    &cfg.models.join("defs"),
                    &header,
                    stream,
                    &mut res_for_settle,
                );
            }
            let settled = last_unsettled.and_then(|mut last| {
                last.as_object_mut()?.remove("stake");
                history::settle(last, old_battle, &header, &res_for_settle, None)
            });
            if let Some(mut s) = settled.and_then(|line| serde_json::from_str::<Value>(&line).ok()) {
                s["research_labels"] = Value::String(labels_text);
                settled_line = Some(s.to_string());
            } else if let Some(mut old_s) = old_settled {
                if let Some(obj) = old_s.as_object_mut() {
                    obj.remove("stake");
                    obj.remove("research_labels");
                }
                if let Some((outcome, _)) = live::replay::outcome(res) {
                    old_s["live"]["result"] = json!(outcome);
                }
                old_s["research_labels"] = Value::String(labels_text);
                settled_line = Some(old_s.to_string());
            } else {
                capture.data["labels"] = labels_val;
            }
        }
    } else if let Some(mut old_s) = old_settled {
        if let Some(obj) = old_s.as_object_mut() {
            obj.remove("stake");
            obj.remove("research_labels");
        }
        settled_line = Some(old_s.to_string());
    }

    check_cancel(&cancelled)?;
    capture.data["quality"]["stake_source"] = json!(if old_trail_opt.is_some() { "original" } else { "replay" });
    let research_json = capture.data.to_string();
    if research_json.len() > MAX_RESEARCH {
        return Ok(None);
    }
    let base_head = if parsed.head.get("research").is_none()
        && parsed.head.get("research_replay").is_none()
    {
        parsed.first_raw.to_vec()
    } else {
        let mut clean = parsed.head.clone();
        if let Some(obj) = clean.as_object_mut() {
            obj.remove("research");
            obj.remove("research_replay");
        }
        serde_json::to_vec(&clean)?
    };
    let Some(prefix) = base_head.strip_suffix(b"}") else {
        return Ok(None);
    };
    let new_head_len = prefix.len() + ",\"research\":}".len() + research_json.len();
    if new_head_len > MAX_HEAD || new_head_len + 1 > MAX_OLD_LOG {
        return Ok(None);
    }
    let mut new_jsonl = Vec::with_capacity(new_head_len + 1);
    new_jsonl.extend_from_slice(prefix);
    new_jsonl.extend_from_slice(b",\"research\":");
    new_jsonl.extend_from_slice(research_json.as_bytes());
    new_jsonl.extend_from_slice(b"}\n");

    if old_trail_opt.is_some() {
        for line in staked_lines {
            if !push_line(&mut new_jsonl, line) {
                return Ok(None);
            }
        }
    } else {
        for line in &generated_lines {
            if !push_line(&mut new_jsonl, line.as_bytes()) {
                return Ok(None);
            }
        }
    }
    if let Some(ref line) = settled_line {
        if !push_line(&mut new_jsonl, line.as_bytes()) {
            return Ok(None);
        }
    }

    check_cancel(&cancelled)?;
    let Ok(packed) = log_pack::pack(&new_jsonl) else {
        return Ok(None);
    };
    check_cancel(&cancelled)?;
    let Ok(unpacked) = log_pack::unpack(&packed) else {
        return Ok(None);
    };
    if log_pack::same(&new_jsonl, &unpacked).is_err() || !seal::closed(&packed) {
        return Ok(None);
    }
    if let Some(ref old_trail) = old_trail_opt {
        let Ok(new_trail) = seal::trail(&unpacked) else {
            return Ok(None);
        };
        if !same_trail(old_trail, &new_trail) {
            return Ok(None);
        }
    }
    let Some(read_back) = research::read(&unpacked) else {
        return Ok(None);
    };
    if read_back["battle_meta"]["schema_version"] != 1
        || read_back["battle_meta"]["source_kind"] != "history_refresh"
        || read_back["quality"]["input_source"] != "legacy_head"
        || read_back["battle_meta"]["perspective_account_id"] != ident.0.as_str()
        || read_back["battle_meta"]["arena_unique_id"] != ident.1.as_str()
    {
        return Ok(None);
    }
    Ok(Some(packed))
}

fn check_cancel(cancelled: &impl Fn() -> bool) -> Result<()> {
    if cancelled() {
        bail!("cancelled");
    }
    Ok(())
}

fn is_transient_io(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        ErrorKind::Interrupted
            | ErrorKind::WouldBlock
            | ErrorKind::TimedOut
            | ErrorKind::PermissionDenied
    ) || matches!(err.raw_os_error(), Some(32 | 33))
}

fn decimal(s: &str) -> Option<u64> {
    (!s.is_empty()
        && !s.starts_with('0')
        && s.len() <= 20
        && s.bytes().all(|b| b.is_ascii_digit()))
    .then(|| s.parse().ok())
    .flatten()
}

fn parse_id(v: &Value) -> Option<u64> {
    v.as_u64()
        .filter(|n| *n > 0)
        .or_else(|| decimal(v.as_str()?))
}

fn read_replay(file: &Path) -> Result<Option<(Value, Value, Vec<u8>, (String, String))>> {
    if !live::replay::is_replay(file) {
        return Ok(None);
    }
    let meta = match std::fs::symlink_metadata(file) {
        Ok(m) => m,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) if is_transient_io(&e) => return Err(e.into()),
        Err(_) => return Ok(None),
    };
    if !meta.is_file() || meta.len() > MAX_REPLAY_BYTES {
        return Ok(None);
    }
    let input = match std::fs::File::open(file) {
        Ok(input) => input,
        Err(e) if is_transient_io(&e) => return Err(e.into()),
        Err(_) => return Ok(None),
    };
    let Some(ident) = research::identity(input) else {
        return Ok(None);
    };
    let Some(raw_header) = live::replay::header_arena(file) else {
        return Ok(None);
    };
    let (header, stream) = match live::replay::read(file) {
        Ok(pair) => pair,
        Err(e) => {
            if e.root_cause()
                .downcast_ref::<io::Error>()
                .is_some_and(is_transient_io)
            {
                return Err(e);
            }
            return Ok(None);
        }
    };
    Ok(Some((raw_header, header, stream, ident)))
}

fn trim_head_end(mut bytes: &[u8]) -> &[u8] {
    while let Some(&last) = bytes.last() {
        if matches!(last, b'\r' | b' ' | b'\t') {
            bytes = &bytes[..bytes.len() - 1];
        } else {
            break;
        }
    }
    bytes
}

fn trim_cr(bytes: &[u8]) -> &[u8] {
    bytes.strip_suffix(b"\r").unwrap_or(bytes)
}

fn parse_old_log(old: &[u8]) -> Option<ParsedOld<'_>> {
    if old.is_empty() || old.len() > MAX_OLD_LOG {
        return None;
    }
    if old.split(|b| *b == b'\n').take(20_001).count() > 20_000 { return None; }
    let mut parts = old.split(|&b| b == b'\n');
    let first_raw = trim_head_end(parts.next()?);
    if first_raw.is_empty() || first_raw.len() > MAX_HEAD {
        return None;
    }
    let head: Value = serde_json::from_slice(first_raw).ok()?;
    if head.as_object()?.keys().any(|k| !matches!(k.as_str(), "battle" | "seats" | "research" | "research_replay"))
        || head["battle"].as_object()?.keys().any(|k| !matches!(k.as_str(), "region" | "map" | "mode" | "date_time" | "allies" | "enemies" | "win" | "pending" | "imported"))
        || head.get("research").is_some_and(|v| !v.is_null())
        || head.get("research_replay").is_some_and(|v| !v.is_null())
        || !head["battle"].is_object()
        || upload::battle_of(&head, 0).is_none()
    {
        return None;
    }
    let trail = seal::trail(old).ok()?;
    let empty_stake = trail
        .frames
        .iter()
        .any(|f| f.stake.as_deref().is_some_and(<[u8]>::is_empty))
        || trail.closing.as_deref().is_some_and(<[u8]>::is_empty);
    if empty_stake {
        return None;
    }

    let mut settled_has_stake = false;
    let mut staked_lines = Vec::new();
    let mut max_clock: Option<f64> = None;
    let mut last_unsettled: Option<Value> = None;
    let mut old_settled: Option<Value> = None;
    for raw in parts {
        let line = trim_cr(raw);
        if line.is_empty() {
            continue;
        }
        let v: Value = serde_json::from_slice(line).ok()?;
        if v["live"]["settled"] == true {
            if v.get("stake").is_some() {
                settled_has_stake = true;
                break;
            }
            old_settled = Some(v);
        } else {
            if v["live"].is_object() {
                if let Some(c) = v["clock"].as_f64() {
                    max_clock = Some(max_clock.map_or(c, |m| m.max(c)));
                }
                if v["live"]["players"]
                    .as_array()
                    .is_some_and(|a| !a.is_empty())
                {
                    last_unsettled = Some(v);
                }
            }
            staked_lines.push(line);
        }
    }
    if settled_has_stake {
        return None;
    }
    if let (Some(frame), Some(c)) = (last_unsettled.as_mut(), max_clock) {
        frame["clock"] = json!(c);
    }

    let staking = if trail.closing.is_some() && trail.frames.first().is_some_and(|f| f.stake.is_some())
    {
        Staking::Complete {
            trail,
            staked_lines,
            last_unsettled,
            old_settled,
        }
    } else if trail.closing.is_none() && trail.frames.iter().all(|f| f.stake.is_none()) {
        Staking::Unstaked
    } else {
        return None;
    };
    Some(ParsedOld {
        first_raw,
        head,
        staking,
    })
}

fn validate_match_and_eligibility<'a>(
    cfg: &crate::import::Cfg,
    id: &str,
    head: &Value,
    old_battle: &Value,
    modes: &'a [String],
    raw_header: &Value,
    header: &mut Value,
    stream: &[u8],
    ident: &(String, String),
) -> Option<Verified<'a>> {
    let results = live::replay::results(stream).or_else(|| {
        arena::operation(header["matchGroup"].as_str())
            .then(|| research::operation_results(stream))
            .flatten()
    });
    if let Some(ref res) = results {
        arena::settle_group(header, res);
    }
    let arena = arena::parse_arena_bytes(&serde_json::to_vec(header).ok()?).ok()?;

    if !history::is_id(id) || history::parse_battle_time(id).is_none() {
        return None;
    }
    let old_dt = old_battle["date_time"].as_str()?;
    let replay_dt = header["dateTime"].as_str()?;
    if old_dt != replay_dt
        || raw_header["dateTime"].as_str() != Some(replay_dt)
        || crate::serve::parse_replay_stamp(old_dt).as_deref() != Some(id)
    {
        return None;
    }

    let old_map = old_battle["map"].as_str().filter(|s| !s.is_empty())?;
    let map_ok = arena.map_display_name.as_deref() == Some(old_map)
        || arena.map_name.as_deref() == Some(old_map)
        || arena.map_name.as_deref().is_some_and(|m| {
            let trimmed = m.trim_start_matches("spaces/");
            !trimmed.is_empty() && old_map.trim_start_matches("spaces/") == trimmed
        });
    if !map_ok {
        return None;
    }

    let mode_name = arena.match_group.as_deref()?;
    if !upload::MODES.contains(&mode_name) {
        return None;
    }
    let mode = modes.iter().find(|m| m.as_str() == mode_name)?.as_str();
    if old_battle["mode"].as_str() != Some(mode) {
        return None;
    }

    let persp_u64 = decimal(&ident.0)?;
    let persp_i64 = i64::try_from(persp_u64).ok().filter(|&x| x > 0)?;
    let arena_u64 = decimal(&ident.1)?;
    if let Some(ref res) = results {
        if let Some(settled_mode) = arena::group_of(res) {
            if settled_mode != mode {
                return None;
            }
        }
        if parse_id(&res["accountDBID"]) != Some(persp_u64)
            || parse_id(&res["arenaUniqueID"]) != Some(arena_u64)
        {
            return None;
        }
    }

    let mut old_roster = Vec::new();
    let mut self_count = 0usize;
    let mut accounts = HashSet::new();
    for (ally, side) in [(true, "allies"), (false, "enemies")] {
        let players = old_battle[side]["players"].as_array()?;
        for p in players {
            if old_roster.len() >= MAX_SEATS { return None; }
            let is_self = p["is_self"].as_bool()?;
            if !ally && is_self {
                return None;
            }
            if is_self { self_count += 1; }
            if let Some(raw) = p.get("account_id").filter(|v| !v.is_null()) {
                let account = i64::try_from(parse_id(raw)?).ok()?;
                if !accounts.insert(account) || (account == persp_i64) != is_self {
                    return None;
                }
            }
            let name = p["name"].as_str().filter(|v| !v.is_empty() && v.len() <= 256)?;
            let ship_id = p["ship"]["id"]
                .as_str()
                .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))?;
            old_roster.push((ally, is_self, name, ship_id));
        }
    }
    if self_count != 1 {
        return None;
    }
    if old_roster.is_empty()
        || old_roster.len() > MAX_SEATS
        || arena.vehicles.len() != old_roster.len()
        || arena.vehicles.iter().any(|v| !matches!(v.relation, 0..=2))
    {
        return None;
    }
    let mut replay_roster: Vec<(bool, bool, &str, &str)> = arena
        .vehicles
        .iter()
        .map(|v| (v.is_ally(), v.relation == 0, v.name.as_str(), v.ship_id.as_str()))
        .collect();
    old_roster.sort_unstable();
    replay_roster.sort_unstable();
    if old_roster != replay_roster {
        return None;
    }

    if !(arena.recorded() || arena::operation(Some(mode))) {
        return None;
    }
    if mode == "pvp" {
        let both_non_empty = ["allies", "enemies"]
            .into_iter()
            .all(|s| old_battle[s]["players"].as_array().is_some_and(|a| !a.is_empty()));
        if !arena.random()
            || arena.has_bots()
            || history::battle_has_bots(old_battle)
            || !both_non_empty
            || results.as_ref().is_some_and(results_has_bots)
        {
            return None;
        }
    }

    let catalog = ships::Catalog::load_for(Some(cfg.data.join("ships-extra.json")), arena.lesta());
    if !arena.lesta()
        && (catalog.plays_test_ship(header)
            || arena
                .vehicles
                .iter()
                .any(|v| v.relation == 0 && catalog.is_test(&v.ship_id))
            || upload::own_test_ship(head, &catalog).is_some())
    {
        return None;
    }

    let fallback = old_battle["region"]
        .as_str()
        .and_then(game::Region::parse)
        .unwrap_or(cfg.region);
    let region = if arena.lesta() {
        game::Region::Ru
    } else if fallback == game::Region::Cn {
        game::Region::Cn
    } else {
        game::Region::from_account(persp_i64).unwrap_or(fallback)
    };

    if old_battle.get("region").is_some_and(|v| v.as_str().and_then(game::Region::parse) != Some(region)) {
        return None;
    }

    Some(Verified {
        mode,
        region,
        arena,
        catalog,
        persp_i64,
        results,
    })
}

fn results_has_bots(results: &Value) -> bool {
    results["playersPublicInfo"].as_object().is_some_and(|rows| {
        rows.values().filter_map(Value::as_array).any(|r| {
            r.get(ACCOUNT_COL).and_then(Value::as_i64).is_some_and(|a| a <= 0)
                || r.get(1).and_then(Value::as_str).is_some_and(arena::is_bot_name)
        })
    })
}

fn decoded_has_bots(players: &[live::decoder::Player]) -> bool {
    players.iter().any(|p| {
        p.list == 1
            || (p.list != 2
                && (p.account.is_some_and(|a| a <= 0)
                    || p.name.as_deref().is_some_and(arena::is_bot_name)))
    })
}

fn feed_checked(
    follower: &mut live::Follower,
    stream: &[u8],
    cancelled: &impl Fn() -> bool,
) -> Result<()> {
    let mut pos = 0usize;
    let mut chunk_start = 0usize;
    let mut count = 0usize;
    while live::replay::next_packet(stream, &mut pos).is_some() {
        count += 1;
        if count >= CANCEL_EVERY {
            check_cancel(cancelled)?;
            follower.feed(&stream[chunk_start..pos]);
            chunk_start = pos;
            count = 0;
        }
    }
    if chunk_start < stream.len() {
        check_cancel(cancelled)?;
        follower.feed(&stream[chunk_start..]);
    }
    Ok(())
}

fn pieces_checked<'a>(stream: &'a [u8], cancelled: &impl Fn() -> bool) -> Result<Vec<&'a [u8]>> {
    let (mut pos, mut from, mut due, mut out) = (0usize, 0usize, 1.0f32, Vec::new());
    let mut count = 0usize;
    while let Some(p) = live::replay::next_packet(stream, &mut pos) {
        count += 1;
        if count >= CANCEL_EVERY {
            check_cancel(cancelled)?;
            count = 0;
        }
        if !p.time.is_finite() || out.len() > 7200 { return Ok(Vec::new()); }
        if p.time >= due {
            out.push(&stream[from..pos]);
            from = pos;
            due = p.time.floor() + 1.0;
        }
    }
    if from < stream.len() {
        out.push(&stream[from..]);
    }
    Ok(out)
}

fn factual_estimate(dec: &live::Decoder, with_places: bool) -> Estimate {
    let snap = dec.snapshot();
    let my_team = dec.me().and_then(|p| p.team);
    let stage = snap.as_ref().and_then(|s| s.stage);
    let picks = snap.as_ref().and_then(|s| s.picks);
    let me_id = dec.me().map(|p| p.id);
    let own_damage = dec.own_damage();
    let mut e = Estimate {
        stage,
        sec: None,
        p: None,
        m5: None,
        risk: None,
        my_team,
        score: [None; 2],
        zones: Vec::new(),
        players: Vec::new(),
        named: [None; 2],
        own: None,
        ship_weights: Vec::new(),
        zone_weights: Vec::new(),
        alerts: Vec::new(),
        pulls: Vec::new(),
        divisions: Vec::new(),
        places: if with_places { dec.places() } else { Vec::new() },
        picks,
        streamer: Vec::new(),
    };
    let (Some(snap), Some(my_team)) = (snap, my_team) else {
        return e;
    };
    let Ok(record) = dec.record("", &[snap]) else {
        return e;
    };
    let Some(live::decoder::Snap(sec, s0, s1, zones, _, dealt)) = record.snaps.first().cloned()
    else {
        return e;
    };
    e.sec = Some(sec);
    e.score = [s0, s1];
    e.zones = zones;
    e.players = dec
        .players()
        .iter()
        .zip(dealt)
        .map(|(p, seen)| {
            let exact = own_damage.filter(|_| Some(p.id) == me_id);
            PlayerNow {
                account: p.account,
                damage: exact.unwrap_or(seen),
                exact: exact.is_some(),
                sunk: dec.sunk(p),
                blame: None,
                credit: if exact.is_some() { 0 } else { dec.credit(p) },
                due: None,
                ratio: None,
                band: None,
            }
        })
        .collect();
    e.named = [
        dec.named(my_team),
        dec.players()
            .iter()
            .find_map(|p| p.team.filter(|t| *t != my_team))
            .and_then(|t| dec.named(t)),
    ];
    e
}

fn bound_labels(labels: &mut Value) -> Option<String> {
    let mut text = serde_json::to_string(labels).ok()?;
    if text.len() > MAX_LABELS {
        labels["interactions"] = Value::Null;
        labels["interaction_check"] = json!("size_limit");
        text = serde_json::to_string(labels).ok()?;
        if text.len() > MAX_LABELS {
            return None;
        }
    }
    Some(text)
}

fn push_line(buf: &mut Vec<u8>, line: &[u8]) -> bool {
    let Some(next) = buf.len().checked_add(line.len()).and_then(|n| n.checked_add(1)) else {
        return false;
    };
    if next > MAX_OLD_LOG {
        return false;
    }
    buf.extend_from_slice(line);
    buf.push(b'\n');
    true
}

fn same_trail(old: &seal::Trail, new: &seal::Trail) -> bool {
    old.identity == new.identity
        && old.closing == new.closing
        && old.frames.len() == new.frames.len()
        && old.frames.iter().zip(&new.frames).all(|(a, b)| {
            a.frame.line_digest == b.frame.line_digest
                && a.frame.battle_second == b.frame.battle_second
                && a.frame.stage == b.frame.stage
                && a.stake == b.stake
                && match (a.frame.win_chance, b.frame.win_chance) {
                    (None, None) => true,
                    (Some(x), Some(y)) => (x - y).abs() <= 1e-6,
                    _ => false,
                }
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::SystemTime;

    const EMPTY_STREAM: [u8; 8] = [0x77, 0x73, 0x6a, 0xe7, 0x42, 0xfc, 0xe1, 0x50];
    const NORMAL_SHIP: &str = "3760175088";
    const NORMAL_SHIP_U64: u64 = 3_760_175_088;
    const UNKNOWN_SHIP: &str = "9999999999";
    const UNKNOWN_SHIP_U64: u64 = 9_999_999_999;
    const DATE_TIME: &str = "18.12.2026 10:20:30";
    const BATTLE_ID: &str = "20261218_102030";
    const MAP_NAME: &str = "spaces/01_ocean";
    const WG_VERSION: &str = "15,11,0,1";
    const LESTA_VERSION: &str = "26,12,0,8873943";
    const ME_ACC: i64 = 2_000_000_001;
    const ALLY_ACC: i64 = 2_000_000_002;
    const FOE_ACC: i64 = 2_000_000_003;
    const ARENA_ID: u64 = 123_456_789_012;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            static SEQ: AtomicUsize = AtomicUsize::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "potato-radar-refresh-{name}-{}-{n}",
                std::process::id()
            ));
            std::fs::create_dir(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn make_cfg(root: &Path) -> crate::import::Cfg {
        let data = root.join("data");
        let models = root.join("models");
        let defs = models.join("defs");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&defs).unwrap();
        for (file, ver) in [("15_11_0.json", "15_11_0"), ("26_12_0.json", "26_12_0")] {
            let def = json!({
                "version": ver,
                "types": [
                    { "k": "int32" },
                    { "k": "float32" },
                    { "k": "dict", "allow_none": false, "fields": [] }
                ],
                "entities": [
                    { "name": "Avatar", "client": [], "internal": [], "base": [], "methods": [] },
                    {
                        "name": "BattleLogic",
                        "client": [
                            ["battleStage", 0],
                            ["duration", 0],
                            ["timeLeft", 0],
                            ["state", 2]
                        ],
                        "internal": [],
                        "base": [],
                        "methods": []
                    }
                ],
                "hooks": {},
                "players": {
                    "player": {
                        "0": "id",
                        "1": "accountDBID",
                        "2": "teamId",
                        "3": "shipParamsId",
                        "4": "maxHealth",
                        "5": "shipId",
                        "6": "avatarId",
                        "7": "name",
                        "8": "preBattleIdOnStart"
                    },
                    "bot": {
                        "0": "id",
                        "1": "accountDBID",
                        "2": "teamId",
                        "3": "shipParamsId",
                        "4": "maxHealth",
                        "5": "shipId",
                        "6": "avatarId",
                        "7": "name"
                    },
                    "observer": {}
                }
            });
            std::fs::write(defs.join(file), def.to_string()).unwrap();
        }
        crate::import::Cfg {
            data,
            models,
            region: game::Region::Asia,
            opts: radar_core::fetch::Options::default(),
            personal: false,
            replays: Vec::new(),
            plans: None,
            blame: None,
            listing: Arc::new(Mutex::new(())),
            view_busy: Mutex::new(()),
        }
    }

    fn packet(kind: u32, time: f32, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(12 + payload.len());
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&kind.to_le_bytes());
        out.extend_from_slice(&time.to_bits().to_le_bytes());
        out.extend_from_slice(payload);
        out
    }

    enum PkVal<'a> {
        Int(i64),
        Bytes(&'a str),
    }

    fn pickle_roster(lists: &[&[&[(u8, PkVal<'_>)]]]) -> Vec<Vec<u8>> {
        lists
            .iter()
            .map(|players| {
                let mut out = vec![b']'];
                for entries in *players {
                    out.push(b']');
                    for (k, v) in *entries {
                        out.push(b'(');
                        out.push(b'K');
                        out.push(*k);
                        match v {
                            PkVal::Int(n) => {
                                out.push(0x8a);
                                out.push(8);
                                out.extend_from_slice(&n.to_le_bytes());
                            }
                            PkVal::Bytes(s) => {
                                out.push(b'T');
                                out.extend_from_slice(&(s.len() as u32).to_le_bytes());
                                out.extend_from_slice(s.as_bytes());
                            }
                        }
                        out.extend_from_slice(b"ta");
                    }
                    out.push(b'a');
                }
                out.push(b'.');
                out
            })
            .collect()
    }

    fn roster_packet(time: f32, players: &[&[(u8, PkVal<'_>)]], bots: &[&[(u8, PkVal<'_>)]]) -> Vec<u8> {
        let blobs = pickle_roster(&[players, bots, &[]]);
        let mut data = vec![0u8; 9];
        data.extend_from_slice(&0u32.to_le_bytes());
        for blob in blobs {
            data.extend_from_slice(&(blob.len() as u32).to_le_bytes());
            data.extend_from_slice(&blob);
        }
        packet(live::lesta::ROSTER, time, &data)
    }

    fn base_avatar_packet(time: f32, avatar_id: i32) -> Vec<u8> {
        let mut data = Vec::new();
        data.extend_from_slice(&avatar_id.to_le_bytes());
        data.extend_from_slice(&0i16.to_le_bytes());
        data.extend_from_slice(&0u32.to_le_bytes());
        packet(0x0, time, &data)
    }

    fn battle_logic_packet(time: f32, stage: i32, duration: i32, left: i32) -> Vec<u8> {
        let mut state = Vec::new();
        state.push(4u8);
        for (idx, val) in [(0u8, stage), (1u8, duration), (2u8, left)] {
            state.push(idx);
            state.extend_from_slice(&val.to_le_bytes());
        }
        state.push(3u8);
        let mut data = Vec::new();
        data.extend_from_slice(&1i32.to_le_bytes());
        data.extend_from_slice(&2i16.to_le_bytes());
        data.extend_from_slice(&[0u8; 32]);
        data.extend_from_slice(&(state.len() as u32).to_le_bytes());
        data.extend_from_slice(&state);
        packet(0x5, time, &data)
    }

    fn results_packet(time: f32, body: &str) -> Vec<u8> {
        let mut data = Vec::with_capacity(4 + body.len());
        data.extend_from_slice(&(body.len() as u32).to_le_bytes());
        data.extend_from_slice(body.as_bytes());
        packet(0x22, time, &data)
    }

    fn standard_stream(
        ship_id: u64,
        bots: bool,
        results_json: Option<&str>,
    ) -> Vec<u8> {
        let me = [
            (0, PkVal::Int(1)),
            (1, PkVal::Int(ME_ACC)),
            (2, PkVal::Int(0)),
            (3, PkVal::Int(ship_id as i64)),
            (4, PkVal::Int(40_000)),
            (5, PkVal::Int(101)),
            (6, PkVal::Int(10)),
            (7, PkVal::Bytes("MePlayer")),
        ];
        let ally = [
            (0, PkVal::Int(2)),
            (1, PkVal::Int(ALLY_ACC)),
            (2, PkVal::Int(0)),
            (3, PkVal::Int(NORMAL_SHIP_U64 as i64)),
            (4, PkVal::Int(40_000)),
            (5, PkVal::Int(102)),
            (6, PkVal::Int(11)),
            (7, PkVal::Bytes("AllyPlayer")),
        ];
        let foe = [
            (0, PkVal::Int(3)),
            (1, PkVal::Int(if bots { -1 } else { FOE_ACC })),
            (2, PkVal::Int(1)),
            (3, PkVal::Int(NORMAL_SHIP_U64 as i64)),
            (4, PkVal::Int(40_000)),
            (5, PkVal::Int(201)),
            (6, PkVal::Int(12)),
            (7, PkVal::Bytes(if bots { ":Bot:" } else { "FoePlayer" })),
        ];
        let mut s = Vec::new();
        s.extend(base_avatar_packet(0.2, 10));
        if bots {
            s.extend(roster_packet(0.5, &[&me, &ally], &[&foe]));
        } else {
            s.extend(roster_packet(0.5, &[&me, &ally, &foe], &[]));
        }
        s.extend(battle_logic_packet(1.2, 0, 1200, 1140));
        s.extend(battle_logic_packet(2.2, 0, 1200, 1100));
        if let Some(res) = results_json {
            s.extend(results_packet(3.0, res));
        }
        s
    }

    fn write_replay_stub(path: &Path, raw_header: &Value, account: i64, arena_id: u64) {
        let hdr = raw_header.to_string();
        let ident = format!("{account}.{arena_id}");
        let mut out = REPLAY_MAGIC.to_vec();
        out.extend_from_slice(&3u32.to_le_bytes());
        for b in [hdr.as_bytes(), b"".as_slice(), ident.as_bytes()] {
            out.extend_from_slice(&(b.len() as u32).to_le_bytes());
            out.extend_from_slice(b);
        }
        out.extend_from_slice(&8u32.to_le_bytes());
        out.extend_from_slice(&8u32.to_le_bytes());
        out.extend_from_slice(&EMPTY_STREAM);
        std::fs::write(path, out).unwrap();
    }

    fn make_header(version: &str, mode: &str, ship_id: u64, foe_name: &str) -> Value {
        json!({
            "clientVersionFromXml": version,
            "clientVersionFromExe": version,
            "dateTime": DATE_TIME,
            "mapName": MAP_NAME,
            "mapDisplayName": MAP_NAME,
            "mapId": 1,
            "matchGroup": mode,
            "playersPerTeam": 12,
            "playerName": "MePlayer",
            "vehicles": [
                { "id": 101, "name": "MePlayer", "relation": 0, "shipId": ship_id },
                { "id": 102, "name": "AllyPlayer", "relation": 1, "shipId": NORMAL_SHIP_U64 },
                { "id": 201, "name": foe_name, "relation": 2, "shipId": NORMAL_SHIP_U64 }
            ]
        })
    }

    fn make_old_battle(mode: &str, region: &str, ship_id: &str, foe_name: &str) -> Value {
        json!({
            "mode": mode,
            "region": region,
            "map": MAP_NAME,
            "date_time": DATE_TIME,
            "win": { "margin": 0.54321 },
            "allies": {
                "players": [
                    {
                        "name": "MePlayer",
                        "account_id": ME_ACC.to_string(),
                        "is_self": true,
                        "status": "ready",
                        "ship": { "id": ship_id, "tier": 10, "kind": "Cruiser" },
                        "score": 1200.0,
                        "overall": { "battles": 1000 }
                    },
                    {
                        "name": "AllyPlayer",
                        "account_id": ALLY_ACC.to_string(),
                        "is_self": false,
                        "status": "ready",
                        "ship": { "id": NORMAL_SHIP, "tier": 10, "kind": "Cruiser" },
                        "score": 1100.0,
                        "overall": { "battles": 500 }
                    }
                ]
            },
            "enemies": {
                "players": [
                    {
                        "name": foe_name,
                        "account_id": FOE_ACC.to_string(),
                        "is_self": false,
                        "status": "ready",
                        "ship": { "id": NORMAL_SHIP, "tier": 10, "kind": "Cruiser" },
                        "score": 1000.0,
                        "overall": { "battles": 500 }
                    }
                ]
            }
        })
    }

    fn wg_results(mode_code: i64, foe_acc: i64, foe_name: &str, ship_id: u64) -> Value {
        let row = |acc: i64, name: &str, team: i64, sid: u64, dmg: u64, raw_xp: f64| {
            let mut r = vec![json!(0); 550];
            r[0] = json!(acc);
            r[1] = json!(name);
            r[6] = json!(team);
            r[7] = json!(sid);
            r[15] = json!(40_000);
            r[20] = json!(40_000);
            r[21] = json!(true);
            r[22] = json!(600.0);
            r[32] = json!(0);
            r[415] = json!(raw_xp);
            r[416] = json!(if team == 0 { (raw_xp * 1.5).round() as u64 } else { raw_xp as u64 });
            r[417] = json!({});
            r[420] = json!(0);
            r[422] = json!(0);
            r[438] = json!(dmg);
            Value::Array(r)
        };
        let mut common = vec![json!(0); 18];
        common[2] = json!(1_766_053_230u64);
        common[3] = json!(0);
        common[4] = json!(1);
        common[5] = json!(mode_code);
        common[8] = json!(600.0);
        common[15] = json!(0);
        let mut info = serde_json::Map::new();
        info.insert(ME_ACC.to_string(), row(ME_ACC, "MePlayer", 0, ship_id, 12_345, 1000.0));
        info.insert(ALLY_ACC.to_string(), row(ALLY_ACC, "AllyPlayer", 0, NORMAL_SHIP_U64, 23_456, 800.0));
        info.insert(foe_acc.to_string(), row(foe_acc, foe_name, 1, NORMAL_SHIP_U64, 34_567, 500.0));
        json!({
            "arenaUniqueID": ARENA_ID,
            "accountDBID": ME_ACC,
            "commonList": common,
            "playersPublicInfo": info
        })
    }

    fn lesta_results(ship_id: u64) -> Value {
        let row = |acc: i64, name: &str, team: i64, sid: u64, raw_xp: f64| {
            let mut r = vec![json!(0); 124];
            r[0] = json!(acc);
            r[1] = json!(name);
            r[6] = json!(team);
            r[7] = json!(sid);
            r[15] = json!(40_000);
            r[20] = json!(600.0);
            r[26] = json!(0);
            r[29] = json!(true);
            r[31] = json!(raw_xp);
            r[32] = json!(if team == 0 { (raw_xp * 1.5).round() as u64 } else { raw_xp as u64 });
            r[37] = json!(0);
            r[39] = json!(0);
            Value::Array(r)
        };
        let me_row = row(ME_ACC, "MePlayer", 0, ship_id, 1000.0);
        let mut full = me_row.as_array().unwrap().clone();
        full.resize(602, json!(0));
        full[127] = json!(45_678);
        full[562] = json!({});
        full[563] = json!({});
        let mut common = vec![json!(0); 21];
        common[2] = json!(1_766_053_230u64);
        common[3] = json!(0);
        common[4] = json!(1);
        common[5] = json!(0);
        common[8] = json!(600.0);
        let mut info = serde_json::Map::new();
        info.insert(ME_ACC.to_string(), me_row);
        info.insert(ALLY_ACC.to_string(), row(ALLY_ACC, "AllyPlayer", 0, NORMAL_SHIP_U64, 800.0));
        info.insert(FOE_ACC.to_string(), row(FOE_ACC, "FoePlayer", 1, NORMAL_SHIP_U64, 500.0));
        json!({
            "arenaUniqueID": ARENA_ID,
            "accountDBID": ME_ACC,
            "commonList": common,
            "playersPublicInfo": info,
            "fullDataList": full
        })
    }

    fn snapshot_tree(dir: &Path) -> Vec<(PathBuf, u64, Option<SystemTime>)> {
        let mut out = Vec::new();
        if !dir.exists() {
            return out;
        }
        let mut stack = vec![dir.to_path_buf()];
        while let Some(d) = stack.pop() {
            for entry in std::fs::read_dir(d).unwrap().flatten() {
                let p = entry.path();
                let meta = std::fs::symlink_metadata(&p).unwrap();
                if meta.is_dir() {
                    stack.push(p);
                } else {
                    out.push((p, meta.len(), meta.modified().ok()));
                }
            }
        }
        out.sort();
        out
    }

    fn staked_frame(sec: i64, p: f64, clock: f64, stake: &str) -> String {
        json!({
            "clock": clock,
            "live": {
                "stage": 0,
                "sec": sec,
                "p": p,
                "my_team": 0,
                "score": [0, 0],
                "zones": [],
                "players": [
                    { "account": ME_ACC, "damage": 0, "exact": true, "sunk": null, "blame": null, "credit": 0, "due": null, "ratio": null, "band": null },
                    { "account": ALLY_ACC, "damage": 0, "exact": false, "sunk": null, "blame": null, "credit": 0, "due": null, "ratio": null, "band": null },
                    { "account": FOE_ACC, "damage": 0, "exact": false, "sunk": null, "blame": null, "credit": 0, "due": null, "ratio": null, "band": null }
                ],
                "named": [null, null],
                "own": null,
                "risk": null,
                "alerts": [],
                "ship_weights": [],
                "zone_weights": [],
                "pulls": [],
                "divisions": []
            },
            "stake": stake
        })
        .to_string()
    }

    #[test]
    fn staked_log_preserves_head_and_staked_frame_digests_and_adds_schema1_and_settlement() {
        let root = TempDir::new("staked");
        let cfg = make_cfg(&root.0);
        let header = make_header(WG_VERSION, "pvp", NORMAL_SHIP_U64, "FoePlayer");
        let res = wg_results(0, FOE_ACC, "FoePlayer", NORMAL_SHIP_U64);
        let res_str = res.to_string();
        let stream = standard_stream(NORMAL_SHIP_U64, false, Some(&res_str));
        let replay = root.0.join(format!("{BATTLE_ID}_test.wowsreplay"));
        write_replay_stub(&replay, &header, ME_ACC, ARENA_ID);

        let battle = make_old_battle("pvp", "ASIA", NORMAL_SHIP, "FoePlayer");
        let battle_raw = battle.to_string();
        let seats_raw = r#"{"players":[{"account_id":"2000000001","extra_order":1,"sentinel":0.123456789}]}"#;
        let head_line = format!(r#"{{"battle":{battle_raw},"seats":{seats_raw}}}"#);
        let f0 = staked_frame(60, 0.612345, 1.2, "aabbcc");
        let closing = r#"{"stake":"ddeeff"}"#;
        let old_settled = r#"{"clock":2.2,"live":{"settled":true,"stage":3,"sec":null,"p":null,"players":[]}}"#;
        let old_log = format!("{head_line}\n{f0}\n{closing}\n{old_settled}\n");
        let old_trail = seal::trail(old_log.as_bytes()).unwrap();

        let packed = build_decoded(
            &cfg,
            &replay,
            BATTLE_ID,
            old_log.as_bytes(),
            &["pvp".into()],
            header.clone(),
            header,
            &stream,
            (ME_ACC.to_string(), ARENA_ID.to_string()),
            || false,
        )
        .unwrap()
        .expect("staked log should refresh");

        assert!(seal::closed(&packed));
        let unpacked = log_pack::unpack(&packed).unwrap();
        let new_head = std::str::from_utf8(unpacked.split(|&b| b == b'\n').next().unwrap()).unwrap();
        assert!(new_head.starts_with(head_line.strip_suffix('}').unwrap()));
        assert!(new_head.contains(seats_raw));

        let new_trail = seal::trail(&unpacked).unwrap();
        assert!(same_trail(&old_trail, &new_trail));

        let r = research::read(&unpacked).expect("schema 1 research readable");
        assert_eq!(r["battle_meta"]["schema_version"], 1);
        assert_eq!(r["battle_meta"]["source_kind"], "history_refresh");
        assert_eq!(r["quality"]["input_source"], "legacy_head");
        assert_eq!(r["quality"]["stake_source"], "original");
        assert!(r["battle_meta"]["model_version"].is_null());
        assert_eq!(r["results"]["result_source"], "commonList");

        let last: Value = serde_json::from_slice(
            unpacked.rsplit(|&b| b == b'\n').find(|l| !l.is_empty()).unwrap(),
        )
        .unwrap();
        assert_eq!(last["live"]["settled"], true);
        assert!(last.get("stake").is_none());
        assert!(last["research_labels"].is_string());
        assert_eq!(last["live"]["result"], "win");
        assert_eq!(last["live"]["players"][0]["damage"], 12_345);
        assert_eq!(last["live"]["players"][0]["xp"], 1000);
    }

    #[test]
    fn unstaked_log_builds_fresh_imported_replay_chain_without_retroactive_staking_or_forged_predictions() {
        let root = TempDir::new("unstaked");
        let cfg = make_cfg(&root.0);
        let header = make_header(WG_VERSION, "pvp", NORMAL_SHIP_U64, "FoePlayer");
        let res = wg_results(0, FOE_ACC, "FoePlayer", NORMAL_SHIP_U64);
        let res_str = res.to_string();
        let stream = standard_stream(NORMAL_SHIP_U64, false, Some(&res_str));
        let replay = root.0.join(format!("{BATTLE_ID}_test.wowsreplay"));
        write_replay_stub(&replay, &header, ME_ACC, ARENA_ID);

        let battle = make_old_battle("pvp", "ASIA", NORMAL_SHIP, "FoePlayer");
        let old_log = format!("{}\n", json!({ "battle": battle }));

        let packed = build_decoded(
            &cfg,
            &replay,
            BATTLE_ID,
            old_log.as_bytes(),
            &["pvp".into()],
            header.clone(),
            header,
            &stream,
            (ME_ACC.to_string(), ARENA_ID.to_string()),
            || false,
        )
        .unwrap()
        .expect("unstaked log should rebuild with fresh chain");

        assert!(seal::closed(&packed));
        let unpacked = log_pack::unpack(&packed).unwrap();
        let trail = seal::trail(&unpacked).unwrap();
        assert!(trail.closing.is_some());
        assert!(trail.frames.first().is_some_and(|f| f.stake.is_some()));

        let body_lines: Vec<Value> = unpacked
            .split(|&b| b == b'\n')
            .skip(1)
            .filter(|l| !l.is_empty())
            .map(|l| serde_json::from_slice(l).unwrap())
            .collect();
        let live_frames: Vec<&Value> = body_lines
            .iter()
            .filter(|v| v["live"].is_object() && v["live"]["settled"] != true)
            .collect();
        assert!(!live_frames.is_empty());
        for frame in live_frames {
            let live = &frame["live"];
            assert!(live["p"].is_null());
            assert!(live["m5"].is_null());
            assert!(live["risk"].is_null());
            assert!(live["own"].is_null());
            assert_eq!(live["alerts"], json!([]));
            assert_eq!(live["ship_weights"], json!([]));
            assert_eq!(live["zone_weights"], json!([]));
            assert_eq!(live["pulls"], json!([]));
            assert_eq!(live["divisions"], json!([]));
            for p in live["players"].as_array().into_iter().flatten() {
                assert!(p["blame"].is_null());
                assert!(p["due"].is_null());
                assert!(p["ratio"].is_null());
                assert!(p["band"].is_null());
            }
        }
        let last = body_lines.last().unwrap();
        assert_eq!(last["live"]["settled"], true);
        assert!(last["research_labels"].is_string());
    }

    #[test]
    fn broken_stake_chains_are_refused() {
        let root = TempDir::new("broken");
        let cfg = make_cfg(&root.0);
        let header = make_header(WG_VERSION, "pvp", NORMAL_SHIP_U64, "FoePlayer");
        let stream = standard_stream(NORMAL_SHIP_U64, false, None);
        let replay = root.0.join(format!("{BATTLE_ID}_test.wowsreplay"));
        write_replay_stub(&replay, &header, ME_ACC, ARENA_ID);
        let battle = make_old_battle("pvp", "ASIA", NORMAL_SHIP, "FoePlayer");
        let head = json!({ "battle": battle }).to_string();

        let cases = [
            format!("{head}\n{}\n", staked_frame(60, 0.5, 1.0, "aa")),
            format!("{head}\n{{\"stake\":\"aa\"}}\n"),
            format!(
                "{head}\n{}\n{}\n{{\"stake\":\"bb\"}}\n",
                json!({"clock": 1.0, "live": {"stage": 0, "sec": 60, "p": 0.5}}),
                staked_frame(70, 0.5, 2.0, "aa")
            ),
            format!("{head}\n{}\n{{\"stake\":\"bb\"}}\n", staked_frame(60, 0.5, 1.0, "")),
            format!("{head}\n{}\n{{\"stake\":\"\"}}\n", staked_frame(60, 0.5, 1.0, "aa")),
            format!(
                "{head}\n{}\n{{\"stake\":\"bb\"}}\n{{\"clock\":2.0,\"live\":{{\"settled\":true}},\"stake\":\"cc\"}}\n",
                staked_frame(60, 0.5, 1.0, "aa")
            ),
            format!("{head}\n{}\n{{\"stake\":\"bb\"}}\n", staked_frame(60, 0.5, 1.0, "zz")),
            format!(
                "{head}\n{}\n{{\"stake\":\"bb\"}}\n{}\n",
                staked_frame(60, 0.5, 1.0, "aa"),
                staked_frame(70, 0.5, 2.0, "cc")
            ),
            format!(
                "{}\n",
                json!({"battle": battle, "research": {"battle_meta": {"schema_version": 1}}})
            ),
            format!("{}\n", json!({"battle": battle, "research_replay": {}})),
        ];

        for (i, case) in cases.iter().enumerate() {
            let got = build_decoded(
                &cfg,
                &replay,
                BATTLE_ID,
                case.as_bytes(),
                &["pvp".into()],
                header.clone(),
                header.clone(),
                &stream,
                (ME_ACC.to_string(), ARENA_ID.to_string()),
                || false,
            )
            .unwrap();
            assert!(got.is_none(), "case {i} should be refused");
        }
    }

    #[test]
    fn mismatched_date_map_roster_self_and_already_schema1_return_none() {
        let root = TempDir::new("mismatch");
        let cfg = make_cfg(&root.0);
        let header = make_header(WG_VERSION, "pvp", NORMAL_SHIP_U64, "FoePlayer");
        let res = wg_results(0, FOE_ACC, "FoePlayer", NORMAL_SHIP_U64);
        let stream = standard_stream(NORMAL_SHIP_U64, false, Some(&res.to_string()));
        let replay = root.0.join(format!("{BATTLE_ID}_test.wowsreplay"));
        write_replay_stub(&replay, &header, ME_ACC, ARENA_ID);

        let base = make_old_battle("pvp", "ASIA", NORMAL_SHIP, "FoePlayer");
        let mut bad_date = base.clone();
        bad_date["date_time"] = json!("18.12.2026 10:20:31");
        let mut bad_map = base.clone();
        bad_map["map"] = json!("spaces/99_wrong");
        let mut bad_roster = base.clone();
        bad_roster["enemies"]["players"][0]["name"] = json!("WrongPlayer");
        let mut bad_self_acc = base.clone();
        bad_self_acc["allies"]["players"][0]["account_id"] = json!("2000000099");
        let mut self_on_enemy = base.clone();
        self_on_enemy["enemies"]["players"][0]["is_self"] = json!(true);
        let mut two_self = base.clone();
        two_self["allies"]["players"][1]["is_self"] = json!(true);

        let mut invalid_account = base.clone();
        invalid_account["allies"]["players"][0]["account_id"] = json!("18446744073709551616");
        let mut duplicate = base.clone();
        duplicate["enemies"]["players"][0]["account_id"] = json!(ME_ACC.to_string());
        let mut wrong_region = base.clone();
        wrong_region["region"] = json!("EU");
        let cases = [
            (BATTLE_ID, json!({"battle": invalid_account}), ident_pair(ME_ACC, ARENA_ID)),
            (BATTLE_ID, json!({"battle": duplicate}), ident_pair(ME_ACC, ARENA_ID)),
            (BATTLE_ID, json!({"battle": wrong_region}), ident_pair(ME_ACC, ARENA_ID)),
            (BATTLE_ID, json!({"battle": base, "private_notes": "never upload"}), ident_pair(ME_ACC, ARENA_ID)),
            (BATTLE_ID, json!({"battle": bad_date}), ident_pair(ME_ACC, ARENA_ID)),
            ("20261218_102031", json!({"battle": base}), ident_pair(ME_ACC, ARENA_ID)),
            (BATTLE_ID, json!({"battle": bad_map}), ident_pair(ME_ACC, ARENA_ID)),
            (BATTLE_ID, json!({"battle": bad_roster}), ident_pair(ME_ACC, ARENA_ID)),
            (BATTLE_ID, json!({"battle": bad_self_acc}), ident_pair(ME_ACC, ARENA_ID)),
            (BATTLE_ID, json!({"battle": self_on_enemy}), ident_pair(ME_ACC, ARENA_ID)),
            (BATTLE_ID, json!({"battle": two_self}), ident_pair(ME_ACC, ARENA_ID)),
            (BATTLE_ID, json!({"battle": base}), ident_pair(ME_ACC + 9, ARENA_ID)),
            (BATTLE_ID, json!({"battle": base}), ident_pair(ME_ACC, ARENA_ID + 1)),
            (
                BATTLE_ID,
                json!({"battle": base, "research": {"battle_meta": {"schema_version": 1}}}),
                ident_pair(ME_ACC, ARENA_ID),
            ),
        ];

        for (i, (id, head, ident)) in cases.into_iter().enumerate() {
            let log = format!("{head}\n");
            let got = build_decoded(
                &cfg,
                &replay,
                id,
                log.as_bytes(),
                &["pvp".into()],
                header.clone(),
                header.clone(),
                &stream,
                ident,
                || false,
            )
            .unwrap();
            assert!(got.is_none(), "mismatch case {i} should return None");
        }
    }

    fn ident_pair(account: i64, arena_id: u64) -> (String, String) {
        (account.to_string(), arena_id.to_string())
    }

    #[test]
    fn mode_enforcement_settlement_training_bot_random_and_test_ship_rules() {
        let root = TempDir::new("modes");
        let cfg = make_cfg(&root.0);
        let replay = root.0.join(format!("{BATTLE_ID}_test.wowsreplay"));

        let header = make_header(WG_VERSION, "pvp", NORMAL_SHIP_U64, "FoePlayer");
        write_replay_stub(&replay, &header, ME_ACC, ARENA_ID);
        let battle = make_old_battle("pvp", "ASIA", NORMAL_SHIP, "FoePlayer");
        let log = format!("{}\n", json!({ "battle": battle }));

        // 1. Mode not allowed.
        let res = wg_results(0, FOE_ACC, "FoePlayer", NORMAL_SHIP_U64);
        let stream = standard_stream(NORMAL_SHIP_U64, false, Some(&res.to_string()));
        assert!(build_decoded(
            &cfg,
            &replay,
            BATTLE_ID,
            log.as_bytes(),
            &["ranked".into()],
            header.clone(),
            header.clone(),
            &stream,
            ident_pair(ME_ACC, ARENA_ID),
            || false,
        )
        .unwrap()
        .is_none());

        let training_res = wg_results(1, FOE_ACC, "FoePlayer", NORMAL_SHIP_U64);
        let training_stream = standard_stream(NORMAL_SHIP_U64, false, Some(&training_res.to_string()));
        assert!(build_decoded(
            &cfg,
            &replay,
            BATTLE_ID,
            log.as_bytes(),
            &["pvp".into()],
            header.clone(),
            header.clone(),
            &training_stream,
            ident_pair(ME_ACC, ARENA_ID),
            || false,
        )
        .unwrap()
        .is_none());

        // 3. Bot-filled random (name + decoded list==1).
        let bot_header = make_header(WG_VERSION, "pvp", NORMAL_SHIP_U64, ":Bot:");
        write_replay_stub(&replay, &bot_header, ME_ACC, ARENA_ID);
        let bot_battle = make_old_battle("pvp", "ASIA", NORMAL_SHIP, ":Bot:");
        let bot_log = format!("{}\n", json!({ "battle": bot_battle }));
        let bot_res = wg_results(0, -1, ":Bot:", NORMAL_SHIP_U64);
        let bot_stream = standard_stream(NORMAL_SHIP_U64, true, Some(&bot_res.to_string()));
        assert!(build_decoded(
            &cfg,
            &replay,
            BATTLE_ID,
            bot_log.as_bytes(),
            &["pvp".into()],
            bot_header.clone(),
            bot_header,
            &bot_stream,
            ident_pair(ME_ACC, ARENA_ID),
            || false,
        )
        .unwrap()
        .is_none());

        // 4. Bot row only in results.
        let bot_res_only = wg_results(0, -5, "FoePlayer", NORMAL_SHIP_U64);
        let bot_res_stream = standard_stream(NORMAL_SHIP_U64, false, Some(&bot_res_only.to_string()));
        write_replay_stub(&replay, &header, ME_ACC, ARENA_ID);
        assert!(build_decoded(
            &cfg,
            &replay,
            BATTLE_ID,
            log.as_bytes(),
            &["pvp".into()],
            header.clone(),
            header,
            &bot_res_stream,
            ident_pair(ME_ACC, ARENA_ID),
            || false,
        )
        .unwrap()
        .is_none());

        // 5. WG self test/unknown ship is refused.
        let wg_test_header = make_header(WG_VERSION, "pvp", UNKNOWN_SHIP_U64, "FoePlayer");
        write_replay_stub(&replay, &wg_test_header, ME_ACC, ARENA_ID);
        let wg_test_battle = make_old_battle("pvp", "ASIA", UNKNOWN_SHIP, "FoePlayer");
        let wg_test_log = format!("{}\n", json!({ "battle": wg_test_battle }));
        let wg_test_res = wg_results(0, FOE_ACC, "FoePlayer", UNKNOWN_SHIP_U64);
        let wg_test_stream = standard_stream(UNKNOWN_SHIP_U64, false, Some(&wg_test_res.to_string()));
        assert!(build_decoded(
            &cfg,
            &replay,
            BATTLE_ID,
            wg_test_log.as_bytes(),
            &["pvp".into()],
            wg_test_header.clone(),
            wg_test_header,
            &wg_test_stream,
            ident_pair(ME_ACC, ARENA_ID),
            || false,
        )
        .unwrap()
        .is_none());

        // 6. Lesta self unknown ship is NOT filtered.
        let lesta_replay = root.0.join(format!("{BATTLE_ID}_lesta.korablireplay"));
        let lesta_header = make_header(LESTA_VERSION, "pvp", UNKNOWN_SHIP_U64, "FoePlayer");
        write_replay_stub(&lesta_replay, &lesta_header, ME_ACC, ARENA_ID);
        let lesta_battle = make_old_battle("pvp", "RU", UNKNOWN_SHIP, "FoePlayer");
        let lesta_log = format!("{}\n", json!({ "battle": lesta_battle }));
        let lesta_res = lesta_results(UNKNOWN_SHIP_U64);
        let lesta_stream = standard_stream(UNKNOWN_SHIP_U64, false, Some(&lesta_res.to_string()));
        let got = build_decoded(
            &cfg,
            &lesta_replay,
            BATTLE_ID,
            lesta_log.as_bytes(),
            &["pvp".into()],
            lesta_header.clone(),
            lesta_header,
            &lesta_stream,
            ident_pair(ME_ACC, ARENA_ID),
            || false,
        )
        .unwrap();
        assert!(got.is_some(), "Lesta unknown ship must not be filtered");
    }

    #[test]
    fn operation_pve_uses_operation_results_and_puts_labels_in_research_without_settled_frame() {
        let root = TempDir::new("pve");
        let cfg = make_cfg(&root.0);
        let header = make_header(WG_VERSION, "pve", NORMAL_SHIP_U64, "FoePlayer");
        let res = wg_results(6, FOE_ACC, "FoePlayer", NORMAL_SHIP_U64);
        let pad = "x".repeat(800);
        let body = res.to_string().replacen('{', &format!("{{\"buildings\":\"{pad}\","), 1);
        assert!(body.find("\"arenaUniqueID\"").unwrap() > 300);
        let stream = standard_stream(NORMAL_SHIP_U64, false, Some(&body));
        assert!(live::replay::results(&stream).is_none());
        assert!(research::operation_results(&stream).is_some());

        let replay = root.0.join(format!("{BATTLE_ID}_op.wowsreplay"));
        write_replay_stub(&replay, &header, ME_ACC, ARENA_ID);
        let battle = make_old_battle("pve", "ASIA", NORMAL_SHIP, "FoePlayer");
        let old_log = format!("{}\n", json!({ "battle": battle }));

        let packed = build_decoded(
            &cfg,
            &replay,
            BATTLE_ID,
            old_log.as_bytes(),
            &["pve".into()],
            header.clone(),
            header,
            &stream,
            ident_pair(ME_ACC, ARENA_ID),
            || false,
        )
        .unwrap()
        .expect("operation pve should refresh");

        let unpacked = log_pack::unpack(&packed).unwrap();
        let last: Value = serde_json::from_slice(
            unpacked.rsplit(|&b| b == b'\n').find(|l| !l.is_empty()).unwrap(),
        )
        .unwrap();
        assert!(last["live"]["settled"] != true);
        let r = research::read(&unpacked).unwrap();
        assert_eq!(r["results"]["result_source"], "commonList");
        assert_eq!(r["battle_meta"]["match_group"], "pve");
    }

    #[test]
    fn cancellation_and_no_filesystem_writes() {
        let root = TempDir::new("cancel");
        let cfg = make_cfg(&root.0);
        let replay_dir = root.0.join("replays");
        std::fs::create_dir_all(&replay_dir).unwrap();
        let header = make_header(WG_VERSION, "pvp", NORMAL_SHIP_U64, "FoePlayer");
        let res = wg_results(0, FOE_ACC, "FoePlayer", NORMAL_SHIP_U64);
        let mut stream = standard_stream(NORMAL_SHIP_U64, false, Some(&res.to_string()));
        // Append enough packets to cross CANCEL_EVERY during mid-stream feeding.
        for i in 0..(CANCEL_EVERY * 2 + 10) {
            stream.extend(battle_logic_packet(3.0 + i as f32 * 0.01, 0, 1200, 1000));
        }
        let replay = replay_dir.join(format!("{BATTLE_ID}_test.wowsreplay"));
        write_replay_stub(&replay, &header, ME_ACC, ARENA_ID);
        let battle = make_old_battle("pvp", "ASIA", NORMAL_SHIP, "FoePlayer");
        let old_log = format!("{}\n", json!({ "battle": battle }));

        // Immediate cancellation.
        let err = build_decoded(
            &cfg,
            &replay,
            BATTLE_ID,
            old_log.as_bytes(),
            &["pvp".into()],
            header.clone(),
            header.clone(),
            &stream,
            ident_pair(ME_ACC, ARENA_ID),
            || true,
        )
        .unwrap_err();
        assert!(err.to_string().contains("cancelled"));

        // Mid-stream cancellation.
        let calls = AtomicUsize::new(0);
        let err = build_decoded(
            &cfg,
            &replay,
            BATTLE_ID,
            old_log.as_bytes(),
            &["pvp".into()],
            header.clone(),
            header.clone(),
            &stream,
            ident_pair(ME_ACC, ARENA_ID),
            || calls.fetch_add(1, Ordering::Relaxed) >= 3,
        )
        .unwrap_err();
        assert!(err.to_string().contains("cancelled"));

        // No filesystem writes during a successful refresh.
        let before_data = snapshot_tree(&cfg.data);
        let before_replays = snapshot_tree(&replay_dir);
        let packed = build_decoded(
            &cfg,
            &replay,
            BATTLE_ID,
            old_log.as_bytes(),
            &["pvp".into()],
            header.clone(),
            header,
            &stream,
            ident_pair(ME_ACC, ARENA_ID),
            || false,
        )
        .unwrap();
        assert!(packed.is_some());
        assert_eq!(snapshot_tree(&cfg.data), before_data);
        assert_eq!(snapshot_tree(&replay_dir), before_replays);
    }

    #[test]
    #[ignore = "opt-in local test: set RADAR_REFRESH_REPLAY, RADAR_REFRESH_LOG, RADAR_REFRESH_MODELS (optional RADAR_REFRESH_DATA)"]
    fn real_local_history_refresh_opt_in() {
        let replay = PathBuf::from(std::env::var_os("RADAR_REFRESH_REPLAY").unwrap());
        let log_path = PathBuf::from(std::env::var_os("RADAR_REFRESH_LOG").unwrap());
        let models = PathBuf::from(std::env::var_os("RADAR_REFRESH_MODELS").unwrap());
        let data = std::env::var_os("RADAR_REFRESH_DATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| models.parent().unwrap_or(Path::new(".")).to_path_buf());
        let raw_log = std::fs::read(&log_path).unwrap();
        let old = if log_path.extension().and_then(|e| e.to_str()) == Some("pack") {
            log_pack::unpack(&raw_log).unwrap()
        } else {
            raw_log
        };
        let first: Value = serde_json::from_slice(old.split(|&b| b == b'\n').next().unwrap()).unwrap();
        let id = replay
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.get(..15))
            .filter(|s| history::is_id(s))
            .map(str::to_owned)
            .or_else(|| {
                first["battle"]["date_time"]
                    .as_str()
                    .and_then(crate::serve::parse_replay_stamp)
            })
            .unwrap();
        let cfg = crate::import::Cfg {
            data,
            models,
            region: game::Region::Asia,
            opts: radar_core::fetch::Options::default(),
            personal: false,
            replays: Vec::new(),
            plans: None,
            blame: None,
            listing: Arc::new(Mutex::new(())),
            view_busy: Mutex::new(()),
        };
        let modes: Vec<String> = upload::MODES.iter().map(|m| (*m).to_owned()).collect();
        let packed = build(&cfg, &replay, &id, &old, &modes, || false)
            .unwrap()
            .expect("real replay refresh should succeed");
        assert!(seal::closed(&packed));
        let unpacked = log_pack::unpack(&packed).unwrap();
        let r = research::read(&unpacked).unwrap();
        assert_eq!(r["battle_meta"]["schema_version"], 1);
        assert_eq!(r["battle_meta"]["source_kind"], "history_refresh");
    }
}
