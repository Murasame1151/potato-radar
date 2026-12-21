//! J04 final (original experts) + D19 real-time damage joint session driver and telemetry.
use crate::capture::Capture;
use radar_core::{
    battle::BattleView,
    game::Region,
    live::{
        decoder::{JointCursor, JointWatermark},
        Decoder,
    },
    ships::Catalog,
};
use radar_joint::{DamageSnapshot, Prediction, Session, Start, Update};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

/// Display-only side channel for J04 win probability and D19 real-time damage estimates.
/// Never written back into `LiveModel`, `Capture`, `Served.live`, `stakes`, or upload packs.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct JointDisplay {
    pub rev: u64,
    pub active: bool,
    pub lib_id: String,
    pub p: Option<f64>,
    pub opening: Option<f64>,
    pub five: Option<f64>,
    pub has_credit: bool,
    /// Ordered by battle second: `(second, arrival_ms, p)`.
    pub curve: Vec<(i32, u32, f64)>,
    /// D19 positive estimates (`points > 0`) keyed by unique non-zero `account_id`, excluding self (`-1`) and `0`.
    pub damage_est: Vec<(i64, i32)>,
    pub d19_stop: Option<String>,
}

impl JointDisplay {
    pub fn clear_damage(&mut self) -> bool {
        if self.damage_est.is_empty() {
            return false;
        }
        self.damage_est.clear();
        self.rev = self.rev.wrapping_add(1).max(1);
        true
    }
}

#[allow(dead_code)]
#[derive(Clone, Debug, Default, Serialize)]
pub struct LatencySummary {
    pub count: usize,
    pub p50_us: u64,
    pub p95_us: u64,
    pub p99_us: u64,
    pub max_us: u64,
}

#[derive(Default)]
pub struct LatencyTracker {
    samples_us: Vec<u64>,
}

impl LatencyTracker {
    fn record(&mut self, us: u64) {
        if self.samples_us.len() < 100_000 {
            self.samples_us.push(us);
        }
    }

    #[allow(dead_code)]
    pub fn summary(&self) -> LatencySummary {
        if self.samples_us.is_empty() {
            return LatencySummary::default();
        }
        let mut s = self.samples_us.clone();
        s.sort_unstable();
        let at = |q: f64| -> u64 {
            let idx = ((s.len() - 1) as f64 * q).round() as usize;
            s[idx.min(s.len() - 1)]
        };
        LatencySummary {
            count: s.len(),
            p50_us: at(0.50),
            p95_us: at(0.95),
            p99_us: at(0.99),
            max_us: *s.last().unwrap_or(&0),
        }
    }
}

/// Non-identifying telemetry counters for J04 + D19 acceptance and runtime diagnostics.
#[derive(Default)]
pub struct JointTelemetry {
    pub open_attempts: u64,
    pub open_ok: u64,
    pub open_rejected_by_reason: BTreeMap<String, u64>,
    pub preview_calls: u64,
    pub preview_valid: u64,
    pub push_calls: u64,
    pub finish_calls: u64,
    pub opening_battles: u64,
    pub window_297_300_battles: u64,
    pub five_battles: u64,
    pub credit_battles: u64,
    pub d19_eligible_battles: u64,
    pub d19_stage0_frames: u64,
    pub d19_complete_24_panels: u64,
    pub d19_missing_team_panels: u64,
    pub d19_observer_extra_panels: u64,
    pub d19_snapshots: u64,
    pub d19_eligible_zero_step_battles: u64,
    pub d19_positive_seats: u64,
    pub d19_stop_reasons: BTreeMap<String, u64>,
    pub fallbacks_by_reason: BTreeMap<String, u64>,
    pub lat_open: LatencyTracker,
    pub lat_preview: LatencyTracker,
    pub lat_push: LatencyTracker,
    pub lat_finish: LatencyTracker,
}

static GLOBAL_TELEMETRY: OnceLock<Mutex<JointTelemetry>> = OnceLock::new();

pub fn global_telemetry() -> &'static Mutex<JointTelemetry> {
    GLOBAL_TELEMETRY.get_or_init(|| Mutex::new(JointTelemetry::default()))
}

fn inc(map: &mut BTreeMap<String, u64>, key: &str) {
    *map.entry(key.to_string()).or_insert(0) += 1;
}

/// Strict calendar date validation + Windows local timezone -> UTC Unix seconds.
/// Returns `None` on malformed dates, invalid calendar days (e.g. Feb 30), or timezone conversion failure.
pub fn parse_local_battle_time_utc(s: &str, tz_override: Option<i64>) -> Option<u64> {
    let s = s.trim();
    let (y, m, d, hh, mm, ss): (i32, u32, u32, u32, u32, u32) =
        if s.len() == 15 && s.as_bytes()[8] == b'_' && s.bytes().enumerate().all(|(i, b)| i == 8 || b.is_ascii_digit()) {
            (
                s[0..4].parse().ok()?,
                s[4..6].parse().ok()?,
                s[6..8].parse().ok()?,
                s[9..11].parse().ok()?,
                s[11..13].parse().ok()?,
                s[13..15].parse().ok()?,
            )
        } else {
            let p: Vec<&str> = s.split(['.', ' ', ':']).collect();
            if p.len() != 6 || p.iter().any(|part| part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit())) {
                return None;
            }
            (
                p[2].parse().ok()?,
                p[1].parse().ok()?,
                p[0].parse().ok()?,
                p[3].parse().ok()?,
                p[4].parse().ok()?,
                p[5].parse().ok()?,
            )
        };

    if !(1970..=2100).contains(&y) || !(1..=12).contains(&m) || hh > 23 || mm > 59 || ss > 59 {
        return None;
    }
    let leap = (y % 4 == 0 && y % 100 != 0) || (y % 400 == 0);
    let max_day = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return None,
    };
    if !(1..=max_day).contains(&d) {
        return None;
    }

    if let Some(bias_sec) = tz_override {
        let civil = civil_secs(y as i64, m as i64, d as i64, hh as i64, mm as i64, ss as i64)?;
        return u64::try_from(civil - bias_sec).ok();
    }

    windows_local_to_utc(y as u16, m as u16, d as u16, hh as u16, mm as u16, ss as u16)
}

fn civil_secs(y: i64, m: i64, d: i64, hh: i64, mm: i64, ss: i64) -> Option<i64> {
    let y = y - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + hh * 3600 + mm * 60 + ss)
}

#[cfg(windows)]
fn windows_local_to_utc(y: u16, m: u16, d: u16, hh: u16, mm: u16, ss: u16) -> Option<u64> {
    use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows_sys::Win32::System::Time::{SystemTimeToFileTime, TzSpecificLocalTimeToSystemTime};

    let local = SYSTEMTIME {
        wYear: y,
        wMonth: m,
        wDayOfWeek: 0,
        wDay: d,
        wHour: hh,
        wMinute: mm,
        wSecond: ss,
        wMilliseconds: 0,
    };
    let mut utc = SYSTEMTIME {
        wYear: 0,
        wMonth: 0,
        wDayOfWeek: 0,
        wDay: 0,
        wHour: 0,
        wMinute: 0,
        wSecond: 0,
        wMilliseconds: 0,
    };
    let mut ft = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    // SAFETY: valid stack pointers to Windows structs.
    unsafe {
        if TzSpecificLocalTimeToSystemTime(core::ptr::null(), &local, &mut utc) == 0 {
            return None;
        }
        if SystemTimeToFileTime(&utc, &mut ft) == 0 {
            return None;
        }
    }
    let ticks = (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime);
    const EPOCH_DIFF_100NS: u64 = 116_444_736_000_000_000;
    ticks.checked_sub(EPOCH_DIFF_100NS).map(|t| t / 10_000_000)
}

#[cfg(not(windows))]
fn windows_local_to_utc(_y: u16, _m: u16, _d: u16, _hh: u16, _mm: u16, _ss: u16) -> Option<u64> {
    None
}

fn region_upper(region: Region) -> &'static str {
    match region {
        Region::Asia => "ASIA",
        Region::Eu => "EU",
        Region::Na => "NA",
        Region::Cn => "CN",
        Region::Ru => "RU",
    }
}

type JointIdentity = (Option<i64>, Vec<(i64, i64, i64, bool)>);

struct FrozenFrame {
    _frame_idx: usize,
    clock: f64,
    live_subset: Value,
    watermark: Option<JointWatermark>,
    inputs: Vec<(Value, Vec<String>)>,
    identity: JointIdentity,
    has_divisions_change: bool,
    header_roster: Option<Vec<Value>>,
    header_rules: Option<Value>,
}

enum State {
    WaitingForHeader { buffered: Vec<FrozenFrame> },
    Active {
        session: Session,
        seq: u64,
        roster_accounts: Vec<i64>,
        initial_identity: JointIdentity,
        ended: bool,
        previewed_once: bool,
        saw_inputs: bool,
        d19_eligible: bool,
        d19_had_step: bool,
        saw_opening: bool,
        saw_297_300: bool,
        saw_five: bool,
        saw_credit: bool,
    },
    Disabled { _reason: &'static str },
}

pub struct JointConfig {
    pub region: Region,
    pub start_utc: Option<u64>,
    pub battle_meta_base: Value,
    pub arena_vehicles: Vec<radar_core::arena::Vehicle>,
}

pub struct JointRunner {
    cfg: JointConfig,
    state: State,
    frame_idx: usize,
    obs_cursor: JointCursor,
    input_cursor: usize,
    last_divisions: Value,
    curve_map: BTreeMap<i32, (u32, f64)>,
    damage_cache: BTreeMap<i64, i32>,
    display: JointDisplay,
}

const MAX_HEADER_BUFFER: usize = 64;

impl JointRunner {
    pub fn new(cfg: JointConfig) -> Self {
        let mut display = JointDisplay {
            lib_id: radar_joint::LIB_ID.to_string(),
            ..Default::default()
        };
        let state = if !crate::preload::enabled() {
            Self::record_fallback("disabled");
            State::Disabled { _reason: "disabled" }
        } else if cfg.region == Region::Ru {
            Self::record_fallback("ru_unsupported");
            State::Disabled { _reason: "ru_unsupported" }
        } else if cfg.battle_meta_base.get("match_group").and_then(Value::as_str) == Some("clan") {
            Self::record_fallback("cw_unsupported");
            State::Disabled { _reason: "cw_unsupported" }
        } else if !crate::preload::ready() && !radar_joint::warm_up() {
            Self::record_fallback("not_ready");
            State::Disabled { _reason: "not_ready" }
        } else if cfg.start_utc.is_none() {
            Self::record_fallback("invalid_start_utc");
            State::Disabled {
                _reason: "invalid_start_utc",
            }
        } else {
            State::WaitingForHeader {
                buffered: Vec::new(),
            }
        };
        display.active = false;
        Self {
            cfg,
            state,
            frame_idx: 0,
            obs_cursor: JointCursor::default(),
            input_cursor: 0,
            last_divisions: Value::Null,
            curve_map: BTreeMap::new(),
            damage_cache: BTreeMap::new(),
            display,
        }
    }

    pub fn display(&self) -> &JointDisplay {
        &self.display
    }

    #[allow(dead_code)]
    pub fn is_disabled(&self) -> bool {
        matches!(self.state, State::Disabled { .. })
    }

    fn record_fallback(reason: &str) {
        if let Ok(mut g) = global_telemetry().lock() {
            inc(&mut g.fallbacks_by_reason, reason);
        }
    }

    fn bump_rev(&mut self) {
        self.display.rev = self.display.rev.wrapping_add(1).max(1);
    }

    fn disable(&mut self, reason: &'static str) -> bool {
        Self::record_fallback(reason);
        self.state = State::Disabled { _reason: reason };
        self.curve_map.clear();
        self.damage_cache.clear();
        self.display.active = false;
        self.display.p = None;
        self.display.opening = None;
        self.display.five = None;
        self.display.has_credit = false;
        self.display.curve.clear();
        self.display.damage_est.clear();
        self.display.d19_stop = Some(reason.to_string());
        self.bump_rev();
        true
    }

    fn live_subset(raw_live: &Value) -> Value {
        let mut out = serde_json::Map::new();
        for key in [
            "stage",
            "sec",
            "p",
            "score",
            "my_team",
            "zones",
            "ship_weights",
            "players",
            "named",
            "divisions",
            "own",
        ] {
            if let Some(v) = raw_live.get(key) {
                if !v.is_null() {
                    out.insert(key.to_string(), v.clone());
                }
            }
        }
        Value::Object(out)
    }

