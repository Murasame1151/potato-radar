//! A finished battle told again (user, 2026-12-13: "赛后分析还能分析什么" … "123456都做，有点意思，要做就做成精品";
//! "加入精彩瞬间：谁被连续点火 谁被暴打 谁一下子爆发伤害 谁占点多/分数跳的多 点亮伤害 关键击杀"): in which stage it
//! was won or lost, the ship classes against each other, what the user's sinking cost, whether the best players did
//! what was due of them, the user against his own average, the moments worth telling, and who stood out or is to
//! blame. From the battle's log, and from the replay's results while the game still keeps it; what cannot be worked
use crate::live::alerts::{Alert, Kind, Thresholds};
use crate::live::decoder::Zone;
use crate::live::due;
use crate::recent::digest::Columns;
use crate::recent::Row;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

/// Where the opening ends and where the end begins, in battle seconds: the opening is the seven minutes `Row::lost7`
/// counts. A stage shorter than `SHORT` belongs to the one before it.
const STAGES: [f64; 2] = [420.0, 780.0];
const SHORT: f64 = 60.0;
/// The chance has to move this much in a stage, towards the result, for the battle to be decided in it.
const DECIDED: f64 = 0.09;
/// A class is lost with this share of the two sides' damage or less (won with the rest or more), both sides having
/// `LINE` ships of it, and the ships not having lived longer than the other side's.
const CLASS: f64 = 0.35;
const LINE: usize = 2;
/// The chance after the user's sinking is watched for this long; a log that ends within `SUNK_SEEN` of it tells nothing.
const SUNK_AFTER: f64 = 60.0;
const SUNK_SEEN: f64 = 30.0;
/// How many of each side, by score before the battle, are asked whether they delivered; delivered = dealt over due of
/// green and up (`due::CUTS`).
const BEST_OF: usize = 3;
const DELIVERED: f64 = due::CUTS[2];
/// An average of fewer battles than this is no average.
const USUAL: usize = 3;
/// Dealt over due from which a player stood out: purple and up.
const STOOD_OUT: f64 = due::CUTS[4];
/// Rows of 精彩瞬间, and of 超常发挥 and 战犯 per side.
const MOMENTS: usize = 5;
const PER_SIDE: usize = 3;
/// A log whose first frame is past this second began mid-battle (e.g. rewritten after a disconnect). Bursts count from
/// minute 5 (`Thresholds::from`), so a reconnect before it jumps by little, while a radar opened late is not taken for one.
/// Melts share the rule: a radar opened past it misses a melt by the user's first salvo, his first exact frame being a baseline.
const LATE_START: f64 = 300.0;
/// 融化: this share of a ship's health gone within this many seconds, the other side having dealt `MELT_DEALT` of it
/// meanwhile. Without the last an enemy that comes back into view with all it lost while unseen would count.
const MELT: f64 = 0.6;
const MELT_S: f64 = 5.0;
const MELT_DEALT: f64 = 0.7;
/// Frames come every half second while the replay grows, so a longer gap is a disconnect.
const GAP_S: f64 = 10.0;
/// 占点: a zone taken from the enemy that went on to bring this many points.
const ZONE: f64 = 60.0;
/// 点亮王 and 挨打王: the most spotting damage, and the most potential damage, of the battle, from these on.
const SPOT: f64 = 70_000.0;
const TANK: f64 = 2_000_000.0;
/// Columns of a results row, counted back from the damage one: spotting damage, and the four kinds of potential
/// damage. Known by name for clients 15.2 to 15.11, where the base experience sits `KNOWN` before the damage.
pub(crate) const SPOT_BACK: usize = 14;
const TANK_BACK: std::ops::RangeInclusive<usize> = 7..=10;
pub(crate) const KNOWN: usize = 23;

fn or_default<'de, D: Deserializer<'de>, T: Default + Deserialize<'de>>(d: D) -> Result<T, D::Error> {
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

/// What `review` reads of one logged frame (`model::Estimate` as JSON).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Frame {
    pub sec: Option<f64>,
    pub p: Option<f64>,
    pub my_team: Option<i64>,
    #[serde(deserialize_with = "or_default")]
    pub settled: bool,
    #[serde(deserialize_with = "or_default")]
    pub named: Vec<Option<f64>>,
    #[serde(deserialize_with = "or_default")]
    pub zones: Vec<Zone>,
    #[serde(deserialize_with = "or_default")]
    pub players: Vec<Seen>,
    #[serde(deserialize_with = "or_default")]
    pub ship_weights: Vec<Afloat>,
    #[serde(deserialize_with = "or_default")]
    pub alerts: Vec<Alert>,
}

/// A player in a frame: what the client has seen him deal so far.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Seen {
    pub account: Option<i64>,
    pub damage: Option<f64>,
    pub credit: Option<f64>,
    pub sunk: Option<f64>,
    #[serde(deserialize_with = "or_default")]
    pub exact: bool,
}

impl Seen {
    /// As `due::fill` counts it: the user's number is exact and has his sinkings in it.
    fn dealt(&self) -> f64 {
        self.damage.unwrap_or(0.0) + if self.exact { 0.0 } else { self.credit.unwrap_or(0.0) }
    }
}

/// A ship afloat in a frame, with the share of its health it has left.
#[derive(Debug, Clone, Deserialize)]
pub struct Afloat {
    pub account: Option<i64>,
    pub hp: f64,
}

/// A player as the log's last frame with players has him, judged (`history::players_judged`).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Did {
    pub account: Option<i64>,
    pub damage: Option<f64>,
    pub credit: Option<f64>,
    pub xp: Option<f64>,
    pub sunk: Option<f64>,
    pub ratio: Option<f64>,
    pub band: Option<u8>,
    pub blame: Value,
    #[serde(deserialize_with = "or_default")]
    pub exact: bool,
}

impl Did {
    /// As `Seen::dealt` counts it: damage plus sinking credit unless exact; None when neither is present.
    pub fn dealt(&self) -> Option<f64> {
        let credit = if self.exact { None } else { self.credit };
        match (self.damage, credit) {
            (None, None) => None,
            (d, c) => Some(d.unwrap_or(0.0) + c.unwrap_or(0.0)),
        }
    }
}

/// A third of the battle: where the live chance stood at its start and its end, and the ships [we, they] lost in it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Stage {
    pub from: f64,
    pub to: f64,
    pub p0: f64,
    pub p1: f64,
    /// None for a log that did not keep who sank when.
    pub lost: Option<[u32; 2]>,
}

/// One ship class, [ours, theirs]: damage dealt, mean seconds afloat. `won`: None when neither side won the line.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Class {
    pub kind: String,
    pub damage: [f64; 2],
    pub alive: [f64; 2],
    pub won: Option<bool>,
}

/// The user's ship went down at `sec`: the chance right before, and the lowest in the minute after.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Sunk {
    pub sec: f64,
    pub before: f64,
    pub low: f64,
}

/// Did the best players of each side do what was due of them: [delivered, asked].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Delivered {
    pub ours: [u32; 2],
    pub theirs: [u32; 2],
    /// The one of them who fell shortest: account, ally, dealt over due.
    pub wasted: Option<(i64, bool, f64)>,
}

/// The user against his own average in this ship, each [this battle, usually].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Own {
    pub damage: Option<[f64; 2]>,
    pub xp: Option<[f64; 2]>,
    pub hit: Option<[f64; 2]>,
    pub life: Option<[f64; 2]>,
}

/// Something worth telling: "burst", "fire", "melt", "zone", "spot", "tank" or "streak". The two from the results
/// alone have no `sec`; `span` = the seconds it took; a zone has no `account`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Moment {
    pub kind: &'static str,
    pub sec: Option<f64>,
    pub account: Option<i64>,
    pub ally: bool,
    pub value: f64,
    pub span: Option<f64>,
    pub zone: Option<usize>,
}

/// A player far above what was due of him, or one to blame.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Stood {
    pub account: i64,
    pub ally: bool,
    pub damage: f64,
    pub xp: Option<f64>,
    pub ratio: f64,
    pub band: u8,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Review {
    pub result: Option<String>,
    /// The results are in: everyone has been judged by his final damage and experience.
    pub settled: bool,
    pub stages: Vec<Stage>,
    /// The stage the result was made in, and the one that went most against it (a comeback, a thrown lead).
    pub decided: Option<usize>,
    pub against: Option<usize>,
    pub classes: Vec<Class>,
    pub sunk: Option<Sunk>,
    pub delivered: Option<Delivered>,
    pub own: Option<Own>,
    pub moments: Vec<Moment>,
    pub best: Vec<Stood>,
    pub blamed: Vec<Stood>,
    pub clan: Option<crate::clan::Review>,
}

/// Everything a review is made of.
pub struct Input<'a> {
    /// The log's first line (`BattleView` as JSON).
    pub battle: &'a Value,
    pub frames: &'a [Frame],
    pub players: &'a [Did],
    /// ("win" | "loss" | "draw", the battle's length in seconds), once the replay has told.
    pub end: Option<(&'a str, f64)>,
    /// The replay's results packet and where its columns are, while the game still keeps the replay.
    pub results: Option<(&'a Value, &'a Columns)>,
    /// The user's battles (recent.jsonl), with or without this one.
    pub rows: &'a [Row],
    pub id: &'a str,
    /// Without it nobody's due is known: no bursts, no fires, no streaks.
    pub ctx: Option<&'a due::Ctx>,
    pub clan: Option<&'a crate::clan::Review>,
}

