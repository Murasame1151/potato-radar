//! One word for a battle, one for a day.
//! the first rule that fits wins, and a rule that needs the app's log is skipped when the battle has none.
use super::{summary::{day_of, lean}, Row};
use crate::expected::Expected;

// Battle thresholds: first guesses the user may tune.
/// Damage ratio below this: the player did little.
const LOW_DR: f64 = 0.5;
/// Rank 1..=TOP_RANK by base experience: among the best of the team.
const TOP_RANK: u32 = 2;
/// Bottom four by default. Ranked uses the bottom third, capped at four.
const BOTTOM_COUNT: i64 = 4;
/// Sunk within this many seconds.
const INSTANT_S: f64 = 240.0;
/// Sunk within this many seconds having done less than `SUDDEN_DR` (or with no expected values).
const SUDDEN_S: f64 = 360.0;
const SUDDEN_DR: f64 = 0.6;
/// A battle at most this long, ending this many ships ahead or behind, was one-sided.
const SHORT_S: f64 = 630.0;
const ROUT_SHIPS: i64 = 5;
/// Won after the live chance fell this low (from the fourth minute on).
const MIRACLE_P: f64 = 0.10;
/// Won after the chance fell this low while near the top of the team.
const TURNED_P: f64 = 0.30;
/// The best of a team whose chance without him was at most this: carried it alone.
const HARD_CARRY_WO: f64 = 0.35;
/// A good share of a win: rank, damage ratio or kills.
const FEAST_RANK: u32 = 3;
const FEAST_DR: f64 = 1.5;
const FEAST_KILLS: u32 = 3;
/// A win the forecast without the player or the lowest live chance said was safe.
const EASY_WO: f64 = 0.70;
const EASY_PMIN: f64 = 0.45;
/// Lost after the live chance reached this.
const THROWN_P: f64 = 0.85;
/// Own team lost at least this many in seven minutes, this many more than the other team.
const COLLAPSE_LOST: u32 = 4;
const COLLAPSE_GAP: i64 = 3;
/// Lost a battle the forecast without the player gave at most this.
const RIGGED_WO: f64 = 0.30;
/// Lost with this damage ratio.
const DMG_LOSS_DR: f64 = 1.5;
/// Lost a battle whose live chance never rose past this.
const HELPLESS_P: f64 = 0.55;
/// Lost a battle whose late chance was in this range.
const CLOSE: (f64, f64) = (0.35, 0.65);

// Day thresholds.
/// Fewer battles than this say nothing.
const FEW: usize = 3;
/// Losses and wins in a row (one day only).
const STREAK_DOWN: u32 = 5;
const STREAK_UP: u32 = 8;
/// Win rates, percent.
const GREAT_WIN: f64 = 65.0;
const GOOD_WIN: f64 = 55.0;
const EVEN_WIN: f64 = 45.0;
const GREAT_PR: f64 = 1550.0;
/// Second half's win rate minus the first half's, percent; from this many battles.
const SWING: f64 = 35.0;
const SWING_MIN_N: usize = 8;
/// The rooms leaned against the player: a grid cell past the fair row and in the two "against" columns, from enough
fn rigged_cell(cell: [u8; 2]) -> bool {
    cell[0] >= 2 && cell[1] <= 2
}
const WO_MIN: usize = 3;
const TRIED_PR: f64 = 1750.0;
const BAD_PR: f64 = 1100.0;

/// Damage against the ship's expected damage; `None` without expected values.
pub fn damage_ratio(row: &Row, e: Option<&Expected>) -> Option<f64> {
    e.filter(|e| e.damage > 0.0).map(|e| row.damage / e.damage)
}

/// How many ranks at the bottom of a team count as "bottom" (`ranked` uses the bottom third, capped at `BOTTOM_COUNT`).
pub fn bottom_count(mode: &str, team_n: usize) -> i64 {
    if mode == "ranked" { (team_n as i64 / 3).clamp(1, BOTTOM_COUNT) } else { BOTTOM_COUNT }
}

/// Whether 1-based `rank` is in the bottom `bottom_count(mode, team_n)` of a `team_n`-player team.
pub fn is_bottom(mode: &str, rank: usize, team_n: usize) -> bool {
    team_n > 0 && rank as i64 > team_n as i64 - bottom_count(mode, team_n)
}

