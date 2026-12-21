//! A clan battle told man by man: who ate torpedoes, which destroyer was focused down, who took armour-piercing
use crate::live::decoder::{Decoder, Deeds, Player, Sight};
use crate::live::replay::SIGHT;
use crate::live::LiveModel;
use crate::win::Token;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

/// x 30 m: a torpedo ending this close to an enemy ship, with a damage record in the same second, hit it.
const TORP_NEAR: f64 = 12.0;
/// A salvo this close in time to the ship's main-gun call is from the main guns (the rest: secondaries).
const MAIN_GUN_S: f64 = 0.15;
/// Torpedo damage taken, of full health, that gets marked.
const TORP_BAD: f64 = 0.25;
/// This share of full health gone within this many seconds is "lost a lot at once".
const BURST_S: f64 = 30.0;
const BURST: f64 = 0.45;
/// One attacker with this share of such a drop: the nearest thing to a positioning mistake.
const ONE_SHIP: f64 = 0.8;
/// Sunk before this share of the battle's length is an early death.
const EARLY: f64 = 0.5;
/// Damage counts as converted when its target sank within this many seconds of it.
const FOCUS_S: f64 = 30.0;
/// A destroyer's burst from this many attackers is "focused".
const FOCUS_SHIPS: usize = 2;
/// Armour-piercing damage a cruiser or battleship took within this many seconds, of full health.
const AP_S: f64 = 30.0;
const AP_BAD: f64 = 0.30;
/// A damage record is a shell's when the same attacker has a hit this close to it in time.
const AP_NEAR_S: f64 = 1.5;
/// An ammunition is AP / SAP / HE when its shell count is this near the settled count of that kind.
const AP_TOL: f64 = 0.3;

/// Columns of a settled row, in the layout of clients 15.10 and 15.11 (550 columns; by the names in replay_unpack's
/// CLIENT_PUBLIC_RESULTS). A row of any other width gets no review: 15.2 to 15.9 have them elsewhere, unchecked.
mod col {
    pub const WIDTH: usize = 550;
    pub const TEAM: usize = 6;
    pub const FULL: usize = 15;
    pub const ALIVE: usize = 21;
    pub const LIFE: usize = 22;
    /// AP, SAP, HE.
    pub const SHOTS_MAIN: [usize; 3] = [35, 36, 37];
    pub const HITS_MAIN: [usize; 3] = [68, 69, 70];
    pub const HITS_TPD: usize = 77;
    pub const TPD_TAKEN: usize = 113;
    pub const DAMAGE_MAIN_AP: usize = 160;
    pub const DAMAGE_TPD: [usize; 3] = [169, 170, 171];
    /// Every `received_damage_*`.
    pub const TAKEN: [std::ops::RangeInclusive<usize>; 2] = [206..=269, 271..=271];
    pub const TAKEN_AP: usize = 206;
    pub const TAKEN_TPD: [usize; 3] = [209, 210, 211];
    pub const DAMAGE: usize = 438;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// 吃雷: by the settled numbers, the whole battle.
    Torpedoed,
    /// 驱逐被集火.
    Focused,
    /// 巡洋 / 战列吃 AP.
    Ap,
    /// 被一条船打穿.
    OneShip,
    /// 被打沉的一波.
    SunkInOne,
    /// 大掉血没沉.
    Hurt,
    /// 早期沉没.
    Early,
    /// 开火没输出: by the medians of the clan battles kept here (`fired`), so not among `review`'s.
    Fired,
}

