//! Optional, bounded research trace. Read the received entity properties before the model
//! substitutes defaults. Never feed this trace back into the model, the UI or the parser.
use super::{Decoder, Entity, Obj, Player, Value};
use serde::Serialize;
use serde_json::{json, Value as Json};
use std::collections::BTreeMap;

const MAX_SEATS: usize = 64;
const MAX_ROWS: u32 = 48_000;
type Sec = Option<i64>;
type Num = Option<f64>;
type Int = Option<i64>;

// Every row starts with battle second (unknown outside stage zero), replay ms and
// global sequence. Neither a repeated second nor a clock reset loses an event.
#[derive(Default, Serialize)]
struct State {
    boundaries: Vec<(Sec, u32, u32, u8, u32, Sec)>,
    weather: Vec<(Sec, u32, u32, i64)>,
    weather_front: Vec<(Sec, u32, u32, Int, Int, Int, Num, Num)>,
    map_border: Vec<(Sec, u32, u32, Int, Num, Num, Num, Num, Num)>,
    positions: Vec<(Sec, u32, u32, i64, i32, i32)>,
    attitude: Vec<(Sec, u32, u32, i64, u32, u32, u32, Int, Option<u32>, Int)>,
    visibility: Vec<(Sec, u32, u32, i64, u8)>,
    health: Vec<(Sec, u32, u32, i64, Num, Int)>,
    max_health: Vec<(Sec, u32, u32, i64, f64)>,
    dot: Vec<(Sec, u32, u32, i64, Num, Num)>,
    visibility_raw: Vec<(Sec, u32, u32, i64, Int, Int)>,
    conditions: Vec<(Sec, u32, u32, i64, Int, Num)>,
    vision: Vec<(Sec, u32, u32, Num, Num, Num)>,
    weather_limits: Vec<(Sec, u32, u32, Num, Num, Num, Num)>,
    buffs: Vec<(Sec, u32, u32, i64, Vec<Buff>)>,
    pick_details: Vec<(Sec, u32, u32, usize, i64, Vec<i64>)>,
    motion: Vec<(Sec, u32, u32, i64, Num, Num, Int, Num, Num)>,
    own: Vec<(Sec, u32, u32, i64, i64, f64)>,
    own_targets: Vec<(Sec, u32, u32, i64, f64)>,
    clock: Vec<(Sec, u32, u32, Int, Int)>,
    score: Vec<(Sec, u32, u32, i64, i64)>,
    zones: Vec<(Sec, u32, u32, i64, Int, Int, Num)>,
    picks: Vec<(Sec, u32, u32, i64, i64)>,
    loading: Vec<(Sec, u32, u32, i64, Int, Int, Int, Int)>,
}

#[derive(Default, Serialize)]
struct Events {
    guns: Vec<(Sec, u32, u32, i64, u8, Int)>,
    aircraft: Vec<(Sec, u32, u32, i64, Int, u32, usize, u8)>,
    depth: Vec<(Sec, u32, u32, i64, u32, usize)>,
    smoke: Vec<(Sec, u32, u32, u8, Num)>,
    damage: Vec<(Sec, u32, u32, Int, i64, f64)>,
    damage_parts: Vec<(Sec, u32, u32, u32, f64, f64)>,
    deaths: Vec<(Sec, u32, u32, Int, i64, Int, Num)>,
    consumables: Vec<(Sec, u32, u32, i64, Num, Int)>,
    consumable_status: Vec<(Sec, u32, u32, i64, i64, u8)>,
    shots: Vec<(Sec, u32, u32, i64, Int, usize, u8)>,
}

#[derive(Default)]
struct Last {
    max_health: Num,
    dot: Option<(Num, Num)>,
    visibility_raw: Option<(Int, Int)>,
    conditions: Option<(Int, Num)>,
    conditions_due: u32,
    buffs: Option<Vec<Buff>>,
    visible: Option<bool>,
    position_due: Option<u32>,
    pending: Option<(Sec, u32, i32, i32)>,
    motion_due: u32,
    health: Option<(Num, Int)>,
    motion: Option<(Num, Num, Int, Num, Num)>,
}

