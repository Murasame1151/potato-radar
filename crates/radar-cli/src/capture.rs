//! One perspective. Never reconstruct a prediction from the latest (rewritten) battle view.
use radar_core::{arena::Arena, expected::ExpectedMap, fetch::RawPlayer, game::Region, plan_a::Mode, ships::Catalog};
use serde_json::{json, Value};

const INPUT_BYTES: usize = 512 << 10;
const REVISIONS: usize = 64;

#[derive(Default)]
pub(crate) struct Capture {
    pub data: Value,
    previous: Vec<Value>,
    stats: Vec<Value>,
    bytes: usize,
    seat_names: Vec<Vec<String>>,
}

fn changes(previous: &[Value], next: &[Value]) -> Vec<Value> {
    next.iter()
        .enumerate()
        .filter(|(i, v)| previous.get(*i) != Some(*v))
        .map(|(i, v)| json!([i, v]))
        .collect()
}

// Rebuilding a view can change the last bits of the same ship and score averages.
// Preserve the exact numbers without copying an otherwise identical seat.
fn compact_seats(row: &mut Value, previous: &[Value]) {
    let mut patches = Vec::new();
    let Some(seats) = row["seats"].as_array_mut() else { return };
    seats.retain(|change| {
        let Some(i) = change[0].as_u64().and_then(|i| usize::try_from(i).ok()) else {
            return true;
        };
        let Some((old, new)) = previous.get(i).and_then(Value::as_object).zip(change[1].as_object()) else {
            return true;
        };
        if old.len() != new.len() {
            return true;
        }
        let mut patch = serde_json::Map::new();
        for (key, value) in new {
            let Some(before) = old.get(key) else { return true };
            if value == before {
                continue;
            }
            let near =
                |a: &Value, b: &Value| a == b || a.is_f64() && b.is_f64() && a.as_f64().zip(b.as_f64()).is_some_and(|(a, b)| (a - b).abs() < 1e-10);
            let tiny = match key.as_str() {
                "score" => near(before, value),
                "ship_stats" => before
                    .as_array()
                    .zip(value.as_array())
                    .is_some_and(|(a, b)| a.len() == 4 && b.len() == 4 && a[0] == b[0] && a.iter().zip(b).all(|(a, b)| near(a, b))),
                _ => false,
            };
            if !tiny {
                return true;
            }
            patch.insert(key.clone(), value.clone());
        }
        // 64 seats × 64 revisions × 2 KiB fits the reader's 8 MiB expansion limit.
        // Keep larger rows on the regular byte-budgeted path.
        if change[1].to_string().len() > 2048 {
            return true;
        }
        patches.push(json!([i, patch]));
        false
    });
    if !patches.is_empty() {
        row["seat_floats"] = Value::Array(patches);
    }
}

fn version() -> Option<&'static str> {
    option_env!("RADAR_VERSION").or_else(|| {
        include_str!("../../radar-app/Cargo.toml")
            .lines()
            .find_map(|l| l.strip_prefix("version = \"")?.strip_suffix('"'))
    })
}

pub(crate) fn history(players: &[RawPlayer], arena: &Arena, catalog: &Catalog) -> Vec<Value> {
    players
        .iter()
        .zip(&arena.vehicles)
        .take(64)
        .map(|(p, v)| {
            let mut row = p.research(&v.ship_id, catalog);
            row["account_id"] = json!(p
                .account_id
                .as_deref()
                .filter(|s| s.len() <= 19 && s.bytes().all(|b| b.is_ascii_digit()) && s.parse::<i64>().is_ok_and(|n| n > 0)));
            row["ship_id"] = json!(v.ship_id);
            row["relation"] = json!(v.relation);
            row
        })
        .collect()
}

