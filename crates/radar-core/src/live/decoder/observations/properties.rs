//! Named client properties only. Keep observed dynamic maximum health separate
//! from the roster value. Do not turn absence or a failed decode into zero.
use super::{number, Decoder, Entity, Int, Num, Trace, Value};

pub(super) type Buff = (i64, Int, Int, Num, Num, Num, Int, Int);

impl Trace {
    pub(super) fn properties(&mut self, d: &Decoder, ent: &Entity, id: i64, kind: u32, data: &[u8], clock: u32) {
        let ty = &d.defs.types;
        let get = |name| ent.get(&d.defs, name);
        let change = if kind == 7 {
            let Some(i) = data.get(4..8).and_then(|s| s.first_chunk::<4>()).map(|s| u32::from_le_bytes(*s) as usize) else {
                return;
            };
            let Some((name, _)) = d.defs.entities[ent.def].client.get(i) else { return };
            if !matches!(
                name.as_str(),
                "maxHealth" | "dotDamage" | "isInvisible" | "visibilityFlags" | "regenerationHealth" | "isOnForsage" | "state"
            ) {
                return;
            }
            name.as_str()
        } else {
            ""
        };
        let last = self.ships.get_mut(&id).expect("bounded by packet");
        if kind == 5 || change == "maxHealth" {
            if let Some(hp) = get("maxHealth").and_then(number).filter(|n| *n > 0. && *n <= 10_000_000.) {
                if kind == 5 || last.max_health != Some(hp) {
                    row!(self, clock, state.max_health, id, hp);
                    last.max_health = Some(hp);
                }
            } else if change == "maxHealth" {
                self.channels.fail("max_health");
            }
        }
        if kind == 5 || matches!(change, "isInvisible" | "visibilityFlags") {
            let raw = (get("visibilityFlags").and_then(Value::int), get("isInvisible").and_then(Value::int));
            if raw != (None, None) && (kind == 5 || last.visibility_raw != Some(raw)) {
                row!(self, clock, state.visibility_raw, id, raw.0, raw.1);
                last.visibility_raw = Some(raw);
            }
        }
        if kind == 5 || change == "isOnForsage" || (change == "regenerationHealth" && clock >= last.conditions_due) {
            let flags = (get("isOnForsage").and_then(Value::int), get("regenerationHealth").and_then(number));
            if flags != (None, None) && (kind == 5 || last.conditions != Some(flags)) {
                row!(self, clock, state.conditions, id, flags.0, flags.1);
                last.conditions = Some(flags);
                last.conditions_due = clock + 2000;
            }
        }
        if kind == 5 || kind == 0x23 || change == "dotDamage" {
            if let Some(dot) = get("dotDamage") {
                let amount = |key| dot.field(ty, key).and_then(number).filter(|n| *n >= 0.);
                let raw = (amount("burnDamage"), amount("floodDamage"));
                if raw == (None, None) {
                    self.channels.fail("dot");
                } else if kind == 5 || last.dot != Some(raw) {
                    row!(self, clock, state.dot, id, raw.0, raw.1);
                    last.dot = Some(raw);
                }
            }
        }
        if kind != 5 && kind != 0x23 && change != "state" {
            return;
        }
        let buffs = get("state")
            .and_then(|s| s.field(ty, "buffs"))
            .and_then(|s| s.field(ty, "buffItems"))
            .and_then(Value::list);
        let Some(buffs) = buffs else {
            return;
        };
        if buffs.len() > 32 {
            self.channels.limit("buffs", "item_limit", Some(clock), self.sec);
            self.truncated = true;
            return;
        }
        let mut current = Vec::with_capacity(buffs.len());
        for buff in buffs {
            let int = |name| buff.field(ty, name).and_then(Value::int);
            let num = |name| buff.field(ty, name).and_then(number);
            let Some(param) = int("paramsId") else {
                self.channels.fail("buffs");
                return;
            };
            current.push((
                param,
                int("level"),
                int("entitySubtypeId"),
                num("startTime"),
                num("duration"),
                num("endTime"),
                int("source"),
                int("buffType"),
            ));
        }
        if last.buffs.as_ref() != Some(&current) && (!current.is_empty() || last.buffs.is_some()) {
            last.buffs = Some(current.clone());
            if self.buff_items + current.len() > 8192 {
                self.channels.limit("buffs", "item_limit", Some(clock), self.sec);
                self.truncated = true;
                return;
            }
            self.buff_items += current.len();
            row!(self, clock, state.buffs, id, current);
        }
    }

    pub(super) fn vision(&mut self, d: &Decoder, ent: &Entity, clock: u32) {
        let read = |obj, field| ent.get(&d.defs, obj).and_then(|v| v.field(&d.defs.types, field)).and_then(number);
        let dist = |key| read("visibilityDistances", key);
        let now = (dist("byShip"), dist("byPlane"), dist("bySmoke"));
        if now != (None, None, None) && self.state.vision.last().is_none_or(|r| (r.3, r.4, r.5) != now) {
            row!(self, clock, state.vision, now.0, now.1, now.2);
        }
        let weather = |key| read("weatherParams", key);
        let w = (
            weather("maxVisibilityDistance"),
            weather("maxVisibilityDistanceByPlane"),
            weather("maxShipVisionDistance"),
            weather("maxPlaneVisionDistance"),
        );
        if w != (None, None, None, None) && self.state.weather_limits.last().is_none_or(|r| (r.3, r.4, r.5, r.6) != w) {
            row!(self, clock, state.weather_limits, w.0, w.1, w.2, w.3);
        }
    }
}
