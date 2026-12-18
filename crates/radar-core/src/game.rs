//! Game install discovery, region detection and latest arena lookup (ported from ApeRadar).
use anyhow::{bail, Result};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Region {
    #[serde(rename = "ASIA")]
    Asia,
    #[serde(rename = "NA")]
    Na,
    #[serde(rename = "EU")]
    Eu,
    /// Lesta's server (Мир кораблей), which took over the Russian one.
    #[serde(rename = "RU")]
    Ru,
    /// The China server (360).
    #[serde(rename = "CN")]
    Cn,
}

impl Region {
    pub fn parse(value: &str) -> Option<Region> {
        match value.trim().to_ascii_uppercase().as_str() {
            "ASIA" => Some(Region::Asia),
            "NA" => Some(Region::Na),
            "EU" => Some(Region::Eu),
            "RU" | "CIS" => Some(Region::Ru),
            // ApeRadar reads `WOWS CN`, PotatoAlert `WOWS 360`
            "CN" | "360" | "CHINA" => Some(Region::Cn),
            _ => None,
        }
    }
    pub fn code(self) -> &'static str {
        match self {
            Region::Asia => "asia",
            Region::Na => "na",
            Region::Eu => "eu",
            Region::Ru => "ru",
            Region::Cn => "cn",
        }
    }

    /// Infers the server region from an account id's numeric range (China's start at 7,000,000,000); None for non-positive / bot ids.
    pub fn from_account(id: i64) -> Option<Region> {
        match id {
            1..=499_999_999 => Some(Region::Ru),
            500_000_000..=999_999_999 => Some(Region::Eu),
            1_000_000_000..=1_999_999_999 => Some(Region::Na),
            2_000_000_000..=6_999_999_999 => Some(Region::Asia),
            7_000_000_000..=i64::MAX => Some(Region::Cn),
            _ => None,
        }
    }
}

/// Reads at most `max` bytes; `tail` reads the end of growing log files.
fn read_text(path: &Path, max: u64, tail: bool) -> Result<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = fs::File::open(path)?;
    let size = file.metadata()?.len();
    if !tail && size > max {
        bail!("游戏配置文件过大: {}", path.display());
    }
    if tail && size > max {
        file.seek(SeekFrom::Start(size - max))?;
    }
    let mut bytes = Vec::new();
    file.take(max).read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).trim_start_matches('\u{feff}').to_string())
}

pub fn preferences_region(text: &str) -> Option<Region> {
    let raw = Regex::new(r"(?is)<active_server>(.*?)</active_server>").unwrap().captures(text)?[1].to_string();
    // Lesta's client writes its name as numeric entities (PotatoAlert Game.cpp)
    let decoded = Regex::new(r"&#(\d+);").unwrap().replace_all(&raw, |c: &regex::Captures| c[1].parse().ok().and_then(char::from_u32).map(String::from).unwrap_or_default());
    let value = decoded.split_whitespace().collect::<Vec<_>>().join(" ").to_uppercase();
    if value == "МИР КОРАБЛЕЙ" {
        return Some(Region::Ru);
    }
    value.strip_prefix("WOWS ").and_then(Region::parse)
}

pub fn log_region(text: &str) -> Option<Region> {
    let re = Regex::new(r"(?i)Selected realm:[ \t]*([^\r\n]*)").unwrap();
    re.captures_iter(text).last().and_then(|c| Region::parse(&c[1]))
}

/// Same order as ApeRadar: a log younger than 24h and preferences.xml must agree.
pub fn detect_region(game: &Path) -> Result<Region> {
    let prefs = read_text(&game.join("preferences.xml"), 2 << 20, false).ok().and_then(|t| preferences_region(&t));
    let log_path = game.join("profile").join("clientrunner.log");
    let fresh = fs::metadata(&log_path)
        .and_then(|m| m.modified())
        .map(|t| SystemTime::now().duration_since(t).map(|d| d.as_secs() < 86_400).unwrap_or(true))
        .unwrap_or(false);
    let log = if fresh { read_text(&log_path, 256 << 10, true).ok().and_then(|t| log_region(&t)) } else { None };
    match (prefs, log) {
        (Some(a), Some(b)) if a != b => bail!("游戏日志与最近选择的区服不一致，请在设置中手动选择区服"),
        (Some(r), _) | (None, Some(r)) => Ok(r),
        (None, None) => bail!("无法识别区服，请启动游戏或在设置中手动选择"),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    GameCenter,
    Steam,
    /// The folder this program's exe sits in.
    Beside,
    /// Picked in 设置.
    Manual,
}

/// A game folder: the client's exe in it, or `bin` and `replays` (a client whose exe is named otherwise).
pub fn is_game(dir: &Path) -> bool {
    dir.join("WorldOfWarships.exe").is_file() || dir.join("bin").is_dir() && dir.join("replays").is_dir()
}

/// A folder picked by hand, as an install.
pub fn manual(path: PathBuf) -> Found {
    Found { played: last_played(&path), path, source: Source::Manual }
}

/// An install, and when its last battle was played: the newest file in its `replays` folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub path: PathBuf,
    pub source: Source,
    pub played: Option<SystemTime>,
}

