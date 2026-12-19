//! Recent battles of the recording player: one `Row` per battle, taken from the results packet of its replay
//! (`digest`) and from what the app logged while it ran (`log`), kept in a file of our own because the game
//! deletes old replays (`store`); `summary` adds them up by day and by period, `verdict` gives each battle and
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub mod digest;
pub mod log;
pub mod portrait;
pub mod store;
pub mod summary;
pub mod verdict;

/// One battle as the recording player's row of the results packet has it. Random, ranked and clan battles are kept;
/// `summary_of` counts one mode at a time (`summary` counts `"pvp"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Row {
    /// The replay's name prefix, `yyyymmdd_hhmmss` in the machine's local time; the app's log of the battle has the same name.
    pub id: String,
    /// The same moment as `2026-12-12T02:55:30`.
    pub start: String,
    /// `matchGroup` of the arena block: "pvp", "ranked", "cooperative", ...
    pub mode: String,
    /// Client version, major and minor: "15.11".
    pub version: String,
    pub map: String,
    /// Ship id, a string as everywhere else (the keys of `ExpectedMap`).
    pub ship: String,
    pub win: bool,
    pub draw: bool,
    /// Battle length in seconds.
    pub duration: f64,
    pub damage: f64,
    /// Base experience without the winners' bonus (`raw_exp`).
    pub xp: f64,
    /// Base experience with the winners' 1.5 (`exp`): what the bots' cards and Vortex's `original_exp` show.
    pub xpw: f64,
    pub kills: u32,
    pub alive: bool,
    /// Seconds until sunk, or the battle length.
    pub life: f64,
    /// Main battery shells fired and hit, all shell types.
    pub shots: u32,
    pub hits: u32,
    /// Size of the player's division: 1 = solo.
    pub div: u8,
    /// Ships sunk by weapon: "main", "atba", "torpedo", "plane", "ram", "dbomb", "fire", "flood", or "other:<id>".
    pub kills_by: BTreeMap<String, u32>,
    /// Place by base experience (`xp`) in the player's own team, 1 = most.
    pub rank: u32,
    pub team_n: u32,
    /// Ships afloat at the end: the player's team, the other team.
    pub left: [u32; 2],
    /// Ships sunk in the first seven minutes: the player's team, the other team.
    pub lost7: [u32; 2],
    /// Recording player's account id, region, and in-game name; backfilled on sync for older rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<crate::game::Region>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(flatten)]
    pub log: Log,
}

/// What the app's own log of the battle adds (`live-log/<id>.jsonl`); all empty when the app was not running.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Log {
    /// The forecast before the battle, 0 to 1 (`win.margin` of the first line): made before the roster is read, so
    /// everyone counts as solo. `forecast` is what is shown.
    pub margin: Option<f64>,
    /// with 个人修正 when ticked. Rows stored before this existed lack it until the next sync reads their log again.
    #[serde(default)]
    pub pre: Option<f64>,
    /// The forecast with the player and his division replaced by average players of the same ships, and with them
    /// as they are (`live.own.without` / `.with` of the first frame that has `own`).
    pub without: Option<f64>,
    pub with: Option<f64>,
    /// Lowest and highest live chance from the fourth minute on (frames with `live.sec >= 240`): before that the
    /// live chance only repeats the forecast.
    pub pmin: Option<f64>,
    pub pmax: Option<f64>,
    /// The live chance four fifths into the logged frames.
    pub late: Option<f64>,
    /// The live chance five minutes in (the first frame with `live.sec >= 300`). Rows stored before this existed lack it.
    #[serde(default)]
    pub p5: Option<f64>,
    /// The app marked the player as the one to blame in some frame.
    #[serde(default)]
    pub blame: bool,
}

impl Log {
    /// 开局预判 (user, 2026-12-15: one number wherever it is shown).
    pub fn forecast(&self) -> Option<f64> {
        self.pre.or(self.margin)
    }
}