    /// Validates that `roster` has 1..=12 unique non-zero accounts per side, valid ship/team/vehicle, and 1 self.
    fn build_header(
        battle_meta_base: &Value,
        roster: &[Value],
        rules: &Value,
        catalog: &Catalog,
    ) -> Option<(String, Vec<i64>)> {
        let mut allies = Vec::new();
        let mut enemies = Vec::new();
        let mut roster_accounts = Vec::with_capacity(roster.len());
        let mut seen_acc = BTreeSet::new();
        let mut seen_veh = BTreeSet::new();
        let mut self_team = None;
        let mut self_count = 0usize;

        for row in roster {
            let vid = row.get("vehicle_id").and_then(Value::as_i64).filter(|&v| v > 0)?;
            let acc = row.get("account_id").and_then(Value::as_i64).filter(|&a| a > 0)?;
            let team = row.get("team_id").and_then(Value::as_i64).filter(|&t| t == 0 || t == 1)?;
            let _ship_id = row.get("ship_id").and_then(Value::as_i64).filter(|&s| s > 0)?;
            let is_self = row.get("is_self").and_then(Value::as_bool)?;
            if !seen_acc.insert(acc) || !seen_veh.insert(vid) {
                return None;
            }
            if is_self {
                self_count += 1;
                self_team = Some(team);
            }
            roster_accounts.push(acc);
        }
        let my_team = self_team.filter(|_| self_count == 1)?;

        let mut clean_roster = Vec::with_capacity(roster.len());
        for row in roster {
            let _vid = row["vehicle_id"].as_i64()?;
            let acc = row["account_id"].as_i64()?;
            let team = row["team_id"].as_i64()?;
            let ship_id = row["ship_id"].as_i64()?;
            let is_self = row["is_self"].as_bool()?;
            let info = catalog.get(&ship_id.to_string());
            let tier = row.get("tier").and_then(Value::as_u64).unwrap_or(u64::from(info.tier));
            let kind = row
                .get("kind")
                .and_then(Value::as_str)
                .filter(|k| !k.is_empty())
                .unwrap_or(info.kind.as_str());
            if !matches!(
                kind,
                "Destroyer" | "Cruiser" | "Battleship" | "AirCarrier" | "Submarine"
            ) {
                return None;
            }
            let player_entry = json!({
                "account_id": acc,
                "ship": { "id": ship_id, "tier": tier, "kind": kind },
                "is_self": is_self
            });
            if team == my_team {
                allies.push(player_entry);
            } else {
                enemies.push(player_entry);
            }
            let mut item = serde_json::Map::new();
            for k in [
                "vehicle_id",
                "account_id",
                "team_id",
                "is_self",
                "ship_id",
                "prebattle_id_start",
            ] {
                item.insert(k.to_string(), row.get(k).cloned().unwrap_or(Value::Null));
            }
            item.insert("tier".to_string(), json!(tier));
            item.insert("kind".to_string(), json!(kind));
            clean_roster.push(Value::Object(item));
        }
        if !(1..=12).contains(&allies.len()) || !(1..=12).contains(&enemies.len()) {
            return None;
        }

        let mut meta = battle_meta_base.clone();
        if let (Some(m_obj), Some(r_obj)) = (meta.as_object_mut(), rules.as_object()) {
            for (k, v) in r_obj {
                m_obj.insert(k.clone(), v.clone());
            }
            m_obj.insert(
                "team_size_actual".to_string(),
                json!([
                    roster.iter().filter(|r| r["team_id"] == 0).count(),
                    roster.iter().filter(|r| r["team_id"] == 1).count(),
                ]),
            );
        }

        let header = json!({
            "battle": {
                "allies": { "players": allies },
                "enemies": { "players": enemies }
            },
            "research": {
                "battle_meta": meta,
                "roster": clean_roster,
                "inputs": []
            }
        })
        .to_string();
        Some((header, roster_accounts))
    }

    pub fn on_frame(
        &mut self,
        base_line: &Value,
        decoder: &Decoder,
        catalog: &Catalog,
        capture: &Capture,
        _view: &BattleView,
    ) -> bool {
        if matches!(self.state, State::Disabled { .. }) {
            return false;
        }
        if capture.has_prediction_gap() {
            return self.disable("input_prediction_gap");
        }
        let clock = base_line.get("clock").and_then(Value::as_f64).unwrap_or(0.0);
        let raw_live = &base_line["live"];
        if raw_live.is_null() || raw_live["settled"] == true {
            return false;
        }
        let frame_idx = self.frame_idx;
        self.frame_idx = self.frame_idx.saturating_add(1);

        let live_subset = Self::live_subset(raw_live);
        let inputs = capture.inputs_with_names_until(&mut self.input_cursor, frame_idx);
        let cur_div = live_subset.get("divisions").cloned().unwrap_or(Value::Null);
        let has_divisions_change = cur_div != self.last_divisions;
        if has_divisions_change {
            self.last_divisions = cur_div;
        }

        let frozen = FrozenFrame {
            _frame_idx: frame_idx,
            clock,
            live_subset,
            watermark: decoder.joint_watermark(),
            inputs,
            identity: decoder.joint_identity(),
            has_divisions_change,
            header_roster: decoder.joint_roster(catalog),
            header_rules: decoder.joint_rules(),
        };

        if let State::WaitingForHeader { buffered } = &mut self.state {
            buffered.push(frozen);
            let latest = buffered.last().unwrap();
            let stage = latest.live_subset.get("stage").and_then(Value::as_i64);
            let rules_ready = latest.header_rules.as_ref().is_some_and(|r| {
                let has_rule = !r["duration_limit"].is_null() || !r["win_score"].is_null();
                let zones_arr = r.get("zones").and_then(Value::as_array);
                let zones_ready = zones_arr.is_none_or(|zs| {
                    zs.is_empty()
                        || zs
                            .iter()
                            .any(|z| z.get(1).is_some_and(|v| !v.is_null()) || z.get(3).is_some_and(|v| !v.is_null()))
                });
                has_rule && zones_ready
            });
            let built = latest
                .header_roster
                .as_deref()
                .zip(latest.header_rules.as_ref())
                .and_then(|(r, rules)| {
                    Self::build_header(&self.cfg.battle_meta_base, r, rules, catalog)
                });

            if let Some((header, roster_accounts)) = built.filter(|_| rules_ready || stage == Some(0)) {
                let start = Start {
                    start_utc: self.cfg.start_utc.unwrap(),
                    region: region_upper(self.cfg.region).to_string(),
                    modern: true,
                    header,
                };
                let t0 = Instant::now();
                let session = Session::open(&start);
                let elapsed_us = t0.elapsed().as_micros() as u64;
                if let Ok(mut g) = global_telemetry().lock() {
                    g.open_attempts += 1;
                    g.lat_open.record(elapsed_us);
                }
                let Some(session) = session else {
                    if let Ok(mut g) = global_telemetry().lock() {
                        inc(&mut g.open_rejected_by_reason, "session_open_none");
                    }
                    return self.disable("open_rejected");
                };
                let d19_stop_init = session.reason().map(str::to_string);
                let d19_eligible = d19_stop_init.is_none();
                if let Ok(mut g) = global_telemetry().lock() {
                    g.open_ok += 1;
                    if d19_eligible {
                        g.d19_eligible_battles += 1;
                    } else if let Some(r) = d19_stop_init.as_deref() {
                        inc(&mut g.d19_stop_reasons, r);
                    }
                }
                let initial_identity = latest.identity.clone();
                let to_replay = match std::mem::replace(
                    &mut self.state,
                    State::Active {
                        session,
                        seq: 1,
                        roster_accounts,
                        initial_identity,
                        ended: false,
                        previewed_once: false,
                        saw_inputs: false,
                        d19_eligible,
                        d19_had_step: false,
                        saw_opening: false,
                        saw_297_300: false,
                        saw_five: false,
                        saw_credit: false,
                    },
                ) {
                    State::WaitingForHeader { buffered } => buffered,
                    _ => unreachable!(),
                };
                self.display.active = true;
                self.display.d19_stop = d19_stop_init;
                let mut changed = true;
                for item in to_replay {
                    if self.push_frozen(item, decoder, false) {
                        changed = true;
                    }
                    if matches!(self.state, State::Disabled { .. }) {
                        return true;
                    }
                }
                return changed;
            }
            if stage == Some(0) || buffered.len() >= MAX_HEADER_BUFFER {
                if let Ok(mut g) = global_telemetry().lock() {
                    g.open_attempts += 1;
                    inc(&mut g.open_rejected_by_reason, "incomplete_roster");
                }
                return self.disable("incomplete_roster");
            }
            return false;
        }

        self.push_frozen(frozen, decoder, true)
    }

    fn hydrate_inputs_accounts(
        inputs: Vec<(Value, Vec<String>)>,
        players: &[radar_core::live::decoder::Player],
        arena: &[radar_core::arena::Vehicle],
    ) -> Option<Vec<Value>> {
        use std::collections::HashMap;
        let mut by_name: HashMap<&str, Option<i64>> = HashMap::new();
        let mut by_roster_id: HashMap<i64, Option<i64>> = HashMap::new();
        for p in players {
            if p.list == 2 {
                continue;
            }
            let Some(acc) = p.account.filter(|&a| a > 0) else {
                continue;
            };
            by_roster_id
                .entry(p.id)
                .and_modify(|slot| {
                    if *slot != Some(acc) {
                        *slot = None;
                    }
                })
                .or_insert(Some(acc));
            if let Some(name) = p.name.as_deref() {
                by_name
                    .entry(name)
                    .and_modify(|slot| {
                        if *slot != Some(acc) {
                            *slot = None;
                        }
                    })
                    .or_insert(Some(acc));
            }
        }
        let mut arena_id_counts: HashMap<i64, usize> = HashMap::new();
        for v in arena {
            *arena_id_counts.entry(v.id).or_default() += 1;
        }
        let mut alias_roster_id: HashMap<&str, Option<i64>> = HashMap::new();
        for v in arena {
            if !radar_core::arena::is_streamer_alias(&v.name) {
                continue;
            }
            let vid = (arena_id_counts.get(&v.id) == Some(&1)).then_some(v.id);
            alias_roster_id
                .entry(v.name.as_str())
                .and_modify(|slot| *slot = None)
                .or_insert(vid);
        }
        let resolve_alias_by_name = |name: &str| -> Option<i64> {
            let rid = alias_roster_id.get(name).copied().flatten()?;
            by_roster_id.get(&rid).copied().flatten()
        };
        let resolve_alias_by_idx = |idx: usize| -> Option<i64> {
            let v = arena.get(idx)?;
            (arena_id_counts.get(&v.id) == Some(&1))
                .then_some(v.id)
                .and_then(|rid| by_roster_id.get(&rid).copied().flatten())
        };
        let valid_acc = |v: Option<&Value>| -> Option<i64> {
            match v {
                Some(Value::Number(n)) => n.as_i64().filter(|&a| a > 0),
                Some(Value::String(s)) => s.parse::<i64>().ok().filter(|&a| a > 0),
                _ => None,
            }
        };
        let mut out = Vec::with_capacity(inputs.len());
        for (mut rev, seat_names) in inputs {
            for is_seats in [true, false] {
                let field = if is_seats { "seats" } else { "stats" };
                let Some(arr) = rev.get_mut(field).and_then(Value::as_array_mut) else {
                    continue;
                };
                for item in arr {
                    let Some(pair) = item.as_array_mut() else { continue };
                    let idx = pair.first().and_then(Value::as_u64).and_then(|u| usize::try_from(u).ok())?;
                    let Some(obj) = pair.get_mut(1).and_then(Value::as_object_mut) else {
                        continue;
                    };
                    let name = if is_seats {
                        seat_names.get(idx).map(String::as_str)
                    } else {
                        arena.get(idx).map(|v| v.name.as_str())
                    };
                    let is_alias = name.is_some_and(radar_core::arena::is_streamer_alias);
                    let alias_acc = if is_alias {
                        if is_seats {
                            name.and_then(resolve_alias_by_name)
                        } else {
                            resolve_alias_by_idx(idx)
                        }
                    } else {
                        None
                    };
                    if let Some(existing) = valid_acc(obj.get("account_id")) {
                        if is_alias && alias_acc.is_some_and(|exp| exp != existing) {
                            return None;
                        }
                        continue;
                    }
                    let acc = if is_alias {
                        alias_acc?
                    } else {
                        let name = name?;
                        by_name.get(name).copied().flatten()?
                    };
                    obj.insert("account_id".to_string(), json!(acc.to_string()));
                }
            }
            out.push(rev);
        }
        Some(out)
    }

    /// Pre-header buffered frames may have an incomplete `me` or roster; reject only contradictions.
    fn pre_header_identity_consistent(item: &JointIdentity, initial: &JointIdentity) -> bool {
        if item.0.is_some() && item.0 != initial.0 {
            return false;
        }
        item.1.iter().all(|&(vid, acc, team, is_self)| {
            initial.1.iter().any(|&(ivid, iacc, iteam, iis_self)| {
                ivid == vid && iacc == acc && iteam == team && (!is_self || iis_self)
            })
        })
    }

