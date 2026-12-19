//! Research labels only. Match version *and* width; unlike the UI, never guess from width alone.
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy)]
struct Layout {
    width: usize,
    xp: usize,
    hits: usize,
    // CLIENT_VEH_INTERACTION_DETAILS width and CLIENT_PUBLIC_RESULTS received_damage_main_ap.
    detail: Option<(usize, usize)>,
}

fn version(text: &Value) -> Option<(u16, u16)> {
    let raw = text.as_str()?;
    if raw.len() > 40 || !raw.bytes().all(|x| x.is_ascii_digit() || x == b',') {
        return None;
    }
    let mut parts = raw.split(',');
    let v = (parts.next()?.parse().ok()?, parts.next()?.parse().ok()?);
    parts.next()?.parse::<u16>().ok()?;
    parts.next()?.parse::<u32>().ok()?;
    parts.next().is_none().then_some(v)
}

fn layout(v: (u16, u16)) -> Option<Layout> {
    let (width, xp, hits, detail) = match v {
        (14, 2) => (484, 388, 62, Some((224, 188))),
        (14, 3..=5) => (485, 388, 62, Some((225, 188))),
        (15, 7 | 9) => (538, 403, 66, Some((234, 199))),
        (15, 10 | 11) => (550, 415, 68, Some((238, 206))),
        (26, 12) => (124, 31, 206, None),
        _ => return None,
    };
    Some(Layout { width, xp, hits, detail })
}

pub(super) fn known_version(arena: &Value) -> bool {
    version(&arena["clientVersionFromExe"]).is_some_and(|v| version(&arena["clientVersionFromXml"]) == Some(v) && layout(v).is_some())
}

fn count(v: &Value) -> Option<u64> {
    v.as_u64().filter(|&n| n <= u32::MAX as u64)
}

fn measure(v: &Value) -> Option<f64> {
    v.as_f64().filter(|n| (0.0..=u32::MAX as f64).contains(n))
}

fn counts(row: &[Value]) -> Option<Vec<u64>> {
    row.iter().map(count).collect()
}

fn seat(seats: &HashMap<i64, i64>, id: i64) -> Option<i64> {
    seats.get(&id).copied().filter(|&x| x > 0 && x <= u32::MAX as i64)
}

fn account(key: &str) -> Option<i64> {
    if key.len() > 20 {
        return None;
    }
    let id = key.parse::<i64>().ok()?;
    (id != 0 && id.to_string() == key).then_some(id)
}

