//! The version-1 payload of feed operation 11.
use crate::{wire, Wire, WireVec};
use alloc::{string::String, vec::Vec};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum J04Source {
    Live = 0,
    ImportedReplay = 1,
}

impl Wire for J04Source {
    fn put(&self, w: &mut WireVec<u8>) {
        (*self as u8).put(w);
    }

    fn take(r: &mut &[u8]) -> Option<Self> {
        match u8::take(r)? {
            0 => Some(Self::Live),
            1 => Some(Self::ImportedReplay),
            _ => None,
        }
    }
}

/// The original arena metadata, before any classification from results.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct J04Mode {
    pub match_group: Option<String>,
    pub game_type: Option<String>,
    pub scenario: Option<String>,
    pub players_per_team: Option<u64>,
}
wire!(J04Mode { match_group, game_type, scenario, players_per_team });

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct J04Time {
    pub arrival_ms: u32,
    pub battle_sec: Option<i64>,
    pub seq: u64,
}
wire!(J04Time { arrival_ms, battle_sec, seq });

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct J04Position {
    pub x: f64,
    pub z: f64,
    pub at: J04Time,
}
wire!(J04Position { x, z, at });

/// A zero-based index into the corresponding FrameIn.players.
pub type J04Seat = u32;

#[derive(Clone, Debug, PartialEq)]
pub struct J04Ship {
    pub seat: J04Seat,
    pub visible: Option<bool>,
    pub position: Option<J04Position>,
}
wire!(J04Ship { seat, visible, position });

#[derive(Clone, Debug, PartialEq)]
pub struct J04Zone {
    pub id: i64,
    pub center: Option<(f64, f64)>,
    pub radius: Option<f64>,
}
wire!(J04Zone { id, center, radius });

#[derive(Clone, Debug, Default, PartialEq)]
pub struct J04Rules {
    pub win: Option<i64>,
    pub lose: Option<i64>,
    pub hold: Vec<(i64, i64)>,
    pub kill: Vec<(String, (i64, i64))>,
}
wire!(J04Rules { win, lose, hold, kill });

#[derive(Clone, Debug, PartialEq)]
pub enum J04EventKind {
    Damage { attacker: Option<J04Seat>, amount: f64 },
    Hit { hit_type: i64, ammo: Option<i64> },
    Fire { channel: u8, ammo: Option<i64>, count: u32 },
    Death { killer: Option<J04Seat>, weapon: Option<i64> },
    Health(f64),
    Position { x: f64, z: f64 },
    Visibility(bool),
}

impl Wire for J04EventKind {
    fn put(&self, w: &mut WireVec<u8>) {
        match *self {
            Self::Damage { attacker, amount } => (0u8, attacker, amount).put(w),
            Self::Hit { hit_type, ammo } => (1u8, hit_type, ammo).put(w),
            Self::Fire { channel, ammo, count } => (2u8, channel, ammo, count).put(w),
            Self::Death { killer, weapon } => (3u8, killer, weapon).put(w),
            Self::Health(hp) => (4u8, hp).put(w),
            Self::Position { x, z } => (5u8, x, z).put(w),
            Self::Visibility(visible) => (6u8, visible).put(w),
        }
    }

    fn take(r: &mut &[u8]) -> Option<Self> {
        Some(match u8::take(r)? {
            0 => Self::Damage { attacker: Wire::take(r)?, amount: Wire::take(r)? },
            1 => Self::Hit { hit_type: Wire::take(r)?, ammo: Wire::take(r)? },
            2 => Self::Fire { channel: Wire::take(r)?, ammo: Wire::take(r)?, count: Wire::take(r)? },
            3 => Self::Death { killer: Wire::take(r)?, weapon: Wire::take(r)? },
            4 => Self::Health(Wire::take(r)?),
            5 => Self::Position { x: Wire::take(r)?, z: Wire::take(r)? },
            6 => Self::Visibility(Wire::take(r)?),
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct J04Event {
    pub at: J04Time,
    pub seat: J04Seat,
    pub kind: J04EventKind,
}
wire!(J04Event { at, seat, kind });

#[derive(Clone, Debug, PartialEq)]
pub struct J04Recent {
    pub days: u32,
    pub battles: u64,
    pub win_rate: f64,
    pub avg_damage: f64,
    pub pr: Option<f64>,
}
wire!(J04Recent { days, battles, win_rate, avg_damage, pr });

/// Unadjusted profile statistics already present in the live roster view.
#[derive(Clone, Debug, PartialEq)]
pub struct J04Career {
    pub battles: u64,
    pub solo_battles: u64,
    pub avg_damage: f64,
    /// Percent.
    pub survival: f64,
}
wire!(J04Career { battles, solo_battles, avg_damage, survival });

#[derive(Clone, Debug, PartialEq)]
pub struct J04PregamePlayer {
    pub seat: J04Seat,
    pub overall_wins: Option<u64>,
    pub avg_base_xp: Option<f64>,
    /// Observed (battles, win rate in percent, average damage, average frags, survival in percent).
    pub ship: Option<(u64, Option<f64>, Option<f64>, Option<f64>, Option<f64>)>,
    pub recent: Option<J04Recent>,
    pub career: Option<J04Career>,
}
wire!(J04PregamePlayer { seat, overall_wins, avg_base_xp, ship, recent, career });

#[derive(Clone, Debug, PartialEq)]
pub struct J04Pregame {
    pub observed_ms: u32,
    pub players: Vec<J04PregamePlayer>,
}
wire!(J04Pregame { observed_ms, players });

#[derive(Clone, Debug, PartialEq)]
pub struct J04Frame {
    pub mode: J04Mode,
    pub source: J04Source,
    pub region: String,
    pub display_ms: u32,
    pub duration: Option<i64>,
    pub left: Option<i64>,
    pub rules: Option<J04Rules>,
    pub zones: Vec<J04Zone>,
    pub ships: Vec<J04Ship>,
    pub events: Vec<J04Event>,
    pub pregame: Option<J04Pregame>,
}
wire!(J04Frame { mode, source, region, display_ms, duration, left, rules, zones, ships, events, pregame });
