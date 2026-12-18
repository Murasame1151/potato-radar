//! A battle log as the upload seal (`radar_seal_sys`, a library apart from the win module) takes it: what of the log
//! crosses into it is spelled out by the types there, and read out of the log here.
use radar_seal_sys::{Battle, BattleIdentity, LoggedFrame, PackedLog, Seat, SealedPack, Side};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub use radar_seal_sys::{ClosingStake, Origin, Stake, Stakes};

/// None when this build cannot seal (no key in the library) or the system gave no randomness.
pub fn seal(pack: &[u8]) -> Option<SealedPack> {
    radar_seal_sys::seal(PackedLog(pack))
}

/// The battle of a log's first line (`BattleView`, which keeps these whatever stats come in later), as its stakes are
/// bound to it.
pub fn identity(battle: &Value) -> BattleIdentity {
    let seats = [(Side::Allies, "allies"), (Side::Enemies, "enemies")]
        .into_iter()
        .flat_map(|(side, team)| battle[team]["players"].as_array().into_iter().flatten().map(move |p| Seat { side, player_name: p["name"].as_str().unwrap_or_default(), ship_id: p["ship"]["id"].as_str().unwrap_or_default() }))
        .collect();
    Battle { map: battle["map"].as_str().unwrap_or_default(), started_local_time: battle["date_time"].as_str().unwrap_or_default(), seats }.identity()
}

/// What the stakes take of a frame's line, read back from its text as the log keeps it.
pub fn logged_frame(line: &Value) -> LoggedFrame {
    let live = &line["live"];
    LoggedFrame { line_digest: digest(line), battle_second: live["sec"].as_i64(), stage: live["stage"].as_i64(), win_chance: live["p"].as_f64() }
}

/// What a stake takes of a logged line: the same before the log is packed and after (`log_pack::canonical`).
pub fn digest(line: &Value) -> [u8; 32] {
    let mut bytes = Vec::new();
    crate::log_pack::canonical(line, &mut String::new(), &mut bytes);
    Sha256::digest(&bytes).into()
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    s.len().is_multiple_of(2).then_some(())?;
    (0..s.len() / 2).map(|i| u8::from_str_radix(s.get(i * 2..i * 2 + 2)?, 16).ok()).collect()
}

/// One frame of a log as its stakes took it.
pub struct Staked {
    pub frame: LoggedFrame,
    /// The stake its line carries.
    pub stake: Option<Vec<u8>>,
}

/// A log laid out for checking its stakes.
pub struct Trail {
    pub identity: BattleIdentity,
    pub frames: Vec<Staked>,
    pub closing: Option<Vec<u8>>,
}

/// The frames of a log (JSONL, as `history` reads it) with their stakes. The settled frame `Settler` adds is no frame
/// the module saw and is passed over wherever it is; anything else but a frame or the one closing stake after the last
/// frame is an error.
pub fn trail(log: &[u8]) -> anyhow::Result<Trail> {
    let mut lines = log.split(|b| *b == b'\n').filter(|l| !l.is_empty());
    let first: Value = serde_json::from_slice(lines.next().unwrap_or_default())?;
    let mut trail = Trail { identity: identity(&first["battle"]), frames: Vec::new(), closing: None };
    for (n, line) in lines.enumerate() {
        let line: Value = serde_json::from_slice(line)?;
        let stake = line.get("stake").map(|s| s.as_str().and_then(unhex).ok_or_else(|| anyhow::anyhow!("第 {} 帧的桩不是十六进制", n + 1))).transpose()?;
        let live = &line["live"];
        match (live.is_object(), stake) {
            (true, _) if live["settled"] == true => {}
            (true, stake) => {
                anyhow::ensure!(trail.closing.is_none(), "收尾的桩后面还有帧");
                trail.frames.push(Staked { frame: logged_frame(&line), stake });
            }
            (false, Some(stake)) if line.as_object().is_some_and(|o| o.len() == 1) && trail.closing.is_none() => trail.closing = Some(stake),
            _ => anyhow::bail!("第 {} 帧既不是实况也不是收尾的桩", n + 1),
        }
    }
    Ok(trail)
}

/// The pack has the stakes of a whole battle, from its first frame to a closing stake: only such a log can be opened
pub fn closed(pack: &[u8]) -> bool {
    crate::log_pack::unpack(pack).ok().and_then(|log| trail(&log).ok()).is_some_and(|t| t.closing.is_some() && t.frames.first().is_some_and(|f| f.stake.is_some()))
}
