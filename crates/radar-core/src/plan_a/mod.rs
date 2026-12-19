//! (default, no request beyond the stats the radar already fetches) and `Mode::Full` (adds clan and deep account
//! stats, fetched only as model inputs and never shown). The models are in the win module (radar_model_sys); this is
//! what the app hands them and keeps of them.
pub mod personal;
pub mod seat;

use radar_model_sys::{call, op, ForecastIn, Hyper, Info, Personal};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Full,
    #[default]
    NoApi,
}

impl Mode {
    /// `radar-cli serve --model full|noapi`.
    pub fn arg(self) -> &'static str {
        match self {
            Mode::Full => "full",
            Mode::NoApi => "noapi",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        [Mode::Full, Mode::NoApi].into_iter().find(|m| m.arg() == s)
    }

    /// The win module's number for it.
    pub fn index(self) -> u8 {
        match self {
            Mode::NoApi => 0,
            Mode::Full => 1,
        }
    }

    /// The win module has this mode's models.
    pub fn available(self) -> bool {
        call::<_, Info>(op::INFO, &()).is_some_and(|i| i.plan[self.index() as usize])
    }

    pub fn hyper(self) -> Hyper {
        call(op::HYPER, &self.index()).flatten().unwrap_or_default()
    }
}

/// The minute-5 model is worked out at this battle second (and a battle shorter than it teaches it nothing).
pub const M5_S: f64 = 300.0;

pub fn forecast(mode: Mode, view: &crate::battle::BattleView, session: &seat::Session, personal: Option<Personal>) -> Option<f64> {
    if view.allies.players.is_empty() || view.enemies.players.is_empty() {
        return None;
    }
    call(op::FORECAST, &ForecastIn { mode: mode.index(), view: seat::plan_view(view, session), personal }).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arena::parse_arena_bytes;
    use crate::battle;
    use crate::expected::{Expected, ExpectedMap};
    use crate::fetch::{Combat, RawPlayer, Status};
    use crate::game::Region;
    use crate::history::{PastBattle, PastPlayer};
    use crate::ships::Catalog;
    use std::collections::HashMap;

    #[test]
    fn forecast_generic_ignores_session_while_personal_keeps_it() {
        if !Mode::NoApi.available() {
            return;
        }
        let catalog = Catalog::load(None);
        let ship_id = "3248404240";
        let expected = ExpectedMap::from([(ship_id.to_string(), Expected { damage: 50_000.0, frags: 0.8, win_rate: 50.0 })]);
        let make_raw = |name: &str, id: &str| RawPlayer {
            name: name.into(),
            account_id: Some(id.into()),
            status: Status::Ready,
            overall: Combat { battles: 1000, wins: 550, damage: 50_000_000, frags: 1000, survived: 500 },
            solo: Combat { battles: 800, wins: 440, ..Default::default() },
            ships: HashMap::from([(ship_id.into(), Combat { battles: 50, wins: 28, damage: 2_500_000, frags: 50, survived: 25 })]),
            ..RawPlayer::new(name)
        };
        let arena = parse_arena_bytes(br#"{"vehicles":[{"id":1,"name":"me","relation":0,"shipId":3248404240},{"id":2,"name":"foe","relation":2,"shipId":3248404240}],"matchGroup":"pvp"}"#).unwrap();
        let view = battle::build(&arena, Region::Asia, vec![make_raw("me", "1"), make_raw("foe", "2")], &catalog, &expected);
        let sess = seat::Session::from_battles(
            &[PastBattle {
                id: "20261218_000000".into(),
                start_secs: 0,
                end_secs: 600,
                players: vec![PastPlayer { account: 1, ship: ship_id.into(), won: true, damage: Some(150_000) }],
            }],
            &expected,
        );
        assert!(sess.get(1).n == 1 && sess.get(1).dmg > 0.0);

        let p_with = forecast(Mode::NoApi, &view, &sess, None).unwrap();
        let p_none = forecast(Mode::NoApi, &view, &seat::Session::default(), None).unwrap();
        assert!((p_with - p_none).abs() < 1e-12, "generic forecast changed with session: {p_with} vs {p_none}");

        let personal = Personal::new(Mode::NoApi.hyper());
        let p_pers_with = forecast(Mode::NoApi, &view, &sess, Some(personal.clone())).unwrap();
        let p_pers_none = forecast(Mode::NoApi, &view, &seat::Session::default(), Some(personal)).unwrap();
        assert!((p_pers_with - p_pers_none).abs() > 1e-6, "personal forecast dropped session: {p_pers_with} vs {p_pers_none}");
    }

    #[test]
    fn forecast_returns_none_when_either_side_has_no_seats() {
        let catalog = Catalog::load(None);
        let personal = Some(Personal::new(Mode::NoApi.hyper()));
        for (json, name, empty_allies) in [
            (br#"{"vehicles":[{"id":1,"name":"me","relation":0,"shipId":3248404240}],"matchGroup":"pvp"}"#.as_slice(), "me", false),
            (br#"{"vehicles":[{"id":1,"name":"foe","relation":2,"shipId":3248404240}],"matchGroup":"pvp"}"#.as_slice(), "foe", true),
        ] {
            let arena = parse_arena_bytes(json).unwrap();
            let view = battle::build(&arena, Region::Asia, vec![RawPlayer::new(name)], &catalog, &ExpectedMap::default());
            assert_eq!(view.allies.players.is_empty(), empty_allies);
            assert_eq!(view.enemies.players.is_empty(), !empty_allies);
            assert!(forecast(Mode::NoApi, &view, &seat::Session::default(), None).is_none());
            assert!(forecast(Mode::NoApi, &view, &seat::Session::default(), personal.clone()).is_none());
        }
    }
}
