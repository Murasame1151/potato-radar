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
    for frame in lines.filter_map(|l| serde_json::from_slice::<Value>(l).ok()) {
        let live = &frame["live"];
        if truthy(&live["own"]) && out.without.is_none() {
            (out.without, out.with) = (live["own"]["without"].as_f64(), live["own"]["with"].as_f64());
        }
        if let (Some(sec), Some(p)) = (live["sec"].as_f64(), live["p"].as_f64()) {
            ps.push((sec, p));
        }
        let players = live["players"].as_array().into_iter().flatten();
        out.blame |= players.into_iter().any(|p| p["account"].as_i64() == Some(account) && truthy(&p["blame"]));
    }
    // the first minutes only repeat the forecast made before the battle
    let played = ps.iter().filter(|(sec, _)| *sec >= 240.0).map(|(_, p)| *p);
    out.pmin = played.clone().reduce(f64::min);
    out.pmax = played.reduce(f64::max);
    out.late = ps.get((ps.len() as f64 * 0.8) as usize).map(|(_, p)| *p);
    out.p5 = ps.iter().find(|(sec, _)| *sec >= 300.0).map(|(_, p)| *p);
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
        assert_eq!(got[0], Log { margin: Some(0.62), without: Some(0.55), with: Some(0.62), pmin: Some(0.4), pmax: Some(0.9), late: Some(0.9), p5: Some(0.7), blame: true });
        assert_eq!(got[1], Log { margin: Some(0.4), ..Log::default() });
        assert_eq!(got[2], Log::default());
        assert_eq!(got[3], Log::default());
        assert!(!facts(&std::env::temp_dir().join("potato-radar-no-such-log.jsonl"), 2).blame);
    }
}
