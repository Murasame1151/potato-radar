//! One-off cleanup of bot-filled random battles and non-random personal-correction entries (`radar-cli prune-bots`).
use anyhow::{Context, Result};
use radar_core::plan_a::{personal, Mode};
use radar_core::recent::store;
use radar_core::{arena, cache, game, history, recent, seen};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Read;
use std::path::{Path, PathBuf};

/// Reads block 0 (arena JSON) from a `.wowsreplay` file without reading or decrypting the packet stream.
fn replay_arena(path: &Path) -> Option<Value> {
    let mut f = std::fs::File::open(path).ok()?;
    let mut head = [0u8; 12];
    f.read_exact(&mut head).ok()?;
    if head[..4] != [0x12, 0x32, 0x34, 0x11] {
        return None;
    }
    let size = u32::from_le_bytes(head[8..12].try_into().unwrap()) as usize;
    if !(2..=(4 << 20)).contains(&size) {
        return None;
    }
    let mut buf = vec![0u8; size];
    f.read_exact(&mut buf).ok()?;
    serde_json::from_slice(&buf).ok()
}

pub(crate) fn run(data: &Path, game_dir: Option<&Path>, dry_run: bool) -> Result<()> {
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
    for b in &seen_battles {
        if b.players.iter().any(|p| p.account <= 0) {
            dirty.entry(b.id.clone()).or_insert_with(|| "seen.jsonl has bot seat (account <= 0)".into());
        }
    }

    let logs_dir = data.join("live-log");
    let mut dirty_logs: Vec<(String, PathBuf, String)> = Vec::new();
    if logs_dir.is_dir() {
        let mut log_ids: BTreeSet<String> = BTreeSet::new();
        for e in std::fs::read_dir(&logs_dir)?.flatten() {
            if let Some(id) = e.file_name().to_str().and_then(|n| n.strip_suffix(".jsonl").or(n.strip_suffix(".pack"))) {
                log_ids.insert(id.to_owned());
            }
        }
        for id in log_ids {
            let Some(bytes) = history::read_log(&logs_dir, &id) else { continue };
            let Some(first) = bytes.split(|b| *b == b'\n').next() else { continue };
            let Ok(v) = serde_json::from_slice::<Value>(first) else { continue };
            let battle = &v["battle"];
            if battle["mode"].as_str() == Some("pvp") && history::battle_has_bots(battle) {
                let reason = "live-log pvp battle contains bot".to_string();
                dirty.entry(id.clone()).or_insert_with(|| reason.clone());
                for ext in ["jsonl", "pack"] {
                    let p = logs_dir.join(format!("{id}.{ext}"));
                    if p.exists() {
                        dirty_logs.push((id.clone(), p, reason.clone()));
                    }
                }
            }
        }
    }

    let recent_path = data.join("recent.jsonl");
    let recent_bytes = match std::fs::read(&recent_path) {
        Ok(b) => Some(b),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    if let Some(bytes) = &recent_bytes {
        for line in bytes.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
            let Ok(r) = serde_json::from_slice::<recent::Row>(line) else { continue };
            if r.mode == "pvp" && !dirty.contains_key(&r.id) {
                if let Some(path) = replay_by_id.get(&r.id) {
                    if let Some(a) = replay_arena(path) {
                        if arena::random_json(&a) && arena::has_bots_json(&a) {
                            dirty.insert(r.id, "replay arena has bot seat".into());
                        }
                    }
                }
            }
        }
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
    if seen_path.exists() {
        let bytes = std::fs::read(&seen_path)?;
        let mut kept = Vec::new();
        let mut removed = Vec::new();
        let mut total = 0usize;
        for line in bytes.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
            total += 1;
            if let Ok(b) = serde_json::from_slice::<seen::Battle>(line) {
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

    // 3. live-log & history-results.json
    println!("live-log: remove {} dirty files", dirty_logs.len());
    for (id, p, why) in &dirty_logs {
        println!("  - {id} ({}): {why}", p.display());
        if !dry_run {
            let _ = std::fs::remove_file(p);
        }
    }
    let results_path = data.join("history-results.json");
    if !dirty_logs.is_empty() && results_path.exists() {
        if let Ok(mut map) = serde_json::from_slice::<serde_json::Map<String, Value>>(&std::fs::read(&results_path)?) {
            let before = map.len();
            for (id, _, _) in &dirty_logs {
                map.remove(id);
            }
            if map.len() != before {
                println!("history-results.json: {} -> {}", before, map.len());
                if !dry_run {
                    cache::replace(&results_path, Value::Object(map).to_string()).context("写 history-results.json 失败")?;
                }
            }
        }
    }

    // 4. personal-<account>.json
    let hyper = Mode::NoApi.hyper();
    let models = crate::models_dir(data);
    let mut personals: Vec<(i64, PathBuf)> = std::fs::read_dir(data)?
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let acc: i64 = name.strip_prefix("personal-")?.strip_suffix(".json")?.parse().ok()?;
            Some((acc, e.path()))
        })
        .collect();
    personals.sort_by_key(|(acc, _)| *acc);
    for (account, path) in personals {
        let p = personal::read(&path, hyper)?;
        let mut human_ids = BTreeSet::new();
        let mut missing = Vec::new();
        let mut non_human = Vec::new();
        for id in &p.pre.seen {
            let Some(rep) = replay_by_id.get(id) else {
                missing.push(id.clone());
                continue;
            };
            if let Some(a) = replay_arena(rep) {
                if arena::human_random_json(&a) {
                    human_ids.insert(id.clone());
                } else {
                    non_human.push((
                        id.clone(),
                        a["matchGroup"].as_str().unwrap_or("").to_string(),
                        a["playersPerTeam"].as_u64(),
                        arena::has_bots_json(&a),
                        a["mapName"].as_str().unwrap_or("").rsplit('/').next().unwrap_or("").to_string(),
                    ));
                }
            }
        }
        let m5_dirty: Vec<&String> = p.m5.seen.iter().filter(|id| !human_ids.contains(*id)).collect();
        let pre_dirty_count = (p.pre.n_battles as usize).saturating_sub(human_ids.len());
        let needs_rebuild = pre_dirty_count > 0 || !m5_dirty.is_empty();
        println!(
            "{}: pre.n_battles={} (human replays={}), m5.n_battles={} (dirty in m5={})",
            path.file_name().unwrap_or_default().to_string_lossy(),
            p.pre.n_battles,
            human_ids.len(),
            p.m5.n_battles,
            m5_dirty.len()
        );
        if needs_rebuild {
            for (id, mg, ppt, bots, map) in &non_human {
                if p.m5.seen.iter().any(|m| m == id) || (*mg == "pvp" && *ppt != Some(12) && *bots) {
                    println!("  - dirty candidate {id} ({map}, mode={mg}, playersPerTeam={ppt:?}, bots={bots}, in_m5={})", p.m5.seen.iter().any(|m| m == id));
                }
            }
            if !dry_run {
                if !missing.is_empty() {
                    anyhow::bail!("{}: 缺 {} 份录像（如 {}），无法精确重算", path.display(), missing.len(), missing[0]);
                }
                let fallback_region = game::Region::from_account(account).unwrap_or(game::Region::Asia);
                let seen_vec: Vec<String> = p.pre.seen.iter().cloned().collect();
                let rebuilt = crate::learn::rebuild_personal(account, &seen_vec, &replay_dirs, data, fallback_region, &models)?;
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
}
