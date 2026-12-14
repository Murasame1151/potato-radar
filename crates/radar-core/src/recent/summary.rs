//! Rows -> the numbers of a day and of a period, as the prototype's `card` adds them up
//! (tests/fixtures/recent_summary.json pins the two together). Nothing is rounded: that is for whoever shows them.
use super::{verdict, Row};
use crate::expected::ExpectedMap;
use crate::rating::{self, Ratios};
use serde::Serialize;
use std::collections::BTreeMap;

/// A session that runs past midnight stays one day.
pub const DAY_STARTS_H: u32 = 6;
/// The periods and how many days back from today each reaches.
pub const PERIODS: [(&str, i64); 3] = [("today", 1), ("3d", 3), ("7d", 7)];
/// Days with a card of their own.
pub const DAYS: i64 = 7;

#[derive(Debug, Serialize)]
pub struct Summary {
    /// `None` for a period without battles.
    pub periods: BTreeMap<&'static str, Option<Card>>,
    /// `2026-12-10` -> the day's card.
    pub days: BTreeMap<String, Card>,
    /// Battle id -> its verdict key.
    pub verdicts: BTreeMap<String, &'static str>,
}

/// Averages of a set of battles. `pr`, `dr` and `fr` count only ships with expected values.
#[derive(Debug, Serialize)]
pub struct Group {
    pub battles: usize,
    pub wins: usize,
    /// Percent, as are `survive` and `hit`.
    pub win: f64,
    pub pr: Option<f64>,
    pub damage: f64,
    pub xp: f64,
    pub xpw: f64,
    pub dr: Option<f64>,
    pub fr: Option<f64>,
    pub kills: f64,
    pub survive: f64,
    pub hit: Option<f64>,
}

#[derive(Debug, Serialize)]
pub struct Card {
    #[serde(flatten)]
    pub total: Group,
    pub kd: Option<f64>,
    pub from: String,
    pub to: String,
    /// "1", "2", "3": division size.
    pub div: BTreeMap<String, Group>,
    pub ships: Vec<Ship>,
    pub weapons: BTreeMap<String, u32>,
    pub kills_total: u32,
    /// Mean forecast without the player and his division, over the battles the app logged.
    pub wo_avg: Option<f64>,
    pub wo_n: usize,
    pub verdict: &'static str,
    pub rows: Vec<Brief>,
}

#[derive(Debug, Serialize)]
pub struct Ship {
    pub ship: String,
    #[serde(flatten)]
    pub group: Group,
}

/// One battle in a card's list.
#[derive(Debug, Serialize)]
pub struct Brief {
    pub id: String,
    pub ship: String,
    /// `hh:mm`
    pub t: String,
    pub win: u8,
    pub map: String,
    pub damage: f64,
    pub kills: u32,
    pub rank: u32,
    pub wo: Option<f64>,
    pub with: Option<f64>,
    /// The forecast before the battle, and the live chance five minutes in.
    pub margin: Option<f64>,
    pub p5: Option<f64>,
    pub pmin: Option<f64>,
    pub pmax: Option<f64>,
    pub v: &'static str,
    pub div: u8,
    pub alive: bool,
    pub life: f64,
    /// `2026-12-11`: the day the battle counts for (`day_of`).
    pub day: String,
    pub team_n: u32,
    pub duration: f64,
    pub left: [u32; 2],
    pub lost7: [u32; 2],
    pub hits: u32,
    pub shots: u32,
    /// Base experience without the winners' bonus.
    pub xp: f64,
    pub xpw: f64,
    /// Damage over the ship's expected damage; `None` without expected values.
    pub dr: Option<f64>,
}

/// Days since 1970-01-01 of a civil date (Howard Hinnant's `days_from_civil`).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

/// `yyyy-mm-dd` of a day number.
fn civil(z: i64) -> String {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    format!("{:04}-{m:02}-{d:02}", yoe + era * 400 + i64::from(m <= 2))
}

/// The day (days since 1970-01-01) a moment like `2026-12-12T04:30:00` counts for: days start at 06:00.
pub fn day_of(t: &str) -> i64 {
    // shortcut: a malformed stamp counts as day 0 of its parts, fine while rows come from our own digest
    let n = |r: std::ops::Range<usize>| t.get(r).and_then(|s| s.parse::<i64>().ok()).unwrap_or(0);
    days_from_civil(n(0..4), n(5..7), n(8..10)) - i64::from(n(11..13) < DAY_STARTS_H as i64)
}

