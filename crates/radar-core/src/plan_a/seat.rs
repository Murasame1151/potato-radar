//! as the radar has them, the ShipTool table and ship_specs.json, and the battles of the last 90 minutes.

use crate::battle::{BattleView, PlayerView};
use crate::expected::ExpectedMap;
use crate::fetch::{ClanInfo, Status};
use crate::history::{self, PastBattle};
use crate::rating;
use crate::shiptool::Table;
use radar_model_sys::{PlanView, SeatPlayer};
use std::collections::HashMap;
use std::path::Path;
use std::sync::OnceLock;

pub use radar_model_sys::{SessionStat, ShipSpec};

pub struct ShipSpecs(HashMap<String, ShipSpec>);

impl ShipSpecs {
    pub fn bundled() -> &'static Self {
        static SPECS: OnceLock<ShipSpecs> = OnceLock::new();
        SPECS.get_or_init(|| ShipSpecs(serde_json::from_str(include_str!("../../resources/ship_specs.json")).expect("bundled ship_specs.json")))
    }

    pub fn get(&self, ship_id: &str) -> Option<&ShipSpec> {
        self.0.get(ship_id)
    }
}

#[derive(Debug, Clone, Default)]
pub struct Session(HashMap<i64, SessionStat>);

impl Session {
    pub fn get(&self, account: i64) -> SessionStat {
        self.0.get(&account).copied().unwrap_or(SessionStat::NONE)
    }

    pub fn from_battles(battles: &[PastBattle], expected: &ExpectedMap) -> Self {
        let mut acc: HashMap<i64, (i64, f64, f64)> = HashMap::new();
        for b in battles {
            for p in &b.players {
                if p.account <= 0 {
                    continue;
                }
                let dmg_r = match (p.damage, expected.get(&p.ship)) {
                    (Some(d), Some(e)) if e.damage > 0.0 => (d as f64 / e.damage - 1.0).clamp(-1.5, 2.5),
                    _ => 0.0,
                };
                let entry = acc.entry(p.account).or_default();
                entry.0 += 1;
                entry.1 += if p.won { 1.0 } else { 0.0 };
                entry.2 += dmg_r;
            }
        }
        Self(acc.into_iter().map(|(id, (n, wins, dmg))| (id, SessionStat { n, wr: wins / n as f64, dmg: dmg / n as f64 })).collect())
    }

    /// Reads the user's `live-log/*.jsonl` and `history-results.json` for battles that started within 5,400 s
    /// before `battle_date_time` and ended before it.
    pub fn from_history(log_dir: &Path, results_cache: &Path, expected: &ExpectedMap, battle_date_time: &str) -> Self {
        let Some(before_secs) = history::parse_battle_time(battle_date_time) else { return Self::default() };
        Self::from_battles(&history::recent_battles(log_dir, results_cache, before_secs, 5_400), expected)
    }
}

/// Extra inputs required only in `Mode::Full` (clan ladder metadata and current battle timestamp).
#[derive(Debug, Clone, Default)]
pub struct FullInputs {
    pub clans: HashMap<i64, ClanInfo>,
    pub now_utc: f64,
}

impl FullInputs {
    pub fn wire(&self) -> radar_model_sys::FullInputs {
        radar_model_sys::FullInputs { clans: self.clans.iter().map(|(id, c)| (*id, c.clone())).collect(), now_utc: self.now_utc }
    }
}

fn seat_player(p: &PlayerView, ally: bool, shiptool: &Table, specs: &ShipSpecs) -> SeatPlayer {
    let i = &p.inputs;
    let status = match p.status {
        Status::Ready => 0,
        Status::Hidden => 1,
        Status::NotFound => 2,
        Status::Bot => 3,
        Status::Unavailable => 4,
    };
    let wins = |o: &crate::battle::Overall| i.overall_wins.map(|w| (w, o.battles));
    SeatPlayer {
        ally,
        name: p.name.clone(),
        account_id: p.account_id.clone(),
        is_self: p.is_self,
        ship_id: p.ship.id.clone(),
        tier: p.ship.tier,
        kind: p.ship.kind.clone(),
        status,
        afk_account: p.flags.afk_account,
        overall: p.overall.as_ref().map(|o| (o.battles, o.pr, o.avg_tier)),
        score: p.score,
        ship_stats: p.ship_stats.as_ref().map(|s| (s.battles, s.win_rate_adj, s.damage_ratio_adj, s.frags_ratio_adj)),
        wr: p.overall.as_ref().and_then(wins).map(|(w, b)| rating::padded_win_rate(w as f64, b)),
        level: p.overall.as_ref().and_then(wins).and_then(|(w, b)| rating::level(w, b)),
        band_wr: i.band_wr,
        solo_wr: i.solo_wr,
        div_wr: i.div_wr,
        ship_str: i.ship_str,
        wr_raw: i.wr_raw,
        survival_rate: i.survival_rate,
        dmg_ratio: i.dmg_ratio,
        frags_ratio: i.frags_ratio,
        clan: i.clan.clone(),
        deep: i.deep.clone(),
        shiptool: shiptool.ships.get(&p.ship.id).copied(),
        spec: specs.get(&p.ship.id).cloned(),
    }
}

