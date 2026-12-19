//!
//! Two parts are packed and sealed independently with `seal::seal`:
//! 1. `PRFEED1\n` + UTF-8 JSON (`kind: "text"`, typed message and metadata)
//! 2. `PRFEED1\n` + zip containing ONLY the explicit allowlist (`serve.log` tail, `ui.json`, `layout.json`).
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

pub const MAGIC: &[u8] = b"PRFEED1\n";
pub const MAX_CHARS: usize = 500;
pub const MAX_LINES: usize = 30;
pub const MAX_TEXT_PLAIN: usize = 8 * 1024;
pub const MAX_LOGS_PLAIN: usize = 512 * 1024;
pub const LOG_TAIL_BYTES: usize = 384 * 1024;
pub const DAILY_LIMIT: usize = 3;
pub const COOLDOWN_SECS: u64 = 30;
pub const QUOTA_FILE: &str = "feedback-sent.json";
const MAX_STORED_DAYS: usize = 7;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FeedbackError {
    Limit(String),
    Seal,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct FeedbackMeta {
    pub app_version: Option<String>,
    pub exe_sha256: Option<String>,
    pub os: Option<String>,
    pub ui_lang: Option<String>,
    pub ship_name_lang: Option<String>,
    pub data_dir_kind: String,
    pub game_client_version: Option<String>,
    pub region: Option<String>,
    pub player_name: Option<String>,
    pub account_id: Option<String>,
    pub sent_at_utc: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct QuotaLog {
    #[serde(default)]
    dates: Vec<String>,
    #[serde(default)]
    last_sent_unix: u64,
}

#[derive(Serialize)]
struct TextPayload<'a> {
    kind: &'static str,
    text: String,
    app_version: &'a Option<String>,
    exe_sha256: &'a Option<String>,
    os: &'a Option<String>,
    ui_lang: &'a Option<String>,
    ship_name_lang: &'a Option<String>,
    data_dir_kind: &'a str,
    game_client_version: &'a Option<String>,
    region: &'a Option<String>,
    player_name: Option<String>,
    account_id: &'a Option<String>,
    sent_at_utc: &'a str,
}

/// Normalizes line endings, trims surrounding whitespace, and enforces char and line caps.
pub fn normalize_text(raw: &str) -> Result<String, &'static str> {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let trimmed = normalized.trim();
    if trimmed.is_empty() {
        return Err("内容不能为空");
    }
    if trimmed.chars().count() > MAX_CHARS {
        return Err("字数不能超过 500 字");
    }
    if trimmed.lines().count() > MAX_LINES {
        return Err("行数不能超过 30 行");
    }
    Ok(trimmed.to_string())
}

fn compile_ci(pattern: &str) -> Option<Regex> {
    RegexBuilder::new(pattern).case_insensitive(true).build().ok()
}

#[cfg(windows)]
fn win_path_query(path: &str, query: unsafe extern "system" fn(*const u16, *mut u16, u32) -> u32) -> Option<String> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    let wide: Vec<u16> = std::ffi::OsStr::new(path).encode_wide().chain(std::iter::once(0)).collect();
    // SAFETY: `wide` is null-terminated; passing null/0 queries the required buffer length in UTF-16 units.
    let need = unsafe { query(wide.as_ptr(), std::ptr::null_mut(), 0) };
    if need == 0 {
        return None;
    }
    let mut buf = vec![0u16; need as usize];
    // SAFETY: `buf` is allocated with `need` UTF-16 code units.
    let written = unsafe { query(wide.as_ptr(), buf.as_mut_ptr(), need) };
    if written == 0 || written >= need {
        return None;
    }
    Some(std::ffi::OsString::from_wide(&buf[..written as usize]).to_string_lossy().into_owned())
}

#[cfg(windows)]
fn short_path(path: &str) -> Option<String> {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetShortPathNameW(lpszLongPath: *const u16, lpszShortPath: *mut u16, cchBuffer: u32) -> u32;
    }
    win_path_query(path, GetShortPathNameW)
}

#[cfg(windows)]
fn long_path(path: &str) -> Option<String> {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetLongPathNameW(lpszShortPath: *const u16, lpszLongPath: *mut u16, cchBuffer: u32) -> u32;
    }
    win_path_query(path, GetLongPathNameW)
}

#[cfg(not(windows))]
fn short_path(_path: &str) -> Option<String> {
    None
}