fn group(rows: &[&Row], expected: &ExpectedMap) -> Group {
    let m = rows.len() as f64;
    let sum = |f: &dyn Fn(&Row) -> f64| rows.iter().map(|b| f(b)).sum::<f64>();
    let wins = rows.iter().filter(|b| b.win).count();
    let (mut act, mut exp) = ([0.0f64; 3], [0.0f64; 3]);
    for b in rows {
        let Some(e) = expected.get(&b.ship).filter(|e| e.damage > 0.0) else { continue };
        act[0] += b.damage;
        act[1] += b.kills as f64;
        act[2] += f64::from(u8::from(b.win));
        exp[0] += e.damage;
        exp[1] += e.frags;
        exp[2] += e.win_rate / 100.0;
    }
    let ratio = |i: usize| (exp[i] != 0.0).then(|| act[i] / exp[i]);
    let pr = (exp.iter().all(|v| *v != 0.0)).then(|| rating::pr(Ratios { damage: act[0] / exp[0], frags: act[1] / exp[1], wins: act[2] / exp[2] }));
    let shots = sum(&|b| b.shots as f64);
    Group {
        battles: rows.len(),
        wins,
        win: 100.0 * wins as f64 / m,
        pr,
        damage: sum(&|b| b.damage) / m,
        xp: sum(&|b| b.xp) / m,
        xpw: sum(&|b| b.xpw) / m,
        dr: ratio(0),
        fr: ratio(1),
        kills: sum(&|b| b.kills as f64) / m,
        survive: 100.0 * rows.iter().filter(|b| b.alive).count() as f64 / m,
        hit: (shots > 0.0).then(|| 100.0 * sum(&|b| b.hits as f64) / shots),
    }
}

/// Weight of an underdog battle (`without < 0.5`) in `wo_avg` on a losing set (user, 2026-12-13).
const LOSING_UNDERDOG_WEIGHT: f64 = 1.5;

/// Mean of `log.without` over rows that have it; on a losing set (`losses > wins`), underdog rows (`< 0.5`) weigh 1.5 (user, 2026-12-13).
pub(super) fn wo_avg(rows: &[&Row]) -> Option<f64> {
    let wins = rows.iter().filter(|b| b.win).count();
    let losses = rows.iter().filter(|b| !b.win && !b.draw).count();
    let losing = losses > wins;
    let (mut sum, mut weight) = (0.0, 0.0);
    for w in rows.iter().filter_map(|b| b.log.without) {
        let wt = if losing && w < 0.5 { LOSING_UNDERDOG_WEIGHT } else { 1.0 };
        sum += wt * w;
        weight += wt;
    }
    (weight > 0.0).then(|| sum / weight)
}

/// The card of battles in time order; `None` without battles.
fn card(rows: &[&Row], expected: &ExpectedMap, verdicts: &BTreeMap<String, &'static str>) -> Option<Card> {
    let (first, last) = (rows.first()?, rows.last()?);
    let total = group(rows, expected);
    let deaths = rows.iter().filter(|b| !b.alive).count();
    let kills_total: u32 = rows.iter().map(|b| b.kills).sum();
    let div = (1..=3u8)
        .filter_map(|k| {
            let rs: Vec<&Row> = rows.iter().copied().filter(|b| b.div == k).collect();
            (!rs.is_empty()).then(|| (k.to_string(), group(&rs, expected)))
        })
        .collect();
    let mut by_ship: BTreeMap<&str, Vec<&Row>> = BTreeMap::new();
    let mut weapons = BTreeMap::new();
    for b in rows {
        by_ship.entry(&b.ship).or_default().push(b);
        for (k, v) in &b.kills_by {
            *weapons.entry(k.clone()).or_default() += v;
        }
    }
    let mut ships: Vec<Ship> = by_ship.into_iter().map(|(k, v)| Ship { ship: k.to_string(), group: group(&v, expected) }).collect();
    // played well and played a lot first: PR times the root of the battles; ships without a PR last
    let weight = |s: &Ship| s.group.pr.unwrap_or(0.0) * (s.group.battles as f64).sqrt();
    ships.sort_by(|a, b| weight(b).total_cmp(&weight(a)).then(b.group.battles.cmp(&a.group.battles)).then(a.ship.cmp(&b.ship)));
    let wo_n = rows.iter().filter(|b| b.log.without.is_some()).count();
    Some(Card {
        verdict: verdict::day(rows, total.pr),
        total,
        kd: (deaths > 0).then(|| kills_total as f64 / deaths as f64),
        from: first.start.clone(),
        to: last.start.clone(),
        div,
        ships,
        weapons,
        kills_total,
        wo_avg: wo_avg(rows),
        wo_n,
        rows: rows.iter().map(|b| brief(b, verdicts[&b.id], expected)).collect(),
    })
}

