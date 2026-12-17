//! sent, the way `serve` does it between battles, every mode ticked; the battles the server asks to have made again are
//! only named (making them takes `serve`'s import, `radar-cli`).
//!
//! RADAR_UPLOAD_DATA=<data folder; a relay-place.json there for a server of one's own> RADAR_UPLOAD_LOGS=<folder of
//! .pack> [RADAR_UPLOAD_REGISTER=1: each battle is registered first, as at its start]
//! cargo test -p radar-core --test pack_upload -- --ignored --nocapture
use radar_core::relay::Relay;
use radar_core::upload::{registration, Uploader, DONE_FILE, MODES};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[tokio::test]
#[ignore]
async fn every_pack_in_a_folder_goes_up() {
    let (data, logs) = match (std::env::var_os("RADAR_UPLOAD_DATA"), std::env::var_os("RADAR_UPLOAD_LOGS")) {
        (Some(d), Some(l)) => (PathBuf::from(d), PathBuf::from(l)),
        _ => return eprintln!("RADAR_UPLOAD_DATA and RADAR_UPLOAD_LOGS not set: skipped"),
    };
    let packs: Vec<PathBuf> = std::fs::read_dir(&logs).unwrap().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "pack")).collect();
    let relay = Arc::new(Relay::new(&data).unwrap());
    if std::env::var_os("RADAR_UPLOAD_REGISTER").is_some() {
        for p in &packs {
            let head = radar_core::log_pack::head(std::fs::read(p).unwrap().as_slice()).unwrap();
            let r = registration(&serde_json::from_slice(&head).unwrap(), "pvp", "asia").unwrap();
            eprintln!("{}: 登记 {} 人，本人 {}", p.display(), r.roster.len(), r.account);
            relay.register(r).await;
        }
    }
    let mut up = Uploader::new(&data, &logs, MODES.map(String::from).to_vec());
    let done = || std::fs::read_to_string(data.join(DONE_FILE)).unwrap_or_default().lines().count();
    let until = Instant::now() + Duration::from_secs(30 * packs.len() as u64 + 60);
    while (done() < packs.len() || !up.idle()) && Instant::now() < until {
        up.tick(&relay, "");
        while let Some(w) = up.take_wanted() {
            eprintln!("{}: 服务器要求复验", w.id);
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert_eq!(done(), packs.len(), "packs gone up");
}