/// The installs, the one played last first (Game Center before Steam when that cannot tell): with two installed, the
/// one in use is followed without being chosen.
pub fn found_games() -> Vec<Found> {
    ranked(listed())
}

pub fn discover_games() -> Vec<PathBuf> {
    found_games().into_iter().map(|f| f.path).collect()
}

fn ranked(listed: Vec<(PathBuf, Source)>) -> Vec<Found> {
    let mut found: Vec<Found> = listed.into_iter().map(|(path, source)| Found { played: last_played(&path), path, source }).collect();
    found.sort_by_key(|f| std::cmp::Reverse(f.played)); // stable: equal times keep the listing order
    found
}

/// The newest file in `replays` or one folder down: with `<versioned>` on in engine_config.xml the game keeps a folder per version.
fn last_played(game: &Path) -> Option<SystemTime> {
    let entries = |dir: PathBuf| fs::read_dir(dir).into_iter().flatten().flatten().collect::<Vec<_>>();
    let files = entries(game.join("replays")).into_iter().flat_map(|e| if e.path().is_dir() { entries(e.path()) } else { vec![e] });
    files.filter_map(|e| e.metadata().ok()).filter(|m| m.is_file()).filter_map(|m| m.modified().ok()).max()
}

/// Candidates from the launchers' records as `gamecenter-locate` reads them (WG, Lesta and the China server's 360
/// Game Center, then Steam; PR 1 on the public repo, 2026-12-17), then this file's own reading of the WG Game Center
/// records and Steam libraries as a fallback (the crate drops a whole launcher on one unreadable game_info.xml), then
/// the folder of this exe.
fn listed() -> Vec<(PathBuf, Source)> {
    use gamecenter_locate::{GameTitle, InstallSource};
    let mut found: Vec<(PathBuf, Source)> = Vec::new();
    let mut add = |p: PathBuf, source: Source| {
        if is_game(&p) && !found.iter().any(|f| f.0.as_os_str().eq_ignore_ascii_case(p.as_os_str())) {
            found.push((p, source));
        }
    };
    let centers = gamecenter_locate::locate_game_centers().unwrap_or_default();
    let instances = centers.iter().flat_map(|gc| gamecenter_locate::locate_game_center_games(gc).unwrap_or_default());
    for inst in instances.chain(gamecenter_locate::locate_steam_games().unwrap_or_default()) {
        if inst.is_test || !matches!(inst.title, GameTitle::WorldOfWarships | GameTitle::MirKorabley) {
            continue;
        }
        let source = if matches!(inst.source, InstallSource::Steam) { Source::Steam } else { Source::GameCenter };
        add(inst.install_dir, source);
    }
    let program_data = std::env::var("ProgramData").unwrap_or_else(|_| r"C:\ProgramData".into());
    let apps = Path::new(&program_data).join("Wargaming.net").join("GameCenter").join("apps");
    let app_re = Regex::new(r"(?i)^wows\.(ww|na|eu|asia|ru|cn)\.production$").unwrap();
    if let Ok(dirs) = fs::read_dir(&apps) {
        for dir in dirs.flatten().filter(|d| app_re.is_match(&d.file_name().to_string_lossy())) {
            for file in fs::read_dir(dir.path()).into_iter().flatten().flatten() {
                if let Ok(text) = read_text(&file.path(), 4096, false) {
                    add(PathBuf::from(text.trim()), Source::GameCenter);
                }
            }
        }
    }
    let install_re = Regex::new(r#"(?i)"installdir"\s+"([^"]+)""#).unwrap();
    for library in steam_libraries() {
        if let Ok(text) = read_text(&library.join("appmanifest_552990.acf"), 256 << 10, false) {
            if let Some(c) = install_re.captures(&text) {
                add(library.join("common").join(&c[1]), Source::Steam);
            }
        }
    }
    if let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)) {
        add(dir, Source::Beside);
    }
    found
}