impl Kind {
    /// The three the user named (2026-12-17: "做了相反的动作 比如说吃雷，dd被集火掉大血, ca/bb短时间吃到大量ap伤害").
    pub fn mistake(self) -> bool {
        matches!(self, Kind::Torpedoed | Kind::Focused | Kind::Ap)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Mark {
    pub kind: Kind,
    /// The battle second it began (`Early`: when he sank); None for what is told of the whole battle.
    pub at: Option<f64>,
    /// How long it took, in seconds.
    pub secs: f64,
    /// The share of his full health it cost him. `Fired`: his damage a minute over the median's.
    pub share: f64,
    /// Torpedoes that hit him, or ships that shot at him. `Fired`: main-gun shells.
    pub n: usize,
    /// (account, share of his full health) of the ships that did it: three at most, the most first.
    pub by: Vec<(i64, f64)>,
    pub sunk: bool,
    /// `Early`: how many ships' worth of health he had dealt. `Fired`: his damage.
    pub dealt: f64,
    /// `Fired`: his main guns' hit rate, and whether the median is of his ship (else of his class).
    pub hit: f64,
    pub own_ship: bool,
    /// What it cost his own side in win chance (`costs`): the chance as it was less the chance with that health given
    /// back to him. None where the model was not asked: `Early`, `Fired`, a build without the model.
    pub cost: Option<f64>,
    /// What the win model is asked for its cost: (battle second, health to give him back, or the health he had before).
    #[serde(skip)]
    pub undo: Vec<(f64, Undo)>,
}

impl Default for Mark {
    fn default() -> Self {
        Self { kind: Kind::Early, at: None, secs: 0.0, share: 0.0, n: 0, by: Vec::new(), sunk: false, dealt: 0.0, hit: 0.0, own_ship: false, cost: None, undo: Vec::new() }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Undo {
    Back(f64),
    Had(f64),
}

/// One player of the battle; health and time in zones only while this client saw him.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Row {
    pub account: i64,
    pub vehicle: i64,
    pub own: bool,
    /// The ship type (shipParamsId).
    pub ship: i64,
    pub class: String,
    pub full: f64,
    pub alive: bool,
    pub life: f64,
    pub damage: f64,
    /// Damage dealt as ships' worth of health, and the share of it on targets that sank within `FOCUS_S`.
    pub took: f64,
    pub converted: f64,
    pub shots: f64,
    pub hit_rate: f64,
    /// What the stream saw of his main guns and his damage.
    pub seen_shots: usize,
    pub seen_hits: usize,
    pub seen_damage: f64,
    pub torps_eaten: f64,
    pub torp_share: f64,
    pub torps_seen: usize,
    /// His deepest drop within `BURST_S`, of full health: the marked ones, and any.
    pub burst: f64,
    pub burst_any: f64,
    pub in_zone: f64,
    pub contest: f64,
    pub marks: Vec<Mark>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Review {
    pub length: f64,
    pub my_team: i64,
    /// What the replay clock is ahead of the battle's.
    pub offset: f64,
    pub rows: Vec<Row>,
    /// Torpedo hits in the stream: matched to a ship by a damage record, by the sinking, not at all.
    pub torpedoes: [usize; 3],
    /// (Ammunition, kind: 1 AP, 2 SAP, 3 HE) of every ship whose shells of it are as many as the results say: what the
    /// live alerts of the next battles know an AP shell by (`Usual`). A battle kept before 2026-12-17 has none.
    #[serde(default)]
    pub ammo: Vec<(i64, u8)>,
}

/// The largest drops of health within `BURST_S`: (from second, to second, health lost), biggest first, `most` at most.
/// `series` is (second, health) in time order; a hole longer than two samples (the ship was out of sight) ends a window.
fn bursts(series: &[(f64, f64)], need: f64, most: usize) -> Vec<(f64, f64, f64)> {
    fn deepest(part: &[(f64, f64)], need: f64, out: &mut Vec<(f64, f64, f64)>) {
        let mut best: Option<(f64, f64, f64)> = None;
        for (i, (t0, h0)) in part.iter().enumerate() {
            for j in i + 1..part.len() {
                let (t1, h1) = part[j];
                if t1 <= *t0 {
                    continue;
                }
                if t1 - t0 > BURST_S || t1 - part[j - 1].0 > 2.0 * SIGHT {
                    break;
                }
                // the shortest window among the equally deep ones
                let deeper = |b: (f64, f64, f64)| h0 - h1 > b.2 || h0 - h1 == b.2 && t1 - t0 < b.1 - b.0;
                if h0 - h1 >= need && best.is_none_or(deeper) {
                    best = Some((*t0, t1, h0 - h1));
                }
            }
        }
        let Some(b) = best else { return };
        out.push(b);
        let side = |keep: &dyn Fn(f64) -> bool| part.iter().copied().filter(|p| keep(p.0)).collect::<Vec<_>>();
        deepest(&side(&|t| t <= b.0), need, out);
        deepest(&side(&|t| t >= b.1), need, out);
    }
    let mut out = Vec::new();
    deepest(series, need, &mut out);
    out.sort_by(|a, b| b.2.total_cmp(&a.2));
    out.truncate(most);
    out
}

/// The most damage within `window` seconds of `recs` = (second, attacker, damage) in time order: (damage, first second,
/// last second, damage by attacker in the order they first hit).
fn heaviest(recs: &[(f64, i64, f64)], window: f64) -> Option<(f64, f64, f64, Vec<(i64, f64)>)> {
    let (mut best, mut j, mut run) = (None::<(f64, usize, usize)>, 0, 0.0);
    for (i, (t, _, d)) in recs.iter().enumerate() {
        run += d;
        while recs[j].0 < t - window {
            run -= recs[j].2;
            j += 1;
        }
        if best.is_none_or(|b| run > b.0) {
            best = Some((run, j, i));
        }
    }
    let (sum, from, to) = best?;
    Some((sum, recs[from].0, recs[to].0, tally(recs[from..=to].iter().map(|r| (r.1, r.2)))))
}

/// What the blow that sank a ship at `t` took, which has no damage record: the health he was last seen with, less the
/// damage recorded on him since. `series` = (second, health) while in sight, in time order; `hits` = (second, damage)
/// of the damage on him, on the same clock.
fn last_blow(series: &[(f64, f64)], hits: impl Iterator<Item = (f64, f64)>, t: f64) -> f64 {
    let Some(seen) = series.iter().rev().find(|p| p.0 <= t && p.1 > 0.0) else { return 0.0 };
    seen.1 - hits.filter(|h| seen.0 < h.0 && h.0 <= t).map(|h| h.1).sum::<f64>()
}

fn tally(pairs: impl Iterator<Item = (i64, f64)>) -> Vec<(i64, f64)> {
    let mut out: Vec<(i64, f64)> = Vec::new();
    for (k, v) in pairs {
        match out.iter_mut().find(|e| e.0 == k) {
            Some(e) => e.1 += v,
            None => out.push((k, v)),
        }
    }
    out
}

/// `tally`'s first three by amount.
fn top(mut by: Vec<(i64, f64)>) -> Vec<(i64, f64)> {
    by.sort_by(|a, b| b.1.total_cmp(&a.1));
    by.truncate(3);
    by
}

struct Ship<'a> {
    id: i64,
    account: i64,
    team: i64,
    ship: i64,
    class: String,
    full: f64,
    r: &'a [Value],
}

/// None when the battle was not sampled, or its results are not in the layout this knows (`col`). `class` = a ship
/// type's class ("Destroyer", ...).
pub fn review(players: &[Player], deeds: &Deeds, sights: &[Sight], results: &Value, class: &dyn Fn(i64) -> String) -> Option<Review> {
    let rows = results["playersPublicInfo"].as_object()?;
    let me = results["accountDBID"].as_i64()?;
    let row = |account: i64| rows.get(&account.to_string())?.as_array().filter(|r| r.len() == col::WIDTH);
    let num = |r: &[Value], i: usize| r[i].as_f64().unwrap_or(0.0);
    let sum = |r: &[Value], cols: &[usize]| cols.iter().map(|i| num(r, *i)).sum::<f64>();
    let mine = row(me)?[col::TEAM].as_i64()?;
    let first = sights.first()?;
    let offset = first.clock - (first.snap.duration? - first.snap.left?) as f64;
    let clock = |t: f64| t - offset;
    let length = results["commonList"][8].as_f64()?;

    let mut ships: Vec<Ship> = Vec::new();
    for p in players {
        let (Some(account), Some(id), Some(team)) = (p.account, p.vehicle, p.team) else { continue };
        let Some(r) = row(account) else { continue };
        let full = [num(r, col::FULL), p.max_hp.unwrap_or(0) as f64].into_iter().find(|h| *h != 0.0).unwrap_or(1.0);
        ships.push(Ship { id, account, team, ship: p.ship.unwrap_or(0), class: p.ship.map(class).unwrap_or_default(), full, r });
    }
    let at: HashMap<i64, usize> = ships.iter().enumerate().map(|(n, s)| (s.id, n)).collect();
    let ship = |id: i64| at.get(&id).map(|n| &ships[*n]);
    // the names fit when what one side dealt is what the other took
    let both = |dealt: &[usize], got: &[usize]| {
        let teams: HashSet<i64> = ships.iter().map(|s| s.team).collect();
        let of = |cols: &[usize], t: i64, same: bool| ships.iter().filter(|s| (s.team == t) == same).map(|s| sum(s.r, cols)).sum::<f64>();
        teams.iter().all(|t| (of(dealt, *t, true) - of(got, *t, false)).abs() <= 2.0)
    };
    if !(both(&col::DAMAGE_TPD, &col::TAKEN_TPD) && both(&[col::DAMAGE_MAIN_AP], &[col::TAKEN_AP]) && both(&[col::HITS_TPD], &[col::TPD_TAKEN])) {
        return None;
    }
    let death_at: HashMap<i64, f64> = deeds.deaths.iter().map(|(t, v, _)| (*v, clock(*t))).collect();
    let sinker: HashMap<i64, i64> = deeds.deaths.iter().map(|(_, v, k)| (*v, *k)).collect();

    // ---- what the stream saw: who hit whom for how much (replay clock)
    let (mut live, mut worth): (HashMap<i64, f64>, HashMap<i64, f64>) = Default::default();
    let mut on_victim: HashMap<i64, Vec<(f64, i64, f64)>> = HashMap::new();
    for (t, v, a, d) in &deeds.damage {
        if let (Some(victim), Some(by)) = (ship(*v), ship(*a)) {
            if victim.team != by.team {
                *live.entry(*a).or_default() += d;
                *worth.entry(*a).or_default() += d / victim.full;
                on_victim.entry(*v).or_default().push((*t, *a, *d));
            }
        }
    }
    let hits_on = |v: i64| on_victim.get(&v).map_or(&[][..], Vec::as_slice);
    let mut focus: HashMap<i64, f64> = HashMap::new();
    for (v, sunk) in &death_at {
        for (t, a, d) in hits_on(*v) {
            if sunk - FOCUS_S <= clock(*t) && clock(*t) <= sunk + 1.0 {
                *focus.entry(*a).or_default() += d;
            }
        }
    }

    let (by_ammo, seen_shots, seen_hits) = main_guns(deeds);

    // ---- which damage was armour-piercing shells. The records carry no kind of damage: an ammunition is AP when its
    // owner fired about as many of it as the settled AP count says, and a record is AP when most of that attacker's hits
    // around it are (1 = AP, 2 = SAP, 3 = HE, 0 = not known)
    let mut kind_of: HashMap<(i64, i64), u8> = HashMap::new();
    for s in &ships {
        // the main guns' ammunition only (as `main_guns` counts it): the settled counts are of the main guns
        let fired: Vec<(i64, f64)> = by_ammo.iter().filter(|e| e.0 .0 == s.id && e.1[0] >= e.1[1]).map(|e| (e.0 .1, e.1[2] as f64)).collect();
        let mut pairs: Vec<(f64, usize, usize, i64)> = Vec::new();
        for (k, column) in col::SHOTS_MAIN.iter().enumerate() {
            let want = num(s.r, *column);
            if want == 0.0 {
                continue;
            }
            let tol = (AP_TOL * want).max(2.0);
            for (fi, &(ammo, n)) in fired.iter().enumerate() {
                let diff = (n - want).abs();
                if diff <= tol {
                    pairs.push((diff, k, fi, ammo));
                }
            }
        }
        pairs.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
        let mut used_k = [false; 3];
        for (_, k, _, ammo) in pairs {
            if !used_k[k] && !kind_of.contains_key(&(s.id, ammo)) {
                kind_of.insert((s.id, ammo), k as u8 + 1);
                used_k[k] = true;
            }
        }
    }
    let shells = shells_hit(deeds, &|o, ammo| kind_of.get(&(o, ammo)).copied().unwrap_or(0));
    // victim -> (battle second, attacker, damage)
    let mut ap_on: HashMap<i64, Vec<(f64, i64, f64)>> = HashMap::new();
    for (v, recs) in &on_victim {
        for (t, a, d) in recs {
            if shells.get(a).is_some_and(|hs| mostly_ap(hs, *t)) {
                ap_on.entry(*v).or_default().push((clock(*t), *a, *d));
            }
        }
    }

    // ---- torpedoes that hit, with the second and the owner: victim -> (second, owner, damage)
    let (mut used, mut eaten): (HashSet<(i64, usize)>, HashMap<i64, Vec<(f64, i64, f64)>>) = Default::default();
    let mut torpedoes = [0; 3];
    for (t, o, near) in &deeds.torpedo_hits {
        let his = |r: &&(f64, i64, f64)| r.1 == *o && (r.0 - t).abs() <= 1.0;
        let (hit, sunk) = torpedo_victim(deeds, &|i| ship(i).map(|s| s.team), *t, *o, near);
        torpedoes[if hit.is_some() { 0 } else if sunk.is_some() { 1 } else { 2 }] += 1;
        let Some(v) = hit.or(sunk) else { continue };
        let recs: Vec<usize> = hits_on(v).iter().enumerate().filter(|(_, r)| his(r)).map(|(k, _)| k).collect();
        let got = recs.iter().filter(|k| !used.contains(&(v, **k))).map(|k| hits_on(v)[*k].2).sum();
        used.extend(recs.iter().map(|k| (v, *k)));
        eaten.entry(v).or_default().push((clock(*t), *o, got));
    }

    // ---- health while in sight, and seconds inside a zone
    let (mut in_zone, mut contest): (HashMap<i64, f64>, HashMap<i64, f64>) = Default::default();
    let mut series: HashMap<i64, Vec<(f64, f64)>> = HashMap::new();
    for s in sights {
        for (id, (place, in_sight)) in &s.ships {
            // teammates leave sight too, with stale health
            let (Some(sh), true, Some(rich)) = (ship(*id), *in_sight, s.snap.rich_ships.get(id)) else { continue };
            series.entry(*id).or_default().push((clock(s.clock), if rich.alive { rich.health } else { 0.0 }));
            let (true, Some(p)) = (rich.alive, place) else { continue };
            for ((zone, radius), owner) in s.zones.iter().zip(&s.snap.zones) {
                if let (Some(z), Some(radius)) = (zone, radius.filter(|r| *r != 0.0)) {
                    if (p.0 - z.0).hypot(p.1 - z.1) <= radius {
                        *in_zone.entry(*id).or_default() += SIGHT;
                        *contest.entry(*id).or_default() += SIGHT * (owner.0 != Some(sh.team)) as u8 as f64;
                    }
                }
            }
        }
    }

    let account = |id: i64| ship(id).map_or(0, |s| s.account);
    let mut out = Vec::new();
    for s in &ships {
        let (i, r, full) = (s.id, s.r, s.full);
        let damage = num(r, col::DAMAGE);
        let shots = sum(r, &col::SHOTS_MAIN);
        let seen = live.get(&i).copied().unwrap_or(0.0);
        // the stream sees four fifths of the damage: scaled to the settled total
        let took = if seen != 0.0 { worth[&i] * damage / seen } else { 0.0 };
        let series = series.entry(i).or_default();
        if let Some(sunk) = death_at.get(&i) {
            series.retain(|p| p.0 < *sunk);
            series.push((*sunk, 0.0));
        }
        series.sort_by(|a, b| a.0.total_cmp(&b.0).then(b.1.total_cmp(&a.1)));
        let sunk_by = |t: f64| death_at.get(&i).is_some_and(|d| *d <= t + 1.0);
        let mut marks = Vec::new();

        // torpedo hits a few seconds apart from one owner are one salvo
        let mut salvo: Vec<(f64, i64, f64)> = Vec::new();
        let mut torpedo_undo = Vec::new();
        let mut hit = eaten.get(&i).cloned().unwrap_or_default();
        hit.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.total_cmp(&b.2)));
        for h in hit.iter().copied().map(Some).chain([None]) {
            if let Some(last) = salvo.last().copied().filter(|last| h.is_none_or(|h| h.1 != last.1 || h.0 - last.0 > 3.0)) {
                let lost: f64 = salvo.iter().map(|g| g.2).sum();
                let sank = death_at.get(&i).is_some_and(|d| (d - last.0).abs() <= 2.0);
                // the blow that sinks has no damage record: what he had left before it goes back
                let left = if sank { series.iter().rev().find(|p| p.0 <= salvo[0].0 && p.1 > 0.0).map_or(0.0, |p| p.1) } else { 0.0 };
                torpedo_undo.push((last.0, Undo::Back(lost.max(left))));
                salvo.clear();
            }
            salvo.extend(h);
        }
        let torp_share = sum(r, &col::TAKEN_TPD) / full;
        if torp_share >= TORP_BAD {
            marks.push(Mark { kind: Kind::Torpedoed, share: torp_share, n: num(r, col::TPD_TAKEN) as usize, undo: torpedo_undo, ..Default::default() });
        }
        // a cruiser or battleship that took a lot of AP at once
        let mut ap_recs = ap_on.get(&i).cloned().unwrap_or_default();
        ap_recs.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.total_cmp(&b.2)));
        let ap = heaviest(&ap_recs, AP_S).filter(|ap| matches!(s.class.as_str(), "Cruiser" | "Battleship") && ap.0 >= AP_BAD * full);
        if let Some((lost, from, to, by)) = &ap {
            let shares = |by: Vec<(i64, f64)>| by.into_iter().map(|(a, d)| (account(a), d / full)).collect();
            marks.push(Mark { kind: Kind::Ap, at: Some(*from), secs: (to - from).max(1.0), share: lost / full, n: by.len(), by: shares(top(by.clone())), sunk: sunk_by(*to), undo: vec![(*to, Undo::Back(*lost))], ..Default::default() });
        }
        let (mut burst, mut worst) = (0.0f64, Vec::new());
        for (t0, t1, drop) in bursts(series, BURST * full, 2) {
            let within = |t: f64| t0 - SIGHT <= t && t <= t1;
            // the blow that sinks a ship has no damage record: what it took is the sinker's
            let blow = death_at.get(&i).zip(sinker.get(&i)).filter(|(td, k)| within(**td) && ship(**k).is_some_and(|k| k.team != s.team));
            let blow = blow.map(|(td, k)| (*k, last_blow(series, hits_on(i).iter().map(|h| (clock(h.0), h.2)), *td))).filter(|b| b.1 > 0.0);
            let by = tally(hits_on(i).iter().filter(|h| within(clock(h.0))).map(|h| (h.1, h.2)).chain(blow));
            burst = burst.max(drop / full);
            worst.push((t0, t1, drop, by));
        }
        for (t0, t1, drop, by) in worst {
            let (n, by) = (by.len(), top(by));
            let one = by.first().is_some_and(|b| b.1 >= ONE_SHIP * (drop / full) * full);
            let sunk = sunk_by(t1);
            let kind = if s.class == "Destroyer" && n >= FOCUS_SHIPS { Kind::Focused } else if one { Kind::OneShip } else if sunk { Kind::SunkInOne } else { Kind::Hurt };
            // the same thing as the AP he took: told once
            if kind == Kind::OneShip && ap.as_ref().is_some_and(|ap| t0 <= ap.2 && ap.1 <= t1) {
                continue;
            }
            // that ship's torpedoes did it, and he is marked for the torpedoes already
            if kind == Kind::OneShip && torp_share >= TORP_BAD && hit.iter().any(|h| Some(h.1) == by.first().map(|b| b.0) && t0 - SIGHT <= h.0 && h.0 <= t1) {
                continue;
            }
            // the most of that second: same-second samples sort health-first and live samples at/after death are dropped
            let had = series.iter().filter(|p| p.0 == t0).map(|p| p.1).reduce(f64::max).unwrap_or(full);
            let by = by.into_iter().take(if kind == Kind::OneShip { 1 } else { 3 }).map(|(a, d)| (account(a), d / full)).collect();
            marks.push(Mark { kind, at: Some(t0), secs: t1 - t0, share: drop / full, n, by, sunk, undo: vec![(t1, Undo::Had(had))], ..Default::default() });
        }
        let (alive, life) = (r[col::ALIVE].as_bool().unwrap_or(num(r, col::ALIVE) != 0.0), num(r, col::LIFE));
        if !alive && life < EARLY * length {
            marks.push(Mark { kind: Kind::Early, at: Some(life), sunk: true, dealt: took, ..Default::default() });
        }
        marks.sort_by_key(|m| !m.kind.mistake());
        out.push(Row {
            account: s.account,
            vehicle: i,
            own: s.team == mine,
            ship: s.ship,
            class: s.class.clone(),
            full,
            alive,
            life,
            damage,
            took,
            converted: if seen != 0.0 { focus.get(&i).copied().unwrap_or(0.0) / seen } else { 0.0 },
            shots,
            hit_rate: if shots != 0.0 { sum(r, &col::HITS_MAIN) / shots } else { 0.0 },
            seen_shots: seen_shots.get(&i).copied().unwrap_or(0),
            seen_hits: seen_hits.get(&i).copied().unwrap_or(0),
            seen_damage: seen,
            torps_eaten: num(r, col::TPD_TAKEN),
            torp_share,
            torps_seen: eaten.get(&i).map_or(0, Vec::len),
            burst,
            burst_any: bursts(series, 0.0, 1).first().map_or(0.0, |b| b.2 / full),
            in_zone: in_zone.get(&i).copied().unwrap_or(0.0),
            contest: contest.get(&i).copied().unwrap_or(0.0),
            marks,
        });
    }
    let _ = col::TAKEN;
    let mut ammo: Vec<(i64, u8)> = kind_of.iter().map(|((_, ammo), kind)| (*ammo, *kind)).collect();
    ammo.sort();
    Some(Review { length, my_team: mine, offset, rows: out, torpedoes, ammo })
}

