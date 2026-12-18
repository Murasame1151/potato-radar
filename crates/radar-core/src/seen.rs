//! What every player did in the random battles this machine has seen: `seen.jsonl` in the data folder, one line per
//! battle, added when its finished replay is read (`recent::store`, `history::Settler`), plus the table built into the
use crate::recent::digest;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

/// The table's name in the data folder.
pub const FILE: &str = "seen.jsonl";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Battle {
    /// `yyyymmdd_hhmmss`, as `recent::Row::id`.
    pub id: String,
    /// The recording player's team won; None after a draw.
    pub win: Option<bool>,
    /// has been read.
    #[serde(rename = "p")]
    pub players: Vec<Player>,
}

/// On disk an array in this order, which keeps a battle near 1 KB.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(from = "Packed", into = "Packed")]
pub struct Player {
    pub account: i64,
    pub ship: u64,
    /// On the recording player's team; he won when this equals `Battle::win`.
    pub ally: bool,
    /// Base experience without the winners' bonus, as `recent::Row::xp`.
    pub xp: u32,
    pub damage: u32,
    /// Place by `xp` in his own team, 1 = most; players with the same `xp` share the better place.
    pub rank: u32,
    /// Seconds until sunk, or the battle length.
    pub life: u32,
}

type Packed = (i64, u64, u8, u32, u32, u32, u32);

impl From<Packed> for Player {
    fn from((account, ship, ally, xp, damage, rank, life): Packed) -> Self {
        Self { account, ship, ally: ally != 0, xp, damage, rank, life }
    }
}