#[derive(Default)]
pub(super) struct Trace {
    lesta26: bool,
    channels: quality::Channels,
    position_flush: Vec<(u32, u32, Sec)>,
    last_clock: Option<u32>,
    breaks: u32,
    first_valid_sec: Sec,
    pressure: bool,
    state: State,
    events: Events,
    errors: u32,
    invalid: u32,
    seq: u32,
    truncated: bool,
    bad_clock: bool,
    sec: Sec,
    last_valid_sec: Sec,
    ships: BTreeMap<i64, Last>,
    roster: BTreeMap<i64, Seat>,
    rules: Rules,
    points: Vec<i64>,
    zones: BTreeMap<i64, (Int, Int, Num)>,
    teams: BTreeMap<i64, i64>,
    score: [Int; 2],
    drops: Vec<Option<(i64, Vec<i64>)>>,
    pick_owners: usize,
    buff_items: usize,
    target_totals: BTreeMap<i64, f64>,
}

impl Decoder {
    /// Enable before feeding any packets, only for battles being logged.
    /// Idempotent when already active so live inference and logging share one trace.
    pub fn enable_research(&mut self) {
        if self.research.is_some() {
            return;
        }
        self.research = Some(Box::new(Trace {
            channels: quality::Channels::infer(&self.defs),
            lesta26: self.defs.version == "26_12_0",
            ..Trace::default()
        }));
    }

    pub fn take_research(&mut self) -> Option<Json> {
        let trace = self.research.take()?;
        Some(trace.finish(self))
    }
}

fn ms(clock: f64) -> Option<u32> {
    (0.0..=86400.0).contains(&clock).then(|| (clock * 1000.0).round() as u32)
}

fn seat_id(id: i64) -> bool {
    (1..=i32::MAX as i64).contains(&id)
}

fn number(v: &Value) -> Num {
    v.float().or_else(|| v.int().map(|n| n as f64)).filter(|n| n.abs() <= 1e9)
}

fn point((x, z): (f64, f64)) -> Option<(i32, i32)> {
    (x.abs() <= 1e6 && z.abs() <= 1e6).then(|| ((x * 10.0).round() as i32, (z * 10.0).round() as i32))
}

// Keep the received f32 words exactly. In particular the first float after
// the position in 0x0a belongs to positionError, not to the direction.
fn direction(kind: u32, data: &[u8]) -> Option<[u32; 3]> {
    let at = match kind {
        5 => 26,
        10 if data.len() == 45 && data[4..8] == [0; 4] => 32,
        0x2c if data.len() == 32 && data[4..8] == [0; 4] => 20,
        _ => return None,
    };
    let word = |i: usize| {
        let n = f32::from_le_bytes(data.get(i..i + 4)?.try_into().ok()?);
        (n.abs() <= std::f32::consts::PI).then_some(n.to_bits())
    };
    Some([word(at)?, word(at + 4)?, word(at + 8)?])
}

// An optional stream cannot crowd out the roster, rules or final settlement.
macro_rules! row {
    ($trace:ident, $clock:expr, $group:ident.$key:ident, $($value:expr),+) => {
        if $trace.channels.allow(stringify!($key),$trace.seq,$clock,$trace.sec) {
            $trace.seq += 1;
            $trace.$group.$key.push(($trace.sec,$clock,$trace.seq,$($value),+));
        } else {
            $trace.truncated = true;
        }
    };
}

mod joint_export;
mod ordnance;
mod properties;
mod quality;
pub use joint_export::{JointCursor, JointWatermark};
use properties::Buff;

impl Trace {
    pub(super) fn error(&mut self) {
        self.errors = self.errors.saturating_add(1);
    }

    pub(super) fn channel_error(&mut self, key: &'static str) {
        self.error();
        self.channels.fail(key);
    }

    fn invalid(&mut self) {
        self.invalid = self.invalid.saturating_add(1);
    }

