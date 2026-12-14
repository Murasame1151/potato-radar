//! Live alerts: who stands out against his own level right now (user, 2026-12-12: "加入实时预警"). The win module
//! judges them (radar_model_sys `feed_op::ALERTS`); here is what the stream tells of fires and what is known of each
use super::due;
use crate::battle::BattleView;
use crate::expected::ExpectedMap;
use crate::fetch::Status;
use std::collections::HashMap;

pub use radar_model_sys::{Alert, Kind, Sample, Thresholds, Who};

/// A fire burns this share of the ship's health a second, and the record of it names who set it.
const TICK: f64 = 0.003;
/// How far from a whole number of ticks a damage record may be.
const NEAR: f64 = 0.08;
/// Seconds a new fire waits for its ticks, and seconds without a tick that end them.
const OPEN: i64 = 4;
const GONE: i64 = 3;

/// Fires pinned on who set them, packet by packet: a ship's burning flags gain a bit, and within `OPEN` seconds
/// somebody's burn ticks on it grow by as many. A fire nobody's ticks answer for stays unpinned (a third of them: put
/// out at once, or the ship left the view), so `count` is a lower bound.
#[derive(Debug, Default)]
pub struct Fires {
    flags: HashMap<i64, i64>,
    /// Vehicle -> (new fires no ticks have answered for yet, the second the last of them began).
    open: HashMap<i64, (i64, i64)>,
    /// (victim, attacker) -> (ticks in his latest record on it, its second).
    ticks: HashMap<(i64, i64), (i64, i64)>,
    /// Attacker's vehicle -> fires pinned on him.
    pub count: HashMap<i64, i64>,
}

impl Fires {
    /// A ship's burning flags were sent anew.
    pub fn burn(&mut self, sec: i64, vehicle: i64, flags: i64) {
        let new = (flags & !self.flags.insert(vehicle, flags).unwrap_or(0)).count_ones() as i64;
        if new > 0 {
            let (left, at) = self.open.get(&vehicle).copied().unwrap_or((0, sec));
            self.open.insert(vehicle, (new + if sec - at <= OPEN { left } else { 0 }, sec));
        }
    }

    /// One damage record on `victim` (of `health` at most) by an enemy.
    pub fn damage(&mut self, sec: i64, victim: i64, attacker: i64, damage: f64, health: f64) {
        let n = damage / (health * TICK);
        let ticks = n.round();
        if !(1.0..=4.0).contains(&ticks) || (n - ticks).abs() >= NEAR {
            return;
        }
        let (was, last) = self.ticks.insert((victim, attacker), (ticks as i64, sec)).unwrap_or((0, sec));
        let Some((left, at)) = self.open.get_mut(&victim) else { return };
        let grown = ticks as i64 - if sec - last <= GONE { was } else { 0 };
        if grown > 0 && *left > 0 && sec - *at <= OPEN {
            let claim = grown.min(*left);
            *left -= claim;
            *self.count.entry(attacker).or_default() += claim;
        }
    }
}

/// average is in it, without a `whole`: what is counted of him still stands.
pub fn seats(view: &BattleView, expected: &ExpectedMap) -> HashMap<i64, Who> {
    let side = |ally: bool| if ally { &view.allies.players } else { &view.enemies.players };
    let seat = |ally: bool| {
        side(ally).iter().filter_map(move |p| {
            let ratio = p.ship_stats.as_ref().filter(|_| p.status == Status::Ready).and_then(|s| s.damage_ratio_adj);
            let whole = expected.get(&p.ship.id).map(|e| e.damage).filter(|d| *d > 0.0).map(|average| average * due::counted(ratio));
            let judged = p.status != Status::Bot && !p.flags.afk_bot && !p.flags.afk_account;
            Some((p.account_id.as_deref()?.parse().ok()?, Who { ally, me: p.is_self, cls: p.ship.kind.clone(), whole, judged }))
        })
    };
    seat(true).chain(seat(false)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fire_is_pinned_on_whose_ticks_answer_for_it() {
        let (victim, a, b, health) = (1, 10, 11, 50_000.0);
        let tick = health * TICK;
        let mut f = Fires::default();
        f.damage(100, victim, a, tick, health); // ticks without a new fire: the ship came into view already burning
        assert!(f.count.is_empty());
        f.burn(101, victim, 0b01);
        f.damage(101, victim, b, 4321.0, health); // a shell, not a tick
        f.damage(102, victim, a, tick, health); // the same one tick as before: not his
        f.damage(102, victim, b, tick * 1.02, health);
        assert_eq!(f.count, HashMap::from([(b, 1)]));
        // two more at once, one each: b's ticks double, a's stay
        f.burn(103, victim, 0b0111);
        f.damage(104, victim, b, tick * 2.0, health);
        f.damage(104, victim, a, tick, health);
        assert_eq!(f.count, HashMap::from([(b, 2)]));
        // nobody's ticks answer within OPEN seconds: unpinned for good
        f.damage(104 + OPEN + 1, victim, a, tick * 2.0, health);
        assert_eq!(f.count, HashMap::from([(b, 2)]));
        // put out and set again
        f.burn(200, victim, 0);
        f.burn(201, victim, 0b10);
        f.damage(202, victim, a, tick, health);
        assert_eq!(f.count, HashMap::from([(a, 1), (b, 2)]));
    }
}