impl From<Player> for Packed {
    fn from(p: Player) -> Self {
        (p.account, p.ship, p.ally as u8, p.xp, p.damage, p.rank, p.life)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fact {
    pub ship: u64,
    /// His side won (a draw is not).
    pub win: bool,
    pub damage: f64,
    /// (place by base xp − 0.5) / team size, 0 = best.
    pub place: f64,
    /// His base xp / his team's mean (bots included).
    pub xpr: f64,
    /// Seconds alive / the longest of anyone in the battle.
    pub life: f64,
}

impl Battle {
    /// Every player's `Fact` in this battle.
    pub fn facts(&self) -> impl Iterator<Item = (i64, Fact)> + '_ {
        let teams = [false, true].map(|ally| {
            let xps: Vec<f64> = self.players.iter().filter(|p| p.ally == ally).map(|p| p.xp as f64).collect();
            let mean = if xps.is_empty() { 0.0 } else { xps.iter().sum::<f64>() / xps.len() as f64 };
            (xps.len() as f64, mean)
        });
        let longest = self.players.iter().map(|p| p.life).max().filter(|l| *l > 0).unwrap_or(1) as f64;
        self.players.iter().map(move |p| {
            let (size, mean) = teams[p.ally as usize];
            let xpr = if mean > 0.0 { p.xp as f64 / mean } else { 1.0 };
            (p.account, Fact { ship: p.ship, win: self.win == Some(p.ally), damage: p.damage as f64, place: (p.rank as f64 - 0.5) / size, xpr, life: (p.life as f64 / longest).min(1.0) })
        })
    }
}

/// Everyone in the results packet of a finished replay; `id` is the replay's name prefix. None when the packet's
/// columns are of no known layout (`digest::columns`) or it has no row for the recording player.
pub fn battle(arena: &Value, results: &Value, id: &str) -> Option<Battle> {
    let rows: Vec<&Vec<Value>> = results["playersPublicInfo"].as_object()?.values().filter_map(Value::as_array).collect();
    let int = |r: &[Value], i: usize| r.get(i).and_then(Value::as_i64);
    let num = |r: &[Value], i: usize| r.get(i).and_then(Value::as_f64).unwrap_or(0.0) as u32; // null = 0
    let me = results["accountDBID"].as_i64()?;
    let mine = *rows.iter().find(|r| int(r, digest::ACCOUNT) == Some(me))?;
    let version = arena["clientVersionFromExe"].as_str()?.split(',').take(2).collect::<Vec<_>>().join(".");
    let c = digest::columns(&version, mine.len())?;
    let (team, winner) = (int(mine, digest::TEAM), results["commonList"][3].as_i64()?);
    let random = crate::arena::random_json(arena);
    let is_bot = |r: &[Value]| int(r, digest::ACCOUNT).is_some_and(|a| a <= 0) || r.get(1).and_then(Value::as_str).is_some_and(crate::arena::is_bot_name);
    let humans: Vec<&Vec<Value>> = rows.iter().copied().filter(|r| !is_bot(r)).collect();
    let player = |r: &&Vec<Value>| {
        let (side, xp) = (int(r, digest::TEAM), num(r, c.raw_exp));
        let above = humans.iter().filter(|o| int(o, digest::TEAM) == side && num(o, c.raw_exp) > xp).count();
        Some(Player { account: int(r, digest::ACCOUNT)?, ship: r.get(digest::SHIP)?.as_u64()?, ally: side == team, xp, damage: num(r, c.damage), rank: 1 + above as u32, life: num(r, digest::LIFE) })
    };
    Some(Battle { id: id.into(), win: (winner != -1).then_some(Some(winner) == team), players: humans.iter().filter(|_| random).filter_map(player).collect() })
}

/// The battles in `path`, each id once as its last line has it (`Table::redo`); lines that do not parse are skipped,
/// no file is no battles.
pub fn read(path: &Path) -> Vec<Battle> {
    let mut at = HashMap::new();
    let mut out = Vec::new();
    let bytes = std::fs::read(path).unwrap_or_default();
    for b in bytes.split(|b| *b == b'\n').filter_map(|l| serde_json::from_slice::<Battle>(l).ok()) {
        match at.get(&b.id) {
            Some(&i) => out[i] = b,
            None => {
                at.insert(b.id.clone(), out.len());
                out.push(b);
            }
        }
    }
    out
}

/// `seen.jsonl` for those who add to it. One for the whole process: its lock is what keeps two of them from adding
/// the same battle. (A file that could not be read when it was opened gets battles a second time; `read` drops those.)
pub struct Table {
    path: PathBuf,
    /// Battle id -> it is not a random one (its line has nobody in it).
    ids: Mutex<HashMap<String, bool>>,
    /// Random battles whose stored `seen.jsonl` entry still contains a bot seat (`account <= 0`).
    bots: Mutex<HashSet<String>>,
}

impl Table {
    pub fn open(path: PathBuf) -> Self {
        let battles = read(&path);
        let bots = battles.iter().filter(|b| b.players.iter().any(|p| p.account <= 0)).map(|b| b.id.clone()).collect();
        let ids = battles.into_iter().map(|b| (b.id, b.players.is_empty())).collect();
        Self { path, ids: Mutex::new(ids), bots: Mutex::new(bots) }
    }

    pub fn has(&self, id: &str) -> bool {
        self.ids.lock().unwrap().contains_key(id)
    }

    /// Whether `id` was recorded earlier with any bot seat (`account <= 0`).
    pub fn has_bots(&self, id: &str) -> bool {
        self.bots.lock().unwrap().contains(id)
    }

    pub fn not_random(&self, id: &str) -> bool {
        self.ids.lock().unwrap().get(id) == Some(&true)
    }

    /// Whether the battle of this finished replay is in the table: it was, or it is added now. False when `battle`
    /// cannot read these results or the file cannot be written.
    pub fn record(&self, arena: &Value, results: &Value, id: &str) -> bool {
        let mut ids = self.ids.lock().unwrap();
        if ids.contains_key(id) {
            return true;
        }
        battle(arena, results, id).is_some_and(|b| self.add(&mut ids, b, id))
    }

