//! The packet stream: framing, following the game's growing `temp.wowsreplay`, and unwrapping a
use super::decoder::{Decoder, RawSnap};
use anyhow::{bail, Context, Result};
use blowfish::cipher::{generic_array::GenericArray, BlockDecrypt, KeyInit};
use std::collections::HashMap;
use std::io::Read;
use std::path::Path;

const MAGIC: [u8; 4] = [0x12, 0x32, 0x34, 0x11];
const KEY: [u8; 16] = [0x29, 0xB7, 0xC9, 0x09, 0x38, 0x3F, 0x84, 0x88, 0xFA, 0x98, 0xEC, 0x4E, 0x13, 0x19, 0x79, 0xFB];

pub struct Packet<'a> {
    pub kind: u32,
    /// Replay clock in seconds; starts at map load, not at battle start.
    pub time: f32,
    pub data: &'a [u8],
}

/// The packet at `*pos` (`u32 size, u32 type, f32 time, payload`), or None while it is not complete yet.
pub fn next_packet<'a>(buf: &'a [u8], pos: &mut usize) -> Option<Packet<'a>> {
    let head = buf.get(*pos..*pos + 12)?;
    let word = |i: usize| u32::from_le_bytes(head[i..i + 4].try_into().unwrap());
    let data = buf.get(*pos + 12..*pos + 12 + word(0) as usize)?;
    *pos += 12 + data.len();
    Some(Packet { kind: word(4), time: f32::from_bits(word(8)), data })
}

/// (arena JSON, packet stream) of a finished replay.
pub fn read(path: &Path) -> Result<(serde_json::Value, Vec<u8>)> {
    let b = std::fs::read(path).with_context(|| format!("读取失败: {}", path.display()))?;
    let word = |at: usize| b.get(at..at + 4).map(|w| u32::from_le_bytes(w.try_into().unwrap()) as usize).context("录像文件不完整");
    if b.get(..4) != Some(&MAGIC) {
        bail!("{} 不是 .wowsreplay 录像", path.display());
    }
    let mut off = 8;
    let mut arena = None;
    for _ in 0..word(4)? {
        let block = b.get(off + 4..off + 4 + word(off)?).context("录像文件不完整")?;
        arena.get_or_insert(block);
        off += 4 + block.len();
    }
    let arena = serde_json::from_slice(arena.context("录像里没有阵容块")?)?;
    // u32 raw size, u32 stream size, then 8-byte Blowfish-ECB blocks, each XORed with the previous plaintext
    let cipher: blowfish::Blowfish = KeyInit::new_from_slice(&KEY).map_err(|e| anyhow::anyhow!("{e}"))?;
    let mut data = b.get(off + 8..).context("录像文件不完整")?.to_vec();
    let mut prev = 0u64;
    for chunk in data.as_chunks_mut::<8>().0 {
        cipher.decrypt_block(GenericArray::from_mut_slice(chunk));
        prev ^= u64::from_le_bytes(*chunk);
        *chunk = prev.to_le_bytes();
    }
    let mut stream = Vec::new();
    flate2::read::ZlibDecoder::new(&data[..]).read_to_end(&mut stream).context("录像数据流解压失败")?;
    Ok((arena, stream))
}

/// The results packet of a finished replay. The client adds it only once the battle is over, even if the player left
pub fn results(stream: &[u8]) -> Option<serde_json::Value> {
    let mut pos = 0;
    while let Some(p) = next_packet(stream, &mut pos) {
        // match on content, not packet type: type ids move between client versions
        if p.data.get(4..6) != Some(b"{\"") || !p.data[..p.data.len().min(300)].windows(15).any(|w| w == b"\"arenaUniqueID\"") {
            continue;
        }
        let len = u32::from_le_bytes(p.data[..4].try_into().unwrap()) as usize;
        return serde_json::from_slice(p.data.get(4..4 + len)?).ok();
    }
    None
}

/// How the battle ended for the recording player: ("win" | "loss" | "draw", battle length in seconds).
pub fn outcome(results: &serde_json::Value) -> Option<(&'static str, u64)> {
    let winner = results["commonList"][3].as_i64()?; // -1 = draw
    let my_team = results["playersPublicInfo"][results["accountDBID"].to_string().trim_matches('"')][6].as_i64()?;
    let result = if winner == -1 { "draw" } else if winner == my_team { "win" } else { "loss" };
    Some((result, results["commonList"][8].as_f64()? as u64))
}

/// (columns of a player's row, the one with his damage) of client 15.11.
const DAMAGE_COLUMN: (usize, usize) = (550, 438);

