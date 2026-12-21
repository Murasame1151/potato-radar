//! What every player did in the random battles this machine has seen: `seen.jsonl` in the data folder, one line per
//! battle, added when its finished replay is read (`recent::store`, `history::Settler`), plus the table built into the
use crate::recent::digest;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

/// The table's name in the data folder.
pub const FILE: &str = "seen.jsonl";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Battle {
    /// `yyyymmdd_hhmmss`, as `recent::Row::id`.
    pub id: String,
    /// The recording player's team won; None after a draw.
    pub win: Option<bool>,
    /// Empty for non-random battles or deliberately uncounted random battles (`uncounted`): the line then only says
    /// that the replay has been read.
    #[serde(rename = "p")]
    pub players: Vec<Player>,
    /// True for a random battle whose seats were left out on purpose (Lesta results without per-player damage), so
    /// `Table::not_random` does not mistake its empty `p` for a non-random mode and drop its `recent.jsonl` row.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub uncounted: bool,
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
    /// None where the results do not have it: a Lesta battle's, for allies and for enemies the client did not see
    /// enough of (`live::lesta::sighted`).
    pub damage: Option<u32>,
    /// Place by `xp` in his own team, 1 = most; players with the same `xp` share the better place.
    pub rank: u32,
    /// Seconds until sunk, or the battle length.
    pub life: u32,
}

type Packed = (i64, u64, u8, u32, Option<u32>, u32, u32);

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
    /// `Player::damage`.
    pub damage: Option<f64>,
    /// (place by base xp − 0.5) / team size, 0 = best.
    pub place: f64,
    /// His base xp / his team's mean (bots included).
    pub xpr: f64,
    /// Seconds alive / the longest of anyone in the battle.
    pub life: f64,
}

impl Battle {
    /// Whether this line marks a non-random battle (empty `p` and not a deliberately uncounted random battle).
    pub(crate) fn is_not_random(&self) -> bool {
        self.players.is_empty() && !self.uncounted
    }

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
            (p.account, Fact { ship: p.ship, win: self.win == Some(p.ally), damage: p.damage.map(f64::from), place: (p.rank as f64 - 0.5) / size, xpr, life: (p.life as f64 / longest).min(1.0) })
        })
    }
}

/// Everyone in the results packet of a finished replay; `id` is the replay's name prefix. None when the packet's
/// columns are of no known layout (`digest::columns`) or it has no row for the recording player. Never `uncounted`: a
/// Lesta random battle has its seats too, with the damage it knows (`Player::damage`); `uncounted` lines are older ones.
pub fn battle(arena: &Value, results: &Value, id: &str) -> Option<Battle> {
    let rows: Vec<&Vec<Value>> = results["playersPublicInfo"].as_object()?.values().filter_map(Value::as_array).collect();
    let int = |r: &[Value], i: usize| r.get(i).and_then(Value::as_i64);
    let num = |r: &[Value], i: usize| r.get(i).and_then(Value::as_f64).unwrap_or(0.0) as u32; // null = 0
    let me = results["accountDBID"].as_i64()?;
    let mine = *rows.iter().find(|r| int(r, digest::ACCOUNT) == Some(me))?;
    let version = arena["clientVersionFromExe"].as_str()?.split(',').take(2).collect::<Vec<_>>().join(".");
    let c = digest::columns(&version, mine.len(), crate::live::lesta::is(arena))?;
    let (team, winner) = (int(mine, digest::TEAM), results["commonList"][3].as_i64()?);
    // Lesta's results have no one's damage but the user's (`fullDataList`): the others' is what the client saw of the
    // enemies it had in sight long enough (`lesta::add_sighted`), and unknown for the rest
    let damage = |r: &[Value]| match int(r, digest::ACCOUNT) {
        _ if !c.own_full => Some(num(r, c.damage)),
        Some(a) if a == me => digest::full_row(c, results).map(|full| num(full, c.damage)),
        Some(a) if int(r, digest::TEAM).zip(team).is_some_and(|(s, t)| s != t) => {
            results[crate::live::lesta::SIGHTED][a.to_string()].as_u64().and_then(|d| u32::try_from(d).ok())
        }
        _ => None,
    };
    let random = crate::arena::human_random_json(arena);
    let is_bot = |r: &[Value]| int(r, digest::ACCOUNT).is_some_and(|a| a <= 0) || r.get(1).and_then(Value::as_str).is_some_and(crate::arena::is_bot_name);
    let humans: Vec<&Vec<Value>> = rows.iter().copied().filter(|r| !is_bot(r)).collect();
    let player = |r: &&Vec<Value>| {
        let (side, xp) = (int(r, digest::TEAM), num(r, c.raw_exp));
        let above = humans.iter().filter(|o| int(o, digest::TEAM) == side && num(o, c.raw_exp) > xp).count();
        Some(Player { account: int(r, digest::ACCOUNT)?, ship: r.get(digest::SHIP)?.as_u64()?, ally: side == team, xp, damage: damage(r), rank: 1 + above as u32, life: num(r, c.life) })
    };
    let players = humans.iter().filter(|_| random).filter_map(player).collect();
    Some(Battle { id: id.into(), win: (winner != -1).then_some(Some(winner) == team), players, uncounted: false })
}

