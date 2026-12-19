//! Decoder support is different from seeing an event. The packet-only trace cannot
//! identify the reason a server did not send a packet, or prove a reconnect.
use super::{ms, Decoder, Sec, Trace, MAX_ROWS};
use crate::live::defs::Defs;
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Default, Serialize)]
struct Channel {
    supported: Option<bool>,
    errors: u32,
    truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    truncated_clock_ms: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    truncated_at_sec: Sec,
    #[serde(skip_serializing_if = "Option::is_none")]
    stopped: Option<(&'static str, Option<u32>, Sec)>,
}

#[derive(Default, Serialize)]
#[serde(transparent)]
pub(super) struct Channels(BTreeMap<&'static str, Channel>);

impl Channels {
    pub(super) fn infer(defs: &Defs) -> Self {
        let mut channels = Self::default();
        let entity = |class| defs.entities.iter().find(|e| e.name == class);
        let vehicle = entity("Vehicle");
        let method = |class, name| entity(class).is_some_and(|e| e.methods.iter().any(|m| m.name == name));
        let prop = |class, name| entity(class).is_some_and(|e| e.client.iter().any(|(k, _)| k == name));
        let field = |name| defs.players.player.values().any(|k| k == name);
        let lesta = defs.version == "26_12_0";
        let mut set = |name, supported: bool| channels.0.entry(name).or_default().supported = Some(supported);
        set("roster", field("shipId"));
        set("ship_components", field("shipComponents") || lesta && field("k37"));
        set("loading", field("isClientLoaded") || field("isConnected"));
        for key in ["positions", "visibility", "attitude"] {
            set(key, vehicle.is_some());
        }
        set("health", prop("Vehicle", "health"));
        set("max_health", prop("Vehicle", "maxHealth"));
        set("visibility_raw", prop("Vehicle", "visibilityFlags"));
        set("conditions", prop("Vehicle", "regenerationHealth") || prop("Vehicle", "isOnForsage"));
        set("dot", prop("Vehicle", "dotDamage"));
        set("vision", prop("Avatar", "visibilityDistances"));
        set("weather_limits", prop("Avatar", "weatherParams"));
        set("buffs", prop("Vehicle", "state"));
        set("pick_details", prop("BattleLogic", "state"));
        set("motion", prop("Vehicle", "serverSpeedRaw") || prop("Vehicle", "burningFlags"));
        set("own", method("Avatar", "receiveDamageStat"));
        set("damage", method("Vehicle", "receiveDamagesOnShip"));
        set("damage_parts", lesta && method("Vehicle", "receiveDamagesOnShip"));
        set("consumables", method("Vehicle", "onConsumableUsed") || method("Vehicle", "consumableUsed"));
        set(
            "consumable_status",
            method("Vehicle", "onConsumableInterrupted") || method("Vehicle", "onConsumablePaused"),
        );
        set("deaths", method("Avatar", "receiveVehicleDeath"));
        set("shots", method("Avatar", "receiveArtilleryShots") || method("Avatar", "receiveTorpedoes"));
        set("guns", method("Vehicle", "shootOnClient") || method("Vehicle", "shootATBAGuns"));
        set(
            "aircraft",
            method("Avatar", "receivePlaneProjectilePack") || method("Avatar", "receivePlaneRocketPacks"),
        );
        set("depth", method("Avatar", "receiveDepthChargesPacks"));
        set("smoke", method("Avatar", "clientInsideSmoke"));
        set("own_targets", lesta && method("Avatar", "receiveDamageStat"));
        set("clock", prop("BattleLogic", "timeLeft"));
        set("map_border", prop("BattleLogic", "mapBorder"));
        for key in ["weather", "weather_front", "zones", "score", "picks"] {
            set(key, prop("BattleLogic", "state"));
        }
        set("boundaries", true);
        channels
    }

    pub(super) fn fail(&mut self, key: &'static str) {
        let n = &mut self.0.entry(key).or_default().errors;
        *n = n.saturating_add(1);
    }

    pub(super) fn limit(&mut self, key: &'static str, reason: &'static str, clock: Option<u32>, sec: Sec) {
        let ch = self.0.entry(key).or_default();
        if !ch.truncated {
            ch.truncated = true;
            ch.reason = Some(reason);
            ch.truncated_clock_ms = clock;
            ch.truncated_at_sec = sec;
        } else if ch.stopped.is_none() && matches!(ch.reason, Some("pressure_4s" | "regen_sampled" | "motion_sampled")) && matches!(reason, "reserved" | "row_limit")
        {
            ch.stopped = Some((reason, clock, sec));
        }
    }

    /// Reserve slots before the hard ceiling. Dropping a low priority sample
    /// must not consume a sequence number or prevent a later high priority one.
    pub(super) fn allow(&mut self, key: &'static str, seq: u32, clock: u32, sec: Sec) -> bool {
        let reserve = match key {
            "boundaries" | "clock" | "deaths" | "health" | "visibility" | "max_health" => 0,
            "zones" | "score" | "picks" | "pick_details" | "buffs" => 192,
            "damage" | "own" => 384,
            "damage_parts" | "consumables" | "shots" | "loading" => 1536,
            "positions" | "attitude" => 4096,
            "motion" | "conditions" | "guns" | "dot" | "aircraft" | "visibility_raw" | "depth" | "smoke" => 6656,
            _ => 3072,
        };
        if seq < MAX_ROWS - reserve {
            return true;
        }
        self.limit(key, if seq < MAX_ROWS { "reserved" } else { "row_limit" }, Some(clock), sec);
        false
    }
}

impl Trace {
    pub(in super::super) fn packet_error(&mut self, d: &Decoder, kind: u32, data: &[u8]) {
        self.error();
        let name = || {
            let id = i32::from_le_bytes(*data.first_chunk::<4>()?) as i64;
            let def = d.defs.entities.get(d.entities.get(&id)?.def)?;
            let i = u32::from_le_bytes(*data.get(4..)?.first_chunk::<4>()?) as usize;
            match kind {
                7 => Some(def.client.get(i)?.0.as_str()),
                8 => Some(def.methods.get(i)?.name.as_str()),
                _ => None,
            }
        };
        let key = match (kind, name()) {
            (3 | 4, _) => "visibility",
            (10 | 0x2c, _) => "positions",
            (crate::live::lesta::ROSTER, _) | (_, Some("onArenaStateReceived" | "onGameRoomStateChanged")) => "roster",
            (_, Some("health" | "isAlive")) => "health",
            (_, Some("maxHealth")) => "max_health",
            (_, Some("visibilityFlags" | "isInvisible")) => "visibility_raw",
            (_, Some("dotDamage")) => "dot",
            (_, Some("regenerationHealth" | "isOnForsage")) => "conditions",
            (_, Some("visibilityDistances")) => "vision",
            (_, Some("weatherParams")) => "weather_limits",
            (_, Some("receiveDamagesOnShip")) => "damage",
            (_, Some("receiveVehicleDeath")) => "deaths",
            (_, Some("receiveDamageStat")) => "own",
            (_, Some("timeLeft" | "duration" | "battleStage")) => "clock",
            (_, Some("serverSpeedRaw" | "maxServerSpeedRaw" | "burningFlags" | "regeneratedHealth" | "regenCrewHpLimit")) => "motion",
            _ => "unassigned",
        };
        self.channels.fail(key);
    }

    pub(in super::super) fn observe_clock(&mut self, kind: u32, clock: f64) {
        // The replay terminator's time is zero. It is never a new segment.
        if matches!(kind, 0x22 | u32::MAX) {
            return;
        }
        let Some(now) = ms(clock) else {
            self.bad_clock = true;
            self.channels.fail("clock");
            return;
        };
        let Some(previous) = self.last_clock.replace(now) else {
            return;
        };
        let reason = if now < previous {
            2
        } else if now - previous > 5000 {
            1
        } else {
            return;
        };
        if reason == 2 {
            self.bad_clock = true;
            for ship in self.ships.values_mut() {
                ship.position_due = None;
                ship.motion_due = 0;
                ship.conditions_due = 0;
                ship.pending = None;
            }
        }
        self.boundary(now, reason, previous, self.sec);
    }

    pub(super) fn boundary(&mut self, clock: u32, reason: u8, previous: u32, previous_sec: Sec) {
        self.breaks = self.breaks.saturating_add(1);
        self.sec = None;
        if self.state.boundaries.len() >= 128 {
            self.channels.limit("boundaries", "event_limit", Some(clock), previous_sec);
            self.truncated = true;
            return;
        }
        row!(self, clock, state.boundaries, reason, previous, previous_sec);
    }
}

#[test]
fn low_priority_sampling_and_exhaustion_are_distinct() {
    let mut c = Channels::default();
    c.limit("positions", "pressure_4s", Some(800000), Some(770));
    assert!(!c.allow("positions", MAX_ROWS - 2000, 910000, Some(880)));
    assert!(!c.allow("positions", MAX_ROWS, 920000, Some(890)));
    assert!(c.allow("damage", MAX_ROWS - 2000, 910000, Some(880)));
    assert!(c.allow("health", MAX_ROWS - 1, 920000, Some(890)));
    let status = &c.0["positions"];
    assert_eq!(status.reason, Some("pressure_4s"));
    assert_eq!(status.stopped, Some(("reserved", Some(910000), Some(880))));
}