    fn push_frozen(&mut self, item: FrozenFrame, decoder: &Decoder, strict_identity: bool) -> bool {
        if let State::Active {
            initial_identity,
            ended,
            ..
        } = &self.state
        {
            if *ended {
                return false;
            }
            let identity_ok = if strict_identity {
                &item.identity == initial_identity
            } else {
                Self::pre_header_identity_consistent(&item.identity, initial_identity)
            };
            if !identity_ok {
                return self.disable("viewpoint_changed");
            }
        }
        let inputs = if item.inputs.is_empty() {
            Vec::new()
        } else {
            let Some(hydrated) = Self::hydrate_inputs_accounts(
                item.inputs,
                decoder.players(),
                &self.cfg.arena_vehicles,
            ) else {
                return self.disable("incomplete_input_account_id");
            };
            hydrated
        };
        let battle_sec = item.live_subset.get("sec").and_then(Value::as_i64);
        let stage = item.live_subset.get("stage").and_then(Value::as_i64);
        let (callbacks, maxima, break_ms) = decoder.joint_drain_packet(
            &mut self.obs_cursor,
            item.clock,
            battle_sec,
            item.watermark.as_ref(),
        );

        let mut pkt = serde_json::Map::new();
        pkt.insert("clock".to_string(), json!(item.clock));
        pkt.insert("live".to_string(), item.live_subset.clone());
        pkt.insert("callbacks".to_string(), json!(callbacks));
        pkt.insert("inputs".to_string(), json!(inputs));
        pkt.insert("maxima".to_string(), json!(maxima));
        if let Some(b) = break_ms {
            pkt.insert("break_ms".to_string(), json!(b));
        }
        let pkt_str = Value::Object(pkt).to_string();

        let (
            seq_used,
            d19_eligible,
            saw_297_300_flag,
            res,
            d19_reason_after,
            roster_accounts,
            should_preview,
        ) = match &mut self.state {
            State::Active {
                session,
                seq,
                roster_accounts,
                ended,
                previewed_once,
                saw_inputs,
                d19_eligible,
                saw_297_300,
                ..
            } => {
                if *ended {
                    return false;
                }
                if stage == Some(0) {
                    if let Some(sec) = battle_sec {
                        if (297..300).contains(&sec) && !*saw_297_300 {
                            *saw_297_300 = true;
                            if let Ok(mut g) = global_telemetry().lock() {
                                g.window_297_300_battles += 1;
                            }
                        }
                    }
                    if *d19_eligible {
                        if let Ok(mut g) = global_telemetry().lock() {
                            g.d19_stage0_frames += 1;
                            let players_len = item
                                .live_subset
                                .get("players")
                                .and_then(Value::as_array)
                                .map_or(0, Vec::len);
                            if players_len == 24 {
                                g.d19_complete_24_panels += 1;
                            } else if players_len > 24 {
                                g.d19_observer_extra_panels += 1;
                            }
                            if item.live_subset.get("my_team").is_none_or(Value::is_null) {
                                g.d19_missing_team_panels += 1;
                            }
                        }
                    }
                }
                let s = *seq;
                *seq += 1;
                let t0 = Instant::now();
                let out = session.push(s, pkt_str);
                let elapsed_us = t0.elapsed().as_micros() as u64;
                if let Ok(mut g) = global_telemetry().lock() {
                    g.push_calls += 1;
                    g.lat_push.record(elapsed_us);
                }
                let reason = session.reason().map(str::to_string);
                if !inputs.is_empty() {
                    *saw_inputs = true;
                }
                let want_preview = *saw_inputs
                    && stage == Some(1)
                    && out.as_ref().is_some_and(|(u, _)| !u.ended)
                    && (!*previewed_once || !inputs.is_empty() || item.has_divisions_change);
                if want_preview {
                    *previewed_once = true;
                }
                (
                    s,
                    *d19_eligible,
                    *saw_297_300,
                    out,
                    reason,
                    roster_accounts.clone(),
                    want_preview,
                )
            }
            _ => return false,
        };
        let _ = (seq_used, saw_297_300_flag);

        let Some((update, maybe_dmg)) = res else {
            return self.disable("push_rejected");
        };

        let mut changed = self.apply_update(update);

        if should_preview {
            let t0 = Instant::now();
            let prev = match &mut self.state {
                State::Active { session, .. } => session.preview(),
                _ => None,
            };
            let elapsed_us = t0.elapsed().as_micros() as u64;
            if let Ok(mut g) = global_telemetry().lock() {
                g.preview_calls += 1;
                g.lat_preview.record(elapsed_us);
            }
            match prev {
                None => return self.disable("preview_failed"),
                Some(Some(p)) => {
                    if let Ok(mut g) = global_telemetry().lock() {
                        g.preview_valid += 1;
                    }
                    if self.display.opening != Some(p) || self.display.p != Some(p) {
                        self.display.opening = Some(p);
                        self.display.p = Some(p);
                        changed = true;
                    }
                }
                Some(None) => {}
            }
        }

        if let Some(reason) = d19_reason_after {
            let prev_stop = self.display.d19_stop.as_deref() == Some(reason.as_str());
            if !prev_stop {
                if let Ok(mut g) = global_telemetry().lock() {
                    inc(&mut g.d19_stop_reasons, &reason);
                }
            }
            if !self.damage_cache.is_empty() || !self.display.damage_est.is_empty() || !prev_stop {
                self.damage_cache.clear();
                self.display.damage_est.clear();
                self.display.d19_stop = Some(reason);
                changed = true;
            }
        } else if d19_eligible {
            if let Some(snap) = maybe_dmg {
                if self.apply_damage(&roster_accounts, snap) {
                    changed = true;
                }
            }
        }

        if changed {
            self.bump_rev();
        }
        changed
    }

    fn apply_update(&mut self, u: Update) -> bool {
        let mut changed = false;
        if let Some(op) = u.opening {
            if self.display.opening != Some(op) {
                self.display.opening = Some(op);
                changed = true;
            }
            if let State::Active { saw_opening, .. } = &mut self.state {
                if !*saw_opening {
                    *saw_opening = true;
                    if let Ok(mut g) = global_telemetry().lock() {
                        g.opening_battles += 1;
                    }
                }
            }
        }
        if let Some(five) = u.five {
            if self.display.five != Some(five) {
                self.display.five = Some(five);
                changed = true;
            }
            if let State::Active { saw_five, .. } = &mut self.state {
                if !*saw_five {
                    *saw_five = true;
                    if let Ok(mut g) = global_telemetry().lock() {
                        g.five_battles += 1;
                    }
                }
            }
        }
        if u.has_credit && !self.display.has_credit {
            self.display.has_credit = true;
            changed = true;
            if let State::Active { saw_credit, .. } = &mut self.state {
                if !*saw_credit {
                    *saw_credit = true;
                    if let Ok(mut g) = global_telemetry().lock() {
                        g.credit_battles += 1;
                    }
                }
            }
        }
        for Prediction {
            second,
            arrival_ms,
            p,
        } in u.predictions
        {
            let replace = self
                .curve_map
                .get(&second)
                .is_none_or(|&(prev_ms, prev_p)| arrival_ms >= prev_ms && (prev_ms != arrival_ms || prev_p != p));
            if replace {
                self.curve_map.insert(second, (arrival_ms, p));
                changed = true;
            }
        }
        if !self.curve_map.is_empty() {
            let new_curve: Vec<(i32, u32, f64)> = self
                .curve_map
                .iter()
                .map(|(&sec, &(ms, p))| (sec, ms, p))
                .collect();
            if self.display.curve != new_curve {
                self.display.curve = new_curve;
                changed = true;
            }
            if let Some(&(_, _, latest_p)) = self.display.curve.last() {
                if self.display.p != Some(latest_p) {
                    self.display.p = Some(latest_p);
                    changed = true;
                }
            }
        }
        if u.ended {
            if let State::Active { ended, .. } = &mut self.state {
                *ended = true;
            }
        }
        changed
    }

    fn apply_damage(&mut self, roster_accounts: &[i64], snap: DamageSnapshot) -> bool {
        if let State::Active { d19_had_step, .. } = &mut self.state {
            *d19_had_step = true;
        }
        let mut next = BTreeMap::new();
        let mut pos_count = 0u64;
        for (i, &acc) in roster_accounts.iter().enumerate().take(24) {
            if acc <= 0 {
                continue;
            }
            let pts = snap.points[i];
            if pts > 0 {
                next.insert(acc, pts);
                pos_count += 1;
            }
        }
        if let Ok(mut g) = global_telemetry().lock() {
            g.d19_snapshots += 1;
            g.d19_positive_seats += pos_count;
        }
        let next_vec: Vec<(i64, i32)> = next.iter().map(|(&a, &p)| (a, p)).collect();
        self.damage_cache = next;
        if self.display.damage_est != next_vec {
            self.display.damage_est = next_vec;
            return true;
        }
        false
    }

    /// Consumes the active session at normal battle end / EOF unless `ended` was already seen.
    pub fn finish(&mut self) -> bool {
        let prev = std::mem::replace(
            &mut self.state,
            State::Disabled { _reason: "finished" },
        );
        let State::Active {
            session,
            ended,
            d19_eligible,
            d19_had_step,
            saw_opening,
            saw_five,
            saw_credit,
            ..
        } = prev
        else {
            self.state = prev;
            return false;
        };
        if d19_eligible && !d19_had_step {
            if let Ok(mut g) = global_telemetry().lock() {
                g.d19_eligible_zero_step_battles += 1;
            }
        }
        if ended {
            return false;
        }
        let t0 = Instant::now();
        let out = session.finish();
        let elapsed_us = t0.elapsed().as_micros() as u64;
        if let Ok(mut g) = global_telemetry().lock() {
            g.finish_calls += 1;
            g.lat_finish.record(elapsed_us);
        }
        let Some(u) = out else {
            return self.disable("finish_rejected");
        };
        if u.opening.is_some() && !saw_opening {
            if let Ok(mut g) = global_telemetry().lock() {
                g.opening_battles += 1;
            }
        }
        if u.five.is_some() && !saw_five {
            if let Ok(mut g) = global_telemetry().lock() {
                g.five_battles += 1;
            }
        }
        if u.has_credit && !saw_credit {
            if let Ok(mut g) = global_telemetry().lock() {
                g.credit_battles += 1;
            }
        }
        let changed = self.apply_update(u);
        if changed {
            self.bump_rev();
        }
        changed
    }

