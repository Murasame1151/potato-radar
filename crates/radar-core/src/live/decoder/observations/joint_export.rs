//! Non-consuming, cursor-based incremental exporter from `Trace` to `radar-joint` prefix packets.
//! Matches `reference/pack.rs` projection and release gates without mutating `Trace`.
use super::{Decoder, MAX_SEATS};
use crate::ships::Catalog;
use serde_json::{json, Value as Json};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

#[derive(Clone, Debug)]
pub struct JointWatermark {
    pub(super) max_seq: u32,
    pub(super) maxima: Vec<(i64, i64, u32, Option<i64>)>,
    pub(super) first_boundary_ms: Option<i64>,
    pub(super) rollback_seen: bool,
}

#[derive(Default)]
pub struct JointCursor {
    pending: VecDeque<(u32, i64, Option<i64>, Json)>,
    emitted_maxima: BTreeSet<i64>,
    emitted_break: bool,
    idx_visibility: usize,
    idx_positions: usize,
    idx_health: usize,
    idx_max_health: usize,
    idx_motion: usize,
    idx_own: usize,
    idx_clock: usize,
    idx_attitude: usize,
    idx_guns: usize,
    idx_aircraft: usize,
    idx_damage: usize,
    idx_deaths: usize,
    idx_shots: usize,
}

fn boundary_break_ms(b: &(Option<i64>, u32, u32, u8, u32, Option<i64>)) -> i64 {
    if b.3 == 2 {
        i64::from(b.4)
    } else {
        i64::from(b.1)
    }
}

impl super::Trace {
    pub(super) fn joint_watermark(&self, d: &Decoder) -> JointWatermark {
        let maxima = d
            .players
            .iter()
            .take(MAX_SEATS)
            .filter(|p| p.list != 2)
            .filter_map(|p| {
                let vid = p.vehicle.filter(|&v| super::seat_id(v))?;
                let seat = self
                    .roster
                    .get(&vid)
                    .filter(|s| !s.conflict && s.player == Some(p.id))?;
                let (hp, obs_ms, obs_sec) = seat.hp?;
                Some((vid, hp, obs_ms, obs_sec))
            })
            .collect();
        let first_boundary_ms = self.state.boundaries.first().map(boundary_break_ms);
        let rollback_seen = self.state.boundaries.iter().any(|b| b.3 == 2);
        JointWatermark {
            max_seq: self.seq,
            maxima,
            first_boundary_ms,
            rollback_seen,
        }
    }

    pub(super) fn joint_roster(&self, d: &Decoder, catalog: &Catalog) -> Vec<Json> {
        let mut out = self.seats(d);
        for row in &mut out {
            if let Some(ship) = row["ship_id"]
                .as_i64()
                .map(|id| catalog.get(&id.to_string()))
                .filter(|s| s.tier > 0 && s.kind.len() <= 24)
            {
                row["tier"] = ship.tier.into();
                row["kind"] = ship.kind.into();
            }
        }
        out
    }

    pub(super) fn joint_rules(&self, d: &Decoder) -> Json {
        let mut zones = Vec::with_capacity(self.points.len());
        for id in &self.points {
            let point = d
                .place
                .get(id)
                .copied()
                .filter(|(x, z)| x.abs() <= 1e6 && z.abs() <= 1e6);
            let radius = d
                .entities
                .get(id)
                .and_then(|e| e.get(&d.defs, "radius"))
                .and_then(super::number)
                .filter(|r| *r > 0.);
            zones.push((*id, point.map(|v| v.0), point.map(|v| v.1), radius));
        }
        let mut rules = serde_json::to_value(&self.rules).unwrap_or_default();
        rules["zones"] = json!(zones);
        rules
    }