/// Account -> damage dealt in the whole battle. `seen` = (account, damage) as the live feed had it, which is never more
/// than the real number: the column moves between client versions, and in rows of an unknown length it is the one
/// closest to `seen` among those that are nowhere below it, if it matches at least two players exactly. (741 replays of
/// None when no column fits.
pub fn final_damage(results: &serde_json::Value, seen: &[(i64, i64)]) -> Option<HashMap<i64, i64>> {
    let rows: HashMap<i64, &Vec<serde_json::Value>> = results["playersPublicInfo"].as_object()?.values().filter_map(|r| Some((r[0].as_i64()?, r.as_array()?))).collect();
    let seen: Vec<_> = seen.iter().filter_map(|(account, damage)| Some((*rows.get(account)?, *damage as f64))).collect();
    let columns = seen.first()?.0.len();
    // how far above `seen` everyone is in a column, None when somebody is below it (2 = rounding)
    let above = |c: usize| seen.iter().map(|(row, d)| row.get(c)?.as_f64().map(|v| v - d).filter(|v| *v >= -2.0)).collect::<Option<Vec<_>>>();
    let matches = |above: &[f64]| above.iter().zip(&seen).filter(|(v, (_, d))| v.abs() <= 1.0 && *d > 0.0).count() >= 2;
    let closest = || {
        let fits = (0..columns).filter_map(|c| Some((c, above(c).filter(|a| matches(a))?.iter().sum::<f64>())));
        fits.min_by(|a, b| a.1.total_cmp(&b.1)).map(|(c, _)| c)
    };
    let column = Some(DAMAGE_COLUMN.1).filter(|c| columns == DAMAGE_COLUMN.0 && above(*c).is_some()).or_else(closest)?;
    Some(rows.iter().filter_map(|(account, row)| Some((*account, row.get(column)?.as_f64()? as i64))).collect())
}

/// Account -> base experience, without the winners' bonus. Its column moves with the damage one and is found by what the
/// next column holds: the same for the losers, 1.5 times as much for the winners. (794 replays of four versions: always the
pub fn final_xp(results: &serde_json::Value) -> Option<HashMap<i64, i64>> {
    let winner = results["commonList"][3].as_i64()?;
    let rows: Vec<&Vec<serde_json::Value>> = results["playersPublicInfo"].as_object()?.values().filter_map(|r| r.as_array()).collect();
    let fits = |c: &usize| {
        let mut raised = 0;
        rows.iter().all(|row| {
            let Some((base, full)) = row.get(*c).and_then(|v| v.as_f64()).zip(row.get(c + 1).and_then(|v| v.as_f64())) else { return false };
            let won = row[6].as_i64() == Some(winner);
            raised += (won && base >= 10.0) as usize;
            base >= 0.0 && (full - base * if won { 1.5 } else { 1.0 }).abs() <= 1.01 // rounding
        }) && raised >= 2
    };
    let column = (7..rows.first()?.len()).find(fits)?;
    Some(rows.iter().filter_map(|row| Some((row[0].as_i64()?, row[column].as_f64()? as i64))).collect())
}

/// Account -> battle second he was sunk, None = survived. Also of those sunk after the player had left.
pub fn final_sunk(results: &serde_json::Value) -> HashMap<i64, Option<i64>> {
    let rows = results["playersPublicInfo"].as_object().into_iter().flat_map(|o| o.values());
    rows.filter_map(|r| Some((r[0].as_i64()?, if r[21].as_bool()? { None } else { Some(r[22].as_f64()? as i64) }))).collect()
}

/// Feeds a `Decoder` from a stream that arrives in pieces (the temp file while a battle runs).
pub struct Follower {
    pub decoder: Decoder,
    buf: Vec<u8>,
    /// Replay clock of the latest packet played.
    pub clock: f32,
    /// (`Decoder::samples`). Taken while the packets are played, so a stream read in one piece has them all.
    pub snaps: Vec<RawSnap>,
    next: f64,
}

const STEP: f64 = 10.0;

impl Follower {
    pub fn new(decoder: Decoder) -> Self {
        Self { decoder, buf: Vec::new(), clock: 0.0, snaps: Vec::new(), next: 0.0 }
    }