/// The key of one battle: `draw miracle turned hard_carry carry sudden_win steamroll feast carried easy win`
/// or `thrown tried instant sudden blame steamrolled collapse fed rigged dmg_loss helpless close loss`.
pub fn battle(b: &Row, e: Option<&Expected>) -> &'static str {
    let dr = damage_ratio(b, e);
    let low = dr.is_some_and(|d| d < LOW_DR);
    let top = b.rank <= TOP_RANK;
    let bottom = is_bottom(&b.mode, b.rank as usize, b.team_n as usize);
    let (pmin, pmax, wo) = (b.log.pmin, b.log.pmax, b.log.without);
    let below = |p: Option<f64>, x: f64| p.is_some_and(|p| p <= x);
    let above = |p: Option<f64>, x: f64| p.is_some_and(|p| p >= x);
    if b.draw {
        return "draw";
    }
    let instant = !b.alive && b.life <= INSTANT_S;
    let sudden = !b.alive && b.life <= SUDDEN_S && dr.is_none_or(|d| d < SUDDEN_DR);
    let short = b.duration <= SHORT_S;
    let ahead = b.left[0] as i64 - b.left[1] as i64;
    let dr0 = dr.unwrap_or(0.0);
    if b.win {
        return if below(pmin, MIRACLE_P) {
            "miracle"
        } else if below(pmin, TURNED_P) && top {
            "turned"
        } else if b.rank == 1 {
            if below(wo, HARD_CARRY_WO) { "hard_carry" } else { "carry" }
        } else if instant || sudden {
            "sudden_win"
        } else if short && ahead >= ROUT_SHIPS {
            "steamroll"
        } else if b.rank <= FEAST_RANK || dr0 >= FEAST_DR || b.kills >= FEAST_KILLS {
            "feast"
        } else if bottom || low {
            "carried"
        } else if above(wo, EASY_WO) || above(pmin, EASY_PMIN) {
            "easy"
        } else {
            "win"
        };
    }
    if above(pmax, THROWN_P) {
        "thrown"
    } else if top {
        "tried"
    } else if instant {
        "instant"
    } else if sudden {
        "sudden"
    } else if b.log.blame {
        "blame"
    } else if short && ahead <= -ROUT_SHIPS {
        "steamrolled"
    } else if b.lost7[0] >= COLLAPSE_LOST && b.lost7[0] as i64 - b.lost7[1] as i64 >= COLLAPSE_GAP {
        "collapse"
    } else if bottom || low {
        "fed"
    } else if below(wo, RIGGED_WO) {
        "rigged"
    } else if dr0 >= DMG_LOSS_DR {
        "dmg_loss"
    } else if below(pmax, HELPLESS_P) {
        "helpless"
    } else if b.log.late.is_some_and(|l| (CLOSE.0..=CLOSE.1).contains(&l)) {
        "close"
    } else {
        "loss"
    }
}

