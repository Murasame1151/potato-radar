//! 2026-12-12: "重新计算每个人对于他当前应该打出的伤害,低了多少", "隐藏战绩的玩家按服务器平均来算").
//!
//! A whole battle is worth the ship's server average times the player's own damage ratio on it; how much of it is due
//! by a given minute the win module says (radar_model_sys `op::DUE`).
use crate::expected::ExpectedMap;
use radar_model_sys::{call, op, DueIn, DueOut, Info, Thresholds};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;

pub use radar_model_sys::DueSeat as Seat;

/// A damage ratio below this counts as this: an idle account's 0.03 would make any hit a feat.
pub const FLOOR: f64 = 0.5;
/// Lower edges of the bands after the first: red, orange, yellow, green, blue, purple, deep purple, rainbow.
pub const CUTS: [f64; 7] = [0.4, 0.65, 0.85, 1.15, 1.5, 1.9, 2.5];
/// A player the blame mark is on shows no better than this band (orange).
pub const BLAMED: u8 = 1;

/// Account -> seat, from a battle as `serve` shows and logs it (`BattleView` as JSON). A ship the expected values do
/// not know has no seat.
pub fn seats(battle: &Value, expected: &ExpectedMap) -> HashMap<i64, Seat> {
    let mut out = HashMap::new();
    for (side, ally) in [("allies", true), ("enemies", false)] {
        for p in battle[side]["players"].as_array().into_iter().flatten() {
            let account = p["account_id"].as_str().and_then(|a| a.parse().ok()).or(p["account_id"].as_i64());
            let ship = &p["ship"];
            let id = ship["id"].as_str().map(str::to_owned).or(ship["id"].as_i64().map(|i| i.to_string()));
            let (Some(account), Some(avg)) = (account, id.and_then(|id| expected.get(&id)).map(|e| e.damage).filter(|d| *d > 0.0)) else { continue };
            // a clan battle is played on borrowed accounts: everyone is due his ship's server average
            let ratio = counted(p["ship_stats"]["damage_ratio_adj"].as_f64().filter(|_| battle["mode"] != "clan"));
            out.insert(account, Seat { whole: avg * ratio, ratio, class: ship["kind"].as_str().unwrap_or("Unknown").into(), tier: ship["tier"].as_i64().unwrap_or(0), ally });
        }
    }
    out
}

/// A damage ratio as it counts: at least `FLOOR`; 1 when the stats are hidden or missing, which is the server average.
pub fn counted(ratio: Option<f64>) -> f64 {
    ratio.map_or(1.0, |r| r.max(FLOOR))
}

/// 0 red .. 7 rainbow. The blame mark is the stricter judgement, so a blamed player shows no better than orange.
pub fn band(ratio: f64, blamed: bool) -> u8 {
    let band = CUTS.iter().filter(|c| ratio >= **c).count() as u8;
    if blamed { band.min(BLAMED) } else { band }
}

/// What judging a logged battle takes besides the log.
pub struct Ctx {
    pub expected: ExpectedMap,
    /// The thresholds of the live alerts, which `review` tells a finished battle's moments by.
    pub alerts: Option<Thresholds>,
}

impl Ctx {
    /// None without the live model or the expected values on disk.
    pub fn load(expected: &Path) -> Option<Self> {
        call::<_, Info>(op::INFO, &()).filter(|i| i.live)?;
        Some(Self { alerts: call::<_, Option<Thresholds>>(op::THRESHOLDS, &()).flatten(), expected: crate::expected::cached(expected).ok()? })
    }
}