impl Capture {
    pub fn new(arena: &Arena, region: Region, source: &str, mode: Option<Mode>, personal: bool, catalog: &Catalog, expected: &ExpectedMap) -> Self {
        let mut c = Self::default();
        if arena.vehicles.len() > 64 {
            return c;
        }
        let variant = mode.map(Mode::arg);
        let (ship_table, expect) = catalog.table_versions(expected);
        c.data = json!({
            "battle_meta":{"schema_version":1,"service":if arena.lesta(){"lesta"}else{"wg"},"region":region.code(),
                "source_kind":source,"local_date_time":arena.date_time.as_deref().filter(|s| s.len()<=32 && radar_core::history::parse_battle_time(s).is_some()),
                "utc_offset":null,"game_version_xml":arena.client_version_from_xml.as_deref().filter(|s|s.len()<=64 && s.bytes().all(|b| b.is_ascii_digit() || b", .".contains(&b))),
                "match_group":arena.match_group,"map_name":arena.map_name.as_deref().filter(|s|s.len()<=96 && s.bytes().all(|b|b.is_ascii_alphanumeric() || b"/_-".contains(&b))),
                "team_size_config":arena.players_per_team,"radar_version":version(),"rating_version":version(),
                "model_version":radar_model_sys::LIB_ID,"ship_table_version":ship_table,"expected_version":expect,
                "static_refs":catalog.static_refs()},
            "quality":{"variant":variant,"witness_status":"unknown","capture_end":"not_finalized","truncated":true,"has_result":false},
            "personal_enabled":personal,"inputs":[]});
        c
    }

    /// The opening snapshot is immutable. A late ship lookup only affects subsequent frames.
    pub fn table_change(&mut self, catalog: &Catalog, expected: &ExpectedMap, sec: Option<i64>, before: usize) {
        let (ships, values) = catalog.table_versions(expected);
        let (meta, refs) = (&mut self.data["battle_meta"], catalog.static_refs());
        let prior = meta["static_changes"].as_array().and_then(|a| a.last()).unwrap_or(meta);
        if prior["static_refs"] == refs && prior["ship_table_version"] == ships && prior["expected_version"] == json!(values) {
            return;
        }
        if meta["static_changes"].is_null() {
            meta["static_changes"] = json!([]);
        }
        if let Some(rows) = meta["static_changes"].as_array_mut().filter(|a| a.len() < 16) {
            rows.push(json!({"before_frame":before,"applied_sec":sec,"ship_table_version":ships,
                "expected_version":values,"static_refs":refs}));
        } else {
            self.data["quality"]["static_changes_truncated"] = true.into();
        }
    }

    pub fn snapshot(&mut self, seats: &str, stats: Vec<Value>, margin: Option<f64>, sec: Option<i64>, before: usize, branch: &str) {
        if self.data.is_null() {
            return;
        }
        if let Some(plan) = (seats.len() <= 256 << 10).then(|| serde_json::from_str(seats).ok()).flatten() {
            self.record(plan, stats, margin, sec, before, branch);
        } else {
            self.input_gap("seat_bytes", sec, before, branch);
        }
    }

    fn input_gap(&mut self, reason: &str, sec: Option<i64>, before: usize, branch: &str) {
        let q = &mut self.data["quality"];
        q["inputs_truncated"] = true.into();
        if q["input_gap"].is_null() {
            q["input_gap"] = json!({"reason":reason,"applied_sec":sec,"before_frame":before,"branch":branch});
        }
        q["inputs_dropped"] = q["inputs_dropped"].as_u64().unwrap_or_default().saturating_add(1).into();
        if branch != "stats_only" && q["prediction_gap"].is_null() {
            q["prediction_gap"] = json!({"reason":reason,"applied_sec":sec,"before_frame":before});
        }
    }