/// A player of the battle as its first line has him.
struct Who {
    ally: bool,
    me: bool,
    kind: String,
    ship: String,
    /// His score before the battle, when his stats could be read.
    score: Option<f64>,
}

fn cast(battle: &Value) -> HashMap<i64, Who> {
    let mut out = HashMap::new();
    for (side, ally) in [("allies", true), ("enemies", false)] {
        for p in battle[side]["players"].as_array().into_iter().flatten() {
            let Some(account) = p["account_id"].as_str().and_then(|a| a.parse().ok()).or(p["account_id"].as_i64()) else { continue };
            let ship = &p["ship"];
            let id = ship["id"].as_str().map(str::to_owned).or(ship["id"].as_i64().map(|i| i.to_string())).unwrap_or_default();
            let score = p["score"].as_f64().filter(|_| p["status"] == "ready");
            out.insert(account, Who { ally, me: p["is_self"] == true, kind: ship["kind"].as_str().unwrap_or_default().into(), ship: id, score });
        }
    }
    out
}

pub fn review(i: &Input) -> Review {
    let who = cast(i.battle);
    let did: HashMap<i64, &Did> = i.players.iter().filter_map(|p| Some((p.account?, p))).collect();
    let settled = i.frames.iter().any(|f| f.settled);
    let curve: Vec<(f64, f64)> = i.frames.iter().filter_map(|f| f.sec.zip(f.p)).collect();
    let result = i.end.map(|e| e.0);
    let stages = stages(&curve, &who, &did);
    let (decided, against) = decided(&stages, result);
    let length = i.end.map(|e| e.1).or(curve.last().map(|c| c.0));
    let (best, blamed) = if settled { stood(&who, &did) } else { Default::default() };
    // a clan battle is on borrowed accounts: nothing of it is told against the matchmaking or the user's own usual
    // (user, 2026-12-17); its settled frame keeps nobody's experience (`history::settle`)
    let clan = i.battle["mode"] == "clan";
    Review {
        result: result.map(str::to_owned),
        settled,
        decided,
        against,
        classes: length.filter(|_| settled).map(|l| classes(&who, &did, l)).unwrap_or_default(),
        sunk: sunk(&curve, &who, &did),
        delivered: if settled && !clan { delivered(&who, &did) } else { None },
        own: if settled && !clan { own(i, &who, &did) } else { None },
        moments: moments(i, &who, &did),
        stages,
        best,
        blamed,
        clan: i.clan.cloned(),
    }
}

/// The chance shown at `sec`: of the last frame until then.
fn at(curve: &[(f64, f64)], sec: f64) -> Option<f64> {
    curve.iter().take_while(|c| c.0 <= sec).last().or(curve.first()).map(|c| c.1)
}

/// The stages the log reaches; the last one ends where the log does.
fn stages(curve: &[(f64, f64)], who: &HashMap<i64, Who>, did: &HashMap<i64, &Did>) -> Vec<Stage> {
    let Some(&(end, last)) = curve.last() else { return Vec::new() };
    let mut from: Vec<f64> = vec![0.0];
    from.extend(STAGES.iter().copied().filter(|s| end - s >= SHORT));
    let n = from.len();
    (0..n).map(|k| {
        let (a, b) = (from[k], from.get(k + 1).copied().unwrap_or(end));
        // sinkings of the battle's last seconds come after the last frame with a chance
        let until = if k + 1 == n { b + 5.0 } else { b };
        let lost = |ally: bool| did.iter().filter(|(account, d)| who.get(account).is_some_and(|w| w.ally == ally) && d.sunk.is_some_and(|s| s >= a && s < until)).count() as u32;
        let p0 = if k == 0 { curve[0].1 } else { at(curve, a).unwrap_or(last) };
        Stage { from: a, to: b, p0, p1: if k + 1 == n { last } else { at(curve, b).unwrap_or(last) }, lost: (!did.is_empty()).then(|| [lost(true), lost(false)]) }
    }).collect()
}

/// (the stage that moved most towards the result, the one that moved most against it), each by `DECIDED` at least.
fn decided(stages: &[Stage], result: Option<&str>) -> (Option<usize>, Option<usize>) {
    let sign = match result {
        Some("win") => 1.0,
        Some("loss") => -1.0,
        _ => return (None, None),
    };
    let moved = |k: &usize| sign * (stages[*k].p1 - stages[*k].p0);
    let towards = (0..stages.len()).max_by(|a, b| moved(a).total_cmp(&moved(b))).filter(|k| moved(k) >= DECIDED);
    let against = (0..stages.len()).min_by(|a, b| moved(a).total_cmp(&moved(b))).filter(|k| moved(k) <= -DECIDED);
    (towards, against.filter(|_| towards.is_some()))
}

fn classes(who: &HashMap<i64, Who>, did: &HashMap<i64, &Did>, length: f64) -> Vec<Class> {
    let mut out = Vec::new();
    for kind in ["Battleship", "Cruiser", "Destroyer", "AirCarrier", "Submarine"] {
        let side = |ally: bool| {
            let ships: Vec<&Did> = who.iter().filter(|(_, w)| w.ally == ally && w.kind == kind).filter_map(|(a, _)| did.get(a).copied()).collect();
            let n = ships.len();
            (n, ships.iter().filter_map(|d| d.dealt()).sum::<f64>(), ships.iter().map(|d| d.sunk.unwrap_or(length)).sum::<f64>() / n.max(1) as f64)
        };
        let (ours, theirs) = (side(true), side(false));
        if ours.0 == 0 || theirs.0 == 0 || ours.1 + theirs.1 <= 0.0 {
            continue;
        }
        let share = ours.1 / (ours.1 + theirs.1);
        let won = if ours.0.min(theirs.0) < LINE {
            None
        } else if share <= CLASS && ours.2 <= theirs.2 {
            Some(false)
        } else if share >= 1.0 - CLASS && ours.2 >= theirs.2 {
            Some(true)
        } else {
            None
        };
        out.push(Class { kind: kind.into(), damage: [ours.1, theirs.1], alive: [ours.2, theirs.2], won });
    }
    out
}

fn sunk(curve: &[(f64, f64)], who: &HashMap<i64, Who>, did: &HashMap<i64, &Did>) -> Option<Sunk> {
    let sec = who.iter().find(|(_, w)| w.me).and_then(|(a, _)| did.get(a)?.sunk)?;
    if curve.last()?.0 < sec + SUNK_SEEN {
        return None;
    }
    let low = curve.iter().filter(|c| c.0 >= sec && c.0 <= sec + SUNK_AFTER).map(|c| c.1).min_by(f64::total_cmp)?;
    Some(Sunk { sec, before: at(curve, sec - 3.0)?, low })
}

fn delivered(who: &HashMap<i64, Who>, did: &HashMap<i64, &Did>) -> Option<Delivered> {
    // (account, ally, dealt over due) of the best of a side, best first
    let top = |ally: bool| {
        let mut v: Vec<(f64, i64, f64)> = who.iter().filter(|(_, w)| w.ally == ally).filter_map(|(a, w)| Some((w.score?, *a, did.get(a)?.ratio?))).collect();
        v.sort_by(|x, y| y.0.total_cmp(&x.0).then(x.1.cmp(&y.1)));
        v.truncate(BEST_OF);
        v.into_iter().map(move |(_, account, ratio)| (account, ally, ratio)).collect::<Vec<_>>()
    };
    let (ours, theirs) = (top(true), top(false));
    if ours.is_empty() || theirs.is_empty() {
        return None;
    }
    let count = |v: &[(i64, bool, f64)]| [v.iter().filter(|x| x.2 >= DELIVERED).count() as u32, v.len() as u32];
    let wasted = ours.iter().chain(&theirs).filter(|x| x.2 < DELIVERED).min_by(|x, y| x.2.total_cmp(&y.2)).copied();
    Some(Delivered { ours: count(&ours), theirs: count(&theirs), wasted })
}

fn own(i: &Input, who: &HashMap<i64, Who>, did: &HashMap<i64, &Did>) -> Option<Own> {
    let (account, me) = who.iter().find(|(_, w)| w.me)?;
    let d = did.get(account)?;
    let stats = i.battle["allies"]["players"].as_array()?.iter().find(|p| p["is_self"] == true).map(|p| &p["ship_stats"])?;
    let known = stats["battles"].as_f64().is_some_and(|b| b >= USUAL as f64);
    let damage = d.dealt().zip(stats["avg_damage"].as_f64().filter(|a| known && *a > 0.0)).map(|(now, usual)| [now, usual]);
    // random battles in this ship before this one, and this one
    let before: Vec<&Row> = i.rows.iter().filter(|r| r.ship == me.ship && r.mode == "pvp" && r.id.as_str() < i.id).collect();
    let this = i.rows.iter().find(|r| r.id == i.id);
    let enough = before.len() >= USUAL;
    let mean = |of: &dyn Fn(&Row) -> f64| before.iter().map(|r| of(r)).sum::<f64>() / before.len().max(1) as f64;
    let (shots, hits) = (mean(&|r| r.shots as f64), mean(&|r| r.hits as f64));
    Some(Own {
        damage,
        xp: d.xp.filter(|_| enough).map(|now| [now, mean(&|r| r.xp)]),
        hit: this.filter(|r| enough && r.shots > 0 && shots > 0.0).map(|r| [r.hits as f64 / r.shots as f64, hits / shots]),
        life: this.filter(|_| enough).map(|r| [r.life, mean(&|r| r.life)]),
    })
    .filter(|o| o.damage.is_some())
}