    /// The battle once more, as these results tell its mode (`arena::settle_group`): a line after the one an older
    /// version wrote, which `read` takes instead. True when the table has it as it should.
    pub fn redo(&self, arena: &Value, results: &Value, id: &str) -> bool {
        let mut ids = self.ids.lock().unwrap();
        let Some(b) = battle(arena, results, id) else { return false };
        ids.get(id) == Some(&b.players.is_empty()) || self.add(&mut ids, b, id)
    }

    fn add(&self, ids: &mut HashMap<String, bool>, b: Battle, id: &str) -> bool {
        let (line, bare) = (serde_json::to_string(&b).unwrap_or_default(), b.players.is_empty());
        // one line, one write: a reader sees the battle whole or not at all
        let added = std::fs::OpenOptions::new().create(true).append(true).open(&self.path).and_then(|mut f| f.write_all(format!("{line}\n").as_bytes()));
        match added {
            Ok(()) => {
                let mut bots = self.bots.lock().unwrap();
                if b.players.iter().any(|p| p.account <= 0) {
                    bots.insert(id.into());
                } else {
                    bots.remove(id);
                }
                ids.insert(id.into(), bare);
                true
            }
            Err(e) => {
                eprintln!("观察表没写进去: {e}");
                false
            }
        }
    }
}

/// The table built into the exe: hidden profiles in the user's old replays, by battle so that one that is in
/// `seen.jsonl` as well counts once.
#[derive(Deserialize)]
pub struct Seed {
    /// Battle ids, ascending.
    battles: Vec<String>,
    /// Account -> runs of `SEED_STRIDE`: index into `battles`, then his `Fact` there as ship, win (0/1), damage, and
    /// place, xpr and life in thousandths.
    seen: HashMap<i64, Vec<u64>>,
}

const SEED_STRIDE: usize = 7;

impl Seed {
    fn seats(&self) -> impl Iterator<Item = (i64, &str, Fact)> + '_ {
        self.seen.iter().flat_map(move |(account, runs)| {
            runs.as_chunks::<SEED_STRIDE>().0.iter().filter_map(move |r| {
                let fact = Fact { ship: r[1], win: r[2] == 1, damage: r[3] as f64, place: r[4] as f64 / 1000.0, xpr: r[5] as f64 / 1000.0, life: r[6] as f64 / 1000.0 };
                Some((*account, self.battles.get(r[0] as usize)?.as_str(), fact))
            })
        })
    }
}

pub fn seed() -> &'static Seed {
    static SEED: OnceLock<Seed> = OnceLock::new();
    SEED.get_or_init(|| serde_json::from_str(include_str!("../resources/seen-seed.json")).expect("seen-seed.json"))
}

/// What the table says of one account.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Seen {
    /// Random battles he was seen in.
    pub n: u32,
    /// His mean place by base experience in his team, 0 to 1: (place − 0.5) / team size, so small is good.
    pub pct: f64,
    /// Id of the latest of them.
    pub last: String,
    /// His battles, for `Models::estimate`.
    #[serde(skip)]
    pub facts: Vec<Fact>,
    /// His estimated PR in the class of the ship he is in now; filled by `radar-cli serve`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr: Option<Pr>,
}

/// Account -> what was seen of him in the battles before the one with id `before` (empty = in all of them).
pub fn summary(local: &[Battle], seed: &Seed, before: &str) -> HashMap<i64, Seen> {
    let mut all: HashMap<i64, Seen> = HashMap::new();
    let mut add = |account: i64, id: &str, fact: Fact| {
        if account <= 0 || (!before.is_empty() && id >= before) {
            return;
        }
        let s = all.entry(account).or_insert(Seen { n: 0, pct: 0.0, last: String::new(), facts: vec![], pr: None });
        s.facts.push(fact);
        if id > s.last.as_str() {
            s.last = id.into();
        }
    };
    for b in local {
        b.facts().for_each(|(account, fact)| add(account, &b.id, fact));
    }
    let have: HashSet<&str> = local.iter().map(|b| b.id.as_str()).collect();
    seed.seats().filter(|(_, id, _)| !have.contains(id)).for_each(|(account, id, fact)| add(account, id, fact));
    for s in all.values_mut() {
        s.n = s.facts.len() as u32;
        s.pct = s.facts.iter().map(|f| f.place).sum::<f64>() / s.n as f64;
    }
    all
}