/// The key of a set of battles in time order (a day or a period): `few streak_down streak_up great carried
/// sweet_then_sour warming_up good even rigged tried bad tilt`. `pr` is the set's PR.
pub fn day(rows: &[&Row], pr: Option<f64>) -> &'static str {
    let n = rows.len();
    if n < FEW {
        return "few";
    }
    let rate = |rs: &[&Row]| 100.0 * rs.iter().filter(|b| b.win).count() as f64 / rs.len() as f64;
    let (win, pr) = (rate(rows), pr.unwrap_or(0.0));
    // the day chart's grid cell, so that the label and the chart agree
    let known = rows.iter().filter(|b| b.log.without.is_some()).count();
    let cell = (known >= WO_MIN.max(n / 2)).then(|| lean(rows).and_then(|l| l.cell)).flatten();
    let (mut down, mut up, mut best_down, mut best_up) = (0, 0, 0, 0);
    for b in rows {
        (down, up) = if b.win { (0, up + 1) } else { (down + 1, 0) };
        best_down = best_down.max(down);
        best_up = best_up.max(up);
    }
    let swing = if n >= SWING_MIN_N { rate(&rows[n / 2..]) - rate(&rows[..n / 2]) } else { 0.0 };
    // a streak says something about a day, not about a week
    let one_day = rows.iter().all(|b| day_of(&b.start) == day_of(&rows[0].start));
    if one_day && best_down >= STREAK_DOWN {
        "streak_down"
    } else if one_day && best_up >= STREAK_UP {
        "streak_up"
    } else if win >= GREAT_WIN {
        if pr >= GREAT_PR { "great" } else { "carried" }
    } else if swing <= -SWING {
        "sweet_then_sour"
    } else if swing >= SWING {
        "warming_up"
    } else if win >= GOOD_WIN {
        "good"
    } else if win >= EVEN_WIN {
        "even"
    } else if cell.is_some_and(rigged_cell) {
        "rigged"
    } else if pr >= TRIED_PR {
        "tried"
    } else if pr >= BAD_PR {
        "bad"
    } else {
        "tilt"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recent::Log;
    use std::collections::BTreeMap;

    const E: Expected = Expected { damage: 50_000.0, frags: 1.0, win_rate: 50.0 };

    /// An ordinary battle no rule but the last one fits: rank 6 of 12, ratio 1.0, alive, 15 minutes, no log.
    fn row(win: bool) -> Row {
        Row {
            id: "20261211_120000".into(),
            start: "2026-12-11T12:00:00".into(),
            mode: "pvp".into(),
            version: "15.11".into(),
            map: "m".into(),
            ship: "1".into(),
            win,
            draw: false,
            duration: 900.0,
            damage: 50_000.0,
            xp: 1000.0,
            xpw: 1500.0,
            kills: 1,
            alive: true,
            life: 900.0,
            shots: 100,
            hits: 30,
            div: 1,
            kills_by: BTreeMap::new(),
            rank: 6,
            team_n: 12,
            left: [3, 3],
            lost7: [1, 1],
            account: None,
            region: None,
            name: None,
            log: Log::default(),
        }
    }

    #[test]
    #[ignore = "release gate p20-7"]
    fn audit_p20_ranked_bottom_scales_with_team_size() {
        let mut b = row(false);
        for (mode, size, first) in [("ranked", 6, 5), ("ranked", 7, 6), ("ranked", 12, 9), ("pvp", 6, 3), ("clan", 7, 4)] {
            b.mode = mode.into();
            b.team_n = size;
            for rank in 3..=size {
                b.rank = rank;
                b.win = false;
                assert_eq!(battle(&b, Some(&E)) == "fed", rank >= first, "{mode} {rank}/{size}");
                b.win = true;
                assert_eq!(battle(&b, Some(&E)) == "carried", rank >= first && rank > FEAST_RANK, "{mode} {rank}/{size}");
            }
        }
    }

    #[test]
    fn battle_rules_at_their_thresholds() {
        type Case = (&'static str, bool, fn(&mut Row));
        let cases: &[Case] = &[
            ("draw", false, |b| b.draw = true),
            ("miracle", true, |b| b.log.pmin = Some(0.10)),
            ("turned", true, |b| (b.log.pmin, b.rank) = (Some(0.30), 2)),
            ("win", true, |b| b.log.pmin = Some(0.30)), // rank 6: not turned
            ("hard_carry", true, |b| (b.rank, b.log.without) = (1, Some(0.35))),
            ("carry", true, |b| (b.rank, b.log.without) = (1, Some(0.36))),
            ("carry", true, |b| b.rank = 1),
            ("sudden_win", true, |b| (b.alive, b.life) = (false, 240.0)),
            ("sudden_win", true, |b| (b.alive, b.life, b.damage) = (false, 360.0, 29_999.0)),
            ("win", true, |b| (b.alive, b.life, b.damage) = (false, 360.0, 30_000.0)),
            ("steamroll", true, |b| (b.duration, b.left) = (630.0, [7, 2])),
            ("win", true, |b| (b.duration, b.left) = (631.0, [7, 2])),
            ("feast", true, |b| b.rank = 3),
            ("feast", true, |b| b.damage = 75_000.0),
            ("feast", true, |b| b.kills = 3),
            ("carried", true, |b| b.rank = 9),
            ("win", true, |b| b.rank = 8),
            ("carried", true, |b| b.damage = 24_999.0),
            ("easy", true, |b| b.log.without = Some(0.70)),
            ("easy", true, |b| b.log.pmin = Some(0.45)),
            ("win", true, |_| {}),
            ("thrown", false, |b| (b.log.pmax, b.rank) = (Some(0.85), 1)),
            ("tried", false, |b| b.rank = 2),
            ("instant", false, |b| (b.alive, b.life) = (false, 240.0)),
            ("sudden", false, |b| (b.alive, b.life, b.damage) = (false, 360.0, 29_999.0)),
            ("blame", false, |b| b.log.blame = true),
            ("steamrolled", false, |b| (b.duration, b.left) = (630.0, [2, 7])),
            ("collapse", false, |b| b.lost7 = [4, 1]),
            ("loss", false, |b| b.lost7 = [4, 2]),
            ("fed", false, |b| b.rank = 9),
            ("fed", false, |b| b.damage = 24_999.0),
            ("rigged", false, |b| b.log.without = Some(0.30)),
            ("dmg_loss", false, |b| b.damage = 75_000.0),
            ("helpless", false, |b| b.log.pmax = Some(0.55)),
            ("close", false, |b| b.log.late = Some(0.35)),
            ("close", false, |b| b.log.late = Some(0.65)),
            ("loss", false, |b| b.log.late = Some(0.66)),
            ("loss", false, |_| {}),
            // playing badly in a hopeless battle is on the player, not on the matchmaker
            ("fed", false, |b| (b.rank, b.log.without) = (10, Some(0.1))),
            // sunk in the first minutes and won anyway
            ("sudden_win", true, |b| (b.alive, b.life, b.rank) = (false, 120.0, 4)),
            // a comeback counts by the chance after the fourth minute only: a bad forecast alone is not one
            ("win", true, |b| (b.log.margin, b.log.pmin) = (Some(0.05), Some(0.4))),
        ];
        for (i, (want, win, set)) in cases.iter().enumerate() {
            let mut b = row(*win);
            set(&mut b);
            assert_eq!(battle(&b, Some(&E)), *want, "case {i}");
        }
        // without expected values the damage rules are skipped and a quick death counts as sudden
        let mut b = row(false);
        (b.alive, b.life, b.damage) = (false, 300.0, 500_000.0);
        assert_eq!(battle(&b, None), "sudden");
    }

    /// Battles from a string of `W`/`L`, a minute apart on one day, or on two days when `split` (in the middle).
    fn days(pattern: &str, split: bool) -> Vec<Row> {
        let n = pattern.len();
        pattern
            .chars()
            .enumerate()
            .map(|(i, c)| {
                let mut b = row(c == 'W');
                let d = if split && i >= n / 2 { 12 } else { 11 };
                b.start = format!("2026-12-{d}T12:{i:02}:00");
                b
            })
            .collect()
    }

    fn day_key(pattern: &str, split: bool, pr: Option<f64>, wo: Option<f64>) -> &'static str {
        let mut rows = days(pattern, split);
        rows.iter_mut().for_each(|b| b.log.without = wo);
        day(&rows.iter().collect::<Vec<_>>(), pr)
    }

    #[test]
    fn day_rules() {
        let p = Some(1200.0);
        assert_eq!(day_key("WL", false, p, None), "few");
        assert_eq!(day_key("WLLLLL", false, p, None), "streak_down");
        assert_eq!(day_key("LWWWWWWWW", false, p, None), "streak_up");
        assert_eq!(day_key("WWWL", false, Some(1550.0), None), "great");
        assert_eq!(day_key("WWWL", false, Some(1549.0), None), "carried");
        assert_eq!(day_key("WWWWLLLL", false, p, None), "sweet_then_sour");
        assert_eq!(day_key("LLLLWWWW", false, p, None), "warming_up");
        assert_eq!(day_key("WLWLWLW", false, p, None), "good"); // 57 %, under eight: no swing
        assert_eq!(day_key("WLWL", false, p, None), "even");
        assert_eq!(day_key("WLL", false, p, Some(0.44)), "rigged");
        assert_eq!(day_key("WLL", false, Some(1750.0), Some(0.46)), "tried"); // −8 % each: fair
        assert_eq!(day_key("WLL", false, Some(1100.0), None), "bad");
        assert_eq!(day_key("WLL", false, None, None), "tilt");
        // streaks only within one day
        assert_eq!(day_key("LLLLLW", true, p, None), "bad");
        assert_eq!(day_key("LWWWWWWWW", true, p, None), "carried");
    }

    #[test]
    fn a_losing_day_is_rigged_by_its_grid_cell() {
        let key = |rooms: [f64; 3]| {
            let mut rows = days("WLL", false);
            for (b, wo) in rows.iter_mut().zip(rooms) {
                b.log.without = Some(wo);
            }
            day(&rows.iter().collect::<Vec<_>>(), Some(1200.0))
        };
        // mean 0.453 (−9 %), which the old rule let pass: spread 23 %, leaning against (bias −0.49)
        assert_eq!(key([0.60, 0.38, 0.38]), "rigged");
        // as wide but both ways: not rigged, whatever the mean
        assert_eq!(key([0.95, 0.05, 0.40]), "bad");
    }

    #[test]
    fn ranked_bottom_count_uses_bottom_third() {
        assert_eq!(bottom_count("ranked", 6), 2);
        assert_eq!(bottom_count("ranked", 7), 2);
        assert_eq!(bottom_count("pvp", 12), 4);
        assert!(!is_bottom("ranked", 3, 6));
        assert!(!is_bottom("ranked", 4, 6));
        assert!(is_bottom("ranked", 5, 6));
        assert!(is_bottom("ranked", 6, 6));
        assert!(!is_bottom("ranked", 5, 7));
        assert!(is_bottom("ranked", 6, 7));
        assert!(is_bottom("ranked", 7, 7));
        assert!(!is_bottom("pvp", 8, 12));
        assert!(is_bottom("pvp", 9, 12));
        assert!(!is_bottom("ranked", 1, 0));
    }
}