// Inputs are exact-width rows. At most 64 seats, 1024 pairs and 238 u32 counters per
// pair, so even the sum across the entire matrix fits u64. No free-form values escape.
pub(super) fn extract(arena: &Value, results: &Value, seats: &HashMap<i64, i64>) -> Option<Value> {
    let v = version(&arena["clientVersionFromExe"])?;
    let l = layout(v)?;
    let lesta = v.0 == 26;
    let known_lesta = lesta && arena["clientVersionFromExe"] == "26,12,0,8873943" && arena["clientVersionFromXml"] == arena["clientVersionFromExe"];
    if version(&arena["clientVersionFromXml"])? != v {
        return None;
    }
    let common = results["commonList"].as_array()?;
    let rows = results["playersPublicInfo"].as_object()?;
    let common_width = if lesta { 21 } else { 18 };
    if common.len() != common_width || !(1..=64).contains(&rows.len()) {
        return None;
    }
    let me = results["accountDBID"].as_i64().filter(|&x| x > 0)?;
    let team = rows.get(&me.to_string())?[6].as_i64()?;
    let winner = common[3].as_i64().filter(|x| (-1..=1).contains(x))?;
    let duration = measure(&common[8]).filter(|t| (1.0..=86400.0).contains(t))?;
    let mut players = Vec::with_capacity(rows.len());
    let mut used = HashSet::new();
    let mut lesta_details = None;
    for (key, row) in rows {
        let id = account(key)?;
        let r = row.as_array()?;
        let sid = seat(seats, id);
        if r.len() != l.width || r[0].as_i64() != Some(id) || sid.is_some_and(|s| !used.insert(s)) {
            return None;
        }
        let (alive, life, kills, killer) = if lesta { (29, 20, 26, 37) } else { (21, 22, 32, l.xp + 5) };
        let by = r[killer].as_i64()?;
        let mut p = json!({
            "seat_id":sid, "account_id":id, "team_id":count(&r[6]).filter(|&t|t<=1)?,
            "ship_id":count(&r[7]).filter(|&n|n!=0)?,
            "alive":r[alive].as_bool()?, "life_sec":measure(&r[life]).filter(|&x|x<=86400.)?,
            "kills":count(&r[kills])?, "killer_account_raw":by, "killer":seat(seats,by),
            "weapon_raw":count(&r[killer+2])?, "raw_exp":measure(&r[l.xp])?, "exp":count(&r[l.xp+1])?,
        });
        if lesta {
            if known_lesta {
                p["hp_max_result"] = json!(count(&r[15]));
            }
            // Only the recorder has a full row. Its public prefix must identify this seat.
            if let Some(full) = results["fullDataList"]
                .as_array()
                .filter(|f| id == me && f.len() == 602 && &f[..124] == r)
            {
                p["damage"] = json!(count(&full[127]));
                p["shots_main"] = json!(counts(&full[163..166]));
                p["hits_main"] = json!(counts(&full[l.hits..l.hits + 3]));
                if known_lesta {
                    p["hp_left_raw_125"] = json!(count(&full[125]));
                    p["spotting"] = json!(count(&full[140]));
                    p["potential"] = json!(full[133..138].iter().map(measure).sum::<Option<f64>>());
                    p["potential_by_column"] = json!(full[133..138].iter().map(measure).collect::<Vec<_>>());
                    lesta_details = Some(recorder_edges(rows, seats, full, me, &mut p));
                }
            }
        } else {
            p["hp_max_result"] = json!(count(&r[15]));
            p["hp_left"] = json!(count(&r[20]));
            if count(&r[20]).zip(count(&r[15])).is_some_and(|(left, max)| left > max) {
                p["hp_above_result_max"] = true.into();
            }
            if count(&r[20]).is_some_and(|left| (left > 0) != r[21].as_bool().unwrap_or_default()) {
                p["hp_alive_conflict"] = true.into();
            }
            p["damage"] = json!(count(&r[l.xp + 23])?);
            p["shots_main"] = json!(counts(&r[35..38]));
            p["hits_main"] = json!(counts(&r[l.hits..l.hits + 3]));
            if let Some((width, start)) = l.detail {
                p["received_damage"] = json!(received(r, start)?);
                p["spotting"] = json!(count(&r[l.xp + 9]));
                if v.0 == 14 {
                    players.push(p);
                    continue;
                }
                for (i, name) in ["cp_capture_points", "cp_dropped_points", "agro_art", "agro_tpd", "agro_air", "agro_dbomb"]
                    .iter()
                    .enumerate()
                {
                    p[*name] = json!(measure(&r[l.xp + 11 + i]));
                }
                p["first_ships_spotted"] = json!(counts(&r[26..28]));
                p["shots_atba"] = json!(counts(&r[38..44]));
                p["shots_tpd"] = json!(count(&r[44]));
                p["shots_air"] = json!([count(&r[45]), count(&r[50]), count(&r[54]), count(&r[58])]);
                p["hits_by_weapon"] = json!(hits(&r[l.hits..l.hits + 35]));
                let fire = if width == 238 { 275 } else { 263 };
                p["fires"] = json!(count(&r[fire]));
                p["floods"] = json!(count(&r[fire + 1]));
                p["planes_killed"] = json!(counts(&r[fire + 17..fire + 19]));
            }
        }
        players.push(p);
    }
    let (mut edges, mut checks) = lesta_details.unwrap_or_default();
    if let Some((width, _)) = l.detail {
        match interactions(rows, &players, seats, l.xp + 2, width) {
            Some((e, c)) => {
                edges = e;
                checks = c;
            }
            None => checks = json!("invalid"),
        }
    }
    let service = if lesta { "lesta" } else { "wg" };
    Some(json!({
        "schema_layout":format!("{service}-{}.{}-{}",v.0,v.1,l.width),
        "results":{
            "result_source":"commonList","winner_team":winner,
            "result":if winner==-1 {"draw"} else if winner==team {"win"} else {"loss"},
            "win_type_raw":count(&common[4])?, "duration_sec":duration,
            "start_utc":common[2].as_u64().filter(|&x|x>0 && x<253402300800),
            "weather_preset_raw":(v.0==15).then(||count(&common[15])),
            "players":players
        },
        "interactions":edges, "interaction_check":checks
    }))
}

// received_damage_main_ap through received_damage_missile. Omit the aviation
// breakdown and dbomb_airsupport (also counted in dbomb).
fn received(r: &[Value], start: usize) -> Option<u64> {
    if start == 188 {
        let d = counts(&r[188..223])?;
        return Some(d[..7].iter().sum::<u64>() + d[10] + d[14..27].iter().sum::<u64>() + d[30] + d[34]);
    }
    let delta = if start == 206 { 3 } else { 0 };
    let d = counts(&r[start..start + 40 + delta])?;
    Some(d[0..7].iter().sum::<u64>() + d[10] + d[14..30 + delta].iter().sum::<u64>() + d[33 + delta] + d[38 + delta] + d[39 + delta])
}