/// An estimated PR and the band 80 % of the open profiles it was tested on fell into.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Pr {
    pub estimate: f64,
    pub low: f64,
    pub high: f64,
}

/// What the estimate needs of a ship; 0 and None for what is not known.
pub struct ShipFacts {
    pub expected_damage: f64,
    pub tier: f64,
    pub class: Option<&'static str>,
}

/// The model's short name of a catalogue ship type.
pub fn class(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "Destroyer" => "dd",
        "Cruiser" => "ca",
        "Battleship" => "bb",
        "AirCarrier" => "cv",
        "Submarine" => "ss",
        _ => return None,
    })
}

#[derive(Deserialize)]
struct Model {
    inputs: Vec<String>,
    k: Vec<f64>,
    mu: Vec<f64>,
    /// Intercept, then one per input.
    coef: Vec<f64>,
    err: Band,
}

/// By battles seen, from `n[i]` up: the 10 % and 90 % quantiles of estimate minus true PR.
#[derive(Deserialize)]
struct Band {
    n: Vec<usize>,
    q10: Vec<f64>,
    q90: Vec<f64>,
}

#[derive(Deserialize)]
pub struct Models {
    #[serde(flatten)]
    account: Model,
    cap: f64,
    classes: HashMap<String, Model>,
}

pub fn models() -> &'static Models {
    static MODELS: OnceLock<Models> = OnceLock::new();
    MODELS.get_or_init(|| serde_json::from_str(include_str!("../resources/seen-pr.json")).expect("seen-pr.json"))
}

impl Models {
    /// None for nobody seen.
    pub fn estimate(&self, facts: &[Fact], class: Option<&str>, ship: impl Fn(u64) -> ShipFacts) -> Option<Pr> {
        if facts.is_empty() {
            return None;
        }
        let m = class.and_then(|c| self.classes.get(c)).unwrap_or(&self.account);
        let inputs = inputs(facts, &ship);
        let mut v = m.coef[0];
        for (j, name) in m.inputs.iter().enumerate() {
            let (value, n) = inputs.get(name.as_str()).copied().unwrap_or_default();
            if n > 0.0 {
                v += m.coef[j + 1] * n / (n + m.k[j]) * (value - m.mu[j]);
            }
        }
        let i = m.err.n.iter().rposition(|lo| facts.len() >= *lo)?;
        let clamp = |x: f64| x.clamp(0.0, self.cap);
        Some(Pr { estimate: clamp(v), low: clamp(v + m.err.q10[i]), high: clamp(v + m.err.q90[i]) })
    }
}