/// Owner -> his shells that hit as (replay clock, kind: 1 AP, 2 SAP, 3 HE, 0 not known) in time order, `kind` being what
/// an (owner, ammunition) is.
fn shells_hit(deeds: &Deeds, kind: &dyn Fn(i64, i64) -> u8) -> HashMap<i64, Vec<(f64, u8)>> {
    let mut shells: HashMap<i64, Vec<(f64, u8)>> = HashMap::new();
    let mut in_time: Vec<&(f64, i64, i64)> = deeds.shell_hits.iter().collect();
    in_time.sort_by(|a, b| a.0.total_cmp(&b.0));
    for (t, o, ammo) in in_time {
        shells.entry(*o).or_default().push((*t, kind(*o, *ammo)));
    }
    shells
}

/// Whether a damage record at `t` is armour-piercing shells: most of the attacker's hits `hs` (`shells_hit`) within
/// `AP_NEAR_S` of it are; among equals, the kind that came first.
fn mostly_ap(hs: &[(f64, u8)], t: f64) -> bool {
    let from = hs.partition_point(|h| h.0 < t - AP_NEAR_S);
    let (mut count, mut order) = ([0usize; 4], Vec::new());
    for (_, k) in hs[from..].iter().take(60).filter(|h| h.0 <= t + AP_NEAR_S) {
        if count[*k as usize] == 0 {
            order.push(*k);
        }
        count[*k as usize] += 1;
    }
    order.iter().fold(None::<u8>, |best, k| if best.is_none_or(|b| count[*k as usize] > count[b as usize]) { Some(*k) } else { best }) == Some(1)
}