    /// Appends the bytes read since last time and plays every packet that is now complete; returns how many.
    /// A packet the decoder rejects is skipped, as the reference does.
    pub fn feed(&mut self, bytes: &[u8]) -> usize {
        self.buf.extend_from_slice(bytes);
        let (mut pos, mut n) = (0, 0);
        while let Some(p) = next_packet(&self.buf, &mut pos) {
            if self.decoder.packet(p.kind, p.data).is_ok() && p.time as f64 >= self.next {
                self.next = p.time as f64 + STEP;
                self.snaps.extend(self.decoder.snapshot());
            }
            self.clock = self.clock.max(p.time); // the closing packet of a replay carries time 0
            n += 1;
        }
        self.buf.drain(..pos);
        n
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outcome_from_the_results_packet() {
        let packet = |payload: &[u8]| [&(payload.len() as u32).to_le_bytes()[..], &[0u8; 8], payload].concat();
        let results = |winner: i64| {
            let json = format!(r#"{{"arenaUniqueID":1,"accountDBID":42,"commonList":[0,0,0,{winner},1,0,0,0,970],"playersPublicInfo":{{"42":[42,"me",0,"",0,0,1],"7":[7,"x",0,"",0,0,0]}}}}"#);
            [packet(b"\x01\x02\x03\x04{\"not results\"}"), packet(&[&(json.len() as u32).to_le_bytes()[..], json.as_bytes()].concat())].concat()
        };
        let outcome = |stream: &[u8]| outcome(&super::results(stream)?);
        assert_eq!(outcome(&results(1)), Some(("win", 970)));
        assert_eq!(outcome(&results(0)), Some(("loss", 970)));
        assert_eq!(outcome(&results(-1)), Some(("draw", 970)));
        // the player left and the battle is still going: no results packet yet
        assert_eq!(outcome(&packet(b"\x01\x02\x03\x04{\"not results\"}")), None);
    }

    #[test]
    fn damage_column_found_by_what_was_seen() {
        // account, a column that only looks close, the damage, something larger
        let results = serde_json::json!({ "playersPublicInfo": {
            "1": [1, 900, 1000, 5000], "2": [2, 2100, 2000, 6000], "3": [3, 100, 3500, 7000], "4": [4, 50, 800, true] } });
        let all = HashMap::from([(1, 1000), (2, 2000), (3, 3500), (4, 800)]);
        // two complete (one a rounding off), one partly seen, one not in the results
        assert_eq!(final_damage(&results, &[(1, 1001), (2, 2000), (3, 1200), (9, 5)]), Some(all));
        // only one complete: could be chance
        assert_eq!(final_damage(&results, &[(1, 1000), (2, 1500), (3, 1200)]), None);
        // more than any column says
        assert_eq!(final_damage(&results, &[(1, 1000), (2, 2000), (3, 9000)]), None);
        // the known client needs no match
        let row = |account: i64, damage: i64| {
            let mut r = vec![serde_json::json!(0); DAMAGE_COLUMN.0];
            (r[0], r[DAMAGE_COLUMN.1]) = (account.into(), damage.into());
            r
        };
        let results = serde_json::json!({ "playersPublicInfo": { "1": row(1, 700), "2": row(2, 0) } });
        assert_eq!(final_damage(&results, &[(1, 10), (2, 0)]), Some(HashMap::from([(1, 700), (2, 0)])));
        assert_eq!(final_damage(&results, &[]), None);
    }

    #[test]
    fn experience_column_found_by_the_winners_bonus() {
        let row = |account: i64, team: i64, base: i64, full: i64| serde_json::json!([account, 0, 0, 0, 0, 0, team, 500, 500, base, full, 9000 + account]);
        let results = |winner: i64, full: i64| serde_json::json!({ "commonList": [0, 0, 0, winner], "playersPublicInfo": {
            "1": row(1, 0, 1001, 1502), "2": row(2, 0, 600, full), "3": row(3, 1, 700, 700), "4": row(4, 1, 0, 0) } });
        assert_eq!(final_xp(&results(0, 900)), Some(HashMap::from([(1, 1001), (2, 600), (3, 700), (4, 0)])));
        assert_eq!(final_xp(&results(0, 950)), None); // one winner without the bonus
        assert_eq!(final_xp(&results(-1, 900)), None); // a draw has no winners to tell it by
    }

    #[test]
    fn packets_only_when_complete() {
        let mut buf = Vec::new();
        for (kind, data) in [(8u32, &b"abc"[..]), (0x23, b"")] {
            buf.extend_from_slice(&(data.len() as u32).to_le_bytes());
            buf.extend_from_slice(&kind.to_le_bytes());
            buf.extend_from_slice(&1.5f32.to_le_bytes());
            buf.extend_from_slice(data);
        }
        let mut pos = 0;
        assert!(next_packet(&buf[..14], &mut pos).is_none() && pos == 0); // payload still short
        let p = next_packet(&buf, &mut pos).unwrap();
        assert_eq!((p.kind, p.time, p.data, pos), (8, 1.5, &b"abc"[..], 15));
        assert!(next_packet(&buf[..20], &mut pos).is_none()); // header still short
        assert_eq!(next_packet(&buf, &mut pos).unwrap().kind, 0x23);
        assert!(next_packet(&buf, &mut pos).is_none() && pos == buf.len());

        // the same bytes arriving in pieces that end mid-packet
        let defs = r#"{"version":"t","types":[],"entities":[],"hooks":{},"players":{"player":{},"bot":{},"observer":{}}}"#;
        let mut f = Follower::new(Decoder::new(serde_json::from_str(defs).unwrap()));
        assert_eq!([f.feed(&buf[..5]), f.feed(&buf[5..20]), f.feed(&buf[20..])], [0, 1, 1]);
        assert!(f.buf.is_empty() && f.clock == 1.5);
    }
}
