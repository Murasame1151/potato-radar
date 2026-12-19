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
        div_battles: i.div_battles,
        ship_str: i.ship_str,
        wr_raw: i.wr_raw,
        survival_rate: i.survival_rate,
        dmg_ratio: i.dmg_ratio,
        frags_ratio: i.frags_ratio,
        clan: i.clan.clone(),
        deep: i.deep.clone(),
        // a test ship is read as its stand-in (`battle::stand_ins`)
        shiptool: shiptool.ships.get(p.ship.stand_in.as_ref().unwrap_or(&p.ship.id)).copied(),
        spec: specs.get(p.ship.stand_in.as_ref().unwrap_or(&p.ship.id)).cloned(),
    }
}

/// The bundled ShipTool table.
fn shiptool() -> &'static Table {
    static TABLE: OnceLock<Table> = OnceLock::new();
    TABLE.get_or_init(|| crate::shiptool::load(None))
}

/// The bundled ship catalog (`ships.json`), cached for `logged`.
fn bundled_catalog() -> &'static crate::ships::Catalog {
    static CAT: OnceLock<crate::ships::Catalog> = OnceLock::new();
    CAT.get_or_init(|| crate::ships::Catalog::load(None))
}

/// Where the seats of battle `id` are kept when its log has none: looked up afterwards (`keep`).
fn kept(data: &Path, id: &str) -> Option<std::path::PathBuf> {
    history::is_id(id).then(|| data.join("seats").join(format!("{id}.json.gz")))
}

/// Keeps the seats of a battle whose log has none (played without this program, or logged before 2026-12-17), as
/// they were looked up afterwards for the personal correction. Written beside and swapped in.
pub fn keep(data: &Path, id: &str, view: &PlanView) -> anyhow::Result<()> {
    let Some(file) = kept(data, id) else { anyhow::bail!("无效的对局编号: {id}"); };
    let dir = file.parent().unwrap_or(data);
    if !crate::own::under(data, dir) {
        anyhow::bail!("{} 不是本程序的目录", dir.display());
    }
    std::fs::create_dir_all(dir)?;
    let mut buf = Vec::new();
    let mut gz = flate2::write::GzEncoder::new(&mut buf, flate2::Compression::default());
    serde_json::to_writer(&mut gz, view)?;
    gz.finish()?;
    crate::cache::replace(&file, buf)?;
    Ok(())
}

/// `(ally, name, ship_id) -> stand_in` from the battle's first log line (`battle::stand_ins`), when logged.
fn logged_stand_ins(battle: &serde_json::Value) -> HashMap<(bool, String, String), String> {
    let mut out = HashMap::new();
    for (side, ally) in [("allies", true), ("enemies", false)] {
        for p in battle[side]["players"].as_array().into_iter().flatten() {
            let Some(name) = p["name"].as_str() else { continue };
            let Some(ship_id) = p["ship"]["id"].as_str() else { continue };
            let Some(stand_in) = p["ship"]["stand_in"].as_str() else { continue };
            out.insert((ally, name.to_owned(), ship_id.to_owned()), stand_in.to_owned());
        }
    }
    out
}