fn steam_libraries() -> Vec<PathBuf> {
    let Ok(key) = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER).open_subkey(r"Software\Valve\Steam") else {
        return vec![];
    };
    let Ok(steam) = key.get_value::<String, _>("SteamPath") else { return vec![] };
    let mut libraries = vec![PathBuf::from(&steam).join("steamapps")];
    if let Ok(text) = read_text(&Path::new(&steam).join("steamapps").join("libraryfolders.vdf"), 2 << 20, false) {
        for c in Regex::new(r#""path"\s+"([^"]+)""#).unwrap().captures_iter(&text) {
            libraries.push(PathBuf::from(c[1].replace(r"\\", r"\")).join("steamapps"));
        }
    }
    libraries
}

/// Newest tempArenaInfo.json under `replays`, as ApeRadar scans it (depth 7, 600 dirs), or the one in `profile`: a
/// 15.11 with `<versioned>true</versioned>` in engine_config.xml writes it there (a user's serve.log, 2026-12-16).
pub fn latest_arena(game: &Path) -> Option<(PathBuf, SystemTime)> {
    let profile = game.join("profile").join("tempArenaInfo.json");
    let in_profile = fs::metadata(&profile).and_then(|m| m.modified()).ok().map(|time| (profile, time));
    newest(&game.join("replays"), "tempArenaInfo.json").into_iter().chain(in_profile).max_by_key(|(_, time)| *time)
}

const TEMP_REPLAYS: [&str; 2] = ["temp.wowsreplay", "temp.korablireplay"];

/// The replay the game is writing for the battle of `arena`, its tempArenaInfo.json: temp.wowsreplay (Lesta's
/// temp.korablireplay) beside it, or, for an arena file in `profile`, the newest one under the game's `replays`.
pub fn live_replay(arena: &Path) -> PathBuf {
    if let Some(beside) = TEMP_REPLAYS.iter().map(|n| arena.with_file_name(n)).find(|f| f.exists()) {
        return beside;
    }
    let replays = arena.parent().and_then(Path::parent).map(|game| game.join("replays"));
    let newest = replays.and_then(|dir| TEMP_REPLAYS.iter().filter_map(|n| newest(&dir, n)).max_by_key(|(_, time)| *time));
    newest.map_or_else(|| arena.with_file_name(TEMP_REPLAYS[0]), |(file, _)| file)
}

/// The newest file called `name` in `dir` and below.
fn newest(dir: &Path, name: &str) -> Option<(PathBuf, SystemTime)> {
    fn scan(dir: &Path, name: &str, depth: u32, visited: &mut u32, best: &mut Option<(PathBuf, SystemTime)>) {
        *visited += 1;
        if depth > 7 || *visited > 600 {
            return;
        }
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_symlink() {
                continue;
            }
            if kind.is_dir() {
                scan(&entry.path(), name, depth + 1, visited, best);
            } else if entry.file_name().to_string_lossy().eq_ignore_ascii_case(name) {
                if let Ok(time) = entry.metadata().and_then(|m| m.modified()) {
                    if best.as_ref().is_none_or(|(_, t)| time > *t) {
                        *best = Some((entry.path(), time));
                    }
                }
            }
        }
    }
    let mut best = None;
    scan(dir, name, 0, &mut 0, &mut best);
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regions() {
        assert_eq!(preferences_region("<net_credentials><active_server>\tWOWS ASIA\t</active_server>"), Some(Region::Asia));
        assert_eq!(log_region("Selected realm: eu\nSelected realm: asia\r\n"), Some(Region::Asia));
        // the China server, as ApeRadar and PotatoAlert each read it, and Lesta's name in numeric entities
        assert_eq!(log_region("Selected realm: cn"), Some(Region::Cn));
        assert_eq!(preferences_region("<active_server>WOWS CN</active_server>"), Some(Region::Cn));
        assert_eq!(preferences_region("<active_server>\tWOWS 360\t</active_server>"), Some(Region::Cn));
        let lesta = "<active_server>&#1052;&#1048;&#1056; &#1050;&#1054;&#1056;&#1040;&#1041;&#1051;&#1045;&#1049;</active_server>";
        assert_eq!(preferences_region(lesta), Some(Region::Ru));
        assert_eq!(preferences_region("<active_server>WOWS MARS</active_server>"), None);
        assert_eq!(serde_json::to_string(&Region::Cn).unwrap(), r#""CN""#);
    }

    #[test]
    fn a_game_folder_is_told_by_its_exe_or_its_bin_and_replays() {
        let root = std::env::temp_dir().join(format!("potato-radar-is-game-{}", std::process::id()));
        let (exe, lesta, other) = (root.join("exe"), root.join("lesta"), root.join("other"));
        for dir in [&exe, &lesta.join("bin"), &lesta.join("replays"), &other.join("bin")] {
            fs::create_dir_all(dir).unwrap();
        }
        fs::File::create(exe.join("WorldOfWarships.exe")).unwrap();
        let got = [is_game(&exe), is_game(&lesta), is_game(&other)];
        let picked = manual(exe.clone());
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(got, [true, true, false]);
        assert_eq!((picked.path, picked.source, picked.played), (exe, Source::Manual, None));
    }

    #[test]
    fn region_from_account_id_ranges() {
        assert_eq!(Region::from_account(-1), None);
        assert_eq!(Region::from_account(0), None);
        assert_eq!(Region::from_account(1), Some(Region::Ru));
        assert_eq!(Region::from_account(499_999_999), Some(Region::Ru));
        assert_eq!(Region::from_account(500_000_000), Some(Region::Eu));
        assert_eq!(Region::from_account(999_999_999), Some(Region::Eu));
        assert_eq!(Region::from_account(1_000_000_000), Some(Region::Na));
        assert_eq!(Region::from_account(1_999_999_999), Some(Region::Na));
        assert_eq!(Region::from_account(2_000_000_000), Some(Region::Asia));
        // real test replay ids
        assert_eq!(Region::from_account(676_290_577), Some(Region::Eu));
        assert_eq!(Region::from_account(2_031_646_775), Some(Region::Asia));
        assert_eq!(Region::from_account(7_050_069_746), Some(Region::Cn));
    }

    #[test]
    fn the_install_played_last_comes_first() {
        let root = std::env::temp_dir().join(format!("potato-radar-games-{}", std::process::id()));
        let game = |name: &str, played: Option<u64>| {
            let dir = root.join(name);
            fs::create_dir_all(dir.join("replays")).unwrap();
            if let Some(secs) = played {
                let file = fs::File::create(dir.join("replays").join("a.wowsreplay")).unwrap();
                file.set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(secs)).unwrap();
            }
            dir
        };
        let (old, new, never) = (game("wgc", Some(1_700_000_000)), game("steam", Some(1_800_000_000)), game("none", None));
        let got = ranked(vec![(never.clone(), Source::GameCenter), (old.clone(), Source::GameCenter), (new.clone(), Source::Steam)]);
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(got.iter().map(|f| (f.path.clone(), f.source)).collect::<Vec<_>>(), [(new, Source::Steam), (old, Source::GameCenter), (never, Source::GameCenter)]);
        assert!(got[2].played.is_none());
    }

    /// A user's 15.11 with `<versioned>true</versioned>` from a mod (serve.log of 2026-12-16): the arena file is
    /// written to `profile`, the growing replay to `replays\<version>`.
    #[test]
    fn an_arena_file_in_profile_is_found() {
        let game = std::env::temp_dir().join(format!("potato-radar-profile-arena-{}", std::process::id()));
        let (profile, replays) = (game.join("profile"), game.join("replays").join("15.11.0.0"));
        fs::create_dir_all(&profile).unwrap();
        fs::create_dir_all(&replays).unwrap();
        fs::File::create(replays.join("temp.wowsreplay")).unwrap();
        assert_eq!(latest_arena(&game), None);
        fs::File::create(profile.join("tempArenaInfo.json")).unwrap();
        let found = latest_arena(&game).map(|(file, _)| file);
        let live = live_replay(&profile.join("tempArenaInfo.json"));
        // the usual place: both in `replays`, where the one beside the arena file is the battle's
        fs::File::create(game.join("replays").join("tempArenaInfo.json")).unwrap();
        fs::File::create(game.join("replays").join("temp.wowsreplay")).unwrap();
        let usual = live_replay(&game.join("replays").join("tempArenaInfo.json"));
        fs::remove_dir_all(&game).unwrap();
        assert_eq!(found, Some(profile.join("tempArenaInfo.json")));
        assert_eq!(live, replays.join("temp.wowsreplay"));
        assert_eq!(usual, game.join("replays").join("temp.wowsreplay"));
    }

    /// Lesta's client writes temp.korablireplay (a player's replays folder, 2026-12-18).
    #[test]
    fn lesta_writes_its_own_temp_replay() {
        let replays = std::env::temp_dir().join(format!("potato-radar-lesta-temp-{}", std::process::id())).join("replays");
        fs::create_dir_all(&replays).unwrap();
        fs::File::create(replays.join("temp.korablireplay")).unwrap();
        let live = live_replay(&replays.join("tempArenaInfo.json"));
        fs::remove_dir_all(replays.parent().unwrap()).unwrap();
        assert_eq!(live, replays.join("temp.korablireplay"));
    }

    #[test]
    fn a_replay_in_a_version_folder_counts_as_played() {
        let game = std::env::temp_dir().join(format!("potato-radar-versioned-{}", std::process::id()));
        fs::create_dir_all(game.join("replays").join("15.11.0.0")).unwrap();
        fs::File::create(game.join("replays").join("15.11.0.0").join("a.wowsreplay")).unwrap();
        let played = last_played(&game);
        fs::remove_dir_all(&game).unwrap();
        assert!(played.is_some());
    }
}
