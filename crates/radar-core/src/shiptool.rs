//! How strong a ship is among the ships of its tier and class, from ShipTool's server statistics (shiptool.st): per
//! ship the games and wins of low, medium and high skill accounts over the last game version. One table is built in,
//! `refresh` fetches the current one at every start (the user, 2026-12-12: "船强弱和船表可以在每次启动的时候自己去拉取更新").
use crate::api::Http;
use crate::game::Region;
use crate::rating::{LEVEL_SHARE, SHIP_PAD};
use anyhow::{bail, Context, Result};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

const SITE: &str = "https://shiptool.st/";

/// Per ship `[[games, wins]; 3]` at low, medium, high skill.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Table {
    /// The game version the statistics cover, as ShipTool names it ("0.15.10").
    pub version: String,
    /// The day the table was fetched, YYYY-MM-DD.
    pub taken: String,
    pub ships: HashMap<String, [[u64; 2]; 3]>,
}

/// Per ship: points of win rate above its peers at low, medium, high skill (None where nobody played it), then the
/// three weighted the same way for every ship.
pub type Strength = HashMap<String, [Option<f64>; 4]>;

/// `tier_class`: None for a ship the catalogue lacks; tier 0 counts as unknown too. Thin ships are pulled to their peers.
pub fn strength(table: &Table, tier_class: impl Fn(&str) -> Option<(u8, String)>) -> Strength {
    let mut peers: HashMap<(u8, String), Vec<&String>> = HashMap::new();
    for id in table.ships.keys() {
        if let Some(key) = tier_class(id).filter(|k| k.0 > 0) {
            peers.entry(key).or_default().push(id);
        }
    }
    let mut out = Strength::new();
    for group in peers.values() {
        let rate: Vec<Option<f64>> = (0..3)
            .map(|lv| {
                let (games, wins) = group.iter().fold((0u64, 0u64), |(g, w), id| (g + table.ships[*id][lv][0], w + table.ships[*id][lv][1]));
                (games > 0).then(|| wins as f64 / games as f64)
            })
            .collect();
        for id in group {
            let mut v = [None; 4];
            for lv in 0..3 {
                let [games, wins] = table.ships[*id][lv];
                v[lv] = rate[lv].filter(|_| games > 0).map(|r| 100.0 * ((wins as f64 + SHIP_PAD * r) / (games as f64 + SHIP_PAD) - r));
            }
            let (num, den) = (0..3).filter_map(|lv| Some((LEVEL_SHARE[lv], v[lv]?))).fold((0.0, 0.0), |(n, d), (share, x)| (n + share * x, d + share));
            v[3] = (den > 0.0).then(|| num / den);
            out.insert((*id).clone(), v);
        }
    }
    out
}

