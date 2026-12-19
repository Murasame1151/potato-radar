//! 长期画像: what the recorded random battles say of the user over time (user, 2026-12-13, the sixth of "赛后分析
//! 还能分析什么": where he usually loses, which ships turn 逆风 rooms around, which maps go badly). From the rows
use super::Row;
use serde::Serialize;
use std::collections::BTreeMap;

/// A room is 逆风 when the forecast without the user's division is below this: a WG偏心率 of -10 % or worse, where
/// 胶着 ends.
const AGAINST: f64 = 0.45;
/// A ship is told from this many 逆风 rooms on, a map from this many battles; `TOLD` of each at most.
const ROOMS: u32 = 3;
const BATTLES: u32 = 4;
const TOLD: usize = 3;

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Portrait {
    /// Lost battles whose chance was logged, and how many of them were lost in the opening (the first five minutes),
    /// in the middle, in the end (the last fifth of the log): where the chance fell most.
    pub losses: u32,
    pub lost_in: [u32; 3],
    /// The ships that won the largest share of their 逆风 rooms, best first: (ship id, such rooms, won).
    pub turned: Vec<(String, u32, u32)>,
    /// The maps with the lowest share of wins, those under the user's share over all maps, worst first: (map, battles, won).
    pub maps: Vec<(String, u32, u32)>,
}

/// (key, battles, won) of every key, by the share won (highest first when `best_first`), ties to more battles.
fn tally<'a>(rows: impl Iterator<Item = (&'a str, bool)>, best_first: bool) -> Vec<(String, u32, u32)> {
    let mut by: BTreeMap<&str, (u32, u32)> = BTreeMap::new();
    for (key, win) in rows {
        let e = by.entry(key).or_default();
        (e.0, e.1) = (e.0 + 1, e.1 + u32::from(win));
    }
    let mut v: Vec<(String, u32, u32)> = by.into_iter().map(|(k, (n, won))| (k.to_owned(), n, won)).collect();
    // by share, then the one with more battles: it says more
    v.sort_by(|a, b| {
        let share = (u64::from(a.2) * u64::from(b.1)).cmp(&(u64::from(b.2) * u64::from(a.1)));
        (if best_first { share.reverse() } else { share }).then(b.1.cmp(&a.1))
    });
    v
}

pub fn portrait(rows: &[Row]) -> Portrait {
    let pvp: Vec<&Row> = rows.iter().filter(|r| r.mode == "pvp" && !r.draw).collect();
    let mut out = Portrait::default();
    for r in pvp.iter().filter(|r| !r.win) {
        let (Some(before), Some(p5), Some(late)) = (r.log.forecast(), r.log.p5, r.log.late) else { continue };
        // a lost battle ends at 0: what is left late in it is lost in the end
        let falls = [before - p5, p5 - late, late];
        let most = (0..3).max_by(|a, b| falls[*a].total_cmp(&falls[*b]).then(b.cmp(a))).unwrap_or(0);
        out.losses += 1;
        out.lost_in[most] += 1;
    }
    let against = pvp.iter().filter(|r| r.log.without.is_some_and(|w| w < AGAINST));
    out.turned = tally(against.map(|r| (r.ship.as_str(), r.win)), true).into_iter().filter(|s| s.1 >= ROOMS && s.2 > 0).take(TOLD).collect();
    let (n, won) = (pvp.len() as u32, pvp.iter().filter(|r| r.win).count() as u32);
    out.maps = tally(pvp.iter().map(|r| (r.map.as_str(), r.win)), false).into_iter().filter(|m| m.1 >= BATTLES && u64::from(m.2) * u64::from(n) < u64::from(won) * u64::from(m.1)).take(TOLD).collect();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row(ship: &str, map: &str, win: bool, chances: Option<[f64; 3]>, without: Option<f64>) -> Row {
        let [margin, p5, late] = chances.map_or([None; 3], |c| c.map(Some));
        serde_json::from_value(json!({ "id": "20261213_215811", "start": "", "mode": "pvp", "version": "15.11", "map": map, "ship": ship, "win": win, "draw": false, "duration": 900.0,
            "damage": 0.0, "xp": 0.0, "xpw": 0.0, "kills": 0, "alive": true, "life": 900.0, "shots": 0, "hits": 0, "div": 1, "kills_by": {}, "rank": 1, "team_n": 12, "left": [1, 1], "lost7": [0, 0],
            "margin": margin, "p5": p5, "late": late, "without": without }))
        .unwrap()
    }

    #[test]
    fn where_the_losses_were_lost() {
        let rows = [
            row("1", "a", false, Some([0.6, 0.2, 0.1]), None),  // fell 40 points in the first five minutes
            row("1", "a", false, Some([0.5, 0.45, 0.1]), None), // in the middle
            row("1", "a", false, Some([0.5, 0.6, 0.7]), None),  // thrown away at the end
            row("1", "a", false, Some([0.6, 0.3, 0.0]), None),  // as much in the opening as in the middle: the earlier
            row("1", "a", false, None, None),                    // not logged
            row("1", "a", true, Some([0.6, 0.2, 0.1]), None),   // won
        ];
        let p = portrait(&rows);
        assert_eq!((p.losses, p.lost_in), (4, [2, 1, 1]));
        let mut other = row("1", "a", false, Some([0.6, 0.2, 0.1]), None);
        other.mode = "cooperative".into();
        assert_eq!(portrait(&[other]), Portrait::default());
    }

    #[test]
    fn the_ships_that_turn_rooms_around_and_the_maps_that_go_badly() {
        let room = |ship: &str, map: &str, win: bool, without: f64| row(ship, map, win, None, Some(without));
        let mut rows = Vec::new();
        // ship 1: 2 of 3 逆风 rooms won; ship 2: 3 of 6; ship 3: 2 of 2, too few; ship 4: none of 3; ship 5 only in even rooms
        for (ship, n, won) in [("1", 3, 2), ("2", 6, 3), ("3", 2, 2), ("4", 3, 0)] {
            rows.extend((0..n).map(|k| room(ship, "even", k < won, 0.4)));
        }
        rows.extend((0..4).map(|_| room("5", "even", true, 0.5)));
        // 11 of 18 won so far. "bad": 1 of 4; "worse": 0 of 5; "few": 0 of 3, too few; "good": 4 of 4
        for (map, n, won) in [("bad", 4, 1), ("worse", 5, 0), ("few", 3, 0), ("good", 4, 4)] {
            rows.extend((0..n).map(|k| room("5", map, k < won, 0.5)));
        }
        let p = portrait(&rows);
        assert_eq!(p.turned, [("1".to_string(), 3, 2), ("2".to_string(), 6, 3)]);
        assert_eq!(p.maps, [("worse".to_string(), 5, 0), ("bad".to_string(), 4, 1)]);
    }
}
