//! Damage v1. This module contains only public wire types. Slots are stable,
//! zero based, in the same order as the host roster. No account IDs.
use crate::Wire;
use alloc::vec::Vec;

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub struct DamageSnapshot {
    pub second: i32,
    pub observed_ms: i64,
    pub seq: i64,
    /// -1 is self, 0 is not reported yet. One cumulative value per roster seat.
    pub points: [i32; 24],
}
crate::wire!(DamageSnapshot {
    second,
    observed_ms,
    seq,
    points
});

#[derive(Clone, Copy)]
pub struct DamageSeat {
    pub observer: bool,
    pub side: bool,
    /// DD, CA, BB, CV, SS as 0..4. Unknown kind/tier is 255.
    pub kind: u8,
    pub tier: u8,
    /// Battle-local ship type token, also used when matching a profile.
    pub ship: u32,
}
crate::wire!(DamageSeat {
    observer,
    side,
    kind,
    tier,
    ship
});
pub struct DamageRoster(pub [DamageSeat; 24]);
impl Wire for DamageRoster {
    fn put(&self, w: &mut Vec<u8>) {
        w.extend_from_slice(b"D15I\x01\x18");
        self.0.put(w);
    }
    fn take(r: &mut &[u8]) -> Option<Self> {
        *r = r.strip_prefix(b"D15I\x01\x18")?;
        Some(Self(Wire::take(r)?))
    }
}