// main AP/CS/HE, secondary AP/CS/HE (auto then manual), tpd, bomb, tbomb,
// ram, fire, flood, dbomb, rocket, skip, adbomb, sea mine, missile, phaser.
// The public table orders ram/fire oppositely to the interaction details.
fn hits(r: &[Value]) -> Option<Vec<u64>> {
    [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 14, 18, 19, 20, 21, 22, 26, 31, 32, 33, 34]
        .iter()
        .map(|&i| count(&r[i]))
        .collect()
}

fn interactions(
    rows: &serde_json::Map<String, Value>,
    players: &[Value],
    seats: &HashMap<i64, i64>,
    col: usize,
    width: usize,
) -> Option<(Value, Value)> {
    let mut edges = Vec::new();
    let mut incoming = HashMap::<i64, u64>::new();
    let mut killers = HashMap::<i64, i64>::new();
    let (mut attacker, mut victim, mut kills) = (true, true, true);
    for (key, row) in rows {
        let source = account(key)?;
        let detail = row[col].as_object()?;
        if detail.len() > rows.len() || edges.len() + detail.len() > 1024 {
            return None;
        }
        let (mut sum, mut frags) = (0, 0);
        for (target_key, value) in detail {
            let target = account(target_key)?;
            let e = value.as_array()?;
            if e.len() != width || !rows.contains_key(target_key) {
                return None;
            }
            let killed = match count(&e[2])? {
                0 => false,
                1 => true,
                _ => return None,
            };
            if killed {
                frags += 1;
                kills &= killers.insert(target, source).is_none();
            }
            let (damage, mut edge) = relation(e)?;
            sum += damage;
            *incoming.entry(target).or_default() += damage;
            edge["source_account"] = json!(source);
            edge["target_account"] = json!(target);
            edge["source_seat"] = json!(seat(seats, source));
            edge["target_seat"] = json!(seat(seats, target));
            edge["spotting"] = json!(count(&e[width - 1])?);
            edge["killed"] = json!(killed);
            if killed && (rows[target_key][col + 3].as_i64() != Some(source) || rows[target_key][21] == true) {
                edge["kill_conflict"] = true.into();
                kills = false;
            }
            edges.push(edge);
        }
        attacker &= sum == count(&row[col + 21])?;
        kills &= frags == count(&row[32])?;
    }
    for p in players {
        let id = p["account_id"].as_i64()?;
        victim &= incoming.get(&id).copied().unwrap_or(0) == p["received_damage"].as_u64()?;
        kills &= killers.get(&id).copied().unwrap_or(0) == p["killer_account_raw"].as_i64()?;
    }
    Some((Value::Array(edges), json!({"attacker":attacker,"victim":victim,"kills":kills})))
}

fn relation(e: &[Value]) -> Option<(u64, Value)> {
    let width = e.len();
    if width == 224 || width == 225 {
        // Column names are unavailable. Retain only numeric, nonzero raw counters.
        let d = counts(&e[42..83])?;
        let total = d[..11].iter().chain(&d[19..26]).chain(&d[33..]).sum::<u64>() + d[15] + d[29];
        let raw: Vec<_> = counts(&e[3..85])?
            .into_iter()
            .enumerate()
            .filter(|&(_, n)| n != 0)
            .map(|(i, n)| (i + 3, n))
            .collect();
        return Some((total, json!({"damage_total":total,"raw_counters":raw})));
    }
    let start = if width == 238 { 49 } else { 48 };
    let d = counts(&e[start..if width == 238 { 95 } else { 92 }])?;
    // bomb/tbomb/rocket/skip include _avia, _alt and _airsupport.
    // tpd_alter is an independent weapon, *not* an _alt subset.
    let secondary = d[3..9].iter().sum::<u64>();
    let torpedo = d[9..12].iter().sum::<u64>();
    let aviation = d[12] + d[17] + d[27] + d[31];
    let other = d[24..27].iter().chain(&d[35..]).sum::<u64>();
    let total = d[..3].iter().sum::<u64>() + secondary + torpedo + aviation + d[21] + d[22] + d[23] + other;

    let mut hit = hits(&e[3..38])?;
    hit.swap(12, 13);
    Some((
        total,
        json!({
            "damage_total":total,"damage_main_by_shell":&d[..3],
            "secondary":secondary,"torpedo":torpedo,"aviation":aviation,
            "fire":d[21],"ram":d[22],"flood":d[23],"other":other,
            "fires":count(&e[width-142])?,"floods":count(&e[width-141])?,
            "hits_by_weapon":hit,
            "planes_killed":count(&e[width-23])?
        }),
    ))
}

// Lesta 26.12.0.8873943: two slices of one recorder's results, never a lobby-wide matrix.
// (edge column, outgoing total in fullDataList, incoming total). A missing index
// means this weapon was never nonzero in that direction in the checked corpus.
const DAMAGE_COLS: [(usize, Option<usize>, Option<usize>); 13] = [
    (64, Some(325), Some(377)),
    (65, Some(326), Some(378)),
    (66, Some(327), Some(379)),
    (72, None, Some(398)),
    (73, None, Some(399)),
    (74, Some(335), Some(400)),
    (76, Some(337), Some(385)),
    (79, Some(340), None),
    (80, None, Some(389)),
    (89, Some(350), Some(404)),
    (91, Some(351), Some(405)),
    (99, None, Some(410)),
    (103, Some(363), Some(414)),
];

