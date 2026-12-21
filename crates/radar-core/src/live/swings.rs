//! Where the live win probability of a battle swung, and what caused each swing (user, 2026-12-12: "能不能及时复盘
//!
//! A swing = the probability moved by `THRESHOLD` or more within `WINDOW` seconds, from the last second before it moved
//! to the furthest it got; swings that touch and go the same way are one, none ends in the first two minutes. Its move is booked frame by frame: to the ship that vanished in the frame (and to the score for the
//! sinking, which lands a second later), to the zone that changed hands, to the ships that lost health (by the
//! model's own `per_bar`, capped at the frame's move), what is left to a zone's capture starting or stopping, the rest
//! to nobody.
use super::decoder::Zone;
use super::model::{ShipWeight, ZoneWeight};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

pub const WINDOW: i64 = 10;
pub const THRESHOLD: f64 = 0.08;
/// Until then the number shown is the pre-battle one.
const QUIET_S: i64 = 120;
const M5_S: i64 = crate::plan_a::M5_S as i64;
/// The score for a sinking lands within this many seconds of the ship vanishing.
const SCORE_S: i64 = 3;
/// A cause is named when it carries at least this share of the swing; at most `CAUSES` of them.
const SHARE: f64 = 0.25;
const CAUSES: usize = 2;

/// What `swings` reads of one logged frame (`model::Estimate` as JSON).
#[derive(Debug, Clone, Deserialize)]
pub struct Frame {
    pub sec: Option<i64>,
    pub p: Option<f64>,
    pub stage: Option<i64>,
    pub my_team: Option<i64>,
    pub score: [Option<i64>; 2],
    #[serde(default)]
    pub zones: Vec<Zone>,
    #[serde(default)]
    pub ship_weights: Vec<ShipWeight>,
    #[serde(default)]
    pub zone_weights: Vec<ZoneWeight>,
    /// Arms Race pick-ups so far by team 0 and team 1; None in other battles and in logs from before 2026-12-17.
    #[serde(default)]
    pub picks: Option<[i64; 2]>,
}

/// (account, ally, ship type): bots have no account.
type Ship = (Option<i64>, bool, Option<i64>);
type Track = (Ship, usize);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Sink,
    Health,
    Zone,
    /// The switch from the pre-battle number to the live one, two minutes in.
    Start,
    M5,
    /// 「军备竞赛拾取差」); `ally` = ours (user, 2026-12-17: "军备竞赛抢占buff也会显示原因未知").
    Pick,
    /// A zone's capturer changing while its owner stays: `ally` = ours started taking it, false = theirs, None =
    /// nobody is any longer.
    Capture,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Cause {
    pub kind: Kind,
    /// The ship sunk or hit.
    pub account: Option<i64>,
    pub ally: Option<bool>,
    pub ship: Option<i64>,
    /// The zone that changed hands, and whose it is now: "ally", "enemy" or "neutral".
    pub zone: Option<usize>,
    pub owner: Option<&'static str>,
    /// Share of its health the ship had before the swing and after it (0 = sunk); `seen` = the client had seen it before.
    pub hp: Option<(f64, f64)>,
    pub seen: Option<bool>,
    /// Its part of the move.
    pub points: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Swing {
    /// Battle seconds.
    pub from: i64,
    pub to: i64,
    pub p0: f64,
    pub p1: f64,
    /// The largest causes going the swing's way, largest first.
    pub causes: Vec<Cause>,
    /// The part of the move booked to no cause.
    pub rest: f64,
    /// [the user's side, the enemy] at the end of the swing.
    pub score: [Option<i64>; 2],
}

struct Step {
    t0: i64,
    t1: i64,
    dp: f64,
    p1: f64,
    /// (ship track, what the model said its sinking was worth).
    sinks: Vec<(Track, f64)>,
    zones: Vec<(usize, Option<f64>)>,
    /// Ship track -> what the health it lost was worth.
    hp: Vec<(Track, f64)>,
    score: [i64; 2],
    /// Our pick-ups less theirs in the step: above 0 we took more.
    picked: i64,
    /// The same, all of the battle's up to the step's end: those of the first two minutes move the number only at 2:00.
    held: i64,
    /// Zones whose owner stayed but whose `capping` changed: (zone, how it moved for us: +1 or +2 our way, -1 or -2
    /// theirs, the capturer after it is ours; None = nobody).
    captures: Vec<(usize, i8, Option<bool>)>,
}

fn key(s: &ShipWeight) -> Ship {
    (s.account, s.ally, s.ship)
}

/// capturer counts only with progress above 0.
fn capping(z: &Zone, mine: i64) -> i8 {
    if z.2.unwrap_or(0.0) <= 0.0 {
        0
    } else if z.1 == Some(mine) {
        1
    } else if z.1 == Some(1 - mine) {
        -1
    } else {
        0
    }
}

fn steps(fr: &[&Frame]) -> (Vec<Step>, Vec<Vec<(Track, f64, bool)>>) {
    let Some(first) = fr.first() else { return (Vec::new(), Vec::new()) };
    let mut next_slot: HashMap<Ship, usize> = HashMap::new();
    let mut fresh = |k: Ship| {
        let slot = next_slot.entry(k).or_insert(0);
        let id = *slot;
        *slot += 1;
        id
    };
    let mut prev_nonempty: Vec<(Track, &ShipWeight)> = first.ship_weights.iter().map(|s| {
        let k = key(s);
        ((k, fresh(k)), s)
    }).collect();
    let mut tracks: Vec<Vec<(Track, f64, bool)>> = vec![prev_nonempty.iter().map(|(t, s)| (*t, s.hp, s.seen)).collect()];
    let out = fr.windows(2).map(|w| {
        let (a, b) = (w[0], w[1]);
        let (mut sinks, mut hp) = (Vec::new(), Vec::new());
        if !b.ship_weights.is_empty() {
            let emit = !a.ship_weights.is_empty();
            let mut order: Vec<Ship> = Vec::new();
            let mut before: HashMap<Ship, Vec<(usize, &ShipWeight)>> = HashMap::new();
            for &((k, slot), s) in &prev_nonempty {
                before.entry(k).or_insert_with(|| { order.push(k); Vec::new() }).push((slot, s));
            }
            let mut after_order: Vec<Ship> = Vec::new();
            let mut after: HashMap<Ship, Vec<&ShipWeight>> = HashMap::new();
            for s in &b.ship_weights {
                let k = key(s);
                after.entry(k).or_insert_with(|| { after_order.push(k); Vec::new() }).push(s);
            }
            let mut next_cur: Vec<(Track, &ShipWeight)> = Vec::new();
            for k in order {
                let xs = &before[&k];
                let ys = after.get(&k).map(Vec::as_slice).unwrap_or(&[]);
                let mut pairs: Vec<(f64, f64, usize, usize)> = (0..xs.len())
                    .flat_map(|i| (0..ys.len()).map(move |j| ((xs[i].1.hp - ys[j].hp).abs(), (xs[i].1.dp - ys[j].dp).abs(), i, j)))
                    .collect();
                pairs.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)).then(a.2.cmp(&b.2)).then(a.3.cmp(&b.3)));
                let (mut matched, mut used) = (vec![None; xs.len()], vec![false; ys.len()]);
                for (_, _, i, j) in pairs {
                    if matched[i].is_none() && !used[j] {
                        matched[i] = Some(j);
                        used[j] = true;
                    }
                }
                for (i, &(slot, s)) in xs.iter().enumerate() {
                    match matched[i] {
                        None => if emit { sinks.push(((k, slot), s.dp)); },
                        Some(j) => {
                            let now = ys[j];
                            next_cur.push(((k, slot), now));
                            if emit && now.hp != s.hp && s.hp > 0.0 {
                                hp.push(((k, slot), s.dp * (s.hp - now.hp) / s.hp.max(0.1)));
                            }
                        }
                    }
                }
                for (j, &now) in ys.iter().enumerate() {
                    if !used[j] {
                        next_cur.push(((k, fresh(k)), now));
                    }
                }
            }
            for k in after_order {
                if !before.contains_key(&k) {
                    for &now in &after[&k] {
                        next_cur.push(((k, fresh(k)), now));
                    }
                }
            }
            prev_nonempty = next_cur;
            tracks.push(prev_nonempty.iter().map(|(t, s)| (*t, s.hp, s.seen)).collect());
        } else {
            tracks.push(Vec::new());
        }
        let mut zones = Vec::new();
        for (i, (x, y)) in a.zones.iter().zip(&b.zones).enumerate() {
            if x.0 != y.0 {
                let w = a.zone_weights.iter().find(|z| z.zone == i);
                zones.push((i, if y.0 == a.my_team { w.and_then(|w| w.if_ours) } else if y.0 != Some(-1) { w.and_then(|w| w.if_theirs) } else { None }));
            }
        }
        // zones that changed hands are `zones`', not these
        let captures = match b.my_team {
            Some(mine @ (0 | 1)) => a.zones.iter().zip(&b.zones).enumerate().filter(|(_, (x, y))| x.0 == y.0 && capping(x, mine) != capping(y, mine)).map(|(i, (x, y))| (i, capping(y, mine) - capping(x, mine), (capping(y, mine) != 0).then_some(capping(y, mine) > 0))).collect(),
            _ => Vec::new(),
        };
        let score = [0, 1].map(|i| b.score[i].unwrap_or(0) - a.score[i].unwrap_or(0));
        let (picked, held) = match (a.picks, b.picks, b.my_team) {
            (Some(x), Some(y), Some(t @ (0 | 1))) => {
                let d = [y[0] - x[0], y[1] - x[1]];
                (d[t as usize] - d[1 - t as usize], y[t as usize] - y[1 - t as usize])
            }
            _ => (0, 0),
        };
        Step { t0: a.sec.unwrap_or(0), t1: b.sec.unwrap_or(0), dp: b.p.unwrap_or(0.0) - a.p.unwrap_or(0.0), p1: b.p.unwrap_or(0.0), sinks, zones, hp, score, picked, held, captures }
    }).collect();
    (out, tracks)
}

