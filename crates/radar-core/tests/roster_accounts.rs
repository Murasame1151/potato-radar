//! Every player's account id, read from a replay's roster the way a battle reads the growing temp.wowsreplay.
//!
//! RADAR_TEST_REPLAY names the replay (a China server one checks the ids are in its range); else the newest one in
//! %LOCALAPPDATA%\potato-radar\model\replays, and without any the test is skipped.
use radar_core::live::{replay, Defs};
use std::path::PathBuf;

#[test]
fn every_player_has_an_account_id_from_the_first_part_of_the_stream() {
    let model = radar_core::data::dir().join("model");
    let file = std::env::var_os("RADAR_TEST_REPLAY").map(PathBuf::from).or_else(|| {
        let mut files: Vec<PathBuf> = std::fs::read_dir(model.join("replays")).ok()?.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "wowsreplay")).collect();
        files.sort_unstable();
        files.pop()
    });
    let Some(file) = file else { return };
    let (arena, stream) = replay::read(&file).unwrap();
    let defs = || Defs::load(&model.join("export").join("defs"), arena["clientVersionFromXml"].as_str().unwrap_or_default()).unwrap();
    let ids = replay::accounts(defs(), &stream);
    let parsed = radar_core::arena::parse_arena_bytes(&serde_json::to_vec(&arena).unwrap()).unwrap();
    let humans: Vec<&str> = parsed.vehicles.iter().filter(|v| !parsed.bot_vehicle(v)).map(|v| v.name.as_str()).collect();
    assert!(!humans.is_empty());
    for name in &humans {
        assert!(ids.get(*name).is_some_and(|e| e.human.is_some()), "{}: no account id for {name}", file.display());
    }
    // StreamerMode rewrites non-self nicknames in tempArenaInfo.json to Player_000.. while keeping vehicles[].id intact:
    // accounts_for still resolves every human's real account id under their anonymized seat name.
    let anonymized: Vec<_> = parsed
        .vehicles
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let mut v = v.clone();
            if v.relation != 0 && !parsed.bot_vehicle(&v) {
                v.name = format!("Player_{i:03}");
            }
            v
        })
        .collect();
    let by_id = replay::accounts_for(defs(), &stream, &anonymized);
    for (orig, anon) in parsed.vehicles.iter().zip(&anonymized).filter(|(v, _)| !parsed.bot_vehicle(v)) {
        assert_eq!(by_id.get(&anon.name), ids.get(&orig.name), "{}: id-based roster lookup missed {}", file.display(), orig.name);
    }
    // the roster comes with the first packets: a tenth of the stream has it all
    assert_eq!(replay::accounts(defs(), &stream[..stream.len() / 10]), ids);
    assert!(replay::accounts(defs(), &[]).is_empty());
    if arena["playerName"].as_str().is_some() && std::env::var("RADAR_TEST_CN").is_ok() {
        assert!(ids.values().filter_map(|e| e.human).all(|id| id >= 7_000_000_000), "China server accounts start at 7,000,000,000");
    }
}
