//! The battle while it is being played: decode the game's growing `replays\temp.wowsreplay` natively and
//!
//! `replay::Follower` splits the stream into packets and feeds `decoder::Decoder`, which needs the entity
//!
//! `due::Due` says what a player should have dealt by now, `alerts` who stands out against that right now
pub mod alerts;
pub mod decoder;
pub mod defs;
pub mod divisions;
pub mod due;
pub mod lesta;
pub mod model;
mod pickle;
pub mod replay;
pub mod swings;
mod value;

pub use decoder::{Decoder, Record};
pub use defs::Defs;
pub use model::LiveModel;
pub use replay::Follower;