/// Upper bound on the time span expanded into a per-second grid in `spans` (2 hours, far beyond any match).
const MAX_SPAN: i64 = 7_200;

/// (from second, to second, value then, value now).
fn spans(first_p: f64, st: &[Step]) -> Vec<(i64, i64, f64, f64)> {
    let (Some(a), Some(b)) = (st.first(), st.last()) else { return Vec::new() };
    let (first, mut j, mut cur) = (a.t0, 0, first_p);
    let Some(span) = b.t1.checked_sub(first) else { return Vec::new() };
    if !first_p.is_finite() || !(0..=MAX_SPAN).contains(&span) {
        return Vec::new();
    }
    let mut grid = Vec::with_capacity(span as usize + 1); // the value shown at each whole second
    for s in first..=b.t1 {
        while j < st.len() && st[j].t1 <= s {
            cur = st[j].p1;
            j += 1;
        }
        grid.push(cur);
    }
    // x lies beyond y going up (or down)
    let further = |x: f64, y: f64, up: bool| if up { x > y } else { x < y };
    let mut out: Vec<(usize, usize, bool)> = Vec::new(); // by index into the grid
    for i in 0..grid.len() {
        let Some(w) = (1..=WINDOW as usize).find(|w| i + w < grid.len() && (grid[i + w] - grid[i]).abs() >= THRESHOLD) else { continue };
        let (c, up) = (i + w, grid[i + w] > grid[i]);
        // from the last second before it moves (not up to `WINDOW` earlier: the health before a sinking read 10 s
        // early made a sinking 被秒) to the furthest it gets within the window (not where it first passed `THRESHOLD`)
        let a = (i..=c).fold(i, |a, k| if further(grid[k], grid[a], up) { a } else { k });
        let b = (c..=(i + WINDOW as usize).min(grid.len() - 1)).fold(c, |b, k| if further(grid[k], grid[b], up) { k } else { b });
        // one with the last swing its way it touches, even across a turn the other way inside it: merged with the
        // previous one only, a fall with a rebound in it came out as two, the sinking in both (user, 2026-12-18:
        // "同一个船出现了两次")
        match out.iter_mut().rev().find(|s| s.2 == up) {
            Some(s) if a <= s.1 => {
                if further(grid[b], grid[s.1], up) {
                    s.1 = b;
                }
            }
            _ => out.push((a, b, up)),
        }
    }
    // the first two minutes show the pre-battle number, which moves only as the players' stats come in
    out.retain(|s| first.checked_add(s.1 as i64).is_some_and(|t| t >= QUIET_S));
    // in order of their end, which the replay's chips and 为什么跳 go by
    out.sort_by_key(|s| s.1);
    out.into_iter().map(|(a, b, _)| (first.saturating_add(a as i64), first.saturating_add(b as i64), grid[a], grid[b])).collect()
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Part {
    Sink(Track),
    Health(Track),
    Zone(usize),
    Start,
    M5,
    /// true: ours.
    Pick(bool),
    /// Zone: its starts and stops within a swing cancel; who captures is read from the steps booked to it.
    Capture(usize),
}

/// A cause: its part of the move and the first step it was booked in.
type Booked = (Part, f64, usize);

fn book(parts: &mut Vec<Booked>, part: Part, v: f64, step: usize) {
    match parts.iter_mut().find(|(p, _, _)| *p == part) {
        Some((_, sum, first)) => (*sum, *first) = (*sum + v, (*first).min(step)),
        None => parts.push((part, v, step)),
    }
}

/// Who was capturing after the steps booked to a capture: ((zone, the number up, the capturer is ours), how much of
/// the move those steps booked to it), in the order first booked.
type Capturers = Vec<((usize, bool, Option<bool>), f64)>;

/// (each cause's part of the move in the seconds a..b, in the order they first appear; the part booked to nobody; who
/// was capturing after the steps booked to each capture).
fn causes(st: &[Step], a: i64, b: i64) -> (Vec<Booked>, f64, Capturers) {
    let (mut parts, mut rest): (Vec<Booked>, f64) = (Vec::new(), 0.0);
    let mut capturers: Capturers = Vec::new();
    // ships sunk within the last `SCORE_S`, whose score may still land: (second, ship track, what the sinking was worth)
    let mut sunk: Vec<(i64, Track, f64)> = Vec::new();
    for (step, t) in st.iter().enumerate() {
        sunk.retain(|s| t.t1 - s.0 <= SCORE_S);
        sunk.extend(t.sinks.iter().map(|(k, w)| (t.t1, *k, *w)));
        if t.t1 <= a || t.t1 > b {
            continue;
        }
        let mut add = |part: Part, v: f64| book(&mut parts, part, v, step);
        // the part of the step's move booked to the captures
        let mut left = 0.0;
        // a sinking or a zone goes the step's way, or its worth is unknown (a zone turned neutral); every one when none
        // does: an ally and an enemy sunk in one step were both booked the step's fall, the enemy the larger part
        let all: Vec<(Part, f64, Option<f64>)> = t.sinks.iter().map(|(k, w)| (Part::Sink(*k), w.abs() + 1e-6, Some(*w))).chain(t.zones.iter().map(|(i, w)| (Part::Zone(*i), w.unwrap_or(0.0).abs() + 1e-6, *w))).collect();
        let with: Vec<_> = all.iter().filter(|e| e.2.is_none_or(|w| w * t.dp >= 0.0)).collect();
        let events = if with.is_empty() { all.iter().collect() } else { with };
        let lost: f64 = t.hp.iter().map(|h| h.1).sum();
        let scored = t.score.iter().any(|d| *d >= 15) || t.score.iter().any(|d| *d <= -10);
        // the score lands for the ships sunk just before that go its way, each once: only the last step's sinkings
        // were kept, so two sunk a second apart had the first one's score booked to the second
        let scorers: Vec<Track> = if scored { sunk.iter().filter(|s| s.0 < t.t1 && s.2 * t.dp > 0.0).map(|s| s.1).collect() } else { Vec::new() };
        let switch = if t.t0 < QUIET_S && QUIET_S <= t.t1 { Some(Part::Start) } else if t.t0 < M5_S && M5_S <= t.t1 { Some(Part::M5) } else { None };
        // what neither ships nor zones changing hands explain: the captures starting or stopping, when the model's
        // summed capping moved the step's way, split evenly over the zones that went that way; else the model switching
        // (20261218_194019 at 10:32, 22 points to an enemy capture start, was 原因不明). The switches fade in over a
        // minute, so a capture in their step is what moved it.
        let net: i32 = t.captures.iter().map(|c| i32::from(c.1)).sum();
        let going: Vec<_> = if f64::from(net) * t.dp > 0.0 { t.captures.iter().filter(|c| f64::from(c.1) * t.dp > 0.0).collect() } else { Vec::new() };
        let fallback: Vec<(Part, f64)> = if going.is_empty() {
            switch.map(|s| (s, 1.0)).into_iter().collect()
        } else {
            going.iter().map(|c| (Part::Capture(c.0), 1.0 / going.len() as f64)).collect()
        };
        if !events.is_empty() {
            let whole: f64 = events.iter().map(|e| e.1).sum();
            for (part, w, _) in events {
                add(*part, t.dp * w / whole);
            }
        } else if !scorers.is_empty() {
            for k in &scorers {
                add(Part::Sink(*k), t.dp / scorers.len() as f64);
            }
            sunk.retain(|s| !scorers.contains(&s.1));
        } else if t.picked != 0 && (t.picked > 0) == (t.dp > 0.0) {
            add(Part::Pick(t.picked > 0), t.dp);
        } else if switch == Some(Part::Start) && t.held != 0 && (t.held > 0) == (t.dp > 0.0) {
            // smooth since the pre-battle number fades out over a minute: they are what moved it
            add(Part::Pick(t.held > 0), t.dp);
        } else if !t.hp.is_empty() && lost * t.dp > 0.0 {
            let with_it: f64 = t.hp.iter().filter(|h| h.1 * t.dp > 0.0).map(|h| h.1.abs()).sum();
            let share = (lost.abs() / t.dp.abs()).min(1.0);
            for (k, v) in t.hp.iter().filter(|h| h.1 * t.dp > 0.0) {
                add(Part::Health(*k), t.dp * share * v.abs() / with_it);
            }
            // at 2:00 and 5:00 what the health does not cover is the model switching (logs from before the switches
            // faded in, 2026-12-15); the switch came first and took a health loss of that second whole
            if fallback.is_empty() {
                rest += t.dp * (1.0 - share);
            }
            for (part, w) in &fallback {
                add(*part, t.dp * (1.0 - share) * w);
            }
            left = 1.0 - share;
        } else if fallback.is_empty() {
            rest += t.dp;
        } else {
            for (part, w) in &fallback {
                add(*part, t.dp * w);
            }
            left = 1.0;
        }
        // who captured after the step, weighed by what it booked to the capture: a step the health nearly covered
        // has its 2% overrule the enemy starting that booked the fall (Gemini, 2026-12-19)
        let booked = t.dp.abs() * left / going.len().max(1) as f64;
        for c in going.iter().filter(|_| booked > 0.0) {
            let key = (c.0, t.dp > 0.0, c.2);
            match capturers.iter_mut().find(|(k, _)| *k == key) {
                Some((_, sum)) => *sum += booked,
                None => capturers.push((key, booked)),
            }
        }
    }
    // a ship that lost health and then sank: one cause; so a zone being captured and then taken the same way
    let sinks: Vec<Track> = parts.iter().filter_map(|(p, _, _)| if let Part::Sink(k) = p { Some(*k) } else { None }).collect();
    let taken: Vec<(usize, f64)> = parts.iter().filter_map(|(p, v, _)| if let Part::Zone(i) = p { Some((*i, *v)) } else { None }).collect();
    let mut out: Vec<Booked> = Vec::new();
    for (part, v, step) in parts {
        let part = match part {
            Part::Health(k) if sinks.contains(&k) => Part::Sink(k),
            Part::Capture(i) if taken.iter().any(|&(z, w)| z == i && w * v > 0.0) => Part::Zone(i),
            other => other,
        };
        book(&mut out, part, v, step);
    }
    (out, rest, capturers)
}

/// The swings of the frames so far, oldest first. Frames outside the running battle are passed over.
pub fn swings(frames: &[Frame]) -> Vec<Swing> {
    let fr: Vec<&Frame> = frames.iter().filter(|f| f.p.is_some_and(f64::is_finite) && f.sec.is_some() && f.stage == Some(0)).collect();
    let Some(first) = fr.first() else { return Vec::new() };
    let (st, tracks) = steps(&fr);
    // a ship's health and whether it had been seen, at the last frame up to `sec` (0.0 once it is gone): a second can
    // hold several frames, and the swing's value at `sec` is that of its last one (20261215_042251 at 7:49 read
    // "96%→96%" from the first)
    let at = |tr: Track, sec: i64| {
        fr.iter().rposition(|f| f.sec <= Some(sec))
            .and_then(|i| tracks[i].iter().find(|(t, _, _)| *t == tr))
            .map_or((0.0, true), |&(_, hp, seen)| (hp, seen))
    };
    spans(first.p.unwrap_or(0.0), &st).into_iter().map(|(a, b, p0, p1)| {
        let (parts, rest, capturers) = causes(&st, a, b);
        let total: f64 = parts.iter().map(|p| p.1).sum::<f64>() + rest;
        let mut named: Vec<&Booked> = parts.iter().filter(|p| p.1 * total > 0.0 && p.1.abs() >= SHARE * total.abs()).collect();
        named.sort_by(|x, y| y.1.abs().total_cmp(&x.1.abs()));
        // the last frame of the swing's last second, as `at`: the first one had a zone taken in it still neutral
        let end = fr.iter().rev().find(|f| f.sec <= Some(b)).unwrap_or(first);
        let mine = end.my_team.unwrap_or(0).clamp(0, 1) as usize;
        let causes = named.into_iter().take(CAUSES).map(|(part, points, step)| {
            let blank = Cause { kind: Kind::Start, account: None, ally: None, ship: None, zone: None, owner: None, hp: None, seen: None, points: *points };
            match *part {
                Part::Sink(tr) | Part::Health(tr) => {
                    // as it was before the first step booked to it: read at the swing's start it was up to `WINDOW`
                    // seconds old when the number crept first, and a ship shot down to a quarter was 被秒 (fr[step]
                    // is that step's first frame; a ship already gone there had its score land in the swing)
                    let before = tracks[*step].iter().find(|(t, _, _)| *t == tr).map_or_else(|| at(tr, a), |&(_, hp, seen)| (hp, seen));
                    let ((before, seen), after) = (before, if matches!(part, Part::Sink(_)) { 0.0 } else { at(tr, b).0 });
                    Cause { kind: if matches!(part, Part::Sink(_)) { Kind::Sink } else { Kind::Health }, account: tr.0.0, ally: Some(tr.0.1), ship: tr.0.2, hp: Some((before, after)), seen: Some(seen), ..blank }
                }
                Part::Zone(i) => {
                    let owner = end.zones.get(i).and_then(|z| z.0);
                    Cause { kind: Kind::Zone, zone: Some(i), owner: Some(if owner == end.my_team { "ally" } else if owner == Some(-1) { "neutral" } else { "enemy" }), ..blank }
                }
                Part::Start => blank,
                Part::M5 => Cause { kind: Kind::M5, ..blank },
                Part::Pick(ours) => Cause { kind: Kind::Pick, ally: Some(ours), ..blank },
                Part::Capture(i) => {
                    // who captured after the steps that booked the most to it the way it went: read at the swing's end,
                    // a later step that did not book to it (a sinking's) could say 我方开始占 for a fall
                    let mut ally: Option<(Option<bool>, f64)> = None;
                    for &((z, up, ours), w) in &capturers {
                        if (z, up) == (i, *points > 0.0) && ally.is_none_or(|a| w > a.1) {
                            ally = Some((ours, w));
                        }
                    }
                    let ally = ally.and_then(|a| a.0);
                    Cause { kind: Kind::Capture, zone: Some(i), ally, ..blank }
                }
            }
        }).collect();
        Swing { from: a, to: b, p0, p1, causes, rest, score: [end.score[mine], end.score[1 - mine]] }
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ship(account: i64, ally: bool, hp: f64, dp: f64) -> ShipWeight {
        ShipWeight { account: Some(account), ally, ship: Some(1), hp, seen: true, dp, per_bar: dp / hp.max(0.1) }
    }

    fn frame(sec: i64, p: f64, score: [i64; 2], owner: i64, ships: Vec<ShipWeight>) -> Frame {
        let zone = ZoneWeight { zone: 0, owner: "neutral".into(), points: 100.0, if_ours: Some(0.1), if_theirs: Some(-0.1) };
        Frame { sec: Some(sec), p: Some(p), stage: Some(0), my_team: Some(0), score: score.map(Some), zones: vec![Zone(Some(owner), Some(-1), Some(0.0))], ship_weights: ships, zone_weights: vec![zone], picks: None }
    }

    /// An Arms Race pick-up is named, whose it was; a log without picks books none.
    #[test]
    fn a_pick_up_is_named() {
        let ships = || vec![ship(1, true, 1.0, -0.2), ship(2, false, 1.0, 0.2)];
        let mut frames = vec![
            frame(200, 0.62, [300, 300], -1, ships()),
            frame(201, 0.50, [300, 300], -1, ships()),
            frame(240, 0.50, [300, 300], -1, ships()),
        ];
        let picks = [Some([0, 0]), Some([0, 1]), Some([0, 1])];
        frames.iter_mut().zip(picks).for_each(|(f, p)| f.picks = p);
        let found = swings(&frames);
        assert_eq!((found.len(), found[0].causes[0].kind, found[0].causes[0].ally), (1, Kind::Pick, Some(false)), "{found:?}");
        frames.iter_mut().for_each(|f| f.picks = None);
        assert!(swings(&frames)[0].causes.is_empty());
    }

    /// The enemy starts taking the only zone and the number falls 22 points, nothing else happening (user's battle
    /// 20261218_194019 at 10:32, 45→23%, shown as 原因不明); a capture starting in a second a ship is shot keeps the
    /// health's part as the health's.
    #[test]
    fn a_capture_starting_is_named() {
        let ships = || vec![ship(1, true, 0.5, -0.2), ship(2, false, 0.5, 0.2)];
        // the zones as (capturer, progress), owner none, at `sec` with `p`
        let at = |sec: i64, p: f64, zones: &[(i64, f64)]| Frame { zones: zones.iter().map(|&(by, progress)| Zone(Some(-1), Some(by), Some(progress))).collect(), ..frame(sec, p, [380, 460], -1, ships()) };
        let one = |frames: &[Frame]| {
            let found = swings(frames);
            assert_eq!(found.len(), 1, "{found:?}");
            found.into_iter().next().unwrap()
        };
        let named = |s: &Swing| s.causes.iter().map(|c| (c.kind, c.zone, c.ally)).collect::<Vec<_>>();
        // the user's battle: ours "capturing" at 0 progress, then theirs at 0.008
        let s = one(&[at(631, 0.45, &[(0, 0.0)]), at(632, 0.23, &[(1, 0.008)]), at(660, 0.23, &[(1, 0.3)])]);
        assert_eq!(named(&s), [(Kind::Capture, Some(0), Some(false))]);
        assert!(s.rest.abs() < 1e-9, "{s:?}");
        // the capturer comes in a frame before the progress: the number moves with the progress, as the model reads it
        let s = one(&[at(630, 0.45, &[(-1, 0.0)]), at(631, 0.45, &[(1, 0.0)]), at(632, 0.23, &[(1, 0.008)]), at(660, 0.23, &[(1, 0.3)])]);
        assert_eq!(named(&s), [(Kind::Capture, Some(0), Some(false))]);
        // the enemy's progress falls back to 0 with him still in: nobody capturing now
        let s = one(&[at(631, 0.23, &[(1, 0.35)]), at(632, 0.45, &[(1, 0.0)]), at(660, 0.45, &[(1, 0.0)])]);
        assert_eq!(named(&s), [(Kind::Capture, Some(0), None)]);
        // ours starting cannot be why the number fell
        let s = one(&[at(631, 0.45, &[(-1, 0.0)]), at(632, 0.23, &[(0, 0.01)]), at(660, 0.23, &[(0, 0.3)])]);
        assert!(s.causes.is_empty() && (s.rest + 0.22).abs() < 1e-9, "{s:?}");
        // ours into A and theirs into B in one second: the model's summed capping did not move, so neither is why
        let s = one(&[at(631, 0.45, &[(-1, 0.0), (-1, 0.0)]), at(632, 0.23, &[(0, 0.01), (1, 0.01)]), at(660, 0.23, &[(0, 0.3), (1, 0.3)])]);
        assert!(s.causes.is_empty(), "{s:?}");
        // ours into A, theirs into B and C: the sum fell, and the fall is B's and C's
        let s = one(&[at(631, 0.45, &[(-1, 0.0), (-1, 0.0), (-1, 0.0)]), at(632, 0.23, &[(0, 0.01), (1, 0.01), (1, 0.01)]), at(660, 0.23, &[(0, 0.3), (1, 0.3), (1, 0.3)])]);
        assert_eq!(named(&s), [(Kind::Capture, Some(1), Some(false)), (Kind::Capture, Some(2), Some(false))]);
        // theirs bounced in and out of A twice before an ally sank: the bounces cancel and the sinking is the cause
        let ally = |on: bool| if on { vec![ship(1, true, 1.0, -0.2), ship(2, false, 1.0, 0.2)] } else { vec![ship(2, false, 1.0, 0.2)] };
        let bounce = [(600, 0.50, 0.0), (601, 0.35, 0.01), (602, 0.50, 0.0), (603, 0.35, 0.01), (604, 0.50, 0.0)];
        let mut frames: Vec<Frame> = bounce.iter().map(|&(sec, p, progress)| Frame { ship_weights: ally(true), ..at(sec, p, &[(1, progress)]) }).collect();
        frames.extend([Frame { ship_weights: ally(false), ..at(605, 0.30, &[(1, 0.0)]) }, Frame { ship_weights: ally(false), ..at(635, 0.30, &[(1, 0.0)]) }]);
        let found = swings(&frames);
        // (each bounce moved 15 points and is a swing of its own; the one over the sinking is 600-605)
        let big = found.iter().find(|s| (s.from, s.to) == (600, 605)).expect("the swing over the sinking");
        assert_eq!(big.causes.iter().map(|c| c.kind).collect::<Vec<_>>(), [Kind::Sink], "{big:?}");
        // theirs into both: half each
        let s = one(&[at(631, 0.45, &[(-1, 0.0), (-1, 0.0)]), at(632, 0.23, &[(1, 0.01), (1, 0.01)]), at(660, 0.23, &[(1, 0.3), (1, 0.3)])]);
        assert!(s.causes.len() == 2 && s.causes.iter().all(|c| c.kind == Kind::Capture && (c.points + 0.11).abs() < 1e-9), "{s:?}");
        // without knowing which team is ours nobody is said to capture
        let mut blind = [at(631, 0.45, &[(-1, 0.0)]), at(632, 0.23, &[(1, 0.008)]), at(660, 0.23, &[(1, 0.3)])];
        blind.iter_mut().for_each(|f| f.my_team = None);
        assert!(one(&blind).causes.is_empty());
        // at 5:00 the capture, not the switch (which fades in over a minute)
        let s = one(&[at(299, 0.45, &[(-1, 0.0)]), at(300, 0.23, &[(1, 0.008)]), at(330, 0.23, &[(1, 0.3)])]);
        assert_eq!(named(&s), [(Kind::Capture, Some(0), Some(false))]);
        // the ally lost all the health the fall is worth: the capture starting in that second takes none of it...
        let hit = |hp: f64| vec![ship(1, true, hp, -0.2), ship(2, false, 0.5, 0.2)];
        let s = one(&[at(631, 0.45, &[(-1, 0.0)]), Frame { ship_weights: hit(0.25), ..at(632, 0.35, &[(1, 0.008)]) }, Frame { ship_weights: hit(0.25), ..at(660, 0.35, &[(1, 0.3)]) }]);
        assert_eq!(named(&s), [(Kind::Health, None, Some(true))]);
        // ...and what the health leaves is the capture's
        let s = one(&[at(631, 0.45, &[(-1, 0.0)]), Frame { ship_weights: hit(0.3), ..at(632, 0.25, &[(1, 0.008)]) }, Frame { ship_weights: hit(0.3), ..at(660, 0.25, &[(1, 0.3)]) }]);
        let points = |k: Kind| s.causes.iter().find(|c| c.kind == k).map(|c| c.points);
        assert!((points(Kind::Health).unwrap() + 0.08).abs() < 1e-9 && (points(Kind::Capture).unwrap() + 0.12).abs() < 1e-9 && s.rest.abs() < 1e-9, "{s:?}");
        // at 5:00 ours into A and theirs into B: the sum did not move, the switch is what is left
        let s = one(&[at(299, 0.45, &[(-1, 0.0), (-1, 0.0)]), at(300, 0.23, &[(0, 0.01), (1, 0.01)]), at(330, 0.23, &[(0, 0.3), (1, 0.3)])]);
        assert_eq!(named(&s), [(Kind::M5, None, None)]);
        // (owner, capturer, progress) of zone A, the ships
        let zf = |sec: i64, p: f64, z: (i64, i64, f64), ships: Vec<ShipWeight>| Frame { zones: vec![Zone(Some(z.0), Some(z.1), Some(z.2))], ship_weights: ships, ..frame(sec, p, [380, 460], -1, Vec::new()) };
        let both = || vec![ship(1, true, 1.0, -0.2), ship(2, false, 1.0, 0.2)];
        let captures = |found: &[Swing]| found.iter().flat_map(|s| s.causes.iter().filter(|c| c.kind == Kind::Capture).map(|c| (c.ally, c.points))).collect::<Vec<_>>();
        // theirs nearly done, then A theirs two seconds later: one cause, A taken
        let found = swings(&[zf(600, 0.60, (-1, -1, 0.0), both()), zf(601, 0.45, (-1, 1, 0.95), both()), zf(603, 0.35, (1, -1, 0.0), both()), zf(635, 0.35, (1, -1, 0.0), both())]);
        assert_eq!(found.iter().map(|s| s.causes.iter().map(|c| (c.kind, c.owner)).collect::<Vec<_>>()).collect::<Vec<_>>(), [vec![(Kind::Zone, Some("enemy"))]], "{found:?}");
        // a fall booked to theirs starting is told as theirs, whatever A is at the swing's end: ours in it by then
        // with an ally sinking in that second (Gemini's A), ours in it with the number up a little (B), A theirs in
        // a second an enemy sank (C)
        let half = || vec![ship(1, true, 0.5, -0.2), ship(2, false, 1.0, 0.2)];
        let cases = [
            vec![zf(600, 0.60, (-1, -1, 0.0), both()), zf(601, 0.40, (-1, 1, 0.01), both()), zf(602, 0.25, (-1, 0, 0.01), vec![ship(2, false, 1.0, 0.2)]), zf(635, 0.25, (-1, 0, 0.3), vec![ship(2, false, 1.0, 0.2)])],
            vec![zf(600, 0.60, (-1, -1, 0.0), both()), zf(601, 0.40, (-1, 1, 0.01), both()), zf(602, 0.45, (-1, 0, 0.01), both()), zf(603, 0.35, (-1, 0, 0.01), half()), zf(635, 0.35, (-1, 0, 0.3), half())],
            vec![zf(600, 0.60, (-1, -1, 0.0), both()), zf(601, 0.45, (-1, 1, 0.95), both()), zf(602, 0.47, (1, -1, 0.0), vec![ship(1, true, 1.0, -0.2)]), zf(603, 0.35, (1, -1, 0.0), vec![ship(1, true, 0.4, -0.2)]), zf(635, 0.35, (1, -1, 0.0), vec![ship(1, true, 0.4, -0.2)])],
        ];
        // theirs start (booked), ours start (booked the other way), then ours stop in a second an ally lost more than
        // the fall: that step booked the capture nothing, so it is still theirs that is told
        let fourth = vec![zf(600, 0.60, (-1, -1, 0.0), both()), zf(601, 0.45, (-1, 1, 0.01), both()), zf(602, 0.47, (-1, 0, 0.01), both()), zf(603, 0.37, (-1, 0, 0.0), vec![ship(1, true, 0.4, -0.2), ship(2, false, 1.0, 0.2)]), zf(635, 0.37, (-1, 0, 0.0), vec![ship(1, true, 0.4, -0.2), ship(2, false, 1.0, 0.2)])];
        // ...and the same when the health leaves the capture a sliver, 2% of it or a rounding (0.45 → 0.35 against a
        // health loss of 0.1): the enemy starting booked the fall, ours stopping a crumb (Gemini, 2026-12-19)
        let crumb = |shift: f64, hp: f64| {
            let shot = || vec![ship(1, true, hp, -0.2), ship(2, false, 1.0, 0.2)];
            vec![zf(600, 0.60 + shift, (-1, -1, 0.0), both()), zf(601, 0.45 + shift, (-1, 1, 0.01), both()), zf(602, 0.47 + shift, (-1, 0, 0.01), both()), zf(603, 0.37 + shift, (-1, 0, 0.0), shot()), zf(635, 0.37 + shift, (-1, 0, 0.0), shot())]
        };
        for frames in cases.into_iter().chain([fourth, crumb(0.0, 0.51), crumb(-0.02, 0.5)]) {
            let found = swings(&frames);
            let c = captures(&found);
            assert!(!c.is_empty() && c.iter().all(|&(ally, v)| ally == Some(v > 0.0)), "{found:?}");
        }
    }

    /// An enemy loses half its health, then sinks; the score for it lands a second later; later a zone is taken.
    #[test]
    fn a_sinking_takes_the_health_lost_before_it_and_the_score_after_it() {
        let both = |hp: f64| vec![ship(1, true, 1.0, -0.2), ship(2, false, hp, 0.2)];
        let frames = vec![
            frame(200, 0.50, [300, 300], -1, both(1.0)),
            frame(201, 0.50, [300, 300], -1, both(1.0)),
            frame(203, 0.55, [300, 300], -1, both(0.5)),
            frame(204, 0.60, [300, 300], -1, vec![ship(1, true, 1.0, -0.2)]),
            frame(205, 0.68, [340, 275], -1, vec![ship(1, true, 1.0, -0.2)]),
            frame(230, 0.68, [340, 275], -1, vec![ship(1, true, 1.0, -0.2)]),
            frame(231, 0.78, [340, 275], 0, vec![ship(1, true, 1.0, -0.2)]),
            frame(260, 0.78, [340, 275], 0, vec![ship(1, true, 1.0, -0.2)]),
        ];
        let found = swings(&frames);
        assert_eq!(found.len(), 2, "{found:?}");
        let (sink, zone) = (&found[0], &found[1]);
        assert_eq!((sink.causes.len(), sink.causes[0].kind, sink.causes[0].account, sink.causes[0].ally), (1, Kind::Sink, Some(2), Some(false)));
        assert!((sink.causes[0].points - 0.18).abs() < 1e-9 && sink.rest.abs() < 1e-9 && sink.causes[0].hp == Some((1.0, 0.0)), "{sink:?}");
        assert_eq!((zone.causes[0].kind, zone.causes[0].zone, zone.causes[0].owner, zone.score), (Kind::Zone, Some(0), Some("ally"), [Some(340), Some(275)]));
        // nothing swings in a battle that does not move, and frames from before the battle are passed over
        let mut calm = vec![frame(0, 0.5, [300, 300], -1, both(1.0)), frame(60, 0.53, [300, 300], -1, both(1.0))];
        calm[0].stage = Some(1);
        assert!(swings(&calm).is_empty());
    }

    fn at(sec: i64, p: f64, ships: Vec<ShipWeight>) -> Frame {
        frame(sec, p, [300, 300], -1, ships)
    }

    fn sinks_of(found: &[Swing], account: i64) -> usize {
        found.iter().filter(|s| s.causes.iter().any(|c| c.kind == Kind::Sink && c.account == Some(account))).count()
    }

    /// A fall with a rebound inside it, the ally sunk at its end: one swing has the sinking, and the swings come in
    /// the order of their end (user, 2026-12-18: "同一个船出现了两次", AL蒙彼利埃 at 10:35 in two rows).
    #[test]
    fn a_fall_with_a_rebound_in_it_names_the_sinking_once() {
        let two = || vec![ship(1, true, 1.0, -0.2), ship(2, false, 1.0, 0.2)];
        let found = swings(&[at(600, 0.80, two()), at(601, 0.78, two()), at(602, 0.87, two()), at(603, 0.70, vec![ship(2, false, 1.0, 0.2)]), at(640, 0.70, vec![ship(2, false, 1.0, 0.2)])]);
        assert_eq!(sinks_of(&found, 1), 1, "{found:?}");
        assert!(found.windows(2).all(|w| w[0].to <= w[1].to), "{found:?}");
    }

    /// The score for a sinking lands a second after it and takes the number further: the swing runs on to it.
    #[test]
    fn a_swing_ends_where_it_got_furthest() {
        let found = swings(&[
            at(200, 0.50, vec![ship(1, true, 1.0, -0.2), ship(2, false, 1.0, 0.2)]),
            at(201, 0.59, vec![ship(1, true, 1.0, -0.2)]),
            frame(202, 0.66, [345, 300], -1, vec![ship(1, true, 1.0, -0.2)]),
            frame(240, 0.66, [345, 300], -1, vec![ship(1, true, 1.0, -0.2)]),
        ]);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!((found[0].from, found[0].to, found[0].p1), (200, 202, 0.66));
    }

    /// The number stands still for ten seconds while an enemy is lit and shot down to a quarter, then he is sunk: the
    /// swing starts the second before, with his health then; and two sinkings ten calm seconds apart are two swings.
    #[test]
    fn a_swing_starts_when_the_number_moves() {
        let foe = |hp: f64, seen: bool| ShipWeight { seen, ..ship(2, false, hp, 0.2) };
        let mut frames = vec![at(200, 0.50, vec![foe(1.0, false)]), at(202, 0.50, vec![foe(0.95, true)]), at(206, 0.50, vec![foe(0.25, true)])];
        frames.extend([at(210, 0.60, vec![]), at(240, 0.60, vec![])]);
        // an empty list of ships is no list: the sinking needs another ship left
        frames.iter_mut().for_each(|f| f.ship_weights.push(ship(1, true, 1.0, -0.2)));
        let found = swings(&frames);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!((found[0].from, found[0].causes[0].kind, found[0].causes[0].hp, found[0].causes[0].seen), (209, Kind::Sink, Some((0.25, 0.0)), Some(true)), "{found:?}");
        let (a, b) = (|| ship(1, true, 1.0, -0.2), |id: i64| ship(id, false, 1.0, 0.1));
        let found = swings(&[at(200, 0.50, vec![a(), b(2), b(3)]), at(205, 0.60, vec![a(), b(3)]), at(214, 0.60, vec![a(), b(3)]), at(215, 0.70, vec![a()]), at(250, 0.70, vec![a()])]);
        assert_eq!((found.len(), sinks_of(&found, 2), sinks_of(&found, 3)), (2, 1, 1), "{found:?}");
    }

    /// A zone taken in a second with two frames: the zone and the score are those of its last frame.
    #[test]
    fn a_zone_taken_is_read_from_the_last_frame_of_the_second() {
        let ships = || vec![ship(1, true, 1.0, -0.2), ship(2, false, 1.0, 0.2)];
        let found = swings(&[frame(390, 0.50, [880, 500], -1, ships()), frame(400, 0.50, [880, 500], -1, ships()), frame(400, 0.62, [920, 500], 0, ships()), frame(430, 0.62, [920, 500], 0, ships())]);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!((found[0].causes[0].kind, found[0].causes[0].owner, found[0].score), (Kind::Zone, Some("ally"), [Some(920), Some(500)]));
    }

    /// What happened in a step against its move takes none of it: an ally and an enemy sunk at once in a fall, the
    /// score of an enemy sunk just before landing as an ally loses half his health, a pick-up of ours in a fall.
    #[test]
    fn a_cause_against_the_move_is_not_named() {
        let found = swings(&[at(400, 0.60, vec![ship(1, true, 1.0, -0.10), ship(2, false, 1.0, 0.12), ship(3, false, 1.0, 0.1)]), at(401, 0.51, vec![ship(3, false, 1.0, 0.1)]), at(440, 0.51, vec![ship(3, false, 1.0, 0.1)])]);
        assert_eq!((sinks_of(&found, 1), sinks_of(&found, 2)), (1, 0), "{found:?}");
        let found = swings(&[
            at(400, 0.60, vec![ship(1, true, 1.0, -0.2), ship(2, false, 1.0, 0.02)]),
            at(401, 0.61, vec![ship(1, true, 1.0, -0.2)]),
            frame(402, 0.51, [345, 300], -1, vec![ship(1, true, 0.5, -0.2)]),
            frame(440, 0.51, [345, 300], -1, vec![ship(1, true, 0.5, -0.2)]),
        ]);
        assert_eq!((found.len(), found[0].causes[0].kind, found[0].causes[0].account), (1, Kind::Health, Some(1)), "{found:?}");
        let mut frames = vec![at(400, 0.60, vec![ship(1, true, 1.0, -0.2)]), at(401, 0.50, vec![ship(1, true, 0.5, -0.2)]), at(440, 0.50, vec![ship(1, true, 0.5, -0.2)])];
        frames.iter_mut().zip([[0, 0], [1, 0], [1, 0]]).for_each(|(f, p)| f.picks = Some(p));
        let found = swings(&frames);
        assert_eq!((found.len(), found[0].causes[0].kind), (1, Kind::Health), "{found:?}");
    }

    /// An ally sunk, then an enemy a second later, then the ally's score lands: the fall is the ally's.
    #[test]
    fn a_score_lands_for_the_ship_it_is_for() {
        let (a, b, c) = (ship(1, true, 1.0, -0.2), ship(2, false, 1.0, 0.2), ship(3, false, 1.0, 0.1));
        let found = swings(&[
            at(398, 0.60, vec![a.clone(), b.clone(), c.clone()]),
            at(400, 0.58, vec![b.clone(), c.clone()]),
            at(401, 0.60, vec![c.clone()]),
            frame(402, 0.48, [300, 345], -1, vec![c.clone()]),
            frame(440, 0.48, [300, 345], -1, vec![c]),
        ]);
        let fall = found.iter().find(|s| s.p1 < s.p0).unwrap();
        assert_eq!((fall.causes[0].kind, fall.causes[0].account), (Kind::Sink, Some(1)), "{found:?}");
    }

    /// The model switches fade in over a minute, so 2:00 and 5:00 are smooth: a health loss there is the health's, and
    /// in Arms Race the first two minutes' pick-ups, which move the number at 2:00, are named; a jump with nothing on
    /// the water at 2:00 is still the switch (logs from before the fades).
    #[test]
    fn the_model_switches_take_only_what_nothing_else_explains() {
        let ally = |hp: f64| vec![ship(1, true, hp, -0.2), ship(2, false, 1.0, 0.2)];
        let found = swings(&[at(290, 0.60, ally(1.0)), at(299, 0.60, ally(1.0)), at(300, 0.50, ally(0.5)), at(340, 0.50, ally(0.5))]);
        assert_eq!((found.len(), found[0].causes[0].kind), (1, Kind::Health), "{found:?}");
        let mut frames = vec![at(100, 0.50, ally(1.0)), at(119, 0.50, ally(1.0)), at(120, 0.60, ally(1.0)), at(160, 0.60, ally(1.0))];
        frames.iter_mut().for_each(|f| f.picks = Some([2, 0]));
        let found = swings(&frames);
        assert_eq!((found.len(), found[0].causes[0].kind, found[0].causes[0].ally), (1, Kind::Pick, Some(true)), "{found:?}");
        frames.iter_mut().for_each(|f| f.picks = None);
        assert_eq!(swings(&frames)[0].causes[0].kind, Kind::Start);
    }

    /// The pre-battle number moving in the first two minutes, as the players' stats come in, is no swing.
    #[test]
    fn nothing_swings_in_the_first_two_minutes() {
        let ships = || vec![ship(1, true, 1.0, -0.2), ship(2, false, 1.0, 0.2)];
        assert!(swings(&[at(0, 0.50, ships()), at(8, 0.40, ships()), at(60, 0.40, ships()), at(130, 0.40, ships())]).is_empty());
    }

    #[test]
    fn two_same_ship_bots_one_sinks() {
        let bot = |hp: f64, dp: f64| ShipWeight { account: None, ally: true, ship: Some(1001), hp, seen: true, dp, per_bar: dp };
        let found = swings(&[at(120, 0.50, vec![bot(1.0, -0.15), bot(0.5, -0.10)]), at(121, 0.35, vec![bot(0.5, -0.10)])]);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!((found[0].causes[0].kind, found[0].causes[0].account, found[0].causes[0].ally, found[0].causes[0].ship, found[0].causes[0].hp),
                   (Kind::Sink, None, Some(true), Some(1001), Some((1.0, 0.0))), "{found:?}");
    }

    #[test]
    fn two_same_ship_bots_second_sinks_or_loses_hp() {
        let bot = |hp: f64, dp: f64, seen: bool| ShipWeight { account: None, ally: true, ship: Some(1001), hp, seen, dp, per_bar: dp };
        // Case A: survivor listed first, distinct `seen` on sinking second bot
        let found = swings(&[at(120, 0.50, vec![bot(0.5, -0.10, false), bot(1.0, -0.15, true)]), at(121, 0.35, vec![bot(0.5, -0.10, false)])]);
        assert_eq!(found.len(), 1, "case A: {found:?}");
        assert_eq!((found[0].causes[0].kind, found[0].causes[0].hp, found[0].causes[0].seen),
                   (Kind::Sink, Some((1.0, 0.0)), Some(true)), "case A: {found:?}");

        // Case B: health drop on second bot
        let found = swings(&[at(120, 0.50, vec![bot(1.0, -0.15, true), bot(0.8, -0.15, true)]), at(121, 0.38, vec![bot(1.0, -0.15, true), bot(0.2, -0.05, true)])]);
        assert_eq!(found.len(), 1, "case B: {found:?}");
        assert_eq!((found[0].causes[0].kind, found[0].causes[0].hp),
                   (Kind::Health, Some((0.8, 0.2))), "case B: {found:?}");

        // Case C: first bot loses health, second bot sinks in same swing (must stay separate instances)
        let found = swings(&[
            at(120, 0.60, vec![bot(1.0, -0.15, true), bot(0.8, -0.15, true)]),
            at(121, 0.50, vec![bot(0.5, -0.10, true), bot(0.8, -0.15, true)]),
            at(122, 0.35, vec![bot(0.5, -0.10, true)]),
        ]);
        assert_eq!(found.len(), 1, "case C: {found:?}");
        assert_eq!(found[0].causes.len(), 2, "case C: {found:?}");
        let sink = found[0].causes.iter().find(|c| c.kind == Kind::Sink).expect("case C sink");
        let hp = found[0].causes.iter().find(|c| c.kind == Kind::Health).expect("case C health");
        assert_eq!(sink.hp, Some((0.8, 0.0)), "case C sink: {found:?}");
        assert_eq!(hp.hp, Some((1.0, 0.5)), "case C health: {found:?}");
    }
}