    pub(super) fn packet(&mut self, d: &Decoder, kind: u32, data: &[u8]) {
        if !matches!(kind, 1 | 3..=5 | 7 | 10 | 0x23 | 0x2c) {
            return;
        }
        let Some(clock) = ms(d.clock) else {
            self.bad_clock = true;
            return;
        };
        let Some(id) = data.first_chunk::<4>().map(|i| i32::from_le_bytes(*i) as i64).filter(|&id| seat_id(id)) else {
            return;
        };
        let Some(ent) = d.entities.get(&id) else { return };
        let name = d.defs.entities[ent.def].name.as_str();
        if name == "Avatar" && Some(id) == d.me && matches!(kind, 1 | 7 | 0x23) {
            self.vision(d, ent, clock);
            return;
        }
        if kind == 1 { return; }
        if name == "BattleLogic" {
            if matches!(kind, 5 | 7 | 0x23) {
                self.logic(d, ent, clock);
            }
            return;
        }
        if name != "Vehicle" {
            if matches!(kind, 5 | 7 | 0x23) {
                self.zone(d, ent, id, clock);
            }
            return;
        }
        if !self.ships.contains_key(&id) && self.ships.len() >= MAX_SEATS {
            for key in ["visibility", "health", "positions", "attitude", "motion"] {
                self.channels.limit(key, "seat_limit", Some(clock), self.sec);
            }
            self.truncated = true;
            return;
        }
        self.ships.entry(id).or_default();
        let visible = !d.away.contains(&id);
        if visible && matches!(kind, 5 | 7 | 0x23) {
            self.properties(d, ent, id, kind, data, clock);
        }
        let last = self.ships.get_mut(&id).expect("entry above");
        let transition = last.visible != Some(visible);
        if transition {
            // EntityLeave/Enter have no position. Keep the last actual position
            // packet with its own timestamp, never re-date a stale coordinate.
            if let Some((sec, at, x, z)) = last.pending.take() {
                if self.position_flush.len() >= 2048 {
                    self.channels.limit("positions", "flush_limit", Some(clock), self.sec);
                    self.truncated = true;
                } else if self.channels.allow("positions", self.seq, clock, self.sec) {
                    self.seq += 1;
                    self.state.positions.push((sec, at, self.seq, id, x, z));
                    self.position_flush.push((self.seq, clock, self.sec));
                } else {
                    self.truncated = true;
                }
            }
            last.position_due = None;
            last.visible = Some(visible);
            row!(self, clock, state.visibility, id, u8::from(visible));
        }
        if visible && matches!(kind, 5 | 10 | 0x2c) {
            if kind == 0x2c && (data.len() < 20 || data[4..8] != [0; 4]) {
                self.channels.fail("positions");
                return;
            }
            if let Some((x, z)) = d.place.get(&id).copied().and_then(point) {
                if last.position_due.is_none_or(|due| clock >= due) {
                    row!(self, clock, state.positions, id, x, z);
                    if let Some([yaw, second, third]) = direction(kind, data) {
                        let get = |name| ent.get(&d.defs, name);
                        let sign = get("speedSignDir").and_then(Value::int).filter(|n| (-1..=1).contains(n));
                        let rudder = get("ruddersAngle")
                            .and_then(number)
                            .filter(|n| n.abs() <= std::f64::consts::PI)
                            .map(|n| (n as f32).to_bits());
                        let engine = get("engineDir").and_then(Value::int).filter(|n| (-1..=1).contains(n));
                        row!(self, clock, state.attitude, id, yaw, second, third, sign, rudder, engine);
                    } else {
                        self.channels.fail("attitude");
                    }
                    let dense = self.pressure && self.seq >= 32_000 && self.state.health.len() >= 8_000;
                    if dense {
                        self.channels.limit("positions", "pressure_4s", Some(clock), self.sec);
                        self.channels.limit("attitude", "pressure_4s", Some(clock), self.sec);
                        self.truncated = true;
                    }
                    last.position_due = Some(clock + if dense { 4000 } else { 2000 });
                    last.pending = None;
                } else {
                    last.pending = Some((self.sec, clock, x, z));
                }
            } else {
                self.channels.fail("positions");
            }
        }
        if !matches!(kind, 5 | 7) || !visible {
            return;
        }
        if kind == 7 {
            let Some(i) = data.get(4..8).and_then(|b| b.first_chunk::<4>()).map(|b| u32::from_le_bytes(*b) as usize) else {
                return;
            };
            let Some((name, _)) = d.defs.entities[ent.def].client.get(i) else { return };
            if !matches!(
                name.as_str(),
                "health" | "isAlive" | "regeneratedHealth" | "regenCrewHpLimit" | "burningFlags" | "serverSpeedRaw" | "maxServerSpeedRaw"
            ) {
                return;
            }
            if matches!(name.as_str(), "serverSpeedRaw" | "maxServerSpeedRaw") && clock < last.motion_due {
                return;
            }
        }
        let get = |key| ent.get(&d.defs, key);
        let num = |key| get(key).and_then(number);
        let int = |key| get(key).and_then(Value::int);
        let hp = num("health").filter(|v| *v >= 0.0);
        let alive = int("isAlive").filter(|v| matches!(v, 0 | 1));
        if kind == 5 || last.health != Some((hp, alive)) {
            row!(self, clock, state.health, id, hp, alive);
            last.health = Some((hp, alive));
        }
        let motion = (
            num("regeneratedHealth"),
            num("regenCrewHpLimit"),
            int("burningFlags"),
            num("serverSpeedRaw"),
            num("maxServerSpeedRaw"),
        );
        let changed = last.motion.is_none_or(|m| (m.0, m.1, m.2) != (motion.0, motion.1, motion.2));
        let fast_regen = changed && last.motion.is_some_and(|m| m.2 == motion.2) && clock < last.motion_due;
        if self.pressure && fast_regen {
            self.channels.limit("motion", "regen_sampled", Some(clock), self.sec);
            self.truncated = true;
        } else if (changed || clock >= last.motion_due) && last.motion != Some(motion) && motion != (None, None, None, None, None) {
            row!(self, clock, state.motion, id, motion.0, motion.1, motion.2, motion.3, motion.4);
            last.motion = Some(motion);
            if self.pressure {
                self.channels.limit("motion", "motion_sampled", Some(clock), self.sec);
                self.truncated = true;
                last.motion_due = clock + 5000;
            } else {
                last.motion_due = clock + 2000;
            }
        }
    }