struct Direction {
    edges: Vec<Value>,
    damage: u64,
    damage_ok: bool,
    kills_ok: bool,
}

fn recorder_direction(
    rows: &serde_json::Map<String, Value>,
    seats: &HashMap<i64, i64>,
    full: &[Value],
    me: i64,
    outgoing: bool,
) -> Option<Direction> {
    let pairs = full[if outgoing { 562 } else { 563 }].as_object()?;
    if pairs.len() >= rows.len() {
        return None;
    }
    let mut edges = Vec::with_capacity(pairs.len());
    let mut sums = [0u64; 230];
    let mut kills_ok = true;
    for (key, row) in pairs {
        let peer = account(key)?;
        let other = rows.get(key)?;
        if peer == me || other[6] == full[6] {
            return None;
        }
        let e = counts(row.as_array().filter(|a| a.len() == 230)?)?;
        // A new nonzero damage column cannot be silently treated as zero. Nested
        // aviation counters must partition their parent, which alone enters the sum.
        if e[2] > 1
            || e[80] != e[81]
            || e[99] != e[100] + e[101]
            || e[103] != e[104] + e[105]
            || (64..116).any(|i| e[i] != 0 && !matches!(i,64..=66|72..=74|76|79..=81|89|91|99..=101|103..=105))
        {
            return None;
        }
        for (sum, n) in sums.iter_mut().zip(&e) {
            *sum += n;
        }
        let (source, target, killer) = if outgoing {
            (me, peer, other[37].as_i64()?)
        } else {
            (peer, me, full[37].as_i64()?)
        };
        let killed = e[2] == 1;
        kills_ok &= killed == (killer == source);
        let damage: u64 = DAMAGE_COLS.iter().map(|&(i, _, _)| e[i]).sum();
        let by_col: Vec<_> = DAMAGE_COLS.iter().filter(|&&(i, _, _)| e[i] != 0).map(|&(i, _, _)| (i, e[i])).collect();
        let mut edge = json!({
            "source_account":source,"target_account":target,"source_seat":seat(seats,source),"target_seat":seat(seats,target),
            "damage_total":damage,"damage_main_by_shell":&e[64..67],"secondary":e[72]+e[73]+e[74],
            "torpedo":e[76]+e[79],"aviation":e[80]+e[99]+e[103],"fire":e[89],"flood":e[91],
            "damage_by_column":by_col,"killed":killed,"fires":e[116],"floods":e[117],
            "hits_main":&e[4..7],"hits_secondary":&e[12..15],"hits_torpedo":e[16],"hits_aviation":e[21]+e[33]+e[37]
        });
        // Only the recorder's outgoing spotting has a matching independently reported total.
        if outgoing {
            edge["spotting"] = e[228].into();
        }
        if killed != (killer == source) {
            edge["kill_conflict"] = true.into();
        }
        edges.push(edge);
    }
    let damage = DAMAGE_COLS.iter().map(|&(i, _, _)| sums[i]).sum::<u64>();
    let mut damage_ok = DAMAGE_COLS.iter().all(|&(i, out, inc)| {
        let col = if outgoing { out } else { inc };
        col.map_or(sums[i] == 0, |c| count(&full[c]) == Some(sums[i]))
    });
    if outgoing {
        damage_ok &= count(&full[127]) == Some(damage);
        kills_ok &= count(&full[26]) == Some(sums[2]);
    } else {
        kills_ok &= sums[2] == u64::from(full[37].as_i64()? != 0);
    }
    Some(Direction {
        edges,
        damage,
        damage_ok,
        kills_ok,
    })
}

