use radar_model_sys::{
    damage::*,
    joint::{Start, Update},
    Feed,
};
use serde_json::Value as V;
use std::collections::{HashMap, VecDeque};
fn items(v: &V) -> &[V] {
    v.as_array().map_or(&[], Vec::as_slice)
}
fn id(v: &V) -> Option<u64> {
    v.as_u64().or_else(|| v.as_str()?.parse().ok())
}
fn val(v: &V) -> f64 {
    v.as_f64()
        .or_else(|| v.as_bool().map(|x| u8::from(x) as f64))
        .unwrap_or(f64::NAN)
}
#[derive(Default)]
struct Projection {
    vehicles: HashMap<u64, u8>,
    accounts: HashMap<u64, usize>,
    events: VecDeque<DamageEvent>,
    bases: Vec<(u8, f64, i32, i32)>,
    last: Option<i32>,
    home: usize,
}
impl Projection {
    fn start(h: &V) -> Option<(Self, DamageRoster)> {
        let r = &h["research"];
        let m = &r["battle_meta"];
        if m["service"] != "wg" || m["match_group"] != "pvp" || m["source_kind"] != "live" {
            return None;
        }
        let mut p = Self::default();
        let mut seats = vec![];
        let mut ships = vec![];
        for u in items(&r["roster"]) {
            let i = seats.len();
            let v = id(&u["vehicle_id"])?;
            let a = id(&u["account_id"])?;
            let s = id(&u["ship_id"])?;
            if v == 0
                || a == 0
                || s == 0
                || i >= 24
                || p.vehicles.insert(v, i as u8).is_some()
                || p.accounts.insert(a, i).is_some()
            {
                return None;
            }
            let side = id(&u["team_id"])?;
            if side > 1 {
                return None;
            }
            let observer = u["is_self"] == true;
            if observer {
                p.home = side as usize
            }
            let kind = [
                "Destroyer",
                "Cruiser",
                "Battleship",
                "AirCarrier",
                "Submarine",
            ]
            .iter()
            .position(|k| u["kind"] == *k)
            .map_or(255, |i| i as u8);
            let tier = id(&u["tier"])
                .filter(|x| (1..=254).contains(x))
                .unwrap_or(255) as u8;
            ships.push(s);
            let ship = 1 + ships.iter().position(|&x| x == s)? as u32;
            seats.push(DamageSeat {
                observer,
                side: side == 1,
                kind,
                tier,
                ship,
            })
        }
        if seats.iter().filter(|s| s.observer).count() != 1
            || seats.iter().filter(|s| s.side).count() != 12
        {
            return None;
        }
        Some((p, DamageRoster(seats.try_into().ok()?)))
    }
    fn frame(&mut self, x: &V, seq: u64) -> Result<Option<DamageFrame>, &'static str> {
        use DamageEventKind as K;
        if !x["break_ms"].is_null() {
            return Err("boundary");
        }
        for v in items(&x["callbacks"]) {
            let key = v[0].as_str().ok_or("channel")?;
            let seat = |w: &V| {
                id(w)
                    .and_then(|j| self.vehicles.get(&j).copied())
                    .unwrap_or(255)
            };
            let a = val(&v[5]);
            let b = val(&v[6]);
            let c = val(&v[7]);
            let kind = match key {
                "clock" => K::Clock,
                "own" => K::Own,
                "health" => K::Health(a, b),
                "max_health" => K::MaxHp(a),
                "visibility" => K::Sight(a),
                "motion" => K::Motion(a, c),
                "positions" => K::Position(a, b),
                "damage" => K::Damage(b),
                "deaths" => K::Death(b, c),
                "guns" => K::Gun(a, b),
                "shots" => K::Shot(b, c),
                "aircraft" => K::Air(c),
                "attitude" => continue,
                _ => return Err("channel"),
            };
            let actor = if matches!(key, "damage" | "deaths") {
                seat(&v[4])
            } else {
                255
            };
            let seat = match key {
                "clock" | "own" => 255,
                "damage" | "deaths" | "aircraft" => seat(&v[5]),
                _ => seat(&v[4]),
            };
            self.events.push_back(DamageEvent {
                seq: i32::try_from(v[3].as_i64().ok_or("callback")?).map_err(|_| "callback")?,
                at_ms: i32::try_from(v[2].as_i64().ok_or("clock")?).map_err(|_| "clock")?,
                second: i32::try_from(v[1].as_i64().unwrap_or(-1)).map_err(|_| "clock")?,
                seat,
                actor,
                kind,
            });
        }
        for u in items(&x["maxima"]) {
            let i = *self
                .vehicles
                .get(&id(&u[0]).ok_or("vehicle")?)
                .ok_or("mapping")?;
            self.bases.push((
                i,
                val(&u[1]),
                i32::try_from(u[2].as_i64().ok_or("base")?).map_err(|_| "base")?,
                i32::try_from(u[3].as_i64().unwrap_or(-1)).map_err(|_| "base")?,
            ))
        }
        let q = &x["live"];
        let Some(t) = q["sec"].as_i64().and_then(|s| i32::try_from(s).ok()) else {
            return Ok(None);
        };
        if q["stage"] != 0
            || !(0..1200).contains(&t)
            || q["settled"] == true
            || self.last.is_some_and(|s| t <= s)
        {
            return Ok(None);
        }
        if items(&q["players"]).len() != 24 || q["my_team"].is_null() {
            return Ok(None);
        }
        if q["my_team"] != self.home {
            return Err("side");
        }
        let clock = x["clock"].as_f64().filter(|c| c.is_finite()).ok_or("timestamp")?;
        let ms_f = (clock * 1000.).round_ties_even();
        if !(i32::MIN as f64..=i32::MAX as f64).contains(&ms_f) {
            return Err("timestamp");
        }
        let ms = ms_f as i32;
        let (mut direct, mut credit, mut exact, mut sunk, mut seen) =
            ([0; 24], [0; 24], [false; 24], [-1; 24], [false; 24]);
        for u in items(&q["players"]) {
            let i = *self
                .accounts
                .get(&id(&u["account"]).ok_or("account")?)
                .ok_or("roster")?;
            if seen[i] {
                return Err("duplicate");
            }
            seen[i] = true;
            let Some(d) = u["damage"].as_i64() else {
                return Ok(None);
            };
            direct[i] = d.try_into().map_err(|_| "direct")?;
            credit[i] = u["credit"]
                .as_i64()
                .unwrap_or(0)
                .try_into()
                .map_err(|_| "credit")?;
            exact[i] = u["exact"] == true;
            sunk[i] = u["sunk"]
                .as_i64()
                .filter(|&s| s >= 0 && s <= t as i64)
                .unwrap_or(-1) as i16;
        }
        let cutoff = ms.saturating_sub(5);
        let mut events = vec![];
        while self
            .events
            .front()
            .is_some_and(|v| v.at_ms < cutoff && v.second <= t)
        {
            events.push(self.events.pop_front().unwrap())
        }
        let mut bases = vec![];
        self.bases.retain(|v| {
            if v.2 < cutoff && v.3 <= t {
                bases.push(*v);
                false
            } else {
                true
            }
        });
        self.last = Some(t);
        Ok(Some(DamageFrame {
            second: t,
            observed_ms: ms,
            seq: seq.try_into().map_err(|_| "seq")?,
            broken: false,
            direct,
            credit,
            exact,
            sunk,
            blame: [false; 24],
            named: [0, 1].map(|i| val(&q["named"][i]) as f32),
            events,
            bases: Rows8::new(bases).ok_or("bases")?,
            revisions: Rows16::new(vec![]).unwrap(),
        }))
    }
}
pub struct Session {
    f: Feed,
    p: Option<Projection>,
    reason: Option<&'static str>,
}
impl Session {
    pub fn open(start: &Start) -> Option<Self> {
        let mut f = Feed::new()?;
        if !f.joint_ready() {
            return None;
        }
        f.joint_begin(start)?;
        let mut reason = Some("ineligible");
        let mut projection = None;
        if start.region != "RU" {
            if let Some((p, roster)) = Projection::start(&serde_json::from_str(&start.header).ok()?)
            {
                if f.damage_begin(&roster).is_some() {
                    projection = Some(p);
                    reason = None
                } else {
                    reason = Some("begin")
                }
            }
        }
        Some(Self {
            f,
            p: projection,
            reason,
        })
    }
    pub fn preview(&mut self) -> Option<Option<f64>> {
        self.f.joint_preview()
    }
    pub fn reason(&self) -> Option<&'static str> {
        self.reason
    }
    pub fn push(&mut self, seq: u64, packet: String) -> Option<(Update, Option<DamageSnapshot>)> {
        let row: V = serde_json::from_str(&packet).ok()?;
        let win = self.f.joint_push(seq, packet)?;
        let mut result = None;
        if let Some(p) = &mut self.p {
            match p.frame(&row, seq) {
                Err(reason) => self.reason = Some(reason),
                Ok(None) => {}
                Ok(Some(step)) => {
                    result = self.f.damage_step(&step);
                    if result.is_none() {
                        self.reason = Some("step")
                    }
                }
            }
            if self.reason.is_some() {
                self.f.damage_reset();
                self.p = None
            }
        }
        Some((win, result))
    }
    pub fn finish(mut self) -> Option<Update> {
        self.f.joint_end()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn named_keeps_own_enemy_order_for_team_1() {
        let mut roster = Vec::new();
        let mut players = Vec::new();
        for i in 0..24 {
            let acc = 100 + i as i64;
            let team = i / 12;
            roster.push(json!({
                "account_id": acc,
                "vehicle_id": 1000 + i,
                "is_self": i == 12,
                "team_id": team,
                "ship_id": 9000 + i,
                "kind": "Cruiser",
                "tier": 8
            }));
            players.push(json!({
                "account": acc,
                "damage": 0,
                "credit": 0,
                "exact": i == 12,
                "sunk": null
            }));
        }
        let header = json!({
            "research": {
                "battle_meta": {"service": "wg", "match_group": "pvp", "source_kind": "live"},
                "roster": roster
            }
        });
        let (mut proj, _) = Projection::start(&header).unwrap();
        assert_eq!(proj.home, 1);
        let pkt = json!({
            "clock": 40.0,
            "live": {
                "stage": 0,
                "sec": 0,
                "my_team": 1,
                "players": players,
                "named": [0.8, 0.2]
            }
        });
        let frame = proj.frame(&pkt, 1).unwrap().unwrap();
        assert!((frame.named[0] - 0.8).abs() < 1e-6);
        assert!((frame.named[1] - 0.2).abs() < 1e-6);
    }
}