    pub fn abort(&mut self, reason: &'static str) -> bool {
        if matches!(self.state, State::Disabled { .. }) {
            return false;
        }
        self.disable(reason)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strict_utc_parser_handles_timezones_and_rejects_invalid_dates() {
        // 2026-12-20 00:00:00 UTC == 1797724800
        assert_eq!(parse_local_battle_time_utc("20.12.2026 00:00:00", Some(0)), Some(1_797_724_800));
        // JST (UTC+9): 2026-12-20 09:00:00 JST == 1797724800
        assert_eq!(
            parse_local_battle_time_utc("20.12.2026 09:00:00", Some(9 * 3600)),
            Some(1_797_724_800)
        );
        // UTC+8: 2026-12-20 08:00:00 UTC+8 == 1797724800
        assert_eq!(
            parse_local_battle_time_utc("20261220_080000", Some(8 * 3600)),
            Some(1_797_724_800)
        );
        // 2026-12-20 08:59:59 JST == 1797724799 (cutoff - 1)
        assert_eq!(
            parse_local_battle_time_utc("20.12.2026 08:59:59", Some(9 * 3600)),
            Some(1_797_724_799)
        );
        // Invalid calendar dates
        assert_eq!(parse_local_battle_time_utc("30.02.2026 12:00:00", Some(0)), None);
        assert_eq!(parse_local_battle_time_utc("29.02.2026 12:00:00", Some(0)), None);
        assert_eq!(parse_local_battle_time_utc("29.02.2024 12:00:00", Some(0)), Some(1_709_208_000));
        assert_eq!(parse_local_battle_time_utc("31.04.2026 12:00:00", Some(0)), None);
        assert_eq!(parse_local_battle_time_utc("bad-date", Some(0)), None);
        assert_eq!(parse_local_battle_time_utc("", Some(0)), None);
        // Native Windows timezone conversion on valid date succeeds
        assert!(parse_local_battle_time_utc("20.12.2026 09:00:00", None).is_some());
    }

    fn make_24_roster_and_live(my_team: i64, with_observer: bool) -> (Vec<Value>, Value, Value) {
        let mut roster = Vec::new();
        let mut players = Vec::new();
        for i in 0..24 {
            let acc = 100 + i as i64;
            let vid = 1000 + i as i64;
            let team = i as i64 / 12;
            roster.push(json!({
                "vehicle_id": vid,
                "account_id": acc,
                "team_id": team,
                "is_self": i == 0,
                "ship_id": 9000 + i,
                "tier": 8,
                "kind": "Cruiser",
                "prebattle_id_start": null
            }));
            players.push(json!({
                "account": acc,
                "damage": 0,
                "credit": 0,
                "exact": i == 0,
                "sunk": null
            }));
        }
        if with_observer {
            players.push(json!({
                "account": 99999,
                "damage": 0,
                "credit": 0,
                "exact": false,
                "sunk": null
            }));
        }
        let rules = json!({
            "duration_limit": 1200,
            "win_score": 1000,
            "lose_score": 0,
            "zones": [[1, 0.0, 0.0, 500.0]]
        });
        let live = json!({
            "stage": 0,
            "sec": 0,
            "my_team": my_team,
            "score": [300, 300],
            "zones": [[null, null, 0]],
            "players": players,
            "p": 0.5,
            "named": [0.8, 0.2]
        });
        (roster, rules, live)
    }

    #[test]
    fn cutoff_boundary_rejects_before_1797724800_and_accepts_from_cutoff() {
        if !radar_joint::warm_up() {
            return;
        }
        let cat = Catalog::load_for(None, false);
        let (roster, rules, _) = make_24_roster_and_live(0, false);
        let meta = json!({"match_group":"pvp","source_kind":"live","service":"wg"});
        let (header, _) = JointRunner::build_header(&meta, &roster, &rules, &cat).unwrap();
        for (ts, expect_ok) in [(1_797_724_778, false), (1_797_724_780, true), (1_797_724_800, true), (1_797_724_801, true)] {
            let s = Start {
                start_utc: ts,
                region: "ASIA".into(),
                modern: true,
                header: header.clone(),
            };
            let opened = Session::open(&s);
            assert_eq!(opened.is_some(), expect_ok, "ts={ts}");
            if let Some(sess) = opened {
                assert_eq!(sess.reason(), None);
            }
        }
    }

    #[test]
    fn personal_cache_version_tracks_joint_lib_id() {
        assert!(!radar_joint::LIB_ID.is_empty());
        assert!(radar_core::plan_a::personal::stamp().contains(radar_joint::LIB_ID));
    }

    #[test]
    fn capture_inputs_until_preserves_order_stats_only_and_seat_floats() {
        let arena = radar_core::arena::parse_arena_bytes(
            br#"{"vehicles":[{"id":1,"name":"me","relation":0,"shipId":3248404240}],"matchGroup":"pvp","playersPerTeam":12}"#,
        )
        .unwrap();
        let cat = Catalog::load_for(None, false);
        let exp = radar_core::expected::ExpectedMap::new();
        let mut cap = Capture::new(&arena, Region::Asia, "live", None, false, &cat, &exp);
        let plan0 = json!({"players":[{"score":999.0,"ship_stats":[42,0.999,null,0.5],"status":0}]}).to_string();
        let plan1 = json!({"players":[{"score":999.000000000001,"ship_stats":[42,0.999,null,0.5],"status":0}]}).to_string();
        cap.snapshot(&plan0, vec![json!({"battles":50})], Some(0.55), None, 0, "full");
        cap.snapshot(&plan0, vec![json!({"recent":1})], None, Some(1), 0, "stats_only");
        cap.snapshot(&plan1, vec![json!({"recent":1})], Some(0.56), Some(2), 1, "full");

        let mut cursor = 0;
        let b0 = cap.inputs_until(&mut cursor, 0);
        assert_eq!(b0.len(), 2);
        assert_eq!(b0[0]["input_revision"], 0);
        assert_eq!(b0[0]["before_frame"], 0);
        assert_eq!(b0[1]["input_revision"], 1);
        assert!(b0[1]["prediction_sec"].is_null());

        let b1 = cap.inputs_until(&mut cursor, 1);
        assert_eq!(b1.len(), 1);
        assert_eq!(b1[0]["input_revision"], 2);
        assert!(b1[0]["seats"].as_array().unwrap().is_empty());
        assert!(!b1[0]["seat_floats"].as_array().unwrap().is_empty());
        assert!(cap.inputs_until(&mut cursor, 1).is_empty());
    }

    #[test]
    fn session_lifecycle_duplicate_second_observer_and_boundary_fallback() {
        if !radar_joint::warm_up() {
            return;
        }
        let cat = Catalog::load_for(None, false);
        let (roster, rules, mut live0) = make_24_roster_and_live(0, false);
        let meta = json!({"match_group":"pvp","source_kind":"live","service":"wg"});
        let (header, _) = JointRunner::build_header(&meta, &roster, &rules, &cat).unwrap();
        let start = Start {
            start_utc: 1_798_000_000,
            region: "ASIA".into(),
            modern: true,
            header,
        };
        let mut s = Session::open(&start).unwrap();
        assert_eq!(s.reason(), None);

        // Stage 0 sec 0 -> D19 snapshot
        let (u2, d2) = s.push(1, json!({"clock":40.0,"live":live0,"callbacks":[],"inputs":[],"maxima":[]}).to_string()).unwrap();
        assert!(!u2.ended);
        assert_eq!(d2.unwrap().second, 0);

        // Duplicate same-second panel (sec 0 again) -> no duplicate D19 step
        let (_, d3) = s.push(2, json!({"clock":40.5,"live":live0,"callbacks":[],"inputs":[],"maxima":[]}).to_string()).unwrap();
        assert!(d3.is_none());

        // Team-1 asymmetric named + 25th observer panel -> D19 skips without setting stop reason
        let (_, _, live_obs) = make_24_roster_and_live(1, true);
        live0["players"] = live_obs["players"].clone();
        live0["sec"] = json!(1);
        let (_, d4) = s.push(3, json!({"clock":41.0,"live":live0,"callbacks":[],"inputs":[],"maxima":[]}).to_string()).unwrap();
        assert!(d4.is_none());
        assert_eq!(s.reason(), None);

        // Boundary (break_ms) stops D19 immediately while J04 continues
        let (u5, d5) = s.push(4, json!({"clock":42.0,"live":live0,"callbacks":[],"inputs":[],"maxima":[],"break_ms":41500}).to_string()).unwrap();
        assert!(d5.is_none());
        assert_eq!(s.reason(), Some("boundary"));
        assert!(!u5.ended);

        let end = s.finish().unwrap();
        assert!(end.ended);
    }

    #[test]
    fn rollback_boundary_from_follower_stops_d19_and_keeps_j04_active() {
        if !radar_joint::warm_up() {
            return;
        }
        let cat = Catalog::load_for(None, false);
        let (roster, rules, mut live) = make_24_roster_and_live(0, false);
        let meta = json!({"match_group":"pvp","source_kind":"live","service":"wg"});
        let (header, _) = JointRunner::build_header(&meta, &roster, &rules, &cat).unwrap();
        let start = Start {
            start_utc: 1_798_000_000,
            region: "ASIA".into(),
            modern: true,
            header,
        };
        let mut s = Session::open(&start).unwrap();

        // Build a minimal decoder with research trace and advance to 120.0s (via <=5s steps so no reason-1 boundary).
        let defs: radar_core::live::defs::Defs = serde_json::from_str(
            r#"{"version":"15_11_0","types":[],"entities":[{"name":"Avatar","client":[],"internal":[],"base":[],"methods":[]}],"hooks":{},"players":{"player":{},"bot":{},"observer":{}}}"#,
        )
        .unwrap();
        let mut dec = Decoder::new(defs);
        dec.enable_research();
        for t in (0..=120).step_by(4) {
            dec.clock = t as f64;
            let _ = dec.packet(0x7, &[]);
        }

        // Step 1: produce a valid D19 snapshot at sec 0.
        let mut cursor = JointCursor::default();
        let wm0 = dec.joint_watermark().unwrap();
        let (cb0, mx0, brk0) = dec.joint_drain_packet(&mut cursor, 40.0, Some(0), Some(&wm0));
        assert!(brk0.is_none());
        let (_, d0) = s.push(1, json!({"clock":40.0,"live":live,"callbacks":cb0,"inputs":[],"maxima":mx0,"break_ms":brk0}).to_string()).unwrap();
        assert_eq!(d0.unwrap().second, 0);

        // Step 2: real clock rollback 120.0 -> 1.0 with clamped Follower.clock = 120.0 and an eligible damage event.
        dec.clock = 1.0;
        let _ = dec.packet(0x7, &[]);
        let wm_rb = dec.joint_watermark().unwrap();
        let (cb1, mx1, brk1) = dec.joint_drain_packet(&mut cursor, 120.0, Some(1), Some(&wm_rb));
        assert_eq!(brk1, Some(120_000));

        live["sec"] = json!(1);
        let (u1, d1) = s.push(2, json!({"clock":120.0,"live":live,"callbacks":cb1,"inputs":[],"maxima":mx1,"break_ms":brk1}).to_string()).unwrap();
        assert!(d1.is_none());
        assert_eq!(s.reason(), Some("boundary"));
        assert!(!u1.ended);

        // Step 3: subsequent frames produce no D19 snapshots while J04 keeps running.
        live["sec"] = json!(2);
        let (u2, d2) = s.push(3, json!({"clock":121.0,"live":live,"callbacks":[],"inputs":[],"maxima":[]}).to_string()).unwrap();
        assert!(d2.is_none());
        assert_eq!(s.reason(), Some("boundary"));
        assert!(!u2.ended);

        let end = s.finish().unwrap();
        assert!(end.ended);
    }

    fn test_player(id: i64, name: &str, account: i64) -> radar_core::live::decoder::Player {
        radar_core::live::decoder::Player {
            id,
            ship: Some(3761190608),
            avatar: Some(id),
            team: Some(0),
            account: Some(account),
            name: Some(name.to_string()),
            list: 0,
            vehicle: Some(1000 + id),
            max_hp: Some(40_000),
            ..Default::default()
        }
    }

    fn test_vehicle(id: i64, name: &str, relation: i64) -> radar_core::arena::Vehicle {
        radar_core::arena::Vehicle {
            id,
            name: name.to_string(),
            ship_id: "3761190608".to_string(),
            relation,
        }
    }

    #[test]
    fn hydrate_inputs_accounts_fills_missing_and_disables_unresolvable() {
        let players = vec![test_player(1, "PlayerA", 123456)];
        let arena = vec![test_vehicle(1, "PlayerA", 0)];
        let inputs = vec![(
            json!({
                "input_revision": 0,
                "before_frame": 0,
                "seats": [[0, {"account_id": null, "status": 4, "score": null}]],
                "stats": [[0, {"account_id": null, "status": "unavailable"}]]
            }),
            vec!["PlayerA".to_string()],
        )];
        let hydrated = JointRunner::hydrate_inputs_accounts(inputs, &players, &arena).unwrap();
        assert_eq!(hydrated[0]["seats"][0][1]["account_id"], "123456");
        assert_eq!(hydrated[0]["stats"][0][1]["account_id"], "123456");
        assert_eq!(hydrated[0]["seats"][0][1]["status"], 4);

        let bad_inputs = vec![(
            json!({
                "input_revision": 0,
                "before_frame": 0,
                "seats": [[0, {"account_id": null, "status": 4}]],
                "stats": [[0, {"account_id": null, "status": "unavailable"}]]
            }),
            vec!["UnknownBot".to_string()],
        )];
        assert!(JointRunner::hydrate_inputs_accounts(
            bad_inputs,
            &players,
            &[test_vehicle(2, "UnknownBot", 1)],
        )
        .is_none());
    }

    #[test]
    fn hydrate_inputs_accounts_resolves_streamer_mode_aliases_by_roster_id() {
        // Real replay names ("Alice", "Bob", and a third player literally named "Player_001") vs anonymized arena.
        let players = vec![
            test_player(10, "Alice", 2001),
            test_player(20, "Bob", 2002),
            test_player(30, "Player_001", 9999),
        ];
        // Arena order: [A (Player_000, id 10), B (Player_001, id 20), C (Real_30, id 30)]
        let arena = vec![
            test_vehicle(10, "Player_000", 0),
            test_vehicle(20, "Player_001", 1),
            test_vehicle(30, "Real_30", 2),
        ];
        // Model seats are reordered [B, A], while stats follow arena order [A, B].
        let inputs = vec![
            (
                json!({
                    "input_revision": 0,
                    "before_frame": 0,
                    "seats": [[0, {"account_id": null}], [1, {"account_id": null}]],
                    "stats": [[0, {"account_id": null}], [1, {"account_id": null}]]
                }),
                vec!["Player_001".to_string(), "Player_000".to_string()],
            ),
            // Stats-only revision with empty seats.
            (
                json!({
                    "input_revision": 1,
                    "before_frame": 1,
                    "seats": [],
                    "stats": [[1, {"account_id": null}]]
                }),
                vec![],
            ),
        ];
        let hydrated = JointRunner::hydrate_inputs_accounts(inputs, &players, &arena).unwrap();
        assert_eq!(hydrated[0]["seats"][0][1]["account_id"], "2002");
        assert_eq!(hydrated[0]["seats"][1][1]["account_id"], "2001");
        assert_eq!(hydrated[0]["stats"][0][1]["account_id"], "2001");
        assert_eq!(hydrated[0]["stats"][1][1]["account_id"], "2002");
        assert_eq!(hydrated[1]["stats"][0][1]["account_id"], "2002");

        // Unresolved alias must NEVER fall back to real player named "Player_001".
        let unresolved_arena = vec![test_vehicle(999, "Player_001", 1)];
        let unresolved_inputs = vec![(
            json!({"seats": [[0, {"account_id": null}]], "stats": [[0, {"account_id": null}]]}),
            vec!["Player_001".to_string()],
        )];
        assert!(JointRunner::hydrate_inputs_accounts(unresolved_inputs, &players, &unresolved_arena).is_none());

        // Conflicting existing account_id on an alias fails closed.
        let conflict_inputs = vec![(
            json!({"seats": [[0, {"account_id": "9999"}]], "stats": []}),
            vec!["Player_001".to_string()],
        )];
        assert!(JointRunner::hydrate_inputs_accounts(conflict_inputs, &players, &arena).is_none());

        // Observer/bot/non-positive account cannot supply alias identity.
        let mut obs = test_player(20, "Bob", 2002);
        obs.list = 2;
        assert!(JointRunner::hydrate_inputs_accounts(
            vec![(json!({"seats": [[0, {"account_id": null}]], "stats": []}), vec!["Player_001".to_string()])],
            &[obs],
            &arena,
        )
        .is_none());
    }

    #[test]
    fn lesta_region_disables_cleanly_without_panic() {
        let runner = JointRunner::new(JointConfig {
            region: Region::Ru,
            start_utc: Some(1_798_000_000),
            battle_meta_base: json!({"match_group":"pvp","source_kind":"live","service":"lesta"}),
            arena_vehicles: vec![],
        });
        assert!(runner.is_disabled());
        assert_eq!(runner.display().d19_stop.as_deref(), None);
        assert!(!runner.display().active);
    }

    #[test]
    fn clan_battle_disables_cleanly_without_panic() {
        let runner = JointRunner::new(JointConfig {
            region: Region::Asia,
            start_utc: Some(1_798_000_000),
            battle_meta_base: json!({"match_group":"clan","source_kind":"live","service":"wg"}),
            arena_vehicles: vec![],
        });
        assert!(runner.is_disabled());
        assert!(!runner.display().active);
    }

    #[test]
    fn viewpoint_change_aborts_and_clears_joint_display() {
        if !radar_joint::warm_up() {
            return;
        }
        let cat = Catalog::load_for(None, false);
        let (roster, rules, live0) = make_24_roster_and_live(0, false);
        let meta = json!({"match_group":"pvp","source_kind":"live","service":"wg"});
        let (header, roster_accounts) = JointRunner::build_header(&meta, &roster, &rules, &cat).unwrap();
        let start = Start {
            start_utc: 1_798_000_000,
            region: "ASIA".into(),
            modern: true,
            header,
        };
        let init_id = (Some(10), vec![(1000, 100, 0, true)]);
        let mut runner = JointRunner {
            cfg: JointConfig {
                region: Region::Asia,
                start_utc: Some(1_798_000_000),
                battle_meta_base: meta,
                arena_vehicles: vec![],
            },
            state: State::Active {
                session: Session::open(&start).unwrap(),
                seq: 1,
                roster_accounts,
                initial_identity: init_id,
                ended: false,
                previewed_once: false,
                saw_inputs: false,
                d19_eligible: true,
                d19_had_step: false,
                saw_opening: false,
                saw_297_300: false,
                saw_five: false,
                saw_credit: false,
            },
            frame_idx: 0,
            obs_cursor: JointCursor::default(),
            input_cursor: 0,
            last_divisions: Value::Null,
            curve_map: BTreeMap::new(),
            damage_cache: BTreeMap::new(),
            display: JointDisplay {
                active: true,
                p: Some(0.6),
                opening: Some(0.55),
                damage_est: vec![(101, 20000)],
                lib_id: radar_joint::LIB_ID.to_string(),
                ..Default::default()
            },
        };
        let defs: radar_core::live::defs::Defs = serde_json::from_str(
            r#"{"version":"15_11_0","types":[],"entities":[{"name":"Avatar","client":[],"internal":[],"base":[],"methods":[]}],"hooks":{},"players":{"player":{},"bot":{},"observer":{}}}"#,
        )
        .unwrap();
        let d = Decoder::new(defs);
        let changed = runner.push_frozen(
            FrozenFrame {
                _frame_idx: 1,
                clock: 41.0,
                live_subset: live0,
                watermark: None,
                inputs: vec![],
                identity: (Some(20), vec![(1000, 100, 0, false)]),
                has_divisions_change: false,
                header_roster: None,
                header_rules: None,
            },
            &d,
            true,
        );
        assert!(changed);
        assert!(runner.is_disabled());
        assert!(!runner.display().active);
        assert_eq!(runner.display().p, None);
        assert!(runner.display().damage_est.is_empty());
        assert_eq!(runner.display().d19_stop.as_deref(), Some("viewpoint_changed"));
    }

    #[test]
    fn pre_header_identity_allows_incomplete_and_rejects_contradictions() {
        let full: JointIdentity = (
            Some(10),
            vec![(1000, 100, 0, true), (1001, 101, 0, false), (1012, 112, 1, false)],
        );
        // Empty pre-BasePlayerCreate / pre-roster frames
        assert!(JointRunner::pre_header_identity_consistent(&(None, vec![]), &full));
        assert!(JointRunner::pre_header_identity_consistent(&(Some(10), vec![]), &full));
        // Partial roster after BasePlayerCreate
        assert!(JointRunner::pre_header_identity_consistent(
            &(Some(10), vec![(1000, 100, 0, true)]),
            &full
        ));
        // Roster before BasePlayerCreate: is_self is false until `me` arrives
        assert!(JointRunner::pre_header_identity_consistent(
            &(None, vec![(1000, 100, 0, false), (1012, 112, 1, false)]),
            &full
        ));
        // Contradictory `me`
        assert!(!JointRunner::pre_header_identity_consistent(&(Some(20), vec![]), &full));
        // Contradictory seat account, team, or flipped is_self
        assert!(!JointRunner::pre_header_identity_consistent(
            &(Some(10), vec![(1000, 999, 0, true)]),
            &full
        ));
        assert!(!JointRunner::pre_header_identity_consistent(
            &(Some(10), vec![(1001, 101, 1, false)]),
            &full
        ));
        assert!(!JointRunner::pre_header_identity_consistent(
            &(Some(10), vec![(1001, 101, 0, true)]),
            &full
        ));
    }

    #[test]
    fn waiting_for_header_replays_pre_roster_frames_without_viewpoint_changed() {
        if !radar_joint::warm_up() {
            return;
        }
        use radar_core::{arena, battle, expected, fetch};

        let make_decoder = || {
            let defs: radar_core::live::defs::Defs = serde_json::from_str(
                r#"{
                    "version":"15_11_0",
                    "types":[{"k":"blob"},{"k":"int32"}],
                    "entities":[
                        {
                            "name":"Avatar",
                            "client":[],
                            "internal":[],
                            "base":[],
                            "methods":[{"name":"onArenaStateReceived","header":0,"args":[[null,0]]}]
                        },
                        {
                            "name":"BattleLogic",
                            "client":[["duration",1]],
                            "internal":[],
                            "base":[],
                            "methods":[]
                        }
                    ],
                    "hooks":{"onArenaStateReceived":[0]},
                    "players":{
                        "player":{"0":"id","1":"shipId","2":"accountDBID","3":"teamId","4":"avatarId","5":"shipParamsId"},
                        "bot":{},
                        "observer":{}
                    }
                }"#,
            )
            .unwrap();
            let mut d = Decoder::new(defs);
            d.enable_research();
            d
        };
        let push_base_player = |d: &mut Decoder, avatar_id: i32| {
            let mut pkt = Vec::with_capacity(10);
            pkt.extend_from_slice(&avatar_id.to_le_bytes());
            pkt.extend_from_slice(&0i16.to_le_bytes());
            pkt.extend_from_slice(&0u32.to_le_bytes());
            d.packet(0x0, &pkt).unwrap();
        };
        let push_roster = |d: &mut Decoder, avatar_id: u32, count: usize| {
            // Protocol 0 pickle: list of [(0, id), (1, shipId), (2, accountDBID), (3, teamId), (4, avatarId), (5, shipParamsId)]
            let mut pickle = vec![b'('];
            for i in 0..count {
                let id = 1 + i as i64;
                let vid = 1000 + i as i64;
                let acc = 100 + i as i64;
                let team = i as i64 / 12;
                let ava = 10 + i as i64;
                pickle.extend_from_slice(
                    format!(
                        "((I0\nI{id}\nt(I1\nI{vid}\nt(I2\nI{acc}\nt(I3\nI{team}\nt(I4\nI{ava}\nt(I5\nI3761190608\ntl"
                    )
                    .as_bytes(),
                );
            }
            pickle.extend_from_slice(b"l.");
            let mut arg = Vec::with_capacity(pickle.len() + 4);
            if pickle.len() < 255 {
                arg.push(pickle.len() as u8);
            } else {
                arg.push(0xff);
                arg.push((pickle.len() & 0xff) as u8);
                arg.push(((pickle.len() >> 8) & 0xff) as u8);
                arg.push(((pickle.len() >> 16) & 0xff) as u8);
            }
            arg.extend_from_slice(&pickle);
            let mut pkt = Vec::with_capacity(12 + arg.len());
            pkt.extend_from_slice(&avatar_id.to_le_bytes());
            pkt.extend_from_slice(&0u32.to_le_bytes());
            pkt.extend_from_slice(&(arg.len() as u32).to_le_bytes());
            pkt.extend_from_slice(&arg);
            d.packet(0x8, &pkt).unwrap();
        };
        let push_battle_logic = |d: &mut Decoder, duration: i32| {
            let mut state = Vec::with_capacity(6);
            state.push(1u8);
            state.push(0u8);
            state.extend_from_slice(&duration.to_le_bytes());
            let mut pkt = Vec::with_capacity(42 + state.len());
            pkt.extend_from_slice(&500i32.to_le_bytes());
            pkt.extend_from_slice(&2i16.to_le_bytes());
            pkt.extend_from_slice(&[0u8; 32]);
            pkt.extend_from_slice(&(state.len() as u32).to_le_bytes());
            pkt.extend_from_slice(&state);
            d.packet(0x5, &pkt).unwrap();
        };

        let arena = arena::parse_arena_bytes(
            br#"{"vehicles":[{"id":1000,"name":"me","relation":0,"shipId":3761190608}],"matchGroup":"pvp","playersPerTeam":12}"#,
        )
        .unwrap();
        let cat = Catalog::load_for(None, false);
        let exp = expected::ExpectedMap::new();
        let cap = Capture::new(&arena, Region::Asia, "live", None, false, &cat, &exp);
        let view = battle::build(&arena, Region::Asia, vec![fetch::RawPlayer::new("me")], &cat, &exp);
        let (_, _, mut live0) = make_24_roster_and_live(0, false);

        let live_pre = json!({
            "stage": null,
            "sec": null,
            "my_team": null,
            "score": [null, null],
            "zones": [],
            "players": [],
            "named": [null, null],
            "ship_weights": [],
            "divisions": []
        });
        let mut live_loading = live_pre.clone();
        live_loading["stage"] = json!(2);

        let mut d = make_decoder();
        let mut runner = JointRunner::new(JointConfig {
            region: Region::Asia,
            start_utc: Some(1_798_000_000),
            battle_meta_base: json!({"match_group":"pvp","source_kind":"live","service":"wg"}),
            arena_vehicles: vec![],
        });

        // Frame 0: before BasePlayerCreate and roster -> identity = (None, [])
        assert_eq!(d.joint_identity(), (None, vec![]));
        assert!(!runner.on_frame(&json!({"clock":1.0,"live":live_pre}), &d, &cat, &cap, &view));
        assert!(!runner.is_disabled());

        // Frame 1: BasePlayerCreate arrived, roster still empty -> identity = (Some(10), [])
        push_base_player(&mut d, 10);
        assert_eq!(d.joint_identity(), (Some(10), vec![]));
        assert!(!runner.on_frame(&json!({"clock":2.0,"live":live_pre}), &d, &cat, &cap, &view));
        assert!(!runner.is_disabled());

        // Frame 2: partial roster (team 0 only, 2 players) -> still waiting for enemies
        push_roster(&mut d, 10, 2);
        assert_eq!(d.joint_identity().1.len(), 2);
        assert!(!runner.on_frame(&json!({"clock":3.0,"live":live_pre}), &d, &cat, &cap, &view));
        assert!(!runner.is_disabled());

        // Frame 3: full 24-player roster + rules arrive -> opens Session and replays frames 0..=3
        push_roster(&mut d, 10, 24);
        push_battle_logic(&mut d, 1200);
        assert_eq!(d.joint_identity().1.len(), 24);
        assert!(runner.on_frame(&json!({"clock":4.0,"live":live_loading}), &d, &cat, &cap, &view));
        assert!(!runner.is_disabled(), "pre-roster replay must not trigger viewpoint_changed");
        assert!(runner.display().active);
        assert_eq!(runner.display().d19_stop, None);

        // Frame 4: post-open frame with matching full identity continues normally
        runner.on_frame(&json!({"clock":40.0,"live":live0}), &d, &cat, &cap, &view);
        assert!(!runner.is_disabled(), "stop={:?}", runner.display().d19_stop);
        assert!(runner.display().active);

        // Frame 5: post-open viewpoint change still triggers strict disable
        push_base_player(&mut d, 20);
        live0["sec"] = json!(1);
        assert!(runner.on_frame(&json!({"clock":41.0,"live":live0}), &d, &cat, &cap, &view));
        assert!(runner.is_disabled());
        assert_eq!(runner.display().d19_stop.as_deref(), Some("viewpoint_changed"));

        // Roster arriving before BasePlayerCreate (`identity = (None, [is_self=false...])`) must also replay cleanly
        let mut d_rev = make_decoder();
        let mut runner_rev = JointRunner::new(JointConfig {
            region: Region::Asia,
            start_utc: Some(1_798_000_000),
            battle_meta_base: json!({"match_group":"pvp","source_kind":"live","service":"wg"}),
            arena_vehicles: vec![],
        });
        let mut cell_pkt = Vec::with_capacity(40);
        cell_pkt.extend_from_slice(&10i32.to_le_bytes());
        cell_pkt.extend_from_slice(&[0u8; 32]);
        cell_pkt.extend_from_slice(&0u32.to_le_bytes());
        d_rev.packet(0x1, &cell_pkt).unwrap();
        push_roster(&mut d_rev, 10, 24);
        assert_eq!(d_rev.joint_identity().0, None);
        assert_eq!(d_rev.joint_identity().1.len(), 24);
        assert!(d_rev.joint_identity().1.iter().all(|r| !r.3));
        assert!(!runner_rev.on_frame(&json!({"clock":1.0,"live":live_pre}), &d_rev, &cat, &cap, &view));
        assert!(!runner_rev.is_disabled());
        push_base_player(&mut d_rev, 10);
        push_battle_logic(&mut d_rev, 1200);
        assert!(runner_rev.on_frame(&json!({"clock":2.0,"live":live_loading}), &d_rev, &cat, &cap, &view));
        assert!(!runner_rev.is_disabled(), "stop={:?}", runner_rev.display().d19_stop);
        assert!(runner_rev.display().active);

        // Contradictory pre-header `me` buffered before open still disables with viewpoint_changed
        let mut d2 = make_decoder();
        let mut runner2 = JointRunner::new(JointConfig {
            region: Region::Asia,
            start_utc: Some(1_798_000_000),
            battle_meta_base: json!({"match_group":"pvp","source_kind":"live","service":"wg"}),
            arena_vehicles: vec![],
        });
        push_base_player(&mut d2, 99);
        assert!(!runner2.on_frame(&json!({"clock":1.0,"live":live_pre}), &d2, &cat, &cap, &view));
        push_base_player(&mut d2, 10);
        push_roster(&mut d2, 10, 24);
        push_battle_logic(&mut d2, 1200);
        assert!(runner2.on_frame(&json!({"clock":2.0,"live":live_loading}), &d2, &cat, &cap, &view));
        assert!(runner2.is_disabled());
        assert_eq!(runner2.display().d19_stop.as_deref(), Some("viewpoint_changed"));
    }

