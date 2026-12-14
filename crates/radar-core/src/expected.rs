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
}