    fn record(&mut self, mut plan: Value, mut stats: Vec<Value>, margin: Option<f64>, sec: Option<i64>, before: usize, branch: &str) {
        let Some(Value::Array(mut players)) = plan.get_mut("players").map(Value::take) else {
            return self.input_gap("invalid_plan", sec, before, branch);
        };
        let revision = self.data["inputs"].as_array().map_or(0, Vec::len);
        if players.len() > 64 || stats.len() > 64 {
            return self.input_gap("seat_limit", sec, before, branch);
        }
        if revision >= REVISIONS {
            return self.input_gap("revisions", sec, before, branch);
        }
        // Extras never change the prediction. Reserve four slots and 64 KiB for later rescoring.
        if branch == "stats_only" && revision >= REVISIONS - 4 {
            return self.input_gap("reserve_revisions", sec, before, branch);
        }
        // Existing seats.session is immutable for the battle. No second copy of names or other accounts.
        let names: Vec<String> = players
            .iter()
            .map(|p| p.get("name").and_then(Value::as_str).unwrap_or("").to_string())
            .collect();
        for p in &mut players {
            if let Some(o) = p.as_object_mut() {
                o.remove("name");
                if let Some(clan) = o.get_mut("clan").and_then(Value::as_object_mut) {
                    clan.remove("tag");
                    clan.remove("role");
                }
            }
        }
        let mut row = json!({"input_revision":revision,"applied_sec":sec,"prediction_sec":sec.filter(|_|branch!="stats_only"),"before_frame":before,
             "margin":margin,"model_variant":branch,"seats":changes(&self.previous,&players),"stats":changes(&self.stats,&stats)});
        compact_seats(&mut row, &self.previous);
        if self.data["battle_meta"]["source_kind"] == "live" {
            row["applied_utc_ms"] = json!(std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .ok()
                .map(|t| t.as_millis() as u64));
        }
        let room = INPUT_BYTES.saturating_sub(self.bytes + if revision == 0 { 2 } else { 1 });
        let mut size = row.to_string().len();
        if branch == "stats_only" && size + (64 << 10) > room {
            return self.input_gap("reserve_bytes", sec, before, branch);
        }
        if size > room {
            for p in stats.iter_mut().filter_map(Value::as_object_mut) {
                for key in ["class_tier_counts", "nation_counts", "experience_counts"] {
                    p.remove(key);
                }
            }
            row["stats_reduced"] = true.into();
            row["stats"] = json!(changes(&self.stats, &stats));
            size = row.to_string().len();
            if size > room {
                row["stats"] = json!([]);
                row["stats_missing"] = true.into();
                size = row.to_string().len();
                if size > room {
                    return self.input_gap("input_bytes", sec, before, branch);
                }
                // Do not let a missing row become the baseline for the next delta.
                stats.clear();
            }
            self.data["quality"]["inputs_truncated"] = true.into();
        }
        self.bytes = INPUT_BYTES - room + size;
        self.previous = players;
        self.stats = stats;
        if self.data["inputs"].is_null() {
            self.data["inputs"] = json!([]);
        }
        if let Some(rows) = self.data["inputs"].as_array_mut() {
            rows.push(row);
            self.seat_names.push(names);
        }
    }

    /// Non-consuming cursor export of `(input_revision_row, seat_names)` with `before_frame <= frame_idx`.
    pub fn inputs_with_names_until(&self, cursor: &mut usize, frame_idx: usize) -> Vec<(Value, Vec<String>)> {
        let Some(rows) = self.data.get("inputs").and_then(Value::as_array) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        while let Some(row) = rows.get(*cursor) {
            let Some(before) = row.get("before_frame").and_then(Value::as_u64) else {
                break;
            };
            if before > frame_idx as u64 {
                break;
            }
            let names = self.seat_names.get(*cursor).cloned().unwrap_or_default();
            out.push((row.clone(), names));
            *cursor += 1;
        }
        out
    }

    pub fn has_prediction_gap(&self) -> bool {
        self.data
            .get("quality")
            .and_then(|q| q.get("prediction_gap"))
            .is_some_and(|v| !v.is_null())
    }

    #[cfg(test)]
    pub fn inputs_until(&self, cursor: &mut usize, frame_idx: usize) -> Vec<Value> {
        self.inputs_with_names_until(cursor, frame_idx)
            .into_iter()
            .map(|(v, _)| v)
            .collect()
    }

    #[allow(dead_code)]
    pub fn input_gaps(&self) -> u64 {
        self.data
            .get("quality")
            .and_then(|q| q.get("inputs_dropped"))
            .and_then(Value::as_u64)
            .unwrap_or(0)
    }

    pub fn finish(&mut self, feed: &mut crate::feed::LiveFeed, catalog: &Catalog, interrupted: bool) {
        let Some(trace) = feed.take_trace(interrupted) else { return };
        self.finish_trace(trace, catalog);
    }