    fn finish(mut self, d: &Decoder) -> Json {
        // A duplicate outside the retained prefix would make the account join ambiguous.
        if d.players.len() > MAX_SEATS {
            self.truncated = true;
            self.channels.limit("roster", "seat_limit", self.last_clock, self.sec);
        }
        for id in &self.points {
            let point = d.place.get(id).copied().filter(|(x, z)| x.abs() <= 1e6 && z.abs() <= 1e6);
            let radius = d.entities.get(id).and_then(|e| e.get(&d.defs, "radius")).and_then(number).filter(|r| *r > 0.);
            self.rules.zones.push((*id, point.map(|v| v.0), point.map(|v| v.1), radius));
        }
        json!({
            "rules":self.rules,
            "roster":self.seats(d),
            "ship_state":self.state,
            "combat_events":self.events,
            "quality":{"decode_errors":self.errors,"invalid_observations":self.invalid,"truncated":self.truncated,
                       "channels":self.channels,"position_flush":self.position_flush,"clock_discontinuities":self.breaks,
                       "segment_count":self.breaks.saturating_add(u32::from(self.last_clock.is_some())),
                       "first_valid_sec":self.first_valid_sec,
                       "last_valid_sec":self.last_valid_sec,"clock_quality":if self.bad_clock {"invalid"} else if self.last_valid_sec.is_some() {"observed"} else {"unknown"}}
        })
    }
}

#[derive(Default)]
struct Seat {
    player: Option<i64>,
    conflict: bool,
    hp: Option<(i64, u32, Sec)>,
    components: Option<(BTreeMap<String, String>, u32, Sec)>,
    loading: Option<[Int; 4]>,
    bot: Option<bool>,
}

fn components(value: &Obj) -> Option<BTreeMap<String, String>> {
    let Obj::Dict(fields) = value else { return None };
    if fields.len() > 96 {
        return None;
    }
    let mut items = BTreeMap::new();
    for (k, v) in fields {
        let (Obj::Bytes(k), Obj::Bytes(v)) = (k, v) else { continue };
        if k.len() > 32 || v.is_empty() || v.len() > 96 || !v.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'_') {
            continue;
        }
        let key = std::str::from_utf8(k).ok()?;
        if !matches!(
            key,
            "airshipPlane"
                | "wcs"
                | "missiles"
                | "airArmament"
                | "antiMissile"
                | "waves"
                | "specials"
                | "auxiliaryPlane"
                | "hull"
                | "artillery"
                | "engine"
                | "atba"
                | "airDefense"
                | "airDefence"
                | "antiAir"
                | "torpedoes"
                | "airSupport"
                | "radars"
                | "abilities"
                | "fighters"
                | "fighter"
                | "scout"
                | "flightControl"
                | "bomber"
                | "torpedoBomber"
                | "diveBomber"
                | "rocketPlane"
                | "skipBomber"
                | "aircraft"
                | "fireControl"
                | "directors"
                | "pinger"
                | "depthCharges"
                | "sonar"
                | "finders"
                | "mineBomber"
                | "cruiseMissile"
                | "secondaryArtillery"
                | "missileAirDefense"
                | "manualAirDefense"
                | "minefield"
        ) {
            continue;
        }
        if items.insert(key.to_owned(), std::str::from_utf8(v).ok()?.to_owned()).is_some() {
            return None;
        }
    }
    (!items.is_empty()).then_some(items)
}