/// (Owner, ammunition) -> salvos with the main guns, with the secondaries, shells, in the order they first fired; and
/// vehicle -> main-gun shells the stream saw him fire, and how many of them hit. The two gun calls reach this client
/// only for ships near it, so an ammunition is the secondaries' when more of its salvos come with the secondaries' call
/// than with the main guns'.
#[allow(clippy::type_complexity)]
fn main_guns(deeds: &Deeds) -> (Vec<((i64, i64), [usize; 3])>, HashMap<i64, usize>, HashMap<i64, usize>) {
    let near_call = |calls: Option<&Vec<f64>>, t: f64| calls.is_some_and(|c| c.get(c.partition_point(|x| *x < t - MAIN_GUN_S)).is_some_and(|x| *x <= t + MAIN_GUN_S));
    let mut by_ammo: Vec<((i64, i64), [usize; 3])> = Vec::new();
    for (t, o, ammo, n) in &deeds.salvos {
        let e = match by_ammo.iter().position(|e| e.0 == (*o, *ammo)) {
            Some(i) => &mut by_ammo[i].1,
            None => {
                by_ammo.push(((*o, *ammo), [0; 3]));
                &mut by_ammo.last_mut().unwrap().1
            }
        };
        e[0] += near_call(deeds.main.get(o), *t) as usize;
        e[1] += near_call(deeds.secondary.get(o), *t) as usize;
        e[2] += n;
    }
    let mut hits: HashMap<(i64, i64), usize> = HashMap::new();
    for (_, o, ammo) in &deeds.shell_hits {
        *hits.entry((*o, *ammo)).or_default() += 1;
    }
    let (mut seen_shots, mut seen_hits): (HashMap<i64, usize>, HashMap<i64, usize>) = Default::default();
    for (key, [main, secondary, shells]) in &by_ammo {
        if main >= secondary {
            *seen_shots.entry(key.0).or_default() += shells;
            *seen_hits.entry(key.0).or_default() += hits.get(key).copied().unwrap_or(0);
        }
    }
    (by_ammo, seen_shots, seen_hits)
}

