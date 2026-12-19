//! wows-numbers expected values for PR, cached on disk for a day.
use crate::api::Http;
use anyhow::{Context, Result};
use serde::Deserialize;
use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, SystemTime};

pub const URL: &str = "https://api.wows-numbers.com/personal/rating/expected/json/";

#[derive(Debug, Clone, Copy, Deserialize)]
pub struct Expected {
    #[serde(rename = "average_damage_dealt")]
    pub damage: f64,
    #[serde(rename = "average_frags")]
    pub frags: f64,
    /// percent, e.g. 51.2
    pub win_rate: f64,
}

pub type ExpectedMap = HashMap<String, Expected>;

/// Ships without data come back as `[]`; those entries are dropped.
pub fn parse(text: &str) -> Result<ExpectedMap> {
    let raw: serde_json::Value = serde_json::from_str(text)?;
    let data = raw["data"].as_object().context("期望值数据缺少 data")?;
    Ok(data.iter().filter_map(|(id, v)| serde_json::from_value::<Expected>(v.clone()).ok().map(|e| (id.clone(), e))).collect())
}

/// What the last download left, however old.
pub fn cached(cache: &Path) -> Result<ExpectedMap> {
    parse(&std::fs::read_to_string(cache)?)
}

/// The table the release's zip carries beside the exe (`from`) into the data folder (`cache`), unless the one there is
/// as new (by the table's own `time`); `from` is removed unless writing it failed (it is tried again at the next start).
/// The file taken is dated by that `time`, so `load` still downloads a newer one when it is older than a day. True when
/// it was taken.
pub fn adopt(from: &Path, cache: &Path) -> Result<bool> {
    if !crate::own::absent(from) && !crate::own::file(from) {
        anyhow::bail!("{} 不是普通文件", from.display());
    }
    let text = std::fs::read_to_string(from)?;
    let time = |t: &str| serde_json::from_str::<serde_json::Value>(t).ok().and_then(|v| v["time"].as_f64());
    let parsed = parse(&text);
    let made = time(&text);
    if !(parsed.as_ref().is_ok_and(|m| !m.is_empty()) && std::fs::read_to_string(cache).ok().and_then(|t| time(&t)) < made) {
        // a broken one too: it would only be read and refused again at every start
        crate::own::remove_file(from).ok();
        return parsed.map(|_| false);
    }
    if let Some(dir) = cache.parent() {
        std::fs::create_dir_all(dir)?;
    }
    crate::cache::replace(cache, &text)?;
    let at = made.and_then(|t| Duration::try_from_secs_f64(t).ok()).and_then(|d| SystemTime::UNIX_EPOCH.checked_add(d));
    if let Some(at) = at {
        std::fs::File::options().write(true).open(cache).and_then(|f| f.set_modified(at)).ok();
    }
    crate::own::remove_file(from).ok();
    Ok(true)
}

/// Uses the cache when it is younger than a day; on download failure falls back to a stale cache.
pub async fn load(http: &Http, cache: &Path) -> Result<ExpectedMap> {
    let age = std::fs::metadata(cache).and_then(|m| m.modified()).ok().and_then(|t| SystemTime::now().duration_since(t).ok());
    if age.is_some_and(|a| a < Duration::from_secs(86_400)) {
        if let Ok(map) = cached(cache) {
            return Ok(map);
        }
    }
    match http.json(URL, &[], false).await {
        Ok(value) => {
            let text = value.to_string();
            let map = parse(&text)?;
            if let Some(dir) = cache.parent() {
                std::fs::create_dir_all(dir).ok();
            }
            crate::cache::replace(cache, text).ok();
            Ok(map)
        }
        Err(e) => cached(cache).map_err(|_| e).context("下载 wows-numbers 期望值失败且没有缓存"),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn parse_drops_empty() {
        let m = super::parse(r#"{"time":1,"data":{"1":[],"2":{"average_damage_dealt":50000.0,"average_frags":0.8,"win_rate":50.5}}}"#).unwrap();
        assert_eq!(m.len(), 1);
        assert_eq!(m["2"].win_rate, 50.5);
    }

    #[test]
    fn adopt_takes_the_zips_table_only_when_newer() {
        let dir = std::env::temp_dir().join(format!("potato-radar-adopt-{}", std::process::id()));
        let (from, cache) = (dir.join("beside-exe.json"), dir.join("data").join("expected.json"));
        std::fs::create_dir_all(&dir).unwrap();
        let table = |time: u32, damage: f64| format!(r#"{{"time":{time},"data":{{"1":{{"average_damage_dealt":{damage},"average_frags":0.8,"win_rate":50}}}}}}"#);
        let held = || super::cached(&cache).unwrap()["1"].damage;
        // nothing in the data folder yet: taken, and gone from beside the exe
        std::fs::write(&from, table(100, 1.0)).unwrap();
        assert!(super::adopt(&from, &cache).unwrap() && held() == 1.0 && !from.exists());
        // an older or as old one is not
        std::fs::write(&from, table(100, 2.0)).unwrap();
        assert!(!super::adopt(&from, &cache).unwrap() && held() == 1.0 && !from.exists());
        // a newer one is
        std::fs::write(&from, table(200, 3.0)).unwrap();
        assert!(super::adopt(&from, &cache).unwrap() && held() == 3.0);
        // a broken one is refused and removed
        std::fs::write(&from, "not json").unwrap();
        assert!(super::adopt(&from, &cache).is_err() && held() == 3.0 && !from.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
