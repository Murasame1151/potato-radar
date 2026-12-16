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
    #[serde(rename = "RU")]
    Ru,
}

impl Region {
    pub fn parse(value: &str) -> Option<Region> {
        match value.trim().to_ascii_uppercase().as_str() {
            "ASIA" => Some(Region::Asia),
            "NA" => Some(Region::Na),
            "EU" => Some(Region::Eu),
            "RU" => Some(Region::Ru),
            _ => None,
        }
    }
    pub fn code(self) -> &'static str {
        match self {
            Region::Asia => "asia",
            Region::Na => "na",
            Region::Eu => "eu",
            Region::Ru => "ru",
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
    let re = Regex::new(r"(?is)<active_server>\s*WOWS\s+(ASIA|NA|EU|RU)\s*</active_server>").unwrap();
    re.captures(text).and_then(|c| Region::parse(&c[1]))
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
    found.sort_by(|a, b| b.played.cmp(&a.played)); // stable: equal times keep the listing order
    found
}

/// The newest file in `replays` or one folder down: with `<versioned>` on in engine_config.xml the game keeps a folder per version.
fn last_played(game: &Path) -> Option<SystemTime> {
    let entries = |dir: PathBuf| fs::read_dir(dir).into_iter().flatten().flatten().collect::<Vec<_>>();
    let files = entries(game.join("replays")).into_iter().flat_map(|e| if e.path().is_dir() { entries(e.path()) } else { vec![e] });
    files.filter_map(|e| e.metadata().ok()).filter(|m| m.is_file()).filter_map(|m| m.modified().ok()).max()
}

/// Candidates from Wargaming Game Center records and Steam libraries, in that order.
fn listed() -> Vec<(PathBuf, Source)> {
    let mut found: Vec<(PathBuf, Source)> = Vec::new();
    let mut add = |p: PathBuf, source: Source| {
        if p.join("WorldOfWarships.exe").is_file() && !found.iter().any(|f| f.0.as_os_str().eq_ignore_ascii_case(p.as_os_str())) {
            found.push((p, source));
        }
    };
    let program_data = std::env::var("ProgramData").unwrap_or_else(|_| r"C:\ProgramData".into());
    let apps = Path::new(&program_data).join("Wargaming.net").join("GameCenter").join("apps");
    let app_re = Regex::new(r"(?i)^wows\.(ww|na|eu|asia|ru)\.production$").unwrap();
    if let Ok(dirs) = fs::read_dir(&apps) {
        for dir in dirs.flatten().filter(|d| app_re.is_match(&d.file_name().to_string_lossy())) {
            for file in fs::read_dir(dir.path()).into_iter().flatten().flatten() {
                if let Ok(text) = read_text(&file.path(), 4096, false) {
                    add(PathBuf::from(text.trim()), Source::GameCenter);
                }
            }
        }
    }
    for library in steam_libraries() {
        if let Ok(text) = read_text(&library.join("appmanifest_552990.acf"), 256 << 10, false) {
            if let Some(c) = Regex::new(r#"(?i)"installdir"\s+"([^"]+)""#).unwrap().captures(&text) {
                add(library.join("common").join(&c[1]), Source::Steam);
            }
        }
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

/// The replay the game is writing for the battle of `arena`, its tempArenaInfo.json: temp.wowsreplay beside it, or,
/// for an arena file in `profile`, the newest one under the game's `replays`.
pub fn live_replay(arena: &Path) -> PathBuf {
    let beside = arena.with_file_name("temp.wowsreplay");
    if beside.exists() {
        return beside;
    }
    let replays = arena.parent().and_then(Path::parent).map(|game| game.join("replays"));
    replays.and_then(|dir| newest(&dir, "temp.wowsreplay")).map_or(beside, |(file, _)| file)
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
                    if best.as_ref().map_or(true, |(_, t)| time > *t) {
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
        assert_eq!(log_region("Selected realm: cn"), None);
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
