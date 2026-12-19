//! The packet stream: framing, following the game's growing `temp.wowsreplay`, and unwrapping a
use super::decoder::{Decoder, RawSnap, Sight};
use anyhow::{bail, Context, Result};
use blowfish::cipher::{generic_array::GenericArray, BlockDecrypt, KeyInit};
use std::collections::HashMap;
use std::io::Read;
use std::path::Path;

const MAGIC: [u8; 4] = [0x12, 0x32, 0x34, 0x11];
const KEY: [u8; 16] = [0x29, 0xB7, 0xC9, 0x09, 0x38, 0x3F, 0x84, 0x88, 0xFA, 0x98, 0xEC, 0x4E, 0x13, 0x19, 0x79, 0xFB];
/// Maximum header block count accepted by `decode` (matches `header_account` / `header_info`).
const MAX_BLOCKS: usize = 64;
/// Maximum decompressed packet stream size (matches `zip::MAX_ENTRY`; real replays decode to tens of MiB).
const MAX_STREAM: usize = 256 << 20;
/// Maximum replay file size read by `decode` (real replays are tens of MiB at most).
const MAX_FILE: usize = MAX_STREAM;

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

/// Parses `"<account id>.<digits>"` from a block after the arena's of a replay header (`bytes` starting at `MAGIC`):
/// WG's last, Lesta's third.
pub fn header_account(bytes: &[u8]) -> Option<i64> {
    if bytes.get(..4) != Some(&MAGIC) {
        return None;
    }
    let word = |at: usize| bytes.get(at..at + 4).map(|w| u32::from_le_bytes(w.try_into().unwrap()) as usize);
    let n = word(4)?;
    if !(2..=64).contains(&n) {
        return None;
    }
    let mut off = 8;
    let mut owner = None;
    for i in 0..n {
        let len = word(off)?;
        if len > (4 << 20) {
            return None;
        }
        let block = bytes.get(off + 4..off + 4 + len)?;
        owner = owner.or(parse_owner_block(block).filter(|_| i > 0));
        off += 4 + len;
    }
    owner
}

fn parse_owner_block(block: &[u8]) -> Option<i64> {
    let text = std::str::from_utf8(block).ok()?.trim();
    let (acc, rest) = text.split_once('.')?;
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    acc.parse::<i64>().ok().filter(|&id| id > 0)
}

/// Reads only the replay header blocks from `path` (no decryption) and returns `(owner_account_id, arena.playerName)`.
pub fn header_info(path: &Path) -> Option<(Option<i64>, Option<String>)> {
    let mut f = std::fs::File::open(path).ok()?;
    let mut head = [0u8; 8];
    f.read_exact(&mut head).ok()?;
    if head[..4] != MAGIC {
        return None;
    }
    let n = u32::from_le_bytes(head[4..8].try_into().unwrap()) as usize;
    if !(1..=64).contains(&n) {
        return None;
    }
    let mut arena_name = None;
    let mut account = None;
    for i in 0..n {
        let mut len_buf = [0u8; 4];
        f.read_exact(&mut len_buf).ok()?;
        let len = u32::from_le_bytes(len_buf) as usize;
        if len > (4 << 20) {
            return None;
        }
        let mut block = vec![0u8; len];
        f.read_exact(&mut block).ok()?;
        if i == 0 {
            if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&block) {
                arena_name = v["playerName"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
            }
        }
        // WG's last block; Lesta's third, before a hash of its own
        account = account.or(parse_owner_block(&block).filter(|_| i > 0));
    }
    Some((account, arena_name))
}

