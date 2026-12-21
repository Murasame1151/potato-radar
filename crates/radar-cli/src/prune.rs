//! One-off cleanup of bot-filled random battles and non-random personal-correction entries (`radar-cli prune-bots`).
use anyhow::{Context, Result};
use radar_core::live::replay;
use radar_core::plan_a::{personal, seat, Mode};
use radar_core::recent::{digest, store};
use radar_core::{arena, cache, history, own, recent, seen, ships};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

fn replay_arena(path: &Path) -> Option<(Value, Option<Value>)> {
    let (arena, stream) = replay::read(path).ok()?;
    let results = replay::results(&stream);
    Some((arena, results))
}

fn dirty_log_paths(logs_dir: &Path, dirty: &BTreeMap<String, String>) -> Vec<(String, PathBuf, String)> {
    let mut dirty_logs = Vec::new();
    if own::dir(logs_dir) {
        for (id, reason) in dirty {
            if !history::is_id(id) {
                continue;
            }
            for ext in ["jsonl", "pack"] {
                let p = logs_dir.join(format!("{id}.{ext}"));
                if own::file(&p) {
                    dirty_logs.push((id.clone(), p, reason.clone()));
                }
            }
        }
    }
    dirty_logs
}

fn mark_dirty_seen(battles: &[seen::Battle], dirty: &mut BTreeMap<String, String>) {
    for b in battles {
        if history::is_id(&b.id) && b.players.iter().any(|p| p.account <= 0) {
            dirty.entry(b.id.clone()).or_insert_with(|| "seen.jsonl has bot seat (account <= 0)".into());
        }
    }
}

fn mark_dirty_recent(bytes: &[u8], replay_by_id: &HashMap<String, PathBuf>, dirty: &mut BTreeMap<String, String>) {
    for line in bytes.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
        let Ok(r) = serde_json::from_slice::<recent::Row>(line) else { continue };
        if history::is_id(&r.id) && r.mode == "pvp" && !dirty.contains_key(&r.id) {
            if let Some(path) = replay_by_id.get(&r.id) {
                if let Some((a, _)) = replay_arena(path) {
                    if arena::random_json(&a) && arena::has_bots_json(&a) {
                        dirty.insert(r.id, "replay arena has bot seat".into());
                    }
                }
            }
        }
    }
}

/// One writer per data folder: a second serve would replace the first one's local API key.
/// The handle, not the presence of the empty file, keeps the lock until this process exits.
pub(crate) fn lock_data(data: &Path) -> Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;

    std::fs::create_dir_all(data)?;
    let path = data.join("serve.lock");
    anyhow::ensure!(own::absent(&path) || own::file(&path), "{} 不是普通文件", path.display());
    // Share read/write but not delete: the file cannot be replaced underneath a running server.
    let file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).share_mode(1 | 2).open(&path)?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(std::fs::TryLockError::WouldBlock) => anyhow::bail!("海猴通鉴后台服务仍在运行或正在清理数据，请先关闭同一数据目录的雷达或等待清理结束"),
        Err(std::fs::TryLockError::Error(e)) => Err(e).context("锁定雷达数据目录失败"),
    }
}

fn legacy_port() -> u16 {
    std::env::var("RADAR_PORT").ok().and_then(|s| s.parse().ok()).unwrap_or(5174)
}

// Pre-lock versions only: the old fixed port or explicit RADAR_PORT. Never probe a discovered port with the key.
fn serve_running(data: &Path, port: u16) -> bool {
    let key_path = data.join(crate::http::KEY_FILE);
    if !own::file(&key_path) {
        return false;
    }
    let Ok(key_raw) = std::fs::read_to_string(&key_path) else { return false };
    let key = key_raw.trim();
    if key.is_empty() {
        return false;
    }
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let Ok(mut conn) = TcpStream::connect_timeout(&addr, Duration::from_millis(200)) else { return false };
    let _ = conn.set_read_timeout(Some(Duration::from_millis(500)));
    let _ = conn.set_write_timeout(Some(Duration::from_millis(500)));
    let req = format!(
        "POST {} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://tauri.localhost\r\n{}: {key}\r\nContent-Length: 0\r\n\r\n",
        crate::http::LAYOUT,
        crate::http::KEY_HEADER,
    );
    if conn.write_all(req.as_bytes()).is_err() {
        return false;
    }
    let mut reply = String::new();
    let _ = (&conn).take(512).read_to_string(&mut reply);
    reply.starts_with("HTTP/1.1 200") && reply.contains("不是布局")
}

pub(crate) fn run(data: &Path, game_dir: Option<&Path>, dry_run: bool) -> Result<()> {
    run_inner(data, game_dir, dry_run, Some(legacy_port()), || {})
}

