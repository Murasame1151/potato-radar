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
    call(op::FORECAST, &ForecastIn { mode: mode.index(), view: seat::plan_view(view, session), personal }).flatten()
}
