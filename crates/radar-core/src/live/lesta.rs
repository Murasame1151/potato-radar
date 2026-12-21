//! header, cipher and packet framing, but no `vehicles` in the arena block, the results in the second header block
//! instead of the stream, the roster in a packet of its own, and the packet types above 24 moved.
use super::pickle::{self, Obj};
use serde_json::{json, Value};

/// The roster packet (Lesta's 29) once `adapt` has renumbered it: a number no WG client uses.
pub const ROSTER: u32 = 0x1_001d;

const ACCOUNT: i64 = 0;
const ID: i64 = 15;
const NAME: i64 = 31;
const SHIP: i64 = 40;
const TEAM: i64 = 42;

/// A Lesta client: its versions go by year (26.12), WG's are at 15.
pub fn is(arena: &Value) -> bool {
    is_client(arena["clientVersionFromXml"].as_str().unwrap_or_default())
}

/// `is` for the client version alone ("26,12,0,8873943").
pub fn is_client(version: &str) -> bool {
    major(version).is_some_and(|m| m >= 20)
}

fn major(version: &str) -> Option<u32> {
    version.split([',', '.', '_']).next()?.trim().parse().ok()
}

/// WG's number for a packet type of Lesta's 26.12 (33 replays, every packet read): 0 to 24 are the same; nested
/// properties and the player's own position moved up; the rest the decoder does not read, and is moved out of its way.
pub fn renumber(kind: u32) -> u32 {
    match kind {
        0..=24 => kind,
        29 => ROSTER,
        36 => 0x23,
        46 => 0x2c,
        _ => 0x1_0000 | kind,
    }
}

/// Renumbers the packets, adds the arena's `vehicles` from the roster packet and the results (`header_results`, the
/// second header block) as the packet WG ends a replay with.
/// Works on the start of a growing temp.korablireplay too: no results then, and the roster once the game has written it.
pub fn adapt(arena: &mut Value, stream: &mut Vec<u8>, header_results: Option<&[u8]>) {
    renumber_all(stream);
    let (mut pos, mut roster, mut clock) = (0, None, 0f32);
    while let Some(p) = super::replay::next_packet(stream, &mut pos) {
        clock = clock.max(p.time);
        if p.kind == ROSTER && roster.is_none() {
            roster = players(p.data);
        }
    }
    if let Some(players) = roster.filter(|_| arena.get("vehicles").is_none()) {
        arena["vehicles"] = vehicles(&players, arena["playerName"].as_str().unwrap_or_default());
    }
    if let Some(results) = header_results.filter(|r| r.starts_with(b"{\"")) {
        let data = [&(results.len() as u32).to_le_bytes()[..], results].concat();
        stream.extend_from_slice(&(data.len() as u32).to_le_bytes());
        stream.extend_from_slice(&0x22u32.to_le_bytes());
        stream.extend_from_slice(&clock.to_le_bytes());
        stream.extend_from_slice(&data);
    }
}

/// WG's numbers (`renumber`) on every complete packet of `stream`, a finished replay's or as much of a growing one as there is.
pub fn renumber_all(stream: &mut [u8]) {
    let mut pos = 0;
    let total = stream.len();
    while let Some(chunk) = stream.get_mut(pos..).filter(|s| s.len() >= 12) {
        let size = u32::from_le_bytes(chunk[..4].try_into().unwrap()) as usize;
        let Some(end) = pos.checked_add(12).and_then(|p| p.checked_add(size)) else { break };
        if end > total {
            break;
        }
        let kind = renumber(u32::from_le_bytes(chunk[4..8].try_into().unwrap()));
        chunk[4..8].copy_from_slice(&kind.to_le_bytes());
        pos = end;
    }
}

/// The players block of the roster packet (u32, u32, u8, then length-prefixed blocks: something else, the players, the
/// bots, the observers): each player a list of (key, value).
fn players(data: &[u8]) -> Option<Vec<Vec<(i64, Obj)>>> {
    let mut c = data.get(9..)?;
    let mut block = || {
        let n = u32::from_le_bytes(c.get(..4)?.try_into().ok()?) as usize;
        let b = c.get(4..4 + n)?;
        c = &c[4 + n..];
        Some(b)
    };
    block()?;
    let Obj::Seq(list) = pickle::blob(block()?).ok()? else { return None };
    let pair = |kv: Obj| match kv {
        Obj::Seq(kv) => match &kv[..] {
            [Obj::Int(k), v] => Some((*k, v.clone())),
            _ => None,
        },
        _ => None,
    };
    let pairs = |p: Obj| match p {
        Obj::Seq(kv) => kv.into_iter().filter_map(pair).collect(),
        _ => Vec::new(),
    };
    Some(list.into_iter().map(pairs).collect())
}

/// `vehicles` as tempArenaInfo.json has them: roster entity id (falling back to account id in minimal fixtures), name,
/// relation (0 the player, 1 his team, 2 the other) and ship.
fn vehicles(players: &[Vec<(i64, Obj)>], me: &str) -> Value {
    let get = |p: &[(i64, Obj)], k: i64| p.iter().find(|(key, _)| *key == k).map(|(_, v)| v.clone());
    let name = |p: &[(i64, Obj)]| match get(p, NAME) {
        Some(Obj::Bytes(b)) => String::from_utf8_lossy(&b).into_owned(),
        _ => String::new(),
    };
    let int = |p: &[(i64, Obj)], k: i64| if let Some(Obj::Int(v)) = get(p, k) { Some(v) } else { None };
    let my_team = players.iter().find(|p| name(p) == me).and_then(|p| int(p, TEAM));
    let rows = players.iter().filter_map(|p| {
        let relation = if name(p) == me { 0 } else if int(p, TEAM) == my_team { 1 } else { 2 };
        Some(json!({ "id": int(p, ID).or_else(|| int(p, ACCOUNT))?, "name": name(p), "relation": relation, "shipId": int(p, SHIP)? }))
    });
    Value::Array(rows.collect())
}

/// The key under which `add_sighted` leaves its finding in a results packet: account -> damage.
pub const SIGHTED: &str = "radarSighted";

/// Share of his time afloat an enemy must have been in this client's sight for the damage the client saw him deal to be
/// taken as all of it (2026-12-18, 86 WG random battles against their results: from half up 92–97 % of enemies are within
/// ±10 %, under a fifth 49 %). Not allies: always in sight, yet only 45 % within ±10 %, for what they hit is often not.
pub const SIGHTED_SHARE: f64 = 0.5;