/// One of ShipTool's `stats-<region>-1-<hash>.js` modules: `…a=[{name:`Yamato`,id:4276041424,…,brackets:[{players:…,
/// games:…,wins:…},… nine of them]},…]`. Numbers may be hex; a level is the sum of its three 2.5 % brackets (the
/// public files fill one bracket per level).
pub fn parse(js: &str, taken: &str) -> Result<Table> {
    // the minifier writes a number the shortest way: 0xf0cc66b670f, 1e3
    const NUMBER: &str = r"(0x[0-9a-f]+|\d+(?:\.\d+)?(?:e\d+)?)";
    let number = |s: &str| -> Result<u64> {
        Ok(match s.strip_prefix("0x") {
            Some(hex) => u64::from_str_radix(hex, 16)?,
            None if s.contains(['e', '.']) => s.parse::<f64>()? as u64,
            None => s.parse()?,
        })
    };
    let quoted = Regex::new(r#"[`"]([^`"]*)[`"]"#)?;
    let head = &js[..js.find("[{name:").context("ShipTool 的文件里没有船的列表")?];
    let version = quoted.captures(head).context("ShipTool 的文件里没有版本号")?[1].to_string();
    let ship = Regex::new(&format!(r"(?s)\bid:{NUMBER},.*?brackets:\[(.*?)\]\}}"))?;
    let bracket = Regex::new(r"\{([^{}]*)\}")?;
    let field = |name: &str| Regex::new(&format!(r"\b{name}:{NUMBER}"));
    let (games, wins) = (field("games")?, field("wins")?);
    let mut ships = HashMap::new();
    for cap in ship.captures_iter(js) {
        let mut levels = [[0u64; 2]; 3];
        let mut n = 0;
        for b in bracket.captures_iter(&cap[2]) {
            let get = |re: &Regex| -> Result<u64> { number(&re.captures(&b[1]).context("ShipTool 的一档里缺场次或胜场")?[1]) };
            if n < 9 {
                levels[n / 3][0] += get(&games)?;
                levels[n / 3][1] += get(&wins)?;
            }
            n += 1;
        }
        if n != 9 {
            bail!("ShipTool 的一条船有 {n} 档，不是 9 档");
        }
        ships.insert(number(&cap[1])?.to_string(), levels);
    }
    if ships.len() < 300 {
        bail!("ShipTool 的文件里只读到 {} 条船", ships.len());
    }
    Ok(Table { version, taken: taken.into(), ships })
}

fn bundled() -> Table {
    serde_json::from_str(include_str!("../resources/shiptool.json")).expect("bundled shiptool.json")
}

/// Where `refresh` leaves the table of the game's own server.
pub fn file(data: &Path) -> PathBuf {
    data.join("shiptool.json")
}

/// The newer of the built-in table and the one last fetched into `file` (by the day they were taken).
pub fn load(file: Option<&Path>) -> Table {
    let built_in = bundled();
    let fetched = file.and_then(|p| std::fs::read_to_string(p).ok()).and_then(|s| serde_json::from_str::<Table>(&s).ok());
    match fetched {
        Some(t) if t.taken >= built_in.taken => t,
        _ => built_in,
    }
}

/// Three requests: the home page names the script, the script names the statistics file of the region's last version.
/// Returns the table written to `file`. ShipTool has no Russian server: nothing is fetched for it.
pub async fn refresh(http: &Http, region: Region, file: &Path) -> Result<Table> {
    let today = &crate::civil::day(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_secs());
    let name = match region {
        Region::Asia => "asia",
        Region::Eu => "eu",
        Region::Na => "com",
        Region::Ru | Region::Cn => bail!("ShipTool 没有莱服和国服的数据"),
    };
    let home = http.text(SITE).await?;
    let index = Regex::new(r#"src="/(assets/index-[\w-]+\.js)""#)?.captures(&home).context("ShipTool 首页里没找到脚本")?[1].to_string();
    let script = http.text(&format!("{SITE}{index}")).await?;
    let stats = Regex::new(&format!(r"stats-{name}-1-[\w-]{{8}}\.js"))?.find(&script).context("ShipTool 的脚本里没找到统计文件")?.as_str().to_string();
    let table = parse(&http.text(&format!("{SITE}assets/{stats}")).await?, today)?;
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).ok();
    }
    crate::cache::replace(file, serde_json::to_vec(&table)?)?;
    Ok(table)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bracket(games: u64, wins: u64, hex: bool) -> String {
        if hex { format!("{{players:1,games:0x{games:x},games_510:7,xp:5,wins:0x{wins:x},wins_acc:9}}") } else { format!("{{players:1,games:{games},games_510:7,xp:5,wins:{wins},wins_acc:9}}") }
    }

    /// Both builds seen in the wild: backticks with one bracket per level (2026), double quotes with all nine (2025).
    #[test]
    fn parses_both_builds() {
        let empty = bracket(0, 0, false);
        for (q, nine) in [('`', false), ('"', true)] {
            let one = |id: u64, n: u64| {
                let b: Vec<String> = [(100 + n, 40), (200, 100), (50, 30)]
                .into_iter()
                .map(|(g, w)| if n == 9 { (1000, w) } else { (g, w) }) // ship 9 has 1000 games at every level, written 1e3 below
                    .into_iter()
                    .flat_map(|(g, w)| [bracket(g, w, true), if nine { bracket(g, w, false) } else { empty.clone() }, empty.clone()])
                    .collect();
                format!("{{name:{q}Ship {n}{q},id:{id},index:{q}P{n}{q},tier:10,brackets:[{}]}}", b.join(","))
            };
            let ships: Vec<String> = (0..300).map(|n| one(4_000_000_000 + n, n)).collect();
            let js = format!("var e={q}0.15.10{q},t={q}asia{q},n={q}1{q},r=64995,a=[{}],o={{ships:a}};export{{o as default}};", ships.join(",")).replace("games:0x3e8,", "games:1e3,").replace("games:1000,", "games:1e3,");
            let t = parse(&js, "2026-12-12").unwrap();
            assert_eq!((t.version.as_str(), t.ships.len()), ("0.15.10", 300));
            let k = if nine { 2 } else { 1 };
            assert_eq!(t.ships["4000000007"], [[107 * k, 40 * k], [200 * k, 100 * k], [50 * k, 30 * k]]);
            assert_eq!(t.ships["4000000009"], [[1000 * k, 40 * k], [1000 * k, 100 * k], [1000 * k, 30 * k]]);
        }
        assert!(parse("var a=[{name:`x`,id:1,brackets:[]}]", "2026-12-12").is_err());
    }

    #[test]
    fn strength_matches_python() {
        #[derive(Deserialize)]
        struct Case {
            levels: HashMap<String, [[u64; 2]; 3]>,
            tier_class: HashMap<String, (u8, String)>,
            want: HashMap<String, [Option<f64>; 4]>,
        }
        let Ok(text) = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/win_parity.json")) else { return };
        let all: serde_json::Value = serde_json::from_str(&text).unwrap();
        let case: Case = serde_json::from_value(all["strength"].clone()).unwrap();
        let got = strength(&Table { ships: case.levels, ..Default::default() }, |id| case.tier_class.get(id).cloned());
        assert_eq!(got.len(), case.want.len());
        assert!(got.len() > 20 && !got.contains_key("2"));
        for (id, want) in &case.want {
            for (g, w) in got[id].iter().zip(want) {
                assert!(g.is_some() == w.is_some() && (g.unwrap_or(0.0) - w.unwrap_or(0.0)).abs() < 1e-12, "{id}: rust {g:?} python {w:?}");
            }
        }
    }

    #[test]
    fn the_newer_table_wins_and_a_broken_file_is_ignored() {
        let built_in = bundled();
        assert!(built_in.ships.len() > 800 && built_in.taken.len() == 10, "{} ships, taken {}", built_in.ships.len(), built_in.taken);
        let dir = std::env::temp_dir().join(format!("shiptool-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = file(&dir);
        assert_eq!(load(Some(&path)).taken, built_in.taken); // no file
        std::fs::write(&path, "not json").unwrap();
        assert_eq!(load(Some(&path)).taken, built_in.taken);
        for (taken, wins) in [("2000-01-01", false), ("2999-01-01", true)] {
            std::fs::write(&path, serde_json::to_string(&Table { version: "x".into(), taken: taken.into(), ships: HashMap::new() }).unwrap()).unwrap();
            assert_eq!(load(Some(&path)).version == "x", wins);
        }
        std::fs::remove_dir_all(&dir).ok();
    }
}
