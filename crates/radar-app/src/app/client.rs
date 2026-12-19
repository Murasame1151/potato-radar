//! Talking to the server: one request at a time over a fresh connection, and the thread that follows the battle.
use crate::battle::{Battle, Frame, Past, PlayerNow, Playback, Swing};
use crate::recent::{self, Answer};
use serde::de::DeserializeOwned;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::Duration;

/// The body of a 200 answer; None for anything else, or when the server is not there.
pub(super) fn ask(port: u16, request: &str) -> Option<String> {
    ask_since(port, request, "").map(|(body, _)| body)
}

/// A 304 keeps the previous lineup, but the live frame may still have changed.
fn ask_since(port: u16, request: &str, tag: &str) -> Option<(String, String)> {
    // long: the first /history after a battle decodes its replay
    let condition = if tag.is_empty() { String::new() } else { format!("If-None-Match: {tag}\r\n") };
    let (head, body) = exchange(port, request, &condition, "", Duration::from_secs(30))?;
    if head.starts_with("HTTP/1.1 304") && !tag.is_empty() {
        return Some((String::new(), String::new()));
    }
    let etag = head.lines().find_map(|l| l.strip_prefix("ETag: ")).unwrap_or_default();
    head.starts_with("HTTP/1.1 200").then(|| (body, etag.to_string()))
}

/// One request and the (head, body) of its answer, waited for at most `wait`.
fn exchange(port: u16, request: &str, headers: &str, body: &str, wait: Duration) -> Option<(String, String)> {
    let mut conn = TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], port)), Duration::from_secs(1)).ok()?;
    conn.set_read_timeout(Some(wait)).ok()?;
    // A POST is open to the app's own page only, known by its origin and the server's key of this run.
    let length = if body.is_empty() { String::new() } else { format!("Content-Length: {}\r\n", body.len()) };
    let key = format!("{}: {}\r\n", radar_cli::KEY_HEADER, local_key());
    let text = format!("{request} HTTP/1.1\r\n{headers}{length}{key}Host: 127.0.0.1\r\nOrigin: http://tauri.localhost\r\nConnection: close\r\n\r\n{body}");
    conn.write_all(text.as_bytes()).ok()?;
    let mut reply = String::new();
    conn.read_to_string(&mut reply).ok()?;
    let (head, body) = reply.split_once("\r\n\r\n")?;
    Some((head.to_string(), body.to_string()))
}

/// The key the server wrote at its start (`radar_cli::KEY_FILE`): read afresh, a restarted server has a new one.
pub(super) fn local_key() -> String {
    std::fs::read_to_string(radar_core::data::dir().join(radar_cli::KEY_FILE)).unwrap_or_default()
}

/// the row in 设置, and whether 设置 itself came in (`ui`: this machine had none). Waits long: hundreds of battle logs go
/// through deflate.
pub(super) fn backup(port: u16, import: bool, zip: &Path) -> News {
    let path = if import { "/backup/import" } else { "/backup/export" };
    let answer = exchange(port, &format!("POST {path}"), "", &zip.to_string_lossy(), Duration::from_secs(900));
    let answer: Option<serde_json::Value> = answer.filter(|(head, _)| head.starts_with("HTTP/1.1 200")).and_then(|(_, body)| serde_json::from_str(&body).ok());
    let settings = answer.as_ref().is_some_and(|v| v["ui"] == true);
    News::Backup(import, backup_note(import, answer), settings)
}

/// 录像回放: has the server find or make the log of `replay` (`import::view`), and reads it with its swings. Waits long:
/// a replay without a log is looked up and run through the live pipeline.
pub(super) fn replay(port: u16, replay: &Path) -> News {
    let answer = exchange(port, "POST /replay-view", "", &replay.to_string_lossy(), Duration::from_secs(600));
    let answer: Option<serde_json::Value> = answer.filter(|(head, _)| head.starts_with("HTTP/1.1 200")).and_then(|(_, body)| serde_json::from_str(&body).ok());
    let Some(v) = answer else { return News::Replay(Err("没打开：后台没有回应".into())) };
    if let Some(why) = v["error"].as_str() {
        return News::Replay(Err(format!("没打开：{why}")));
    }
    let (dir, id) = (Path::new(v["dir"].as_str().unwrap_or_default()), v["id"].as_str().unwrap_or_default());
    let swings = radar_core::history::swings(dir, id).and_then(|s| serde_json::from_value(serde_json::to_value(s).ok()?).ok()).unwrap_or_default();
    let played = radar_core::history::read_log(dir, id).and_then(|log| Playback::of_log(&log, swings));
    // opened with whoever was found: the row says who was not, and why
    let note = v["missed"].as_str().map(|m| format!("已打开，{m}")).unwrap_or_default();
    News::Replay(played.map(|p| (p, note)).ok_or_else(|| "没打开：这局的记录读不懂".into()))
}