    pub(super) fn joint_drain(
        &self,
        d: &Decoder,
        cursor: &mut JointCursor,
        clock_s: f64,
        battle_sec: Option<i64>,
        watermark: Option<&JointWatermark>,
    ) -> (Vec<Json>, Vec<Json>, Option<i64>) {
        let max_seq = watermark.map_or(self.seq, |w| w.max_seq);
        let flush: BTreeMap<u32, (u32, Option<i64>)> = self
            .position_flush
            .iter()
            .filter(|(seq, _, _)| *seq <= max_seq)
            .map(|&(seq, at, sec)| (seq, (at, sec)))
            .collect();

        let mut batch: Vec<(u32, i64, Option<i64>, Json)> = Vec::new();

        macro_rules! pull {
            ($slice:expr, $idx:expr, $key:expr, |$r:ident| $payload:expr) => {
                while let Some($r) = $slice.get($idx) {
                    if $r.2 > max_seq {
                        break;
                    }
                    $idx += 1;
                    let seq = $r.2;
                    let (at, sec, buffered) = if $key == "positions" {
                        if let Some(&(f_at, f_sec)) = flush.get(&seq) {
                            (i64::from(f_at), f_sec, true)
                        } else {
                            (i64::from($r.1), $r.0, false)
                        }
                    } else {
                        (i64::from($r.1), $r.0, false)
                    };
                    let (v3, v4, v5, v6, v7): (Json, Json, Json, Json, Json) = $payload;
                    batch.push((
                        seq,
                        at,
                        sec,
                        json!([$key, sec, at, seq, v3, v4, v5, v6, v7, buffered]),
                    ));
                }
            };
        }

        pull!(self.state.visibility, cursor.idx_visibility, "visibility", |r| (
            json!(r.3),
            json!(r.4),
            Json::Null,
            Json::Null,
            Json::Null
        ));
        pull!(self.state.positions, cursor.idx_positions, "positions", |r| (
            json!(r.3),
            json!(r.4),
            json!(r.5),
            Json::Null,
            Json::Null
        ));
        pull!(self.state.health, cursor.idx_health, "health", |r| (
            json!(r.3),
            json!(r.4),
            json!(r.5),
            Json::Null,
            Json::Null
        ));
        pull!(self.state.max_health, cursor.idx_max_health, "max_health", |r| (
            json!(r.3),
            json!(r.4),
            Json::Null,
            Json::Null,
            Json::Null
        ));
        pull!(self.state.motion, cursor.idx_motion, "motion", |r| (
            json!(r.3),
            json!(r.4),
            json!(r.5),
            json!(r.6),
            json!(r.7)
        ));
        pull!(self.state.own, cursor.idx_own, "own", |r| (
            json!(r.3),
            json!(r.4),
            json!(r.5),
            Json::Null,
            Json::Null
        ));
        pull!(self.state.clock, cursor.idx_clock, "clock", |r| (
            json!(r.3),
            json!(r.4),
            Json::Null,
            Json::Null,
            Json::Null
        ));
        pull!(self.state.attitude, cursor.idx_attitude, "attitude", |r| (
            json!(r.3),
            json!(r.4),
            json!(r.5),
            json!(r.6),
            json!(r.7)
        ));
        pull!(self.events.guns, cursor.idx_guns, "guns", |r| (
            json!(r.3),
            json!(r.4),
            json!(r.5),
            Json::Null,
            Json::Null
        ));
        pull!(self.events.aircraft, cursor.idx_aircraft, "aircraft", |r| (
            json!(r.3),
            json!(r.4),
            json!(r.5),
            json!(r.6),
            json!(r.7)
        ));
        pull!(self.events.damage, cursor.idx_damage, "damage", |r| (
            json!(r.3),
            json!(r.4),
            json!(r.5),
            Json::Null,
            Json::Null
        ));
        pull!(self.events.deaths, cursor.idx_deaths, "deaths", |r| (
            json!(r.3),
            json!(r.4),
            json!(r.5),
            json!(r.6),
            Json::Null
        ));
        pull!(self.events.shots, cursor.idx_shots, "shots", |r| (
            json!(r.3),
            json!(r.4),
            json!(r.5),
            json!(r.6),
            Json::Null
        ));

        if !batch.is_empty() {
            if cursor.pending.is_empty() {
                batch.sort_by_key(|e| e.0);
                cursor.pending.extend(batch);
            } else {
                let mut combined: Vec<_> = cursor.pending.drain(..).chain(batch).collect();
                combined.sort_by_key(|e| e.0);
                cursor.pending.extend(combined);
            }
        }

        let clock_ms_f = clock_s * 1000.0;
        let clock_ms_i = clock_ms_f as i64;
        let t = battle_sec.unwrap_or(-1);

        // 1) Callbacks: head-of-line gate matching reference/pack.rs:130-136.
        let mut callbacks = Vec::new();
        while let Some((_, at, sec, _)) = cursor.pending.front() {
            if *at >= clock_ms_i || sec.is_some_and(|u| u > t) {
                break;
            }
            callbacks.push(cursor.pending.pop_front().unwrap().3);
        }

        // 2) Maxima: per vehicle_id from roster first-observed max_hp, matching reference/pack.rs:58-65,145-152.
        let mut maxima = Vec::new();
        let mut push_maximum = |vid: i64, hp: i64, obs_ms: u32, obs_sec: Option<i64>| {
            if !cursor.emitted_maxima.contains(&vid)
                && (f64::from(obs_ms)) < clock_ms_f
                && obs_sec.is_none_or(|v| v <= t)
            {
                cursor.emitted_maxima.insert(vid);
                maxima.push(json!([vid, hp, obs_ms, obs_sec]));
            }
        };
        if let Some(wm) = watermark {
            for &(vid, hp, obs_ms, obs_sec) in &wm.maxima {
                push_maximum(vid, hp, obs_ms, obs_sec);
            }
        } else {
            for p in d.players.iter().take(MAX_SEATS).filter(|p| p.list != 2) {
                let Some(vid) = p.vehicle.filter(|&v| super::seat_id(v)) else {
                    continue;
                };
                if let Some(seat) = self
                    .roster
                    .get(&vid)
                    .filter(|s| !s.conflict && s.player == Some(p.id))
                {
                    if let Some((hp, obs_ms, obs_sec)) = seat.hp {
                        push_maximum(vid, hp, obs_ms, obs_sec);
                    }
                }
            }
        }

        // 3) First boundary: independent of battle_sec and callback head-of-line.
        // Live-safety exception vs offline reference/pack.rs: once a reason-2 clock rollback is
        // visible in the prefix, Follower.clock stays clamped at the pre-rollback peak, so emit
        // break_ms immediately instead of waiting for (at as f64) < clock_ms_f. Forward/sec
        // boundaries (reason 1/3) keep strict < clock_ms_f.
        let mut break_ms = None;
        if !cursor.emitted_break {
            let (candidate, rollback_seen) = if let Some(wm) = watermark {
                (wm.first_boundary_ms, wm.rollback_seen)
            } else {
                (
                    self.state.boundaries.first().map(boundary_break_ms),
                    self.state.boundaries.iter().any(|b| b.3 == 2),
                )
            };
            if let Some(at) = candidate.filter(|&at| rollback_seen || (at as f64) < clock_ms_f) {
                cursor.emitted_break = true;
                break_ms = Some(at);
            }
        }

        (callbacks, maxima, break_ms)
    }
}