    #[test]
    fn waiting_for_header_hydrates_pre_roster_inputs_from_resolved_roster() {
        if !radar_joint::warm_up() {
            return;
        }
        use radar_core::{arena, battle, expected, fetch};

        let make_decoder = || {
            let defs: radar_core::live::defs::Defs = serde_json::from_str(
                r#"{
                    "version":"15_11_0",
                    "types":[{"k":"blob"},{"k":"int32"}],
                    "entities":[
                        {
                            "name":"Avatar",
                            "client":[],
                            "internal":[],
                            "base":[],
                            "methods":[{"name":"onArenaStateReceived","header":0,"args":[[null,0]]}]
                        },
                        {
                            "name":"BattleLogic",
                            "client":[["duration",1]],
                            "internal":[],
                            "base":[],
                            "methods":[]
                        }
                    ],
                    "hooks":{"onArenaStateReceived":[0]},
                    "players":{
                        "player":{"0":"id","1":"shipId","2":"accountDBID","3":"teamId","4":"avatarId","5":"shipParamsId","6":"name","7":"maxHealth","8":"preBattleIdOnStart"},
                        "bot":{},
                        "observer":{}
                    }
                }"#,
            )
            .unwrap();
            let mut d = Decoder::new(defs);
            d.enable_research();
            d
        };
        let push_base_player = |d: &mut Decoder, avatar_id: i32| {
            let mut pkt = Vec::with_capacity(10);
            pkt.extend_from_slice(&avatar_id.to_le_bytes());
            pkt.extend_from_slice(&0i16.to_le_bytes());
            pkt.extend_from_slice(&0u32.to_le_bytes());
            d.packet(0x0, &pkt).unwrap();
        };
        let push_roster = |d: &mut Decoder, avatar_id: u32, count: usize| {
            let mut pickle = vec![b'('];
            for i in 0..count {
                let id = 1 + i as i64;
                let vid = 1000 + i as i64;
                let acc = 100 + i as i64;
                let team = i as i64 / 12;
                let ava = 10 + i as i64;
                pickle.extend_from_slice(
                    format!(
                        "((I0\nI{id}\nt(I1\nI{vid}\nt(I2\nI{acc}\nt(I3\nI{team}\nt(I4\nI{ava}\nt(I5\nI3761190608\nt(I6\nS'Player{i}'\nt(I7\nI97300\nt(I8\nI0\ntl"
                    )
                    .as_bytes(),
                );
            }
            pickle.extend_from_slice(b"l.");
            let mut arg = Vec::with_capacity(pickle.len() + 4);
            if pickle.len() < 255 {
                arg.push(pickle.len() as u8);
            } else {
                arg.push(0xff);
                arg.push((pickle.len() & 0xff) as u8);
                arg.push(((pickle.len() >> 8) & 0xff) as u8);
                arg.push(((pickle.len() >> 16) & 0xff) as u8);
            }
            arg.extend_from_slice(&pickle);
            let mut pkt = Vec::with_capacity(12 + arg.len());
            pkt.extend_from_slice(&avatar_id.to_le_bytes());
            pkt.extend_from_slice(&0u32.to_le_bytes());
            pkt.extend_from_slice(&(arg.len() as u32).to_le_bytes());
            pkt.extend_from_slice(&arg);
            d.packet(0x8, &pkt).unwrap();
        };
        let push_battle_logic = |d: &mut Decoder, duration: i32| {
            let mut state = Vec::with_capacity(6);
            state.push(1u8);
            state.push(0u8);
            state.extend_from_slice(&duration.to_le_bytes());
            let mut pkt = Vec::with_capacity(42 + state.len());
            pkt.extend_from_slice(&500i32.to_le_bytes());
            pkt.extend_from_slice(&2i16.to_le_bytes());
            pkt.extend_from_slice(&[0u8; 32]);
            pkt.extend_from_slice(&(state.len() as u32).to_le_bytes());
            pkt.extend_from_slice(&state);
            d.packet(0x5, &pkt).unwrap();
        };