fn inputs(facts: &[Fact], ship: &impl Fn(u64) -> ShipFacts) -> HashMap<&'static str, (f64, f64)> {
    let h = facts.len() as f64;
    let ships: Vec<ShipFacts> = facts.iter().map(|f| ship(f.ship)).collect();
    let all = || facts.iter().zip(&ships);
    let mean = |xs: &[f64]| if xs.is_empty() { (0.0, 0.0) } else { (xs.iter().sum::<f64>() / xs.len() as f64, xs.len() as f64) };
    let ratio = |xs: &[(&Fact, &ShipFacts)]| {
        let dealt: f64 = xs.iter().map(|(f, _)| f.damage).sum();
        if xs.is_empty() { (0.0, 0.0) } else { (dealt / xs.iter().map(|(_, s)| s.expected_damage).sum::<f64>(), xs.len() as f64) }
    };
    let of = |key: fn(&Fact) -> f64| mean(&facts.iter().map(key).collect::<Vec<_>>());
    let with_dmg: Vec<_> = all().filter(|(_, s)| s.expected_damage > 0.0).collect();
    let classed: Vec<_> = all().filter_map(|(_, s)| s.class).collect();
    let mut v = HashMap::from([
        ("dmg", ratio(&with_dmg)),
        ("tier", mean(&ships.iter().map(|s| s.tier).filter(|t| *t > 0.0).collect::<Vec<_>>())),
        ("place", of(|f| f.place)),
        ("xpr", of(|f| f.xpr)),
        ("win", of(|f| f.win as u8 as f64)),
        ("life", of(|f| f.life)),
    ]);
    for c in ["dd", "bb", "cv", "ss"] {
        let share = classed.iter().filter(|x| **x == c).count() as f64 / classed.len() as f64;
        v.insert(c, if classed.is_empty() { (0.0, 0.0) } else { (share, classed.len() as f64) });
    }
    for (c, dmg, xpr) in [("dd", "dmg_dd", "xpr_dd"), ("ca", "dmg_ca", "xpr_ca"), ("bb", "dmg_bb", "xpr_bb"), ("cv", "dmg_cv", "xpr_cv")] {
        let mine: Vec<_> = with_dmg.iter().copied().filter(|(_, s)| s.class == Some(c)).collect();
        v.insert(dmg, (if mine.is_empty() { 0.0 } else { (ratio(&mine).0 - 1.0) * mine.len() as f64 / h }, h));
        let mine: Vec<f64> = all().filter(|(_, s)| s.class == Some(c)).map(|(f, _)| f.xpr).collect();
        v.insert(xpr, (if mine.is_empty() { 0.0 } else { (mean(&mine).0 - 1.0) * mine.len() as f64 / h }, h));
    }
    let (dmg, xpr) = (v["dmg"], v["xpr"]);
    v.insert("dmg2", (if dmg.1 > 0.0 { (dmg.0 - 1.0).powi(2) } else { 0.0 }, dmg.1));
    v.insert("xpr2", ((xpr.0 - 1.0).powi(2), h));
    v
}