fn run_inner(data: &Path, game_dir: Option<&Path>, dry_run: bool, serve_port: Option<u16>, before_delete: impl FnOnce()) -> Result<()> {
    let _lock = (!dry_run).then(|| lock_data(data)).transpose()?;
    if !dry_run {
        if let Some(port) = serve_port.filter(|&p| serve_running(data, p)) {
            anyhow::bail!("检测到海猴通鉴后台服务仍在运行（127.0.0.1:{port}），请先关闭程序后再执行 prune-bots");
        }
    }
    let mut replay_dirs = Vec::new();
    if let Some(g) = game_dir {
        replay_dirs.push(g.join("replays"));
    }
    replay_dirs.push(data.join("model").join("replays"));
    let mut replay_files = Vec::new();
    for dir in &replay_dirs {
        store::replays(dir, &mut replay_files);
    }
    let replay_by_id: HashMap<String, PathBuf> = replay_files
        .into_iter()
        .filter_map(|f| Some((store::replay_id(f.file_name()?.to_str()?)?.to_string(), f)))
        .collect();

    let mut dirty: BTreeMap<String, String> = BTreeMap::new();
    let seen_path = data.join(seen::FILE);
    let seen_battles = seen::read(&seen_path);
    mark_dirty_seen(&seen_battles, &mut dirty);

    let logs_dir = data.join("live-log");
    if own::dir(&logs_dir) {
        let mut log_ids: BTreeSet<String> = BTreeSet::new();
        for e in std::fs::read_dir(&logs_dir)?.flatten() {
            if !e.file_type().is_ok_and(|t| t.is_file()) {
                continue;
            }
            if let Some(id) = e.file_name().to_str().and_then(|n| n.strip_suffix(".jsonl").or(n.strip_suffix(".pack"))).filter(|id| history::is_id(id)) {
                log_ids.insert(id.to_owned());
            }
        }
        for id in log_ids {
            let Some(bytes) = history::read_log(&logs_dir, &id) else { continue };
            let Some(first) = bytes.split(|b| *b == b'\n').next() else { continue };
            let Ok(v) = serde_json::from_slice::<Value>(first) else { continue };
            let battle = &v["battle"];
            if battle["mode"].as_str() == Some("pvp") && history::battle_has_bots(battle) {
                dirty.entry(id).or_insert_with(|| "live-log pvp battle contains bot".into());
            }
        }
    }

    let recent_path = data.join("recent.jsonl");
    let recent_bytes = if own::absent(&recent_path) {
        None
    } else if !own::file(&recent_path) {
        eprintln!("跳过非普通文件 {}", recent_path.display());
        None
    } else {
        Some(std::fs::read(&recent_path)?)
    };
    if let Some(bytes) = &recent_bytes {
        mark_dirty_recent(bytes, &replay_by_id, &mut dirty);
    }

    if dry_run {
        println!("[dry-run] no files will be modified");
    }

    // 1. recent.jsonl
    if let Some(bytes) = &recent_bytes {
        let mut kept = Vec::new();
        let mut removed = Vec::new();
        let mut total = 0usize;
        for line in bytes.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
            total += 1;
            if let Ok(r) = serde_json::from_slice::<recent::Row>(line) {
                if !history::is_id(&r.id) {
                    removed.push((r.id, r.start, r.map, "invalid battle id".into()));
                    continue;
                }
                if r.mode == "pvp" {
                    if let Some(why) = dirty.get(&r.id) {
                        removed.push((r.id, r.start, r.map, why.clone()));
                        continue;
                    }
                }
            }
            kept.push(line);
        }
        println!("recent.jsonl: {} -> {} (remove {})", total, kept.len(), removed.len());
        for (id, start, map, why) in &removed {
            println!("  - {id} ({start}, {map}): {why}");
        }
        if !dry_run && !removed.is_empty() {
            let mut out = Vec::new();
            for line in kept {
                out.extend_from_slice(line);
                out.push(b'\n');
            }
            cache::replace(&recent_path, out).context("写 recent.jsonl 失败")?;
        }
    }

    // 2. seen.jsonl
    if own::file(&seen_path) {
        let bytes = std::fs::read(&seen_path)?;
        let mut kept = Vec::new();
        let mut removed = Vec::new();
        let mut total = 0usize;
        for line in bytes.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
            total += 1;
            if let Ok(b) = serde_json::from_slice::<seen::Battle>(line) {
                if !history::is_id(&b.id) {
                    removed.push((b.id, "invalid battle id".into()));
                    continue;
                }
                if b.players.iter().any(|p| p.account <= 0) || dirty.contains_key(&b.id) {
                    let why = dirty.get(&b.id).cloned().unwrap_or_else(|| "seen.jsonl has bot seat (account <= 0)".into());
                    removed.push((b.id, why));
                    continue;
                }
            }
            kept.push(line);
        }
        println!("seen.jsonl: {} -> {} (remove {})", total, kept.len(), removed.len());
        for (id, why) in &removed {
            println!("  - {id}: {why}");
        }
        if !dry_run && !removed.is_empty() {
            let mut out = Vec::new();
            for line in kept {
                out.extend_from_slice(line);
                out.push(b'\n');
            }
            cache::replace(&seen_path, out).context("写 seen.jsonl 失败")?;
        }
    }

    before_delete();

    // 3. live-log & history-results.json
    if dry_run {
        let dirty_logs = dirty_log_paths(&logs_dir, &dirty);
        println!("live-log: remove {} dirty files", dirty_logs.len());
        for (id, p, why) in &dirty_logs {
            println!("  - {id} ({}): {why}", p.display());
        }
    } else {
        let mut targets = Vec::new();
        if own::dir(&logs_dir) {
            for (id, why) in &dirty {
                if !history::is_id(id) {
                    continue;
                }
                for ext in ["jsonl", "pack"] {
                    let p = logs_dir.join(format!("{id}.{ext}"));
                    if own::file(&p) {
                        targets.push((id, p, why));
                    }
                }
            }
        }
        println!("live-log: remove {} dirty files", targets.len());
        for (id, p, why) in targets {
            println!("  - {id} ({}): {why}", p.display());
            match own::remove_file(&p) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::InvalidInput => {
                    eprintln!("跳过非普通文件 {}", p.display());
                }
                Err(e) => return Err(e).with_context(|| format!("删除 {} 失败", p.display())),
            }
        }
    }
    let results_path = data.join("history-results.json");
    if !dirty.is_empty() && own::file(&results_path) {
        let mut map = serde_json::from_slice::<serde_json::Map<String, Value>>(&std::fs::read(&results_path)?).context("读 history-results.json 失败")?;
        let before = map.len();
        for id in dirty.keys() {
            map.remove(id);
        }
        if map.len() != before {
            println!("history-results.json: {} -> {}", before, map.len());
            if !dry_run {
                cache::replace(&results_path, Value::Object(map).to_string()).context("写 history-results.json 失败")?;
            }
        }
    }

    // 4. personal-<account>.json
    let hyper = Mode::NoApi.hyper();
    let models = crate::models_dir(data);
    let catalog = ships::Catalog::load_for(Some(data.join("ships-extra.json")), false);
    let mut personals: Vec<(i64, PathBuf)> = std::fs::read_dir(data)?
        .flatten()
        .filter_map(|e| {
            if !e.file_type().is_ok_and(|t| t.is_file()) {
                return None;
            }
            let name = e.file_name().into_string().ok()?;
            let acc = personal::account_of(&name).and_then(|a| i64::try_from(a).ok())?;
            Some((acc, e.path()))
        })
        .collect();
    personals.sort_by_key(|(acc, _)| *acc);
    for (account, path) in personals {
        let p = personal::read(&path, hyper)?;
        let mut human_ids = BTreeSet::new();
        let mut learned_human = BTreeSet::new();
        let mut non_human_ids = BTreeSet::new();
        let mut missing = Vec::new();
        let mut non_human = Vec::new();
        for id in &p.pre.seen {
            let Some(rep) = replay_by_id.get(id) else {
                missing.push(id.clone());
                continue;
            };
            if let Some(info) = replay_arena(rep) {
                let (a, results) = info;
                if arena::human_random_json(&a) {
                    human_ids.insert(id.clone());
                    let passed = results.as_ref().is_none_or(|res| digest::row(&a, res, id).is_none())
                        || catalog.plays_test_ship(&a)
                        || seat::logged(data, id).is_some_and(|s| !crate::learn::own_known(&s));
                    if !passed {
                        learned_human.insert(id.clone());
                    }
                } else {
                    non_human_ids.insert(id.clone());
                    non_human.push((
                        id.clone(),
                        a["matchGroup"].as_str().unwrap_or("").to_string(),
                        a["playersPerTeam"].as_u64(),
                        arena::has_bots_json(&a),
                        a["mapName"].as_str().unwrap_or("").rsplit('/').next().unwrap_or("").to_string(),
                    ));
                }
            } else {
                missing.push(id.clone());
            }
        }
        let unknown_missing = missing.iter().filter(|id| !dirty.contains_key(*id)).count();
        let m5_dirty: Vec<&String> = p.m5.seen.iter().filter(|id| non_human_ids.contains(*id) || dirty.contains_key(*id)).collect();
        let pre_dirty_count = (p.pre.n_battles as usize).saturating_sub(learned_human.len() + unknown_missing);
        let needs_rebuild = pre_dirty_count > 0 || !m5_dirty.is_empty();
        println!(
            "{}: pre.n_battles={} (human replays={}, learned={}), m5.n_battles={} (dirty in m5={})",
            path.file_name().unwrap_or_default().to_string_lossy(),
            p.pre.n_battles,
            human_ids.len(),
            learned_human.len(),
            p.m5.n_battles,
            m5_dirty.len()
        );
        if needs_rebuild {
            for (id, mg, ppt, bots, map) in &non_human {
                if p.m5.seen.iter().any(|m| m == id) || (*mg == "pvp" && (*ppt != Some(12) || *bots)) || *mg == "training" {
                    println!("  - dirty candidate {id} ({map}, mode={mg}, playersPerTeam={ppt:?}, bots={bots}, in_m5={})", p.m5.seen.iter().any(|m| m == id));
                }
            }
            if !dry_run {
                if !missing.is_empty() {
                    eprintln!("{}: 缺 {} 份录像（如 {}），无法精确重算，跳过该账号", path.display(), missing.len(), missing[0]);
                    continue;
                }
                let missing_seats: Vec<&String> = learned_human.iter().filter(|id| seat::logged(data, id).is_none()).collect();
                if !missing_seats.is_empty() {
                    eprintln!("{}: 缺 {} 局开局战绩（如 {}），无法精确重算，跳过该账号", path.display(), missing_seats.len(), missing_seats[0]);
                    continue;
                }
                let seen_vec: Vec<String> = p.pre.seen.iter().cloned().collect();
                let rebuilt = crate::learn::rebuild_personal(account, &seen_vec, &replay_dirs, data, &models)?;
                personal::save(&rebuilt, &path).context("写个人修正失败")?;
                println!(
                    "  -> rebuilt {}: pre.n_battles={}, m5.n_battles={}",
                    path.file_name().unwrap_or_default().to_string_lossy(),
                    rebuilt.pre.n_battles,
                    rebuilt.m5.n_battles
                );
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn dry_run_leaves_files_untouched_and_prune_removes_only_bot_battles() {
        let root = std::env::temp_dir().join(format!("potato-radar-prune-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let logs = root.join("live-log");
        std::fs::create_dir_all(&logs).unwrap();

        let fixture: Value = serde_json::from_str(include_str!("../../radar-core/tests/fixtures/recent_rows.json")).unwrap();
        let mut clean_row = fixture["rows"][0].clone();
        clean_row["id"] = json!("20261216_100000");
        let mut dirty_row = fixture["rows"][0].clone();
        dirty_row["id"] = json!("20261216_110000");
        std::fs::write(root.join("recent.jsonl"), format!("{clean_row}\n{dirty_row}\n")).unwrap();

        let seen_clean = r#"{"id":"20261216_100000","win":true,"p":[[2007854337,1,1,500,10000,1,600]]}"#;
        let seen_dirty = r#"{"id":"20261216_110000","win":true,"p":[[-1000001,1,1,500,10000,1,600],[2007854337,1,0,400,8000,1,600]]}"#;
        std::fs::write(root.join(seen::FILE), format!("{seen_clean}\n{seen_dirty}\n")).unwrap();

        std::fs::write(logs.join("20261216_100000.jsonl"), "{\"battle\":{\"mode\":\"pvp\",\"allies\":{\"players\":[{\"name\":\"Player_01\",\"status\":\"ready\"}]}}}\n").unwrap();
        std::fs::write(logs.join("20261216_110000.jsonl"), "{\"battle\":{\"mode\":\"pvp\",\"allies\":{\"players\":[{\"name\":\":Bot_01:\",\"status\":\"bot\"}]}}}\n").unwrap();
        std::fs::write(root.join("history-results.json"), r#"{"20261216_100000":{"result":"win","duration":600},"20261216_110000":{"result":"loss","duration":500}}"#).unwrap();

        // Dry run keeps everything intact
        run(&root, None, true).unwrap();
        assert_eq!(std::fs::read_to_string(root.join("recent.jsonl")).unwrap().lines().count(), 2);
        assert_eq!(std::fs::read_to_string(root.join(seen::FILE)).unwrap().lines().count(), 2);
        assert!(logs.join("20261216_110000.jsonl").exists());

        // Real run removes only the bot-filled battle
        run(&root, None, false).unwrap();
        assert_eq!(std::fs::read_to_string(root.join("recent.jsonl")).unwrap().lines().count(), 1);
        assert_eq!(seen::read(&root.join(seen::FILE)).len(), 1);
        assert!(logs.join("20261216_100000.jsonl").exists());
        assert!(!logs.join("20261216_110000.jsonl").exists());
        let res: Value = serde_json::from_str(&std::fs::read_to_string(root.join("history-results.json")).unwrap()).unwrap();
        assert!(res.get("20261216_100000").is_some() && res.get("20261216_110000").is_none());

        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn prune_keeps_random_battle_with_human_ids_sniper() {
        let root = std::env::temp_dir().join(format!("potato-radar-prune-ids-sniper-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let logs = root.join("live-log");
        std::fs::create_dir_all(&logs).unwrap();

        let fixture: Value = serde_json::from_str(include_str!("../../radar-core/tests/fixtures/recent_rows.json")).unwrap();
        let mut row = fixture["rows"][0].clone();
        row["id"] = json!("20261216_120000");
        std::fs::write(root.join("recent.jsonl"), format!("{row}\n")).unwrap();

        let seen_row = r#"{"id":"20261216_120000","win":true,"p":[[2031646775,1,1,500,10000,1,600],[2031646776,1,0,400,8000,1,600]]}"#;
        std::fs::write(root.join(seen::FILE), format!("{seen_row}\n")).unwrap();

        let log_line = json!({
            "battle": {
                "mode": "pvp",
                "allies": {"players": [{"is_self": true, "account_id": "2031646775", "name": "IDS_SNIPER", "status": "ready"}]},
                "enemies": {"players": [{"account_id": "2031646776", "name": "EnemyHuman", "status": "ready"}]}
            }
        });
        std::fs::write(logs.join("20261216_120000.jsonl"), format!("{log_line}\n")).unwrap();
        std::fs::write(root.join("history-results.json"), r#"{"20261216_120000":{"result":"win","duration":600}}"#).unwrap();

        // T5: also exercise the model/replays + personal-rebuild path with an IDS_SNIPER random-battle replay.
        let replays = root.join("model").join("replays");
        std::fs::create_dir_all(&replays).unwrap();
        const EMPTY_STREAM: [u8; 8] = [0x77, 0x73, 0x6a, 0xe7, 0x42, 0xfc, 0xe1, 0x50];
        let arena_bytes = br#"{"clientVersionFromXml":"26,12,0,8873943","playerName":"IDS_SNIPER","vehicles":[{"id":1,"name":"IDS_SNIPER","relation":0,"shipId":4279154384},{"id":2,"name":"EnemyHuman","relation":2,"shipId":4279154384}],"matchGroup":"pvp","playersPerTeam":12}"#;
        let mut rep = vec![0x12, 0x32, 0x34, 0x11];
        rep.extend_from_slice(&2u32.to_le_bytes());
        for blk in [&arena_bytes[..], b"2031646775.12345"] {
            rep.extend_from_slice(&(blk.len() as u32).to_le_bytes());
            rep.extend_from_slice(blk);
        }
        rep.extend_from_slice(&8u32.to_le_bytes());
        rep.extend_from_slice(&8u32.to_le_bytes());
        rep.extend_from_slice(&EMPTY_STREAM);
        std::fs::write(replays.join("20261216_120000_ids_sniper.wowsreplay"), &rep).unwrap();

        let hyper = Mode::NoApi.hyper();
        let personal_file = personal::file(&root, 2031646775);
        let mut p = radar_model_sys::Personal::new(hyper);
        p.pre.seen = ["20261216_120000".to_string()].into_iter().collect();
        p.m5.seen = ["20261216_120000".to_string()].into_iter().collect();
        personal::save(&p, &personal_file).unwrap();

        run(&root, None, false).unwrap();

        assert_eq!(std::fs::read_to_string(root.join("recent.jsonl")).unwrap().lines().count(), 1);
        assert_eq!(seen::read(&root.join(seen::FILE)).len(), 1);
        assert!(logs.join("20261216_120000.jsonl").exists());
        let res: Value = serde_json::from_str(&std::fs::read_to_string(root.join("history-results.json")).unwrap()).unwrap();
        assert!(res.get("20261216_120000").is_some());
        let p_after = personal::read(&personal_file, hyper).unwrap();
        assert!(p_after.pre.seen.iter().any(|s| s == "20261216_120000"));
        assert!(p_after.m5.seen.iter().any(|s| s == "20261216_120000"));

        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn corrupt_replay_and_passed_human_replay_are_handled_correctly() {
        let root = std::env::temp_dir().join(format!("potato-radar-prune-l03-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let replays = root.join("model").join("replays");
        std::fs::create_dir_all(&replays).unwrap();
        // l03-11: corrupt replay returns None from replay_arena -> treated as missing, does not fail prune
        std::fs::write(replays.join("20261215_000001_corrupt.wowsreplay"), b"not a replay").unwrap();
        // l03-6: passed human replay (no results packet -> digest::row N/A -> passed) must NOT count as learned_human
        std::fs::write(replays.join("20261215_000002_human.wowsreplay"), include_bytes!("../tests/fixtures/one_sided_random.wowsreplay")).unwrap();
        let file = personal::file(&root, 7);
        let mut p = radar_model_sys::Personal::new(Mode::NoApi.hyper());
        p.pre.seen = ["20261215_000001", "20261215_000002"].into_iter().map(String::from).collect();
        p.pre.n_battles = 1;
        personal::save(&p, &file).unwrap();
        assert!(run(&root, None, false).is_ok());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn prune_rebuild_passes_unreadable_results_without_seats_and_continues() {
        assert!(Mode::NoApi.available(), "setup: no plan A model linked");
        let root = std::env::temp_dir().join(format!("potato-radar-prune-c10-3-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let replays = root.join("model").join("replays");
        std::fs::create_dir_all(&replays).unwrap();

        // Synthetic Lesta 124-column human random replay with results block and no seats
        const EMPTY_STREAM: [u8; 8] = [0x77, 0x73, 0x6a, 0xe7, 0x42, 0xfc, 0xe1, 0x50];
        let arena = br#"{"clientVersionFromXml":"26,12,0,8873943","playerName":"Player_01","vehicles":[{"id":1,"name":"Player_01","relation":0,"shipId":4279154384},{"id":2,"name":"Player_02","relation":2,"shipId":4279154384}],"matchGroup":"pvp","playersPerTeam":12}"#;
        let results = serde_json::to_vec(&json!({
            "arenaUniqueID": 1,
            "accountDBID": 2900000001u64,
            "commonList": [0, 0, 0, 0, 0, 0, 0, 0, 600],
            "playersPublicInfo": { "2900000001": vec![0; 124] },
        }))
        .unwrap();
        let mut lesta = vec![0x12, 0x32, 0x34, 0x11];
        lesta.extend_from_slice(&3u32.to_le_bytes());
        for blk in [&arena[..], &results[..], b"2900000001.12345"] {
            lesta.extend_from_slice(&(blk.len() as u32).to_le_bytes());
            lesta.extend_from_slice(blk);
        }
        lesta.extend_from_slice(&8u32.to_le_bytes());
        lesta.extend_from_slice(&8u32.to_le_bytes());
        lesta.extend_from_slice(&EMPTY_STREAM);
        std::fs::write(replays.join("20261215_000001_lesta124.korablireplay"), &lesta).unwrap();
        std::fs::write(replays.join("20261215_000002_bot.wowsreplay"), include_bytes!("../tests/fixtures/bot_padded_random.wowsreplay")).unwrap();

        let hyper = Mode::NoApi.hyper();
        let f1 = personal::file(&root, 2900000001);
        let mut p1 = radar_model_sys::Personal::new(hyper);
        p1.pre.seen = ["20261215_000001", "20261215_000002"].into_iter().map(String::from).collect();
        p1.pre.n_battles = 1;
        personal::save(&p1, &f1).unwrap();

        let f2 = personal::file(&root, 2900000002);
        let mut p2 = radar_model_sys::Personal::new(hyper);
        p2.pre.seen = ["20261215_000002"].into_iter().map(String::from).collect();
        p2.pre.n_battles = 1;
        personal::save(&p2, &f2).unwrap();

        run(&root, None, false).unwrap();

        let p1_after = personal::read(&f1, hyper).unwrap();
        let p2_after = personal::read(&f2, hyper).unwrap();
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(p1_after.pre.n_battles, 0);
        assert!(p1_after.pre.seen.iter().any(|s| s == "20261215_000001"));
        assert!(p1_after.pre.seen.iter().any(|s| s == "20261215_000002"));
        assert_eq!(p2_after.pre.n_battles, 0);
        assert!(p2_after.pre.seen.iter().any(|s| s == "20261215_000002"));
    }

    #[test]
    fn dirty_log_paths_skips_unvalidated_battle_ids() {
        let root = std::env::temp_dir().join(format!("potato-radar-prune-paths-{}", std::process::id()));
        let outside_dir = std::env::temp_dir().join(format!("potato-radar-prune-outside-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside_dir);
        let logs = root.join("live-log");
        std::fs::create_dir_all(logs.join("sub")).unwrap();
        std::fs::create_dir_all(&outside_dir).unwrap();

        std::fs::write(root.join("recent.jsonl"), "keep").unwrap();
        std::fs::write(root.join("recent.pack"), "keep").unwrap();
        let outside_stem = outside_dir.join("target");
        let outside_win = outside_stem.to_string_lossy().into_owned();
        let outside_slash = outside_win.replace('\\', "/");
        std::fs::write(format!("{outside_win}.jsonl"), "keep").unwrap();
        std::fs::write(format!("{outside_win}.pack"), "keep").unwrap();
        std::fs::write(logs.join("sub").join("20261216_110000.jsonl"), "keep").unwrap();
        std::fs::write(logs.join("20261216_110000.jsonl"), "dirty").unwrap();

        let long_suffix = format!("20261216_110000{}", "0".repeat(300));
        let long_name = "a".repeat(1024);
        let bad_ids = [
            "../recent",
            "..\\recent",
            "../../outside",
            outside_win.as_str(),
            outside_slash.as_str(),
            "C:20261216_110000",
            "\\recent",
            "/recent",
            r"\\server\share\recent",
            r"\\?\C:\Users\victim\important",
            "sub/20261216_110000",
            "sub\\20261216_110000",
            "20261216_110000/../../recent",
            "20261216_110000_extra",
            long_suffix.as_str(),
            long_name.as_str(),
            "",
            ".",
            "..",
        ];
        let mut dirty = BTreeMap::new();
        dirty.insert("20261216_110000".to_string(), "valid".to_string());
        for bad in bad_ids {
            dirty.insert(bad.to_string(), "evil".to_string());
        }

        let got = dirty_log_paths(&logs, &dirty);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0, "20261216_110000");
        assert_eq!(got[0].1, logs.join("20261216_110000.jsonl"));

        std::fs::remove_dir_all(&root).unwrap();
        std::fs::remove_dir_all(&outside_dir).unwrap();
    }

    #[test]
    fn prune_never_deletes_files_outside_live_log_from_crafted_seen() {
        let root = std::env::temp_dir().join(format!("potato-radar-prune-sec1-{}", std::process::id()));
        let outside_dir = std::env::temp_dir().join(format!("potato-radar-prune-sec1-out-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside_dir);
        let logs = root.join("live-log");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::create_dir_all(&outside_dir).unwrap();

        let outside_stem = outside_dir.join("victim");
        let outside_win = outside_stem.to_string_lossy().into_owned();
        std::fs::write(root.join("recent.jsonl"), "sibling jsonl").unwrap();
        std::fs::write(root.join("recent.pack"), "sibling pack").unwrap();
        std::fs::write(format!("{outside_win}.jsonl"), "outside jsonl").unwrap();
        std::fs::write(format!("{outside_win}.pack"), "outside pack").unwrap();
        std::fs::write(logs.join("20261216_110000.jsonl"), "{\"battle\":{\"mode\":\"pvp\"}}\n").unwrap();

        let long_suffix = format!("20261216_110000{}", "0".repeat(300));
        let crafted_ids = [
            "../recent",
            "..\\recent",
            outside_win.as_str(),
            r"\\server\share\recent",
            "C:20261216_110000",
            "sub/20261216_110000",
            long_suffix.as_str(),
            "20261216_110000",
        ];
        let mut seen_text = String::new();
        for id in crafted_ids {
            seen_text.push_str(&serde_json::to_string(&json!({"id": id, "win": true, "p": [[-1, 1, 1, 500, 10000, 1, 600]]})).unwrap());
            seen_text.push('\n');
        }
        std::fs::write(root.join(seen::FILE), seen_text).unwrap();

        run(&root, None, false).unwrap();

        assert!(!logs.join("20261216_110000.jsonl").exists(), "valid bot battle must still be pruned");
        assert_eq!(std::fs::read_to_string(root.join("recent.jsonl")).unwrap(), "sibling jsonl");
        assert_eq!(std::fs::read_to_string(root.join("recent.pack")).unwrap(), "sibling pack");
        assert_eq!(std::fs::read_to_string(format!("{outside_win}.jsonl")).unwrap(), "outside jsonl");
        assert_eq!(std::fs::read_to_string(format!("{outside_win}.pack")).unwrap(), "outside pack");

        std::fs::remove_dir_all(&root).unwrap();
        std::fs::remove_dir_all(&outside_dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn prune_does_not_follow_live_log_junction() {
        let root = std::env::temp_dir().join(format!("potato-radar-prune-junc-{}", std::process::id()));
        let outside = std::env::temp_dir().join(format!("potato-radar-prune-junc-out-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        let outside_file = outside.join("20261216_110000.jsonl");
        std::fs::write(&outside_file, "keep").unwrap();
        own::junction(&root.join("live-log"), &outside).unwrap();
        std::fs::write(
            root.join(seen::FILE),
            "{\"id\":\"20261216_110000\",\"win\":true,\"p\":[[-1000001,1,1,500,10000,1,600]]}\n",
        )
        .unwrap();

        run_inner(&root, None, false, None, || {}).unwrap();
        assert_eq!(std::fs::read_to_string(&outside_file).unwrap(), "keep");

        std::fs::remove_dir_all(&root).unwrap();
        std::fs::remove_dir_all(&outside).unwrap();
    }

    #[test]
    fn prune_skips_directory_named_as_dirty_log_and_finishes_later_steps() {
        let root = std::env::temp_dir().join(format!("potato-radar-prune-dirlog-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let logs = root.join("live-log");
        let replays = root.join("model").join("replays");
        std::fs::create_dir_all(logs.join("20261216_110000.jsonl")).unwrap();
        std::fs::create_dir_all(&replays).unwrap();
        std::fs::write(replays.join("20261216_110000_bot.wowsreplay"), include_bytes!("../tests/fixtures/bot_padded_random.wowsreplay")).unwrap();

        std::fs::write(
            root.join(seen::FILE),
            "{\"id\":\"20261216_110000\",\"win\":true,\"p\":[[-1000001,1,1,500,10000,1,600]]}\n",
        )
        .unwrap();
        std::fs::write(
            root.join("history-results.json"),
            r#"{"20261216_100000":{"result":"win","duration":600},"20261216_110000":{"result":"loss","duration":500}}"#,
        )
        .unwrap();

        let hyper = Mode::NoApi.hyper();
        let personal_file = personal::file(&root, 2900000001);
        let mut p = radar_model_sys::Personal::new(hyper);
        p.pre.seen = ["20261216_110000".to_string()].into_iter().collect();
        p.pre.n_battles = 1;
        personal::save(&p, &personal_file).unwrap();

        run_inner(&root, None, false, None, || {}).unwrap();

        assert!(own::dir(&logs.join("20261216_110000.jsonl")));
        let res: Value = serde_json::from_str(&std::fs::read_to_string(root.join("history-results.json")).unwrap()).unwrap();
        assert!(res.get("20261216_100000").is_some() && res.get("20261216_110000").is_none());
        let p_after = personal::read(&personal_file, hyper).unwrap();
        assert_eq!(p_after.pre.n_battles, 0);

        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn prune_deletes_pack_created_between_scan_and_delete() {
        let root = std::env::temp_dir().join(format!("potato-radar-prune-packrace-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let logs = root.join("live-log");
        std::fs::create_dir_all(&logs).unwrap();
        let jsonl = logs.join("20261216_110000.jsonl");
        let pack = logs.join("20261216_110000.pack");
        std::fs::write(&jsonl, "{\"battle\":{\"mode\":\"pvp\"}}\n").unwrap();
        std::fs::write(
            root.join(seen::FILE),
            "{\"id\":\"20261216_110000\",\"win\":true,\"p\":[[-1000001,1,1,500,10000,1,600]]}\n",
        )
        .unwrap();

        run_inner(&root, None, false, None, || {
            std::fs::remove_file(&jsonl).unwrap();
            std::fs::write(&pack, b"packed").unwrap();
        })
        .unwrap();
        assert!(!pack.exists());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn prune_checks_the_data_lock_without_a_port_and_holds_it_until_done() {
        let data = std::env::temp_dir().join(format!("potato-radar-prune-lock-{}", std::process::id()));
        std::fs::create_dir(&data).unwrap();
        let path = data.join("serve.lock");
        run_inner(&data, None, true, None, || {}).unwrap();
        assert!(!path.exists(), "dry-run must not create the lock");
        let file = std::fs::File::create_new(&path).unwrap();
        file.try_lock().unwrap();
        assert!(run_inner(&data, None, false, None, || {}).is_err(), "a running server must block prune on any port");
        run_inner(&data, None, true, None, || {}).unwrap();
        drop(file);

        let mut reached = false;
        run_inner(&data, None, false, None, || {
            reached = true;
            let file = std::fs::File::open(&path).unwrap();
            assert!(matches!(file.try_lock(), Err(std::fs::TryLockError::WouldBlock)));
        })
        .unwrap();
        assert!(reached);
        std::fs::File::open(&path).unwrap().try_lock().unwrap();
        own::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn prune_refuses_when_serve_is_running_for_same_data_dir() {
        let root = std::env::temp_dir().join(format!("potato-radar-prune-serve-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let logs = root.join("live-log");
        std::fs::create_dir_all(&logs).unwrap();
        let target = logs.join("20261216_110000.jsonl");
        std::fs::write(&target, "{\"battle\":{\"mode\":\"pvp\"}}\n").unwrap();
        std::fs::write(
            root.join(seen::FILE),
            "{\"id\":\"20261216_110000\",\"win\":true,\"p\":[[-1000001,1,1,500,10000,1,600]]}\n",
        )
        .unwrap();
        std::fs::write(root.join(crate::http::KEY_FILE), crate::http::key()).unwrap();

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            crate::http::http(
                listener,
                &std::sync::Mutex::new(crate::serve::Served::default()),
                |_| None,
                || (),
                |path, _| {
                    (path == crate::http::LAYOUT)
                        .then(|| Box::new(|| r#"{"error":"不是布局"}"#.to_string()) as crate::http::Job)
                },
            );
        });

        let err = run_inner(&root, None, false, Some(port), || {}).unwrap_err();
        assert!(err.to_string().contains("后台服务仍在运行"), "{err}");
        assert!(target.exists());
        assert!(run_inner(&root, None, true, Some(port), || {}).is_ok());

        std::fs::write(root.join(crate::http::KEY_FILE), "different-instance-key").unwrap();
        run_inner(&root, None, false, Some(port), || {}).unwrap();
        assert!(!target.exists());

        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn mark_dirty_seen_and_recent_reject_unvalidated_ids_and_prune_strips_them() {
        let root = std::env::temp_dir().join(format!("potato-radar-prune-58-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let bot_replay = root.join("bot.wowsreplay");
        std::fs::write(&bot_replay, include_bytes!("../tests/fixtures/bot_padded_random.wowsreplay")).unwrap();
        let mut replay_by_id = HashMap::new();
        replay_by_id.insert("..\\victim".to_string(), bot_replay.clone());
        replay_by_id.insert("20261216_120000".to_string(), bot_replay);

        let mut dirty = BTreeMap::new();
        mark_dirty_seen(
            &[
                seen::Battle {
                    id: r"..\victim".into(),
                    win: Some(true),
                    players: vec![seen::Player { account: -1, ship: 1, ally: true, xp: 0, damage: Some(0), rank: 1, life: 600 }],
                    uncounted: false,
                },
                seen::Battle {
                    id: "20261216_110000".into(),
                    win: Some(true),
                    players: vec![seen::Player { account: -1, ship: 1, ally: true, xp: 0, damage: Some(0), rank: 1, life: 600 }],
                    uncounted: false,
                },
            ],
            &mut dirty,
        );
        assert!(dirty.contains_key("20261216_110000"));
        assert!(!dirty.contains_key(r"..\victim"));

        let fixture: Value = serde_json::from_str(include_str!("../../radar-core/tests/fixtures/recent_rows.json")).unwrap();
        let mk_row = |id: &str| {
            let mut r = fixture["rows"][0].clone();
            r["id"] = json!(id);
            r["mode"] = json!("pvp");
            r
        };
        let recent_bytes = format!("{}\n{}\n", mk_row(r"..\victim"), mk_row("20261216_120000"));
        mark_dirty_recent(recent_bytes.as_bytes(), &replay_by_id, &mut dirty);
        assert!(dirty.contains_key("20261216_120000"));
        assert!(!dirty.contains_key(r"..\victim"));

        let data = root.join("data");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(root.join("victim.jsonl"), "keep").unwrap();
        std::fs::write(
            data.join("recent.jsonl"),
            format!("{}\n{}\n{}\n{}\n", mk_row("../victim"), mk_row(r"\\host\share\x"), mk_row("CON"), mk_row("20261216_100000")),
        )
        .unwrap();
        std::fs::write(
            data.join(seen::FILE),
            format!(
                "{}\n{}\n{}\n",
                json!({"id": r"..\victim", "win": true, "p": []}),
                json!({"id": "CON", "win": true, "p": []}),
                json!({"id": "20261216_100000", "win": true, "p": [[2007854337, 1, 1, 500, 10000, 1, 600]]}),
            ),
        )
        .unwrap();

        run_inner(&data, None, false, None, || {}).unwrap();

        assert_eq!(std::fs::read_to_string(root.join("victim.jsonl")).unwrap(), "keep");
        let kept_recent: Vec<Value> = std::fs::read_to_string(data.join("recent.jsonl"))
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(kept_recent.len(), 1);
        assert_eq!(kept_recent[0]["id"], "20261216_100000");

        let kept_seen: Vec<Value> = std::fs::read_to_string(data.join(seen::FILE))
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(kept_seen.len(), 1);
        assert_eq!(kept_seen[0]["id"], "20261216_100000");

        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn prune_ignores_non_canonical_personal_filenames() {
        let root = std::env::temp_dir().join(format!("potato-radar-prune-canon-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let hyper = Mode::NoApi.hyper();
        let mut p = radar_model_sys::Personal::new(hyper);
        p.pre.n_battles = 1;
        p.pre.pass("20261216_110000");
        for name in ["personal-+2900000001.json", "personal--1.json", "personal-0002900000001.json"] {
            personal::save(&p, &root.join(name)).unwrap();
        }
        std::fs::create_dir(root.join("personal-2900000002.json")).unwrap();

        run_inner(&root, None, false, None, || {}).unwrap();

        for name in ["personal-+2900000001.json", "personal--1.json", "personal-0002900000001.json"] {
            assert_eq!(personal::read(&root.join(name), hyper).unwrap().pre.n_battles, 1);
        }
        std::fs::remove_dir_all(&root).unwrap();
    }
}