/// Seconds of his time afloat the stream may miss and an enemy still be taken: the battle's start and end are not
/// sampled to the second.
const COVER_SLACK: f64 = 10.0;

/// Largest replay time (`tick`) considered valid (two hours of replay time): anything larger (or non-finite) is skipped
/// so `t.floor() + 1.0` cannot collapse back to `t` and a crafted stream cannot sample unboundedly.
const MAX_TICK: f64 = 7_200.0;

/// Maximum number of distinct sampled battle seconds kept by `watch`, matching the two-hour `MAX_TICK` bound.
const MAX_SAMPLES: usize = 7_200;

/// Upper bound on one ship's total battle damage (`total_damage`); anything larger or non-finite is rejected.
const MAX_DAMAGE: f64 = 10_000_000.0;

/// Whether the second of replay time `t` is one to sample (at most once a second, `next` moved past it); a gap, as a
/// reconnect leaves, is not filled in, and a non-finite time or one above `MAX_TICK` (7,200 s) is skipped with
/// `next` left untouched.
fn tick(next: &mut f64, t: f32) -> bool {
    let t = f64::from(t);
    (t.is_finite() && t <= MAX_TICK && t >= *next).then(|| *next = t.floor() + 1.0).is_some()
}

/// An enemy afloat `afloat` seconds is taken when the stream covered that much of his time afloat and he was in sight
/// `SIGHTED_SHARE` of it.
fn taken(seen: f64, afloat: f64, covered: f64) -> bool {
    afloat > 0.0 && covered + COVER_SLACK >= afloat && seen >= SIGHTED_SHARE * afloat
}

/// Total damage from finite, non-negative `records` plus `credit`, in `0..=MAX_DAMAGE`.
fn total_damage(records: impl IntoIterator<Item = f64>, credit: i64) -> Option<i64> {
    if credit < 0 {
        return None;
    }
    let mut sum = 0.0f64;
    for r in records {
        if !r.is_finite() || r < 0.0 {
            return None;
        }
        sum += r;
    }
    let total = sum + credit as f64;
    (total.is_finite() && (0.0..=MAX_DAMAGE).contains(&total)).then(|| total.round() as i64)
}

/// Records `in_sight` at battle second `sec` into `samples`, refusing new distinct seconds once `MAX_SAMPLES` is reached.
fn record_sample(
    samples: &mut std::collections::HashMap<i64, std::collections::HashSet<i64>>,
    sec: i64,
    in_sight: impl IntoIterator<Item = i64>,
) {
    if let Some(set) = samples.get_mut(&sec) {
        set.extend(in_sight);
    } else if samples.len() < MAX_SAMPLES {
        samples.insert(sec, in_sight.into_iter().collect());
    }
}

/// Records one ticked battle second into `samples`, filling a single jitter-skipped second (`dt <= 2 s`, `sec == prev + 2`)
/// without ever exceeding `MAX_SAMPLES` distinct seconds.
fn push_sample(
    samples: &mut std::collections::HashMap<i64, std::collections::HashSet<i64>>,
    prev: &mut Option<(f64, i64)>,
    t: f64,
    sec: i64,
    in_sight: Vec<i64>,
) {
    if let Some((pt, ps)) = *prev {
        if (0.0..=2.0).contains(&(t - pt)) && sec.checked_sub(ps) == Some(2) {
            if let Some(mid) = ps.checked_add(1) {
                record_sample(samples, mid, in_sight.iter().copied());
            }
        }
    }
    record_sample(samples, sec, in_sight);
    *prev = Some((t, sec));
}

/// The stream decoded: for each distinct battle second (`duration - left` while stage 0) sampled by `tick`, up to
/// `MAX_SAMPLES` distinct seconds, the accounts that were in this client's sight. A single battle second skipped by
/// clock-phase jitter between consecutive 1 s ticks (`dt <= 2 s`, `sec == prev + 2`) is filled with that tick's sight;
/// longer gaps are never filled.
fn watch(d: &mut super::Decoder, stream: &[u8]) -> std::collections::HashMap<i64, std::collections::HashSet<i64>> {
    let (mut pos, mut next, mut prev) = (0, 0.0f64, None::<(f64, i64)>);
    let mut samples = std::collections::HashMap::<i64, std::collections::HashSet<i64>>::new();
    while let Some(p) = super::replay::next_packet(stream, &mut pos) {
        let _ = d.packet(p.kind, p.data);
        if tick(&mut next, p.time) {
            if let Some(sec) = d.running_second().filter(|&sec| sec >= 0) {
                let in_sight: Vec<i64> = d.places().into_iter().filter(|s| s.seen).filter_map(|s| s.account).collect();
                push_sample(&mut samples, &mut prev, f64::from(p.time), sec, in_sight);
            }
        }
    }
    samples
}

/// For `account` afloat `0..afloat` (battle seconds), `(seen, covered)` from sampled battle seconds `< afloat`:
/// seconds at or after his sinking second count for neither.
fn coverage(samples: &std::collections::HashMap<i64, std::collections::HashSet<i64>>, account: i64, afloat: i64) -> (f64, f64) {
    let while_afloat = || samples.iter().filter(|(&sec, _)| sec >= 0 && sec < afloat);
    let covered = while_afloat().count() as f64;
    let seen = while_afloat().filter(|(_, in_sight)| in_sight.contains(&account)).count() as f64;
    (seen, covered)
}

/// Whether two optional team ids are both known and differ.
fn opposing_teams(a: Option<i64>, b: Option<i64>) -> bool {
    matches!((a, b), (Some(a), Some(b)) if a != b)
}

/// Per-attacker-vehicle sum of valid damage records dealt to a ship on another known team, in one pass over `damage`.
/// A single non-finite or negative record marks that attacker invalid (`None`), matching `total_damage`.
/// If a roster has several players with the same vehicle, `teams` keeps the first matching player's team.
fn enemy_damage_sums(
    teams: &std::collections::HashMap<i64, Option<i64>>,
    damage: &[(f64, i64, i64, f64)],
) -> std::collections::HashMap<i64, Option<f64>> {
    let team = |v: i64| teams.get(&v).copied().flatten();
    let mut sums: std::collections::HashMap<i64, Option<f64>> = std::collections::HashMap::new();
    for &(_, victim, attacker, dmg) in damage {
        if !opposing_teams(team(victim), team(attacker)) {
            continue;
        }
        let entry = sums.entry(attacker).or_insert(Some(0.0));
        if !dmg.is_finite() || dmg < 0.0 {
            *entry = None;
        } else if let Some(sum) = entry {
            *sum += dmg;
        }
    }
    sums
}