/// The ship a torpedo of `owner`'s that ended at `t` hit, `near` being how far each ship was from it: (the nearest enemy
/// of his that has a damage record from him in the same second; the ship he sank in that second, the blow that sinks a
/// ship having no damage record).
fn torpedo_victim(deeds: &Deeds, team: &dyn Fn(i64) -> Option<i64>, t: f64, owner: i64, near: &[(f64, i64)]) -> (Option<i64>, Option<i64>) {
    let enemy = |i: i64| team(i).zip(team(owner)).is_some_and(|(a, b)| a != b);
    let recorded = |i: i64| deeds.damage.iter().any(|(td, v, a, _)| *v == i && *a == owner && (td - t).abs() <= 1.0);
    let hit = near.iter().filter(|(d, i)| *d <= TORP_NEAR && enemy(*i) && recorded(*i)).fold(None::<(f64, i64)>, |best, h| if best.is_none_or(|b| (h.0, h.1) < b) { Some(*h) } else { best });
    let sunk = deeds.deaths.iter().find(|(td, _, k)| *k == owner && (td - t).abs() <= 1.5).map(|d| d.1);
    (hit.map(|h| h.1), sunk)
}

/// roster entry: (seconds ago, entry) of the torpedoes that hit a ship in the last minute of the replay clock, the one
/// they sank too; the main-gun shells seen of everyone with how many of them hit; and the damage of that minute from
/// the other side as (seconds ago, who took it, who dealt it, how much, whether armour-piercing shells by the
/// ammunition `usual` knows), the blow that sank a ship among it as its sinker's (`last_blow`); and everyone's health
/// in that minute while in sight (`seen`) as (seconds ago, entry, health), none left from the second he sank.
#[allow(clippy::type_complexity)]
pub fn lately(players: &[Player], deeds: &Deeds, seen: &[(f64, i64, f64)], clock: f64, usual: &Usual) -> (Vec<(f64, u32)>, Vec<(f64, f64)>, Vec<(f64, u32, u32, f64, bool)>, Vec<(f64, u32, f64)>) {
    let seat = |vehicle: i64| players.iter().position(|p| p.vehicle == Some(vehicle));
    let team = |vehicle: i64| players[seat(vehicle)?].team;
    let torps = deeds.torpedo_hits.iter().filter(|h| h.0 >= clock - 60.0).filter_map(|(t, o, near)| {
        let (hit, sunk) = torpedo_victim(deeds, &team, *t, *o, near);
        Some((clock - t, seat(hit.or(sunk)?)? as u32))
    });
    let (_, shells, hits) = main_guns(deeds);
    let of = |m: &HashMap<i64, usize>, p: &Player| p.vehicle.and_then(|v| m.get(&v)).copied().unwrap_or(0) as f64;
    let by = shells_hit(deeds, &|_, ammo| usual.ammo.get(&ammo).copied().unwrap_or(0));
    let taken = deeds.damage.iter().filter(|d| d.0 >= clock - 60.0).filter_map(|(t, v, a, d)| {
        let (to, from) = (seat(*v)?, seat(*a)?);
        (players[to].team != players[from].team).then(|| (clock - t, to as u32, from as u32, *d, by.get(a).is_some_and(|hs| mostly_ap(hs, *t))))
    });
    let sunk = deeds.deaths.iter().filter(|d| d.0 >= clock - 60.0);
    let blows = sunk.clone().filter_map(|(t, v, k)| {
        let (to, from) = (seat(*v)?, seat(*k)?);
        let his: Vec<(f64, f64)> = seen.iter().filter(|s| s.1 == *v).map(|s| (s.0, s.2)).collect();
        let hits = deeds.damage.iter().filter(|d| d.1 == *v && team(d.2).is_some_and(|by| Some(by) != players[to].team)).map(|d| (d.0, d.3));
        let blow = last_blow(&his, hits, *t);
        (players[to].team != players[from].team && blow > 0.0).then_some((clock - t, to as u32, from as u32, blow, false))
    });
    let health = seen.iter().filter(|s| s.0 >= clock - 60.0).filter_map(|(t, v, h)| Some((clock - t, seat(*v)? as u32, *h)));
    let health = health.chain(sunk.filter_map(|(t, v, _)| Some((clock - t, seat(*v)? as u32, 0.0))));
    (torps.collect(), players.iter().map(|p| (of(&shells, p), of(&hits, p))).collect(), taken.chain(blows).collect(), health.collect())
}