static READ_CACHE: OnceLock<Mutex<HashMap<PathBuf, ((u64, Option<SystemTime>), Arc<Vec<Battle>>)>>> = OnceLock::new();

fn invalidate_read_cache(path: &Path) {
    if let Some(cache) = READ_CACHE.get() {
        cache.lock().unwrap_or_else(|e| e.into_inner()).remove(path);
    }
}

fn read_cached(path: &Path) -> Arc<Vec<Battle>> {
    let stamp = std::fs::metadata(path).ok().map(|m| (m.len(), m.modified().ok()));
    if let Some(stamp) = stamp {
        let cache = READ_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        if let Some((old, battles)) = cache.lock().unwrap_or_else(|e| e.into_inner()).get(path).cloned() {
            if old == stamp {
                return battles;
            }
        }
        let battles = Arc::new(read(path));
        cache.lock().unwrap_or_else(|e| e.into_inner()).insert(path.to_path_buf(), (stamp, Arc::clone(&battles)));
        return battles;
    }
    invalidate_read_cache(path);
    Arc::new(Vec::new())
}

/// The battles in `path`, each id once as its last line has it (`Table::redo`); lines that do not parse are skipped,
/// no file is no battles.
pub fn read(path: &Path) -> Vec<Battle> {
    let mut at = HashMap::new();
    let mut out = Vec::new();
    let bytes = std::fs::read(path).unwrap_or_default();
    for b in bytes.split(|b| *b == b'\n').filter_map(|l| serde_json::from_slice::<Battle>(l).ok()).filter(|b| crate::history::is_id(&b.id)) {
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
    /// Battle id -> it is not a random one (`Battle::is_not_random`).
    ids: Mutex<HashMap<String, bool>>,
    /// Random battles whose stored `seen.jsonl` entry still contains a bot seat (`account <= 0`).
    bots: Mutex<HashSet<String>>,
}

impl Table {
    pub fn open(path: PathBuf) -> Self {
        let battles = read(&path);
        let bots = battles.iter().filter(|b| b.players.iter().any(|p| p.account <= 0)).map(|b| b.id.clone()).collect();
        let ids = battles
            .into_iter()
            .map(|b| {
                let bare = b.is_not_random();
                (b.id, bare)
            })
            .collect();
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
        if !crate::history::is_id(id) {
            return false;
        }
        let mut ids = self.ids.lock().unwrap();
        if ids.contains_key(id) {
            return true;
        }
        battle(arena, results, id).is_some_and(|b| self.add(&mut ids, b, id))
    }

    /// The battle once more, as these results tell its mode (`arena::settle_group`): a line after the one an older
    /// version wrote, which `read` takes instead. True when the table has it as it should.
    pub fn redo(&self, arena: &Value, results: &Value, id: &str) -> bool {
        if !crate::history::is_id(id) {
            return false;
        }
        let mut ids = self.ids.lock().unwrap();
        let Some(b) = battle(arena, results, id) else { return false };
        ids.get(id) == Some(&b.is_not_random()) || self.add(&mut ids, b, id)
    }

    /// Marks `id` as not a random battle without a replay (e.g. told from its log): appends an empty-player line
    /// so `not_random(id)` becomes true and `read` drops any earlier seats for `id`. No-op if already marked.
    pub fn mark_not_random(&self, id: &str) -> bool {
        if !crate::history::is_id(id) {
            return false;
        }
        let mut ids = self.ids.lock().unwrap();
        if ids.get(id) == Some(&true) {
            return true;
        }
        self.add(&mut ids, Battle { id: id.into(), win: None, players: Vec::new(), uncounted: false }, id)
    }

    fn add(&self, ids: &mut HashMap<String, bool>, b: Battle, id: &str) -> bool {
        if !crate::history::is_id(id) || b.id != id {
            return false;
        }
        if !crate::own::absent(&self.path) && !crate::own::file(&self.path) {
            eprintln!("观察表不是普通文件，不写入");
            return false;
        }
        let (line, bare) = (serde_json::to_string(&b).unwrap_or_default(), b.is_not_random());
        // one line, one write: a reader sees the battle whole or not at all
        let added = std::fs::OpenOptions::new().create(true).append(true).open(&self.path).and_then(|mut f| f.write_all(format!("{line}\n").as_bytes()));
        match added {
            Ok(()) => {
                invalidate_read_cache(&self.path);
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

    /// Merges backup lines from `theirs` into `self.path` and the in-memory table, keeping the last line per battle id.
    pub fn merge_bytes(&self, theirs: &[u8]) -> std::io::Result<usize> {
        let mut ids = self.ids.lock().unwrap_or_else(|e| e.into_inner());
        merge_file_inner(&self.path, theirs, Some((&mut ids, &self.bots)))
    }
}

/// Merges backup lines from `theirs` into `path` on disk when no running `Table` is held, keeping the last line per id.
pub fn merge_file(path: &Path, theirs: &[u8]) -> std::io::Result<usize> {
    merge_file_inner(path, theirs, None)
}

fn merge_file_inner(path: &Path, theirs: &[u8], mem: Option<(&mut HashMap<String, bool>, &Mutex<HashSet<String>>)>) -> std::io::Result<usize> {
    if !crate::own::absent(path) && !crate::own::file(path) {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("{} 不是普通文件", path.display())));
    }
    let mine = match std::fs::read(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        read => read?,
    };
    let parse_battle = |line: &[u8]| serde_json::from_slice::<Battle>(line).ok().filter(|b| crate::history::is_id(&b.id));
    let mut have: HashSet<String> = mine.split(|b| *b == b'\n').filter_map(|l| parse_battle(l).map(|b| b.id)).collect();
    if let Some((ids, _)) = &mem {
        have.extend(ids.keys().cloned());
    }
    let mut chosen: Vec<(Battle, &[u8])> = Vec::new();
    let mut pos: HashMap<String, usize> = HashMap::new();
    for line in theirs.split(|b| *b == b'\n') {
        let Some(b) = parse_battle(line) else { continue };
        if have.contains(&b.id) {
            continue;
        }
        match pos.get(&b.id).copied() {
            Some(i) => chosen[i] = (b, line),
            None => {
                pos.insert(b.id.clone(), chosen.len());
                chosen.push((b, line));
            }
        }
    }
    if chosen.is_empty() {
        return Ok(0);
    }
    let mut add = if mine.is_empty() || mine.ends_with(b"\n") { Vec::new() } else { b"\n".to_vec() };
    for (_, line) in &chosen {
        add.extend_from_slice(line);
        add.push(b'\n');
    }
    std::fs::OpenOptions::new().create(true).append(true).open(path)?.write_all(&add)?;
    invalidate_read_cache(path);
    if let Some((ids, bots_lock)) = mem {
        let mut bots = bots_lock.lock().unwrap_or_else(|e| e.into_inner());
        for (b, _) in &chosen {
            if b.players.iter().any(|p| p.account <= 0) {
                bots.insert(b.id.clone());
            } else {
                bots.remove(&b.id);
            }
            ids.insert(b.id.clone(), b.is_not_random());
        }
    }
    Ok(chosen.len())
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
                let fact = Fact { ship: r[1], win: r[2] == 1, damage: Some(r[3] as f64), place: r[4] as f64 / 1000.0, xpr: r[5] as f64 / 1000.0, life: r[6] as f64 / 1000.0 };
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
        let dealt: f64 = xs.iter().filter_map(|(f, _)| f.damage).sum();
        if xs.is_empty() { (0.0, 0.0) } else { (dealt / xs.iter().map(|(_, s)| s.expected_damage).sum::<f64>(), xs.len() as f64) }
    };
    let of = |key: fn(&Fact) -> f64| mean(&facts.iter().map(key).collect::<Vec<_>>());
    let with_dmg: Vec<_> = all().filter(|(f, s)| f.damage.is_some() && s.expected_damage > 0.0).collect();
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
    // over the battles whose damage is known (a Lesta one may not be): one without it counts for no class's damage
    let hd = facts.iter().filter(|f| f.damage.is_some()).count() as f64;
    for (c, dmg, xpr) in [("dd", "dmg_dd", "xpr_dd"), ("ca", "dmg_ca", "xpr_ca"), ("bb", "dmg_bb", "xpr_bb"), ("cv", "dmg_cv", "xpr_cv")] {
        let mine: Vec<_> = with_dmg.iter().copied().filter(|(_, s)| s.class == Some(c)).collect();
        v.insert(dmg, (if mine.is_empty() { 0.0 } else { (ratio(&mine).0 - 1.0) * mine.len() as f64 / hd }, hd));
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
    let battles = read_cached(&data.join(FILE));
    summary(&battles, seed(), id)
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
        assert_eq!(of(2), Player { account: 2, ship: 3529455312, ally: true, xp: 1200, damage: Some(80_000), rank: 1, life: 600 });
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
        assert_eq!(read, [b, Battle { id: "20261212_031000".into(), win: Some(true), players: vec![], uncounted: false }]);
    }

    /// Lesta's results: the user's damage from his full row, an enemy's where the client saw enough of him, else none;
    /// a battle without damage counts for the rest of the estimate but not for its damage.
    #[test]
    fn a_lesta_battle_has_the_damage_it_can_know() {
        let mut rows = serde_json::Map::new();
        for (account, team, xp) in [(1i64, 0i64, 900), (2, 0, 800), (3, 1, 700), (4, 1, 600)] {
            let mut r = vec![json!(0); 124];
            (r[0], r[6], r[7], r[20], r[29], r[31]) = (json!(account), json!(team), json!(3529455312u64), json!(600.0), json!(true), json!(xp));
            rows.insert(account.to_string(), Value::from(r));
        }
        let mut full = rows["1"].as_array().unwrap().clone();
        full.resize(602, json!(0));
        full[127] = json!(41109);
        let mut results = json!({ "accountDBID": 1, "commonList": [0, 0, 0, 0], "playersPublicInfo": rows, "fullDataList": full });
        results[crate::live::lesta::SIGHTED] = json!({ "3": 52000 });
        let mut arena = arena("26,12,0,8873943");
        arena["playersPerTeam"] = json!(12);
        let b = battle(&arena, &results, "20261216_120000").unwrap();
        let damage = |a: i64| b.players.iter().find(|p| p.account == a).unwrap().damage;
        assert_eq!([1, 2, 3, 4].map(damage), [Some(41109), None, Some(52000), None]);
        // through the file and back
        let back: Battle = serde_json::from_str(&serde_json::to_string(&b).unwrap()).unwrap();
        assert_eq!(back, b);
        let facts = |damage: Option<f64>| Fact { ship: 1, win: true, damage, place: 0.5, xpr: 1.0, life: 1.0 };
        let ship = |_| ShipFacts { expected_damage: 40000.0, tier: 10.0, class: None };
        assert_eq!(inputs(&[facts(Some(40000.0)), facts(None)], &ship)["dmg"], (1.0, 1.0));
    }

    /// A class's damage is over the battles whose damage is known too (blind review 2026-12-18: it was over all of them,
    /// so unknown ones read as damage as expected).
    #[test]
    fn audit_b18_2_a_class_damage_is_over_the_battles_it_is_known_in() {
        let facts = |damage: Option<f64>| Fact { ship: 1, win: true, damage, place: 0.5, xpr: 1.0, life: 1.0 };
        let bb = |_| ShipFacts { expected_damage: 40000.0, tier: 10.0, class: Some("bb") };
        assert_eq!(inputs(&[facts(None), facts(None)], &bb)["dmg_bb"].1, 0.0);
        let mut mixed = vec![facts(Some(8000.0))];
        mixed.extend((0..9).map(|_| facts(None)));
        let (value, n) = inputs(&mixed, &bb)["dmg_bb"];
        assert!((value + 0.8).abs() < 1e-9 && n == 1.0, "{value} {n}");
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
        assert_eq!(read, [Battle { id: id.into(), win: Some(true), players: vec![], uncounted: false }]);
    }

    #[test]
    fn a_battle_in_the_seed_and_in_the_local_table_counts_once() {
        let player = |account: i64, ally: bool, xp: u32, rank: u32, life: u32| Player { account, ship: 1, ally, xp, damage: Some(1000), rank, life };
        // 7 was the best of two on his team in the first battle, which the seed has as well; 6 was sunk halfway
        let local = [Battle { id: "20260101_000000".into(), win: Some(true), players: vec![player(7, true, 300, 1, 600), player(6, true, 100, 2, 300), player(5, false, 0, 1, 600)], uncounted: false }];
        let seed = Seed { battles: vec!["20260101_000000".into(), "20260102_000000".into()], seen: HashMap::from([(7, vec![0, 1, 1, 1000, 900, 1000, 1000, 1, 2, 0, 500, 750, 800, 250]), (8, vec![1, 2, 1, 0, 500, 1000, 1000])]) };
        let all = summary(&local, &seed, "");
        let (seven, then) = (&all[&7], Fact { ship: 2, win: false, damage: Some(500.0), place: 0.75, xpr: 0.8, life: 0.25 });
        // 0.25 here, 0.75 from the seed's other battle
        assert_eq!((seven.n, seven.pct, seven.last.as_str()), (2, 0.5, "20260102_000000"));
        assert_eq!(seven.facts, [Fact { ship: 1, win: true, damage: Some(1000.0), place: 0.25, xpr: 1.5, life: 1.0 }, then]);
        assert_eq!(all[&6].facts[0], Fact { ship: 1, win: true, damage: Some(1000.0), place: 0.75, xpr: 0.5, life: 0.5 });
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

    /// The user's own damage only from a full row at the known length, else unknown (blind review 2026-12-18).
    #[test]
    fn audit_b18_5_own_damage_needs_the_full_row_at_the_known_length() {
        let mut a = arena("26,12,0,8873943");
        a["playersPerTeam"] = json!(12);
        let mut rows = serde_json::Map::new();
        for (account, team, xp) in [(1i64, 0i64, 900), (3, 1, 700)] {
            let mut r = vec![json!(0); 124];
            (r[0], r[6], r[7], r[20], r[29], r[31]) = (json!(account), json!(team), json!(3529455312u64), json!(600.0), json!(true), json!(xp));
            rows.insert(account.to_string(), Value::from(r));
        }
        let make_results = |full: Option<Vec<Value>>| {
            let mut res = json!({ "accountDBID": 1, "commonList": [0, 0, 0, 0], "playersPublicInfo": rows });
            res[crate::live::lesta::SIGHTED] = json!({ "3": 52000 });
            if let Some(f) = full {
                res["fullDataList"] = Value::from(f);
            }
            res
        };
        let full_of = |len: usize| {
            let mut f = vec![json!(0); len];
            if len > 127 {
                f[127] = json!(41109);
            }
            f
        };
        let damages = |res: &Value| {
            let b = battle(&a, res, "20261216_120000").unwrap();
            [1, 3].map(|acc| b.players.iter().find(|p| p.account == acc).unwrap().damage)
        };
        assert_eq!(damages(&make_results(Some(full_of(0)))), [None, Some(52000)]);
        assert_eq!(damages(&make_results(Some(full_of(601)))), [None, Some(52000)]);
        assert_eq!(damages(&make_results(Some(full_of(603)))), [None, Some(52000)]);
        assert_eq!(damages(&make_results(None)), [None, Some(52000)]);
        assert_eq!(damages(&make_results(Some(full_of(602)))), [Some(41109), Some(52000)]);
    }

    #[test]
    fn audit_b18_8_a_sighted_value_out_of_range_is_not_taken() {
        let mut a = arena("26,12,0,8873943");
        a["playersPerTeam"] = json!(12);
        let mut rows = serde_json::Map::new();
        for (account, team, xp) in [(1i64, 0i64, 900), (3, 1, 700), (4, 1, 600), (5, 1, 500), (6, 1, 400), (7, 1, 300)] {
            let mut r = vec![json!(0); 124];
            (r[0], r[6], r[7], r[20], r[29], r[31]) = (json!(account), json!(team), json!(3529455312u64), json!(600.0), json!(true), json!(xp));
            rows.insert(account.to_string(), Value::from(r));
        }
        let mut full = vec![json!(0); 602];
        full[127] = json!(41109);
        let mut res = json!({ "accountDBID": 1, "commonList": [0, 0, 0, 0], "playersPublicInfo": rows, "fullDataList": full });
        res[crate::live::lesta::SIGHTED] = json!({ "3": 4_294_967_296u64, "4": u64::MAX, "5": -1, "6": 12.5, "7": u32::MAX });
        let b = battle(&a, &res, "20261216_120000").unwrap();
        let got = [3, 4, 5, 6, 7].map(|acc| b.players.iter().find(|p| p.account == acc).unwrap().damage);
        assert_eq!(got, [None, None, None, None, Some(u32::MAX)]);
    }

    #[test]
    fn audit_b18_9_an_ally_never_reads_sighted() {
        let mut a = arena("26,12,0,8873943");
        a["playersPerTeam"] = json!(12);
        let mut rows = serde_json::Map::new();
        for (account, team, xp) in [(1i64, 0i64, 900), (2, 0, 800), (3, 1, 700)] {
            let mut r = vec![json!(0); 124];
            (r[0], r[6], r[7], r[20], r[29], r[31]) = (json!(account), json!(team), json!(3529455312u64), json!(600.0), json!(true), json!(xp));
            rows.insert(account.to_string(), Value::from(r));
        }
        let mut res = json!({ "accountDBID": 1, "commonList": [0, 0, 0, 0], "playersPublicInfo": rows });
        res[crate::live::lesta::SIGHTED] = json!({ "1": 11111, "2": 22222, "3": 33333 });
        let damages = |r: &Value| {
            let b = battle(&a, r, "20261216_120000").unwrap();
            [1, 2, 3].map(|acc| b.players.iter().find(|p| p.account == acc).unwrap().damage)
        };
        assert_eq!(damages(&res), [None, None, Some(33333)]);
        let mut full = vec![json!(0); 602];
        full[127] = json!(41109);
        res["fullDataList"] = Value::from(full);
        assert_eq!(damages(&res), [Some(41109), None, Some(33333)]);
    }

    #[test]
    fn mark_not_random_appends_empty_battle_and_overrides_prior_seats() {
        let dir = std::env::temp_dir().join(format!("potato-radar-seen-mark-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (path, id) = (dir.join(FILE), "20261214_100000");
        let table = Table::open(path.clone());
        assert!(table.record(&arena("15,11,0,1"), &results(0), id) && !table.not_random(id));
        assert!(table.mark_not_random(id) && table.not_random(id));
        assert!(table.mark_not_random(id));
        let lines = std::fs::read_to_string(&path).unwrap().lines().count();
        let rows = read(&path);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(lines, 2);
        assert_eq!(rows, [Battle { id: id.into(), win: None, players: vec![], uncounted: false }]);
    }

    #[test]
    fn lesta_random_battle_without_damage_column_records_seats_with_unknown_damage() {
        let mut lesta_arena = arena("26,12,0,8873943");
        lesta_arena["playersPerTeam"] = json!(12);
        let row = |account: i64, team: i64| {
            let mut r = vec![json!(0); 124];
            (r[0], r[1], r[6], r[7], r[20], r[29], r[31]) = (json!(account), json!(format!("p{account}")), json!(team), json!(3529455312u64), json!(600.0), json!(true), json!(1000));
            r
        };
        let lesta_results = packet(1, 0, vec![row(1, 0), row(2, 0), row(3, 1), row(4, 1)]);

        let b = battle(&lesta_arena, &lesta_results, "20261218_050000").unwrap();
        // no fullDataList and nothing sighted: every seat is there, no one's damage known (never a zero)
        assert!(b.players.len() == 4 && b.players.iter().all(|p| p.damage.is_none()) && !b.uncounted);

        let dir = std::env::temp_dir().join(format!("potato-radar-seen-lesta-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(FILE);
        let table = Table::open(path.clone());
        assert!(table.record(&lesta_arena, &lesta_results, "20261218_050000"));
        assert!(table.has("20261218_050000"));
        assert!(!table.not_random("20261218_050000"));
        assert_eq!(read(&path), [b]);

        let mut lesta_training_arena = lesta_arena.clone();
        lesta_training_arena["matchGroup"] = json!("training");
        let tr = battle(&lesta_training_arena, &lesta_results, "20261218_051000").unwrap();
        assert!(tr.players.is_empty() && !tr.uncounted);
        assert!(table.record(&lesta_training_arena, &lesta_results, "20261218_051000") && table.not_random("20261218_051000"));

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    /// a2dd96b's point on this branch's rule: a Lesta battle is remembered (not read again on every start) and its
    /// unknown damage counts for no damage, though its seats count for the rest (`a_lesta_battle_has_the_damage_it_can_know`).
    fn lesta_random_battle_without_damage_is_remembered_without_damage() {
        let mut lesta_arena = arena("26,12,0,8873943");
        lesta_arena["playersPerTeam"] = json!(12);
        let lesta_row = |account: i64, team: i64| {
            let mut r = vec![json!(0); 124];
            (r[0], r[1], r[6], r[7], r[20], r[29], r[31]) = (json!(account), json!(format!("p{account}")), json!(team), json!(3529455312u64), json!(600.0), json!(true), json!(1000));
            r
        };
        let lesta_results = packet(1, 0, vec![lesta_row(1, 0), lesta_row(2, 0), lesta_row(6, 1), lesta_row(7, 1)]);

        let dir = std::env::temp_dir().join(format!("potato-radar-seen-lesta-keep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(FILE);
        let table = Table::open(path.clone());
        assert!(table.record(&arena("15,11,0,1"), &results(0), "20261218_040000"));

        let empty_seed = Seed { battles: vec![], seen: HashMap::new() };

        assert!(table.record(&lesta_arena, &lesta_results, "20261218_050000"));
        assert!(table.has("20261218_050000"));
        assert!(!table.not_random("20261218_050000"));

        let reopened = Table::open(path.clone());
        assert!(reopened.has("20261218_050000"));
        assert!(!reopened.not_random("20261218_050000"));

        let stored = read(&path);
        let entry = stored.iter().find(|b| b.id == "20261218_050000").unwrap();
        assert!(entry.players.len() == 4 && entry.players.iter().all(|p| p.damage.is_none()) && !entry.uncounted);

        let after_summary = summary(&stored, &empty_seed, "");
        assert!(after_summary[&6].facts.iter().all(|f| f.damage.is_none()));

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn read_and_merge_drop_unvalidated_battle_ids() {
        let valid = "20261216_100000";
        let long_suffix = format!("20261216_110000{}", "0".repeat(300));
        let long_name = "a".repeat(1024);
        let bad_ids: [&str; 19] = [
            "../recent",
            "..\\recent",
            "../../outside",
            r"C:\Users\victim\important",
            "C:/Users/victim/important",
            "C:20261216_110000",
            "\\recent",
            "/recent",
            r"\\server\share\recent",
            r"\\?\C:\Users\victim\important",
            "sub/20261216_110000",
            "sub\\20261216_110000",
            "20261216_110000/../../recent",
            "20261216_110000_extra",
            &long_suffix,
            &long_name,
            "",
            ".",
            "..",
        ];
        let mut lines = String::new();
        for id in std::iter::once(valid).chain(bad_ids.iter().copied()) {
            lines.push_str(&serde_json::to_string(&json!({"id": id, "win": true, "p": [[-1, 1, 1, 500, 10000, 1, 600]]})).unwrap());
            lines.push('\n');
        }

        // 1. merge_file drops every invalid id
        let dir1 = std::env::temp_dir().join(format!("potato-radar-seen-bad-merge-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir1);
        std::fs::create_dir_all(&dir1).unwrap();
        let path1 = dir1.join(FILE);
        assert_eq!(merge_file(&path1, lines.as_bytes()).unwrap(), 1);
        assert_eq!(read(&path1).iter().map(|b| b.id.as_str()).collect::<Vec<_>>(), vec![valid]);
        assert_eq!(std::fs::read_to_string(&path1).unwrap().lines().count(), 1);

        // 2. Table::merge_bytes drops every invalid id both in memory and on disk
        let dir2 = std::env::temp_dir().join(format!("potato-radar-seen-bad-table-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir2);
        std::fs::create_dir_all(&dir2).unwrap();
        let path2 = dir2.join(FILE);
        let table = Table::open(path2.clone());
        assert_eq!(table.merge_bytes(lines.as_bytes()).unwrap(), 1);
        assert!(table.has(valid));
        for bad in bad_ids {
            assert!(!table.has(bad), "table must not accept invalid id {bad:?}");
        }
        assert_eq!(std::fs::read_to_string(&path2).unwrap().lines().count(), 1);

        // 3. seen::read directly filters invalid ids already on disk
        let dir3 = std::env::temp_dir().join(format!("potato-radar-seen-bad-read-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir3);
        std::fs::create_dir_all(&dir3).unwrap();
        let path3 = dir3.join(FILE);
        std::fs::write(&path3, &lines).unwrap();
        let loaded = read(&path3);
        assert_eq!(loaded.iter().map(|b| b.id.as_str()).collect::<Vec<_>>(), vec![valid]);

        std::fs::remove_dir_all(&dir1).unwrap();
        std::fs::remove_dir_all(&dir2).unwrap();
        std::fs::remove_dir_all(&dir3).unwrap();
    }

    #[test]
    fn merge_bytes_keeps_uncounted_random_drops_malformed_and_add_guards_id() {
        let dir = std::env::temp_dir().join(format!("potato-radar-seen-uncounted-merge-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(FILE);
        let table = Table::open(path.clone());

        let uncounted_id = "20261218_050000";
        let not_random_id = "20261218_051000";
        let malformed_id = "20261218_052000";
        let theirs = [
            format!(r#"{{"id":"{uncounted_id}","win":true,"p":[],"uncounted":true}}"#),
            format!(r#"{{"id":"{not_random_id}","win":true,"p":[]}}"#),
            format!(r#"{{"id":"{malformed_id}","p":["not-a-player"]}}"#),
        ]
        .join("\n")
            + "\n";

        assert_eq!(table.merge_bytes(theirs.as_bytes()).unwrap(), 2);
        assert!(table.has(uncounted_id) && !table.not_random(uncounted_id));
        assert!(table.has(not_random_id) && table.not_random(not_random_id));
        assert!(!table.has(malformed_id));
        assert_eq!(
            read(&path).into_iter().map(|b| (b.id, b.uncounted)).collect::<Vec<_>>(),
            vec![(uncounted_id.into(), true), (not_random_id.into(), false)]
        );

        // Table::add must also guard history::is_id at its boundary.
        assert!(!table.record(&arena("15,11,0,1"), &results(0), "../bad"));
        assert!(!table.redo(&arena("15,11,0,1"), &results(0), "../bad"));
        assert!(!table.mark_not_random("../bad"));
        assert!(!table.has("../bad"));
        assert_eq!(std::fs::read_to_string(&path).unwrap().lines().count(), 2);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn bot_filled_random_is_marked_not_random_across_settler_recheck_and_store_sync() {
        let dir = std::env::temp_dir().join(format!("potato-radar-seen-bot-random-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (logs, replays) = (dir.join("live-log"), dir.join("replays"));
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::create_dir_all(&replays).unwrap();
        let seen_path = dir.join(FILE);
        let id = "20261218_060000";

        // a Lesta battle throughout, its rows of 124 columns: a Lesta header over WG rows has no layout (b18-26)
        let mut a = arena("26,12,0,8873943");
        a["playersPerTeam"] = json!(12);
        a["vehicles"] = json!([
            {"id": 1, "name": "Player_01", "relation": 0, "shipId": 1},
            {"id": 2, "name": ":Moore:", "relation": 2, "shipId": 1}
        ]);
        let row = |account: i64, name: &str, team: i64, xp: i64, _damage: i64| {
            let mut r = vec![json!(0); 124];
            (r[0], r[1], r[6], r[7], r[20], r[29], r[31]) = (json!(account), json!(name), json!(team), json!(3529455312u64), json!(600.0), json!(true), json!(xp));
            r
        };
        let res = packet(
            2900000001,
            0,
            vec![
                row(2900000001, "Player_01", 0, 900, 50_000),
                row(-1000001, ":Moore:", 1, 700, 30_000),
            ],
        );

        let b = battle(&a, &res, id).unwrap();
        assert!(b.players.is_empty() && !b.uncounted && b.is_not_random());

        let replay_bytes = crate::live::replay::with_results(&a, &res);
        std::fs::write(replays.join(format!("{id}_bot.korablireplay")), &replay_bytes).unwrap();
        std::fs::write(
            logs.join(format!("{id}.jsonl")),
            "{\"battle\":{\"mode\":\"pvp\"}}\n{\"clock\":600.5,\"live\":{\"stage\":0,\"sec\":570,\"p\":0.4,\"players\":[{\"account\":2900000001,\"damage\":1000,\"sunk\":null}]}}\n",
        )
        .unwrap();

        let empty_seed = Seed { battles: vec![], seen: HashMap::new() };
        let table1 = std::sync::Arc::new(Table::open(seen_path.clone()));
        let mut settler = crate::history::Settler::new(logs.clone(), replays.clone(), None).with_seen(table1.clone());
        assert!(settler.poll().is_none());
        assert!(table1.not_random(id));
        assert!(!logs.join(format!("{id}.jsonl")).exists());
        assert!(summary(&read(&seen_path), &empty_seed, "").is_empty());

        // Simulate prune-bots deleting the line from seen.jsonl, followed by Store::sync.
        std::fs::write(&seen_path, "").unwrap();
        let table2 = std::sync::Arc::new(Table::open(seen_path.clone()));
        let mut store = crate::recent::store::Store::open(dir.join("recent.jsonl")).with_seen(table2.clone());
        store.sync(std::slice::from_ref(&replays), &logs).unwrap();
        assert!(table2.has(id) && table2.not_random(id));
        let after_sync = read(&seen_path);
        assert_eq!(after_sync, vec![Battle { id: id.into(), win: Some(true), players: vec![], uncounted: false }]);
        assert!(summary(&after_sync, &empty_seed, "").is_empty());
        assert!(store.rows().is_empty());

        // Legacy seen.jsonl entry containing human seats for a bot-filled random is corrected by recheck_modes.
        let legacy = serde_json::to_string(&Battle {
            id: id.into(),
            win: Some(true),
            players: vec![Player { account: 2900000001, ship: 3529455312, ally: true, xp: 900, damage: Some(50_000), rank: 1, life: 600 }],
            uncounted: false,
        })
        .unwrap();
        std::fs::write(&seen_path, format!("{legacy}\n")).unwrap();
        let table3 = Table::open(seen_path.clone());
        assert!(!table3.not_random(id));
        let _report = crate::history::recheck_modes(&logs, &[replays], &table3);
        assert!(table3.not_random(id));
        assert_eq!(read(&seen_path), vec![Battle { id: id.into(), win: Some(true), players: vec![], uncounted: false }]);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn junction_at_seen_file_is_refused_by_table_and_merge() {
        let dir = std::env::temp_dir().join(format!("potato-radar-seen-junc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (outside, data) = (dir.join("outside"), dir.join("data"));
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        let seen_path = data.join(FILE);
        crate::own::junction(&seen_path, &outside).unwrap();

        let id = "20261219_010000";
        let table = Table::open(seen_path.clone());
        assert!(!table.record(&arena("15,11,0,1"), &results(0), id));
        assert!(!table.has(id));
        assert!(!table.mark_not_random(id));

        let line = format!("{{\"id\":\"{id}\",\"win\":true,\"p\":[]}}\n");
        assert_eq!(table.merge_bytes(line.as_bytes()).unwrap_err().kind(), std::io::ErrorKind::InvalidInput);
        assert_eq!(merge_file(&seen_path, line.as_bytes()).unwrap_err().kind(), std::io::ErrorKind::InvalidInput);
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);

        let (gone, data2) = (dir.join("gone"), dir.join("data2"));
        std::fs::create_dir_all(&gone).unwrap();
        std::fs::create_dir_all(&data2).unwrap();
        let seen_path2 = data2.join(FILE);
        crate::own::junction(&seen_path2, &gone).unwrap();
        std::fs::remove_dir(&gone).unwrap();

        assert_eq!(merge_file(&seen_path2, b"").unwrap_err().kind(), std::io::ErrorKind::InvalidInput);
        assert_eq!(merge_file(&seen_path2, line.as_bytes()).unwrap_err().kind(), std::io::ErrorKind::InvalidInput);
        let table2 = Table::open(seen_path2);
        assert!(!table2.record(&arena("15,11,0,1"), &results(0), id));
        assert!(!gone.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