/// 近7天 of one account, asked for when his row is opened: the server keeps Yuyuko's answers a day (POST /recent7).
pub(super) fn seven(port: u16, id: String) -> News {
    // Yuyuko takes up to a minute at times, and the server tries again after a failure
    let answer = exchange(port, "POST /recent7", "", &id, Duration::from_secs(120));
    let answer: Option<serde_json::Value> = answer.filter(|(head, _)| head.starts_with("HTTP/1.1 200")).and_then(|(_, body)| serde_json::from_str(&body).ok());
    let recent = answer.filter(|v| v.get("error").is_none()).and_then(|v| serde_json::from_value(v["recent"].clone()).ok());
    News::Seven(id, recent)
}

#[derive(Debug, Clone)]
pub(super) enum FeedbackReply {
    Sent { id: String, remaining: usize },
    Quota,
    Failed(String),
}

pub(super) const FEEDBACK_TIMEOUT: Duration = Duration::from_secs(90);

pub(super) fn send_feedback(port: u16, text: &str, app_version: &str, ui_lang: &str, ship_name_lang: &str) -> News {
    let payload = serde_json::json!({
        "text": text,
        "app_version": app_version,
        "ui_lang": ui_lang,
        "ship_name_lang": ship_name_lang,
    })
    .to_string();
    let answer = exchange(port, "POST /feedback", "", &payload, FEEDBACK_TIMEOUT);
    let v: Option<serde_json::Value> = answer
        .filter(|(head, _)| head.starts_with("HTTP/1.1 200"))
        .and_then(|(_, body)| serde_json::from_str(&body).ok());
    let reply = match v {
        None => FeedbackReply::Failed("后台没有回应".into()),
        Some(v) => {
            if let Some(id) = v["id"].as_str() {
                let remaining = v["remaining"].as_u64().map(|n| n as usize).unwrap_or(0);
                FeedbackReply::Sent { id: id.to_string(), remaining }
            } else if v["kind"].as_str() == Some("quota") {
                FeedbackReply::Quota
            } else {
                FeedbackReply::Failed(v["error"].as_str().unwrap_or("连不上服务器").to_string())
            }
        }
    };
    News::FeedbackDone(reply)
}

/// The server's answer to a backup as the row says it; None: it did not answer.
pub(super) fn backup_note(import: bool, answer: Option<serde_json::Value>) -> String {
    let did = if import { "导入" } else { "导出" };
    let Some(v) = answer else { return format!("没{did}成：后台没有回应") };
    if let Some(why) = v["error"].as_str() {
        return format!("没{did}成：{why}");
    }
    let battles = v["battles"].as_u64().unwrap_or(0);
    match (import, battles) {
        (false, _) => match v["bytes"].as_f64().unwrap_or(0.0) / 1024.0 {
            kb if kb < 1000.0 => format!("导出了 {battles} 局 · {kb:.0} KB"),
            kb => format!("导出了 {battles} 局 · {:.1} MB", kb / 1024.0),
        },
        (true, 0) if v["other"] == true => "对局都已有，补上了其余记录".into(),
        (true, 0) => "没有新东西，什么都没动".into(),
        (true, _) => format!("导入了 {battles} 局"),
    }
}
pub(super) fn get<T: DeserializeOwned>(port: u16, path: &str) -> Option<T> {
    serde_json::from_str(&ask(port, &format!("GET {path}"))?).ok()
}
/// None when the service did not answer or answered nonsense.
pub(super) fn get_recent(port: u16, account: Option<i64>) -> News {
    let path = match account {
        Some(id) => format!("GET /recent?account={id}"),
        None => "GET /recent".into(),
    };
    News::Recent(ask(port, &path).and_then(|t| recent::parse(&t).ok()))
}