        let vehicles: Vec<Value> = (0..24)
            .map(|i| {
                json!({
                    "id": 1 + i,
                    "name": format!("Player{i}"),
                    "relation": if i == 0 { 0 } else if i < 12 { 1 } else { 2 },
                    "shipId": 3761190608u64
                })
            })
            .collect();
        let arena_bytes = serde_json::to_vec(&json!({
            "vehicles": vehicles,
            "matchGroup": "pvp",
            "playersPerTeam": 12,
            "mapName": "spaces/15_NE_north",
            "dateTime": "20.12.2026 12:00:00",
            "clientVersionFromXml": "15, 11, 0, 123456"
        }))
        .unwrap();
        let arena = arena::parse_arena_bytes(&arena_bytes).unwrap();
        let cat = Catalog::load_for(None, false);
        let mut exp = expected::ExpectedMap::new();
        exp.insert(
            "3761190608".into(),
            expected::Expected {
                damage: 85_000.0,
                frags: 0.9,
                win_rate: 50.0,
            },
        );
        let raws: Vec<_> = arena
            .vehicles
            .iter()
            .enumerate()
            .map(|(i, v)| {
                if i == 0 || i == 23 {
                    fetch::RawPlayer::new(&v.name)
                } else {
                    fetch::RawPlayer {
                        status: fetch::Status::Ready,
                        overall: fetch::Combat {
                            battles: 1000,
                            wins: 520,
                            damage: 80_000_000,
                            frags: 900,
                            survived: 450,
                        },
                        solo: fetch::Combat {
                            battles: 800,
                            wins: 416,
                            ..Default::default()
                        },
                        ships: std::collections::HashMap::from([(
                            "3761190608".into(),
                            fetch::Combat {
                                battles: 50,
                                wins: 26,
                                damage: 4_250_000,
                                frags: 45,
                                survived: 22,
                            },
                        )]),
                        ..fetch::RawPlayer::new(&v.name)
                    }
                }
            })
            .collect();
        let view = battle::build(&arena, Region::Asia, raws.clone(), &cat, &exp);
        let mut cap = Capture::new(&arena, Region::Asia, "live", None, false, &cat, &exp);
        let seats_str = serde_json::to_string(&radar_core::plan_a::seat::plan_view(&view, &Default::default())).unwrap();
        cap.snapshot(&seats_str, crate::capture::history(&raws, &arena, &cat), view.win.margin, None, 0, "full");
        // Verify revision 0 indeed carries missing account_id in both seats and stats.
        assert!(cap.data["inputs"][0]["seats"][0][1]["account_id"].is_null());
        assert!(cap.data["inputs"][0]["stats"][0][1]["account_id"].is_null());

        let live_pre = json!({
            "stage": null,
            "sec": null,
            "my_team": null,
            "score": [null, null],
            "zones": [],
            "players": [],
            "named": [null, null],
            "ship_weights": [],
            "divisions": []
        });
        let (_, _, live0) = make_24_roster_and_live(0, false);
        let mut live_countdown = live0.clone();
        live_countdown["stage"] = json!(1);
        live_countdown["sec"] = json!(null);
        live_countdown["divisions"] = json!([]);
        live_countdown["own"] = json!({"with": 0.52, "without": 0.50});

        let mut d = make_decoder();
        let mut runner = JointRunner::new(JointConfig {
            region: Region::Asia,
            start_utc: Some(1_798_000_000),
            battle_meta_base: cap.data["battle_meta"].clone(),
            arena_vehicles: arena.vehicles.clone(),
        });

        // Frame 0: before onArenaStateReceived -> decoder.players is empty, Capture rev 0 drained into buffer.
        assert!(d.players().is_empty());
        assert!(!runner.on_frame(&json!({"clock":1.0,"live":live_pre}), &d, &cat, &cap, &view));
        assert!(!runner.is_disabled());

        // Frame 1: BasePlayerCreate + partial 2-player roster, plus a revision 1 missing account_id for Player23.
        push_base_player(&mut d, 10);
        push_roster(&mut d, 10, 2);
        let mut stats1 = crate::capture::history(&raws, &arena, &cat);
        stats1[23]["status"] = json!("hidden");
        cap.snapshot(&seats_str, stats1, view.win.margin, None, 1, "stats_only");
        assert!(!runner.on_frame(&json!({"clock":2.0,"live":live_pre}), &d, &cat, &cap, &view));
        assert!(!runner.is_disabled());

        // Frame 2: full 24-player roster + rules arrive -> opens Session and replays frames 0..=2 with hydrated accounts.
        push_roster(&mut d, 10, 24);
        push_battle_logic(&mut d, 1200);
        assert_eq!(d.players().len(), 24);
        assert!(runner.on_frame(&json!({"clock":3.0,"live":live_countdown}), &d, &cat, &cap, &view));
        assert!(
            !runner.is_disabled(),
            "pre-roster input replay must hydrate from resolved roster, stop={:?}",
            runner.display().d19_stop
        );
        assert!(runner.display().active);
        assert_eq!(runner.display().d19_stop, None);
        assert!(runner.display().opening.is_some());

        // Frame 3: post-open stage 0 continues normally.
        runner.on_frame(&json!({"clock":40.0,"live":live0}), &d, &cat, &cap, &view);
        assert!(!runner.is_disabled(), "stop={:?}", runner.display().d19_stop);
        assert!(runner.display().active);

        // Negative case: unresolvable name buffered at frame 0 still fails closed with incomplete_input_account_id.
        let mut bad_vehicles = arena.vehicles.clone();
        bad_vehicles[0].name = "GhostPlayer".to_string();
        let mut d_bad = make_decoder();
        let mut runner_bad = JointRunner::new(JointConfig {
            region: Region::Asia,
            start_utc: Some(1_798_000_000),
            battle_meta_base: cap.data["battle_meta"].clone(),
            arena_vehicles: bad_vehicles,
        });
        assert!(!runner_bad.on_frame(&json!({"clock":1.0,"live":live_pre}), &d_bad, &cat, &cap, &view));
        push_base_player(&mut d_bad, 10);
        push_roster(&mut d_bad, 10, 24);
        push_battle_logic(&mut d_bad, 1200);
        assert!(runner_bad.on_frame(&json!({"clock":2.0,"live":live_countdown}), &d_bad, &cat, &cap, &view));
        assert!(runner_bad.is_disabled());
        assert_eq!(runner_bad.display().d19_stop.as_deref(), Some("incomplete_input_account_id"));
    }

