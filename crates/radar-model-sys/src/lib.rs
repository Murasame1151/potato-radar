//! fixed order (`Wire`): no names, no layout shared with the other side's compiler. The library is built from a crate
//! that is not in the public repository; this crate is all the app knows of it.
#![no_std]
extern crate alloc;
#[cfg(feature = "host")]
extern crate std;

mod types;
mod wire;
#[cfg(feature = "host")]
mod host;

pub use types::*;
pub use wire::{from_bytes, to_bytes, Wire};
#[cfg(feature = "host")]
pub use host::*;

#[doc(hidden)]
pub use alloc::vec::Vec as WireVec;

/// `rm_call` operations.
pub mod op {
    /// () -> `Info`
    pub const INFO: u32 = 1;
    /// (tokens, map) -> Option<f64>: the old pre-battle model.
    pub const MARGIN: u32 = 2;
    /// () -> Option<`Thresholds`>
    pub const THRESHOLDS: u32 = 3;
    /// Vec<`DueIn`> -> Vec<`DueOut`>
    pub const DUE: u32 = 4;
    /// Vec<(Token, sunk, xp)> -> Vec<Option<([f64; 2], f64)>>
    pub const BLAME_AFTER: u32 = 5;
    /// (usual damage, damage) -> bool: the settled damage clears the live blame mark.
    pub const BLAME_CLEARED: u32 = 6;
    pub const FORECAST: u32 = 7;
    pub const HYPER: u32 = 8;
    /// `LearnIn` -> Option<`LearnOut`>
    pub const LEARN: u32 = 9;
    pub const STEP: u32 = 10;
}

/// `rm_feed` operations on a live feed (one battle).
pub mod feed_op {
    /// (Vec<(Option<i64>, Token)>, Vec<(i64, DueSeat)>, Vec<(i64, Who)>) -> ()
    pub const PLAYERS: u32 = 1;
    pub const PLAN_VIEW: u32 = 2;
    /// (`FullInputs`, missing pieces) -> Vec<`Event`>
    pub const FULL: u32 = 3;
    /// Option<Personal> -> ()
    pub const PERSONAL: u32 = 4;
    /// `FrameIn` -> `FrameOut`
    pub const FRAME: u32 = 5;
    /// (Vec<RosterRow>, now: Sample, old: Option<Sample>) -> Vec<Alert>
    pub const ALERTS: u32 = 6;
    pub const PLAN: u32 = 7;
}