impl Trace {
    pub(super) fn roster(&mut self, clock: f64, p: &Player, fields: &[(&str, &Obj)]) {
        if p.list == 2 {
            return;
        }
        let Some(clock) = ms(clock) else {
            self.bad_clock = true;
            return;
        };
        let Some(id) = p.vehicle.filter(|&v| seat_id(v)) else { return };
        if self.roster.len() >= MAX_SEATS && !self.roster.contains_key(&id) {
            self.channels.limit("roster", "seat_limit", Some(clock), self.sec);
            self.truncated = true;
            return;
        }
        let seat = self.roster.entry(id).or_default();
        if seat.player.replace(p.id).is_some_and(|old| old != p.id) || seat.conflict {
            seat.conflict = true;
            self.teams.remove(&id);
            self.channels.fail("roster");
            self.invalid();
            return;
        }
        if let Some(team) = p.team {
            self.teams.insert(id, team);
        }
        if let Some(hp) = p.max_hp.filter(|h| (1..=10_000_000).contains(h)) {
            if seat.hp.is_none() {
                seat.hp = Some((hp, clock, self.sec))
            }
        }
        let mut flags = seat.loading.unwrap_or_default();
        for &(name, v) in fields {
            let flag = match v {
                Obj::Int(i @ (0 | 1)) => Some(*i),
                Obj::Bool(b) => Some(i64::from(*b)),
                _ => None,
            };
            match name {
                "shipComponents" | "k37" if seat.components.is_none() && (name == "shipComponents" || self.lesta26) => {
                    seat.components = components(v).map(|c| (c, clock, self.sec));
                    if seat.components.is_none() {
                        self.channels.fail("ship_components");
                    }
                }
                "isBot" => seat.bot = flag.map(|b| b == 1),
                "isConnected" => flags[0] = flag,
                "isClientLoaded" => flags[1] = flag,
                "isLeaver" => flags[2] = flag,
                "prebattleId" => flags[3] = if let Obj::Int(n) = v { Some(*n) } else { None },
                _ => {}
            }
        }
        if flags != [None; 4] && seat.loading != Some(flags) {
            row!(self, clock, state.loading, id, flags[0], flags[1], flags[2], flags[3]);
            seat.loading = Some(flags);
        }
    }

    fn seats(&self, d: &Decoder) -> Vec<Json> {
        let mut out = Vec::new();
        for p in d.players.iter().take(MAX_SEATS).filter(|p| p.list != 2) {
            let Some(id) = p.vehicle.filter(|&v| seat_id(v)) else { continue };
            let Some(seat) = self.roster.get(&id).filter(|s| !s.conflict && s.player == Some(p.id)) else {
                continue;
            };
            let account = p
                .account
                .filter(|a| d.players.len() <= MAX_SEATS && *a > 0 && d.players.iter().filter(|o| o.list != 2 && o.account == Some(*a)).count() == 1);
            out.push(json!({
                "seat_id":id,"vehicle_id":id,"avatar_id":p.avatar.filter(|v|seat_id(*v)),
                "player_id":p.id,"team_id":p.team,"ship_id":p.ship.filter(|s|(1..=u32::MAX as i64).contains(s)),
                "account_id":account,"is_bot":seat.bot.unwrap_or(p.list==1),"is_self":p.avatar.zip(d.me).map(|(a,b)|a==b),
                "prebattle_id_start":p.division,"max_hp":seat.hp.map(|x|x.0),"max_hp_observed_at":seat.hp.map(|x|x.1),
                "max_hp_observed_sec":seat.hp.and_then(|x|x.2),
                "ship_components":seat.components.as_ref().map(|x|&x.0),
                "components_clock_ms":seat.components.as_ref().map(|x|x.1),
                "components_sec":seat.components.as_ref().and_then(|x|x.2)
            }));
        }
        out
    }
}

#[derive(Default, Serialize)]
struct Rules {
    clock_start_ms: Option<u32>,
    duration_limit: Int,
    initial_score: BTreeMap<i64, i64>,
    win_score: Int,
    lose_score: Int,
    kill_reward_penalty_by_class: BTreeMap<String, (i64, i64)>,
    hold_reward_period: Vec<(i64, i64)>,
    zones: Vec<(i64, Num, Num, Num)>,
}