/// (超常发挥, 战犯): the highest first and the lowest first, `PER_SIDE` of each side at most.
fn stood(who: &HashMap<i64, Who>, did: &HashMap<i64, &Did>) -> (Vec<Stood>, Vec<Stood>) {
    let all = |blamed: bool| {
        let mut v: Vec<Stood> = did.iter().filter(|(_, d)| d.blame.is_null() != blamed).filter_map(|(a, d)| {
            Some(Stood { account: *a, ally: who.get(a)?.ally, damage: d.dealt()?, xp: d.xp, ratio: d.ratio?, band: d.band? })
        }).collect();
        v.retain(|s| blamed || s.ratio >= STOOD_OUT);
        v.sort_by(|x, y| (if blamed { x.ratio.total_cmp(&y.ratio) } else { y.ratio.total_cmp(&x.ratio) }).then(x.account.cmp(&y.account)));
        let mut seen = [0; 2];
        v.retain(|s| {
            seen[usize::from(s.ally)] += 1;
            seen[usize::from(s.ally)] <= PER_SIDE
        });
        v
    };
    (all(false), all(true))
}

/// The `MOMENTS` strongest, the best of every kind before a second of any; each measured by its own threshold.
fn moments(i: &Input, who: &HashMap<i64, Who>, did: &HashMap<i64, &Did>) -> Vec<Moment> {
    let frames: Vec<(f64, &Frame)> = i.frames.iter().filter_map(|f| Some((f.sec?, f))).collect();
    let mut found = Vec::new();
    if let Some((ctx, a)) = i.ctx.and_then(|c| Some((c, c.alerts.as_ref()?))) {
        bursts(&frames, i.battle, ctx, a, who, &mut found);
        fires(&frames, a.fires, a.span, &mut found);
        streaks(&kills(i, &frames, who), a.kills, a.span, who, &mut found);
    }
    melts(&frames, who, did, &mut found);
    zones(&frames, &mut found);
    if let Some((results, c)) = i.results.filter(|(_, c)| !c.own_full && c.damage == c.raw_exp + KNOWN) {
        told(results, c.damage, who, &mut found);
    }
    found.sort_by(|x: &(f64, Moment), y| y.0.total_cmp(&x.0));
    let mut kinds: Vec<&str> = Vec::new();
    let (mut first, mut rest) = (Vec::new(), Vec::new());
    for (strength, m) in found {
        if kinds.contains(&m.kind) {
            rest.push((strength, m));
        } else {
            kinds.push(m.kind);
            first.push((strength, m));
        }
    }
    first.extend(rest);
    first.truncate(MOMENTS);
    first.sort_by(|x, y| y.0.total_cmp(&x.0));
    first.into_iter().map(|f| f.1).collect()
}

/// Skips not-exact frames of an account that has exact ones (the user), after its first exact frame or in a log that
/// began past `LATE_START`: after a reconnect decoder damage restarts near 0.
struct ExactFilter {
    own: HashSet<i64>,
    late: bool,
    had_exact: HashSet<i64>,
}

impl ExactFilter {
    fn new(frames: &[(f64, &Frame)]) -> Self {
        Self {
            own: frames.iter().flat_map(|(_, f)| &f.players).filter(|p| p.exact).filter_map(|p| p.account).collect(),
            late: frames.first().is_some_and(|f| f.0 > LATE_START),
            had_exact: HashSet::new(),
        }
    }

    /// After a disconnect or decoder restart, skip not-exact frames of `own` accounts so the next exact frame is only a baseline.
    fn restart(&mut self) {
        self.had_exact.extend(self.own.iter().copied());
    }

    fn skip(&mut self, p: &Seen) -> bool {
        let Some(account) = p.account else { return false };
        if p.exact {
            self.had_exact.insert(account);
            false
        } else {
            self.own.contains(&account) && (self.late || self.had_exact.contains(&account))
        }
    }
}

/// 爆发, by the alerts' own rule (`alerts::judge`) for everyone, the user too: the most a player dealt within `span`
/// seconds, when it is `burst` of what a whole battle is worth of him. For an account with exact frames (the user),
/// not-exact frames after an exact one or in a log that began past `LATE_START` are skipped.
#[allow(clippy::too_many_arguments)]
fn bursts(frames: &[(f64, &Frame)], battle: &Value, ctx: &due::Ctx, a: &Thresholds, who: &HashMap<i64, Who>, found: &mut Vec<(f64, Moment)>) {
    let (span, burst, from) = (a.span, a.burst, a.from);
    let seats = due::seats(battle, &ctx.expected);
    let mut filter = ExactFilter::new(frames);
    // account -> (second, dealt so far, the level a burst is measured by then)
    let mut series: HashMap<i64, Vec<(f64, f64, f64)>> = HashMap::new();
    for (sec, f) in frames {
        for p in &f.players {
            let Some((account, seat)) = p.account.and_then(|a| Some((a, seats.get(&a)?))) else { continue };
            if filter.skip(p) {
                continue;
            }
            let named = f.named.get(usize::from(!seat.ally)).copied().flatten().unwrap_or(1.0);
            let level = seat.whole * if p.exact { 1.0 } else { named.max(a.named_floor) };
            series.entry(account).or_default().push((*sec, p.dealt(), level));
        }
    }
    for (account, s) in series {
        let (mut j, mut best) = (0, None::<(f64, f64, f64)>);
        for &(t, dealt, level) in &s {
            while s[j].0 < t - span {
                j += 1;
            }
            let gain = dealt - s[j].1;
            if t >= from && level > 0.0 && gain >= burst * level && best.is_none_or(|b| gain / level > b.0) {
                best = Some((gain / level, gain, t));
            }
        }
        if let Some(((strength, gain, t), w)) = best.zip(who.get(&account)) {
            found.push((strength / burst, Moment { kind: "burst", sec: Some(t), account: Some(account), ally: w.ally, value: gain, span: Some(span), zone: None }));
        }
    }
}

/// 点火王: the most fires an alert ever pinned on a player; logs have them since 2026-12-12, never for the user.
fn fires(frames: &[(f64, &Frame)], fires: f64, span: f64, found: &mut Vec<(f64, Moment)>) {
    let mut most: HashMap<i64, (f64, f64, bool)> = HashMap::new();
    for (sec, f) in frames {
        for a in f.alerts.iter().filter(|a| a.kind == Kind::Fire && a.value >= fires) {
            if most.get(&a.account).is_none_or(|m| a.value > m.0) {
                most.insert(a.account, (a.value, *sec, a.ally));
            }
        }
    }
    for (account, (value, sec, ally)) in most {
        found.push((value / fires, Moment { kind: "fire", sec: Some(sec), account: Some(account), ally, value, span: Some(span), zone: None }));
    }
}

/// (second, who sank somebody): by the results' killer column; without them, by whose credit for a sinking rose in
/// the frame the ship went down (in logs since 2026-12-12; the user's own sinkings are not among those).
fn kills(i: &Input, frames: &[(f64, &Frame)], who: &HashMap<i64, Who>) -> Vec<(f64, i64)> {
    if let Some((results, c)) = i.results {
        let rows = results["playersPublicInfo"].as_object().into_iter().flat_map(|o| o.values());
        return rows.filter_map(|r| Some((r[c.life].as_f64().filter(|_| r[c.alive] == false)?, r[c.killer_db_id].as_i64().filter(|k| who.contains_key(k))?))).collect();
    }
    let mut out = Vec::new();
    let mut before: HashMap<i64, &Seen> = HashMap::new();
    for (sec, f) in frames.iter().filter(|f| !f.1.players.is_empty()) {
        let now: HashMap<i64, &Seen> = f.players.iter().filter_map(|p| Some((p.account?, p))).collect();
        for side in [false, true] {
            let any_sunk = now.iter().any(|(v, p)| {
                who.get(v).is_some_and(|w| w.ally == side)
                    && p.sunk.is_some()
                    && before.get(v).is_some_and(|b| b.sunk.is_none())
            });
            if !any_sunk {
                continue;
            }
            for (a, q) in &now {
                if who.get(a).is_some_and(|w| w.ally != side)
                    && before.get(a).is_some_and(|b| q.credit.unwrap_or(0.0) > b.credit.unwrap_or(0.0))
                {
                    out.push((*sec, *a));
                }
            }
        }
        before = now;
    }
    out
}

/// 连沉: the longest run of sinkings by one player, each within `span` of the one before.
fn streaks(kills: &[(f64, i64)], least: f64, span: f64, who: &HashMap<i64, Who>, found: &mut Vec<(f64, Moment)>) {
    let mut by: HashMap<i64, Vec<f64>> = HashMap::new();
    for (sec, killer) in kills {
        by.entry(*killer).or_default().push(*sec);
    }
    for (killer, mut secs) in by {
        secs.sort_by(f64::total_cmp);
        // (how many, the first, the last) of the longest run
        let (mut run, mut best) = ((0.0, 0.0, f64::NEG_INFINITY), (0.0, 0.0, 0.0));
        for s in secs {
            run = if s - run.2 <= span { (run.0 + 1.0, run.1, s) } else { (1.0, s, s) };
            if run.0 > best.0 {
                best = run;
            }
        }
        if let Some(w) = who.get(&killer).filter(|_| best.0 >= least) {
            found.push((best.0 / least, Moment { kind: "streak", sec: Some(best.2), account: Some(killer), ally: w.ally, value: best.0, span: Some(best.2 - best.1), zone: None }));
        }
    }
}