pub fn plan_view(view: &BattleView, session: &Session) -> PlanView {
    static TABLE: OnceLock<Table> = OnceLock::new();
    let shiptool = TABLE.get_or_init(|| crate::shiptool::load(None));
    let specs = ShipSpecs::bundled();
    let players: Vec<SeatPlayer> = [(&view.allies.players, true), (&view.enemies.players, false)].into_iter().flat_map(|(ps, ally)| ps.iter().map(move |p| seat_player(p, ally, shiptool, specs))).collect();
    PlanView { session: session.0.iter().map(|(a, s)| (*a, *s)).collect(), players }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::expected::Expected;

    #[test]
    fn session_90m_from_history() {
        let dir = std::env::temp_dir().join(format!("potato-radar-s90-{}", std::process::id()));
        let logs = dir.join("live-log");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&logs).unwrap();

        let ship = "3248404240";
        let expected = ExpectedMap::from([(ship.to_string(), Expected { damage: 50_000.0, frags: 0.8, win_rate: 50.0 })]);
        let write_log = |id: &str, dmg1: i64, dmg2: i64| {
            let b = serde_json::json!({
                "battle": {
                    "allies": {"players": [{"account_id": "101", "ship": {"id": ship}}]},
                    "enemies": {"players": [{"account_id": "202", "ship": {"id": ship}}]}
                }
            });
            let f = serde_json::json!({
                "clock": 100.0,
                "live": {"sec": 600, "players": [{"account": 101, "damage": dmg1}, {"account": 202, "damage": dmg2}]}
            });
            std::fs::write(logs.join(format!("{id}.jsonl")), format!("{b}\n{f}\n")).unwrap();
        };

        // Current battle starts at 2026-12-12 12:00:00
        // 1) 11:10:00 + 600s = 11:20:00 (within 5400s, ended before 12:00) -> included
        write_log("20261212_111000", 100_000, 10_000); // ally 101 won (ratio 2.0 -> +1.0), enemy 202 lost (ratio 0.2 -> -0.8)
        // 2) 11:50:00 + 900s = 12:05:00 (still running at 12:00) -> excluded
        write_log("20261212_115000", 50_000, 50_000);
        // 3) 10:00:00 + 600s (more than 5400s before 12:00) -> excluded
        write_log("20261212_100000", 50_000, 50_000);
        // 4) 10:40:00 + 500s = 10:48:20 (80 min before 12:00, within 5400s) -> included, huge dmg clipped to 2.5
        write_log("20261212_104000", 500_000, 0);

        let results = dir.join("history-results.json");
        std::fs::write(
            &results,
            serde_json::json!({
                "20261212_111000": {"result": "win", "duration": 600},
                "20261212_115000": {"result": "win", "duration": 900},
                "20261212_100000": {"result": "loss", "duration": 600},
                "20261212_104000": {"result": "loss", "duration": 500}
            })
            .to_string(),
        )
        .unwrap();

        let sess = Session::from_history(&logs, &results, &expected, "12.12.2026 12:00:00");
        std::fs::remove_dir_all(&dir).unwrap();

        let s101 = sess.get(101);
        assert_eq!(s101.n, 2);
        assert!((s101.wr - 0.5).abs() < 1e-9);
        assert!((s101.dmg - (1.0 + 2.5) / 2.0).abs() < 1e-9);

        let s202 = sess.get(202);
        assert_eq!(s202.n, 2);
        assert!((s202.wr - 0.5).abs() < 1e-9);
        assert!((s202.dmg - (-0.8 + -1.0) / 2.0).abs() < 1e-9);

        assert_eq!(sess.get(999), SessionStat::NONE);
    }
}