#[cfg(not(windows))]
fn long_path(_path: &str) -> Option<String> {
    None
}

fn scrub_with_candidates(s: &str, candidates: &[&str]) -> String {
    let mut unique: Vec<String> = candidates
        .iter()
        .map(|c| c.trim().trim_end_matches(['\\', '/']).to_string())
        .filter(|c| c.len() >= 3)
        .collect();
    unique.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    unique.dedup();
    let mut out = s.to_string();
    for pat in unique {
        let parts: Vec<&str> = pat.split(['\\', '/']).filter(|p| !p.is_empty()).collect();
        if parts.len() < 2 {
            continue;
        }
        let regex_str = parts.iter().map(|p| regex::escape(p)).collect::<Vec<_>>().join(r"[\\/]+");
        if let Some(re) = compile_ci(&regex_str) {
            out = re.replace_all(&out, "%USERPROFILE%").into_owned();
        }
    }
    out
}

/// Replaces `%USERPROFILE%` (case-insensitive, Windows 8.3 short and long path forms, mixed and doubled `\` / `/` forms) with literal `%USERPROFILE%`.
pub fn scrub_profile(s: &str, profile: Option<&str>) -> String {
    let Some(raw) = profile else { return s.to_string() };
    let short = short_path(raw);
    let long = long_path(raw);
    let mut candidates = vec![raw];
    if let Some(sp) = short.as_deref() {
        candidates.push(sp);
    }
    if let Some(lp) = long.as_deref() {
        candidates.push(lp);
    }
    scrub_with_candidates(s, &candidates)
}

fn is_regular_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file())
}

/// Reads at most the last `max_bytes` of a regular file, advancing past a cut first line when truncated.
pub fn read_log_tail(path: &Path, max_bytes: usize) -> Option<String> {
    if !is_regular_file(path) {
        return None;
    }
    let mut f = fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let truncated = len > max_bytes as u64;
    if truncated {
        f.seek(SeekFrom::Start(len - max_bytes as u64)).ok()?;
    }
    let mut buf = Vec::new();
    f.read_to_end(&mut buf).ok()?;
    let slice = if truncated {
        match buf.iter().position(|&b| b == b'\n') {
            Some(pos) => &buf[pos + 1..],
            None => &buf,
        }
    } else {
        &buf
    };
    Some(String::from_utf8_lossy(slice).into_owned())
}

/// Builds the `PRFEED1\n` + JSON text plaintext, enforcing `MAX_TEXT_PLAIN`.
pub fn build_text_part(raw_text: &str, meta: &FeedbackMeta, profile: Option<&str>) -> Result<Vec<u8>, FeedbackError> {
    let text = normalize_text(raw_text).map_err(|e| FeedbackError::Limit(e.to_string()))?;
    let payload = TextPayload {
        kind: "text",
        text: scrub_profile(&text, profile),
        app_version: &meta.app_version,
        exe_sha256: &meta.exe_sha256,
        os: &meta.os,
        ui_lang: &meta.ui_lang,
        ship_name_lang: &meta.ship_name_lang,
        data_dir_kind: &meta.data_dir_kind,
        game_client_version: &meta.game_client_version,
        region: &meta.region,
        player_name: meta.player_name.as_deref().map(|n| scrub_profile(n, profile)),
        account_id: &meta.account_id,
        sent_at_utc: &meta.sent_at_utc,
    };
    let mut plain = MAGIC.to_vec();
    serde_json::to_writer(&mut plain, &payload).map_err(|_| FeedbackError::Limit("内容序列化失败".into()))?;
    if plain.len() > MAX_TEXT_PLAIN {
        return Err(FeedbackError::Limit("内容超出大小限制".into()));
    }
    Ok(plain)
}