// A single D15I update, without its file length prefix. The op fixes the
// schema. The private parser consumes the same bytes without a second copy.
impl Wire for i16 {
    fn put(&self, w: &mut Vec<u8>) {
        (*self as u16).put(w)
    }
    fn take(r: &mut &[u8]) -> Option<Self> {
        Some(u16::take(r)? as i16)
    }
}
macro_rules! bounded {
    ($t:ident,$n:ty) => {
        #[derive(Clone, Debug)]
        pub struct $t<T>(Vec<T>);
        impl<T> $t<T> {
            pub fn new(rows: Vec<T>) -> Option<Self> {
                <$n>::try_from(rows.len()).ok().map(|_| Self(rows))
            }
            pub fn rows(&self) -> &[T] {
                &self.0
            }
        }
        impl<T: Wire> Wire for $t<T> {
            fn put(&self, w: &mut Vec<u8>) {
                (self.0.len() as $n).put(w);
                for row in &self.0 {
                    row.put(w)
                }
            }
            fn take(r: &mut &[u8]) -> Option<Self> {
                let n = <$n>::take(r)? as usize;
                if n > r.len() {
                    return None;
                }
                let mut rows = Vec::new();
                for _ in 0..n {
                    rows.push(T::take(r)?)
                }
                Some(Self(rows))
            }
        }
    };
}
bounded!(Rows8, u8);
bounded!(Rows16, u16);
#[derive(Clone, Debug)]
pub struct DamageStats {
    pub defaulted: bool,
    pub capped: bool,
    pub missing: bool,
    pub battles: f64,
    pub wins: f64,
    pub damage: f64,
}
crate::wire!(DamageStats {
    defaulted,
    capped,
    missing,
    battles,
    wins,
    damage
});
#[derive(Clone, Debug)]
pub struct DamageProfile {
    /// 255 is an unknown seat. Missing numeric observations use NaN.
    pub seat: u8,
    pub ready: bool,
    pub waiting: bool,
    pub received_at: i64,
    pub fetched_at: i64,
    pub recorded: bool,
    pub matched: bool,
    pub ship: u32,
    pub ship_fetched_at: i64,
    pub overall: DamageStats,
    pub vessel: DamageStats,
    pub frags: f64,
    pub main_shots: f64,
    pub main_hits: f64,
    pub survived: f64,
}
crate::wire!(DamageProfile {
    seat,
    ready,
    waiting,
    received_at,
    fetched_at,
    recorded,
    matched,
    ship,
    ship_fetched_at,
    overall,
    vessel,
    frags,
    main_shots,
    main_hits,
    survived
});
#[derive(Clone, Debug)]
pub struct DamageRevision {
    pub before_frame: i32,
    pub applied_sec: i32,
    pub applied_utc_ms: i64,
    pub rows: Rows16<DamageProfile>,
}
crate::wire!(DamageRevision {
    before_frame,
    applied_sec,
    applied_utc_ms,
    rows
});
#[derive(Clone, Debug)]
pub enum DamageEventKind {
    Clock,
    Health(f64, f64),
    MaxHp(f64),
    Sight(f64),
    Motion(f64, f64),
    Position(f64, f64),
    Own,
    Damage(f64),
    Death(f64, f64),
    Gun(f64, f64),
    Shot(f64, f64),
    Air(f64),
}
#[derive(Clone, Debug)]
pub struct DamageEvent {
    pub seq: i32,
    pub at_ms: i32,
    pub second: i32,
    /// Victim for damage/death. 255 denotes unknown for either seat.
    pub seat: u8,
    pub actor: u8,
    pub kind: DamageEventKind,
}
impl Wire for DamageEvent {
    fn put(&self, w: &mut Vec<u8>) {
        use DamageEventKind::*;
        let (tag, vals): (u8, &[f64]) = match self.kind {
            Clock => (0, &[]),
            Health(x, y) => (1, &[x, y]),
            MaxHp(x) => (2, &[x]),
            Sight(x) => (3, &[x]),
            Motion(x, y) => (4, &[x, y]),
            Position(x, y) => (5, &[x, y]),
            Own => (6, &[]),
            Damage(x) => (7, &[x]),
            Death(x, y) => (8, &[x, y]),
            Gun(x, y) => (9, &[x, y]),
            Shot(x, y) => (10, &[x, y]),
            Air(x) => (11, &[x]),
        };
        (
            self.seq,
            self.at_ms,
            self.second,
            tag,
            self.seat,
            self.actor,
        )
            .put(w);
        for val in vals {
            val.put(w)
        }
    }
    fn take(r: &mut &[u8]) -> Option<Self> {
        use DamageEventKind::*;
        let (seq, at_ms, second, tag, seat, actor): (i32, i32, i32, u8, u8, u8) = Wire::take(r)?;
        let mut v = || f64::take(r);
        let kind = match tag {
            0 => Clock,
            1 => Health(v()?, v()?),
            2 => MaxHp(v()?),
            3 => Sight(v()?),
            4 => Motion(v()?, v()?),
            5 => Position(v()?, v()?),
            6 => Own,
            7 => Damage(v()?),
            8 => Death(v()?, v()?),
            9 => Gun(v()?, v()?),
            10 => Shot(v()?, v()?),
            11 => Air(v()?),
            _ => return None,
        };
        Some(Self {
            seq,
            at_ms,
            second,
            seat,
            actor,
            kind,
        })
    }
}
#[derive(Clone, Debug)]
pub struct DamageFrame {
    pub second: i32,
    pub observed_ms: i32,
    pub seq: i32,
    pub broken: bool,
    pub direct: [i32; 24],
    pub credit: [i32; 24],
    pub exact: [bool; 24],
    pub sunk: [i16; 24],
    pub blame: [bool; 24],
    pub named: [f32; 2],
    /// Only newly arrived observations, strictly before observed_ms - 5.
    pub events: Vec<DamageEvent>,
    /// (seat, maximum HP, observed ms, battle second).
    pub bases: Rows8<(u8, f64, i32, i32)>,
    pub revisions: Rows16<DamageRevision>,
}
crate::wire!(DamageFrame {
    second,
    observed_ms,
    seq,
    broken,
    direct,
    credit,
    exact,
    sunk,
    blame,
    named,
    events,
    bases,
    revisions
});
#[cfg(feature = "host")]
impl crate::Feed {
    pub fn damage_begin(&mut self, v: &DamageRoster) -> Option<()> {
        self.call(crate::feed_op::DAMAGE_BEGIN, v)
    }
    pub fn damage_step(&mut self, v: &DamageFrame) -> Option<DamageSnapshot> {
        self.call(crate::feed_op::DAMAGE_STEP, v)
    }
    /// Outer None is unsupported or no session. Inner None means no frame yet.
    pub fn damage_read(&mut self) -> Option<Option<DamageSnapshot>> {
        self.call(crate::feed_op::DAMAGE_READ, &())
    }
    pub fn damage_reset(&mut self) -> Option<()> {
        self.call(crate::feed_op::DAMAGE_RESET, &())
    }
}