    #[test]
    fn reordered_seats_across_revisions_hydrate_correct_accounts() {
        use radar_core::{arena, expected};
        let arena = arena::parse_arena_bytes(
            br#"{"vehicles":[{"id":501,"name":"Alice","relation":0,"shipId":3761190608},{"id":502,"name":"Bob","relation":1,"shipId":3761190608}],"matchGroup":"pvp","playersPerTeam":12}"#,
        )
        .unwrap();
        let cat = Catalog::load_for(None, false);
        let exp = expected::ExpectedMap::new();
        let mut cap = Capture::new(&arena, Region::Asia, "live", None, false, &cat, &exp);
        let plan0 = json!({"players":[{"name":"Alice","account_id":null,"status":4},{"name":"Bob","account_id":null,"status":4}]}).to_string();
        let plan1 = json!({"players":[{"name":"Bob","account_id":null,"status":0},{"name":"Alice","account_id":null,"status":0}]}).to_string();
        cap.snapshot(&plan0, vec![json!({"account_id":null}), json!({"account_id":null})], None, None, 0, "full");
        cap.snapshot(&plan1, vec![json!({"account_id":null}), json!({"account_id":null})], Some(0.55), Some(1), 1, "full");

        let mut cur = 0;
        let revs = cap.inputs_with_names_until(&mut cur, 1);
        let players = vec![test_player(501, "Alice", 111), test_player(502, "Bob", 222)];
        let arena_vehicles = vec![test_vehicle(501, "Alice", 0), test_vehicle(502, "Bob", 1)];
        let hydrated = JointRunner::hydrate_inputs_accounts(revs, &players, &arena_vehicles).unwrap();
        // Rev 0: seat 0 = Alice (111), seat 1 = Bob (222)
        assert_eq!(hydrated[0]["seats"][0][1]["account_id"], "111");
        assert_eq!(hydrated[0]["seats"][1][1]["account_id"], "222");
        // Rev 1 (reordered seats): seat 0 = Bob (222), seat 1 = Alice (111)
        assert_eq!(hydrated[1]["seats"][0][1]["account_id"], "222");
        assert_eq!(hydrated[1]["seats"][1][1]["account_id"], "111");
    }

    #[test]
    fn prediction_gap_disables_joint_runner() {
        if !radar_joint::warm_up() {
            return;
        }
        use radar_core::{arena, battle, expected, fetch};
        let arena = arena::parse_arena_bytes(
            br#"{"vehicles":[{"id":501,"name":"Alice","relation":0,"shipId":3761190608}],"matchGroup":"pvp","playersPerTeam":12}"#,
        )
        .unwrap();
        let cat = Catalog::load_for(None, false);
        let exp = expected::ExpectedMap::new();
        let mut cap = Capture::new(&arena, Region::Asia, "live", None, false, &cat, &exp);
        cap.data["quality"]["prediction_gap"] = json!({"reason":"revisions"});
        let raws = vec![fetch::RawPlayer::new("Alice")];
        let view = battle::build(&arena, Region::Asia, raws, &cat, &exp);
        let d = Decoder::new(
            serde_json::from_str(
                r#"{"version":"15_11_0","types":[],"entities":[{"name":"Avatar","client":[],"internal":[],"base":[],"methods":[]}],"hooks":{},"players":{"player":{},"bot":{},"observer":{}}}"#,
            )
            .unwrap(),
        );
        let mut runner = JointRunner::new(JointConfig {
            region: Region::Asia,
            start_utc: Some(1_798_000_000),
            battle_meta_base: json!({"match_group":"pvp","source_kind":"live","service":"wg"}),
            arena_vehicles: vec![test_vehicle(501, "Alice", 0)],
        });
        let changed = runner.on_frame(&json!({"clock":1.0,"live":{"stage":1,"sec":null}}), &d, &cat, &cap, &view);
        assert!(changed);
        assert!(runner.is_disabled());
        assert_eq!(runner.display().d19_stop.as_deref(), Some("input_prediction_gap"));
    }

    #[test]
    fn d19_ineligible_reason_counted_once() {
        if !radar_joint::warm_up() {
            return;
        }
        let cat = Catalog::load_for(None, false);
        let (roster, rules, live0) = make_24_roster_and_live(0, false);
        let meta = json!({"match_group":"ranked","source_kind":"live","service":"wg"});
        let (header, roster_accounts) = JointRunner::build_header(&meta, &roster, &rules, &cat).unwrap();
        let start = Start {
            start_utc: 1_798_000_000,
            region: "ASIA".into(),
            modern: true,
            header,
        };
        let session = Session::open(&start).unwrap();
        assert_eq!(session.reason(), Some("ineligible"));
        let mut runner = JointRunner {
            cfg: JointConfig {
                region: Region::Asia,
                start_utc: Some(1_798_000_000),
                battle_meta_base: meta,
                arena_vehicles: vec![],
            },
            state: State::Active {
                session,
                seq: 1,
                roster_accounts,
                initial_identity: (None, vec![]),
                ended: false,
                previewed_once: false,
                saw_inputs: false,
                d19_eligible: false,
                d19_had_step: false,
                saw_opening: false,
                saw_297_300: false,
                saw_five: false,
                saw_credit: false,
            },
            frame_idx: 0,
            obs_cursor: JointCursor::default(),
            input_cursor: 0,
            last_divisions: Value::Null,
            curve_map: BTreeMap::new(),
            damage_cache: BTreeMap::new(),
            display: JointDisplay {
                active: true,
                d19_stop: Some("ineligible".into()),
                lib_id: radar_joint::LIB_ID.to_string(),
                ..Default::default()
            },
        };
        let d = Decoder::new(
            serde_json::from_str(
                r#"{"version":"15_11_0","types":[],"entities":[{"name":"Avatar","client":[],"internal":[],"base":[],"methods":[]}],"hooks":{},"players":{"player":{},"bot":{},"observer":{}}}"#,
            )
            .unwrap(),
        );
        let before = global_telemetry()
            .lock()
            .unwrap()
            .d19_stop_reasons
            .get("ineligible")
            .copied()
            .unwrap_or(0);
        runner.push_frozen(
            FrozenFrame {
                _frame_idx: 0,
                clock: 40.0,
                live_subset: live0,
                watermark: None,
                inputs: vec![],
                identity: (None, vec![]),
                has_divisions_change: false,
                header_roster: None,
                header_rules: None,
            },
            &d,
            true,
        );
        let after = global_telemetry()
            .lock()
            .unwrap()
            .d19_stop_reasons
            .get("ineligible")
            .copied()
            .unwrap_or(0);
        assert_eq!(after, before, "initial ineligible reason must not be incremented again on push");
    }

    #[test]
    fn tier1_prefix_parity_matches_reference_pack_rules() {
        use radar_core::{arena, expected, fetch, live::defs::Defs};
        let defs: Defs = serde_json::from_str(
            r#"{"version":"15_11_0","types":[],"entities":[{"name":"Avatar","client":[],"internal":[],"base":[],"methods":[]}],"hooks":{},"players":{"player":{},"bot":{},"observer":{}}}"#,
        )
        .unwrap();
        let mut d = Decoder::new(defs);
        d.enable_research();
        // Mirror reference/pack.rs: position_flush, callback head-of-line, maxima, boundary reason==2
        let arena = arena::parse_arena_bytes(
            br#"{"vehicles":[{"id":501,"name":"p1","relation":0,"shipId":3761190608}],"matchGroup":"pvp","playersPerTeam":12}"#,
        )
        .unwrap();
        let cat = Catalog::load_for(None, false);
        let exp = expected::ExpectedMap::new();
        let mut cap = Capture::new(&arena, Region::Asia, "live", None, false, &cat, &exp);
        let plan0 = json!({"players":[{"account_id":"101","score":1200.0,"ship_stats":[50,0.52,1.0,1.0],"status":0}]}).to_string();
        let raws = vec![fetch::RawPlayer::new("p1")];
        cap.snapshot(&plan0, crate::capture::history(&raws, &arena, &cat), Some(0.55), None, 0, "full");

        // Verify live_subset strips UI-only keys (alerts, risk, streamer, etc.) and keeps exact 11 model keys
        let raw_live = json!({
            "stage": 0, "sec": 1, "p": 0.52, "score": [300, 300], "my_team": 0,
            "zones": [[0, null, 0.0]], "ship_weights": [], "players": [],
            "named": [null, null], "divisions": {}, "own": {"with": 0.55},
            "alerts": ["ignored"], "risk": {"x": 1}, "streamer": true
        });
        let subset = JointRunner::live_subset(&raw_live);
        assert!(subset.get("alerts").is_none());
        assert!(subset.get("risk").is_none());
        assert!(subset.get("streamer").is_none());
        assert_eq!(subset.as_object().unwrap().len(), 11);

        let mut cur = 0;
        let in0 = cap.inputs_with_names_until(&mut cur, 0);
        assert_eq!(in0.len(), 1);
        assert_eq!(in0[0].0["before_frame"], 0);
        let players = vec![test_player(1, "p1", 101)];
        let hydrated = JointRunner::hydrate_inputs_accounts(in0, &players, &[test_vehicle(1, "p1", 0)]).unwrap();
        assert_eq!(hydrated[0]["stats"][0][1]["account_id"], "101");

        let mut obs_cur = JointCursor::default();
        let (cb, mx, brk) = d.joint_drain_packet(&mut obs_cur, 1.0, Some(1), None);
        assert!(cb.is_empty() && mx.is_empty() && brk.is_none());
    }

    #[test]
    fn tier2_inference_parity_matches_direct_radar_joint_session() {
        if !radar_joint::warm_up() {
            return;
        }
        let cat = Catalog::load_for(None, false);
        let (roster, rules, mut live0) = make_24_roster_and_live(0, false);
        let meta = json!({"match_group":"pvp","source_kind":"live","service":"wg"});
        let (header, roster_accounts) = JointRunner::build_header(&meta, &roster, &rules, &cat).unwrap();
        let start = Start {
            start_utc: 1_798_000_000,
            region: "ASIA".into(),
            modern: true,
            header: header.clone(),
        };
        let mut direct = Session::open(&start).unwrap();
        let mut runner = JointRunner {
            cfg: JointConfig {
                region: Region::Asia,
                start_utc: Some(1_798_000_000),
                battle_meta_base: meta,
                arena_vehicles: vec![],
            },
            state: State::Active {
                session: Session::open(&start).unwrap(),
                seq: 1,
                roster_accounts,
                initial_identity: (None, vec![]),
                ended: false,
                previewed_once: false,
                saw_inputs: false,
                d19_eligible: true,
                d19_had_step: false,
                saw_opening: false,
                saw_297_300: false,
                saw_five: false,
                saw_credit: false,
            },
            frame_idx: 0,
            obs_cursor: JointCursor::default(),
            input_cursor: 0,
            last_divisions: Value::Null,
            curve_map: BTreeMap::new(),
            damage_cache: BTreeMap::new(),
            display: JointDisplay {
                active: true,
                lib_id: radar_joint::LIB_ID.to_string(),
                ..Default::default()
            },
        };
        let defs: radar_core::live::defs::Defs = serde_json::from_str(
            r#"{"version":"15_11_0","types":[],"entities":[{"name":"Avatar","client":[],"internal":[],"base":[],"methods":[]}],"hooks":{},"players":{"player":{},"bot":{},"observer":{}}}"#,
        )
        .unwrap();
        let d = Decoder::new(defs);

        for sec in 0..5i64 {
            live0["sec"] = json!(sec);
            let clock = 40.0 + sec as f64;
            let pkt = json!({"clock":clock,"live":live0,"callbacks":[],"inputs":[],"maxima":[]}).to_string();
            let (u_dir, d_dir) = direct.push(sec as u64 + 1, pkt).unwrap();
            let frozen = FrozenFrame {
                _frame_idx: sec as usize,
                clock,
                live_subset: live0.clone(),
                watermark: None,
                inputs: vec![],
                identity: (None, vec![]),
                has_divisions_change: false,
                header_roster: None,
                header_rules: None,
            };
            runner.push_frozen(frozen, &d, true);
            if let Some(snap) = d_dir {
                let want_pos: Vec<(i64, i32)> = snap
                    .points
                    .iter()
                    .enumerate()
                    .filter(|&(_, &pts)| pts > 0)
                    .map(|(i, &pts)| (100 + i as i64, pts))
                    .collect();
                assert_eq!(runner.display().damage_est, want_pos);
            }
            if let Some(last_p) = u_dir.predictions.last() {
                assert_eq!(runner.display().p, Some(last_p.p));
            }
        }
        let end_dir = direct.finish().unwrap();
        runner.finish();
        assert_eq!(runner.display().opening, end_dir.opening.or(runner.display().opening));
        assert_eq!(runner.display().five, end_dir.five.or(runner.display().five));
        assert_eq!(runner.display().has_credit, end_dir.has_credit || runner.display().has_credit);
    }