/// The seats of battle `id` in the data folder `data`, with the ship tables put back: what the models were given of
/// its players while it was played (`history::seats`, from the battle's log), else what was looked up of them
/// afterwards (`keep`). None when neither is there: the battle teaches the personal correction nothing until then.
pub fn logged(data: &Path, id: &str) -> Option<PlanView> {
    let kept_path = kept(data, id)?;
    let logs = data.join("live-log");
    let looked_up = || serde_json::from_reader(flate2::read::GzDecoder::new(std::fs::File::open(&kept_path).ok()?)).ok();
    let from_log = crate::history::seats(&logs, id);
    let has_log_seats = from_log.is_some();
    let mut view = from_log.or_else(looked_up)?;
    let battle = crate::history::first_battle(&logs, id);
    let stand_ins = battle.as_ref().map(logged_stand_ins).unwrap_or_default();
    let table = shiptool();
    let specs = ShipSpecs::bundled();
    if has_log_seats && battle.is_some() {
        for p in &mut view.players {
            let by = stand_ins.get(&(p.ally, p.name.clone(), p.ship_id.clone())).map(String::as_str).unwrap_or(&p.ship_id);
            (p.shiptool, p.spec) = (table.ships.get(by).copied(), specs.get(by).cloned());
        }
        return Some(view);
    }
    let extra: Option<HashMap<String, crate::ships::CatalogShip>> = std::fs::read_to_string(data.join("ships-extra.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok());
    let in_catalog = |ship_id: &str| {
        bundled_catalog().tier(ship_id).is_some_and(|t| t > 0)
            || extra.as_ref().and_then(|m| m.get(ship_id)).is_some_and(|s| s.tier > 0)
    };
    let known = |ship_id: &str| table.ships.contains_key(ship_id) || specs.get(ship_id).is_some();
    let fallback: Vec<(bool, u8, String, String)> = view
        .players
        .iter()
        .filter(|p| known(&p.ship_id))
        .map(|p| (p.ally, p.tier, p.kind.clone(), p.ship_id.clone()))
        .collect();
    for p in &mut view.players {
        let by = stand_ins
            .get(&(p.ally, p.name.clone(), p.ship_id.clone()))
            .map(String::as_str)
            .or_else(|| {
                (!in_catalog(&p.ship_id) && !known(&p.ship_id)).then(|| {
                    fallback
                        .iter()
                        .find(|(a, t, k, _)| *a != p.ally && *t == p.tier && *k == p.kind)
                        .or_else(|| fallback.iter().find(|(_, t, k, _)| *t == p.tier && *k == p.kind))
                        .map(|(_, _, _, s)| s.as_str())
                })?
            })
            .unwrap_or(&p.ship_id);
        (p.shiptool, p.spec) = (table.ships.get(by).copied(), specs.get(by).cloned());
    }
    Some(view)
}

pub fn plan_view(view: &BattleView, session: &Session) -> PlanView {
    let shiptool = shiptool();
    let specs = ShipSpecs::bundled();
    let players: Vec<SeatPlayer> = [(&view.allies.players, true), (&view.enemies.players, false)].into_iter().flat_map(|(ps, ally)| ps.iter().map(move |p| seat_player(p, ally, shiptool, specs))).collect();
    let mut session: Vec<_> = session.0.iter().map(|(a, s)| (*a, *s)).collect();
    session.sort_by_key(|(account, _)| *account); // the log keeps this: the same battle, the same line
    PlanView { session, players }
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

    #[test]
    fn logged_restores_stand_in_shiptool_and_spec() {
        let dir = std::env::temp_dir().join(format!("potato-radar-seat-logged-{}", std::process::id()));
        let logs = dir.join("live-log");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&logs).unwrap();

        let stand_in = "3319740400";
        let want_st = shiptool().ships.get(stand_in).copied().expect("stand-in in shiptool");
        let want_spec = ShipSpecs::bundled().get(stand_in).cloned().expect("stand-in in specs");

        // 1) Logged battle: stand_in is recorded on battle.allies.players[].ship.stand_in
        let test_seat = SeatPlayer { ally: true, name: "Tester".into(), ship_id: "9999000001".into(), tier: 10, kind: "Cruiser".into(), ..Default::default() };
        let opp_seat = SeatPlayer { ally: false, name: "Enemy".into(), ship_id: stand_in.into(), tier: 10, kind: "Cruiser".into(), ..Default::default() };
        let view = PlanView { players: vec![test_seat.clone(), opp_seat.clone()], session: Vec::new() };
        let first = serde_json::json!({
            "battle": {
                "allies": { "players": [{ "name": "Tester", "ship": { "id": "9999000001", "stand_in": stand_in } }] },
                "enemies": { "players": [{ "name": "Enemy", "ship": { "id": stand_in } }] }
            },
            "seats": view
        });
        std::fs::write(logs.join("20261218_110000.jsonl"), format!("{first}\n")).unwrap();
        let reloaded = logged(&dir, "20261218_110000").unwrap();
        assert_eq!(reloaded.players[0].shiptool, Some(want_st));
        assert_eq!(reloaded.players[0].spec.as_ref().map(|s| s.hull_top_hp), Some(want_spec.hull_top_hp));

        // 2) Kept seats (no live-log): falls back to matching known ship of same (tier, kind), preferring opposite side
        keep(&dir, "20261218_120000", &view).unwrap();
        let reloaded_kept = logged(&dir, "20261218_120000").unwrap();
        assert_eq!(reloaded_kept.players[0].shiptool, Some(want_st));
        assert_eq!(reloaded_kept.players[0].spec.as_ref().map(|s| s.hull_top_hp), Some(want_spec.hull_top_hp));

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn review_c10_4_logged_does_not_fabricate_stand_in_for_catalog_ship() {
        let dir = std::env::temp_dir().join(format!("potato-radar-review-c10-4-{}", std::process::id()));
        let logs = dir.join("live-log");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&logs).unwrap();

        let cordillera = "3247387984";
        let victoria_b = "3331274160";
        assert!(!shiptool().ships.contains_key(cordillera));
        assert!(ShipSpecs::bundled().get(cordillera).is_none());
        assert!(shiptool().ships.contains_key(victoria_b));
        assert!(ShipSpecs::bundled().get(victoria_b).is_some());

        let ally_seat = SeatPlayer { ally: true, name: "Ally".into(), ship_id: cordillera.into(), tier: 9, kind: "Battleship".into(), ..Default::default() };
        let enemy_seat = SeatPlayer { ally: false, name: "Enemy".into(), ship_id: victoria_b.into(), tier: 9, kind: "Battleship".into(), ..Default::default() };
        let view = PlanView { players: vec![ally_seat, enemy_seat.clone()], session: Vec::new() };

        // Case A: logged battle with no stand_in recorded for Cordillera
        let first = serde_json::json!({
            "battle": {
                "allies": { "players": [{ "name": "Ally", "ship": { "id": cordillera } }] },
                "enemies": { "players": [{ "name": "Enemy", "ship": { "id": victoria_b } }] }
            },
            "seats": view
        });
        std::fs::write(logs.join("20261218_130000.jsonl"), format!("{first}\n")).unwrap();
        let reloaded_log = logged(&dir, "20261218_130000").unwrap();
        assert_eq!(reloaded_log.players[0].shiptool, None);
        assert!(reloaded_log.players[0].spec.is_none());
        assert!(reloaded_log.players[1].shiptool.is_some());
        assert!(reloaded_log.players[1].spec.is_some());

        // Case B: kept seats (no live-log) for bundled catalog ship Cordillera
        keep(&dir, "20261218_130100", &view).unwrap();
        let reloaded_kept = logged(&dir, "20261218_130100").unwrap();
        assert_eq!(reloaded_kept.players[0].shiptool, None);
        assert!(reloaded_kept.players[0].spec.is_none());

        // Case C: kept seats (no live-log) for official ship added in ships-extra.json
        let extra_ship = "9999000099";
        std::fs::write(
            dir.join("ships-extra.json"),
            serde_json::json!({ (extra_ship): { "name_en-us": "ExtraBB", "nation": "usa", "tier": 9, "type": "Battleship" } }).to_string(),
        )
        .unwrap();
        let extra_seat = SeatPlayer { ally: true, name: "AllyExtra".into(), ship_id: extra_ship.into(), tier: 9, kind: "Battleship".into(), ..Default::default() };
        let extra_view = PlanView { players: vec![extra_seat, enemy_seat], session: Vec::new() };
        keep(&dir, "20261218_130200", &extra_view).unwrap();
        let reloaded_extra = logged(&dir, "20261218_130200").unwrap();
        assert_eq!(reloaded_extra.players[0].shiptool, None);
        assert!(reloaded_extra.players[0].spec.is_none());

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn seat_rejects_unvalidated_battle_ids() {
        let dir = std::env::temp_dir().join(format!("potato-radar-seat-bad-id-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("seats")).unwrap();

        let view = PlanView {
            players: vec![SeatPlayer { ally: true, name: "Decoy".into(), ..Default::default() }],
            session: Vec::new(),
        };
        let mut gz = flate2::write::GzEncoder::new(std::fs::File::create(dir.join("x.json.gz")).unwrap(), flate2::Compression::default());
        serde_json::to_writer(&mut gz, &view).unwrap();
        gz.finish().unwrap();
        let before = std::fs::read(dir.join("x.json.gz")).unwrap();

        let updated = PlanView {
            players: vec![SeatPlayer { ally: true, name: "Changed".into(), ..Default::default() }],
            session: Vec::new(),
        };
        for bad in ["../x", r"..\x", r"\\host\share\x", r"C:\x", "CON", ""] {
            assert_eq!(kept(&dir, bad), None, "{bad}");
            assert!(logged(&dir, bad).is_none(), "{bad}");
            assert!(keep(&dir, bad, &updated).is_err(), "{bad}");
        }
        assert_eq!(std::fs::read(dir.join("x.json.gz")).unwrap(), before);
        assert_eq!(std::fs::read_dir(dir.join("seats")).unwrap().count(), 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn keep_does_not_use_fixed_tmp_name() {
        let dir = std::env::temp_dir().join(format!("potato-radar-seat-tmp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("seats").join("20261218_120000.json.tmp")).unwrap();
        let view = PlanView {
            players: vec![SeatPlayer { ally: true, name: "Tester".into(), ..Default::default() }],
            session: Vec::new(),
        };
        keep(&dir, "20261218_120000", &view).unwrap();
        assert_eq!(logged(&dir, "20261218_120000").unwrap().players[0].name, "Tester");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn keep_refuses_junction_seats_dir() {
        let dir = std::env::temp_dir().join(format!("potato-radar-seat-junc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (outside, data) = (dir.join("outside"), dir.join("data"));
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        crate::own::junction(&data.join("seats"), &outside).unwrap();

        let view = PlanView {
            players: vec![SeatPlayer { ally: true, name: "Tester".into(), ..Default::default() }],
            session: Vec::new(),
        };
        assert!(keep(&data, "20261218_120000", &view).is_err());
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