impl Trace {
    fn logic(&mut self, d: &Decoder, ent: &Entity, clock: u32) {
        let types = &d.defs.types;
        let int = |k| ent.get(&d.defs, k).and_then(Value::int);
        let stage = int("battleStage");
        let left = int("timeLeft").filter(|t| (0..=86400).contains(t));
        let duration = int("duration").filter(|t| (1..=86400).contains(t));
        self.sec = duration.zip(left).filter(|(dur, t)| stage == Some(0) && dur >= t).map(|(dur, t)| dur - t);
        if let Some(sec) = self.sec {
            // Only shed fast motion in a dense HP stream (Arms Race healing).
            // Extrapolating the opening rate to the time limit penalized short games.
            self.pressure |= self.seq >= 26_000 && self.state.health.len() >= 6500;
            if self.last_valid_sec.is_some_and(|s| s > sec) {
                self.bad_clock = true;
                self.boundary(clock, 3, clock, self.last_valid_sec);
                self.sec = Some(sec);
            }
            self.first_valid_sec.get_or_insert(sec);
            self.last_valid_sec = self.sec;
            self.rules.clock_start_ms.get_or_insert(clock);
        }
        if duration.is_some() {
            self.rules.duration_limit = duration;
        }
        if self.state.clock.last().is_none_or(|r| (r.3, r.4) != (stage, left)) {
            row!(self, clock, state.clock, stage, left);
        }
        if let Some(border) = ent.get(&d.defs, "mapBorder") {
            let param = border.field(types, "paramsId").and_then(Value::int);
            let (x, y, z) = match border.field(types, "position") {
                Some(Value::Vec3(x, y, z)) if [x, y, z].iter().all(|v| v.abs() <= 1e7) => (Some(*x), Some(*y), Some(*z)),
                _ => (None, None, None),
            };
            let num = |key| border.field(types, key).and_then(number);
            let now = (param, x, y, z, num("width"), num("length"));
            if now != (None, None, None, None, None, None) && self.state.map_border.last().is_none_or(|r| (r.3, r.4, r.5, r.6, r.7, r.8) != now) {
                row!(self, clock, state.map_border, now.0, now.1, now.2, now.3, now.4, now.5);
            }
        }
        let Some(state) = ent.get(&d.defs, "state") else { return };
        if let Some(front) = state.field(types, "weather").and_then(|w| w.field(types, "globalWeather")) {
            let item = front.field(types, "item");
            let field = |name| item.and_then(|v| v.field(types, name));
            let now = (
                front.field(types, "param").and_then(Value::int),
                field("fromParam").and_then(Value::int),
                field("toParam").and_then(Value::int),
                field("startTime").and_then(number),
                field("endTime").and_then(number),
            );
            if now != (None, None, None, None, None) && self.state.weather_front.last().is_none_or(|r| (r.3, r.4, r.5, r.6, r.7) != now) {
                row!(self, clock, state.weather_front, now.0, now.1, now.2, now.3, now.4);
            }
        }
        if let Some(points) = state.field(types, "controlPoints").and_then(Value::list) {
            if points.len() > 32 {
                self.channels.limit("zones", "zone_limit", Some(clock), self.sec);
                self.truncated = true;
            }
            for id in points.iter().take(32).filter_map(Value::int).filter(|&id| seat_id(id)) {
                if !self.points.contains(&id) && self.points.len() < 32 {
                    self.points.push(id);
                    if let Some(zone) = d.entities.get(&id) {
                        self.zone(d, zone, id, clock);
                    }
                }
            }
        }
        let weather = state.field(types, "weather").and_then(|w| w.field(types, "mainWeather")).and_then(Value::int);
        if let Some(raw) = weather {
            if self.state.weather.last().is_none_or(|row| row.3 != raw) {
                row!(self, clock, state.weather, raw);
            }
        }
        let picked = state.field(types, "drop").and_then(|drop| drop.field(types, "picked")).and_then(Value::list);
        if picked.is_some_and(|items| items.len() > 256) {
            self.channels.limit("picks", "item_limit", Some(clock), self.sec);
            self.channels.limit("pick_details", "item_limit", Some(clock), self.sec);
            self.truncated = true;
        } else if let Some(picked) = picked {
            let mut count = [0; 2];
            for (slot, pick) in picked.iter().enumerate() {
                let owners = pick.field(types, "owners").and_then(Value::list);
                if self.drops.len() <= slot {
                    self.drops.push(None);
                }
                let Some(owners) = owners else {
                    self.channels.fail("pick_details");
                    self.channels.fail("picks");
                    continue;
                };
                if let Some(params) = pick.field(types, "paramsId").and_then(Value::int).filter(|v| *v > 0) {
                    if owners.len() <= MAX_SEATS {
                        let ids = owners.iter().filter_map(Value::int).filter(|v| seat_id(*v)).collect::<Vec<_>>();
                        if ids.len() != owners.len() || ids.iter().enumerate().any(|(i, v)| ids[..i].contains(v)) {
                            self.channels.fail("pick_details");
                            self.channels.fail("picks");
                        } else if self.drops[slot].as_ref().is_none_or(|(p, list)| *p != params || *list != ids) {
                            self.drops[slot] = Some((params, ids.clone()));
                            if self.pick_owners + ids.len() <= 8192 {
                                self.pick_owners += ids.len();
                                row!(self, clock, state.pick_details, slot, params, ids);
                            } else {
                                self.channels.limit("pick_details", "item_limit", Some(clock), self.sec);
                                self.truncated = true;
                            }
                        }
                    } else {
                        self.channels.limit("pick_details", "seat_limit", Some(clock), self.sec);
                        self.channels.limit("picks", "seat_limit", Some(clock), self.sec);
                        self.truncated = true;
                    }
                } else {
                    self.channels.fail("pick_details");
                }
                let team = owners.iter().take(MAX_SEATS).filter_map(Value::int).find_map(|id| self.teams.get(&id));
                if let Some(t @ (0 | 1)) = team {
                    count[*t as usize] += 1;
                }
            }
            self.drops.truncate(picked.len());
            if self.state.picks.last().is_none_or(|r| [r.3, r.4] != count) {
                row!(self, clock, state.picks, count[0], count[1]);
            }
        }
        let Some(m) = state.field(types, "missions") else { return };
        let rows = |k| m.field(types, k).and_then(Value::list).unwrap_or_default().iter().take(32);
        let pair = |v: &Value, a, b| Some((v.field(types, a)?.int()?, v.field(types, b)?.int()?));
        for (team, value) in rows("teamsScore").filter_map(|r| pair(r, "teamId", "score")) {
            if !matches!(team, 0 | 1) {
                continue;
            }
            self.rules.initial_score.entry(team).or_insert(value);
            if self.score[team as usize].replace(value) != Some(value) {
                row!(self, clock, state.score, team, value);
            }
        }
        if self.rules.win_score.is_none() {
            self.rules.win_score = m.field(types, "teamWinScore").and_then(Value::int);
        }
        if self.rules.lose_score.is_none() {
            self.rules.lose_score = m.field(types, "teamLoseScore").and_then(Value::int);
        }
        if self.rules.hold_reward_period.is_empty() {
            self.rules.hold_reward_period = rows("hold").filter_map(|h| pair(h, "reward", "period")).collect();
        }
        if self.rules.kill_reward_penalty_by_class.is_empty() {
            for k in rows("kill") {
                let Some(Value::Str(class)) = k.field(types, "shipType") else { continue };
                if class.is_empty() || class.len() > 32 || !class.iter().all(u8::is_ascii_alphabetic) {
                    continue;
                }
                if let Some(values) = pair(k, "reward", "penalty") {
                    self.rules.kill_reward_penalty_by_class.insert(String::from_utf8_lossy(class).into_owned(), values);
                }
            }
        }
    }

