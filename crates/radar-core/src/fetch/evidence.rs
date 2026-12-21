//! Pack snapshots and the compact local cache hint. No raw replies, free text, or per-ship lists.
use super::{Combat, RawPlayer, Status};
use crate::ships::Catalog;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::Arc;

#[derive(Debug, Clone, Default)]
pub struct Evidence {
    pub(crate) ship_id: Option<u64>,
    pub(super) source: Option<&'static str>,
    pub(super) received_at: Option<u64>,
    cache_age: Option<u64>,
    fetched_at: Option<u64>,
    account: Option<Arc<Value>>,
    pub(super) ship: Option<Arc<Value>>,
    pub(super) deep_refresh: Option<DeepRefresh>,
    pub(crate) hint: CacheHint,
}

/// No optional data here may make the player's main record unreadable or
/// introduce arbitrary strings into an uploaded pack.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
pub(crate) struct CacheHint {
    source: Option<Origin>,
    at: Option<u64>,
    times: Times,
    ship_at: Option<u64>,
    ship_id: Option<u64>,
    ship_times: Times,
    pvp: Option<Masks>,
    solo: Option<Masks>,
    ship: Option<Masks>,
    complete: Option<bool>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    ship_zero: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    ship_invalid: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    deep: Option<DeepHint>,
    #[serde(skip_serializing_if = "Option::is_none")]
    retained_xp: Option<RetainedXp>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
struct RetainedXp {
    source: Option<Origin>,
    fetched_at: Option<u64>,
    times: Times,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum DeepKind {
    Account,
    Refresh,
    Retained,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
struct DeepHint {
    kind: DeepKind,
    source: Option<Origin>,
    fetched_at: Option<u64>,
    times: Times,
    default_mask: Option<u32>,
    capped_mask: Option<u32>,
}

impl DeepHint {
    fn read(groups: &Value, kind: DeepKind, source: Option<Origin>, fetched_at: Option<u64>, times: Times) -> Self {
        // Same order as DeepStats after created_at / has_pvp. The input value
        // can legitimately be zero even when the source did provide a count.
        let mut default_mask = 0;
        let mut capped_mask = 0;
        for (i, (group, field)) in [
            ("pvp", "battles"),
            ("pvp", "xp"),
            ("pvp", "scouting"),
            ("pvp", "art_agro"),
            ("pvp", "torpedo_agro"),
            ("pvp", "capture"),
            ("pvp", "dropped"),
            ("pvp", "main_hits"),
            ("pvp", "main_shots"),
            ("rank_solo", "battles"),
            ("rank_solo", "wins"),
            ("rank_solo", "xp"),
            ("club", "battles"),
            ("club", "wins"),
            ("div2", "battles"),
            ("div2", "wins"),
            ("div3", "battles"),
            ("div3", "wins"),
        ]
        .into_iter()
        .enumerate()
        {
            match groups[group][field].as_u64() {
                None => default_mask |= 1 << i,
                Some(4_000_000_001) => capped_mask |= 1 << i,
                _ => {}
            }
        }
        Self {
            kind,
            source,
            fetched_at,
            times,
            default_mask: Some(default_mask),
            capped_mask: Some(capped_mask),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Origin {
    Vortex,
    Wg,
    Relay,
    RelayShown,
    RelayUrgent,
}

impl Origin {
    fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "vortex" => Self::Vortex,
            "wg" => Self::Wg,
            "relay" => Self::Relay,
            "relay_shown" => Self::RelayShown,
            "relay_urgent" => Self::RelayUrgent,
            _ => return None,
        })
    }
}

fn epoch(n: u64) -> bool {
    (1_000_000_000..253_402_300_800).contains(&n)
}

/// Explicit update / last battle Unix seconds only. Do not infer either from a fetch.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
struct Times(Option<u64>, Option<u64>);

impl Times {
    fn read(row: &Value, details: &Value) -> Self {
        let stamp = |k: &str| row.get(k).or_else(|| details.get(k)).and_then(Value::as_u64).filter(|&n| epoch(n));
        Self(stamp("updated_at"), stamp("last_battle_time"))
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
struct Masks(u32, u32, #[serde(default, skip_serializing_if = "std::ops::Not::not")] bool);

impl Masks {
    fn default_mask(self) -> u32 {
        if self.2 { 31 } else { self.0 & 31 }
    }

    fn read(c: &Value) -> Option<Self> {
        Some(Self(
            c["missing_mask"].as_u64()?.try_into().ok()?,
            c["capped_mask"].as_u64()?.try_into().ok()?,
            c["default_mask"] == 31,
        ))
    }
}

impl CacheHint {
    /// Copies only `other`'s `deep` provenance onto `dst` when a same-timestamp merge adopted `other`'s `deep`.
    pub(crate) fn adopt_deep(dst: &mut Option<Self>, other: Option<Self>) {
        let Some(deep) = other.and_then(|h| h.deep) else { return };
        dst.get_or_insert_with(Self::default).deep = Some(deep);
    }

    pub(crate) fn deserialize<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Self>, D::Error> {
        let v = Value::deserialize(d)?;
        let Ok(h) = serde_json::from_value::<Self>(v) else { return Ok(None) };
        let times = [h.at, h.ship_at, h.times.0, h.times.1, h.ship_times.0, h.ship_times.1];
        let valid = times.into_iter().flatten().all(epoch)
            && [h.pvp, h.solo, h.ship]
                .into_iter()
                .flatten()
                .all(|Masks(m, c, _)| (m | c) < 1 << 20 && m & c == 0)
            && h.deep.is_none_or(|d| {
                let (m, c) = (d.default_mask.unwrap_or_default(), d.capped_mask.unwrap_or_default());
                (m | c) < 1 << 18 && m & c == 0 && [d.fetched_at, d.times.0, d.times.1].into_iter().flatten().all(epoch)
            })
            && h.retained_xp
                .is_none_or(|x| [x.fetched_at, x.times.0, x.times.1].into_iter().flatten().all(epoch));
        Ok(valid.then_some(h))
    }
}

#[derive(Debug)]
pub(super) struct ShipEvidence {
    pub raw: Option<Value>,
    at: Option<u64>,
    times: Times,
    complete: bool,
}

impl ShipEvidence {
    pub(super) fn read(row: Option<&Value>, at: Option<u64>, complete: bool) -> Self {
        let raw = row.map(|s| if s["pvp"].is_object() { counters(&s["pvp"]) } else { Value::Null });
        let times = row
            .filter(|s| s["pvp"].is_object())
            .map(|s| Times::read(s, &s["pvp"]))
            .unwrap_or_default();
        Self { raw, at, times, complete }
    }
}

pub(super) fn five(c: &Value) -> bool {
    let n = |a: &str, b: &str| c[a].as_u64().or_else(|| c[b].as_u64());
    let Some(battles) = n("battles", "battles_count") else { return false };
    if battles == 0 {
        return ["wins", "damage_dealt", "frags", "survived_battles", "survived"]
            .iter()
            .all(|k| c.get(*k).is_none_or(|v| v.as_u64() == Some(0)));
    }
    c["wins"].as_u64().is_some_and(|x| x <= battles)
        && n("survived_battles", "survived").is_some_and(|x| x <= battles)
        && c["damage_dealt"].as_u64().is_some_and(|n| n != 4_000_000_001)
        && c["frags"].is_u64()
}

#[derive(Debug, Clone)]
pub struct DeepRefresh(Arc<Value>, DeepHint);

impl DeepRefresh {
    pub(super) fn read(account: &Value, source: &'static str) -> Option<(super::DeepStats, Self)> {
        let d = super::parse_deep(account)?;
        let mut fields = groups(account);
        fields["source"] = source.into();
        let at = now();
        let times = Times::read(account, &account["statistics"]["basic"]);
        let origin = DeepHint::read(&fields, DeepKind::Refresh, Origin::parse(source), at, times);
        fields["received_at"] = at.into();
        Some((d, Self(Arc::new(fields), origin)))
    }
}

pub(super) fn positive_id(s: &str) -> Option<u64> {
    (s.len() <= 20 && !s.starts_with('0') && s.bytes().all(|c| c.is_ascii_digit()))
        .then(|| s.parse().ok())
        .flatten()
}

pub(super) fn now() -> Option<u64> {
    Some(crate::feedback::unix_now()).filter(|t| *t > 0)
}

impl Evidence {
    pub(crate) fn cached(source: &'static str, at: u64, age: Option<u64>) -> Self {
        let received_at = Some(at).filter(|t| *t > 0);
        Self {
            source: Some(source),
            received_at,
            cache_age: age,
            fetched_at: age.and_then(|s| at.checked_sub(s)).filter(|t| *t > 0),
            hint: CacheHint {
                source: Origin::parse(source),
                ..Default::default()
            },
            ..Self::default()
        }
    }

    pub(super) fn carry_xp(&mut self, previous: &Self) {
        let h = previous.hint;
        self.hint.retained_xp = Some(h.retained_xp.unwrap_or(RetainedXp {
            source: h.source,
            fetched_at: h.at,
            times: h.times,
        }));
    }

    pub(super) fn carry_deep(&mut self, previous: &mut Self) {
        self.deep_refresh = previous.deep_refresh.take();
        let h = previous.hint;
        let mut deep = h.deep.unwrap_or(DeepHint {
            kind: DeepKind::Retained,
            source: h.source,
            fetched_at: h.at,
            times: h.times,
            default_mask: None,
            capped_mask: None,
        });
        deep.kind = DeepKind::Retained;
        self.hint.deep = Some(deep);
    }

    pub(super) fn set_refresh(&mut self, refresh: Option<DeepRefresh>) {
        self.hint.deep = refresh.as_ref().map(|r| r.1);
        self.deep_refresh = refresh;
    }

    pub(super) fn account(&mut self, v: &Value, source: &'static str, at: Option<u64>) {
        *self = Self {
            source: Some(source),
            ship_id: self.ship_id,
            fetched_at: at,
            ..Self::default()
        };
        let g = groups(v);
        self.hint = CacheHint {
            source: Origin::parse(source),
            at,
            times: Times::read(v, &v["statistics"]["basic"]),
            pvp: Masks::read(&g["pvp"]),
            solo: Masks::read(&g["solo"]),
            ..Default::default()
        };
        self.hint.deep = Some(DeepHint::read(&g, DeepKind::Account, self.hint.source, at, self.hint.times));
        self.account = Some(Arc::new(g));
    }

    pub(super) fn ships(&mut self, info: ShipEvidence) {
        self.hint.ship_at = info.at;
        self.hint.ship_id = self.ship_id;
        self.hint.ship_times = info.times;
        self.hint.ship = info.raw.as_ref().and_then(Masks::read);
        self.hint.ship_zero = info.raw.as_ref().is_some_and(|r| r["battles"] == 0);
        self.hint.ship_invalid = info.raw.as_ref().is_some_and(Value::is_null);
        self.hint.complete = Some(info.complete);
        self.ship = info.raw.map(Into::into);
    }
}

fn groups(v: &Value) -> Value {
    let mut groups = json!({});
    if super::parse::is_hidden(v) {
        return groups;
    }
    let stats = &v["statistics"];
    for (field, name) in [
        ("pvp", "pvp"),
        ("pvp_solo", "solo"),
        ("pvp_div2", "div2"),
        ("pvp_div3", "div3"),
        ("rank_solo", "rank_solo"),
        ("club", "club"),
        ("pve", "pve"),
        ("rank", "rank"),
    ] {
        // Normalization creates these two rows even when the whole group
        // is absent. Retain that distinction through the local cache.
        if stats[field].is_object() || matches!(name,"pvp"|"solo") {
            groups[name] = counters(&stats[field]);
        }
    }
    groups
}

// Field order is the bit order of both masks. Never promote a missing counter to zero.
// 4_000_000_001 is a suspected saturation value, not proof of the uncapped count.
pub(super) fn counters(v: &Value) -> Value {
    let one = |k: &str| v[k].as_u64();
    let weapon = |key: &str, field: &str, alias: &str| v[key][field].as_u64().or_else(|| one(alias));
    let mut out = json!({});
    let (mut missing, mut capped) = (0_u32, 0_u32);
    for (i, (key, n)) in [
        ("battles", one("battles").or_else(|| one("battles_count"))),
        ("wins", one("wins")),
        ("damage", one("damage_dealt")),
        ("frags", one("frags")),
        ("survived", one("survived_battles").or_else(|| one("survived"))),
        ("xp", one("xp").or_else(|| one("premium_exp"))),
        ("base_xp", one("original_exp")),
        ("scouting", one("damage_scouting").or_else(|| one("scouting_damage"))),
        ("art_agro", one("art_agro")),
        ("torpedo_agro", one("torpedo_agro").or_else(|| one("tpd_agro"))),
        ("capture", one("capture_points")),
        ("dropped", one("dropped_capture_points")),
        ("main_hits", weapon("main_battery", "hits", "hits_by_main").or_else(|| one("main_hits"))),
        (
            "main_shots",
            weapon("main_battery", "shots", "shots_by_main").or_else(|| one("main_shots")),
        ),
        ("secondary_hits", weapon("second_battery", "hits", "hits_by_atba")),
        ("secondary_shots", weapon("second_battery", "shots", "shots_by_atba")),
        ("torpedo_hits", weapon("torpedoes", "hits", "hits_by_tpd")),
        ("torpedo_shots", weapon("torpedoes", "shots", "shots_by_tpd")),
        ("spotted", one("spotted").or_else(|| one("ships_spotted"))),
        ("planes_killed", one("planes_killed")),
    ]
    .into_iter()
    .enumerate()
    {
        if let Some(n) = n {
            out[key] = n.into();
            if n == 4_000_000_001 {
                capped |= 1 << i;
            }
        } else {
            missing |= 1 << i;
        }
    }
    out["missing_mask"] = missing.into();
    out["capped_mask"] = capped.into();
    // parse_combat defaults all five counters on an impossible number of wins or survivors.
    let battles = out["battles"].as_u64().unwrap_or_default();
    let rejected = ["wins", "survived"].iter().any(|k| out[k].as_u64().is_some_and(|n| n > battles));
    out["default_mask"] = if rejected { 31 } else { missing & 31 }.into();
    // Outside the original bit numbering, missing keys still mean unknown.
    for field in ["control_captured_points", "control_dropped_points", "draws", "losses", "survived_wins"] {
        if let Some(n) = one(field) {
            out[field] = n.into();
        }
    }
    for field in ["updated_at", "last_battle_time"] {
        if let Some(n) = one(field).filter(|&n| epoch(n)) {
            out[field] = n.into();
        }
    }
    out
}

// These are sums of the same normalized five counters used by the radar. A cache
// cannot tell us which original fields were missing. Group unknown ships separately.
fn ship_groups(p: &RawPlayer, catalog: &Catalog, value: &mut Value) -> Option<()> {
    if p.ships.len() > 2048 {
        return None;
    }
    let hint = p.evidence.hint;
    let verified = hint.complete == Some(true) && hint.pvp.is_some_and(|Masks(m, c, invalid)| !invalid && (m | c) & 31 == 0) && p.overall.battles > 0;
    let mut groups = BTreeMap::new();
    let mut nations = BTreeMap::new();
    let mut experience = BTreeMap::new();
    let mut total = [0_u64; 5];
    for (id, c) in &p.ships {
        positive_id(id)?;
        let (kind, tier, nation) = catalog
            .group_key(id)
            .filter(|(k, t, _)| matches!(*k, "AirCarrier" | "Battleship" | "Cruiser" | "Destroyer" | "Submarine") && (1..=12).contains(t))
            .unwrap_or(("Unknown", 0, "unknown"));
        let row = groups.entry((kind, tier)).or_insert([0_u64; 5]);
        let counts = [c.battles, c.wins, c.damage, c.frags, c.survived];
        for (i, n) in counts.into_iter().enumerate() {
            total[i] = total[i].checked_add(n)?;
            row[i] += n; // a subset of the checked total
        }
        if verified {
            let nation = match nation {
                "usa" | "japan" | "germany" | "uk" | "ussr" | "france" | "italy" | "pan_asia" | "europe" | "pan_america" | "netherlands"
                | "commonwealth" | "spain" | "events" | "united_kingdom" => nation,
                _ => "unknown",
            };
            let band = match c.battles {
                0 | 1 => 0,
                2..=9 => 1,
                10..=29 => 2,
                30..=99 => 3,
                _ => 4,
            };
            for row in [nations.entry(nation).or_insert([0_u64; 6]), experience.entry(band).or_insert([0_u64; 6])] {
                row[0] += 1;
                for (i, n) in counts.into_iter().enumerate() {
                    row[i + 1] += n;
                }
            }
        }
    }
    value["class_tier_counts"] = Value::Array(groups.into_iter().map(|((kind, tier), counts)| json!([kind, tier, counts])).collect());
    let c = &p.overall;
    let matched = total == [c.battles, c.wins, c.damage, c.frags, c.survived];
    value["ship_coverage"] = if !matched {
        "mismatch"
    } else if !verified {
        "unverified"
    } else {
        "matched"
    }
    .into();
    if verified && matched {
        value["nation_counts"] = json!(nations);
        value["experience_counts"] = Value::Array(
            experience
                .into_iter()
                .map(|(band, [n, b, w, d, f, s])| json!([band, n, b, w, d, f, s]))
                .collect(),
        );
    }
    Some(())
}

impl RawPlayer {
    pub(crate) fn cache_hint(&self) -> Option<CacheHint> {
        let mut h = self.evidence.hint;
        if self.status != Status::Ready {
            return None;
        }
        if self.deep.is_none() {
            h.deep = None;
        }
        (h.source.is_some() || h.deep.is_some() || h.retained_xp.is_some()).then_some(h)
    }

    /// For the research section only. Current applied row, never a reconstruction
    /// of the original API response from a cached default or a displayed rate.
    pub fn research(&self, ship_id: &str, catalog: &Catalog) -> Value {
        let e = &self.evidence;
        let mut value = json!({
            "source": e.source, "received_at": e.received_at, "fetched_at": e.fetched_at,
            "cache_age": e.cache_age, "status": self.status,
            "waiting": self.waits("stats") || self.waits("urgent"), "waiting_extras": self.waits("extras"),
        });
        if self.error.is_some() {
            value["failure"] = self.failure_reason().into();
        }
        if self.status != Status::Ready {
            return value;
        }
        let ship_id = positive_id(ship_id);
        let hint = e.hint;
        if let Some(source) = hint.source {
            value["origin_source"] = json!(source);
        }
        if let Some(at) = hint.at {
            value["original_fetched_at"] = at.into();
        }
        if let Some(at) = hint.ship_at {
            value["ship_fetched_at"] = at.into();
        }
        if let Some(t) = hint.times.0 {
            value["account_updated_at"] = t.into();
        }
        if let Some(t) = hint.times.1 {
            value["last_battle_time"] = t.into();
        }
        let same_ship = ship_id.is_some() && ship_id == hint.ship_id;
        if same_ship {
            if let Some(t) = hint.ship_times.0 {
                value["ship_stats_updated_at"] = t.into();
            }
            if let Some(t) = hint.ship_times.1 {
                value["ship_last_battle_time"] = t.into();
            }
        }
        if let Some(groups) = e.account.as_deref().and_then(Value::as_object) {
            for (name, group) in groups {
                value[name] = group.clone();
            }
        } else {
            value["pvp"] = normalized(&self.overall, hint.pvp);
            value["solo"] = normalized(&self.solo, hint.solo);
        }
        let mut ship_status = "unknown";
        if let Some(id) = ship_id {
            let masks = hint.ship.filter(|_| same_ship);
            // All five defaulted despite some being present: parse_combat rejected the row.
            let invalid = same_ship && hint.ship_invalid || masks.is_some_and(|m| m.2 && m.0 & 31 != 31);
            if let Some(raw) = e.ship.as_deref().filter(|_| e.ship_id == Some(id)) {
                value["ship"] = raw.clone();
                ship_status = match raw["battles"].as_u64() {
                    _ if invalid || raw.is_null() => "invalid",
                    None => "unknown",
                    Some(0) => "zero",
                    Some(_) => "recorded",
                };
            } else if invalid || same_ship && hint.ship_zero || masks.is_some_and(|m| m.0 & 1 != 0) {
                if let Some(m) = masks {
                    value["ship"] = json!({"missing_mask":m.0,"capped_mask":m.1,"default_mask":m.default_mask()});
                }
                if invalid {
                    ship_status = "invalid";
                } else if hint.ship_zero {
                    value["ship"]["battles"] = 0.into();
                    ship_status = "zero";
                }
            } else if let Some(c) = self.ships.get(&id.to_string()) {
                value["ship"] = normalized(c, masks);
                ship_status = "normalized";
            } else {
                ship_status = "no_record";
            }
        }
        value["ship_status"] = ship_status.into();
        if ship_status == "invalid" || ship_groups(self, catalog, &mut value).is_none() {
            value["ship_coverage"] = "invalid".into();
        }
        value["base_xp_applied"] = json!(self.base_xp);
        if let Some(x) = hint.retained_xp.filter(|_| self.base_xp.is_some()) {
            value["base_xp_retained"] =
                json!({"source":x.source,"fetched_at":x.fetched_at,"account_updated_at":x.times.0,"last_battle_time":x.times.1});
        }
        if let Some(d) = &self.deep {
            value["deep_applied"] = json!(d);
            if let Some(h) = hint.deep {
                value["deep_origin"] = json!({"kind":h.kind,"source":h.source,"fetched_at":h.fetched_at,
                    "account_updated_at":h.times.0,"last_battle_time":h.times.1,"default_mask":h.default_mask,"capped_mask":h.capped_mask});
            }
            value["art_agro_cap"] = (d.art_agro == 4_000_000_001).into();
            if let Some(refresh) = &e.deep_refresh {
                value["deep_refresh"] = refresh.0.as_ref().clone();
            }
        }
        if let Some(c) = &self.clan {
            value["clan_id"] = json!(c.clan_id);
        }
        if let Some(r) = &self.recent {
            value["recent"] = json!(r);
        }
        value
    }
}

fn normalized(c: &Combat, masks: Option<Masks>) -> Value {
    json!({"battles":c.battles, "wins":c.wins, "damage":c.damage, "frags":c.frags, "survived":c.survived,
        "default_mask":masks.map(Masks::default_mask),
        "missing_mask":masks.map(|m|m.0), "capped_mask":masks.map_or(u32::from(c.damage == 4_000_000_001) << 2,|m|m.1)})
}