/// 被集火融化: a ship's largest loss of health within `MELT_S`, that the other side's damage of those seconds answers for.
fn melts(frames: &[(f64, &Frame)], who: &HashMap<i64, Who>, did: &HashMap<i64, &Did>, found: &mut Vec<(f64, Moment)>) {
    let Some(end) = frames.last().map(|f| f.0) else { return };
    let mut health: HashMap<i64, Vec<(f64, f64)>> = HashMap::new();
    let mut filter = ExactFilter::new(frames);
    // running [allies, enemies] dealt from per-account increments so a late-start first kept frame does not count
    let mut sum = [0.0; 2];
    let mut prev: HashMap<i64, f64> = HashMap::new();
    let mut dealt: Vec<(f64, [f64; 2])> = Vec::new();
    for (sec, f) in frames {
        for s in &f.ship_weights {
            if let Some(account) = s.account {
                health.entry(account).or_default().push((*sec, s.hp));
            }
        }
        if !f.players.is_empty() {
            // a long gap or any non-user decoder total dropping below half its prior value means the feed restarted
            let restart = dealt.last().is_some_and(|d| *sec - d.0 > GAP_S)
                || f.players.iter().any(|p| {
                    p.account.is_some_and(|a| {
                        !filter.own.contains(&a) && prev.get(&a).is_some_and(|&b| b > 1_000.0 && p.dealt() < b * 0.5)
                    })
                });
            if restart {
                prev.clear();
                filter.restart();
            }
            for p in &f.players {
                let Some((account, w)) = p.account.and_then(|a| Some((a, who.get(&a)?))) else { continue };
                if filter.skip(p) {
                    // damage dealt during a disconnect gap would otherwise all land in the first exact frame after reconnect
                    prev.remove(&account);
                    continue;
                }
                let now = p.dealt();
                // a total never truly goes down, so it only counts above the most it has shown (a credit overestimate then a lower exact number is not counted twice)
                prev.entry(account)
                    .and_modify(|before| {
                        sum[usize::from(!w.ally)] += (now - *before).max(0.0);
                        *before = before.max(now);
                    })
                    .or_insert(now);
            }
            dealt.push((*sec, sum));
        }
    }
    let dealt_by = |enemies: bool, sec: f64| dealt.iter().take_while(|d| d.0 <= sec).last().map_or(0.0, |d| d.1[usize::from(enemies)]);
    let specs = crate::plan_a::seat::ShipSpecs::bundled();
    for (account, mut s) in health {
        let Some(w) = who.get(&account) else { continue };
        // the frame after its last one it is gone: sunk
        if let Some(sunk) = did.get(&account).and_then(|d| d.sunk).filter(|t| *t <= end + 2.0) {
            s.push((sunk.max(s.last().map_or(sunk, |l| l.0)), 0.0));
        }
        let full = specs.get(&w.ship).map_or(0.0, |s| s.hull_top_hp);
        if full <= 0.0 {
            continue;
        }
        let (mut j, mut best) = (0, (0.0, 0.0, 0.0));
        for k in 0..s.len() {
            while s[j].0 < s[k].0 - MELT_S {
                j += 1;
            }
            for back in &s[j..k] {
                let drop = back.1 - s[k].1;
                if drop >= MELT && drop > best.0 {
                    let answered = dealt_by(w.ally, s[k].0 + 1.0) - dealt_by(w.ally, back.0 - 1.0);
                    if answered >= MELT_DEALT * drop * full {
                        best = (drop, back.0, s[k].0);
                    }
                }
            }
        }
        let (drop, t0, t1) = best;
        if drop >= MELT {
            found.push((drop / MELT, Moment { kind: "melt", sec: Some(t1), account: Some(account), ally: w.ally, value: drop, span: Some((t1 - t0).max(1.0)), zone: None }));
        }
    }
}

/// Points a zone brings a second while it is held, by how many zones the map has (805 battles: 2 zones 2 points
/// every 6 s, 3 zones 3 every 5 s, 4 zones 4 every 9 s).
/// shortcut: the rule is in the replay (`Record::hold`), not in the log; read it there if a map ever differs.
fn rate(zones: usize) -> Option<f64> {
    [(2, 2.0 / 6.0), (3, 3.0 / 5.0), (4, 4.0 / 9.0)].iter().find(|r| r.0 == zones).map(|r| r.1)
}

/// 占点: a zone that went from one side straight to the other, and the points it brought until it changed hands
/// again or the log ended.
fn zones(frames: &[(f64, &Frame)], found: &mut Vec<(f64, Moment)>) {
    let with: Vec<&(f64, &Frame)> = frames.iter().filter(|f| !f.1.zones.is_empty()).collect();
    let (Some(first), Some(last)) = (with.first(), with.last()) else { return };
    let Some(rate) = rate(first.1.zones.len()) else { return };
    for z in 0..first.1.zones.len() {
        // (taken at, by the user's side) of the capture that still stands
        let mut held: Option<(f64, bool)> = None;
        let close = |held: Option<(f64, bool)>, until: f64, found: &mut Vec<(f64, Moment)>| {
            if let Some((at, ally)) = held.filter(|h| (until - h.0) * rate >= ZONE) {
                let points = (until - at) * rate;
                found.push((points / ZONE, Moment { kind: "zone", sec: Some(at), account: None, ally, value: points, span: Some(until - at), zone: Some(z) }));
            }
        };
        for w in with.windows(2) {
            let (was, now) = (w[0].1.zones.get(z).and_then(|x| x.0), w[1].1.zones.get(z).and_then(|x| x.0));
            if was == now {
                continue;
            }
            close(held.take(), w[1].0, found);
            if was.is_some_and(|t| t >= 0) && now.is_some_and(|t| t >= 0) {
                held = Some((w[1].0, now == w[1].1.my_team));
            }
        }
        close(held, last.0, found);
    }
}