    fn zone(&mut self, d: &Decoder, z: &Entity, id: i64, clock: u32) {
        if !self.points.contains(&id) {
            return;
        }
        let owner = z.get(&d.defs, "teamId").and_then(Value::int);
        let capture = z.get(&d.defs, "componentsState").and_then(|v| v.field(&d.defs.types, "captureLogic"));
        let part = |name| capture.and_then(|v| v.field(&d.defs.types, name));
        let invader = part("invaderTeam").and_then(Value::int);
        let progress = part("progress").and_then(number);
        let key = (owner, invader, progress);
        if self.zones.insert(id, key) != Some(key) {
            row!(self, clock, state.zones, id, owner, invader, progress);
        }
    }
}
impl Trace {
    fn valid_time(&mut self, clock: f64) -> Option<u32> {
        let t = ms(clock);
        self.bad_clock |= t.is_none();
        t
    }

    pub(super) fn damage(&mut self, clock: f64, by: i64, id: i64, value: f64, parts: Option<(f64, f64)>) {
        let Some(t) = self.valid_time(clock) else { return };
        if !seat_id(id) || !(0.0..=1e8).contains(&value) {
            self.channels.fail("damage");
            self.invalid();
            return;
        }
        let before = self.seq;
        row!(self, t, events.damage, seat_id(by).then_some(by), id, value);
        if let Some((instant, periodic)) = parts {
            if !(0.0..=1e8).contains(&instant) || !(0.0..=1e8).contains(&periodic) || instant + periodic != value {
                self.channels.fail("damage_parts");
                self.invalid();
            } else if self.seq > before {
                row!(self, t, events.damage_parts, before + 1, instant, periodic);
            } else {
                self.channels.limit("damage_parts", "parent_limit", Some(t), self.sec);
            }
        }
    }

