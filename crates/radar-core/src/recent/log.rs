//! The app's log of a battle (`live-log/<id>.jsonl`) -> `Log`.
use super::Log;
use serde_json::Value;
use std::path::Path;

pub(crate) fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// What the log at `path` says about the battle of the player `account`. Lines that cannot be read are skipped; no file,
/// or a first line that cannot be read, gives an empty `Log`.
pub fn facts(path: &Path, account: i64) -> Log {
    let Some(text) = crate::history::read_file(path) else { return Log::default() };
    let mut lines = text.split(|b| *b == b'\n');
    let Some(first) = lines.next().and_then(|l| serde_json::from_slice::<Value>(l).ok()) else { return Log::default() };
    let battle = Some(&first["battle"]).filter(|b| truthy(b)).unwrap_or(&first);
    let mut out = Log { margin: battle["win"]["margin"].as_f64(), ..Log::default() };
    let mut ps = Vec::new();
    let mut m5 = None;
    for frame in lines.filter_map(|l| serde_json::from_slice::<Value>(l).ok()) {
        let live = &frame["live"];
        if truthy(&live["own"]) && out.without.is_none() {
            (out.without, out.with) = (live["own"]["without"].as_f64(), live["own"]["with"].as_f64());
        }
        if m5.is_none() {
            m5 = live["m5"].as_f64();
        }
        // 开局预判: the last chance before 2:00 with the roster read, as the left column showed it last
        if truthy(&live["own"]) && live["sec"].as_f64().is_none_or(|s| s < 120.0) && live["p"].is_number() {
            out.pre = live["p"].as_f64();
        }
        if let (Some(sec), Some(p)) = (live["sec"].as_f64(), live["p"].as_f64()) {
            ps.push((sec, p));
        }
        if let Some(p) = live["players"].as_array().into_iter().flatten().find(|p| p["account"].as_i64() == Some(account)) {
            out.blame = truthy(&p["blame"]);
        }
    }
    // the first minutes only repeat the forecast made before the battle
    let played = ps.iter().filter(|(sec, _)| *sec >= 240.0).map(|(_, p)| *p);
    out.pmin = played.clone().reduce(f64::min);
    out.pmax = played.reduce(f64::max);
    let late_idx = (ps.len() as f64 * 0.8) as usize;
    let p5_idx = ps.iter().position(|(sec, _)| *sec >= 300.0);
    out.late = ps.get(p5_idx.map_or(late_idx, |i| late_idx.max(i))).map(|(_, p)| *p);
    out.p5 = m5.or_else(|| p5_idx.map(|i| ps[i].1));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn facts_of_one_log() {
        let dir = std::env::temp_dir().join(format!("potato-radar-recent-log-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let frame = |sec: &str, p: &str, rest: &str| format!("{{\"clock\":1,\"live\":{{\"sec\":{sec},\"p\":{p}{rest}}}}}\n");
        let log = [
            r#"{"battle":{"win":{"margin":0.62}}}"#.to_string() + "\n",
            frame("null", "0.6", ""),
            frame("10", "0.2", r#","own":{"with":0.62,"without":0.55}"#), // before second 240: not a low
            frame("null", "0.25", r#","own":{"with":0.6,"without":0.5}"#), // 开局预判: the last before 2:00
            frame("240", "0.5", r#","own":{"with":0.1,"without":0.1}"#),
            "not json\n".into(),
            frame("300", "0.7", r#","players":[{"account":1,"blame":null},{"account":2,"blame":[400.0,30000.0]}]"#),
            frame("400", "0.4", ""),
            frame("500", "0.9", r#","players":[{"account":1,"blame":[400.0,30000.0]}]"#),
            "{\"clock\":2,\"live\":{\"sec\":600,\"p\":0.01".into(), // still being written
        ]
        .concat();
        std::fs::write(dir.join("a.jsonl"), log).unwrap();
        std::fs::write(dir.join("b.jsonl"), "{\"win\":{\"margin\":0.4}}\n").unwrap(); // the battle object itself
        std::fs::write(dir.join("c.jsonl"), "{\"batt").unwrap();
        let got = ["a", "b", "c", "none"].map(|n| facts(&dir.join(format!("{n}.jsonl")), 1));
        std::fs::remove_dir_all(&dir).unwrap();
        // five frames with both: four fifths in is the fifth, (500, 0.9)
        // 开局预判 is the chance of the last frame before 2:00 with `own`, not the margin made before the roster
        assert_eq!(got[0], Log { margin: Some(0.62), pre: Some(0.25), without: Some(0.55), with: Some(0.62), pmin: Some(0.4), pmax: Some(0.9), late: Some(0.9), p5: Some(0.7), blame: true });
        assert_eq!(got[0].forecast(), Some(0.25));
        assert_eq!(got[1], Log { margin: Some(0.4), ..Log::default() });
        assert_eq!(got[2], Log::default());
        assert_eq!(got[3], Log::default());
        assert!(!facts(&std::env::temp_dir().join("potato-radar-no-such-log.jsonl"), 2).blame);
    }

    #[test]
    fn p5_prefers_live_m5_and_survives_log_packing() {
        let dir = std::env::temp_dir().join(format!("potato-radar-recent-m5-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let log_with_m5 = concat!(
            r#"{"battle":{"win":{"margin":0.6}}}"#, "\n",
            r#"{"clock":241.0,"live":{"sec":240,"p":0.48}}"#, "\n",
            r#"{"clock":301.0,"live":{"sec":300,"p":0.52,"m5":0.812345}}"#, "\n",
            r#"{"clock":401.0,"live":{"sec":400,"p":0.66}}"#, "\n",
        );
        let log_without_m5 = concat!(
            r#"{"battle":{"win":{"margin":0.6}}}"#, "\n",
            r#"{"clock":241.0,"live":{"sec":240,"p":0.48}}"#, "\n",
            r#"{"clock":301.0,"live":{"sec":300,"p":0.52}}"#, "\n",
            r#"{"clock":401.0,"live":{"sec":400,"p":0.66}}"#, "\n",
        );
        let p_with = dir.join("with_m5.jsonl");
        let p_without = dir.join("without_m5.jsonl");
        let p_unpacked = dir.join("unpacked_m5.jsonl");
        std::fs::write(&p_with, log_with_m5).unwrap();
        std::fs::write(&p_without, log_without_m5).unwrap();
        assert_eq!(facts(&p_with, 1).p5, Some(0.812345));
        assert_eq!(facts(&p_without, 1).p5, Some(0.52));

        let packed = crate::log_pack::pack(log_with_m5.as_bytes()).unwrap();
        let unpacked = crate::log_pack::unpack(&packed).unwrap();
        crate::log_pack::same(log_with_m5.as_bytes(), &unpacked).unwrap();
        std::fs::write(&p_unpacked, &unpacked).unwrap();
        assert_eq!(facts(&p_unpacked, 1).p5, Some(0.812345));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