    pub(crate) fn finish_trace(&mut self, mut trace: Value, catalog: &Catalog) {
        if self.data.is_null() {
            return;
        }
        let mut roster = trace["roster"].take();
        let mut sizes = [0; 2];
        if let Some(rows) = roster.as_array_mut() {
            for row in rows {
                if let Some(team) = row["team_id"].as_u64().filter(|n| *n < 2) {
                    sizes[team as usize] += 1;
                }
                if let Some(ship) = row["ship_id"]
                    .as_i64()
                    .map(|id| catalog.get(&id.to_string()))
                    .filter(|s| s.tier > 0 && s.kind.len() <= 24)
                {
                    row["tier"] = ship.tier.into();
                    row["kind"] = ship.kind.into();
                }
            }
        }
        self.data["roster"] = roster;
        self.data["battle_meta"]["team_size_actual"] = json!(sizes);
        if let Some(rules) = trace["rules"].as_object_mut() {
            self.data["battle_meta"].as_object_mut().unwrap().extend(std::mem::take(rules));
        }
        if let Some(q) = trace["quality"].as_object_mut() {
            self.data["quality"].as_object_mut().unwrap().extend(std::mem::take(q));
        }
        self.data["results"] = trace["results"].take();
        self.data["model_events"] = trace["model_events"].take();
        if let Some(text) = radar_core::research::encode_trace(trace, &mut self.data["quality"]) {
            self.data["time_deltas"] = true.into();
            self.data["observations"] = text.into();
        } else {
            self.data["quality"]["truncated"] = true.into();
            self.data["quality"]["observations_missing"] = "encoding_or_capacity".into();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use radar_core::log_pack;
    #[test]
    fn a_large_unchanged_seat_cannot_exhaust_the_reader_after_float_expansion() {
        let mut c = Capture {
            data: json!({"battle_meta":{"schema_version":1},"quality":{}}),
            ..Default::default()
        };
        let large = "x".repeat(150 << 10);
        for i in 0..61 {
            c.record(
                json!({"players":[{"score":10.0+i as f64*1e-12,"extra":large}]}),
                vec![],
                None,
                None,
                i,
                "full",
            );
        }
        assert!(radar_core::research::read(json!({"research":c.data}).to_string().as_bytes()).is_some());
        assert_eq!(c.data["quality"]["inputs_truncated"], true);
    }

    #[test]
    fn tiny_float_changes_round_trip_without_repeating_the_seat() {
        let mut c = Capture {
            data: json!({"battle_meta":{"schema_version":1},"quality":{}}),
            ..Default::default()
        };
        let seat = |score: f64, n: u64| json!({"score":score,"ship_stats":[n,score/1000.,null,0.5],"deep":{"unchanged":5}});
        let later = seat(999.000000000001, 42);
        for (i, p) in [seat(999., 42), later.clone(), seat(999., 43)].into_iter().enumerate() {
            c.record(json!({"players":[p]}), vec![], None, None, i, "full");
        }
        assert!(c.data["inputs"][1]["seats"].as_array().unwrap().is_empty());
        assert_eq!(c.data["inputs"][2]["seats"][0][1]["ship_stats"][0], 43);
        let head = json!({"research":c.data}).to_string();
        let r = radar_core::research::read(head.as_bytes()).unwrap();
        assert_eq!(r["inputs"][1]["seats"][0][1], later);
    }
    #[test]
    fn a_late_table_never_replaces_the_opening_references() {
        let c = Catalog::load_for(None, false);
        let e = ExpectedMap::new();
        let mut trace = Capture {
            data: json!({"battle_meta":{"ship_table_version":"earlier"}}),
            ..Default::default()
        };
        trace.table_change(&c, &e, Some(30), 11);
        trace.table_change(&c, &e, Some(31), 12);
        let meta = &trace.data["battle_meta"];
        assert_eq!(meta["ship_table_version"], "earlier");
        assert_eq!(meta["static_changes"].as_array().unwrap().len(), 1);
        assert_eq!(meta["static_changes"][0]["before_frame"], 11);
        assert_eq!(meta["static_changes"][0]["static_refs"], c.static_refs());
    }
    #[test]
    fn stats_only_updates_cannot_consume_the_last_prediction_slots() {
        let mut c = Capture::default();
        let plan = json!({"players":[{"status":1}]});
        c.record(plan.clone(), vec![json!({"battles":50})], Some(0.41), None, 0, "legacy");
        for n in 1..70 {
            c.record(plan.clone(), vec![json!({"last_battle_time":n})], None, Some(n), n as usize, "stats_only");
        }
        c.record(
            json!({"players":[{"status":0}]}),
            vec![json!({"battles":51})],
            Some(0.63),
            Some(100),
            110,
            "full",
        );
        let inputs = c.data["inputs"].as_array().unwrap();
        assert_eq!(inputs[0]["margin"], 0.41);
        assert_eq!(inputs.last().unwrap()["margin"], 0.63);
        assert_eq!(inputs.last().unwrap()["stats"][0][1]["battles"], 51);
        assert_eq!(c.data["quality"]["input_gap"]["before_frame"], 60);
        assert_eq!(c.data["quality"]["input_gap"]["reason"], "reserve_revisions");
        assert_eq!(c.data["quality"]["inputs_truncated"], true);
        assert!(inputs.len() <= 64);
    }

    #[test]
    fn expensive_aggregates_yield_to_the_model_inputs() {
        let mut c = Capture::default();
        let stats = vec![json!({"ship":{"battles":0},"class_tier_counts":"x".repeat(512<<10)})];
        c.record(json!({"players":[{"status":0}]}), stats, Some(0.43), None, 0, "full");
        assert_eq!(c.data["inputs"][0]["stats"][0][1]["ship"]["battles"], 0);
        assert_eq!(c.data["inputs"][0]["stats"][0][1]["class_tier_counts"], Value::Null);
        assert_eq!(c.data["inputs"][0]["stats_reduced"], true);
        assert!(c.data["inputs"].to_string().len() <= 512 << 10);
    }
    #[test]
    fn revisions_survive_a_rewritten_head_and_do_not_change_the_trail() {
        let mut c = Capture::default();
        c.record(
            json!({"players":[{"status":4}],"session":[]}),
            vec![json!({"waiting":true})],
            None,
            None,
            0,
            "legacy",
        );
        c.record(
            json!({"players":[{"status":0}],"session":[]}),
            vec![json!({"waiting":false})],
            Some(0.6),
            Some(0),
            2,
            "full",
        );
        let rows = &c.data["inputs"];
        assert_eq!(rows[0]["seats"][0][1]["status"], 4);
        assert_eq!(rows[0]["applied_sec"], Value::Null);
        assert_eq!(rows[1]["applied_sec"], 0);
        assert_eq!(rows[1]["before_frame"], 2);
        assert_eq!(rows[1]["margin"], 0.6);
        assert_eq!(rows[1]["stats"][0][1]["waiting"], false);
        c.record(
            json!({"players":[{"status":0}]}),
            vec![json!({"recent":{"days":3}})],
            None,
            Some(42),
            7,
            "stats_only",
        );
        let update = &c.data["inputs"][2];
        assert_eq!(update["applied_sec"], 42);
        assert!(update["prediction_sec"].is_null());
        assert_eq!(update["seats"], json!([]));
        let old = "{}\n{\"live\":{\"p\":0.5},\"stake\":\"ab\"}\n{\"stake\":\"bc\"}\n";
        let new = old.replacen("{}", &format!("{{\"research\":{}}}", c.data), 1);
        let round = |s: &str| log_pack::unpack(&log_pack::pack(s.as_bytes()).unwrap()).unwrap();
        let (old, new) = (round(old), round(&new));
        assert!(radar_core::research::read(&old).is_none());
        let trail = radar_core::seal::trail;
        assert_eq!(
            trail(&old).unwrap().frames[0].frame.line_digest,
            trail(&new).unwrap().frames[0].frame.line_digest
        );
        assert_eq!(trail(&old).unwrap().closing, trail(&new).unwrap().closing);
    }
}