fn recorder_edges(rows: &serde_json::Map<String, Value>, seats: &HashMap<i64, i64>, full: &[Value], me: i64, player: &mut Value) -> (Value, Value) {
    let out = recorder_direction(rows, seats, full, me, true);
    let inc = recorder_direction(rows, seats, full, me, false);
    let status = |d: &Option<Direction>| if d.is_some() { "parsed" } else { "invalid" };
    let checks = json!({
        "scope":"recorder","outgoing":status(&out),"incoming":status(&inc),
        "attacker":out.as_ref().map(|d|d.damage_ok),"victim":inc.as_ref().map(|d|d.damage_ok),
        "kills":out.as_ref().zip(inc.as_ref()).map(|(a,b)|a.kills_ok && b.kills_ok)
    });
    if let Some(d) = inc.as_ref().filter(|d| d.damage_ok) {
        player["received_damage"] = d.damage.into();
    }
    if out.is_none() && inc.is_none() {
        return (Value::Null, checks);
    }
    let edges = out.into_iter().chain(inc).flat_map(|d| d.edges).collect();
    (Value::Array(edges), checks)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn battle(minor: usize) -> (Value, Value, HashMap<i64, i64>) {
        let v = format!("15,{minor},0,1");
        let arena = json!({"clientVersionFromExe":v, "clientVersionFromXml":v});
        let (n, xp, hit, received, m, damage) = if minor < 10 {
            (538, 403, 66, 199, 234, 48)
        } else {
            (550, 415, 68, 206, 238, 49)
        };
        let mut a = vec![json!(0); n];
        a[0] = json!(111);
        a[1] = json!("private");
        a[7] = json!(333);
        a[21] = json!(true);
        a[hit] = json!(1);
        a[xp + 2] = json!({});
        let mut b = a.clone();
        b[0] = json!(222);
        b[6] = json!(1);
        b[21] = json!(false);
        b[received] = json!(10);
        b[received + 5] = json!(3);
        b[received + 6] = json!(5);
        b[received + 7] = json!(5);
        b[xp + 5] = json!(111);
        b[xp + 7] = json!(1);
        a[32] = json!(1);
        a[xp + 23] = json!(18);
        let mut edge = vec![json!(0); m];
        edge[2] = json!(1);
        edge[3] = json!(1);
        edge[damage] = json!(10);
        edge[damage + 11] = json!(3);
        edge[damage + 12] = json!(5);
        edge[damage + 13] = json!(5);
        a[xp + 2] = json!({"222": edge});
        let mut spotting = vec![json!(0); m];
        spotting[m - 1] = json!(9);
        b[xp + 2] = json!({"111":spotting});
        let results = json!({"accountDBID":111,"arenaUniqueID":100,
            "commonList":[1,1,1777777777,0,13,0,"",0,900,1,"",0,0,"",{},0,0,0],
            "playersPublicInfo":{"111":a,"222":b}});
        (arena, results, HashMap::from([(111, 8), (222, 9)]))
    }

    #[test]
    fn operation_zero_experience_can_be_a_float() {
        let (a, mut r, seats) = battle(11);
        r["playersPublicInfo"]["222"][415] = json!(0.0);
        assert_eq!(extract(&a, &r, &seats).unwrap()["results"]["players"][1]["raw_exp"].as_f64(), Some(0.));
        r["playersPublicInfo"]["222"][415] = json!(-1.0);
        assert!(extract(&a, &r, &seats).is_none());
    }

    #[test]
    fn directional_totals_exclude_aviation_subsets_and_keep_alter_and_zero_damage() {
        for minor in [7, 9, 10, 11] {
            let (a, r, seats) = battle(minor);
            let data = extract(&a, &r, &seats).unwrap();
            assert_eq!(data["interaction_check"], json!({"attacker":true,"victim":true,"kills":true}));
            assert_eq!(data["results"]["players"][1]["killer"], 8);
            assert_eq!(data["interactions"][0]["target_seat"], 9);
            assert_eq!(data["interactions"][0]["damage_total"], 18);
            assert_eq!(data["interactions"][0]["torpedo"], 3);
            assert_eq!(data["interactions"][0]["aviation"], 5);
            assert_eq!(data["interactions"][1]["spotting"], 9);
            assert_eq!(data["interactions"][1]["damage_total"], 0);
            assert!(!data.to_string().contains("private"));
        }
    }

    #[test]
    fn older_wg_keeps_verified_totals_but_does_not_invent_weapon_names() {
        for (minor, n, m) in [(2, 484, 224), (3, 485, 225), (4, 485, 225), (5, 485, 225)] {
            let v = format!("14,{minor},0,1");
            let arena = json!({"clientVersionFromExe":v,"clientVersionFromXml":v});
            let (_, mut r, seats) = battle(11);
            let players = &mut r["playersPublicInfo"];
            for key in ["111", "222"] {
                let row = &mut players[key];
                row.as_array_mut().unwrap().truncate(n);
                row[206] = json!(0);
                row[211] = json!(0);
                row[212] = json!(0);
                row[213] = json!(0);
                row[417] = json!(0);
                row[390] = json!({});
                row[420] = json!(0);
            }
            let mut e = vec![json!(0); m];
            e[42] = json!(10);
            e[52] = json!(4);
            e[53] = json!(4);
            e[2] = json!(1);
            e[m - 1] = json!(2);
            players["111"][390] = json!({"222":e});
            players["111"][411] = json!(14);
            players["222"][188] = json!(10);
            players["222"][194] = json!(4);
            players["222"][195] = json!(4);
            players["222"][393] = json!(111);
            let data = extract(&arena, &r, &seats).unwrap();
            assert_eq!(data["interaction_check"], json!({"attacker":true,"victim":true,"kills":true}));
            assert_eq!(data["interactions"][0]["damage_total"], 14);
            assert_eq!(data["interactions"][0]["spotting"], 2);
            assert!(data["interactions"][0].get("aviation").is_none());
        }
    }

    #[test]
    fn damaged_matrix_never_loses_the_public_results_or_reports_false_success() {
        let (a, mut r, seats) = battle(11);
        r["playersPublicInfo"]["111"][438] = json!(99);
        r["playersPublicInfo"]["222"][206] = json!(33);
        r["playersPublicInfo"]["222"][420] = json!(0);
        assert_eq!(
            extract(&a, &r, &seats).unwrap()["interaction_check"],
            json!({"attacker":false,"victim":false,"kills":false})
        );
        for bad in [json!(-1), json!(1.5), json!(u64::MAX), Value::Null, json!("secret")] {
            r["playersPublicInfo"]["111"][417]["222"][49] = bad;
            let data = extract(&a, &r, &seats).unwrap();
            assert_eq!(data["interaction_check"], "invalid");
            assert!(data["interactions"].is_null());
            assert_eq!(data["results"]["players"][0]["damage"], 99);
        }
        for bad in [
            json!({"999":vec![0;238]}),
            json!({"222":vec![0;237]}),
            json!({"222":vec![0;239]}),
            json!({"0222":vec![0;238]}),
        ] {
            r["playersPublicInfo"]["111"][417] = bad;
            assert_eq!(extract(&a, &r, &seats).unwrap()["interaction_check"], "invalid");
        }
    }

    #[test]
    fn ambiguous_version_seats_or_winner_are_rejected() {
        let (mut a, mut r, seats) = battle(11);
        let duplicate = HashMap::from([(111, 8), (222, 8)]);
        assert!(extract(&a, &r, &duplicate).is_none());
        r["commonList"][3] = json!(-2);
        assert!(extract(&a, &r, &seats).is_none());
        r["commonList"][3] = json!(-1);
        assert_eq!(extract(&a, &r, &HashMap::new()).unwrap()["results"]["result"], "draw");
        r["playersPublicInfo"]["222"][0] = json!(111);
        assert!(extract(&a, &r, &seats).is_none());
        r["playersPublicInfo"]["222"][0] = json!(222);
        a["clientVersionFromXml"] = json!("15,12,0,1");
        assert!(extract(&a, &r, &seats).is_none());
        a["clientVersionFromExe"] = json!("15,12,0,1");
        assert!(extract(&a, &r, &seats).is_none());
        a["clientVersionFromXml"] = json!("15,9,0,1");
        a["clientVersionFromExe"] = json!("15,9,0,1");
        assert!(extract(&a, &r, &seats).is_none());
    }

    #[test]
    fn row_and_matrix_limits_are_independent() {
        let (a, mut r, seats) = battle(11);
        let rows = r["playersPublicInfo"].as_object_mut().unwrap();
        let mut row = rows["111"].clone();
        let mut pairs = serde_json::Map::new();
        for id in 111..144 {
            pairs.insert(id.to_string(), json!(vec![0; 238]));
        }
        row[417] = Value::Object(pairs);
        for id in 111..144 {
            row[0] = json!(id);
            rows.insert(id.to_string(), row.clone());
        }
        let data = extract(&a, &r, &seats).unwrap();
        assert_eq!(data["interaction_check"], "invalid");
        assert!(data["interactions"].is_null());
        assert_eq!(data["results"]["players"].as_array().unwrap().len(), 34);
        row[417] = json!({});
        for id in 144..175 {
            row[0] = json!(id);
            r["playersPublicInfo"][id.to_string()] = row.clone();
        }
        assert!(extract(&a, &r, &seats).is_none());
    }

    #[test]
    fn a_late_kill_does_not_change_the_victims_own_result() {
        let (a, mut r, seats) = battle(11);
        let victim = &mut r["playersPublicInfo"]["222"];
        victim[420] = json!(0);
        victim[21] = json!(true);
        victim[15] = json!(9000);
        victim[20] = json!(9201);
        let data = extract(&a, &r, &seats).unwrap();
        assert_eq!(data["results"]["players"][1]["hp_above_result_max"], true);
        assert_eq!(data["results"]["players"][1]["hp_left"], 9201);
        assert_eq!(data["interactions"][0]["kill_conflict"], true);
        assert_eq!(data["interaction_check"]["kills"], false);
    }

    fn lesta_case() -> (Value, Value, HashMap<i64, i64>) {
        let a = json!({"clientVersionFromExe":"26,12,0,8873943","clientVersionFromXml":"26,12,0,8873943"});
        let (_, mut r, seats) = battle(11);
        r["commonList"].as_array_mut().unwrap().resize(21, json!(0));
        for k in ["111", "222"] {
            let row = &mut r["playersPublicInfo"][k];
            row.as_array_mut().unwrap().truncate(124);
            row[29] = json!(k == "111");
        }
        r["playersPublicInfo"]["111"][26] = json!(1);
        r["playersPublicInfo"]["222"][37] = json!(111);
        let mut full = r["playersPublicInfo"]["111"].as_array().unwrap().clone();
        full.resize(602, json!(0));
        let mut out = vec![json!(0); 230];
        let mut incoming = out.clone();
        for (i, n) in [
            (2, 1),
            (64, 10),
            (65, 11),
            (66, 12),
            (74, 13),
            (76, 14),
            (79, 15),
            (89, 16),
            (91, 17),
            (103, 18),
            (105, 18),
            (228, 19),
        ] {
            out[i] = json!(n);
        }
        for (i, n) in [(80, 1), (81, 1), (99, 9), (100, 4), (101, 5), (103, 11), (104, 11)] {
            incoming[i] = json!(n);
        }
        for (i, n) in [
            (127, 126),
            (325, 10),
            (326, 11),
            (327, 12),
            (335, 13),
            (337, 14),
            (340, 15),
            (350, 16),
            (351, 17),
            (363, 18),
            (389, 1),
            (410, 9),
            (414, 11),
            (140, 19),
        ] {
            full[i] = json!(n);
        }
        full[562] = json!({"222":out});
        full[563] = json!({"222":incoming});
        r["fullDataList"] = json!(full);
        (a, r, seats)
    }

    #[test]
    fn audit_x19_r1_lesta_settlement_and_supplement_verify_the_recorder() {
        use crate::live::{lesta, replay};
        use crate::research::{settled_line, supplement};

        let dir = std::env::temp_dir().join(format!("radar-lesta-labels-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let id = "20261218_000102";
        let file = dir.join(format!("{id}_ship.korablireplay"));
        let (mut raw, result, _) = lesta_case();
        raw["dateTime"] = json!("18.12.2026 00:01:02");
        raw["matchGroup"] = json!("pve");
        raw["playerName"] = json!("me");
        let stream = lesta::tests::packet(29, 1.0, &lesta::tests::roster_body(111));
        let write_replay = |raw: &Value, result: &[u8]| {
            let bytes = replay::tests::build(&[raw.to_string().as_bytes(), result, b"111.100"], &stream);
            std::fs::write(&file, bytes).unwrap();
        };
        write_replay(&raw, result.to_string().as_bytes());
        assert!(replay::header_arena(&file).unwrap().get("vehicles").is_none());
        let (arena, stream) = replay::read(&file).unwrap();
        let results = replay::results(&stream).unwrap();
        let mut head = json!({"battle":{"allies":{"players":[{"is_self":true,"account_id":"111","name":"me","ship":{"id":"50"}}]},
            "enemies":{"players":[]}},"research":{"battle_meta":{"schema_version":1,"match_group":"pve",
            "local_date_time":raw["dateTime"],"game_version_xml":raw["clientVersionFromXml"]},
            "roster":[{"seat_id":8,"is_self":true,"account_id":111},{"seat_id":9,"is_self":false,"account_id":222}]}});
        let joined = |head: &Value| {
            let log = head.to_string();
            let line = settled_line(log.as_bytes(), r#"{"live":{"settled":true}}"#, &file, &arena, &results).unwrap();
            let frame: Value = serde_json::from_str(&line).unwrap();
            let labels: Value = serde_json::from_str(frame["research_labels"].as_str().unwrap()).unwrap();
            let extra = supplement(log.as_bytes(), id, std::slice::from_ref(&dir))
                .map(|bytes| serde_json::from_slice::<Value>(&bytes).unwrap()["research_replay"].take());
            (labels, extra)
        };
        let (labels, extra) = joined(&head);
        assert_eq!((&labels["label_issue"], extra.is_some()), (&Value::Null, true));
        for data in [&labels, &extra.unwrap()] {
            assert_eq!(data["battle_meta"]["perspective_account_id"], "111");
            assert_eq!(data["results"]["players"][0]["received_damage"], 21);
            assert_eq!(data["interactions"][0]["damage_total"], 126);
            assert_eq!(data["interactions"][1]["damage_total"], 21);
        }
        for (field, wrong) in [("name", json!("you")), ("ship", json!({"id":"51"}))] {
            let mut other = head.clone();
            other["battle"]["allies"]["players"][0][field] = wrong;
            let (labels, extra) = joined(&other);
            assert_eq!(labels["label_issue"], "unverified_identity");
            assert!(extra.is_none());
        }

        raw["matchGroup"] = json!("pvp");
        write_replay(&raw, b"");
        head["research"]["battle_meta"]["match_group"] = json!("pvp");
        let log = supplement(head.to_string().as_bytes(), id, std::slice::from_ref(&dir)).unwrap();
        let log: Value = serde_json::from_slice(&log).unwrap();
        assert_eq!(log["research_replay"]["battle_meta"]["perspective_account_id"], "111");
        crate::own::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn lesta_edges_are_scoped_to_the_recorder_and_exclude_nested_aviation() {
        let (a, r, seats) = lesta_case();
        let d = extract(&a, &r, &seats).unwrap();
        let (o, i) = (&d["interactions"][0], &d["interactions"][1]);
        assert_eq!(d["interaction_check"]["scope"], "recorder");
        assert_eq!(d["interaction_check"]["attacker"], true);
        assert_eq!(d["interaction_check"]["victim"], true);
        assert_eq!(d["interaction_check"]["kills"], true);
        assert_eq!(o["target_seat"], 9);
        assert_eq!(o["damage_total"], 126);
        assert_eq!(o["damage_main_by_shell"], json!([10, 11, 12]));
        assert_eq!(o["torpedo"], 29);
        assert_eq!(o["spotting"], 19);
        assert_eq!(i["target_seat"], 8);
        assert_eq!(i["source_seat"], 9);
        assert_eq!(i["damage_total"], 21);
        assert_eq!(d["results"]["players"][0]["received_damage"], 21);
        assert!(d["results"]["players"][1]["damage"].is_null());
    }

    #[test]
    fn lesta_bad_direction_never_becomes_an_empty_or_complete_matrix() {
        let (a, mut r, seats) = lesta_case();
        for v in [Value::Null, json!([]), json!(vec![0; 229]), json!(vec![0; 231]), json!("secret")] {
            r["fullDataList"][563]["222"] = v;
            let d = extract(&a, &r, &seats).unwrap();
            assert_eq!(d["interactions"].as_array().unwrap().len(), 1);
            assert_eq!(d["interaction_check"]["incoming"], "invalid");
            assert!(d["results"]["players"][0]["received_damage"].is_null());
            assert!(!d.to_string().contains("secret"));
        }
        r["fullDataList"][562]["222"][64] = json!(u64::MAX);
        assert!(extract(&a, &r, &seats).unwrap()["interactions"].is_null());
    }

    #[test]
    fn lesta_unknown_or_partial_layout_does_not_imply_zero_damage() {
        let (mut a, mut r, seats) = lesta_case();
        r["fullDataList"][562]["222"][94] = json!(1);
        let data = extract(&a, &r, &seats).unwrap();
        assert_eq!(data["interaction_check"]["outgoing"], "invalid");
        assert!(data["interaction_check"]["attacker"].is_null());
        assert_eq!(data["results"]["players"][0]["damage"], 126);
        r["fullDataList"][563]["222"][81] = json!(0);
        assert!(extract(&a, &r, &seats).unwrap()["interactions"].is_null());
        a["clientVersionFromExe"] = json!("26,12,1,8888888");
        assert!(extract(&a, &r, &seats).unwrap()["interaction_check"].is_null());
    }

    #[test]
    fn lesta_zero_damage_edges_are_retained_but_self_or_unknown_peers_are_rejected() {
        let (a, mut r, seats) = lesta_case();
        let mut edge = vec![json!(0); 230];
        edge[228] = json!(19);
        r["fullDataList"][562] = json!({"222":edge});
        let data = extract(&a, &r, &seats).unwrap();
        assert_eq!(data["interactions"][0]["damage_total"], 0);
        assert_eq!(data["interactions"][0]["spotting"], 19);
        assert_eq!(data["interaction_check"]["attacker"], false);
        for key in ["111", "000222", "333", "0"] {
            r["fullDataList"][562] = json!({(key):edge});
            assert_eq!(extract(&a, &r, &seats).unwrap()["interaction_check"]["outgoing"], "invalid");
        }
    }

    #[test]
    fn lesta_full_row_only_supplies_the_verified_recorder() {
        let arena = json!({"clientVersionFromExe":"26,12,0,1","clientVersionFromXml":"26,12,0,1"});
        let (_, mut r, seats) = battle(11);
        r["commonList"].as_array_mut().unwrap().resize(21, json!(0));
        for key in ["111", "222"] {
            let row = &mut r["playersPublicInfo"][key];
            row.as_array_mut().unwrap().truncate(124);
            row[29] = json!(true);
        }
        let mut full = r["playersPublicInfo"]["111"].as_array().unwrap().clone();
        full.resize(602, json!(0));
        full[127] = json!(321);
        r["fullDataList"] = json!(full);
        let data = extract(&arena, &r, &seats).unwrap();
        assert!(data["interactions"].is_null());
        assert_eq!(data["results"]["players"][0]["damage"], 321);
        assert!(data["results"]["players"][1].get("damage").is_none());
        r["fullDataList"][0] = json!(222);
        assert!(extract(&arena, &r, &seats).unwrap()["results"]["players"][0].get("damage").is_none());
        r["fullDataList"].as_array_mut().unwrap().truncate(124);
        assert!(extract(&arena, &r, &seats).unwrap()["results"]["players"][0].get("damage").is_none());
    }
}