/// Builds the `PRFEED1\n` + zip logs plaintext from an explicit allowlist (`serve.log` tail, `ui.json`, `layout.json`).
pub fn build_logs_part(data_dir: &Path, local_at: [u16; 6], profile: Option<&str>) -> Result<Vec<u8>, FeedbackError> {
    let mut writer = crate::zip::Writer::new(Vec::new(), local_at);
    if let Some(log) = read_log_tail(&data_dir.join("serve.log"), LOG_TAIL_BYTES) {
        let scrubbed = scrub_profile(&log, profile);
        writer.add("serve.log", scrubbed.as_bytes()).map_err(|_| FeedbackError::Limit("日志打包失败".into()))?;
    }
    for name in ["ui.json", "layout.json"] {
        let path = data_dir.join(name);
        if is_regular_file(&path) {
            if let Ok(bytes) = fs::read(&path) {
                let text = scrub_profile(&String::from_utf8_lossy(&bytes), profile);
                writer.add(name, text.as_bytes()).map_err(|_| FeedbackError::Limit("配置打包失败".into()))?;
            }
        }
    }
    let zip_bytes = writer.finish().map_err(|_| FeedbackError::Limit("日志打包失败".into()))?;
    let mut plain = Vec::with_capacity(MAGIC.len() + zip_bytes.len());
    plain.extend_from_slice(MAGIC);
    plain.extend_from_slice(&zip_bytes);
    if plain.len() > MAX_LOGS_PLAIN {
        return Err(FeedbackError::Limit("日志超出大小限制".into()));
    }
    Ok(plain)
}

/// Seals both plaintext parts independently using the existing upload seal.
pub fn seal_parts(text_plain: &[u8], logs_plain: &[u8]) -> Result<(radar_seal_sys::SealedPack, radar_seal_sys::SealedPack), FeedbackError> {
    let text = crate::seal::seal(text_plain).ok_or(FeedbackError::Seal)?;
    let logs = crate::seal::seal(logs_plain).ok_or(FeedbackError::Seal)?;
    Ok((text, logs))
}