/// Pure core of `sighted`: enemies of `me` with a `sunk` entry and enough sighted coverage, mapped to total damage.
fn sighted_from(
    players: &[super::decoder::Player],
    me: &super::decoder::Player,
    samples: &std::collections::HashMap<i64, std::collections::HashSet<i64>>,
    sunk: &std::collections::HashMap<i64, Option<i64>>,
    length: i64,
    damage: &[(f64, i64, i64, f64)],
    credit: impl Fn(&super::decoder::Player) -> i64,
) -> std::collections::HashMap<i64, i64> {
    if me.team.is_none() {
        return std::collections::HashMap::new();
    }
    // If a roster has several players with the same vehicle, keep the first matching player's team.
    let teams = super::decoder::vehicle_teams(players);
    let sums = enemy_damage_sums(&teams, damage);
    players
        .iter()
        .filter(|p| opposing_teams(p.team, me.team))
        .filter_map(|p| {
            let account = p.account?;
            let afloat = (*sunk.get(&account)?).unwrap_or(length);
            let (seen, covered) = coverage(samples, account, afloat);
            if !taken(seen, afloat as f64, covered) {
                return None;
            }
            let sum = p
                .vehicle
                .filter(|v| teams.get(v).copied().flatten() == p.team)
                .and_then(|v| sums.get(&v))
                .copied()
                .unwrap_or(Some(0.0))?;
            Some((account, total_damage([sum], credit(p))?))
        })
        .collect()
}

/// By account, the damage (the records and `Decoder::credit`) of the recording player's enemies this client had in sight
/// for `SIGHTED_SHARE` of their time afloat or more (`taken`); None without his own roster entry or the battle's length.
pub fn sighted(defs: super::Defs, stream: &[u8], results: &Value) -> Option<std::collections::HashMap<i64, i64>> {
    use super::replay;
    let mut d = super::Decoder::new(defs);
    let samples = watch(&mut d, stream);
    let me = d.me()?;
    let sunk = replay::final_sunk(results);
    let length = i64::try_from(replay::outcome(results)?.1).ok()?;
    let credits = d.credit_sums();
    Some(sighted_from(d.players(), me, &samples, &sunk, length, &d.deeds.damage, |p| {
        p.vehicle.zip(p.team).and_then(|k| credits.get(&k).copied()).unwrap_or(0)
    }))
}

/// Whether the results packet contains any bot row (`account <= 0` or a bot name, matching `seen::battle`).
fn has_bots(results: &Value) -> bool {
    results["playersPublicInfo"].as_object().is_some_and(|rows| {
        rows.values().filter_map(Value::as_array).any(|r| {
            r.get(crate::recent::digest::ACCOUNT).and_then(Value::as_i64).is_some_and(|a| a <= 0)
                || r.get(1).and_then(Value::as_str).is_some_and(crate::arena::is_bot_name)
        })
    })
}

