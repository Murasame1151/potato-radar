//! Raw J04 and D19 share one Feed. This extension does not change J04_FRAME (11).
use alloc::{string::String, vec::Vec};
pub const VERSION: u32 = 0x4a040119;
pub const READY: u32 = 0x4a00;
pub const BEGIN: u32 = 0x4a01;
pub const PUSH: u32 = 0x4a02;
pub const END: u32 = 0x4a03;
pub const PREVIEW: u32 = 0x4a05;
pub const RESET: u32 = 0x4a04;
#[derive(Debug, Clone)]
pub struct Start {
    pub start_utc: u64,
    pub region: String,
    pub modern: bool,
    pub header: String,
}
crate::wire!(Start {
    start_utc,
    region,
    modern,
    header
});
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Prediction {
    pub second: i32,
    pub arrival_ms: u32,
    pub p: f64,
}
crate::wire!(Prediction {
    second,
    arrival_ms,
    p
});
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Update {
    pub sequence: u64,
    pub opening: Option<f64>,
    pub five: Option<f64>,
    pub has_credit: bool,
    pub predictions: Vec<Prediction>,
    pub ended: bool,
}
crate::wire!(Update {
    sequence,
    opening,
    five,
    has_credit,
    predictions,
    ended
});
#[cfg(feature = "host")]
impl crate::Feed {
    pub fn joint_ready(&mut self) -> bool {
        self.call::<_, u32>(READY, &()) == Some(VERSION)
    }
    pub fn joint_begin(&mut self, v: &Start) -> Option<()> {
        self.call(BEGIN, v)
    }
    /// Current countdown prefix only. None on transport failure, Some(None) when unavailable.
    pub fn joint_preview(&mut self) -> Option<Option<f64>> {
        self.call(PREVIEW, &())
    }
    pub fn joint_push(&mut self, sequence: u64, packet: String) -> Option<Update> {
        self.call(PUSH, &(sequence, packet))
    }
    pub fn joint_end(&mut self) -> Option<Update> {
        self.call(END, &())
    }
    pub fn joint_reset(&mut self) -> Option<()> {
        self.call(RESET, &())
    }
    /// Same prefix only. A rejected damage update does not erase an issued win prediction.
    pub fn joint_advance(
        &mut self,
        sequence: u64,
        packet: String,
        steps: &[crate::damage::DamageFrame],
    ) -> Option<(Update, Option<Vec<crate::damage::DamageSnapshot>>)> {
        let win = self.joint_push(sequence, packet)?;
        let mut out = Vec::new();
        for frame in steps {
            match self.damage_step(frame) {
                Some(v) => out.push(v),
                None => {
                    let _ = self.damage_reset();
                    return Some((win, None));
                }
            }
        }
        Some((win, Some(out)))
    }
}