    pub(super) fn own(&mut self, clock: f64, weapon: i64, kind: i64, value: f64) {
        let Some(t) = self.valid_time(clock) else { return };
        if !matches!(kind, 0 | 2 | 3) {
            return;
        }
        if !(0.0..=1e10).contains(&value) {
            self.channels.fail("own");
            self.invalid();
            return;
        }
        row!(self, t, state.own, weapon, kind, value);
    }

    pub(super) fn death(&mut self, clock: f64, killed: Int, by: Int, reason: Int, credit: Num) {
        let Some(t) = self.valid_time(clock) else { return };
        let Some(id) = killed.filter(|&id| seat_id(id)) else {
            self.channels.fail("deaths");
            self.invalid();
            return;
        };
        row!(
            self,
            t,
            events.deaths,
            by.filter(|&v| seat_id(v)),
            id,
            reason,
            credit.filter(|v| (0.0..=1e8).contains(v))
        );
    }

    pub(super) fn consumable(&mut self, clock: f64, id: i64, args: &[Value], method: &str) {
        let Some(t) = self.valid_time(clock) else { return };
        if !seat_id(id) {
            self.channels.fail(if method=="onConsumableUsed" || method=="consumableUsed" {"consumables"}else{"consumable_status"});
            self.invalid();
            return;
        }
        let kind = match args.first() {
            Some(Value::Int(k)) if (0..=255).contains(k) => Some(*k),
            Some(Value::Bytes(b)) => match b.as_slice() {
                [1, k] => Some(i64::from(*k)),
                _ => None,
            },
            _ => None,
        };
        if method == "onConsumableInterrupted" || method == "onConsumablePaused" {
            if let Some(kind) = kind {
                row!(self, t, events.consumable_status, id, kind, u8::from(method == "onConsumablePaused"));
            } else {
                self.channels.fail("consumable_status");
            }
            return;
        }
        let left = args.get(1).and_then(number).filter(|t| (0.0..=86400.).contains(t));
        if kind.is_none() || left.is_none() {
            self.channels.fail("consumables");
        }
        row!(self, t, events.consumables, id, left, kind);
    }

    pub(super) fn shots(&mut self, clock: f64, owner: i64, params: Int, count: usize, kind: u8) {
        let Some(t) = self.valid_time(clock) else { return };
        if !seat_id(owner) || count == 0 || count > 255 {
            self.channels.fail("shots");
            self.invalid();
            return;
        }
        row!(self, t, events.shots, owner, params, count, kind);
    }
}
#[test]
fn research_bad_numbers_and_volume_are_isolated() {
    let mut trace = Trace::default();
    trace.damage(0., 1, 2, f64::INFINITY, None);
    trace.damage(0., 1, 2, f64::NAN, None);
    trace.damage(0., 1, -1, 10., None);
    trace.damage(f64::NAN, 1, 2, 10., None);
    trace.own(1.0, 0, 3, -1.);
    trace.shots(1.,0,None,1,0);
    trace.death(1.,None,None,None,None);
    assert!(trace.events.damage.is_empty() && trace.state.own.is_empty());
    assert!(trace.bad_clock);
    assert!(trace.invalid >= 4);
    trace.seq = MAX_ROWS - 385;
    trace.damage(1., 1, 2, 0., None);
    trace.damage(1., 1, 2, 1., None);
    assert!(trace.truncated);
    assert_eq!(trace.events.damage.len(), 1);
    assert_eq!(trace.events.damage[0].5, 0.);
    trace.death(1., Some(1), Some(2), None, None);
    assert_eq!(trace.events.deaths.len(), 1);
    trace.seq = MAX_ROWS;
    trace.death(1., Some(3), Some(4), None, None);
    assert_eq!(trace.events.deaths.len(), 1);
    let channels = json!(trace.channels);
    for key in ["shots","deaths","own"] { assert_eq!(channels[key]["errors"],1); }
    assert_eq!(channels["damage"]["reason"], "reserved");
    assert_eq!(channels["deaths"]["reason"], "row_limit");
    assert!(components(&Obj::Dict(vec![(Obj::Bytes(b"hull".to_vec()), Obj::Bytes(vec![b'A'; 97]))])).is_none());
}
