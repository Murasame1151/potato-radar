//! by the win module (radar_model_sys); here is what it is handed: every player as the models see him.
use crate::battle::{BattleView, PlayerView};
use crate::fetch::Status;
use crate::rating;
use radar_model_sys::{call, op};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};

pub use radar_model_sys::Token;

#[derive(Debug, Clone, Default, Serialize)]
pub struct WinProbability {
    pub margin: Option<f64>,
}

/// One player as the models see him. `vals`: None = unknown (hidden profile, bot, new ship).
pub fn token(p: &PlayerView, ally: bool) -> Token {
    let ready = p.status == Status::Ready;
    let mut vals = BTreeMap::new();
    // the three inputs of 2026-12-12; the ship's strength is known for a hidden profile too
    let i = &p.inputs;
    for (k, v) in [("band_wr", i.band_wr), ("solo_wr", i.solo_wr), ("div_wr", i.div_wr), ("ship_str", i.ship_str), ("ship_std", i.ship_std)] {
        vals.insert(k.into(), v);
    }
    if let (true, Some(o)) = (ready, &p.overall) {
        vals.insert("log_battles".into(), Some((o.battles as f64).ln_1p()));
        // padded like the scores (50 for an account in its first random battle, not the 0 % the row shows)
        vals.insert("wr".into(), Some(rating::padded_win_rate(o.win_rate / 100.0 * o.battles as f64, o.battles)));
        // the shown values are not capped, the models never saw anything far beyond the cap
        vals.insert("pr".into(), o.pr.map(|v| v.min(rating::SCORE_CAP)));
        vals.insert("avg_tier".into(), o.avg_tier);
        vals.insert("score".into(), p.score.map(|v| v.min(rating::SCORE_CAP)));
        if let Some(s) = &p.ship_stats {
            vals.insert("ship_log_battles".into(), Some((s.battles as f64).ln_1p()));
            vals.insert("ship_wr".into(), s.win_rate_adj);
            vals.insert("ship_dmg".into(), s.damage_ratio_adj);
            vals.insert("ship_frags".into(), s.frags_ratio_adj);
        }
    }
    Token {
        ally: ally as u8 as f64,
        me: p.is_self as u8 as f64,
        tier: p.ship.tier as f64,
        cls: p.ship.kind.clone(),
        bot: (p.status == Status::Bot) as u8 as f64,
        hidden: !ready as u8 as f64,
        afk: p.flags.afk_account as u8 as f64,
        in_div: 0.0,
        vals,
    }
}

/// Who is in a division, by account, once the roster is known (`live::Decoder::in_division`); everyone else is solo.
pub fn set_divisions(players: &mut Players, in_division: &HashMap<i64, bool>) {
    for (account, token) in players.iter_mut() {
        token.in_div = account.and_then(|a| in_division.get(&a).copied()).unwrap_or(false) as u8 as f64;
    }
}

/// Everyone in the battle with his account.
pub type Players = Vec<(Option<i64>, Token)>;

pub fn players(view: &BattleView) -> Players {
    let side = |ps: &[PlayerView], ally| ps.iter().map(|p| (p.account_id.as_deref().and_then(|id| id.parse().ok()), token(p, ally))).collect::<Vec<_>>();
    [side(&view.allies.players, true), side(&view.enemies.players, false)].concat()
}

/// Whether the view is a clan battle's (`matchGroup`).
pub fn clan(view: &BattleView) -> bool {
    view.mode == "clan"
}

/// A clan battle's roster as the models read it: everyone the same, a profile nobody can see. The accounts are
/// borrowed, so their numbers say nothing of who is playing (user, 2026-12-17: "假设每个人都是一样的，标注玩家，只靠
/// 实时胜率来预判"); the rows keep showing them. Any other battle's roster as it is.
pub fn alike(view: &BattleView) -> std::borrow::Cow<'_, BattleView> {
    if !clan(view) {
        return std::borrow::Cow::Borrowed(view);
    }
    let mut view = view.clone();
    for p in view.allies.players.iter_mut().chain(&mut view.enemies.players) {
        if p.status != Status::Bot {
            p.status = Status::Hidden;
        }
        (p.overall, p.ship_stats, p.score, p.score_band, p.seen, p.ranked) = (None, None, None, None, None, None);
        (p.flags, p.inputs) = Default::default();
    }
    std::borrow::Cow::Owned(view)
}

/// `map` is the arena's mapName without the `spaces/` prefix. Empty without the model.
pub fn predict(view: &BattleView, map: &str) -> WinProbability {
    let toks: Vec<Token> = players(view).into_iter().map(|p| p.1).collect();
    WinProbability { margin: call::<_, Option<f64>>(op::MARGIN, &(toks, map.to_owned())).flatten() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_account_without_battles_counts_as_fifty_percent() {
        let catalog = crate::ships::Catalog::load(None);
        let raw = crate::fetch::RawPlayer { status: Status::Ready, ..crate::fetch::RawPlayer::new("first battle") };
        let view = crate::battle::player_view(raw, catalog.get("3248404240"), false, &catalog, &Default::default());
        assert_eq!(view.overall.as_ref().unwrap().win_rate, 0.0); // what the row shows
        assert_eq!(token(&view, true).get("wr"), Some(50.0));
    }

    #[test]
    fn in_a_clan_battle_the_models_read_everyone_alike() {
        let catalog = crate::ships::Catalog::load(None);
        let fought = crate::fetch::Combat { battles: 3000, wins: 1900, damage: 200_000_000, frags: 3000, survived: 1500 };
        let built = |group: &str| {
            let vehicles: Vec<String> = (1..=4).map(|i| format!(r#"{{"id":{i},"name":"P{i}","relation":{},"shipId":3248404240}}"#, if i <= 2 { 1 } else { 2 })).collect();
            let arena = crate::arena::parse_arena_bytes(format!(r#"{{"vehicles":[{}],"matchGroup":"{group}","playersPerTeam":7}}"#, vehicles.join(",")).as_bytes()).unwrap();
            let raws = arena.vehicles.iter().map(|v| crate::fetch::RawPlayer { status: Status::Ready, overall: fought, ships: HashMap::from([("3248404240".to_string(), fought)]), ..crate::fetch::RawPlayer::new(&v.name) }).collect();
            crate::battle::build(&arena, crate::game::Region::Asia, raws, &catalog, &Default::default())
        };
        assert!(matches!(alike(&built("ranked")), std::borrow::Cow::Borrowed(_)));
        let shown = built("clan");
        let read = alike(&shown);
        // the rows keep their numbers; the models' copy has none, and one player's token differs from another's by his ship alone
        assert!(shown.allies.players[0].overall.is_some());
        for (_, t) in players(&read) {
            assert_eq!((t.hidden, t.afk), (1.0, 0.0));
            assert!(t.vals.values().all(Option::is_none), "{:?}", t.vals);
        }
    }
}