impl Decoder {
    pub fn joint_watermark(&self) -> Option<JointWatermark> {
        self.research
            .as_deref()
            .map(|t| t.joint_watermark(self))
    }

    pub fn joint_roster(&self, catalog: &Catalog) -> Option<Vec<Json>> {
        self.research
            .as_deref()
            .map(|t| t.joint_roster(self, catalog))
    }

    pub fn joint_rules(&self) -> Option<Json> {
        self.research.as_deref().map(|t| t.joint_rules(self))
    }

    /// Snapshot of observer avatar and non-observer roster identities `(me, [(vehicle_id, account_id, team_id, is_self)])`.
    pub fn joint_identity(&self) -> (Option<i64>, Vec<(i64, i64, i64, bool)>) {
        let mut rows: Vec<(i64, i64, i64, bool)> = self
            .players
            .iter()
            .take(MAX_SEATS)
            .filter(|p| p.list != 2)
            .filter_map(|p| {
                let vid = p.vehicle.filter(|&v| super::seat_id(v))?;
                let acc = p.account.filter(|&a| a > 0)?;
                let team = p.team.filter(|&t| t == 0 || t == 1)?;
                let is_self = p.avatar.is_some() && p.avatar == self.me;
                Some((vid, acc, team, is_self))
            })
            .collect();
        rows.sort_unstable();
        (self.me, rows)
    }