/// Block 0 (the arena JSON) of a replay, without reading or decrypting the packet stream: the mode its header says.
pub fn header_arena(path: &Path) -> Option<serde_json::Value> {
    let mut f = std::fs::File::open(path).ok()?;
    let mut head = [0u8; 12];
    f.read_exact(&mut head).ok()?;
    if head[..4] != MAGIC {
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

/// Recording player's account id from the replay header's last block (`"<account id>.<number>"`), without decrypting.
pub fn owner_account(path: &Path) -> Option<i64> {
    header_info(path)?.0
}

/// (arena JSON, packet stream) of a finished replay. Once over, the arena's `matchGroup` is the mode its results say
pub fn read(path: &Path) -> Result<(serde_json::Value, Vec<u8>)> {
    let (mut arena, mut stream, results_block) = decode(path)?;
    if super::lesta::is(&arena) {
        super::lesta::adapt(&mut arena, &mut stream, results_block.as_deref());
    }
    if let Some(results) = results(&stream) {
        crate::arena::settle_group(&mut arena, &results);
    }
    Ok((arena, stream))
}

/// (arena JSON, packet stream) as the file holds them: a Lesta replay's packets keep Lesta's numbers, as the game writes
/// temp.korablireplay (`simulate` feeds `watch`, which renumbers them itself).
pub fn read_raw(path: &Path) -> Result<(serde_json::Value, Vec<u8>)> {
    decode(path).map(|(arena, stream, _)| (arena, stream))
}

/// The header's arena, the decrypted stream and the header's second block (a Lesta replay's results).
fn decode(path: &Path) -> Result<(serde_json::Value, Vec<u8>, Option<Vec<u8>>)> {
    decode_file(path, MAX_FILE, MAX_STREAM)
}

fn decode_file(path: &Path, max_file: usize, max_stream: usize) -> Result<(serde_json::Value, Vec<u8>, Option<Vec<u8>>)> {
    let f = std::fs::File::open(path).with_context(|| format!("读取失败: {}", path.display()))?;
    let mut b = Vec::new();
    f.take((max_file as u64).saturating_add(1))
        .read_to_end(&mut b)
        .with_context(|| format!("读取失败: {}", path.display()))?;
    if b.len() > max_file {
        bail!("录像文件超过大小上限: {}", path.display());
    }
    decode_bytes(path, &mut b, max_stream)
}

fn decode_bytes(path: &Path, b: &mut [u8], max_stream: usize) -> Result<(serde_json::Value, Vec<u8>, Option<Vec<u8>>)> {
    let (arena, results_block, stream_off) = {
        let word = |at: usize| b.get(at..at + 4).map(|w| u32::from_le_bytes(w.try_into().unwrap()) as usize).context("录像文件不完整");
        if b.get(..4) != Some(&MAGIC) {
            bail!("{} 不是对局录像", path.display());
        }
        let count = word(4)?;
        if !(1..=MAX_BLOCKS).contains(&count) {
            bail!("录像头块数量异常: {count}");
        }
        let mut off = 8usize;
        let mut blocks = Vec::with_capacity(count);
        for _ in 0..count {
            let len = word(off)?;
            let start = off.checked_add(4).context("录像文件不完整")?;
            let end = start.checked_add(len).context("录像文件不完整")?;
            let block = b.get(start..end).context("录像文件不完整")?;
            blocks.push(block);
            off = end;
        }
        let arena: serde_json::Value = serde_json::from_slice(blocks.first().context("录像里没有阵容块")?)?;
        let results_block = blocks.get(1).map(|blk| blk.to_vec());
        let stream_off = off.checked_add(8).context("录像文件不完整")?;
        (arena, results_block, stream_off)
    };
    // u32 raw size, u32 stream size, then 8-byte Blowfish-ECB blocks, each XORed with the previous plaintext
    let cipher: blowfish::Blowfish = KeyInit::new_from_slice(&KEY).map_err(|e| anyhow::anyhow!("{e}"))?;
    let data = b.get_mut(stream_off..).context("录像文件不完整")?;
    let mut prev = 0u64;
    for chunk in data.as_chunks_mut::<8>().0 {
        cipher.decrypt_block(GenericArray::from_mut_slice(chunk));
        prev ^= u64::from_le_bytes(*chunk);
        *chunk = prev.to_le_bytes();
    }
    let mut stream = Vec::new();
    flate2::read::ZlibDecoder::new(&data[..])
        .take((max_stream as u64).saturating_add(1))
        .read_to_end(&mut stream)
        .context("录像数据流解压失败")?;
    if stream.len() > max_stream {
        bail!("录像数据流超过大小上限");
    }
    Ok((arena, stream, results_block))
}

/// A replay file of either server, by its extension: WG's `.wowsreplay`, Lesta's `.korablireplay`.
pub fn is_replay(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| EXTENSIONS.contains(&e))
}

pub const EXTENSIONS: [&str; 2] = ["wowsreplay", "korablireplay"];

/// stream is empty, so nothing needs encrypting.
#[cfg(test)]
pub(crate) fn training_room(over: bool) -> Vec<u8> {
    // Blowfish-ECB encrypted zlib stream of empty payload, as in learn.rs's tests
    const EMPTY_STREAM: [u8; 8] = [0x77, 0x73, 0x6a, 0xe7, 0x42, 0xfc, 0xe1, 0x50];
    let arena = br#"{"clientVersionFromXml":"26,12,0,8873943","playerName":"a","vehicles":[{"id":1,"name":"a","relation":0,"shipId":1}],"matchGroup":"pvp","playersPerTeam":12}"#;
    let results: &[u8] = if over { br#"{"arenaUniqueID":1,"accountDBID":7,"commonList":[1,4622,1797344620,0,9,1]}"# } else { b"" };
    let mut out = MAGIC.to_vec();
    out.extend_from_slice(&3u32.to_le_bytes());
    for b in [&arena[..], results, b"7.123"] {
        out.extend_from_slice(&(b.len() as u32).to_le_bytes());
        out.extend_from_slice(b);
    }
    out.extend_from_slice(&8u32.to_le_bytes());
    out.extend_from_slice(&8u32.to_le_bytes());
    out.extend_from_slice(&EMPTY_STREAM);
    out
}

/// A minimal finished replay (Lesta header layout, results in block 1, empty stream) for testing `Settler`.
#[cfg(test)]
pub(crate) fn with_results(arena: &serde_json::Value, results: &serde_json::Value) -> Vec<u8> {
    const EMPTY_STREAM: [u8; 8] = [0x77, 0x73, 0x6a, 0xe7, 0x42, 0xfc, 0xe1, 0x50];
    let (arena, results) = (arena.to_string(), results.to_string());
    let mut out = MAGIC.to_vec();
    out.extend_from_slice(&3u32.to_le_bytes());
    for b in [arena.as_bytes(), results.as_bytes(), b"7.123"] {
        out.extend_from_slice(&(b.len() as u32).to_le_bytes());
        out.extend_from_slice(b);
    }
    out.extend_from_slice(&8u32.to_le_bytes());
    out.extend_from_slice(&8u32.to_le_bytes());
    out.extend_from_slice(&EMPTY_STREAM);
    out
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
        let mut v: serde_json::Value = serde_json::from_slice(p.data.get(4..4 + len)?).ok()?;
        if let Some(obj) = v.as_object_mut() {
            obj.remove(super::lesta::SIGHTED);
        }
        return Some(v);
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

/// How a replay without results ended for the recording player, as the game itself kept it (`Decoder::ended`; it was the
/// is on, or for a client with no definitions in `defs` (`Defs::load`).
pub fn decoded_outcome(defs: &Path, arena: &serde_json::Value, stream: &[u8]) -> Option<(&'static str, u64)> {
    let mut f = Follower::new(Decoder::new(super::Defs::load(defs, arena["clientVersionFromXml"].as_str()?).ok()?));
    f.feed(stream);
    let (winner, seconds) = f.decoder.ended()?;
    let mine = f.decoder.me()?.team?;
    // -1 as the results have a draw: not seen in a replay yet
    let result = match winner {
        -1 => "draw",
        w if w == mine => "win",
        0 | 1 => "loss",
        _ => return None,
    };
    Some((result, u64::try_from(seconds?).ok()?))
}

/// (columns of a player's row, the one with his damage) of client 15.11.
const DAMAGE_COLUMN: (usize, usize) = (550, 438);

/// Account -> damage dealt in the whole battle. `seen` = (account, damage) as the live feed had it, which is never more
/// than the real number: the column moves between client versions, and in rows of an unknown length it is the one
/// closest to `seen` among those that are nowhere below it, if it matches at least two players exactly. (741 replays of
/// None when no column fits.
pub fn final_damage(results: &serde_json::Value, seen: &[(i64, i64)]) -> Option<HashMap<i64, i64>> {
    column(results, damage_column(results, seen)?)
}

pub fn final_spot(results: &serde_json::Value, seen: &[(i64, i64)]) -> Option<HashMap<i64, i64>> {
    let damage = damage_column(results, seen).filter(|d| xp_column(results).is_some_and(|xp| xp + crate::review::KNOWN == *d))?;
    column(results, damage - crate::review::SPOT_BACK)
}

/// Account -> what its row has in column `c`.
fn column(results: &serde_json::Value, c: usize) -> Option<HashMap<i64, i64>> {
    Some(results["playersPublicInfo"].as_object()?.values().filter_map(|row| Some((row[0].as_i64()?, row.get(c)?.as_f64()? as i64))).collect())
}

fn damage_column(results: &serde_json::Value, seen: &[(i64, i64)]) -> Option<usize> {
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
    Some(DAMAGE_COLUMN.1).filter(|c| columns == DAMAGE_COLUMN.0 && above(*c).is_some()).or_else(closest)
}

/// Account -> base experience, without the winners' bonus. Its column moves with the damage one and is found by what the
/// next column holds: the same for the losers, 1.5 times as much for the winners. (794 replays of four versions: always the
pub fn final_xp(results: &serde_json::Value) -> Option<HashMap<i64, i64>> {
    column(results, xp_column(results)?)
}

fn xp_column(results: &serde_json::Value) -> Option<usize> {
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
    (7..rows.first()?.len()).find(fits)
}

/// Account -> battle second he was sunk, None = survived. Also of those sunk after the player had left.
pub fn final_sunk(results: &serde_json::Value) -> HashMap<i64, Option<i64>> {
    let rows = results["playersPublicInfo"].as_object().into_iter().flat_map(|o| o.values());
    // (alive, seconds alive): the layout table for a known row length, else WG's columns, else Lesta 26.12's
    // (29 random battles: the ships sunk by these are the ones the decoder saw sunk, in each replay that runs to the end;
    // lesta::tests::real_lesta_replays_decode)
    let alive = |r: &serde_json::Value| {
        if let Some((a, l)) = r.as_array().and_then(|a| crate::recent::digest::alive_life_by_len(a.len())) {
            return r[a].as_bool().map(|v| (v, l));
        }
        r[21].as_bool().map(|a| (a, 22)).or_else(|| r[29].as_bool().map(|a| (a, 20)))
    };
    rows.filter_map(|r| {
        let (alive, life) = alive(r)?;
        Some((r[0].as_i64()?, if alive { None } else { Some(r[life].as_f64()? as i64) }))
    })
    .collect()
}

/// Roster entries seen for one player name in a replay stream.
/// Human (`account > 0` on the players' list) and bot (the bots' list, or `account <= 0`) entries are kept separate so a
/// same-named bot and human (e.g. `IDS_BER_TR_1` in an event battle) never overwrite each other.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RosterAccount {
    pub human: Option<i64>,
    pub has_bot: bool,
}

/// Each combatant's account entries by name from the roster in `stream`: a finished replay's, or what the game has
/// written of temp.wowsreplay so far (empty until the roster is in). Bots are kept separate from human ids; observers
/// (`list == 2`) are left out.
pub fn accounts(defs: super::Defs, stream: &[u8]) -> HashMap<String, RosterAccount> {
    let (mut decoder, mut pos) = (Decoder::new(defs), 0);
    // entries may come before their ids (a China server replay of 15.11): read on until every combatant has one and a
    // human is among them (a bots-only packet may come first)
    let done = |d: &Decoder| {
        let combatants = || d.players().iter().filter(|p| p.list != 2);
        combatants().any(|p| p.list == 0 && p.account.is_some_and(|a| a > 0)) && combatants().all(|p| p.account.is_some())
    };
    while let Some(p) = next_packet(stream, &mut pos).filter(|_| !done(&decoder)) {
        let _ = decoder.packet(p.kind, p.data);
    }
    accounts_of(decoder.players())
}

fn accounts_of(players: &[super::decoder::Player]) -> HashMap<String, RosterAccount> {
    let mut out: HashMap<String, RosterAccount> = HashMap::new();
    for p in players.iter().filter(|p| p.list != 2) {
        let (Some(name), Some(id)) = (p.name.as_ref(), p.account) else { continue };
        let e = out.entry(name.clone()).or_default();
        if p.list == 0 && id > 0 {
            e.human = Some(id);
        } else {
            e.has_bot = true;
        }
    }
    out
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
    /// The running battle every `SIGHT` seconds, with where every ship is and whether it is in sight: what the review of
    pub sights: Vec<Sight>,
    due: f64,
    /// A Lesta client's temp.korablireplay: its packets get WG's numbers as they come (`lesta::renumber`). Not for a
    /// finished replay, which `read` has renumbered already.
    pub lesta: bool,
}

const STEP: f64 = 10.0;
pub const SIGHT: f64 = 5.0;

impl Follower {
    /// A partial packet is expected while following a live file. Check only at the end of capture.
    pub fn incomplete_packet(&self) -> bool {
        !self.buf.is_empty()
    }

    pub fn new(decoder: Decoder) -> Self {
        Self { decoder, buf: Vec::new(), clock: 0.0, snaps: Vec::new(), next: 0.0, sights: Vec::new(), due: 0.0, lesta: false }
    }

    /// Appends the bytes read since last time and plays every packet that is now complete; returns how many.
    /// A packet the decoder rejects is skipped, as the reference does.
    pub fn feed(&mut self, bytes: &[u8]) -> usize {
        self.buf.extend_from_slice(bytes);
        let (mut pos, mut n) = (0, 0);
        while let Some(p) = next_packet(&self.buf, &mut pos) {
            self.decoder.clock = p.time as f64;
            let kind = if self.lesta { super::lesta::renumber(p.kind) } else { p.kind };
            let ok = self.decoder.packet(kind, p.data).is_ok();
            if ok && p.time as f64 >= self.next {
                self.next = p.time as f64 + STEP;
                self.snaps.extend(self.decoder.snapshot());
            }
            if ok && p.time as f64 >= self.due {
                self.due = p.time as f64 + SIGHT;
                self.sights.extend(self.decoder.sight());
            }
            self.clock = self.clock.max(p.time); // the closing packet of a replay carries time 0
            n += 1;
        }
        self.buf.drain(..pos);
        n
    }
}

#[cfg(test)]
pub(crate) mod tests {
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
    fn audit_b18_9_results_from_a_file_carry_no_sighted_key() {
        let packet = |payload: &[u8]| [&(payload.len() as u32).to_le_bytes()[..], &0x22u32.to_le_bytes(), &0f32.to_le_bytes(), payload].concat();
        let json = format!(
            r#"{{"arenaUniqueID":1,"accountDBID":42,"{}":{{"7":99999,"42":88888}}}}"#,
            super::super::lesta::SIGHTED
        );
        let stream = packet(&[&(json.len() as u32).to_le_bytes()[..], json.as_bytes()].concat());
        let got = super::results(&stream).unwrap();
        assert!(got.get(super::super::lesta::SIGHTED).is_none());
        assert_eq!(got["accountDBID"], 42);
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

    /// Over the replays of this machine's game (RADAR_REPLAYS, or the usual folder): prints everyone's spotting damage
    /// of the newest ones, to hold against the game's own results screen.
    #[test]
    #[ignore = "reads the game's replay folder"]
    fn spotting_damage_of_real_replays() {
        let dir = std::env::var("RADAR_REPLAYS").unwrap_or_else(|_| r"D:\World_of_Warships\replays".into());
        let mut files: Vec<_> = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "wowsreplay")).collect();
        files.sort();
        let (mut with, mut all) = (0, 0);
        for file in files.iter().rev().take(30) {
            let Some(results) = read(file).ok().and_then(|(_, stream)| results(&stream)) else { continue };
            let seen: Vec<_> = results["playersPublicInfo"].as_object().unwrap().values().filter_map(|r| Some((r[0].as_i64()?, r.get(DAMAGE_COLUMN.1)?.as_i64()?))).collect();
            all += 1;
            let Some(spot) = final_spot(&results, &seen) else {
                assert_eq!(xp_column(&results), None);
                continue;
            };
            with += 1;
            let me = results["accountDBID"].as_i64().and_then(|a| spot.get(&a));
            let mut top: Vec<_> = spot.values().collect();
            top.sort();
            println!("{} | {} 人 | 本人 {me:?} | 最高 {:?} | 中位 {:?}", file.file_name().unwrap().to_string_lossy(), spot.len(), top.last(), top.get(top.len() / 2));
            assert!(spot.values().all(|v| (0..2_000_000).contains(v)));
        }
        assert!(with * 2 > all, "{with} of {all}");
    }

    /// Over the newest replays (RADAR_REPLAYS, or the usual folder): the user's own spotting and potential damage as
    /// the battle reports them (`Decoder::own_stat`), held against the results screen's.
    #[test]
    #[ignore = "reads the game's replay folder"]
    fn own_spotting_and_potential_damage_match_the_results() {
        let dir = std::env::var("RADAR_REPLAYS").unwrap_or_else(|_| r"D:\World_of_Warships\replays".into());
        let defs = std::path::PathBuf::from(std::env::var("LOCALAPPDATA").unwrap()).join(r"potato-radar\model\export\defs");
        let mut files: Vec<_> = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "wowsreplay")).collect();
        files.sort();
        let (mut checked, mut same) = (0, 0);
        for file in files.iter().rev().take(20) {
            let Ok((arena, stream)) = read(file) else { continue };
            let Some(results) = super::results(&stream) else { continue };
            let Ok(d) = crate::live::Defs::load(&defs, arena["clientVersionFromXml"].as_str().unwrap_or_default()) else { continue };
            let mut f = Follower::new(Decoder::new(d));
            f.feed(&stream);
            let me = results["accountDBID"].as_i64().unwrap();
            let row = results["playersPublicInfo"].as_object().unwrap().values().find(|r| r[0].as_i64() == Some(me)).unwrap().as_array().unwrap().clone();
            let dealt = f.decoder.own_stat(0).unwrap_or(0);
            let Some(c) = damage_column(&results, &[(me, dealt)]).or_else(|| row.iter().position(|v| v.as_i64() == Some(dealt))) else { continue };
            // the four kinds of potential damage, as review.rs counts them back from the damage column
            let cell = |back: usize| row[c - back].as_f64().unwrap_or(-1.0) as i64;
            let (spot, agro) = (cell(crate::review::SPOT_BACK), (7..=10).map(cell).sum::<i64>());
            let (s, a) = (f.decoder.own_stat(super::super::decoder::OWN_SPOT), f.decoder.own_stat(super::super::decoder::OWN_AGRO));
            println!("{} | 伤害 {dealt} | 侦察 结算 {spot} 实况 {s:?} | 潜在 结算 {agro} 实况 {a:?}", file.file_name().unwrap().to_string_lossy());
            checked += 1;
            same += usize::from(s.unwrap_or(0).abs_diff(spot) <= 1 && a.unwrap_or(0).abs_diff(agro) <= 1);
        }
        println!("{same} / {checked} 局一致");
        // 2026-12-17: 18 of 20 (two off by 2 and by 0.3%, the last report of the battle missed)
        assert!(checked > 0 && same * 5 >= checked * 4, "{same} / {checked}");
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

    #[test]
    fn owner_account_from_replay_header() {
        let make = |blocks: &[&[u8]]| {
            let mut out = MAGIC.to_vec();
            out.extend_from_slice(&(blocks.len() as u32).to_le_bytes());
            for b in blocks {
                out.extend_from_slice(&(b.len() as u32).to_le_bytes());
                out.extend_from_slice(b);
            }
            out
        };
        let arena = br#"{"playerName":"gabale","vehicles":[]}"#;
        let asia = make(&[arena, b"{}", b"2031646775.2257840335098075"]);
        let eu = make(&[br#"{"playerName":"gabaleuro"}"#, b"{}", b"676290577.2672910269405981"]);
        let one_block = make(&[arena]);
        let bad_last = make(&[arena, b"not_an_id"]);
        assert_eq!(header_account(&asia), Some(2_031_646_775));
        assert_eq!(header_account(&eu), Some(676_290_577));
        assert_eq!(header_account(&one_block), None);
        assert_eq!(header_account(&bad_last), None);

        let dir = std::env::temp_dir().join(format!("potato-radar-header-info-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p_asia = dir.join("asia.wowsreplay");
        let p_one = dir.join("one.wowsreplay");
        std::fs::write(&p_asia, &asia).unwrap();
        std::fs::write(&p_one, &one_block).unwrap();
        assert_eq!(header_info(&p_asia), Some((Some(2_031_646_775), Some("gabale".into()))));
        assert_eq!(owner_account(&p_asia), Some(2_031_646_775));
        assert_eq!(header_info(&p_one), Some((None, Some("gabale".into()))));
        assert_eq!(owner_account(&p_one), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Every finished replay in the folders has a mode code `arena::group_of` knows; prints what the header said against
    /// what the results say. Run again after a big client update: the code may move.
    #[test]
    #[ignore = "reads real replays: RADAR_MODE_REPLAYS=<folder>;<folder>"]
    fn real_replays_tell_their_mode() {
        let Some(dirs) = std::env::var("RADAR_MODE_REPLAYS").ok() else {
            return eprintln!("skipped: no RADAR_MODE_REPLAYS");
        };
        let mut files = Vec::new();
        for dir in dirs.split(';') {
            crate::recent::store::replays(Path::new(dir), &mut files);
        }
        let mut seen = std::collections::BTreeMap::<String, usize>::new();
        for file in &files {
            let (Some(header), Ok((arena, stream))) = (header_arena(file), read(file)) else { continue };
            let Some(results) = results(&stream) else { continue };
            assert!(crate::arena::group_of(&results).is_some(), "{}: code {}", file.display(), results["commonList"][5]);
            *seen.entry(format!("{}/{} -> {}", header["matchGroup"], header["playersPerTeam"], arena["matchGroup"])).or_default() += 1;
        }
        eprintln!("{} replays: {seen:#?}", files.len());
    }

    /// Read as what the server says, or as its header while it is not over.
    #[test]
    fn a_finished_replay_is_the_mode_its_results_say() {
        let dir = std::env::temp_dir().join(format!("potato-radar-mode-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (room, unfinished) = (dir.join("room.korablireplay"), dir.join("unfinished.korablireplay"));
        std::fs::write(&room, training_room(true)).unwrap();
        std::fs::write(&unfinished, training_room(false)).unwrap();
        let got = [&room, &unfinished].map(|f| read(f).unwrap().0["matchGroup"].clone());
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(got, ["training", "pvp"]);
    }

    #[test]
    fn audit_b18_24_final_sunk_reads_the_layout_s_columns() {
        let lesta_row = |account: i64, decoy_alive: bool, decoy_life: f64, alive: bool, life: f64| {
            let mut r = vec![serde_json::json!(0); 124];
            r[0] = serde_json::json!(account);
            r[21] = serde_json::json!(decoy_alive);
            r[22] = serde_json::json!(decoy_life);
            r[29] = serde_json::json!(alive);
            r[20] = serde_json::json!(life);
            r
        };
        let lesta_res = serde_json::json!({
            "playersPublicInfo": {
                "1": lesta_row(1, true, 999.0, false, 200.0),
                "2": lesta_row(2, false, 111.0, true, 700.0),
            }
        });
        let sunk_lesta = final_sunk(&lesta_res);
        assert_eq!(sunk_lesta.get(&1), Some(&Some(200)));
        assert_eq!(sunk_lesta.get(&2), Some(&None));

        let wg_row = |account: i64, alive: bool, life: f64, decoy_alive: bool, decoy_life: f64| {
            let mut r = vec![serde_json::json!(0); 550];
            r[0] = serde_json::json!(account);
            r[21] = serde_json::json!(alive);
            r[22] = serde_json::json!(life);
            r[29] = serde_json::json!(decoy_alive);
            r[20] = serde_json::json!(decoy_life);
            r
        };
        let wg_res = serde_json::json!({
            "playersPublicInfo": {
                "3": wg_row(3, false, 350.0, true, 999.0),
                "4": wg_row(4, true, 600.0, false, 100.0),
            }
        });
        let sunk_wg = final_sunk(&wg_res);
        assert_eq!(sunk_wg.get(&3), Some(&Some(350)));
        assert_eq!(sunk_wg.get(&4), Some(&None));

        let mut odd = vec![serde_json::json!(0); 40];
        odd[0] = serde_json::json!(5);
        odd[29] = serde_json::json!(false);
        odd[20] = serde_json::json!(123.0);
        let odd_res = serde_json::json!({ "playersPublicInfo": { "5": odd } });
        assert_eq!(final_sunk(&odd_res).get(&5), Some(&Some(123)));
    }

    #[test]
    fn accounts_of_keeps_bot_zero_and_negative_ids() {
        let players = vec![
            super::super::decoder::Player { name: Some("Human".into()), account: Some(123), ..Default::default() },
            super::super::decoder::Player { name: Some(":Bot:".into()), account: Some(0), ..Default::default() },
            super::super::decoder::Player { name: Some("IDS_BER_TR_1".into()), account: Some(-1), ..Default::default() },
            super::super::decoder::Player { name: Some("Pending".into()), account: None, ..Default::default() },
        ];
        let got = accounts_of(&players);
        assert_eq!(got.get("Human"), Some(&RosterAccount { human: Some(123), has_bot: false }));
        assert_eq!(got.get(":Bot:"), Some(&RosterAccount { human: None, has_bot: true }));
        assert_eq!(got.get("IDS_BER_TR_1"), Some(&RosterAccount { human: None, has_bot: true }));
        assert!(!got.contains_key("Pending"));
    }

    #[test]
    fn accounts_of_never_overwrites_positive_id_with_non_positive() {
        let players = vec![
            super::super::decoder::Player { name: Some("IDS_BER_TR_1".into()), account: Some(123), ..Default::default() },
            super::super::decoder::Player { name: Some("IDS_BER_TR_1".into()), account: Some(0), ..Default::default() },
            super::super::decoder::Player { name: Some("IDS_BER_TR_1".into()), account: Some(-1), ..Default::default() },
            super::super::decoder::Player { name: Some("IDS_OP_1".into()), account: Some(0), ..Default::default() },
            super::super::decoder::Player { name: Some("IDS_OP_1".into()), account: Some(456), ..Default::default() },
        ];
        let got = accounts_of(&players);
        assert_eq!(got.get("IDS_BER_TR_1"), Some(&RosterAccount { human: Some(123), has_bot: true }));
        assert_eq!(got.get("IDS_OP_1"), Some(&RosterAccount { human: Some(456), has_bot: true }));
    }

    #[test]
    fn accounts_does_not_stop_on_bot_only_packet() {
        let defs_json = serde_json::json!({
            "version": "15_11_0",
            "types": [],
            "entities": [],
            "hooks": {},
            "players": {
                "player": { "0": "id", "1": "accountDBID", "2": "name" },
                "bot": { "0": "id", "1": "accountDBID", "2": "name" },
                "observer": {}
            }
        });
        let defs: super::super::Defs = serde_json::from_value(defs_json).unwrap();
        let pickle_entries = |entries: &[(i64, i64, &str)]| -> Vec<u8> {
            let mut b = vec![b'('];
            for (id, acc, name) in entries {
                b.push(b'(');
                for (k, val_bytes) in [
                    (0i64, format!("I{id}\n").into_bytes()),
                    (1i64, format!("I{acc}\n").into_bytes()),
                    (2i64, [vec![b'U', name.len() as u8], name.as_bytes().to_vec()].concat()),
                ] {
                    b.extend_from_slice(format!("I{k}\n").as_bytes());
                    b.extend_from_slice(&val_bytes);
                    b.push(0x86); // TUPLE2
                }
                b.push(b'l');
            }
            b.push(b'l');
            b.push(b'.');
            b
        };
        let roster_pkt = |player_blob: &[u8], bot_blob: &[u8]| -> Vec<u8> {
            let mut payload = Vec::new();
            payload.extend_from_slice(&[0u8; 9]); // u32 + u32 + u8
            for blk in [&[][..], player_blob, bot_blob, &[][..]] {
                payload.extend_from_slice(&(blk.len() as u32).to_le_bytes());
                payload.extend_from_slice(blk);
            }
            let mut pkt = Vec::new();
            pkt.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            pkt.extend_from_slice(&crate::live::lesta::ROSTER.to_le_bytes());
            pkt.extend_from_slice(&0f32.to_le_bytes());
            pkt.extend_from_slice(&payload);
            pkt
        };
        let empty = pickle_entries(&[]);
        let bot_only = pickle_entries(&[(1, 0, "IDS_BER_TR_1")]);
        let human = pickle_entries(&[(2, 7_000_000_001, "HumanCN")]);
        let mut stream = roster_pkt(&empty, &bot_only);
        stream.extend_from_slice(&roster_pkt(&human, &empty));
        let got = accounts(defs, &stream);
        assert_eq!(got.get("IDS_BER_TR_1"), Some(&RosterAccount { human: None, has_bot: true }));
        assert_eq!(got.get("HumanCN"), Some(&RosterAccount { human: Some(7_000_000_001), has_bot: false }));
    }

    #[test]
    fn accounts_excludes_observers_and_bots() {
        let defs_json = serde_json::json!({
            "version": "15_11_0",
            "types": [{"k": "blob"}],
            "entities": [{
                "name": "Avatar",
                "client": [],
                "internal": [],
                "base": [],
                "methods": [{
                    "name": "onArenaStateReceived",
                    "header": 0,
                    "args": [[null, 0], [null, 0], [null, 0]]
                }]
            }],
            "hooks": {"onArenaStateReceived": [0, 1, 2]},
            "players": {
                "player": {"0": "id", "1": "name", "2": "accountDBID"},
                "bot": {"0": "id", "1": "name", "2": "accountDBID"},
                "observer": {"0": "id", "1": "name", "2": "accountDBID"}
            }
        })
        .to_string();
        let defs: crate::live::Defs = serde_json::from_str(&defs_json).unwrap();
        let pickle = |entries: &[(i64, &str, i64)]| {
            let mut b = vec![b'('];
            for &(id, name, acc) in entries {
                b.push(b'(');
                b.extend_from_slice(format!("I0\nI{id}\n").as_bytes());
                b.push(0x86);
                b.extend_from_slice(b"I1\nU");
                b.push(name.len() as u8);
                b.extend_from_slice(name.as_bytes());
                b.push(0x86);
                b.extend_from_slice(format!("I2\nI{acc}\n").as_bytes());
                b.push(0x86);
                b.push(b'l');
            }
            b.push(b'l');
            b.push(b'.');
            b
        };
        let packet = |out: &mut Vec<u8>, kind: u32, payload: &[u8]| {
            out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            out.extend_from_slice(&kind.to_le_bytes());
            out.extend_from_slice(&0.0f32.to_le_bytes());
            out.extend_from_slice(payload);
        };
        let blob = |out: &mut Vec<u8>, data: &[u8]| {
            out.push(data.len() as u8);
            out.extend_from_slice(data);
        };

        let mut stream = Vec::new();
        let mut create = Vec::new();
        create.extend_from_slice(&1i32.to_le_bytes());
        create.extend_from_slice(&1i16.to_le_bytes());
        create.extend_from_slice(&[0u8; 32]);
        create.extend_from_slice(&1u32.to_le_bytes());
        create.push(0u8);
        packet(&mut stream, 0x5, &create);

        let mut args = Vec::new();
        blob(&mut args, &pickle(&[(1, "me", 7_000_000_001), (2, "ally1", 7_000_000_002)]));
        blob(&mut args, &pickle(&[(3, ":Bot", 0), (4, ":Bot2", 9_999)]));
        blob(&mut args, &pickle(&[(5, "obs1", 7_000_000_003), (6, "obs2", 7_000_000_004)]));

        let mut call = Vec::new();
        call.extend_from_slice(&1u32.to_le_bytes());
        call.extend_from_slice(&0u32.to_le_bytes());
        call.extend_from_slice(&(args.len() as u32).to_le_bytes());
        call.extend_from_slice(&args);
        packet(&mut stream, 0x8, &call);

        assert_eq!(
            accounts(defs, &stream),
            HashMap::from([
                ("me".into(), RosterAccount { human: Some(7_000_000_001), has_bot: false }),
                ("ally1".into(), RosterAccount { human: Some(7_000_000_002), has_bot: false }),
                (":Bot".into(), RosterAccount { human: None, has_bot: true }),
                (":Bot2".into(), RosterAccount { human: None, has_bot: true }),
            ])
        );
    }

    pub(crate) fn build(blocks: &[&[u8]], raw_stream: &[u8]) -> Vec<u8> {
        use blowfish::cipher::BlockEncrypt;
        use flate2::{write::ZlibEncoder, Compression};
        use std::io::Write;

        let mut enc = ZlibEncoder::new(Vec::new(), Compression::fast());
        enc.write_all(raw_stream).unwrap();
        let mut zipped = enc.finish().unwrap();
        while zipped.len() % 8 != 0 {
            zipped.push(0);
        }
        let cipher: blowfish::Blowfish = KeyInit::new_from_slice(&KEY).unwrap();
        let mut prev = 0u64;
        for chunk in zipped.as_chunks_mut::<8>().0 {
            let plain = u64::from_le_bytes(*chunk);
            let mut x = (plain ^ prev).to_le_bytes();
            cipher.encrypt_block(GenericArray::from_mut_slice(&mut x));
            *chunk = x;
            prev = plain;
        }
        let mut out = MAGIC.to_vec();
        out.extend_from_slice(&(blocks.len() as u32).to_le_bytes());
        for blk in blocks {
            out.extend_from_slice(&(blk.len() as u32).to_le_bytes());
            out.extend_from_slice(blk);
        }
        out.extend_from_slice(&(raw_stream.len() as u32).to_le_bytes());
        out.extend_from_slice(&(zipped.len() as u32).to_le_bytes());
        out.extend_from_slice(&zipped);
        out
    }

    #[test]
    fn decode_rejects_excess_blocks_and_oversized_zlib_stream() {
        let arena = br#"{"playerName":"a"}"#;
        let dummy = Path::new("test.wowsreplay");

        // Block count 0, MAX_BLOCKS + 1 (65), and u32::MAX must all fail
        let mut zero_blocks = build(&[], &[]);
        assert!(decode_bytes(dummy, &mut zero_blocks, MAX_STREAM).is_err());

        let too_many: Vec<&[u8]> = std::iter::once(&arena[..]).chain(std::iter::repeat_n(&b""[..], MAX_BLOCKS)).collect();
        assert_eq!(too_many.len(), MAX_BLOCKS + 1);
        assert!(decode_bytes(dummy, &mut build(&too_many, &[]), MAX_STREAM).is_err());

        let mut u32_max = MAGIC.to_vec();
        u32_max.extend_from_slice(&u32::MAX.to_le_bytes());
        assert!(decode_bytes(dummy, &mut u32_max, MAX_STREAM).is_err());

        // MAX_BLOCKS exactly succeeds
        let at_cap = &too_many[..MAX_BLOCKS];
        assert!(decode_bytes(dummy, &mut build(at_cap, &[]), MAX_STREAM).is_ok());

        // Zlib bomb over small cap fails without OOM; at cap succeeds
        let payload = vec![0u8; 4096];
        let mut replay = build(&[arena], &payload);
        assert!(decode_bytes(dummy, &mut replay.clone(), 1024).is_err());
        let (_, stream, _) = decode_bytes(dummy, &mut replay, 4096).unwrap();
        assert_eq!(stream.len(), 4096);
    }

    #[test]
    fn decode_file_rejects_oversized_file_and_accepts_at_cap() {
        let dir = std::env::temp_dir().join(format!("potato-radar-replay-cap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let valid = training_room(true);
        let ok = dir.join("ok.korablireplay");
        std::fs::write(&ok, &valid).unwrap();
        assert!(decode_file(&ok, valid.len(), MAX_STREAM).is_ok());
        assert!(decode_file(&ok, valid.len() - 1, MAX_STREAM).is_err());

        let mut big = valid;
        big.resize(2048, 0);
        let big_path = dir.join("big.korablireplay");
        std::fs::write(&big_path, &big).unwrap();
        assert!(decode_file(&big_path, 512, MAX_STREAM).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