/// (replay clock, vehicle, health) of every ship at every sample it is in this client's sight, a sunk one's as 0: what
/// the review's drops of health are read from, and the live alerts' (`lately`).
pub fn seen(sights: &[Sight]) -> Vec<(f64, i64, f64)> {
    let health = |s: &Sight, id: &i64| s.snap.rich_ships.get(id).map(|r| if r.alive { r.health } else { 0.0 });
    sights.iter().flat_map(|s| s.ships.iter().filter(|(_, at)| at.1).filter_map(move |(id, _)| Some((s.clock, *id, health(s, id)?)))).collect()
}

/// What a ship usually does in the clan battles kept here: [main-gun shells a second, damage a second, share of the
/// shells that hit] by ship type and by class, the medians over everyone who lived at all; a ship or a class with fewer
/// than `FIRED_MIN` rows has none. And what kind each ammunition is (1 AP, 2 SAP, 3 HE): what most of the ships that
/// fired it in those battles had it recognised as (29 battles of 2026-12: 5 of 65 ammunitions were taken for two kinds,
/// by one ship against many), an even vote being none.
#[derive(Debug, Clone, Default)]
pub struct Usual {
    ships: HashMap<i64, [f64; 3]>,
    classes: HashMap<String, [f64; 3]>,
    ammo: HashMap<i64, u8>,
}

impl Usual {
    pub fn of(all: &[&Review]) -> Self {
        let median = |mut v: Vec<f64>| {
            v.sort_by(f64::total_cmp);
            (v[(v.len() - 1) / 2] + v[v.len() / 2]) / 2.0
        };
        let rows = || all.iter().flat_map(|b| &b.rows).filter(|r| r.life != 0.0);
        let of = |rows: Vec<&Row>| (rows.len() >= FIRED_MIN).then(|| [median(rows.iter().map(|r| r.shots / r.life).collect()), median(rows.iter().map(|r| r.damage / r.life).collect()), median(rows.iter().map(|r| r.hit_rate).collect())]);
        let ships: HashSet<i64> = rows().map(|r| r.ship).collect();
        let classes: HashSet<&str> = rows().map(|r| r.class.as_str()).collect();
        let mut votes: HashMap<i64, [usize; 4]> = HashMap::new();
        for (ammo, kind) in all.iter().flat_map(|b| &b.ammo) {
            votes.entry(*ammo).or_default()[(*kind).min(3) as usize] += 1;
        }
        let most = |v: [usize; 4]| (1..4u8).find(|k| (1..4u8).all(|o| o == *k || v[*k as usize] > v[o as usize]));
        Self {
            ammo: votes.into_iter().filter_map(|(ammo, v)| Some((ammo, most(v)?))).collect(),
            ships: ships.into_iter().filter_map(|s| Some((s, of(rows().filter(|r| r.ship == s).collect())?))).collect(),
            classes: classes.into_iter().filter_map(|c| Some((c.to_owned(), of(rows().filter(|r| r.class == c).collect())?))).collect(),
        }
    }

    /// (The three, whether of his ship and not of its class).
    pub fn get(&self, ship: i64, class: &str) -> Option<([f64; 3], bool)> {
        self.ships.get(&ship).map(|u| (*u, true)).or(self.classes.get(class).map(|u| (*u, false)))
    }
}

/// everyone read alike, asked at the sample after the mark with the health it took given back. `ship` = a ship type's
/// (class, tier). False without the model: the marks stay without a cost.
pub fn costs(review: &mut Review, dec: &Decoder, sights: &[Sight], ship: &dyn Fn(i64) -> (String, u8)) -> bool {
    let Ok(mut model) = LiveModel::new() else { return false };
    let me = dec.me().map(|p| p.id);
    // as `win::alike` has a clan battle's players: nothing of anyone but his ship
    let token = |p: &Player| {
        let (cls, tier) = p.ship.map(ship).unwrap_or_default();
        let vals = ["band_wr", "solo_wr", "div_wr", "ship_str", "ship_std"].into_iter().map(|k| (k.to_string(), None)).collect();
        Token { ally: (p.team == Some(review.my_team)) as u8 as f64, me: (Some(p.id) == me) as u8 as f64, tier: tier as f64, cls, hidden: 1.0, vals, ..Default::default() }
    };
    model.alike(Usual::default());
    if model.players(&dec.players().iter().map(|p| (p.account, token(p))).collect(), &HashMap::new(), &HashMap::new()).is_err() {
        return false;
    }
    let offset = review.offset;
    let mut ask = |vehicle: i64, sec: f64, undo: Undo| {
        let n = dec.players().iter().position(|p| p.vehicle == Some(vehicle))?;
        // the first sample at or after it; the last one for what came after that
        let s = sights.iter().find(|s| s.clock - offset >= sec).or(sights.last())?;
        let record = dec.record("", std::slice::from_ref(&s.snap)).ok()?;
        let had = (*record.snaps.first()?.4.get(n)?).max(0) as f64;
        let hp = match undo {
            Undo::Back(more) => had + more,
            Undo::Had(hp) => hp,
        };
        model.undo(review.my_team, s.clock - offset, &record, &[(n as u32, hp.round() as i64)])?.pop()
    };
    for row in &mut review.rows {
        for mark in &mut row.marks {
            let asked: Option<Vec<f64>> = mark.undo.iter().map(|(sec, undo)| ask(row.vehicle, *sec, *undo)).collect();
            mark.cost = asked.filter(|a| !a.is_empty()).map(|a| a.iter().sum());
        }
        // the mistakes first, each kind the costliest first
        row.marks.sort_by(|a, b| (!a.kind.mistake()).cmp(&!b.kind.mistake()).then(a.cost.unwrap_or(0.0).total_cmp(&b.cost.unwrap_or(0.0))));
    }
    true
}