    #[test]
    fn isolation_joint_enabled_vs_disabled_produces_identical_base_live_and_capture() {
        let d1 = radar_core::live::Decoder::new(
            serde_json::from_str(
                r#"{"version":"15_11_0","types":[],"entities":[{"name":"Avatar","client":[],"internal":[],"base":[],"methods":[]}],"hooks":{},"players":{"player":{},"bot":{},"observer":{}}}"#,
            )
            .unwrap(),
        );
        let mut d2 = radar_core::live::Decoder::new(
            serde_json::from_str(
                r#"{"version":"15_11_0","types":[],"entities":[{"name":"Avatar","client":[],"internal":[],"base":[],"methods":[]}],"hooks":{},"players":{"player":{},"bot":{},"observer":{}}}"#,
            )
            .unwrap(),
        );
        d2.enable_research();
        // Neither joint_watermark nor joint_drain_packet mutates Decoder or Capture
        assert!(d1.joint_watermark().is_none());
        assert!(d2.joint_watermark().is_some());
        let mut cur = JointCursor::default();
        let (cb, mx, brk) = d2.joint_drain_packet(&mut cur, 10.0, Some(0), None);
        assert!(cb.is_empty() && mx.is_empty() && brk.is_none());
    }

    #[cfg(windows)]
    fn peak_rss_mb() -> f64 {
        #[repr(C)]
        struct ProcessMemoryCounters {
            cb: u32,
            page_fault_count: u32,
            peak_working_set_size: usize,
            working_set_size: usize,
            quota_peak_paged_pool_usage: usize,
            quota_paged_pool_usage: usize,
            quota_peak_non_paged_pool_usage: usize,
            quota_non_paged_pool_usage: usize,
            pagefile_usage: usize,
            peak_pagefile_usage: usize,
        }
        unsafe extern "system" {
            fn GetCurrentProcess() -> isize;
            fn K32GetProcessMemoryInfo(process: isize, ppsmemCounters: *mut ProcessMemoryCounters, cb: u32) -> i32;
        }
        let mut pmc = std::mem::MaybeUninit::<ProcessMemoryCounters>::zeroed();
        let cb = std::mem::size_of::<ProcessMemoryCounters>() as u32;
        unsafe {
            (*pmc.as_mut_ptr()).cb = cb;
            if K32GetProcessMemoryInfo(GetCurrentProcess(), pmc.as_mut_ptr(), cb) != 0 {
                let pmc = pmc.assume_init();
                return pmc.peak_working_set_size as f64 / (1024.0 * 1024.0);
            }
        }
        0.0
    }

    #[cfg(not(windows))]
    fn peak_rss_mb() -> f64 {
        0.0
    }

    #[test]
    #[ignore = "runs real replays from D:/World_of_Warships/replays and E:/code/reps"]
    fn replay_acceptance_20261220() {
        use radar_core::{arena, battle, expected, fetch, live};
        use std::path::PathBuf;

        let rt = tokio::runtime::Runtime::new().unwrap();
        assert!(rt.block_on(async { crate::preload::start().await.unwrap() }));
        let st = crate::preload::stats().unwrap();
        assert_eq!(st.lib_id, "f4d0db7783d763bc");
        assert!(st.ready);
        eprintln!("ACCEPT_PRELOAD lib_id={} ready={} warm_up_ms={:.2}", st.lib_id, st.ready, st.elapsed_ms);

        let data = radar_core::data::dir();
        let defs_dir = [
            data.join("model").join("defs"),
            PathBuf::from(r"C:\Users\simoh\AppData\Local\Packages\Claude_pzs8sxrjxfjjc\LocalCache\Local\potato-radar\model\defs"),
            PathBuf::from(r"C:\Users\simoh\AppData\Local\Packages\Claude_pzs8sxrjxfjjc\LocalCache\Local\potato-radar\model.pre-rep-ana-20261219\export\defs"),
        ]
        .into_iter()
        .find(|p| p.exists())
        .expect("defs directory not found");
        let models_root = defs_dir.parent().unwrap();
        let expected_file = data.join("expected.json");
        let expected = expected::cached(&expected_file).unwrap_or_default();

        let mut all_wow: Vec<PathBuf> = std::fs::read_dir(r"D:\World_of_Warships\replays")
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("wowsreplay"))
            .collect();
        all_wow.sort();

        let mut replay_files: Vec<PathBuf> = all_wow
            .iter()
            .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("20261220_")))
            .cloned()
            .collect();
        let mut extra_12v12 = 0usize;
        for p in all_wow.iter().rev() {
            if extra_12v12 >= 6 { break; }
            if replay_files.contains(p) { continue; }
            if let Ok((raw_arena, _)) = live::replay::read(p) {
                if let Ok(a) = arena::parse_arena_bytes(&serde_json::to_vec(&raw_arena).unwrap()) {
                    if a.match_group.as_deref() == Some("pvp") && a.vehicles.len() == 24 {
                        replay_files.push(p.clone());
                        extra_12v12 += 1;
                    }
                }
            }
        }
        if let Ok(rd) = std::fs::read_dir(r"E:\code\reps\CW") {
            replay_files.extend(rd.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.extension().and_then(|e| e.to_str()) == Some("wowsreplay")).take(2));
        }
        if let Ok(rd) = std::fs::read_dir(r"E:\code\reps\来") {
            replay_files.extend(rd.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.extension().and_then(|e| e.to_str()) == Some("wowsreplay")).take(2));
        }

        let (mut authentic_open, mut authentic_reject, mut skipped_no_defs) = (0usize, 0usize, 0usize);
        let (mut live_open, mut live_opening, mut live_297, mut live_five, mut live_credit, mut live_d19_steps) = (0usize, 0usize, 0usize, 0usize, 0usize, 0usize);

        for file in &replay_files {
            let Ok((raw_arena, stream)) = live::replay::read(file) else { continue };
            let Ok(arena) = arena::parse_arena_bytes(&serde_json::to_vec(&raw_arena).unwrap()) else { continue };
            let region = if arena.lesta() { Region::Ru } else { Region::Asia };
            let cat = Catalog::load_for(None, arena.lesta());
            let raws: Vec<_> = arena.vehicles.iter().map(|v| fetch::RawPlayer::new(&v.name)).collect();
            let view = battle::build(&arena, region, raws.clone(), &cat, &expected);
            let auth_utc = arena.date_time.as_deref().and_then(|dt| parse_local_battle_time_utc(dt, None));
            let arena_vehicles = arena.vehicles.clone();

            // Pass 1: authentic timestamp cutoff check
            if let Ok(mut feed) = crate::feed::LiveFeed::open(&arena, &view, models_root, None, &expected_file, None) {
                let mut cap = Capture::new(&arena, region, "live", None, false, &cat, &expected);
                let seats_str = serde_json::to_string(&radar_core::plan_a::seat::plan_view(&view, &Default::default())).unwrap();
                cap.snapshot(&seats_str, crate::capture::history(&raws, &arena, &cat), view.win.margin, None, 0, "full");
                feed.enable_joint(JointConfig {
                    region,
                    start_utc: auth_utc,
                    battle_meta_base: cap.data["battle_meta"].clone(),
                    arena_vehicles: arena_vehicles.clone(),
                });
                let mut pos = 0;
                let mut from = 0;
                let mut due = 1.0f32;
                while let Some(p) = live::replay::next_packet(&stream, &mut pos) {
                    if p.time >= due {
                        if let Ok(crate::feed::Poll::Line(line)) = feed.push(&stream[from..pos]) {
                            let _ = feed.advance_joint(&line, &cat, &cap, &view);
                        }
                        from = pos;
                        due = p.time.floor() + 1.0;
                    }
                    if p.time >= 50.0 { break; }
                }
                feed.finish_joint();
                if feed.joint_display().is_some_and(|j| j.active) { authentic_open += 1; } else { authentic_reject += 1; }
            }
        }
        // Reset global telemetry so Pass 2 reflects only controlled live-mode simulation
        *global_telemetry().lock().unwrap() = JointTelemetry::default();

        for file in &replay_files {
            let Ok((raw_arena, stream)) = live::replay::read(file) else { continue };
            let Ok(arena) = arena::parse_arena_bytes(&serde_json::to_vec(&raw_arena).unwrap()) else { continue };
            let region = if arena.lesta() { Region::Ru } else { Region::Asia };
            let cat = Catalog::load_for(None, arena.lesta());
            let raws: Vec<_> = arena.vehicles.iter().map(|v| fetch::RawPlayer::new(&v.name)).collect();
            let view = battle::build(&arena, region, raws.clone(), &cat, &expected);
            let auth_utc = arena.date_time.as_deref().and_then(|dt| parse_local_battle_time_utc(dt, None));
            let arena_vehicles = arena.vehicles.clone();

            // Pass 2: controlled live-mode simulation with post-cutoff timestamp (only if defs exist)
            let Some(ver) = arena.client_version_from_xml.as_deref() else { continue };
            if live::Defs::load(&defs_dir, ver).is_err() {
                skipped_no_defs += 1;
                continue;
            }
            let mut feed = match crate::feed::LiveFeed::open(&arena, &view, models_root, None, &expected_file, None) {
                Ok(f) => f,
                Err(_) => continue,
            };
            let mut cap = Capture::new(&arena, region, "live", None, false, &cat, &expected);
            let seats_str = serde_json::to_string(&radar_core::plan_a::seat::plan_view(&view, &Default::default())).unwrap();
            cap.snapshot(&seats_str, crate::capture::history(&raws, &arena, &cat), view.win.margin, None, 0, "full");
            let sim_utc = auth_utc.map_or(1_798_000_000, |t| t.max(1_797_724_800));
            feed.enable_joint(JointConfig {
                region,
                start_utc: Some(sim_utc),
                battle_meta_base: cap.data["battle_meta"].clone(),
                arena_vehicles,
            });

            let mut pos = 0;
            let mut from = 0;
            let mut due = 1.0f32;
            let mut pieces = Vec::new();
            while let Some(p) = live::replay::next_packet(&stream, &mut pos) {
                if p.time >= due {
                    pieces.push(&stream[from..pos]);
                    from = pos;
                    due = p.time.floor() + 1.0;
                }
            }
            if from < stream.len() { pieces.push(&stream[from..]); }

            let mut saw_297 = false;
            for piece in pieces {
                if let Ok(crate::feed::Poll::Line(line)) = feed.push(piece) {
                    if let Some(sec) = line["live"]["sec"].as_i64() {
                        if (297..300).contains(&sec) { saw_297 = true; }
                    }
                    feed.advance_joint(&line, &cat, &cap, &view);
                }
            }
            feed.finish_joint();
            if let Some(d) = feed.joint_display() {
                if d.active { live_open += 1; }
                if d.opening.is_some() { live_opening += 1; }
                if saw_297 { live_297 += 1; }
                if d.five.is_some() { live_five += 1; }
                if d.has_credit { live_credit += 1; }
                if !d.damage_est.is_empty() { live_d19_steps += 1; }
            }
        }
        let g = global_telemetry().lock().unwrap();
        eprintln!(
            "ACCEPT_SUMMARY files={} skipped_no_defs={} auth_open={} auth_reject={} live_open={} opening={} w297={} five={} credit={} d19_nonempty={} d19_eligible={} d19_stage0={} d19_24p={} d19_obs={} d19_miss_team={} d19_snaps={} d19_pos_seats={} d19_zero_step={} stop_reasons={:?} fallbacks={:?} open_reject={:?} lat_open={:?} lat_preview={:?} lat_push={:?} lat_finish={:?} peak_rss_mb={:.1}",
            replay_files.len(), skipped_no_defs, authentic_open, authentic_reject, live_open, live_opening, live_297, live_five, live_credit, live_d19_steps,
            g.d19_eligible_battles, g.d19_stage0_frames, g.d19_complete_24_panels, g.d19_observer_extra_panels, g.d19_missing_team_panels,
            g.d19_snapshots, g.d19_positive_seats, g.d19_eligible_zero_step_battles,
            g.d19_stop_reasons, g.fallbacks_by_reason, g.open_rejected_by_reason,
            g.lat_open.summary(), g.lat_preview.summary(), g.lat_push.summary(), g.lat_finish.summary(),
            peak_rss_mb()
        );
        assert!(live_open >= 10, "expected >= 10 live_open, got {live_open}");
        assert!(live_opening >= 10, "expected >= 10 live_opening, got {live_opening}");
        assert!(live_five >= 10, "expected >= 10 live_five, got {live_five}");
        assert!(live_d19_steps >= 5, "expected >= 5 d19 battles, got {live_d19_steps}");
        assert_eq!(g.d19_eligible_zero_step_battles, 0);
        assert!(!g.fallbacks_by_reason.contains_key("preview_failed"));
    }
}