/// What the threads that talk to the server bring back.
pub(super) enum News {
    /// A battle and its frames so far: a new one, or the window opened in the middle of it.
    Battle(Battle, Vec<Frame>),
    /// The same battle as more players' data landed.
    Update(Battle),
    Frame(Frame),
    History(Vec<Past>),
    Recent(Option<Answer>),
    Curve(String, Vec<(f64, f64)>),
    Did(String, Vec<PlayerNow>),
    /// Of the past battle with this id, or of the live one.
    Swings(Option<String>, Vec<Swing>),
    /// What 导入数据 (true) or 导出数据 has to say now, and whether an import has just put a ui.json where there was none.
    Backup(bool, String, bool),
    /// What a look for a newer release found: one and the lines to fetch it from, none, or why it failed.
    Checked(Result<Option<(Vec<usize>, crate::update::Release)>, &'static str>),
    /// Bytes of the download so far; then whether it is in the running one's place.
    Loaded(u64),
    Taken(Result<(), &'static str>),
    /// 匿名统计: the account, and whether a line took its count.
    Counted(String, bool),
    /// The newest release as the shared cache told the server (`GET /latest`): a hint to look for an update.
    Hint(String),
    /// The pictures of the window after the update are in (`news::fetch`): drawn again with them.
    Pictures,
    /// Of the battle with this id, the live one once it is over or a past one.
    Review(String, crate::review::Review),
    /// 录像回放: the battle to step through, or why it could not be opened.
    /// The replay with what the 设置 row says of it then.
    Replay(Result<(Playback, String), String>),
    /// The folder picked in 游戏目录.
    GameDir(std::path::PathBuf),
    /// 近7天 of an account: Some(None) when he played no random battle in seven days, None when there was no answer.
    Seven(String, Option<Option<crate::battle::Recent>>),
    /// 小本本's box was left with this typed: by account and name, and what it was for.
    Noted(String, String, Typed, String),
    /// 帮助和反馈: live typing sync, box closed with draft or Ctrl+Enter send, Esc canceled, or server reply arrived.
    FeedbackLive { seq: u64, text: String },
    FeedbackEdited { seq: u64, text: String, send: bool },
    FeedbackCanceled { seq: u64 },
    FeedbackDone(FeedbackReply),
}

/// What 小本本's box was opened for: a tag of the user's own, a new line (written in this battle), or line `n`.
#[derive(Debug)]
pub enum Typed {
    Tag,
    Add(radar_core::notes::Place),
    Edit(usize),
}

/// How many looks at the battle between two asks for /recent while 战绩 or 历史 is on show.
const RECENT_EVERY: u32 = 5;
/// How many looks between two asks for /latest: the shared cache tells it once a battle.
const LATEST_EVERY: u32 = 10;

/// Follows the server for as long as the window is there, one look a second; /recent every few looks while `recent`
/// says a page shows it.
pub(super) fn follow(port: u16, recent: &AtomicBool, account: &AtomicI64, post: impl Fn(News) -> bool) {
    let (mut shown, mut date, mut clock, mut n) = (String::new(), String::new(), f64::NAN, 0u32);
    let mut tag = String::new();
    let mut starts = crate::STARTS.load(Ordering::Acquire);
    let mut look = || {
        n += 1;
        // a new server (设置 changed) follows the same battle from its start: it is taken whole again, though it reads the same
        let now = crate::STARTS.load(Ordering::Acquire);
        if now != starts {
            tag.clear();
            (starts, shown, date, clock) = (now, String::new(), String::new(), f64::NAN);
        }
        if n.is_multiple_of(RECENT_EVERY) && recent.load(Ordering::Relaxed) {
            let acc = match account.load(Ordering::Relaxed) {
                id if id > 0 => Some(id),
                _ => None,
            };
            if !post(get_recent(port, acc)) {
                return false;
            }
        }
        if n.is_multiple_of(LATEST_EVERY)
            && let Some(v) = get::<String>(port, "/latest")
            && !post(News::Hint(v))
        {
            return false;
        }
        let Some((text, next_tag)) = ask_since(port, "GET /battle", &tag) else { return true };
        if !text.is_empty() && text != shown {
            let Ok(b) = serde_json::from_str::<Battle>(&text) else { return true };
            tag = next_tag;
            shown = text;
            if b.date_time != date {
                (date, clock) = (b.date_time.clone(), f64::NAN);
                return post(News::Battle(b, get(port, "/frames").unwrap_or_default())) && post(News::Swings(None, get(port, "/swings").unwrap_or_default()));
            }
            if !post(News::Update(b)) {
                return false;
            }
        } else if !text.is_empty() {
            tag = next_tag;
        }
        match get::<Frame>(port, "/live") {
            Some(f) if f.clock != clock => {
                clock = f.clock;
                post(News::Frame(f)) && post(News::Swings(None, get(port, "/swings").unwrap_or_default()))
            }
            _ => true,
        }
    };
    while look() {
        std::thread::sleep(Duration::from_secs(1));
    }
}