/// Gives the players of a logged frame (`live.players`) their `due`, `ratio` and `band`: the settled frame by damage
/// and experience over the `minutes` the battle lasted (`due_xp` too), any other by the damage seen so far.
pub fn fill(players: &mut [Value], battle: &Value, ctx: &Ctx, minutes: f64, is_settled: bool) {
    let seats = seats(battle, &ctx.expected);
    let mut asked: Vec<(usize, DueIn)> = Vec::new();
    for (i, p) in players.iter().enumerate() {
        let Some(seat) = p["account"].as_i64().and_then(|a| seats.get(&a)) else { continue };
        let damage = p["damage"].as_f64().unwrap_or(0.0);
        let exact = p["exact"] == true;
        let credit = if exact { 0.0 } else { p["credit"].as_f64().unwrap_or(0.0) };
        let dealt = damage + credit;
        let xp = if is_settled { p["xp"].as_f64() } else { None };
        asked.push((i, DueIn { seat: seat.clone(), minute: minutes, settled: is_settled, exact, named: None, dealt, xp }));
    }
    let ins: Vec<DueIn> = asked.iter().map(|a| a.1.clone()).collect();
    let Some(outs) = call::<_, Vec<DueOut>>(op::DUE, &ins).filter(|o| o.len() == ins.len()) else { return };
    for ((i, _), out) in asked.iter().zip(outs) {
        let p = &mut players[*i];
        p["due"] = json!(out.due.round());
        if let Some(xp) = out.due_xp {
            p["due_xp"] = json!(xp.round());
        }
        let blamed = !p["blame"].is_null();
        (p["ratio"], p["band"]) = (json!(out.ratio), json!(band(out.ratio, blamed)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_stats_are_judged_by_the_server_average_and_idle_accounts_by_half_of_it() {
        let expected: ExpectedMap = crate::expected::parse(r#"{"data":{"1":{"average_damage_dealt":60000.0,"average_frags":0.8,"win_rate":50.0}}}"#).unwrap();
        let player = |account: &str, stats: Value| json!({"account_id": account, "status": "ready", "ship": {"id": "1", "kind": "Cruiser", "tier": 10}, "ship_stats": stats});
        let battle = json!({"allies": {"players": [player("7", Value::Null), player("8", json!({"damage_ratio_adj": 0.03}))]},
                            "enemies": {"players": [player("9", json!({"damage_ratio_adj": 1.4})), {"account_id": "10", "ship": {"id": "2"}}]}});
        let seats = seats(&battle, &expected);
        assert_eq!((seats[&7].whole, seats[&8].whole, seats[&9].whole.round(), seats.contains_key(&10)), (60000.0, 30000.0, 84000.0, false));
        assert!(seats[&7].ally && !seats[&9].ally);
        // the blame mark and the colour never contradict each other
        assert_eq!((band(0.39, false), band(1.0, false), band(2.5, false), band(1.6, true), band(0.2, true)), (0, 3, 7, BLAMED, 0));
    }

    #[test]
    fn audit_b18_25_a_settled_player_not_exact_keeps_his_credit() {
        let expected: ExpectedMap = crate::expected::parse(r#"{"data":{"1":{"average_damage_dealt":60000.0,"average_frags":0.8,"win_rate":50.0}}}"#).unwrap();
        let ctx = Ctx { expected, alerts: None };
        let seat_player = |account: &str| json!({"account_id": account, "status": "ready", "ship": {"id": "1", "kind": "Cruiser", "tier": 10}, "ship_stats": Value::Null});
        let battle = json!({
            "allies": {"players": [seat_player("1"), seat_player("2"), seat_player("3"), seat_player("4"), seat_player("5")]},
            "enemies": {"players": []}
        });
        let mut players = vec![
            json!({"account": 1, "damage": 25000, "credit": 20000, "exact": true}),
            json!({"account": 2, "damage": 25000, "credit": 20000, "exact": false}),
            json!({"account": 3, "damage": 25000, "credit": 20000}),
            json!({"account": 4, "damage": 25000, "credit": 0, "exact": true}),
            json!({"account": 5, "damage": 45000, "credit": 0, "exact": true}),
        ];
        fill(&mut players, &battle, &ctx, 14.0, true);
        assert!(players.iter().all(|p| p["due"].is_number() && p["ratio"].is_number()), "op::DUE did not populate settled due/ratio");
        assert_eq!((&players[0]["ratio"], &players[0]["band"]), (&players[3]["ratio"], &players[3]["band"]));
        assert_eq!((&players[1]["ratio"], &players[1]["band"]), (&players[4]["ratio"], &players[4]["band"]));
        assert_eq!((&players[2]["ratio"], &players[2]["band"]), (&players[4]["ratio"], &players[4]["band"]));
        let ratio_no_xp_exact = players[0]["ratio"].as_f64().unwrap();
        let ratio_no_xp_credit = players[1]["ratio"].as_f64().unwrap();
        assert!(ratio_no_xp_credit > ratio_no_xp_exact);

        let mut with_xp = vec![
            json!({"account": 1, "damage": 25000, "credit": 20000, "exact": true, "xp": 1200}),
            json!({"account": 2, "damage": 25000, "credit": 20000, "exact": false, "xp": 1200}),
            json!({"account": 3, "damage": 25000, "credit": 20000, "xp": 1200}),
            json!({"account": 4, "damage": 25000, "credit": 0, "exact": true, "xp": 1200}),
            json!({"account": 5, "damage": 45000, "credit": 0, "exact": true, "xp": 1200}),
        ];
        fill(&mut with_xp, &battle, &ctx, 14.0, true);
        assert!(with_xp.iter().all(|p| p["due_xp"].is_number()));
        assert_ne!(with_xp[0]["ratio"].as_f64().unwrap(), ratio_no_xp_exact);
        assert_ne!(with_xp[1]["ratio"].as_f64().unwrap(), ratio_no_xp_credit);
        assert_eq!((&with_xp[0]["ratio"], &with_xp[0]["band"]), (&with_xp[3]["ratio"], &with_xp[3]["band"]));
        assert_eq!((&with_xp[1]["ratio"], &with_xp[1]["band"]), (&with_xp[4]["ratio"], &with_xp[4]["band"]));
        assert_eq!((&with_xp[2]["ratio"], &with_xp[2]["band"]), (&with_xp[4]["ratio"], &with_xp[4]["band"]));
    }
}