/// A battle's review from its replay (`stream` of `arena`, with its `results`): the marks with what they cost. `ship` as
/// `costs` has it. None for a client without definitions in `defs`, or where `review` gives none.
pub fn told(defs: &std::path::Path, arena: &Value, stream: &[u8], results: &Value, ship: &dyn Fn(i64) -> (String, u8)) -> Option<Review> {
    let defs = crate::live::Defs::load(defs, arena["clientVersionFromXml"].as_str()?).ok()?;
    let mut dec = Decoder::new(defs);
    dec.track_deeds = true;
    let mut f = crate::live::Follower::new(dec);
    f.feed(stream);
    let mut out = review(f.decoder.players(), &f.decoder.deeds, &f.sights, results, &|id| ship(id).0)?;
    costs(&mut out, &f.decoder, &f.sights, ship);
    Some(out)
}

/// Main-gun shells and seconds afloat that "fired without result" takes, and the least of a ship (or class) to have a median.
const FIRED_SHOTS: f64 = 30.0;
const FIRED_MIN: usize = 5;
/// His shells a second at least this share of the median's, his damage a second at most this share of it.
const FIRED_PACE: f64 = 0.5;
const FIRED_DAMAGE: f64 = 0.4;

/// dealt a fraction of its damage, by the medians over `all` (the clan battles kept here, this one among them) of the
/// same ship, or of the class where the ship has fewer than `FIRED_MIN` rows.
pub fn fired(battle: &mut Review, all: &[&Review]) {
    let usual = Usual::of(all);
    let length = battle.length;
    for r in &mut battle.rows {
        r.marks.retain(|m| m.kind != Kind::Fired);
        let Some(([pace, per_s, _], own_ship)) = usual.get(r.ship, &r.class) else { continue };
        if per_s != 0.0 && r.shots >= FIRED_SHOTS && r.life >= EARLY * length && r.shots / r.life >= FIRED_PACE * pace && r.damage / r.life <= FIRED_DAMAGE * per_s {
            r.marks.push(Mark { kind: Kind::Fired, share: r.damage / r.life / per_s, n: r.shots as usize, dealt: r.damage, hit: r.hit_rate, own_ship, ..Default::default() });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn who_fired_as_his_ship_does_for_a_fraction_of_its_damage() {
        let row = |account: i64, ship: i64, shots: f64, damage: f64| Row { account, ship, class: "Cruiser".into(), life: 600.0, shots, damage, hit_rate: 0.25, ..Default::default() };
        // four of the ship dealt 60,000 with 200 shells; one fired as much for a third of it, one hardly fired; and
        // the only one of another ship is measured by the class
        let rows = (1..=4).map(|a| row(a, 7, 200.0, 60_000.0)).chain([row(5, 7, 200.0, 20_000.0), row(6, 7, 20.0, 1_000.0), row(7, 8, 200.0, 20_000.0)]).collect();
        let mut one = Review { length: 900.0, my_team: 0, offset: 0.0, rows, torpedoes: [0; 3], ammo: Vec::new() };
        let all = one.clone();
        for _ in 0..2 {
            fired(&mut one, &[&all]);
        }
        let marks: Vec<Vec<Mark>> = one.rows.iter().map(|r| r.marks.clone()).collect();
        let mark = |own_ship| Mark { kind: Kind::Fired, share: 20_000.0 / 600.0 / (60_000.0 / 600.0), n: 200, dealt: 20_000.0, hit: 0.25, own_ship, ..Default::default() };
        assert!(marks[..4].iter().chain([&marks[5]]).all(Vec::is_empty));
        assert_eq!((&marks[4], &marks[6]), (&vec![mark(true)], &vec![mark(false)]));
        // a class with fewer than five has no median
        let few = Review { rows: all.rows[3..].to_vec(), ..all.clone() };
        let mut alone = few.clone();
        fired(&mut alone, &[&few]);
        assert!(alone.rows.iter().all(|r| r.marks.is_empty()));
        // what the live alerts measure by: the ship's medians, or its class's
        let usual = Usual::of(&[&all]);
        assert_eq!([usual.get(7, "Cruiser"), usual.get(9, "Cruiser"), usual.get(9, "Destroyer")], [Some(([200.0 / 600.0, 100.0, 0.25], true)), Some(([200.0 / 600.0, 100.0, 0.25], false)), None]);
    }

    #[test]
    fn what_the_live_alerts_read_of_the_stream() {
        let player = |vehicle: i64, team: i64| Player { id: vehicle, team: Some(team), vehicle: Some(vehicle), ..Default::default() };
        let players = [player(10, 0), player(11, 0), player(20, 1)];
        // 20's torpedo ended at 100 beside both ships of the other side: the nearer has no damage record from him then,
        // so it hit the other. One at 30 is over a minute old, one at 110 ended far from everyone. 11 fired eight shells
        let mut deeds = Deeds::default();
        deeds.torpedo_hits = vec![(30.0, 20, vec![(1.0, 10)]), (100.0, 20, vec![(2.0, 10), (5.0, 11)]), (110.0, 20, vec![(40.0, 11)])];
        deeds.damage = vec![(30.0, 10, 20, 9000.0), (100.5, 11, 20, 8000.0), (110.0, 11, 20, 500.0)];
        deeds.salvos = vec![(50.0, 11, 3, 8)];
        // the damage of the last minute, from the other side; nobody's ammunition is known
        let taken = |ap: [bool; 2]| vec![(19.5, 1, 2, 8000.0, ap[0]), (10.0, 1, 2, 500.0, ap[1])];
        assert_eq!(lately(&players, &deeds, &[], 120.0, &Usual::default()), (vec![(20.0, 1)], vec![(0.0, 0.0), (8.0, 0.0), (0.0, 0.0)], taken([false; 2]), Vec::new()));
        // 20's shells of ammunition 7 hit beside the first record and those of 8 beside the second; two ships of the
        // battles kept had 7 recognised as AP and one as HE, 8 one each: the first record is AP, the second not known
        deeds.shell_hits = vec![(100.0, 20, 7), (101.0, 20, 7), (110.5, 20, 8)];
        let kept = Review { length: 900.0, my_team: 0, offset: 0.0, rows: Vec::new(), torpedoes: [0; 3], ammo: vec![(7, 1), (7, 1), (7, 3), (8, 1), (8, 3)] };
        assert_eq!(lately(&players, &deeds, &[], 120.0, &Usual::of(&[&kept])).2, taken([true, false]));
        // 11 was seen with 9,000 at 95 and at 105 (a sample of over a minute ago is not handed on), took 500 at 110 and
        // was sunk by 20 at 112: the blow took the 8,500 left and is 20's; from then on he has no health
        deeds.deaths = vec![(112.0, 11, 20)];
        let seen = [(40.0, 11, 9500.0), (95.0, 11, 9000.0), (105.0, 11, 9000.0), (105.0, 10, 30_000.0)];
        let (_, _, taken, health) = lately(&players, &deeds, &seen, 120.0, &Usual::default());
        assert_eq!(taken.last(), Some(&(8.0, 1, 2, 8500.0, false)));
        assert_eq!(health, [(25.0, 1, 9000.0), (15.0, 1, 9000.0), (15.0, 0, 30_000.0), (8.0, 1, 0.0)]);
    }

    #[test]
    fn the_deepest_drops_and_the_heaviest_window() {
        // one drop of 40% in 10 s, found once and not twice
        let s = [(0.0, 100.0), (5.0, 100.0), (10.0, 80.0), (15.0, 60.0), (20.0, 60.0), (60.0, 55.0)];
        assert_eq!(bursts(&s, 35.0, 2), [(5.0, 15.0, 40.0)]);
        // the same drop across a hole in sight is not a burst; neither is a slow one
        assert!(bursts(&[(0.0, 100.0), (5.0, 100.0), (25.0, 60.0)], 35.0, 2).is_empty());
        let slow: Vec<(f64, f64)> = (0..20).map(|k| (k as f64 * 5.0, 100.0 - k as f64 * 5.0)).collect();
        assert!(bursts(&slow, 35.0, 2).is_empty());
        // the most within 30 s: the last two, by who dealt them
        let got = heaviest(&[(0.0, 1, 10.0), (20.0, 1, 30.0), (40.0, 2, 40.0)], 30.0).unwrap();
        assert_eq!(got, (70.0, 20.0, 40.0, vec![(1, 30.0), (2, 40.0)]));
    }

    #[test]
    fn bursts_handles_same_second_samples_without_recursing() {
        assert_eq!(bursts(&[(95.0, 100.0), (100.0, 60.0), (100.0, 0.0)], 45.0, 2), [(95.0, 100.0, 100.0)]);
        assert!(bursts(&[(100.0, 0.0), (100.0, 0.0)], 0.0, 1).is_empty());
    }

    #[test]
    fn torpedo_salvo_undo_and_main_gun_ammo_matching() {
        use crate::live::decoder::RawSnap;
        use radar_model_sys::RichShip;
        use serde_json::json;

        let mut r0 = vec![json!(0); col::WIDTH];
        r0[col::TEAM] = json!(0);
        r0[col::FULL] = json!(50_000);
        r0[col::ALIVE] = json!(0);
        r0[col::LIFE] = json!(100.0);
        r0[col::TPD_TAKEN] = json!(2);
        r0[col::TAKEN_TPD[0]] = json!(25_000);
        r0[col::SHOTS_MAIN[0]] = json!(40); // AP
        r0[col::SHOTS_MAIN[2]] = json!(35); // HE

        let mut r1 = vec![json!(0); col::WIDTH];
        r1[col::TEAM] = json!(1);
        r1[col::FULL] = json!(50_000);
        r1[col::ALIVE] = json!(1);
        r1[col::LIFE] = json!(300.0);
        r1[col::HITS_TPD] = json!(2);
        r1[col::DAMAGE_TPD[0]] = json!(25_000);

        let results = json!({
            "accountDBID": 100,
            "commonList": [0, 0, 0, 1, 0, 0, 0, 0, 300.0],
            "playersPublicInfo": {
                "100": r0,
                "200": r1,
            },
        });
        let players = [
            Player { id: 10, account: Some(100), team: Some(0), ship: Some(1), max_hp: Some(50_000), vehicle: Some(10), ..Default::default() },
            Player { id: 20, account: Some(200), team: Some(1), ship: Some(2), max_hp: Some(50_000), vehicle: Some(20), ..Default::default() },
        ];
        let mut deeds = Deeds::default();
        // Two-torpedo lethal salvo: first torpedo deals 12,000, second sinks ship (had 25,000 left before salvo).
        deeds.damage = vec![(100.0, 10, 20, 12_000.0)];
        deeds.deaths = vec![(101.0, 10, 20)];
        deeds.torpedo_hits = vec![(100.0, 20, vec![(1.0, 10)]), (101.0, 20, vec![(1.0, 10)])];
        // Ammo 901 is secondary (more secondary calls than main) with count 40;
        // Ammo 902 is main-gun AP (38 shots, close to both AP=40 and HE=35);
        // Ammo 903 is main-gun HE (34 shots).
        deeds.main.insert(10, vec![10.0, 20.0]);
        deeds.secondary.insert(10, vec![30.0, 31.0]);
        deeds.salvos = vec![
            (30.0, 10, 901, 20),
            (31.0, 10, 901, 20),
            (10.0, 10, 902, 38),
            (20.0, 10, 903, 34),
        ];

        let snap = RawSnap {
            stage: Some(0),
            left: Some(205),
            duration: Some(300),
            score: Vec::new(),
            win: None,
            lose: None,
            hold: Vec::new(),
            kill: Default::default(),
            zones: Vec::new(),
            ships: HashMap::new(),
            rich_ships: HashMap::from([(10, RichShip { alive: true, health: 25_000.0, regen_limit: 0.0, regen_used: 0.0, burning: 0, speed: 0.0, max_speed: 0.0, pos: None })]),
            dead: 0,
            dealt: HashMap::new(),
            fires: HashMap::new(),
            credit: HashMap::new(),
            lost: HashMap::new(),
            picks: None,
        };
        let sights = [Sight {
            clock: 95.0,
            snap,
            ships: HashMap::from([(10, (None, true))]),
            zones: Vec::new(),
        }];
        let out = review(&players, &deeds, &sights, &results, &|_| "Cruiser".to_string()).unwrap();
        let row0 = out.rows.iter().find(|r| r.account == 100).unwrap();
        let torp = row0.marks.iter().find(|m| m.kind == Kind::Torpedoed).unwrap();
        assert_eq!(torp.undo, vec![(101.0, Undo::Back(25_000.0))]);
        assert_eq!(out.ammo, vec![(902, 1), (903, 3)]);
    }
}