/// `summary` of the table in the data folder `data` and the built-in one.
pub fn before(data: &Path, id: &str) -> HashMap<i64, Seen> {
    summary(&read(&data.join(FILE)), seed(), id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recent::digest::tests::{arena, packet, player};
    use serde_json::json;

    /// Me (1) with 2 and 3 against 4 and 5, client 15.11; `winner` is a team, -1 a draw.
    fn results(winner: i64) -> Value {
        let row = |account: i64, team: i64, xp: i64, damage: i64| {
            let mut r = player(account, team, 0, true, 600.0);
            (r[415], r[438]) = (json!(xp), json!(damage));
            r
        };
        packet(1, winner, vec![row(1, 0, 900, 50_000), row(2, 0, 1200, 80_000), row(3, 0, 900, 1000), row(4, 1, 700, 30_000), row(5, 1, 100, 0)])
    }

    #[test]
    fn a_battle_is_read_from_its_results_and_recorded_once() {
        let b = battle(&arena("15,11,0,1"), &results(0), "20261212_025530").unwrap();
        let of = |account: i64| *b.players.iter().find(|p| p.account == account).unwrap();
        assert_eq!((b.win, b.players.len()), (Some(true), 5));
        assert_eq!(of(2), Player { account: 2, ship: 3529455312, ally: true, xp: 1200, damage: 80_000, rank: 1, life: 600 });
        assert_eq!([1, 3, 4, 5].map(|a| (of(a).ally, of(a).rank)), [(true, 2), (true, 2), (false, 1), (false, 2)]);
        assert_eq!(battle(&arena("15,11,0,1"), &results(1), "20261212_025530").unwrap().win, Some(false));
        assert_eq!(battle(&arena("15,11,0,1"), &results(-1), "20261212_025530").unwrap().win, None);

        let dir = std::env::temp_dir().join(format!("potato-radar-seen-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(FILE);
        let table = Table::open(path.clone());
        assert!(!table.has("20261212_025530"));
        assert!(table.record(&arena("15,11,0,1"), &results(0), "20261212_025530"));
        assert!(table.record(&arena("15,11,0,1"), &results(0), "20261212_025530"));
        // another mode: only that it has been read
        let mut ranked = arena("15,11,0,1");
        ranked["matchGroup"] = json!("ranked");
        assert!(table.record(&ranked, &results(0), "20261212_031000"));
        let mut room = arena("15,11,0,1");
        room["playersPerTeam"] = json!(1);
        assert_eq!(battle(&room, &results(0), "20261212_032000").unwrap().players, []);
        // rows of no known layout: not recorded, to be tried again
        let mut odd = results(0);
        odd["playersPublicInfo"].as_object_mut().unwrap().values_mut().for_each(|r| r.as_array_mut().unwrap().push(json!(0)));
        assert!(!table.record(&arena("15,11,0,1"), &odd, "20261212_040000"));
        // the next start of the program knows them, and a line written twice by two programs counts once
        let again = Table::open(path.clone());
        assert!(again.record(&arena("15,11,0,1"), &results(0), "20261212_025530") && again.has("20261212_031000") && !again.has("20261212_040000"));
        let mut text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.lines().count(), 2);
        text += text.clone().lines().next().unwrap();
        std::fs::write(&path, text).unwrap();
        let read = read(&path);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(read, [b, Battle { id: "20261212_031000".into(), win: Some(true), players: vec![] }]);
    }

    #[test]
    fn a_battle_told_again_counts_as_its_last_line() {
        let dir = std::env::temp_dir().join(format!("potato-radar-seen-redo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (path, id) = (dir.join(FILE), "20261215_211927");
        let table = Table::open(path.clone());
        assert!(table.record(&arena("15,11,0,1"), &results(0), id) && !table.not_random(id));
        let mut room = arena("15,11,0,1");
        room["matchGroup"] = json!("training");
        assert!(table.redo(&room, &results(0), id) && table.not_random(id));
        // told as it is already: nothing written
        assert!(table.redo(&room, &results(0), id));
        let lines = std::fs::read_to_string(&path).unwrap().lines().count();
        let (again, read) = (Table::open(path.clone()), read(&path));
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(lines == 2 && again.not_random(id));
        assert_eq!(read, [Battle { id: id.into(), win: Some(true), players: vec![] }]);
    }

    #[test]
    fn a_battle_in_the_seed_and_in_the_local_table_counts_once() {
        let player = |account: i64, ally: bool, xp: u32, rank: u32, life: u32| Player { account, ship: 1, ally, xp, damage: 1000, rank, life };
        // 7 was the best of two on his team in the first battle, which the seed has as well; 6 was sunk halfway
        let local = [Battle { id: "20260101_000000".into(), win: Some(true), players: vec![player(7, true, 300, 1, 600), player(6, true, 100, 2, 300), player(5, false, 0, 1, 600)] }];
        let seed = Seed { battles: vec!["20260101_000000".into(), "20260102_000000".into()], seen: HashMap::from([(7, vec![0, 1, 1, 1000, 900, 1000, 1000, 1, 2, 0, 500, 750, 800, 250]), (8, vec![1, 2, 1, 0, 500, 1000, 1000])]) };
        let all = summary(&local, &seed, "");
        let (seven, then) = (&all[&7], Fact { ship: 2, win: false, damage: 500.0, place: 0.75, xpr: 0.8, life: 0.25 });
        // 0.25 here, 0.75 from the seed's other battle
        assert_eq!((seven.n, seven.pct, seven.last.as_str()), (2, 0.5, "20260102_000000"));
        assert_eq!(seven.facts, [Fact { ship: 1, win: true, damage: 1000.0, place: 0.25, xpr: 1.5, life: 1.0 }, then]);
        assert_eq!(all[&6].facts[0], Fact { ship: 1, win: true, damage: 1000.0, place: 0.75, xpr: 0.5, life: 0.5 });
        // nobody on his team scored: xpr 1
        assert_eq!((all[&5].n, all[&5].pct, all[&5].facts[0].xpr, all[&5].facts[0].win), (1, 0.5, 1.0, false));
        assert_eq!((all[&8].n, all[&8].pct), (1, 0.5));
        // never seen: nothing
        assert!(!all.contains_key(&9));
        // as it stood before the second battle
        let then = summary(&local, &seed, "20260102_000000");
        assert_eq!((then[&7].n, then[&7].pct, then[&7].last.as_str()), (1, 0.25, "20260101_000000"));
        assert!(!then.contains_key(&8));
        assert!(summary(&local, &seed, "20260101_000000").is_empty());
    }

    #[test]
    fn the_built_in_table_is_whole() {
        let seed = seed();
        assert!(!seed.seen.is_empty() && seed.battles.is_sorted());
        assert!(seed.seen.keys().all(|&acc| acc > 0));
        assert!(seed.seen.values().all(|runs| !runs.is_empty() && runs.len() % SEED_STRIDE == 0));
        assert_eq!(seed.seats().count(), seed.seen.values().map(|r| r.len() / SEED_STRIDE).sum::<usize>());
        assert!(seed.seats().all(|(_, _, f)| f.place <= 1.0 && f.life <= 1.0));
        assert!(models().classes.len() == 5 && models().cap == 3000.0);
    }

    #[test]
    fn bot_seats_do_not_enter_the_seen_table() {
        let mut a = arena("15,11,0,1");
        a["playersPerTeam"] = json!(12);
        let row = |account: i64, name: &str, team: i64, xp: i64, damage: i64| {
            let mut r = player(account, team, 0, true, 600.0);
            (r[1], r[415], r[438]) = (json!(name), json!(xp), json!(damage));
            r
        };
        let res = packet(
            2900000001,
            0,
            vec![
                row(2900000001, "Player_01", 0, 900, 50_000),
                row(-1000001, ":Bot_01:", 0, 1500, 80_000),
                row(2900000002, "Player_02", 1, 700, 30_000),
                row(-1000002, ":Bot_02:", 1, 1200, 40_000),
            ],
        );
        let b = battle(&a, &res, "20261215_000001").unwrap();
        assert_eq!(b.players.len(), 2);
        assert!(b.players.iter().all(|p| p.account > 0));
        assert_eq!(b.players.iter().find(|p| p.account == 2900000001).unwrap().rank, 1);
        let facts: Vec<_> = b.facts().collect();
        assert_eq!(facts.len(), 2);
        assert!(facts.iter().all(|(acc, f)| *acc > 0 && f.place > 0.0 && f.place < 1.0 && f.xpr.is_finite()));
        assert_eq!(facts.iter().find(|(acc, _)| *acc == 2900000001).unwrap().1.place, 0.5);
    }

    #[test]
    fn training_room_replay_records_no_seats_in_seen_table() {
        let dir = std::env::temp_dir().join(format!("potato-radar-seen-room-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(FILE);
        let table = Table::open(path.clone());
        for (id, per_team) in [("20261213_195752", 1), ("20261214_031846", 3)] {
            let mut room = arena("15,11,0,1");
            (room["matchGroup"], room["playersPerTeam"], room["mapName"]) = (json!("pvp"), json!(per_team), json!("spaces/00_CO_ocean"));
            assert!(table.record(&room, &results(0), id));
            assert!(table.not_random(id));
        }
        let rows = read(&path);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|b| b.players.is_empty()));
        assert!(summary(&rows, &Seed { battles: vec![], seen: HashMap::new() }, "").is_empty());
    }
}