fn read_quota(data_dir: &Path) -> QuotaLog {
    fs::read(data_dir.join(QUOTA_FILE)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn prune_dates(dates: &mut Vec<String>, local_today: &str) {
    let mut distinct: Vec<String> = dates.clone();
    distinct.sort();
    distinct.dedup();
    if distinct.len() > MAX_STORED_DAYS {
        let keep_from = distinct.len() - MAX_STORED_DAYS;
        let oldest = distinct[keep_from].clone();
        dates.retain(|d| d >= &oldest || d == local_today);
    }
}

fn write_quota(data_dir: &Path, mut log: QuotaLog, local_today: &str) -> anyhow::Result<()> {
    prune_dates(&mut log.dates, local_today);
    let body = serde_json::to_string(&log)?;
    crate::cache::replace(&data_dir.join(QUOTA_FILE), body)?;
    Ok(())
}

/// Remaining feedback sends allowed today in local calendar time.
pub fn quota_remaining(data_dir: &Path, local_today: &str) -> usize {
    let log = read_quota(data_dir);
    let used = log.dates.iter().filter(|d| d.as_str() == local_today).count();
    DAILY_LIMIT.saturating_sub(used)
}

/// Seconds remaining in the 30-second client cooldown (0 = ready).
pub fn cooldown_remaining(data_dir: &Path, now_unix: u64) -> u64 {
    let log = read_quota(data_dir);
    if log.last_sent_unix == 0 || now_unix < log.last_sent_unix {
        return 0;
    }
    log.last_sent_unix.saturating_add(COOLDOWN_SECS).saturating_sub(now_unix)
}

/// Records one successful send for `local_today` at `now_unix`.
pub fn record_sent(data_dir: &Path, local_today: &str, now_unix: u64) -> anyhow::Result<()> {
    let mut log = read_quota(data_dir);
    log.dates.push(local_today.to_string());
    log.last_sent_unix = now_unix;
    write_quota(data_dir, log, local_today)
}

/// Marks `local_today` as having exhausted `DAILY_LIMIT` (e.g. after server 429).
pub fn mark_today_full(data_dir: &Path, local_today: &str, now_unix: u64) -> anyhow::Result<()> {
    let mut log = read_quota(data_dir);
    let used = log.dates.iter().filter(|d| d.as_str() == local_today).count();
    for _ in used..DAILY_LIMIT {
        log.dates.push(local_today.to_string());
    }
    log.last_sent_unix = log.last_sent_unix.max(now_unix);
    write_quota(data_dir, log, local_today)
}

pub fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

pub fn utc_now_iso() -> String {
    crate::civil::utc_iso(unix_now())
}

pub fn os_version() -> Option<String> {
    let hklm = winreg::RegKey::predef(winreg::enums::HKEY_LOCAL_MACHINE);
    let key = hklm.open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion").ok()?;
    let build: String = key.get_value("CurrentBuildNumber").or_else(|_| key.get_value("CurrentBuild")).ok()?;
    if let (Ok(major), Ok(minor)) = (key.get_value::<u32, _>("CurrentMajorVersionNumber"), key.get_value::<u32, _>("CurrentMinorVersionNumber")) {
        return Some(format!("Windows {major}.{minor}.{build}"));
    }
    let ver: String = key.get_value("CurrentVersion").ok()?;
    Some(format!("Windows {ver}.{build}"))
}

pub fn exe_sha256() -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    let bytes = fs::read(exe).ok()?;
    let sum = Sha256::digest(&bytes);
    Some(sum.iter().map(|b| format!("{b:02x}")).collect())
}

/// Extracts the game client version from `game_info.xml` (`<version name="client" installed="...">`),
/// falling back to the newest `bin/<build>` folder name.
pub fn game_client_version(game_dir: &Path) -> Option<String> {
    if let Ok(xml) = fs::read_to_string(game_dir.join("game_info.xml")) {
        let re = Regex::new(r#"<version\b[^>]*\bname\s*=\s*"client"[^>]*\binstalled\s*=\s*"([^"]+)"|<version\b[^>]*\binstalled\s*=\s*"([^"]+)"[^>]*\bname\s*=\s*"client""#).ok()?;
        if let Some(caps) = re.captures(&xml) {
            if let Some(ver) = caps.get(1).or_else(|| caps.get(2)) {
                let v = ver.as_str().trim();
                if !v.is_empty() {
                    return Some(v.to_string());
                }
            }
        }
    }
    crate::contacts::newest_build(game_dir).and_then(|p| p.file_name()?.to_str().map(str::to_owned))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("potato-radar-feedback-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn normalize_text_enforces_empty_char_and_line_caps() {
        assert!(normalize_text("").is_err());
        assert!(normalize_text(" \r\n\t ").is_err());
        assert_eq!(normalize_text("  a\r\nb\r c  ").unwrap(), "a\nb\n c");
        let ok_chars = "中".repeat(MAX_CHARS);
        assert_eq!(normalize_text(&ok_chars).unwrap().chars().count(), MAX_CHARS);
        let too_many_chars = "中".repeat(MAX_CHARS + 1);
        assert!(normalize_text(&too_many_chars).is_err());
        let ok_lines = vec!["x"; MAX_LINES].join("\n");
        assert!(normalize_text(&ok_lines).is_ok());
        let too_many_lines = vec!["x"; MAX_LINES + 1].join("\n");
        assert!(normalize_text(&too_many_lines).is_err());
    }

    #[test]
    fn scrub_profile_replaces_all_slash_and_case_forms() {
        let profile = r"C:\Users\AliceSmith";
        let text = r#"path1=c:\users\alicesmith\AppData\log; path2=C:/USERS/AliceSmith/game; json="C:\\Users\\AliceSmith\\ui.json""#;
        let out = scrub_profile(text, Some(profile));
        assert!(!out.to_lowercase().contains("alicesmith"), "leaked profile: {out}");
        assert_eq!(out, r#"path1=%USERPROFILE%\AppData\log; path2=%USERPROFILE%/game; json="%USERPROFILE%\\ui.json""#);
    }

    #[test]
    fn read_log_tail_cuts_at_line_start() {
        let dir = temp_dir("tail");
        let log = dir.join("serve.log");
        let mut content = String::new();
        for i in 0..400 {
            content.push_str(&format!("line {i:04}: {}\n", "x".repeat(40)));
        }
        fs::write(&log, &content).unwrap();
        let tail = read_log_tail(&log, 1024).unwrap();
        assert!(tail.len() <= 1024);
        assert!(tail.starts_with("line "), "cut mid-line: {:?}", &tail[..20.min(tail.len())]);
        assert!(tail.ends_with("line 0399: xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\n"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn build_logs_part_keeps_only_allowlisted_files_and_scrubs_profile() {
        let dir = temp_dir("logs");
        fs::write(dir.join("serve.log"), "ok C:\\Users\\Bob\\Desktop\\test\n").unwrap();
        fs::write(dir.join("ui.json"), r#"{"game":"C:\\Users\\Bob\\Games"}"#).unwrap();
        fs::write(dir.join("layout.json"), r#"{"ape":false}"#).unwrap();
        fs::write(dir.join("relay-key.txt"), "1.secret").unwrap();
        fs::write(dir.join("notes.json"), "private notes").unwrap();
        fs::write(dir.join("contacts.json"), "private contacts").unwrap();
        fs::write(dir.join("personal-123.json"), "private personal").unwrap();
        fs::write(dir.join("20261218.wowsreplay"), "replay").unwrap();

        let plain = build_logs_part(&dir, [2026, 12, 18, 12, 0, 0], Some(r"C:\Users\Bob")).unwrap();
        assert!(plain.starts_with(MAGIC));
        let mut ar = crate::zip::Archive::open(Cursor::new(&plain[MAGIC.len()..])).unwrap();
        let names = ar.names();
        assert_eq!(names, vec!["serve.log", "ui.json", "layout.json"]);
        let serve = String::from_utf8(ar.read("serve.log").unwrap()).unwrap();
        let ui = String::from_utf8(ar.read("ui.json").unwrap()).unwrap();
        assert_eq!(serve, "ok %USERPROFILE%\\Desktop\\test\n");
        assert_eq!(ui, r#"{"game":"%USERPROFILE%\\Games"}"#);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn client_quota_cooldown_and_mark_full_behave_accurately() {
        let dir = temp_dir("quota");
        assert_eq!(quota_remaining(&dir, "2026-12-18"), 3);
        assert_eq!(cooldown_remaining(&dir, 1000), 0);

        record_sent(&dir, "2026-12-18", 1000).unwrap();
        assert_eq!(quota_remaining(&dir, "2026-12-18"), 2);
        assert_eq!(cooldown_remaining(&dir, 1010), 20);
        assert_eq!(cooldown_remaining(&dir, 1030), 0);
        assert_eq!(quota_remaining(&dir, "2026-12-19"), 3);

        mark_today_full(&dir, "2026-12-18", 1050).unwrap();
        assert_eq!(quota_remaining(&dir, "2026-12-18"), 0);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn game_client_version_reads_xml_and_falls_back_to_bin() {
        let dir = temp_dir("gamever");
        fs::write(
            dir.join("game_info.xml"),
            r#"<protocol><game><part_versions><version name="client" installed="15.11.0.0.13699633" available="15.11.0.0.13699633"/></part_versions></game></protocol>"#,
        )
        .unwrap();
        assert_eq!(game_client_version(&dir).as_deref(), Some("15.11.0.0.13699633"));
        fs::remove_file(dir.join("game_info.xml")).unwrap();
        fs::create_dir_all(dir.join("bin").join("13699633")).unwrap();
        assert_eq!(game_client_version(&dir).as_deref(), Some("13699633"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn feedback_r1_7_scrub_profile_mixed_doubled_and_short_path() {
        let profile = r"C:\Users\AliceSmith";
        let text = r#"m=C:/Users\AliceSmith\a; d="C:\\\\Users\\\\AliceSmith\\\\b"; f=C://Users//AliceSmith//c"#;
        let out = scrub_profile(text, Some(profile));
        assert!(!out.to_lowercase().contains("alicesmith"), "{out}");
        assert_eq!(out, r#"m=%USERPROFILE%\a; d="%USERPROFILE%\\\\b"; f=%USERPROFILE%//c"#);

        let with_short = scrub_with_candidates(
            r#"s=C:\Users\ALICES~1\AppData\Local\Temp\x; j="C:\\\\Users\\\\ALICES~1\\\\Temp""#,
            &[r"C:\Users\AliceSmith", r"C:\Users\ALICES~1"],
        );
        assert!(!with_short.contains("ALICES~1"), "{with_short}");
        assert_eq!(with_short, r#"s=%USERPROFILE%\AppData\Local\Temp\x; j="%USERPROFILE%\\\\Temp""#);

        let dir = temp_dir("short");
        let long_dir = dir.join("Alice Long Profile");
        fs::create_dir_all(&long_dir).unwrap();
        let long_str = long_dir.to_string_lossy().into_owned();
        if let Some(sp) = short_path(&long_str) {
            let line = format!("log={sp}\\serve.log");
            assert_eq!(scrub_profile(&line, Some(&long_str)), "log=%USERPROFILE%\\serve.log");
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn feedback_r1_12_clock_rollback_does_not_lock_cooldown() {
        let dir = temp_dir("rollback");
        record_sent(&dir, "2026-12-18", 10_000).unwrap();
        assert_eq!(cooldown_remaining(&dir, 6_400), 0);
        assert_eq!(cooldown_remaining(&dir, 9_999), 0);
        assert_eq!(cooldown_remaining(&dir, 10_010), 20);
        assert_eq!(cooldown_remaining(&dir, 10_030), 0);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn feedback_r1_16_text_and_logs_caps_and_symlink_refusal() {
        let mut meta = FeedbackMeta {
            data_dir_kind: "portable".into(),
            player_name: Some(r"C:\Users\Bob\Player".into()),
            sent_at_utc: "2026-12-18T12:00:00Z".into(),
            ..Default::default()
        };
        let tp = build_text_part(r"from C:\Users\Bob\here", &meta, Some(r"C:\Users\Bob")).unwrap();
        let v: serde_json::Value = serde_json::from_slice(&tp[MAGIC.len()..]).unwrap();
        assert_eq!(v["text"], r"from %USERPROFILE%\here");
        assert_eq!(v["player_name"], r"%USERPROFILE%\Player");

        meta.game_client_version = Some("x".repeat(MAX_TEXT_PLAIN));
        assert!(matches!(build_text_part("hi", &meta, None), Err(FeedbackError::Limit(_))));

        // Incompressible pseudo-random ASCII > 512 KiB compressed -> MAX_LOGS_PLAIN refusal
        let dir = temp_dir("caps");
        const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut rng = 0x9e37_79b9_7f4a_7c15u64;
        let mut big = Vec::with_capacity(800 * 1024);
        for _ in 0..(800 * 1024) {
            rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            big.push(ALPHABET[((rng >> 58) as usize) & 63]);
        }
        fs::write(dir.join("ui.json"), &big).unwrap();
        assert!(matches!(build_logs_part(&dir, [2026, 12, 18, 12, 0, 0], None), Err(FeedbackError::Limit(_))));
        fs::remove_file(dir.join("ui.json")).unwrap();

        // Junction in allowlist slot (ui.json) must not be treated as regular file or packed
        let outside = dir.join("outside");
        fs::create_dir_all(&outside).unwrap();
        let junc = dir.join("ui.json");
        let mk = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(&junc).arg(&outside).output().unwrap();
        assert!(mk.status.success(), "{mk:?}");
        fs::write(dir.join("serve.log"), "ok\n").unwrap();
        let plain = build_logs_part(&dir, [2026, 12, 18, 12, 0, 0], None).unwrap();
        let ar = crate::zip::Archive::open(Cursor::new(&plain[MAGIC.len()..])).unwrap();
        assert_eq!(ar.names(), vec!["serve.log"]);
        fs::remove_dir(&junc).unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn feedback_r5_5_scrub_profile_expands_short_to_long_path() {
        let dir = temp_dir("r5-5-long");
        let sub = dir.join("Alice Long Profile");
        fs::create_dir_all(&sub).unwrap();
        let canon = fs::canonicalize(&sub).unwrap().to_string_lossy().into_owned();
        let full_long = canon.strip_prefix(r"\\?\").unwrap_or(&canon).to_string();
        let sp = short_path(&full_long).expect("short_path");
        let mut checked = false;
        if !sp.eq_ignore_ascii_case(&full_long) {
            assert_eq!(long_path(&sp).as_deref(), Some(full_long.as_str()));
            let escaped = full_long.replace('\\', r"\\");
            let line = format!(r#"log={full_long}\serve.log; json="{escaped}\\ui.json""#);
            let out = scrub_profile(&line, Some(&sp));
            assert!(!out.to_lowercase().contains("alice long profile"), "leaked long path: {out}");
            assert_eq!(out, r#"log=%USERPROFILE%\serve.log; json="%USERPROFILE%\\ui.json""#);
            checked = true;
        }
        if Path::new(r"C:\PROGRA~1").is_dir() && Path::new(r"C:\Program Files").is_dir() {
            let out = scrub_profile(r"p=C:\Program Files\tool", Some(r"C:\PROGRA~1"));
            assert_eq!(out, r"p=%USERPROFILE%\tool");
            checked = true;
        }
        #[cfg(windows)]
        assert!(checked, "expected at least one 8.3 short->long path case on Windows");
        fs::remove_dir_all(&dir).unwrap();
    }
}