/// A Lesta replay's results with `sighted` under `SIGHTED`: they have nobody's damage but the player's own. Others' are
/// left as they are, and so are these when the battle has bots or the definitions of the client are not there.
pub fn add_sighted(defs_dir: &std::path::Path, arena: &Value, stream: &[u8], results: &mut Value) {
    if !is(arena) || has_bots(results) {
        return;
    }
    let found = super::Defs::load(defs_dir, arena["clientVersionFromXml"].as_str().unwrap_or_default()).ok().and_then(|defs| sighted(defs, stream, results));
    if let Some(found) = found {
        results[SIGHTED] = found.into_iter().map(|(a, d)| (a.to_string(), json!(d))).collect::<serde_json::Map<_, _>>().into();
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Once a second at most, a gap not filled in, and a broken time (non-finite or > 7,200 s) is skipped without
    /// altering `next`.
    #[test]
    fn tick_samples_each_second_once() {
        let mut next = 0.0;
        let got: Vec<bool> = [0.0, 0.4, 1.2, 1.9, 200.5, 200.7, 201.0].iter().map(|t| tick(&mut next, *t)).collect();
        assert_eq!(got, [true, false, true, false, true, false, true]);
        assert!(!tick(&mut next, f32::INFINITY));
        assert!(!tick(&mut next, 1e30) && !tick(&mut next, f32::NAN));
        assert!(tick(&mut next, 202.0));
    }

    #[test]
    fn audit_b18_20_replay_time_past_two_hours_samples_nothing() {
        let mut next = 0.0;
        assert!(!tick(&mut next, 7_201.0));
        assert!(tick(&mut next, 7_200.0));
        assert!(!tick(&mut next, 7_201.0));

        let mut next = 0.0;
        let sampled: usize = (0..=8_000)
            .filter(|&t| {
                let ok = tick(&mut next, t as f32);
                assert_eq!(ok, t <= 7_200, "unexpected tick result at {t}");
                ok
            })
            .count();
        assert_eq!(sampled, 7_201);

        let mut samples = std::collections::HashMap::new();
        let mut prev = None;
        for i in 0..=7_200i64 {
            push_sample(&mut samples, &mut prev, i as f64, i * 2, vec![42]);
        }
        assert_eq!(samples.len(), MAX_SAMPLES);
        push_sample(&mut samples, &mut prev, 7_200.0, 0, vec![99]);
        record_sample(&mut samples, 99_999, [99]);
        assert_eq!(samples.len(), MAX_SAMPLES);
        assert!(samples[&0].contains(&99));
        assert!(!samples.contains_key(&99_999));
    }

    #[test]
    fn audit_b18_7_a_broken_time_samples_nothing() {
        let mut next = 0.0;
        assert!(tick(&mut next, 0.5));
        for bad in [
            f32::INFINITY,
            f32::INFINITY,
            1e20_f32,
            1e20_f32,
            f32::NAN,
            f32::NAN,
            2e6_f32,
            2e6_f32,
            f32::NEG_INFINITY,
        ] {
            assert!(!tick(&mut next, bad), "bad time {bad:?} should not sample");
        }
        assert!(!tick(&mut next, 0.9));
        assert!(tick(&mut next, 1.0));
        assert!(!tick(&mut next, 1.5));
        assert!(tick(&mut next, 2.0));
    }

    #[test]
    fn audit_b18_8_a_hostile_damage_is_not_taken() {
        assert_eq!(total_damage([f64::INFINITY], 0), None);
        assert_eq!(total_damage([1000.0, f64::INFINITY], 0), None);
        assert_eq!(total_damage([1e20], 0), None);
        assert_eq!(total_damage([f64::NAN], 0), None);
        assert_eq!(total_damage([5000.0, f64::NAN], 0), None);
        assert_eq!(total_damage([-1.0], 0), None);
        assert_eq!(total_damage([5000.0, -10.0], 0), None);
        assert_eq!(total_damage([], i64::MAX), None);
        assert_eq!(total_damage([100.0], i64::MAX - 10), None);
        assert_eq!(total_damage([100.0], -1), None);
        assert_eq!(total_damage([10_000_000.0], 1), None);

        assert_eq!(total_damage([12_345.4, 6_789.3], 5_000), Some(24_135));
        assert_eq!(total_damage([], 0), Some(0));
        assert_eq!(total_damage([10_000_000.0], 0), Some(10_000_000));
    }

    #[test]
    fn audit_b18_10_coverage_is_his_own_time_afloat() {
        use std::collections::{HashMap, HashSet};
        let make = |secs: std::ops::Range<i64>, seen_in: std::ops::Range<i64>| -> HashMap<i64, HashSet<i64>> {
            secs.map(|s| (s, seen_in.contains(&s).then_some(42).into_iter().collect())).collect()
        };

        // Reconnect gap 200..400: afloat 0..350 only has 200 covered seconds even though 400..900 were sampled.
        let mut gap = make(0..200, 0..180);
        gap.extend(make(400..900, 400..900));
        let (seen, covered) = coverage(&gap, 42, 350);
        assert_eq!((seen, covered), (180.0, 200.0));
        assert!(!taken(seen, 350.0, covered));

        // Full samples 0..900 with 200 s in sight during 0..350 is taken.
        let full = make(0..900, 0..200);
        let (seen, covered) = coverage(&full, 42, 350);
        assert_eq!((seen, covered), (200.0, 350.0));
        assert!(taken(seen, 350.0, covered));

        // Seconds at or after sinking (350..900) never count toward seen or covered.
        let mut after_sunk = make(0..350, 0..100);
        after_sunk.extend(make(350..900, 350..900));
        let (seen, covered) = coverage(&after_sunk, 42, 350);
        assert_eq!((seen, covered), (100.0, 350.0));
        assert!(!taken(seen, 350.0, covered));
    }

    /// Half his time afloat in sight, and a stream that covers it (blind review 2026-12-18: the player who left at 400 s
    /// of 700 took an enemy afloat to the end on what he did before 400 s).
    #[test]
    fn audit_b18_3_an_enemy_is_taken_on_a_stream_that_covers_him() {
        assert!(taken(360.0, 700.0, 700.0));
        assert!(taken(360.0, 700.0, 692.0));
        assert!(!taken(360.0, 700.0, 400.0));
        assert!(!taken(340.0, 700.0, 700.0));
        assert!(taken(100.0, 200.0, 400.0));
        assert!(!taken(0.0, 0.0, 400.0));
    }

    fn test_player(account: i64, vehicle: i64, team: Option<i64>) -> super::super::decoder::Player {
        super::super::decoder::Player {
            id: account,
            account: Some(account),
            team,
            vehicle: Some(vehicle),
            ..Default::default()
        }
    }

    #[test]
    fn audit_b18_14_an_enemy_without_a_sinking_entry_is_not_taken() {
        use std::collections::{HashMap, HashSet};
        let me = test_player(1, 101, Some(0));
        let missing_sunk = test_player(2, 102, Some(1));
        let survived = test_player(3, 103, Some(1));
        let sunk_seen_alive = test_player(4, 104, Some(1));
        let sunk_seen_wreck = test_player(5, 105, Some(1));
        let players = vec![me.clone(), missing_sunk, survived, sunk_seen_alive, sunk_seen_wreck];

        let mut samples: HashMap<i64, HashSet<i64>> = HashMap::new();
        for sec in 0..600 {
            let mut in_sight = HashSet::from([2, 3]);
            if sec < 200 {
                in_sight.insert(4);
            }
            if sec >= 300 {
                in_sight.insert(5);
            }
            samples.insert(sec, in_sight);
        }
        let sunk = HashMap::from([(3, None), (4, Some(300)), (5, Some(300))]);
        let damage = vec![
            (10.0, 101, 102, 50_000.0),
            (20.0, 101, 103, 12_000.0),
            (30.0, 101, 104, 8_000.0),
            (400.0, 101, 105, 9_000.0),
        ];

        let got = sighted_from(&players, &me, &samples, &sunk, 600, &damage, |_| 0);
        assert_eq!(got, HashMap::from([(3, 12_000), (4, 8_000)]));
    }

    #[test]
    fn audit_b18_15_a_missing_team_is_nobody_s_enemy() {
        use std::collections::{HashMap, HashSet};
        let samples: HashMap<i64, HashSet<i64>> = (0..100).map(|s| (s, HashSet::from([1, 2, 3, 4]))).collect();
        let sunk = HashMap::from([(1, None), (2, None), (3, None), (4, None)]);
        let damage = vec![
            // attacker 3 (team 1) hits: me (team 0), team-1 ally 5 (team 1), missing-team 2 (None), unknown vehicle 999
            (10.0, 101, 103, 10_000.0),
            (11.0, 105, 103, 20_000.0),
            (12.0, 102, 103, 30_000.0),
            (13.0, 999, 103, 40_000.0),
            // missing-team attacker 2 hits me (team 0) and enemy 3 (team 1)
            (14.0, 101, 102, 5_000.0),
            (15.0, 103, 102, 6_000.0),
        ];

        // me.team == None -> no one taken
        let me_none = test_player(1, 101, None);
        let players_me_none = vec![
            me_none.clone(),
            test_player(2, 102, None),
            test_player(3, 103, Some(1)),
            test_player(4, 104, Some(0)),
        ];
        assert!(sighted_from(&players_me_none, &me_none, &samples, &sunk, 100, &damage, |_| 0).is_empty());

        // me.team == Some(0) -> team None player (2) is not taken, ally (4) not taken, enemy (3) taken with only damage to opposing Some team
        let me = test_player(1, 101, Some(0));
        let no_team_attacker = test_player(2, 102, None);
        let players = vec![
            me.clone(),
            no_team_attacker.clone(),
            test_player(3, 103, Some(1)),
            test_player(4, 104, Some(0)),
            test_player(5, 105, Some(1)),
        ];
        let teams = super::super::decoder::vehicle_teams(&players);
        let sums = enemy_damage_sums(&teams, &damage);
        assert!(!sums.contains_key(&102));
        let got = sighted_from(&players, &me, &samples, &sunk, 100, &damage, |_| 0);
        assert_eq!(got, HashMap::from([(3, 10_000)]));
    }

    #[test]
    fn audit_b18_30_many_records_and_players_are_summed_in_linear_time() {
        use std::collections::{HashMap, HashSet};
        let me = test_player(1, 101, Some(0));

        // Hand-checked small case with duplicate victim vehicles, same-team/unknown-victim records, and credit.
        let small_players = vec![
            me.clone(),
            test_player(2, 102, Some(1)),
            test_player(10, 200, Some(0)),
            test_player(11, 200, Some(1)),
            test_player(12, 201, Some(1)),
            test_player(13, 201, Some(0)),
        ];
        let small_samples: HashMap<i64, HashSet<i64>> = (0..10).map(|s| (s, HashSet::from([2]))).collect();
        let small_sunk = HashMap::from([(2, None)]);
        let small_damage = vec![
            (1.0, 101, 102, 12_000.4),
            (2.0, 200, 102, 3_000.2),
            (3.0, 201, 102, 9_999.0),
            (4.0, 999, 102, 8_888.0),
        ];
        let small_got = sighted_from(&small_players, &me, &small_samples, &small_sunk, 10, &small_damage, |_| 500);
        assert_eq!(small_got, HashMap::from([(2, 15_501)]));

        // Crafted large case: 5,000+ players sharing a vehicle and 50,000 damage records.
        let mut players = Vec::with_capacity(5_008);
        players.push(me.clone());
        for acc in 2..=5_001 {
            players.push(test_player(acc, 102, Some(1)));
        }
        players.push(test_player(6_000, 103, Some(1)));
        players.push(test_player(6_001, 103, Some(0)));
        players.push(test_player(6_010, 200, Some(0)));
        players.push(test_player(6_011, 200, Some(1)));
        players.push(test_player(6_012, 201, Some(1)));
        players.push(test_player(6_013, 201, Some(0)));
        players.push(test_player(6_002, 104, Some(1)));
        players.push(test_player(6_003, 105, Some(1)));

        let mut damage = Vec::with_capacity(50_000);
        for _ in 0..40_000 {
            damage.push((1.0, 101, 102, 1.5));
        }
        for _ in 0..5_000 {
            damage.push((2.0, 200, 102, 2.0));
        }
        for _ in 0..4_996 {
            damage.push((3.0, 201, 102, 999.0));
        }
        damage.push((4.0, 101, 103, 12_345.0));
        damage.push((5.0, 101, 104, 5_000.0));
        damage.push((6.0, 101, 104, f64::NAN));
        damage.push((7.0, 101, 105, 10_000_000.0));
        assert_eq!(damage.len(), 50_000);

        let mut all_seen: HashSet<i64> = (2..=5_001).collect();
        all_seen.extend([6_000, 6_002, 6_003]);
        let samples: HashMap<i64, HashSet<i64>> = (0..10).map(|s| (s, all_seen.clone())).collect();
        let sunk: HashMap<i64, Option<i64>> = all_seen.iter().map(|&a| (a, None)).collect();

        let t0 = std::time::Instant::now();
        let got = sighted_from(&players, &me, &samples, &sunk, 10, &damage, |p| {
            if p.account == Some(6_003) { 1 } else { 500 }
        });
        let elapsed = t0.elapsed();

        assert!(elapsed < std::time::Duration::from_secs(1), "took {elapsed:?}");
        assert_eq!(got.len(), 5_001);
        for acc in 2..=5_001 {
            assert_eq!(got.get(&acc), Some(&70_500));
        }
        assert_eq!(got.get(&6_000), Some(&12_845));
        assert!(!got.contains_key(&6_002));
        assert!(!got.contains_key(&6_003));
    }

    /// `sighted` on WG battles, whose results have everyone's damage: those it takes are within ±10 % of the results,
    /// nine in ten or more (`SIGHTED_REPLAYS=<a folder of WG replays>`).
    #[test]
    #[ignore = "reads WG replays: SIGHTED_REPLAYS=<folder>"]
    fn audit_b18_1_sighted_damage_is_the_results_damage() {
        use super::super::{replay, Defs};
        let Some(dir) = std::env::var_os("SIGHTED_REPLAYS").map(std::path::PathBuf::from) else {
            return eprintln!("skipped: no SIGHTED_REPLAYS");
        };
        let defs_dir = std::path::Path::new(&std::env::var("LOCALAPPDATA").unwrap()).join("potato-radar/model/export/defs");
        let (mut taken, mut close, mut battles) = (0, 0, 0);
        for file in std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()).filter(|p| replay::is_replay(p)) {
            let Ok((arena, stream)) = replay::read(&file) else { continue };
            let (Some(results), true) = (replay::results(&stream), crate::arena::human_random_json(&arena)) else { continue };
            let Ok(defs) = Defs::load(&defs_dir, arena["clientVersionFromXml"].as_str().unwrap_or_default()) else { continue };
            let Some(c) = crate::recent::digest::columns_of(&arena, &results) else { continue };
            let rows = results["playersPublicInfo"].as_object().unwrap().values();
            let real: std::collections::HashMap<i64, i64> = rows.filter_map(|r| Some((r[0].as_i64()?, r[c.damage].as_f64()? as i64))).collect();
            // no one is in sight longer than his sampled time afloat, and seconds after sinking never count
            let again = Defs::load(&defs_dir, arena["clientVersionFromXml"].as_str().unwrap_or_default()).unwrap();
            let samples = watch(&mut super::super::Decoder::new(again), &stream);
            let sunk = replay::final_sunk(&results);
            let length = i64::try_from(replay::outcome(&results).unwrap().1).unwrap();
            for (&account, &when) in &sunk {
                let afloat = when.unwrap_or(length);
                let (seen, covered) = coverage(&samples, account, afloat);
                assert!(seen <= covered && covered <= afloat.max(0) as f64, "{}: {account} in sight {seen} s, covered {covered} s, afloat {afloat} s", file.display());
            }
            let found = sighted(defs, &stream, &results).unwrap();
            battles += 1;
            for (account, d) in found.into_iter().filter(|(a, _)| real.get(a).is_some_and(|r| *r >= 5000)) {
                taken += 1;
                close += ((d - real[&account]).abs() as f64 <= 0.1 * real[&account] as f64) as usize;
            }
        }
        eprintln!("{battles} battles: {close} of {taken} taken within 10 %");
        assert!(taken > 0 && close as f64 >= 0.9 * taken as f64, "{close} of {taken}");
    }

    /// Every Lesta replay in `LESTA_REPLAYS` decoded with the definitions in the model export: no packet refused, the
    /// whole roster read, and the ships the decoder saw sunk the ones the results say were.
    #[test]
    #[ignore = "reads Lesta replays: LESTA_REPLAYS=<folder>"]
    fn real_lesta_replays_decode() {
        use super::super::{replay, Decoder, Defs};
        let Some(dir) = std::env::var_os("LESTA_REPLAYS").map(std::path::PathBuf::from) else {
            return eprintln!("skipped: no LESTA_REPLAYS");
        };
        let defs_dir = std::path::Path::new(&std::env::var("LOCALAPPDATA").unwrap()).join("potato-radar/model/export/defs");
        let mut files: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()).filter(|p| replay::is_replay(p)).collect();
        files.sort();
        assert!(!files.is_empty());
        let (mut refused, mut sunk_off, mut with_results) = (std::collections::BTreeMap::<u32, usize>::new(), 0, 0);
        for file in &files {
            let (arena, stream) = replay::read(file).unwrap();
            let defs = Defs::load(&defs_dir, arena["clientVersionFromXml"].as_str().unwrap()).unwrap();
            let mut d = Decoder::new(defs);
            let (mut pos, mut clock) = (0, 0f32);
            while let Some(p) = replay::next_packet(&stream, &mut pos) {
                clock = clock.max(p.time);
                if let (Err(e), true) = (d.packet(p.kind, p.data), crate::arena::human_random_json(&arena)) {
                    if !refused.contains_key(&p.kind) {
                        eprintln!("{}: type {:#x} at {:.0}s: {e:#}", file.display(), p.kind, p.time);
                    }
                    *refused.entry(p.kind).or_default() += 1;
                }
            }
            let vehicles = arena["vehicles"].as_array().map_or(0, Vec::len);
            let players = d.players();
            assert_eq!(players.len(), vehicles, "{}", file.display());
            assert!(players.iter().all(|p| p.account.is_some() && p.ship.is_some() && p.vehicle.is_some() && p.max_hp.is_some_and(|h| h > 0) && p.name.is_some()), "{}", file.display());
            assert!(d.me().is_some(), "{}", file.display());
            // other modes' results have the bots too
            if let Some(results) = replay::results(&stream).filter(|_| crate::arena::human_random_json(&arena)) {
                with_results += 1;
                let said: std::collections::BTreeSet<i64> = replay::final_sunk(&results).into_iter().filter(|(_, s)| s.is_some()).map(|(a, _)| a).collect();
                let seen: std::collections::BTreeSet<i64> = d.deaths().iter().filter_map(|(v, _)| players.iter().find(|p| p.vehicle == *v)?.account).collect();
                assert_eq!(replay::final_sunk(&results).len(), players.len(), "{}", file.display());
                let off = said.symmetric_difference(&seen).count();
                if off > 0 {
                    let dead = d.me().and_then(|me| d.sunk(me));
                    eprintln!("{}: sunk by the results {}, seen sunk {}, off {off}; replay ends {clock:.0}s, battle {:?}s, player sunk at {dead:?}", file.display(), said.len(), seen.len(), replay::outcome(&results).map(|o| o.1));
                }
                sunk_off += off;
                assert!(replay::outcome(&results).is_some(), "{}", file.display());
            }
        }
        eprintln!("{} replays, {with_results} with results; refused packets by type {refused:?}; sunk in one but not the other: {sunk_off}", files.len());
        // one method call at the start of a battle the player left at 83 s, which replays_unpack refuses too (IndexError)
        assert!(refused.iter().all(|(kind, n)| *kind == 8 && *n <= 1), "{refused:?}");
    }

    #[test]
    fn the_version_tells_lesta() {
        assert!(is(&json!({ "clientVersionFromXml": "26,12,0,8873943" })));
        assert!(!is(&json!({ "clientVersionFromXml": "15,11,0,13699633" })));
        assert!(!is(&json!({})));
    }

    pub(crate) fn packet(kind: u32, time: f32, data: &[u8]) -> Vec<u8> {
        [&(data.len() as u32).to_le_bytes()[..], &kind.to_le_bytes(), &time.to_le_bytes(), data].concat()
    }

    /// The roster packet's body with two players, "me" (given account) and "you" (8), each [[0, account], [31, name],
    /// [40, ship], [42, team]], as msgpack under zlib.
    pub(crate) fn roster_body(account: u8) -> Vec<u8> {
        use std::io::Write;
        let row = |acc: u8, name: &[u8], ship: u8, team: u8| [&[0x94, 0x92, 0x00, acc, 0x92, 31, 0xa0 | name.len() as u8][..], name, &[0x92, 40, ship, 0x92, 42, team]].concat();
        let list = [&[0x92][..], &row(account, b"me", 50, 1), &row(8, b"you", 51, 0)].concat();
        let zip = |b: &[u8]| {
            let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
            z.write_all(b).unwrap();
            z.finish().unwrap()
        };
        let block = |b: Vec<u8>| [&(b.len() as u32).to_le_bytes()[..], &b].concat();
        [&[0u8; 9][..], &block(zip(&[0x80])), &block(zip(&list)), &block(zip(&[0x90])), &block(zip(&[0x90]))].concat()
    }

    /// A Lesta client's tempArenaInfo.json has no `vehicles` (a player's, 967 bytes, 2026-12-18): read once the
    /// battle's temp.korablireplay has the roster, which comes first, the game still writing the packet after it.
    #[test]
    fn a_lesta_arena_file_gets_its_vehicles_from_the_temp_replay() {
        let dir = std::env::temp_dir().join(format!("potato-radar-lesta-arena-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (file, temp) = (dir.join("tempArenaInfo.json"), dir.join("temp.korablireplay"));
        std::fs::write(&file, json!({ "playerName": "you", "clientVersionFromXml": "26,12,0,1", "matchGroup": "pvp" }).to_string()).unwrap();
        std::fs::write(&temp, b"").unwrap();
        let loading = crate::arena::read_arena(&file).is_err();
        let half = &packet(8, 1.5, b"not all of it yet")[..14];
        std::fs::write(&temp, [packet(22, 0.0, b"26,12,0,0"), packet(29, 0.0, &roster_body(7)), half.to_vec()].concat()).unwrap();
        let read = crate::arena::read_arena(&file).map(|a| a.vehicles.iter().map(|v| (v.id, v.name.clone(), v.relation, v.ship_id.clone())).collect::<Vec<_>>());
        // WG's has its own, and one without is not filled from anything
        std::fs::write(&file, json!({ "playerName": "you", "clientVersionFromXml": "15,11,0,1" }).to_string()).unwrap();
        let wg = crate::arena::read_arena(&file).is_err();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(loading && wg);
        assert_eq!(read.unwrap(), [(7, "me".into(), 2, "50".into()), (8, "you".into(), 0, "51".into())]);
    }

    /// The real temp.korablireplay of a battle loading (LESTA_TEMP=<file>; `E:\code\reps\来\live`): the whole roster
    /// read from it, as an arena file without `vehicles` and as the decoder follows it.
    #[test]
    #[ignore = "reads a Lesta temp replay: LESTA_TEMP=<file>"]
    fn real_lesta_temp_replay() {
        let Some(temp) = std::env::var_os("LESTA_TEMP").map(std::path::PathBuf::from) else {
            return eprintln!("skipped: no LESTA_TEMP");
        };
        let stream = std::fs::read(&temp).unwrap();
        let mut arena = json!({ "clientVersionFromXml": "26,12,0,8873943" });
        adapt(&mut arena, &mut stream.clone(), None);
        let vehicles = arena["vehicles"].as_array().unwrap().len();
        let defs_dir = std::path::Path::new(&std::env::var("LOCALAPPDATA").unwrap()).join("potato-radar/model/export/defs");
        let mut follower = super::super::Follower::new(super::super::Decoder::new(super::super::Defs::load(&defs_dir, "26,12,0,8873943").unwrap()));
        follower.lesta = true;
        // as the game writes it: in pieces that cut packets
        for piece in stream.chunks(1000) {
            follower.feed(piece);
        }
        let players = follower.decoder.players();
        eprintln!("{vehicles} in the roster, {} players followed, the player {:?}", players.len(), follower.decoder.me().and_then(|p| p.name.clone()));
        // the sample of 2026-12-18 is of a battle with one human (the player's serve.log: "导入查了 1 人"), whose bots
        // are not in the players block
        assert!(vehicles >= 1);
        assert_eq!(players.len(), vehicles);
        assert!(players.iter().all(|p| p.account.is_some() && p.ship.is_some() && p.name.is_some()));
        assert!(follower.decoder.me().is_some());
    }

    /// Every Lesta replay in `LESTA_REPLAYS` followed as the game writes temp.korablireplay (Lesta's numbers, in pieces)
    /// ends up where its renumbered stream read in one piece does: the same players, the same ships sunk.
    #[test]
    #[ignore = "reads Lesta replays: LESTA_REPLAYS=<folder>"]
    fn a_followed_temp_replay_reads_as_the_finished_one() {
        use super::super::{replay, Decoder, Defs, Follower};
        let Some(dir) = std::env::var_os("LESTA_REPLAYS").map(std::path::PathBuf::from) else {
            return eprintln!("skipped: no LESTA_REPLAYS");
        };
        let defs_dir = std::path::Path::new(&std::env::var("LOCALAPPDATA").unwrap()).join("potato-radar/model/export/defs");
        // Lesta's number of a packet `adapt` renumbered: `renumber` the other way
        let back = |kind: u32| match kind {
            ROSTER => 29,
            0x23 => 36,
            0x2c => 46,
            k if k & 0x1_0000 != 0 => k & 0xffff,
            k => k,
        };
        let mut files: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()).filter(|p| replay::is_replay(p)).collect();
        files.sort();
        for file in files.iter().take(8) {
            let (arena, stream) = replay::read(file).unwrap();
            // without the results `adapt` added from the header: the temp file never has them
            let (mut pos, mut end) = (0, 0);
            while replay::next_packet(&stream, &mut pos).is_some_and(|p| p.kind != 0x22) {
                end = pos;
            }
            let stream = &stream[..end];
            let defs = || Defs::load(&defs_dir, arena["clientVersionFromXml"].as_str().unwrap()).unwrap();
            let mut whole = Follower::new(Decoder::new(defs()));
            whole.feed(stream);
            let mut temp = stream.to_vec();
            let mut pos = 0;
            while let Some(p) = replay::next_packet(stream, &mut pos) {
                let at = pos - 12 - p.data.len() + 4;
                temp[at..at + 4].copy_from_slice(&back(p.kind).to_le_bytes());
            }
            let mut live = Follower::new(Decoder::new(defs()));
            live.lesta = true;
            for piece in temp.chunks(777) {
                live.feed(piece);
            }
            let accounts = |f: &Follower| f.decoder.players().iter().map(|p| p.account).collect::<Vec<_>>();
            assert_eq!(accounts(&live), accounts(&whole), "{}", file.display());
            assert_eq!(live.decoder.deaths(), whole.decoder.deaths(), "{}", file.display());
            // every 10 s: clock, ships sunk, and who has dealt whom how much damage
            let dealt = |f: &Follower| {
                let at = |s: &super::super::decoder::RawSnap| {
                    let mut d: Vec<_> = s.dealt.iter().map(|(k, v)| (*k, v.to_bits())).collect();
                    d.sort();
                    (s.left, s.dead, d)
                };
                f.snaps.iter().map(at).collect::<Vec<_>>()
            };
            assert_eq!(dealt(&live), dealt(&whole), "{}", file.display());
        }
    }

    /// The game's own end of the battle (`replay::decoded_outcome`) is the results' in every replay of `LESTA_REPLAYS`
    /// that has both, and tells the ones in `LESTA_UNSETTLED` (left before the results screen, see the asserts) as they ended.
    #[test]
    #[ignore = "reads Lesta replays: LESTA_REPLAYS=<folder>, LESTA_UNSETTLED=<folder>"]
    fn a_replay_without_results_ends_as_the_game_said() {
        use super::super::replay;
        let defs_dir = std::path::Path::new(&std::env::var("LOCALAPPDATA").unwrap()).join("potato-radar/model/export/defs");
        let files = |var: &str| -> Vec<std::path::PathBuf> {
            let Some(dir) = std::env::var_os(var) else { return Vec::new() };
            let mut f: Vec<_> = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.path()).filter(|p| replay::is_replay(p)).collect();
            f.sort();
            f
        };
        let mut both = 0;
        for file in files("LESTA_REPLAYS") {
            let (arena, stream) = replay::read(&file).unwrap();
            let (Some(told), Some(decoded)) = (replay::results(&stream).and_then(|r| replay::outcome(&r)), replay::decoded_outcome(&defs_dir, &arena, &stream)) else { continue };
            both += 1;
            assert_eq!(decoded.0, told.0, "{}", file.display());
            // duration less timeLeft runs 7 to 8 s past the results' length (equal at the time limit, 2026-12-18)
            assert!(decoded.1.abs_diff(told.1) <= 10, "{}", file.display());
            eprintln!("{}: {told:?} {decoded:?}", file.display());
        }
        // 2026-12-18 14:27, Lushun on Two Brothers: left with the enemy at 0 points, 725 s in; it showed as 负
        let unsettled: Vec<_> = files("LESTA_UNSETTLED").iter().map(|f| {
            let (arena, stream) = replay::read(f).unwrap();
            assert!(replay::results(&stream).is_none(), "{}", f.display());
            (f.file_name().unwrap().to_string_lossy()[..15].to_string(), replay::decoded_outcome(&defs_dir, &arena, &stream))
        }).collect();
        eprintln!("{both} with results and the game's end; unsettled {unsettled:?}");
        if std::env::var_os("LESTA_UNSETTLED").is_some() {
            assert_eq!(unsettled, [("20261218_142739".to_string(), Some(("win", 725)))]);
        }
    }

    #[test]
    fn roster_packet_gives_the_vehicles_and_the_results_come_last() {
        let body = roster_body(7);
        let mut stream = [packet(29, 1.0, &body), packet(36, 2.0, b"x"), packet(5, 3.0, b""), packet(54, 0.0, b"")].concat();
        let mut arena = json!({ "playerName": "me", "clientVersionFromXml": "26,12,0,1" });
        adapt(&mut arena, &mut stream, Some(br#"{"accountDBID": 7, "arenaUniqueID": 1}"#));
        assert_eq!(arena["vehicles"], json!([{ "id": 7, "name": "me", "relation": 0, "shipId": 50 }, { "id": 8, "name": "you", "relation": 2, "shipId": 51 }]));
        let mut pos = 0;
        let kinds: Vec<(u32, f32)> = std::iter::from_fn(|| super::super::replay::next_packet(&stream, &mut pos).map(|p| (p.kind, p.time))).collect();
        assert_eq!(kinds, [(ROSTER, 1.0), (0x23, 2.0), (5, 3.0), (0x1_0036, 0.0), (0x22, 3.0)]);
        assert_eq!(super::super::replay::results(&stream).unwrap()["accountDBID"], 7);
    }

    #[test]
    fn adapt_vehicles_use_roster_entity_id_for_accounts_for() {
        use std::io::Write;
        let u32_mp = |v: u32| [&[0xce][..], &v.to_be_bytes()].concat();
        let row = |id: u32, acc: u32, name: &[u8], ship: u8, team: u8| {
            [
                &[0x95, 0x92, 0x00][..],
                &u32_mp(acc),
                &[0x92, 15],
                &u32_mp(id),
                &[0x92, 31, 0xa0 | name.len() as u8],
                name,
                &[0x92, 40, ship, 0x92, 42, team],
            ]
            .concat()
        };
        let list = [
            &[0x93][..],
            &row(1001, 500_000_001, b"me", 50, 1),
            &row(1002, 500_000_002, b"ally", 51, 1),
            &row(1003, 500_000_003, b"foe", 52, 0),
        ]
        .concat();
        let zip = |b: &[u8]| {
            let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
            z.write_all(b).unwrap();
            z.finish().unwrap()
        };
        let block = |b: Vec<u8>| [&(b.len() as u32).to_le_bytes()[..], &b].concat();
        let body = [&[0u8; 9][..], &block(zip(&[0x80])), &block(zip(&list)), &block(zip(&[0x90])), &block(zip(&[0x90]))].concat();

        let mut stream = packet(29, 1.0, &body);
        let mut arena = json!({ "playerName": "me", "clientVersionFromXml": "26,12,0,8873943" });
        adapt(&mut arena, &mut stream, None);
        let parsed = crate::arena::parse_arena_bytes(&serde_json::to_vec(&arena).unwrap()).unwrap();
        let ids: Vec<i64> = parsed.vehicles.iter().map(|v| v.id).collect();
        assert_eq!(ids, [1001, 1002, 1003]);

        let keys = json!({ "0": "accountDBID", "15": "id", "31": "name", "40": "shipParamsId", "42": "teamId" });
        let defs: super::super::Defs = serde_json::from_value(json!({
            "version": "26_12_0",
            "types": [],
            "entities": [],
            "hooks": {},
            "players": { "player": keys, "bot": keys, "observer": keys }
        }))
        .unwrap();
        let got = super::super::replay::accounts_for(defs, &stream, &parsed.vehicles);
        assert_eq!(got.len(), 3);
        assert_eq!(got.get("me"), Some(&super::super::replay::RosterAccount { human: Some(500_000_001), has_bot: false }));
        assert_eq!(got.get("ally"), Some(&super::super::replay::RosterAccount { human: Some(500_000_002), has_bot: false }));
        assert_eq!(got.get("foe"), Some(&super::super::replay::RosterAccount { human: Some(500_000_003), has_bot: false }));
    }

    #[test]
    fn audit_b18_27_a_battle_with_bots_gets_no_sighted_damage() {
        let humans = json!({
            "playersPublicInfo": {
                "1": [1001, "Alice"],
                "2": [1002, "Bob"]
            }
        });
        assert!(!has_bots(&humans));
        assert!(!has_bots(&json!({})));
        assert!(!has_bots(&json!({ "playersPublicInfo": {} })));

        let lesta_arena = json!({ "clientVersionFromXml": "26,12,0,8873943" });
        for bot_row in [json!([0, "BotZero"]), json!([-1, "BotNeg"]), json!([1003, ":Bot:"])] {
            let mut results = json!({
                "playersPublicInfo": {
                    "1": [1001, "Alice"],
                    "2": bot_row
                }
            });
            assert!(has_bots(&results));
            add_sighted(std::path::Path::new(""), &lesta_arena, &[], &mut results);
            assert!(results.get(SIGHTED).is_none());
        }
    }
}
