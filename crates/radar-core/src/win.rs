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
}