/// A battle as a card lists it, with its verdict `v`.
pub fn brief(b: &Row, v: &'static str, expected: &ExpectedMap) -> Brief {
    Brief {
        id: b.id.clone(),
        ship: b.ship.clone(),
        t: b.start.get(11..16).unwrap_or_default().to_string(),
        win: u8::from(b.win),
        map: b.map.clone(),
        damage: b.damage,
        kills: b.kills,
        rank: b.rank,
        wo: b.log.without,
        with: b.log.with,
        margin: b.log.margin,
        p5: b.log.p5,
        pmin: b.log.pmin,
        pmax: b.log.pmax,
        v,
        div: b.div,
        alive: b.alive,
        life: b.life,
        day: civil(day_of(&b.start)),
        team_n: b.team_n,
        duration: b.duration,
        left: b.left,
        lost7: b.lost7,
        hits: b.hits,
        shots: b.shots,
        xp: b.xp,
        xpw: b.xpw,
        dr: verdict::damage_ratio(b, expected.get(&b.ship)),
    }
}

/// The recent-battles page as of `now` (`2026-12-12T04:30:00`, local time). Random battles only.
pub fn summary(rows: &[Row], now: &str, expected: &ExpectedMap) -> Summary {
    let mut pvp: Vec<&Row> = rows.iter().filter(|b| b.mode == "pvp").collect();
    pvp.sort_by(|a, b| a.start.cmp(&b.start));
    let verdicts: BTreeMap<String, &'static str> = pvp.iter().map(|b| (b.id.clone(), verdict::battle(b, expected.get(&b.ship)))).collect();
    let today = day_of(now);
    let within = |n: i64| -> Vec<&Row> { pvp.iter().copied().filter(|b| today - day_of(&b.start) < n).collect() };
    let periods = PERIODS.iter().map(|&(k, n)| (k, card(&within(n), expected, &verdicts))).collect();
    let mut by_day: BTreeMap<i64, Vec<&Row>> = BTreeMap::new();
    for b in within(DAYS) {
        by_day.entry(day_of(&b.start)).or_default().push(b);
    }
    let days = by_day.into_iter().filter_map(|(d, rs)| Some((civil(d), card(&rs, expected, &verdicts)?))).collect();
    Summary { periods, days, verdicts }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn days_start_at_six() {
        let d = |t: &str| civil(day_of(t));
        assert_eq!(d("2026-12-12T05:59:59"), "2026-12-11");
        assert_eq!(d("2026-12-12T06:00:00"), "2026-12-12");
        assert_eq!(d("2028-03-01T05:59:00"), "2028-02-29");
        assert_eq!(d("2027-03-01T05:59:00"), "2027-02-28");
        assert_eq!(d("2027-01-01T05:00:00"), "2026-12-31");
        assert_eq!(d("2027-01-01T06:00:00"), "2027-01-01");
        assert_eq!(day_of("1970-01-01T06:00:00"), 0);
        assert_eq!(day_of("2028-03-01T06:00:00") - day_of("2028-02-28T06:00:00"), 2);
    }

    #[test]
    fn brief_dr_needs_expected_damage() {
        let input: Value = serde_json::from_str(include_str!("../../tests/fixtures/recent_rows.json")).unwrap();
        let mut row: Row = serde_json::from_value(input["rows"][0].clone()).unwrap();
        row.ship = "1".into();
        row.damage = 30_000.0;
        let map = |damage: f64| crate::expected::parse(&format!(r#"{{"data":{{"1":{{"average_damage_dealt":{damage},"average_frags":0.8,"win_rate":50}}}}}}"#)).unwrap();
        assert_eq!(brief(&row, "bad", &map(60_000.0)).dr, Some(0.5));
        assert_eq!(brief(&row, "bad", &map(0.0)).dr, None);
        assert_eq!(brief(&row, "bad", &ExpectedMap::default()).dr, None);
    }

    #[test]
    fn wo_avg_weights_underdogs_on_losing_sets() {
        let input: Value = serde_json::from_str(include_str!("../../tests/fixtures/recent_rows.json")).unwrap();
        let base: Row = serde_json::from_value(input["rows"][0].clone()).unwrap();
        let mk = |win: bool, draw: bool, wo: Option<f64>| {
            let mut r = base.clone();
            r.win = win;
            r.draw = draw;
            r.log.without = wo;
            r
        };
        let eval = |rows: &[Row]| {
            let refs: Vec<&Row> = rows.iter().collect();
            wo_avg(&refs)
        };
        let wos = [0.35, 0.35, 0.35, 0.35, 0.35, 0.35, 0.60, 0.60, 0.60, 0.60];

        // 6 losses, 4 wins -> weighted mean 5.55 / 13.0
        let losing: Vec<Row> = wos.iter().enumerate().map(|(i, &w)| mk(i >= 6, false, Some(w))).collect();
        assert!((eval(&losing).unwrap() - 5.55 / 13.0).abs() < 1e-12);

        // 6 wins, 4 losses -> plain mean 0.45
        let winning: Vec<Row> = wos.iter().enumerate().map(|(i, &w)| mk(i < 6, false, Some(w))).collect();
        assert!((eval(&winning).unwrap() - 0.45).abs() < 1e-12);

        // equal wins and losses -> plain mean 0.45
        let even: Vec<Row> = wos.iter().enumerate().map(|(i, &w)| mk(i < 5, false, Some(w))).collect();
        assert!((eval(&even).unwrap() - 0.45).abs() < 1e-12);

        // rows without `log.without` are skipped; none gives `None`
        let mut with_none = winning.clone();
        with_none.push(mk(true, false, None));
        assert!((eval(&with_none).unwrap() - 0.45).abs() < 1e-12);
        assert_eq!(eval(&[mk(false, false, None), mk(true, false, None)]), None);
        assert_eq!(eval(&[]), None);

        // a draw is neither a win nor a loss:
        // 1 win, 1 loss, 2 draws -> wins == losses -> plain mean (0.35 + 0.60) / 2 = 0.475
        let draw_even = vec![mk(true, false, Some(0.35)), mk(false, false, Some(0.60)), mk(false, true, None), mk(false, true, None)];
        assert!((eval(&draw_even).unwrap() - 0.475).abs() < 1e-12);
        // 0 wins, 1 loss, 2 draws -> losses > wins -> weighted (1.5*0.35 + 1.0*0.60) / 2.5 = 0.45
        let draw_losing = vec![mk(false, false, Some(0.35)), mk(false, true, Some(0.60)), mk(false, true, None)];
        assert!((eval(&draw_losing).unwrap() - (1.5 * 0.35 + 0.60) / 2.5).abs() < 1e-12);
    }

    /// The first path where `a` (ours) and `b` (the prototype's) differ.
    fn diff(a: &Value, b: &Value, path: &str) -> Option<String> {
        match (a, b) {
            (Value::Number(x), Value::Number(y)) => {
                let (x, y) = (x.as_f64().unwrap(), y.as_f64().unwrap());
                ((x - y).abs() > 1e-9 * x.abs().max(y.abs())).then(|| format!("{path}: {x} != {y}"))
            }
            (Value::Object(x), Value::Object(y)) => {
                let mut keys: Vec<&String> = x.keys().chain(y.keys()).collect();
                keys.sort();
                keys.dedup();
                keys.into_iter().find_map(|k| match (x.get(k), y.get(k)) {
                    (Some(p), Some(q)) => diff(p, q, &format!("{path}.{k}")),
                    (p, _) => Some(format!("{path}.{k}: only in {}", if p.is_some() { "ours" } else { "the fixture" })),
                })
            }
            (Value::Array(x), Value::Array(y)) if x.len() == y.len() => {
                x.iter().zip(y).enumerate().find_map(|(i, (p, q))| diff(p, q, &format!("{path}[{i}]")))
            }
            _ => (a != b).then(|| format!("{path}: {a} != {b}")),
        }
    }

    #[test]
    fn summary_matches_the_prototype() {
        #[derive(serde::Deserialize)]
        struct Input {
            now: String,
            expected: Value,
            rows: Vec<Row>,
        }
        let input: Input = serde_json::from_str(include_str!("../../tests/fixtures/recent_rows.json")).unwrap();
        let expected = crate::expected::parse(&input.expected.to_string()).unwrap();
        let ours = serde_json::to_value(summary(&input.rows, &input.now, &expected)).unwrap();
        let theirs: Value = serde_json::from_str(include_str!("../../tests/fixtures/recent_summary.json")).unwrap();
        if let Some(d) = diff(&ours, &theirs, "") {
            panic!("first difference at {d}");
        }
    }
}
