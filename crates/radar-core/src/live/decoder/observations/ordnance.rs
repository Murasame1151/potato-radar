//! Already-observed weapon events. Aircraft destinations and flight paths are not recorded.
use super::{number, seat_id, Int, Obj, Player, Trace, Value, MAX_SEATS};
use crate::live::{defs::Type, pickle};

impl Trace {
    pub(in super::super) fn gun(&mut self, clock: f64, id: i64, method: &str, kind: Int) {
        let Some(t) = self.valid_time(clock) else { return };
        if !seat_id(id) {
            self.channels.fail("guns");
            return;
        }
        let atba = method == "shootATBAGuns";
        row!(self, t, events.guns, id, u8::from(atba), if atba { None } else { kind });
    }

    pub(in super::super) fn air_or_smoke(&mut self, clock: f64, method: &str, args: &[Value], types: &[Type], players: &[Player]) {
        let Some(t) = self.valid_time(clock) else { return };
        let code = match method {
            "receivePlaneProjectilePack" => 0,
            "receivePlaneSkipBombPacks" => 1,
            "receivePlaneRocketPacks" => 2,
            "receiveDepthChargesPacks" => 3,
            _ => {
                let phase = match method {
                    "ownSmokeCreated" => 0,
                    "clientInsideSmoke" => 1,
                    _ => 2,
                };
                let arg = args.first().and_then(number);
                row!(self, t, events.smoke, phase, arg);
                return;
            }
        };
        let channel = if code == 3 { "depth" } else { "aircraft" };
        let Some(packs) = args.first().and_then(Value::list) else {
            self.channels.fail(channel);
            return;
        };
        for pack in packs {
            let key = |key| pack.field(types, key).and_then(Value::int);
            let count = |key| pack.field(types, key).and_then(Value::list).map(<[Value]>::len).filter(|&n| (1..=255).contains(&n));
            let param = |name| key(name).and_then(|n| u32::try_from(n).ok()).filter(|&n| n > 0);
            if code == 3 {
                if let (Some(owner), Some(id), Some(n)) = (key("ownerID").filter(|&id| seat_id(id)), param("paramsID"), count("depthCharges")) {
                    row!(self, t, events.depth, owner, id, n);
                } else {
                    self.channels.fail(channel);
                }
            } else if let (Some(sq), Some(id), Some(n)) = (key("squadronId").filter(|&s| s > 0), param("bombParamsId"), count("projectiles")) {
                // Keep the full id. Its low word is an owner candidate only when
                // the current roster identifies exactly one matching ship.
                let low = sq & 0xffff_ffff;
                let owner =
                    (players.len() <= MAX_SEATS && seat_id(low) && players.iter().filter(|p| p.list != 2 && p.vehicle == Some(low)).count() == 1).then_some(low);
                row!(self, t, events.aircraft, sq, owner, id, n, code);
            } else {
                self.channels.fail(channel);
            }
        }
    }

    pub(in super::super) fn own_targets(&mut self, clock: f64, blob: Option<&Value>) {
        if !self.lesta26 {
            return;
        }
        let Some(t) = self.valid_time(clock) else { return };
        let Some(Value::Bytes(data)) = blob else {
            self.channels.fail("own_targets");
            return;
        };
        let Some(map) = pickle::victim_damage(data) else {
            self.channels.fail("own_targets");
            return;
        };
        let mut unique = std::collections::BTreeMap::new();
        for (k, v) in map {
            let (Obj::Int(id), Obj::Float(n)) = (k, v) else {
                self.channels.fail("own_targets");
                return;
            };
            if !seat_id(id) || !(0.0..=1e8).contains(&n) || unique.insert(id, n).is_some() {
                self.channels.fail("own_targets");
                return;
            }
        }
        for (id, n) in unique {
            if self.target_totals.len() >= MAX_SEATS && !self.target_totals.contains_key(&id) {
                self.channels.limit("own_targets", "seat_limit", Some(t), self.sec);
                self.truncated = true;
                return;
            }
            if self.target_totals.insert(id, n) != Some(n) {
                row!(self, t, state.own_targets, id, n);
            }
        }
    }
}

#[test]
fn research_target_counters_are_cumulative_and_bounded() {
    use std::io::Write;
    let packed = |raw: &[u8]| {
        let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(raw).unwrap();
        Value::Bytes(encoder.finish().unwrap())
    };
    let first = packed(&[0x81, 4, 0xca, 0x41, 0x10, 0, 0]);
    let mut trace = Trace {
        lesta26: true,
        ..Trace::default()
    };
    trace.own_targets(0., Some(&first));
    trace.own_targets(1., Some(&first));
    trace.own_targets(2., Some(&packed(&[0x81, 4, 0xca, 0x7f, 0x80, 0, 0])));
    trace.own_targets(3., Some(&packed(&[0x81, 4, 0xca, 0x41])));
    trace.own_targets(4., Some(&packed(&[0; 4097])));
    trace.own_targets(5., Some(&Value::Bytes(vec![0; 2049])));
    assert_eq!(trace.state.own_targets, vec![(None, 0, 1, 4, 9.)]);
    assert_eq!(serde_json::json!(trace.channels)["own_targets"]["errors"], 4);
}