    pub fn joint_drain_packet(
        &self,
        cursor: &mut JointCursor,
        clock_s: f64,
        battle_sec: Option<i64>,
        watermark: Option<&JointWatermark>,
    ) -> (Vec<Json>, Vec<Json>, Option<i64>) {
        let Some(t) = self.research.as_deref() else {
            return (Vec::new(), Vec::new(), None);
        };
        t.joint_drain(self, cursor, clock_s, battle_sec, watermark)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live::defs::Defs;
    use crate::live::decoder::Player;

    fn dummy_decoder() -> Decoder {
        let defs: Defs = serde_json::from_str(
            r#"{"version":"15_11_0","types":[],"entities":[{"name":"Avatar","client":[],"internal":[],"base":[],"methods":[]}],"hooks":{},"players":{"player":{},"bot":{},"observer":{}}}"#,
        )
        .unwrap();
        let mut d = Decoder::new(defs);
        d.enable_research();
        d.players.push(Player {
            id: 1,
            account: Some(101),
            name: Some("p1".into()),
            clan: None,
            team: Some(0),
            ship: Some(1001),
            avatar: Some(10),
            vehicle: Some(501),
            max_hp: Some(40_000),
            list: 0,
            division: None,
        });
        d.me = Some(10);
        d
    }

    #[test]
    fn buffered_position_3000ms_and_boundary_gates_match_reference() {
        let mut d = dummy_decoder();
        {
            let t = d.research.as_deref_mut().unwrap();
            // Sampled position at 2500ms, flushed at 3000ms (seq 1)
            t.seq = 1;
            t.state.positions.push((Some(0), 2500, 1, 501, 100, 200));
            t.position_flush.push((1, 3000, Some(1)));
            // Callback at 3000ms (seq 2)
            t.seq = 2;
            t.state.health.push((Some(1), 3000, 2, 501, Some(39_000.0), Some(1)));
            // Maxima observed at 3000ms, battle_sec 1
            t.roster.entry(501).or_default().player = Some(1);
            t.roster.entry(501).or_default().hp = Some((40_000, 3000, Some(1)));
            // Forward jump boundary (reason == 1): current=3000ms, previous=0ms -> break_ms = 3000
            t.state.boundaries.push((Some(1), 3000, 3, 1, 0, Some(1)));
        }

        let mut cursor = JointCursor::default();
        // At clock 3.000s (3000ms): neither callback (at < 3000), nor maxima (3000 < 3000.0), nor boundary (3000 < 3000.0) releases.
        let (cb, mx, brk) = d.joint_drain_packet(&mut cursor, 3.000, Some(1), None);
        assert!(cb.is_empty() && mx.is_empty() && brk.is_none());

        // At clock 3.0005s (3000.5ms): clock_ms_i = 3000, clock_ms_f = 3000.5.
        // Callbacks at 3000ms stay pending (3000 < 3000 false), while maxima (3000 < 3000.5) & boundary (3000 < 3000.5) release!
        let (cb, mx, brk) = d.joint_drain_packet(&mut cursor, 3.0005, Some(1), None);
        assert!(cb.is_empty());
        assert_eq!(mx.len(), 1);
        assert_eq!(mx[0], json!([501, 40_000, 3000, 1]));
        assert_eq!(brk, Some(3000));

        // At clock 3.001s, sec=0: head-of-line position has flush sec=1 > 0, so it blocks seq 2 too!
        let (cb, mx, brk) = d.joint_drain_packet(&mut cursor, 3.001, Some(0), None);
        assert!(cb.is_empty() && mx.is_empty() && brk.is_none());

        // At clock 3.001s, sec=1: both flushed position (at=3000, sec=1, buffered=true) and health release.
        let (cb, mx, brk) = d.joint_drain_packet(&mut cursor, 3.001, Some(1), None);
        assert!(mx.is_empty() && brk.is_none());
        assert_eq!(cb.len(), 2);
        assert_eq!(cb[0], json!(["positions", 1, 3000, 1, 501, 100, 200, null, null, true]));
        assert_eq!(cb[1], json!(["health", 1, 3000, 2, 501, 39_000.0, 1, null, null, false]));
    }

    #[test]
    fn rollback_boundary_emits_break_immediately_under_clamped_clock() {
        let mut d = dummy_decoder();
        {
            let t = d.research.as_deref_mut().unwrap();
            t.observe_clock(1, 120.0);
        }
        let wm_before = d.joint_watermark().unwrap();
        {
            let t = d.research.as_deref_mut().unwrap();
            t.observe_clock(1, 1.0);
            t.seq = 1;
            t.state.health.push((Some(0), 1000, 1, 501, Some(39_000.0), Some(0)));
        }
        let wm_after = d.joint_watermark().unwrap();

        // Watermark frozen before rollback must never leak a later rollback.
        let mut c_before = JointCursor::default();
        assert_eq!(d.joint_drain_packet(&mut c_before, 120.0, Some(0), Some(&wm_before)).2, None);

        // Direct trace and post-rollback watermark both emit Some(120000) immediately at clamped 120.0, once only.
        for wm in [None, Some(&wm_after)] {
            let mut c = JointCursor::default();
            let (cb, _, brk) = d.joint_drain_packet(&mut c, 120.0, Some(0), wm);
            assert_eq!(brk, Some(120_000));
            assert_eq!(cb.len(), 1);
            let (_, _, brk2) = d.joint_drain_packet(&mut c, 120.0, Some(1), wm);
            assert_eq!(brk2, None);
        }
    }

    #[test]
    fn rollback_boundary_handles_f32_rounding_pending_forward_and_terminators() {
        // 1) 120.0007f32 rounds to 120001ms while 120.0007f32 as f64 is 120000.7019ms; rollback still emits 120001.
        let mut d_up = dummy_decoder();
        let prev_up: f32 = 120.0007;
        {
            let t = d_up.research.as_deref_mut().unwrap();
            t.observe_clock(1, prev_up as f64);
            t.observe_clock(1, 1.0);
        }
        let mut c_up = JointCursor::default();
        assert_eq!(d_up.joint_drain_packet(&mut c_up, prev_up as f64, Some(0), None).2, Some(120_001));

        // 2) 120.0002f32 rounds to 120000ms; rollback emits Some(120000).
        let mut d_down = dummy_decoder();
        let prev_down: f32 = 120.0002;
        {
            let t = d_down.research.as_deref_mut().unwrap();
            t.observe_clock(1, prev_down as f64);
            t.observe_clock(1, 1.0);
        }
        let mut c_down = JointCursor::default();
        assert_eq!(d_down.joint_drain_packet(&mut c_down, prev_down as f64, Some(0), None).2, Some(120_000));

        // 3) Pending reason-1 forward boundary at equality followed by reason-2 rollback emits first boundary once.
        let mut d_fwd = dummy_decoder();
        {
            let t = d_fwd.research.as_deref_mut().unwrap();
            t.observe_clock(1, 1.0);
            t.observe_clock(1, 10.0); // reason 1 at 10_000
        }
        let mut c_fwd = JointCursor::default();
        assert_eq!(d_fwd.joint_drain_packet(&mut c_fwd, 10.0, Some(0), None).2, None);
        {
            let t = d_fwd.research.as_deref_mut().unwrap();
            t.observe_clock(1, 5.0); // reason 2 rollback while Follower.clock stays at 10.0
        }
        assert_eq!(d_fwd.joint_drain_packet(&mut c_fwd, 10.0, Some(0), None).2, Some(10_000));
        assert_eq!(d_fwd.joint_drain_packet(&mut c_fwd, 10.0, Some(0), None).2, None);

        // 4) Replay terminators 0x22 / u32::MAX at clock 0 do not record rollback boundaries.
        let mut d_term = dummy_decoder();
        {
            let t = d_term.research.as_deref_mut().unwrap();
            t.observe_clock(1, 120.0);
            t.observe_clock(0x22, 0.0);
            t.observe_clock(u32::MAX, 0.0);
        }
        let mut c_term = JointCursor::default();
        assert_eq!(d_term.joint_drain_packet(&mut c_term, 120.0, Some(0), None).2, None);
    }
}