/// 点亮王 and 挨打王: the most spotting damage and the most potential damage in the results.
fn told(results: &Value, damage: usize, who: &HashMap<i64, Who>, found: &mut Vec<(f64, Moment)>) {
    let rows: Vec<(i64, &Vec<Value>)> = results["playersPublicInfo"].as_object().into_iter().flat_map(|o| o.values()).filter_map(|r| Some((r[0].as_i64()?, r.as_array()?))).collect();
    let cell = |r: &[Value], back: usize| damage.checked_sub(back).and_then(|c| r.get(c)).and_then(Value::as_f64).unwrap_or(0.0);
    let mut most = |kind: &'static str, least: f64, of: &dyn Fn(&[Value]) -> f64| {
        let top = rows.iter().filter_map(|(a, r)| Some((of(r), *a, who.get(a)?.ally))).max_by(|x, y| x.0.total_cmp(&y.0));
        if let Some((value, account, ally)) = top.filter(|t| t.0 >= least) {
            found.push((value / least, Moment { kind, sec: None, account: Some(account), ally, value, span: None, zone: None }));
        }
    };
    most("spot", SPOT, &|r| cell(r, SPOT_BACK));
    most("tank", TANK, &|r| TANK_BACK.map(|back| cell(r, back)).sum());
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const BB: &str = "3321837392"; // 63,200 health in the bundled ship table
    const CA: &str = "4277056880"; // 31,400
    const DD: &str = "4181604048";
    const ME: i64 = 2900000001;

    fn player(n: i64, kind: &str, ship: &str, score: f64) -> Value {
        json!({ "account_id": (ME - 1 + n).to_string(), "name": format!("Player_{n:02}"), "is_self": n == 1, "status": "ready", "score": score,
                "ship": { "id": ship, "kind": kind, "tier": 8 }, "ship_stats": { "battles": 40, "avg_damage": 50000.0, "damage_ratio_adj": 1.0 } })
    }

    /// Players 1 to 4 (1 = the user) against 5 to 8: two battleships, a cruiser and a destroyer a side.
    fn battle() -> Value {
        let side = |first: i64| vec![player(first, "Battleship", BB, 1500.0), player(first + 1, "Battleship", BB, 1400.0), player(first + 2, "Cruiser", CA, 1300.0), player(first + 3, "Destroyer", DD, 900.0)];
        json!({ "allies": { "players": side(1) }, "enemies": { "players": side(5) } })
    }

    fn acc(n: i64) -> i64 {
        ME - 1 + n
    }

    fn did(n: i64, damage: f64, sunk: Option<f64>, ratio: f64) -> Did {
        Did { account: Some(acc(n)), damage: Some(damage), xp: Some(1000.0), sunk, ratio: Some(ratio), band: Some(due::band(ratio, false)), blame: Value::Null, ..Default::default() }
    }

    fn at_p(sec: f64, p: f64) -> Frame {
        Frame { sec: Some(sec), p: Some(p), my_team: Some(0), ..Default::default() }
    }

    fn settled() -> Frame {
        Frame { settled: true, ..Default::default() }
    }

    fn ctx() -> due::Ctx {
        let expected = crate::expected::parse(&format!(r#"{{"data":{{"{BB}":{{"average_damage_dealt":60000.0,"average_frags":0.8,"win_rate":50.0}},"{CA}":{{"average_damage_dealt":40000.0,"average_frags":0.8,"win_rate":50.0}}}}}}"#)).unwrap();
        let alerts = Thresholds { from: 300.0, span: 180.0, burst: 0.85, fires: 3.0, kills: 2.0, named_floor: 0.4 };
        due::Ctx { expected, alerts: Some(alerts) }
    }

    fn told_of(frames: &[Frame], players: &[Did], end: Option<(&str, f64)>) -> Review {
        review(&Input { battle: &battle(), frames, players, end, results: None, rows: &[], id: "20261213_215811", ctx: None, clan: None })
    }

    #[test]
    fn the_stage_the_result_was_made_in() {
        let frames = [at_p(1.0, 0.6), at_p(419.0, 0.2), at_p(779.0, 0.5), at_p(1000.0, 0.85)];
        let players = [did(2, 0.0, Some(100.0), 1.0), did(3, 0.0, Some(419.0), 1.0), did(5, 0.0, Some(420.0), 1.0), did(6, 0.0, Some(1003.0), 1.0), did(7, 0.0, None, 1.0)];
        let r = told_of(&frames, &players, Some(("win", 1000.0)));
        let moves: Vec<_> = r.stages.iter().map(|s| (s.from, s.to, s.p0, s.p1, s.lost)).collect();
        assert_eq!(moves, [(0.0, 420.0, 0.6, 0.2, Some([2, 0])), (420.0, 780.0, 0.2, 0.5, Some([0, 1])), (780.0, 1000.0, 0.5, 0.85, Some([0, 1]))]);
        // an old log that kept nobody's sinking: no count, which is not "nobody sank"
        assert!(told_of(&frames, &[], Some(("win", 1000.0))).stages.iter().all(|s| s.lost.is_none()));
        // won in the end, after an opening that went against it; the same curve lost was thrown away in the opening
        assert_eq!((r.decided, r.against), (Some(2), Some(0)));
        let lost = told_of(&frames, &players, Some(("loss", 1000.0)));
        assert_eq!((lost.decided, lost.against), (Some(0), Some(2)));
        // a draw, or a battle whose result is not known, is decided nowhere
        assert_eq!((told_of(&frames, &players, Some(("draw", 1000.0))).decided, told_of(&frames, &players, None).decided), (None, None));
        // a chance that hardly moved names no stage, and a stage of under a minute is part of the one before
        let flat = told_of(&[at_p(1.0, 0.5), at_p(419.0, 0.55), at_p(800.0, 0.58)], &players, Some(("win", 800.0)));
        assert_eq!((flat.stages.len(), flat.stages[1].to, flat.decided, flat.against), (2, 800.0, None, None));
        assert!(told_of(&[], &players, Some(("win", 800.0))).stages.is_empty());
    }

    /// A clan battle is on borrowed accounts.
    #[test]
    fn a_clan_battle_tells_nothing_by_whose_account_it_is() {
        let players = [did(1, 150000.0, None, 2.5), did(2, 60000.0, None, 1.0), did(5, 60000.0, None, 1.0), did(6, 60000.0, None, 1.0)];
        let frames = [at_p(1.0, 0.5), at_p(900.0, 0.9), settled()];
        let told = |mode: &str| {
            let mut b = battle();
            b["mode"] = mode.into();
            review(&Input { battle: &b, frames: &frames, players: &players, end: Some(("win", 900.0)), results: None, rows: &[], id: "20261213_215811", ctx: None, clan: None })
        };
        let (random, clan) = (told("pvp"), told("clan"));
        assert!(random.delivered.is_some() && random.own.is_some());
        assert_eq!((clan.delivered, clan.own, clan.best[0].damage), (None, None, 150000.0));
        assert_eq!((clan.stages, clan.classes), (random.stages, random.classes));
    }

    #[test]
    fn a_class_is_lost_only_line_against_line() {
        // our battleships dealt a sixth and went down first; the cruisers, one a side, are told but not judged
        let players = [did(1, 10000.0, Some(300.0), 1.0), did(2, 10000.0, Some(400.0), 1.0), did(5, 60000.0, None, 1.0), did(6, 40000.0, Some(700.0), 1.0), did(3, 0.0, None, 1.0), did(7, 50000.0, None, 1.0)];
        let r = told_of(&[at_p(1.0, 0.5), at_p(900.0, 0.1), settled()], &players, Some(("loss", 900.0)));
        assert_eq!(r.classes, [
            Class { kind: "Battleship".into(), damage: [20000.0, 100000.0], alive: [350.0, 800.0], won: Some(false) },
            Class { kind: "Cruiser".into(), damage: [0.0, 50000.0], alive: [900.0, 900.0], won: None }]);
        // out-damaged, but afloat longer: not lost
        let longer = [did(1, 10000.0, None, 1.0), did(2, 10000.0, None, 1.0), did(5, 60000.0, Some(100.0), 1.0), did(6, 40000.0, None, 1.0)];
        assert_eq!(told_of(&[at_p(1.0, 0.5), settled()], &longer, Some(("win", 900.0))).classes[0].won, None);
        // before the results are in, the damage is only what the client saw
        assert!(told_of(&[at_p(1.0, 0.5), at_p(900.0, 0.1)], &players, Some(("loss", 900.0))).classes.is_empty());
    }

    #[test]
    fn what_the_users_sinking_cost() {
        let frames = [at_p(1.0, 0.5), at_p(296.0, 0.55), at_p(299.0, 0.6), at_p(300.0, 0.45), at_p(340.0, 0.3), at_p(361.0, 0.1)];
        let r = told_of(&frames, &[did(1, 0.0, Some(300.0), 1.0)], None);
        assert_eq!(r.sunk, Some(Sunk { sec: 300.0, before: 0.55, low: 0.3 }));
        // a log that ends with the user's ship, and a user who lived
        assert_eq!(told_of(&frames[..4], &[did(1, 0.0, Some(300.0), 1.0)], None).sunk, None);
        assert_eq!(told_of(&frames, &[did(1, 0.0, None, 1.0), did(2, 0.0, Some(300.0), 1.0)], None).sunk, None);
    }

    #[test]
    fn the_best_of_each_side_and_who_wasted_it() {
        // by score the best three are the battleships and the cruiser; the destroyers are not asked
        let players = [did(1, 0.0, None, 1.6), did(2, 0.0, None, 0.9), did(3, 0.0, None, 0.85), did(4, 0.0, None, 0.1), did(5, 0.0, None, 0.5), did(6, 0.0, None, 0.7), did(7, 0.0, None, 1.2), did(8, 0.0, None, 3.0)];
        let frames = [at_p(1.0, 0.5), settled()];
        assert_eq!(told_of(&frames, &players, None).delivered, Some(Delivered { ours: [3, 3], theirs: [1, 3], wasted: Some((acc(5), false, 0.5)) }));
        // everyone delivered: nobody to name; and nothing is said before the results are in
        let all: Vec<Did> = (1..=8).map(|n| did(n, 0.0, None, 1.0)).collect();
        assert_eq!(told_of(&frames, &all, None).delivered, Some(Delivered { ours: [3, 3], theirs: [3, 3], wasted: None }));
        assert_eq!(told_of(&frames[..1], &players, None).delivered, None);
    }

    fn row(id: &str, ship: &str, xp: f64, shots: u32, hits: u32, life: f64) -> Row {
        serde_json::from_value(json!({ "id": id, "start": "", "mode": "pvp", "version": "15.11", "map": "", "ship": ship, "win": true, "draw": false, "duration": 900.0, "damage": 0.0,
            "xp": xp, "xpw": xp, "kills": 0, "alive": true, "life": life, "shots": shots, "hits": hits, "div": 1, "kills_by": {}, "rank": 1, "team_n": 12, "left": [1, 1], "lost7": [0, 0] })).unwrap()
    }

    #[test]
    fn the_user_against_his_own_average() {
        let (b, frames, players) = (battle(), [at_p(1.0, 0.5), settled()], [did(1, 80000.0, None, 1.0)]);
        let own = |rows: &[Row]| review(&Input { battle: &b, frames: &frames, players: &players, end: None, results: None, rows, id: "20261213_215811", ctx: None, clan: None }).own;
        // the damage against the account's own average in the ship; the rest needs three earlier battles in it
        assert_eq!(own(&[]), Some(Own { damage: Some([80000.0, 50000.0]), xp: None, hit: None, life: None }));
        let mut rows = vec![row("20261201_100000", BB, 900.0, 100, 30, 600.0), row("20261202_100000", BB, 1100.0, 100, 20, 900.0), row("20261213_215811", BB, 1000.0, 50, 20, 450.0), row("20261203_100000", CA, 5000.0, 1, 1, 1.0)];
        assert_eq!(own(&rows).unwrap().xp, None);
        rows.push(row("20261203_110000", BB, 1000.0, 100, 25, 750.0));
        rows.push(row("20261214_100000", BB, 9000.0, 100, 100, 1.0)); // a later battle is not "usually"
        assert_eq!(own(&rows), Some(Own { damage: Some([80000.0, 50000.0]), xp: Some([1000.0, 1000.0]), hit: Some([0.4, 0.25]), life: Some([450.0, 750.0]) }));
        // an average of two battles is none, and without it there is no line
        let mut new = battle();
        new["allies"]["players"][0]["ship_stats"]["battles"] = json!(2);
        assert_eq!(review(&Input { battle: &new, frames: &frames, players: &players, end: None, results: None, rows: &rows, id: "20261213_215811", ctx: None, clan: None }).own, None);
    }

    #[test]
    fn who_stood_out_and_who_is_to_blame() {
        let mut players: Vec<Did> = [(1, 1.5), (2, 2.6), (3, 1.49), (4, 1.9), (5, 1.7), (6, 0.3), (7, 0.2), (8, 5.0)].iter().map(|(n, ratio)| did(*n, 1000.0 * *n as f64, None, *ratio)).collect();
        players[5].blame = json!([600.0, 30000.0]);
        players[6].blame = json!([600.0, 30000.0]);
        players[7].blame = json!([600.0, 30000.0]); // blamed whatever his damage: not among the best
        let r = told_of(&[at_p(1.0, 0.5), settled()], &players, None);
        assert_eq!(r.best.iter().map(|s| (s.account, s.ally, s.band)).collect::<Vec<_>>(), [(acc(2), true, 7), (acc(4), true, 6), (acc(5), false, 5), (acc(1), true, 5)]);
        assert_eq!(r.blamed.iter().map(|s| (s.account, s.damage)).collect::<Vec<_>>(), [(acc(7), 7000.0), (acc(6), 6000.0), (acc(8), 8000.0)]);
        // at most three a side
        let many: Vec<Did> = (1..=4).map(|n| did(n, 0.0, None, 2.0 + n as f64)).collect();
        assert_eq!(told_of(&[settled()], &many, None).best.iter().map(|s| s.account).collect::<Vec<_>>(), [acc(4), acc(3), acc(2)]);
        assert!(told_of(&[at_p(1.0, 0.5)], &players, None).best.is_empty());
    }

    fn seen(n: i64, damage: f64, credit: f64, sunk: Option<f64>) -> Seen {
        Seen { account: Some(acc(n)), damage: Some(damage), credit: Some(credit), sunk, exact: n == 1 }
    }

    fn with_players(sec: f64, players: Vec<Seen>) -> Frame {
        Frame { players, named: vec![Some(1.0), Some(0.5)], ..at_p(sec, 0.5) }
    }

    fn kinds(i: &Input) -> Vec<(&'static str, Option<i64>, f64)> {
        moments(i, &cast(i.battle), &i.players.iter().filter_map(|p| Some((p.account?, p))).collect()).iter().map(|m| (m.kind, m.account, m.value)).collect()
    }

    #[test]
    fn a_burst_is_measured_by_what_the_player_is_worth() {
        let (b, c) = (battle(), ctx());
        // a whole battle is worth 60,000 of a battleship; of an enemy one, half of whose side's damage has a name, 30,000
        let frames = [
            with_players(200.0, vec![seen(1, 0.0, 0.0, None), seen(2, 0.0, 0.0, None), seen(5, 1000.0, 0.0, None), seen(4, 0.0, 0.0, None)]),
            with_players(290.0, vec![seen(1, 0.0, 0.0, None), seen(2, 55000.0, 0.0, None), seen(5, 1000.0, 0.0, None), seen(4, 99999.0, 0.0, None)]),
            with_players(400.0, vec![seen(1, 50000.0, 9000.0, None), seen(2, 55000.0, 0.0, None), seen(5, 20000.0, 7000.0, None), seen(4, 99999.0, 0.0, None)]),
            with_players(600.0, vec![seen(1, 52000.0, 9000.0, None), seen(2, 56000.0, 0.0, None), seen(5, 21000.0, 7000.0, None), seen(4, 99999.0, 0.0, None)]),
        ];
        let i = Input { battle: &b, frames: &frames, players: &[], end: None, results: None, rows: &[], id: "", ctx: Some(&c), clan: None };
        // the enemy's 26,000 with his sinking; the user's 50,000 falls short of 51,000, his credit being in his damage
        // already; 2 dealt his before minute five; 4's ship has no server average
        assert_eq!(kinds(&i), [("burst", Some(acc(5)), 26000.0)]);
        assert!(kinds(&Input { ctx: None, ..i }).is_empty());
    }

    #[test]
    fn a_reconnect_is_no_burst() {
        let (b, c) = (battle(), ctx());
        let run = |frames: &[Frame]| kinds(&Input { battle: &b, frames, players: &[], end: None, results: None, rows: &[], id: "", ctx: Some(&c), clan: None });
        let not_exact = |damage, credit| Seen { exact: false, ..seen(1, damage, credit, None) };
        // a. kept-log reconnect (starts at 10 s so `late` is false and the post-exact filter does the work)
        let kept = [
            with_players(10.0, vec![not_exact(0.0, 0.0)]),
            with_players(500.0, vec![seen(1, 150000.0, 0.0, None)]),
            with_players(560.0, vec![not_exact(300.0, 0.0)]),
            with_players(570.0, vec![seen(1, 151000.0, 0.0, None)]),
            with_players(700.0, vec![seen(1, 151000.0, 0.0, None)]),
        ];
        // b. kept-log reconnect with a smaller named share on the reconnect frame
        let smaller = [
            with_players(10.0, vec![not_exact(0.0, 0.0)]),
            with_players(400.0, vec![seen(1, 120000.0, 0.0, None)]),
            with_players(500.0, vec![seen(1, 150000.0, 0.0, None)]),
            Frame { named: vec![Some(0.4), Some(0.5)], ..with_players(560.0, vec![not_exact(300.0, 0.0)]) },
            Frame { named: vec![Some(0.4), Some(0.5)], ..with_players(570.0, vec![seen(1, 151000.0, 0.0, None)]) },
        ];
        // c. rewritten log starting mid-battle at 560 s (`&kept[2..]`)
        assert_eq!((run(&kept), run(&smaller), run(&kept[2..])), (vec![], vec![], vec![]));
    }

    #[test]
    fn a_reconnect_is_no_melt() {
        let b = battle();
        let run = |frames: &[Frame]| kinds(&Input { battle: &b, frames, players: &[], end: None, results: None, rows: &[], id: "", ctx: None, clan: None });
        let not_exact = |damage| Seen { exact: false, ..seen(1, damage, 0.0, None) };
        let ship = |hp| vec![Afloat { account: Some(acc(5)), hp }];
        // a. kept-log reconnect: 559 s frame puts the post-reconnect decoder drop inside `dealt_by(..., 560 - 1)`
        let kept = [
            with_players(10.0, vec![not_exact(0.0)]),
            with_players(500.0, vec![seen(1, 150000.0, 0.0, None)]),
            with_players(559.0, vec![not_exact(300.0)]),
            Frame { ship_weights: ship(1.0), ..with_players(560.0, vec![not_exact(300.0)]) },
            Frame { ship_weights: ship(0.2), ..with_players(563.0, vec![seen(1, 151000.0, 0.0, None)]) },
        ];
        // b. rewritten log starting mid-battle at 560 s (`&kept[3..]`); positive control: genuine 50,000 allied damage
        let genuine = [
            Frame { ship_weights: ship(1.0), ..with_players(560.0, vec![seen(1, 150000.0, 0.0, None)]) },
            Frame { ship_weights: ship(0.2), ..with_players(563.0, vec![seen(1, 200000.0, 0.0, None)]) },
        ];
        // c. damage dealt during the disconnect gap must not all land in the first exact frame after reconnect
        let gap = [
            with_players(10.0, vec![not_exact(0.0)]),
            with_players(500.0, vec![seen(1, 100000.0, 0.0, None)]),
            with_players(559.0, vec![not_exact(0.0)]),
            Frame { ship_weights: ship(1.0), ..with_players(560.0, vec![not_exact(0.0)]) },
            Frame { ship_weights: ship(0.2), ..with_players(563.0, vec![seen(1, 140000.0, 0.0, None)]) },
        ];
        // d. normal-start positive control: first exact frame after pre-exact frames still counts
        let normal = [
            with_players(99.0, vec![not_exact(0.0)]),
            Frame { ship_weights: ship(1.0), ..with_players(100.0, vec![not_exact(0.0)]) },
            Frame { ship_weights: ship(0.2), ..with_players(103.0, vec![seen(1, 50000.0, 0.0, None)]) },
        ];
        let melt = vec![("melt", Some(acc(5)), 1.0 - 0.2)];
        assert_eq!(
            (run(&kept), run(&kept[3..]), run(&gap), run(&genuine), run(&normal)),
            (vec![], vec![], vec![], melt.clone(), melt),
        );
        // e. M-1: after reconnect other players' decoder totals restart at 0, which must not subtract from side sums and swallow real melts
        let both = |hp| vec![Afloat { account: Some(acc(5)), hp }, Afloat { account: Some(acc(3)), hp }];
        let after_reset = [
            with_players(10.0, vec![not_exact(0.0), seen(2, 0.0, 0.0, None), seen(6, 0.0, 0.0, None)]),
            // 555 s, within `GAP_S` of the reconnect frame: only the drop rule keeps the totals
            with_players(555.0, vec![seen(1, 150000.0, 0.0, None), seen(2, 80000.0, 0.0, None), seen(6, 70000.0, 0.0, None)]),
            Frame { ship_weights: both(1.0), ..with_players(560.0, vec![not_exact(300.0), seen(2, 0.0, 0.0, None), seen(6, 0.0, 0.0, None)]) },
            Frame { ship_weights: both(0.2), ..with_players(563.0, vec![seen(1, 151000.0, 0.0, None), seen(2, 50000.0, 0.0, None), seen(6, 25000.0, 0.0, None)]) },
        ];
        // f. M-2: first frame after a disconnect gap already exact must not count the gap's damage
        let exact_after_gap = [
            with_players(10.0, vec![not_exact(0.0)]),
            with_players(500.0, vec![seen(1, 100000.0, 0.0, None)]),
            Frame { ship_weights: ship(1.0), ..with_players(560.0, vec![seen(1, 140000.0, 0.0, None)]) },
            Frame { ship_weights: ship(0.2), ..with_players(563.0, vec![seen(1, 141000.0, 0.0, None)]) },
        ];
        let mut reset_melts = run(&after_reset);
        reset_melts.sort_by_key(|m| m.1);
        assert_eq!(
            (reset_melts, run(&exact_after_gap)),
            (vec![("melt", Some(acc(3)), 1.0 - 0.2), ("melt", Some(acc(5)), 1.0 - 0.2)], vec![]),
        );
        // g. M2-3: decoder restart within `GAP_S` (another player's total drops below half) resets like a gap
        let m2_3 = [
            with_players(551.0, vec![seen(1, 100000.0, 0.0, None), seen(2, 80000.0, 0.0, None)]),
            Frame { ship_weights: ship(1.0), ..with_players(560.0, vec![seen(1, 140000.0, 0.0, None), seen(2, 0.0, 0.0, None)]) },
            Frame { ship_weights: ship(0.2), ..with_players(563.0, vec![seen(1, 141000.0, 0.0, None)]) },
        ];
        // h. M2-1: after a gap reset without a prior exact frame, post-gap not-exact frames must not seed `prev`
        let m2_1 = [
            with_players(10.0, vec![not_exact(0.0)]),
            with_players(120.0, vec![not_exact(0.0)]),
            Frame { ship_weights: ship(1.0), ..with_players(180.0, vec![not_exact(0.0)]) },
            Frame { ship_weights: ship(0.2), ..with_players(182.0, vec![seen(1, 45000.0, 0.0, None)]) },
        ];
        // i. M2-2: a credit overestimate followed by a lower exact report must not let later damage count twice
        let m2_2 = [
            with_players(99.0, vec![not_exact(0.0)]),
            Frame { ship_weights: ship(1.0), ..with_players(100.0, vec![Seen { exact: false, ..seen(1, 0.0, 25000.0, None) }]) },
            with_players(100.5, vec![seen(1, 2000.0, 0.0, None)]),
            Frame { ship_weights: ship(0.2), ..with_players(103.0, vec![seen(1, 17000.0, 0.0, None)]) },
        ];
        assert_eq!((run(&m2_3), run(&m2_1), run(&m2_2)), (vec![], vec![], vec![]));
    }

    #[test]
    fn a_normal_start_or_wobble_keeps_only_real_bursts() {
        let (b, c) = (battle(), ctx());
        let run = |frames: &[Frame]| kinds(&Input { battle: &b, frames, players: &[], end: None, results: None, rows: &[], id: "", ctx: Some(&c), clan: None });
        let not_exact = |damage, credit| Seen { exact: false, ..seen(1, damage, credit, None) };
        // d. normal start keeps the first salvo
        let first_salvo = [
            with_players(10.0, vec![not_exact(0.0, 0.0)]),
            with_players(250.0, vec![not_exact(0.0, 0.0)]),
            with_players(260.0, vec![seen(1, 25000.0, 0.0, None)]),
            with_players(350.0, vec![seen(1, 55000.0, 0.0, None)]),
        ];
        // e. credit overestimate before the first exact report is no burst
        let credit_over = [
            with_players(10.0, vec![not_exact(0.0, 0.0)]),
            with_players(250.0, vec![not_exact(0.0, 0.0)]),
            with_players(300.0, vec![not_exact(0.0, 50000.0)]),
            with_players(301.0, vec![seen(1, 2000.0, 0.0, None)]),
            with_players(310.0, vec![seen(1, 3000.0, 0.0, None)]),
        ];
        // f. a 1-point wobble changes nothing (61,000 -> burst of 51,000; 60,999 -> no burst)
        let wobble = |end| [
            with_players(250.0, vec![seen(1, 10000.0, 0.0, None)]),
            with_players(320.0, vec![seen(1, 39995.0, 0.0, None)]),
            with_players(330.0, vec![seen(1, 39994.0, 0.0, None)]),
            with_players(400.0, vec![seen(1, end, 0.0, None)]),
        ];
        assert_eq!(
            (run(&first_salvo), run(&credit_over), run(&wobble(61000.0)), run(&wobble(60999.0))),
            (vec![("burst", Some(acc(1)), 55000.0)], vec![], vec![("burst", Some(acc(1)), 51000.0)], vec![]),
        );
        // a radar opened late (its first frame at 250 s) is no reconnect: the first salvo still counts
        assert_eq!(run(&first_salvo[1..]), [("burst", Some(acc(1)), 55000.0)]);
    }

    #[test]
    fn fires_and_streaks() {
        let (b, c) = (battle(), ctx());
        let fire = |n: i64, value: f64| Alert { account: acc(n), ally: n <= 4, kind: Kind::Fire, value };
        let frames = [
            Frame { alerts: vec![fire(2, 3.0), fire(6, 2.0)], ..with_players(300.0, vec![seen(2, 0.0, 0.0, None), seen(3, 0.0, 0.0, None), seen(5, 0.0, 0.0, None), seen(6, 0.0, 0.0, None), seen(7, 0.0, 0.0, None)]) },
            // 5 goes down and 2's credit rises; then 6 and 7 within three minutes of each other, 3 minutes 20 after
            Frame { alerts: vec![fire(2, 5.0), Alert { account: acc(3), ally: true, kind: Kind::Burst, value: 9.0 }], ..with_players(400.0, vec![seen(2, 0.0, 500.0, None), seen(3, 0.0, 0.0, None), seen(5, 0.0, 0.0, Some(399.0)), seen(6, 0.0, 0.0, None), seen(7, 0.0, 0.0, None)]) },
            Frame { alerts: vec![fire(2, 4.0)], ..with_players(600.0, vec![seen(2, 0.0, 900.0, None), seen(3, 0.0, 0.0, None), seen(5, 0.0, 0.0, Some(399.0)), seen(6, 0.0, 0.0, Some(600.0)), seen(7, 0.0, 0.0, None)]) },
            with_players(700.0, vec![seen(2, 0.0, 1500.0, None), seen(3, 0.0, 100.0, None), seen(5, 0.0, 0.0, Some(399.0)), seen(6, 0.0, 0.0, Some(600.0)), seen(7, 0.0, 0.0, Some(700.0))]),
        ];
        let i = Input { battle: &b, frames: &frames, players: &[], end: None, results: None, rows: &[], id: "", ctx: Some(&c), clan: None };
        let found = moments(&i, &cast(&b), &HashMap::new());
        // five fires when the alert stood highest; two sinkings in a run (the first was too long before), shared with 3 for the last
        assert_eq!(found.iter().map(|m| (m.kind, m.account, m.sec, m.value, m.span)).collect::<Vec<_>>(), [("fire", Some(acc(2)), Some(400.0), 5.0, Some(180.0)), ("streak", Some(acc(2)), Some(700.0), 2.0, Some(100.0))]);

        // the results name who sank whom, the user too: 1 sank 5, 6 and 7 two minutes apart
        let mut rows = serde_json::Map::new();
        for (victim, killer, life) in [(5, 1, 300.0), (6, 1, 420.0), (7, 1, 540.0), (8, 0, 900.0)] {
            let mut r = vec![json!(0); 550];
            (r[0], r[21], r[22], r[420]) = (json!(acc(victim)), json!(victim == 8), json!(life), json!(if killer > 0 { acc(killer) } else { 0 }));
            rows.insert(acc(victim).to_string(), json!(r));
        }
        let (results, columns) = (json!({ "playersPublicInfo": rows }), crate::recent::digest::columns_of(&json!({ "clientVersionFromExe": "15,11,0,1" }), &json!({ "playersPublicInfo": { "1": vec![0; 550] } })).unwrap());
        let i = Input { frames: &[], results: Some((&results, columns)), ..i };
        assert_eq!(kinds(&i), [("streak", Some(ME), 3.0)]);
    }

    #[test]
    fn a_ship_melts_only_under_fire_that_was_seen() {
        let b = battle();
        let hp = |n: i64, hp: f64| Afloat { account: Some(acc(n)), hp };
        let frame = |sec: f64, ships: Vec<Afloat>, dealt: [f64; 2]| Frame { ship_weights: ships, ..with_players(sec, vec![seen(2, dealt[0], 0.0, None), seen(6, dealt[1], 0.0, None)]) };
        let frames = [
            frame(100.0, vec![hp(3, 1.0), hp(5, 1.0), hp(7, 0.9), hp(2, 1.0)], [0.0, 0.0]),
            // our cruiser loses 70% of 31,400 in four seconds to 22,000 of the enemy's damage
            frame(104.0, vec![hp(3, 0.3), hp(5, 1.0), hp(7, 0.9), hp(2, 1.0)], [0.0, 22000.0]),
            // their battleship comes back into view with a fifth left: nothing was dealt meanwhile
            frame(300.0, vec![hp(3, 0.3), hp(5, 1.0), hp(7, 0.9), hp(2, 1.0)], [0.0, 22000.0]),
            frame(303.0, vec![hp(3, 0.3), hp(5, 0.2), hp(7, 0.9), hp(2, 1.0)], [100.0, 22000.0]),
            // our battleship loses as much, but over eight seconds
            frame(400.0, vec![hp(3, 0.3), hp(5, 0.2), hp(7, 0.9), hp(2, 0.65)], [100.0, 44000.0]),
            frame(408.0, vec![hp(3, 0.3), hp(5, 0.2), hp(7, 0.9), hp(2, 0.3)], [100.0, 80000.0]),
            // their cruiser is gone from one frame to the next, sunk from 90%: 28,260 of ours
            frame(500.0, vec![hp(3, 0.3), hp(5, 0.2), hp(7, 0.9), hp(2, 0.3)], [100.0, 80000.0]),
            frame(502.0, vec![hp(3, 0.3), hp(5, 0.2), hp(2, 0.3)], [30000.0, 80000.0]),
        ];
        let players = [did(7, 0.0, Some(501.0), 1.0)];
        let i = Input { battle: &b, frames: &frames, players: &players, end: None, results: None, rows: &[], id: "", ctx: None, clan: None };
        let found = moments(&i, &cast(&b), &[(acc(7), &players[0])].into_iter().collect());
        assert_eq!(found.iter().map(|m| (m.kind, m.account, m.ally, m.sec, (m.value * 100.0).round(), m.span)).collect::<Vec<_>>(),
            [("melt", Some(acc(7)), false, Some(501.0), 90.0, Some(1.0)), ("melt", Some(acc(3)), true, Some(104.0), 70.0, Some(4.0))]);
    }

    #[test]
    fn a_zone_taken_from_the_enemy_and_what_it_brought() {
        let b = battle();
        let zones = |sec: f64, owners: [i64; 3]| Frame { zones: owners.iter().map(|o| Zone(Some(*o), Some(-1), Some(0.0))).collect(), ..at_p(sec, 0.5) };
        // three zones, 0.6 points a second each. A: theirs, ours at 200 until the end (240 points). B: taken from nobody.
        // C: ours, theirs at 300, ours again at 380 (48 points for them, then 132 for us)
        let frames = [zones(100.0, [1, -1, 0]), zones(200.0, [0, -1, 0]), zones(250.0, [0, 0, 0]), zones(300.0, [0, 0, 1]), zones(380.0, [0, 0, 0]), zones(600.0, [0, 0, 0])];
        let i = Input { battle: &b, frames: &frames, players: &[], end: None, results: None, rows: &[], id: "", ctx: None, clan: None };
        let found = moments(&i, &cast(&b), &HashMap::new());
        assert_eq!(found.iter().map(|m| (m.kind, m.zone, m.ally, m.sec, m.value.round())).collect::<Vec<_>>(), [("zone", Some(0), true, Some(200.0), 240.0), ("zone", Some(2), true, Some(380.0), 132.0)]);
        // a map with one zone (arms race) has no such rule
        let one = [Frame { zones: vec![Zone(Some(1), Some(-1), Some(0.0))], ..at_p(1.0, 0.5) }, Frame { zones: vec![Zone(Some(0), Some(-1), Some(0.0))], ..at_p(900.0, 0.5) }];
        assert!(kinds(&Input { frames: &one, ..i }).is_empty());
    }

    #[test]
    fn spotting_and_potential_damage_come_from_the_results() {
        let b = battle();
        let mut rows = serde_json::Map::new();
        for (n, spot, tank) in [(1, 30000.0, [900000.0, 800000.0, 300000.0, 100000.0]), (4, 90000.0, [100000.0, 0.0, 0.0, 0.0]), (5, 69999.0, [1500000.0, 400000.0, 0.0, 0.0]), (99, 500000.0, [9e6, 0.0, 0.0, 0.0])] {
            let mut r = vec![json!(0); 550];
            (r[0], r[438 - 14]) = (json!(acc(n)), json!(spot));
            for (k, t) in tank.iter().enumerate() {
                r[438 - 10 + k] = if *t == 0.0 { Value::Null } else { json!(t) };
            }
            rows.insert(acc(n).to_string(), json!(r));
        }
        let results = json!({ "playersPublicInfo": rows });
        let columns = |version: &str, len: usize| crate::recent::digest::columns_of(&json!({ "clientVersionFromExe": version }), &json!({ "playersPublicInfo": { "1": vec![0; len] } })).unwrap();
        let i = Input { battle: &b, frames: &[], players: &[], end: None, results: Some((&results, columns("15,11,0,1", 550))), rows: &[], id: "", ctx: None, clan: None };
        // the most of each, when it is enough; somebody who was not in the battle is nobody
        assert_eq!(kinds(&i), [("spot", Some(acc(4)), 90000.0), ("tank", Some(ME), 2100000.0)]);
        // a client whose columns are not known by name tells neither
        assert!(kinds(&Input { results: Some((&results, columns("13,10,0,1", 485))), ..i }).is_empty());
    }

    #[test]
    fn audit_b18_13_a_lesta_layout_never_reads_told_columns() {
        let b = battle();
        let dmg = 31 + KNOWN;
        let mut rows = serde_json::Map::new();
        for (n, spot, tank) in [(1, 0.0, 2_100_000.0), (4, 90_000.0, 0.0)] {
            let mut r = vec![json!(0); 124];
            (r[0], r[dmg - SPOT_BACK], r[dmg - 10]) = (json!(acc(n)), json!(spot), json!(tank));
            rows.insert(acc(n).to_string(), json!(r));
        }
        let results = json!({ "playersPublicInfo": rows });
        let cols = |own_full: bool| -> Columns {
            serde_json::from_value(json!({
                "len": 124, "hits_main_ap": 206, "raw_exp": 31, "killer_db_id": 37, "killer_weapon": 39,
                "damage": dmg, "alive": 29, "life": 20, "kills": 26, "shots_main": 163,
                "own_full": own_full, "full_len": 602
            })).unwrap()
        };
        let (lesta, wg) = (cols(true), cols(false));
        let base = Input { battle: &b, frames: &[], players: &[], end: None, results: None, rows: &[], id: "", ctx: None, clan: None };
        assert!(kinds(&Input { results: Some((&results, &lesta)), ..base }).is_empty());
        assert_eq!(kinds(&Input { results: Some((&results, &wg)), ..base }), [("spot", Some(acc(4)), 90000.0), ("tank", Some(ME), 2100000.0)]);
    }

    #[test]
    fn five_moments_at_most_and_one_of_each_kind_first() {
        let b = battle();
        // six zones' worth of captures on a four-zone map would crowd out the rest: one zone first, then the melt
        let zones = |sec: f64, owners: [i64; 4]| Frame { zones: owners.iter().map(|o| Zone(Some(*o), Some(-1), Some(0.0))).collect(), ship_weights: vec![Afloat { account: Some(acc(3)), hp: if sec < 150.0 { 1.0 } else { 0.35 } }], ..with_players(sec, vec![seen(6, if sec < 150.0 { 0.0 } else { 20000.0 }, 0.0, None)]) };
        let frames = [zones(100.0, [1, 1, 1, 1]), zones(148.0, [1, 1, 1, 1]), zones(151.0, [0, 0, 0, 0]), zones(500.0, [1, 1, 1, 1]), zones(1100.0, [1, 1, 1, 1])];
        let i = Input { battle: &b, frames: &frames, players: &[], end: None, results: None, rows: &[], id: "", ctx: None, clan: None };
        let found = kinds(&i);
        assert_eq!(found.len(), 5);
        assert_eq!(found.iter().filter(|m| m.0 == "zone").count(), 4);
        assert_eq!(found.last().unwrap().0, "melt");
    }

    #[test]
    fn audit_b18_28_the_review_counts_the_credit_of_players_not_exact() {
        let players: Vec<Did> = serde_json::from_value(json!([
            { "account": acc(1), "damage": 50000.0, "credit": 15000.0, "exact": true, "xp": 1000.0, "ratio": 2.0, "band": 6 },
            { "account": acc(2), "damage": 25000.0, "credit": 45000.0, "exact": false, "xp": 1000.0, "ratio": 1.8, "band": 5 },
            { "account": acc(5), "damage": 20000.0, "credit": 10000.0, "exact": null, "xp": 1000.0, "ratio": 0.3, "band": 0, "blame": [600.0, 30000.0] },
            { "account": acc(6), "damage": 15000.0, "credit": 5000.0, "xp": 1000.0, "ratio": 1.0, "band": 3 },
        ])).unwrap();
        let frames = [at_p(1.0, 0.5), at_p(900.0, 0.8), settled()];
        let r = told_of(&frames, &players, Some(("win", 900.0)));
        assert_eq!(r.classes, [Class { kind: "Battleship".into(), damage: [120000.0, 50000.0], alive: [900.0, 900.0], won: Some(true) }]);
        assert_eq!(r.own.and_then(|o| o.damage), Some([50000.0, 50000.0]));
        assert_eq!(r.best.iter().map(|s| (s.account, s.damage)).collect::<Vec<_>>(), [(acc(1), 50000.0), (acc(2), 70000.0)]);
        assert_eq!(r.blamed.iter().map(|s| (s.account, s.damage)).collect::<Vec<_>>(), [(acc(5), 30000.0)]);

        let not_exact_me = [Did { account: Some(acc(1)), damage: Some(40000.0), credit: Some(12000.0), exact: false, ..Default::default() }];
        assert_eq!(told_of(&frames, &not_exact_me, Some(("win", 900.0))).own.and_then(|o| o.damage), Some([52000.0, 50000.0]));

        assert_eq!(Did::default().dealt(), None);
        assert_eq!(Did { damage: None, credit: Some(8000.0), exact: false, ..Default::default() }.dealt(), Some(8000.0));
        assert_eq!(Did { damage: None, credit: Some(8000.0), exact: true, ..Default::default() }.dealt(), None);
    }
}
