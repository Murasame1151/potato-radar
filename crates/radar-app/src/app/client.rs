//! Talking to the server: one request at a time over a fresh connection (keep-alive for live polling), and the thread that follows the battle.
use crate::battle::{Battle, Frame, JointDisplay, Past, PlayerNow, Playback, Swing};
use crate::recent::{self, Answer};
use serde::de::DeserializeOwned;
use std::io::{BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::Duration;

/// The body of a 200 answer; None for anything else, or when the server is not there.
pub(super) fn ask(port: u16, request: &str) -> Option<String> {
    ask_since(port, request, "").map(|(body, _)| body)
}

/// A 304 keeps the previous lineup, but the live frame may still have changed.
fn ask_since(port: u16, request: &str, tag: &str) -> Option<(String, String)> {
    // long: the first /history after a battle decodes its replay
    ask_since_with(port, request, tag, Duration::from_secs(30))
}

fn parse_since(answer: Option<(String, String)>, tag: &str) -> Option<(String, String)> {
    let (head, body) = answer?;
    if head.starts_with("HTTP/1.1 304") && !tag.is_empty() {
        return Some((String::new(), String::new()));
    }
    let etag = head.lines().find_map(|l| l.strip_prefix("ETag: ")).unwrap_or_default();
    head.starts_with("HTTP/1.1 200").then(|| (body, etag.to_string()))
}

fn ask_since_with(port: u16, request: &str, tag: &str, wait: Duration) -> Option<(String, String)> {
    let condition = if tag.is_empty() { String::new() } else { format!("If-None-Match: {tag}\r\n") };
    parse_since(exchange(port, request, &condition, "", wait), tag)
}

/// One request and the (head, body) of its answer, waited for at most `wait`.
fn exchange(port: u16, request: &str, headers: &str, body: &str, wait: Duration) -> Option<(String, String)> {
    exchange_with(
        &|| crate::port_with_wait(port, crate::PORT_WAIT),
        request,
        headers,
        body,
        wait,
        &KEY_CACHE,
        &|| crate::STARTS.load(Ordering::Acquire),
        &read_local_key,
    )
}

fn exchange_with(
    resolve_port: &impl Fn() -> Option<u16>,
    request: &str,
    headers: &str,
    body: &str,
    wait: Duration,
    cache: &Mutex<KeyCache>,
    starts_now: &impl Fn() -> u64,
    read_key: &impl Fn() -> String,
) -> Option<(String, String)> {
    let deadline = std::time::Instant::now() + wait;
    if request.starts_with("GET ") {
        let port = resolve_port()?;
        return exchange_once(port, request, headers, body, None, deadline);
    }
    // Snapshot STARTS before waiting for port readiness so a concurrent restart cannot stamp an old key under a newer generation.
    let starts = starts_now();
    let port = resolve_port()?;
    let key = cached_local_key(cache, starts, read_key);
    let answer = exchange_once(port, request, headers, body, Some(&key), deadline)?;
    if answer.0.starts_with("HTTP/1.1 403") && std::time::Instant::now() < deadline {
        let retry_starts = starts_now();
        if let Some(retry_port) = resolve_port()
            && std::time::Instant::now() < deadline
            && let Some(fresh) = refresh_local_key(cache, retry_starts, &key, read_key)
        {
            return exchange_once(retry_port, request, headers, body, Some(&fresh), deadline);
        }
    }
    Some(answer)
}

fn exchange_once(port: u16, request: &str, headers: &str, body: &str, key: Option<&str>, deadline: std::time::Instant) -> Option<(String, String)> {
    let rem = deadline.checked_duration_since(std::time::Instant::now())?;
    if rem.is_zero() {
        return None;
    }
    let mut conn = TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], port)), rem.min(Duration::from_secs(1))).ok()?;
    let _ = conn.set_nodelay(true);
    let rem = deadline.checked_duration_since(std::time::Instant::now())?;
    if rem.is_zero() {
        return None;
    }
    conn.set_read_timeout(Some(rem)).ok()?;
    conn.set_write_timeout(Some(rem)).ok()?;
    // A POST is open to the app's own page only, known by its origin and the server's key of this run.
    let length = if body.is_empty() { String::new() } else { format!("Content-Length: {}\r\n", body.len()) };
    let key = key.map(|k| format!("{}: {k}\r\n", radar_cli::KEY_HEADER)).unwrap_or_default();
    let text = format!("{request} HTTP/1.1\r\n{headers}{length}{key}Host: 127.0.0.1\r\nOrigin: http://tauri.localhost\r\nConnection: close\r\n\r\n{body}");
    conn.write_all(text.as_bytes()).ok()?;
    let mut reader = BufReader::new(conn);
    let (head, body, _) = read_http_response(&mut reader).ok()?;
    Some((head, body))
}

struct KeyCache {
    starts: u64,
    key: Option<String>,
}

impl KeyCache {
    const fn new() -> Self {
        Self { starts: 0, key: None }
    }

    fn get(&mut self, starts: u64, read: impl FnOnce() -> String) -> String {
        if starts < self.starts {
            return read();
        }
        if self.starts != starts || self.key.is_none() {
            self.starts = starts;
            let val = read();
            self.key = (!val.is_empty()).then_some(val);
        }
        self.key.clone().unwrap_or_default()
    }

    fn refresh(&mut self, starts: u64, prev: &str, read: impl FnOnce() -> String) -> Option<String> {
        let val = read();
        if starts >= self.starts {
            self.starts = starts;
            self.key = (!val.is_empty()).then_some(val.clone());
        }
        (!val.is_empty() && val != prev).then_some(val)
    }
}

static KEY_CACHE: Mutex<KeyCache> = Mutex::new(KeyCache::new());

fn read_local_key() -> String {
    std::fs::read_to_string(radar_core::data::dir().join(radar_cli::KEY_FILE)).unwrap_or_default()
}

fn cached_local_key(cache: &Mutex<KeyCache>, starts: u64, read: impl FnOnce() -> String) -> String {
    cache.lock().unwrap_or_else(|e| e.into_inner()).get(starts, read)
}

fn refresh_local_key(cache: &Mutex<KeyCache>, starts: u64, prev: &str, read: impl FnOnce() -> String) -> Option<String> {
    cache.lock().unwrap_or_else(|e| e.into_inner()).refresh(starts, prev, read)
}

/// The key the server wrote at its start (`radar_cli::KEY_FILE`), cached per `STARTS` generation and refreshed on 403.
pub(super) fn local_key() -> String {
    cached_local_key(&KEY_CACHE, crate::STARTS.load(Ordering::Acquire), read_local_key)
}

const MAX_RESP_HEAD: usize = 1 << 16;
const MAX_RESP_BODY: usize = 64 << 20;

#[derive(Debug)]
enum ReadErr {
    Disconnect,
    Timeout,
    Bad,
}

fn read_bounded_head(reader: &mut BufReader<TcpStream>) -> Result<(String, Vec<u8>), ReadErr> {
    let mut got = Vec::new();
    let mut buf = [0u8; 4096];
    let (split, sep_len) = loop {
        if let Some(i) = got.windows(4).position(|w| w == b"\r\n\r\n") {
            break (i, 4);
        }
        if let Some(i) = got.windows(2).position(|w| w == b"\n\n") {
            break (i, 2);
        }
        if got.len() >= MAX_RESP_HEAD {
            return Err(ReadErr::Bad);
        }
        let allow = buf.len().min(MAX_RESP_HEAD + 1 - got.len());
        match reader.read(&mut buf[..allow]) {
            Ok(0) => return Err(ReadErr::Disconnect),
            Ok(n) => got.extend_from_slice(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) if matches!(e.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock) => {
                return Err(ReadErr::Timeout);
            }
            Err(_) => return Err(ReadErr::Disconnect),
        }
    };
    if split > MAX_RESP_HEAD {
        return Err(ReadErr::Bad);
    }
    let rest = got.split_off(split + sep_len);
    got.truncate(split);
    let head = String::from_utf8(got).map_err(|_| ReadErr::Bad)?;
    Ok((head, rest))
}

fn read_http_response(reader: &mut BufReader<TcpStream>) -> Result<(String, String, bool), ReadErr> {
    let (head, mut rest) = read_bounded_head(reader)?;
    let first = head.lines().next().unwrap_or_default();
    let Some(status) = first.split_whitespace().nth(1).and_then(|s| s.parse::<u16>().ok()) else {
        return Err(ReadErr::Bad);
    };
    let mut content_length: Option<usize> = None;
    let mut bad_cl = false;
    let mut has_te = false;
    let (mut saw_keep, mut saw_close) = (false, false);
    for l in head.lines().skip(1) {
        let Some((k, v)) = l.split_once(':') else { continue };
        let v = v.trim();
        if k.eq_ignore_ascii_case("content-length") {
            let parsed = (!v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
                .then(|| v.parse::<usize>().ok())
                .flatten();
            match (content_length, parsed) {
                (None, Some(n)) if n <= MAX_RESP_BODY => content_length = Some(n),
                (Some(prev), Some(n)) if prev == n => {}
                _ => bad_cl = true,
            }
        } else if k.eq_ignore_ascii_case("transfer-encoding") {
            has_te = true;
        } else if k.eq_ignore_ascii_case("connection") {
            for tok in v.split(',').map(str::trim) {
                if tok.eq_ignore_ascii_case("keep-alive") {
                    saw_keep = true;
                } else if tok.eq_ignore_ascii_case("close") {
                    saw_close = true;
                }
            }
        }
    }
    if bad_cl || has_te {
        return Err(ReadErr::Bad);
    }
    let is_1xx = (100..200).contains(&status);
    let mut keep_alive = !is_1xx && first.starts_with("HTTP/1.1 ") && saw_keep && !saw_close;
    let no_body = matches!(status, 204 | 304) || is_1xx;
    let body = if no_body {
        if content_length.is_some_and(|n| n != 0) || !rest.is_empty() {
            keep_alive = false;
        }
        String::new()
    } else if let Some(len) = content_length {
        if rest.len() > len {
            // Unexpected trailing bytes past Content-Length: close rather than desync.
            rest.truncate(len);
            keep_alive = false;
        }
        let mut buf = rest;
        if buf.len() < len {
            let have = buf.len();
            buf.resize(len, 0);
            if let Err(e) = reader.read_exact(&mut buf[have..len]) {
                return Err(if matches!(e.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock) {
                    ReadErr::Timeout
                } else {
                    ReadErr::Disconnect
                });
            }
        }
        String::from_utf8(buf).map_err(|_| ReadErr::Bad)?
    } else if keep_alive {
        // Cannot frame a body without Content-Length on a persistent socket.
        return Err(ReadErr::Bad);
    } else {
        if rest.len() > MAX_RESP_BODY {
            return Err(ReadErr::Bad);
        }
        let cap = (MAX_RESP_BODY - rest.len()).saturating_add(1) as u64;
        if let Err(e) = reader.take(cap).read_to_end(&mut rest) {
            return Err(if matches!(e.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock) {
                ReadErr::Timeout
            } else {
                ReadErr::Disconnect
            });
        }
        if rest.len() > MAX_RESP_BODY {
            return Err(ReadErr::Bad);
        }
        String::from_utf8(rest).map_err(|_| ReadErr::Bad)?
    };
    Ok((head, body, keep_alive))
}

/// Persistent HTTP/1.1 connection for idempotent GETs inside `PollState`.
struct KeepAliveConn {
    addr: Option<SocketAddr>,
    reader: Option<BufReader<TcpStream>>,
}

impl KeepAliveConn {
    fn new() -> Self {
        Self { addr: None, reader: None }
    }

    fn close(&mut self) {
        self.reader = None;
        self.addr = None;
    }

    fn get(&mut self, port: u16, request: &str, headers: &str, wait: Duration) -> Option<(String, String)> {
        let deadline = std::time::Instant::now() + wait;
        let resolved = crate::port_with_wait(port, crate::PORT_WAIT)?;
        let addr = SocketAddr::from(([127, 0, 0, 1], resolved));
        if self.addr != Some(addr) {
            self.close();
        }
        self.send_get(addr, request, headers, deadline)
    }

    fn send_get(&mut self, addr: SocketAddr, request: &str, headers: &str, deadline: std::time::Instant) -> Option<(String, String)> {
        let text = format!(
            "{request} HTTP/1.1\r\n{headers}Host: 127.0.0.1\r\nOrigin: http://tauri.localhost\r\nConnection: keep-alive\r\n\r\n"
        );
        for _ in 0..2 {
            let rem = deadline.checked_duration_since(std::time::Instant::now())?;
            if rem.is_zero() {
                return None;
            }
            let reused = self.reader.is_some();
            if !reused {
                let stream = TcpStream::connect_timeout(&addr, rem.min(Duration::from_secs(1))).ok()?;
                let _ = stream.set_nodelay(true);
                self.reader = Some(BufReader::new(stream));
                self.addr = Some(addr);
            }
            let rem = deadline.checked_duration_since(std::time::Instant::now())?;
            if rem.is_zero() {
                self.close();
                return None;
            }
            let reader = self.reader.as_mut().unwrap();
            let _ = reader.get_ref().set_read_timeout(Some(rem));
            let _ = reader.get_ref().set_write_timeout(Some(rem));
            if let Some(e) = reader.get_mut().write_all(text.as_bytes()).err() {
                self.close();
                if reused && !matches!(e.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock) {
                    continue;
                }
                return None;
            }
            match read_http_response(reader) {
                Ok((head, body, keep_alive)) => {
                    if !keep_alive {
                        self.close();
                    }
                    return Some((head, body));
                }
                Err(ReadErr::Disconnect) if reused => {
                    self.close();
                    continue;
                }
                Err(_) => {
                    self.close();
                    return None;
                }
            }
        }
        None
    }

    fn ask_since(&mut self, port: u16, request: &str, tag: &str, wait: Duration) -> Option<(String, String)> {
        let condition = if tag.is_empty() { String::new() } else { format!("If-None-Match: {tag}\r\n") };
        parse_since(self.get(port, request, &condition, wait), tag)
    }

    fn get_json<T: DeserializeOwned>(&mut self, port: u16, path: &str, wait: Duration) -> Option<T> {
        let (body, _) = self.ask_since(port, &format!("GET {path}"), "", wait)?;
        serde_json::from_str(&body).ok()
    }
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

/// 近7天 and on-demand per-ship division modes of one account, asked for when his row is opened (POST /recent7).
pub(super) fn seven(port: u16, id: String, ship_id: Option<String>, yuyuko: bool) -> News {
    // Yuyuko takes up to a minute at times, and the server tries again after a failure
    let payload = serde_json::json!({
        "id": id,
        "ship_id": ship_id,
        "yuyuko": yuyuko,
    })
    .to_string();
    let answer = exchange(port, "POST /recent7", "", &payload, Duration::from_secs(120));
    let answer: Option<serde_json::Value> = answer.filter(|(head, _)| head.starts_with("HTTP/1.1 200")).and_then(|(_, body)| serde_json::from_str(&body).ok());
    let recent = if yuyuko {
        answer
            .as_ref()
            .filter(|v| v.get("error").is_none())
            .and_then(|v| serde_json::from_value(v["recent"].clone()).ok())
    } else {
        None
    };
    let modes = answer.as_ref().and_then(|v| serde_json::from_value(v["ship_modes"].clone()).ok());
    News::Seven(id, recent, ship_id, modes)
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
    Battle(u64, Battle, Vec<Frame>),
    /// The same battle as more players' data landed.
    Update(u64, Battle),
    /// Independent J04 + D19 display revision, delivered outside clock-dedup.
    Joint(u64, JointDisplay),
    Frame(u64, Frame),
    History(Vec<Past>),
    Recent(Option<Answer>),
    Curve(String, Vec<(f64, f64)>),
    Pulls(String, Vec<radar_core::live::divisions::PlayerPull>),
    Did(String, Vec<PlayerNow>),
    /// Of the past battle with this id, or of the live one (tagged with its `STARTS` generation).
    Swings(Option<String>, u64, Vec<Swing>),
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
    /// 近7天 and per-ship division modes of an account.
    Seven(String, Option<Option<crate::battle::Recent>>, Option<String>, Option<crate::battle::ShipModes>),
    /// 小本本's box was left with this typed: by account and name, and what it was for.
    Noted(String, String, Typed, String),
    /// ApeRadar `WatchList.json` read in the background for 小本本's group picker.
    WatchList(Result<Vec<radar_core::notes::Group>, String>),
    /// 帮助和反馈: live typing sync, box closed with draft or Ctrl+Enter send, Esc canceled, or server reply arrived.
    FeedbackLive { seq: u64, text: String },
    FeedbackEdited { seq: u64, text: String, send: bool },
    FeedbackCanceled { seq: u64 },
    FeedbackDone(FeedbackReply),
    /// Background `layout.json` check result.
    Layout {
        epoch: u64,
        at: Option<std::time::SystemTime>,
        layout: Option<crate::view::Layout>,
    },
    /// Background friends-mod scan result for 设置.
    Friends {
        epoch: u64,
        game: Option<std::path::PathBuf>,
        streamer: bool,
        link: radar_core::streamer::Link,
        mod_in: bool,
        maybe_in: bool,
    },
    /// Events from the independent always-on-top mini window.
    Mini(super::mini_win::MiniEvent),
}

/// What 小本本's box was opened for: a tag of the user's own, a new line (written in this battle), or line `n`.
#[derive(Debug)]
pub enum Typed {
    Tag,
    Add(radar_core::notes::Place),
    Edit(usize),
    MapTag(usize),
}

/// How many looks at the battle between two asks for /recent while 战绩 or 历史 is on show.
const RECENT_EVERY: u32 = 5;
/// How many looks between two asks for /latest: the shared cache tells it once a battle.
const LATEST_EVERY: u32 = 10;
/// Read timeout for live polling requests (`/poll` and legacy fallback).
const POLL_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(serde::Deserialize)]
struct PollReply {
    cursor: String,
    reset: bool,
    battle: Option<Battle>,
    frames: Option<Vec<Frame>>,
    live: Option<Frame>,
    swings: Option<Vec<Swing>>,
    latest: Option<String>,
    #[serde(default)]
    joint: Option<JointDisplay>,
}

struct PollState {
    conn: KeepAliveConn,
    cursor: String,
    starts: u64,
    clock: Option<f64>,
    has_battle: bool,
    legacy: bool,
    n: u32,
    // Fallback state when talking to an older server that does not serve /poll.
    shown: String,
    date: String,
    tag: String,
}

impl PollState {
    fn new(starts: u64) -> Self {
        Self {
            conn: KeepAliveConn::new(),
            cursor: String::new(),
            starts,
            clock: None,
            has_battle: false,
            legacy: false,
            n: 0,
            shown: String::new(),
            date: String::new(),
            tag: String::new(),
        }
    }

    fn reset_for_server(&mut self, starts: u64) {
        self.conn.close();
        self.starts = starts;
        self.cursor.clear();
        self.clock = None;
        self.has_battle = false;
        self.legacy = false;
        self.shown.clear();
        self.date.clear();
        self.tag.clear();
    }

    fn poll_once(&mut self, port: u16, starts_now: &impl Fn() -> u64, post: &impl Fn(News) -> bool) -> bool {
        self.n = self.n.wrapping_add(1);
        let now = starts_now();
        if now != self.starts {
            self.reset_for_server(now);
        }
        if self.legacy {
            return self.legacy_poll_once(port, starts_now, post);
        }
        let headers = if self.cursor.is_empty() {
            String::new()
        } else {
            format!("X-Radar-Cursor: {}\r\n", self.cursor)
        };
        let starts = self.starts;
        let answer = self.conn.get(port, "GET /poll", &headers, POLL_TIMEOUT);
        let after = starts_now();
        if after != starts {
            self.reset_for_server(after);
            return true;
        }
        let Some((head, body)) = answer else { return true };
        if head.starts_with("HTTP/1.1 204") || head.starts_with("HTTP/1.1 404") {
            self.legacy = true;
            return self.legacy_poll_once(port, starts_now, post);
        }
        if !head.starts_with("HTTP/1.1 200") {
            return true;
        }
        let Ok(reply) = serde_json::from_str::<PollReply>(&body) else { return true };
        if reply.reset {
            let (Some(battle), Some(frames)) = (reply.battle, reply.frames) else { return true };
            let next_clock = frames.last().map(|f| f.clock);
            if !post(News::Battle(starts, battle, frames)) {
                return false;
            }
            self.has_battle = true;
            self.clock = next_clock;
        } else {
            if let Some(battle) = reply.battle {
                if !post(News::Update(starts, battle)) {
                    return false;
                }
                self.has_battle = true;
            }
            if let Some(frame) = reply.live
                && self.clock != Some(frame.clock)
            {
                self.clock = Some(frame.clock);
                if !post(News::Frame(starts, frame)) {
                    return false;
                }
            }
        }
        if let Some(j) = reply.joint
            && !post(News::Joint(starts, j))
        {
            return false;
        }
        if let Some(swings) = reply.swings
            && !post(News::Swings(None, starts, swings))
        {
            return false;
        }
        if self.n.is_multiple_of(LATEST_EVERY)
            && let Some(v) = reply.latest
            && !post(News::Hint(v))
        {
            return false;
        }
        self.cursor = reply.cursor;
        true
    }

    fn legacy_poll_once(&mut self, port: u16, starts_now: &impl Fn() -> u64, post: &impl Fn(News) -> bool) -> bool {
        if self.n.is_multiple_of(LATEST_EVERY) {
            let latest = self.conn.get_json::<String>(port, "/latest", POLL_TIMEOUT);
            let after = starts_now();
            if after != self.starts {
                self.reset_for_server(after);
                return true;
            }
            if let Some(v) = latest
                && !post(News::Hint(v))
            {
                return false;
            }
        }
        let Some((text, next_tag)) = self.conn.ask_since(port, "GET /battle", &self.tag, POLL_TIMEOUT) else { return true };
        let after = starts_now();
        if after != self.starts {
            self.reset_for_server(after);
            return true;
        }
        if !text.is_empty() && text != self.shown {
            let Ok(b) = serde_json::from_str::<Battle>(&text) else { return true };
            self.tag = next_tag;
            self.shown = text;
            self.has_battle = true;
            if b.date_time != self.date {
                self.date = b.date_time.clone();
                let frames: Vec<Frame> = self.conn.get_json(port, "/frames", POLL_TIMEOUT).unwrap_or_default();
                let swings: Vec<Swing> = self.conn.get_json(port, "/swings", POLL_TIMEOUT).unwrap_or_default();
                let after = starts_now();
                if after != self.starts {
                    self.reset_for_server(after);
                    return true;
                }
                self.clock = frames.last().map(|f| f.clock);
                return post(News::Battle(self.starts, b, frames)) && post(News::Swings(None, self.starts, swings));
            }
            if !post(News::Update(self.starts, b)) {
                return false;
            }
        } else if !text.is_empty() {
            self.tag = next_tag;
        }
        let live = self.conn.get_json::<Frame>(port, "/live", POLL_TIMEOUT);
        let after = starts_now();
        if after != self.starts {
            self.reset_for_server(after);
            return true;
        }
        match live {
            Some(f) if self.clock != Some(f.clock) => {
                self.clock = Some(f.clock);
                let swings: Vec<Swing> = self.conn.get_json(port, "/swings", POLL_TIMEOUT).unwrap_or_default();
                let after = starts_now();
                if after != self.starts {
                    self.reset_for_server(after);
                    return true;
                }
                post(News::Frame(self.starts, f)) && post(News::Swings(None, self.starts, swings))
            }
            _ => true,
        }
    }
}

type RecentJob = std::thread::JoinHandle<(u64, Option<i64>, News)>;

struct Follower {
    poll: PollState,
    recent_job: Option<RecentJob>,
}

impl Follower {
    fn new(starts: u64) -> Self {
        Self { poll: PollState::new(starts), recent_job: None }
    }

    fn step(
        &mut self,
        port: u16,
        recent: &AtomicBool,
        account: &AtomicI64,
        starts_now: &impl Fn() -> u64,
        post: &impl Fn(News) -> bool,
    ) -> bool {
        let cur_account = || match account.load(Ordering::Relaxed) {
            id if id > 0 => Some(id),
            _ => None,
        };
        if self.recent_job.as_ref().is_some_and(|h| h.is_finished()) {
            let job = self.recent_job.take().unwrap();
            if let Ok((job_starts, job_acc, news)) = job.join()
                && job_starts == starts_now()
                && job_acc == cur_account()
                && !post(news)
            {
                return false;
            }
        }
        if !self.poll.poll_once(port, starts_now, post) {
            return false;
        }
        if self.poll.n.is_multiple_of(RECENT_EVERY) && recent.load(Ordering::Relaxed) && self.recent_job.is_none() {
            let req_starts = starts_now();
            let req_acc = cur_account();
            self.recent_job = Some(std::thread::spawn(move || (req_starts, req_acc, get_recent(port, req_acc))));
        }
        true
    }
}

/// Follows the server for as long as the window is there, one look a second; /recent runs asynchronously every few
/// looks while `recent` says a page shows it.
pub(super) fn follow(port: u16, recent: &AtomicBool, account: &AtomicI64, post: impl Fn(News) -> bool) {
    let starts_now = || crate::STARTS.load(Ordering::Acquire);
    let mut follower = Follower::new(starts_now());
    while follower.step(port, recent, account, &starts_now, &post) {
        std::thread::sleep(Duration::from_secs(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufRead;
    use std::net::TcpListener;
    use std::sync::atomic::AtomicU64;
    use std::sync::Arc;

    fn fixture_battle() -> String {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ui/fixtures/battle-with-win.json");
        std::fs::read_to_string(path).unwrap()
    }

    fn fixture_frames() -> Vec<String> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ui/fixtures/live-watch-sample.jsonl");
        std::fs::read_to_string(path).unwrap().lines().take(3).map(str::to_string).collect()
    }

    fn read_http_request(conn: &mut TcpStream) -> (String, Vec<(String, String)>) {
        let _ = conn.set_read_timeout(Some(Duration::from_secs(2)));
        let (mut got, mut buf) = (Vec::new(), [0u8; 4096]);
        while !got.windows(4).any(|w| w == b"\r\n\r\n") {
            let Ok(n @ 1..) = conn.read(&mut buf) else { break };
            got.extend_from_slice(&buf[..n]);
        }
        let text = String::from_utf8_lossy(&got);
        let mut lines = text.lines();
        let first = lines.next().unwrap_or_default().to_string();
        let headers = lines
            .take_while(|l| !l.is_empty())
            .filter_map(|l| l.split_once(':'))
            .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
            .collect();
        (first, headers)
    }

    fn write_http(conn: &mut TcpStream, status: &str, body: &str) {
        let _ = conn.write_all(
            format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
                .as_bytes(),
        );
    }

    fn spawn_mock(
        handler: impl Fn(String, Vec<(String, String)>, TcpStream) + Send + Sync + 'static,
    ) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handler = Arc::new(handler);
        std::thread::spawn(move || {
            for mut conn in listener.incoming().flatten() {
                let (line, headers) = read_http_request(&mut conn);
                let h = handler.clone();
                std::thread::spawn(move || h(line, headers, conn));
            }
        });
        port
    }

    #[test]
    fn poll_ten_normal_ticks_make_ten_poll_requests_without_extra_latest() {
        let battle = fixture_battle();
        let frames = fixture_frames();
        let seen_paths = Arc::new(Mutex::new(Vec::<String>::new()));
        let paths_c = seen_paths.clone();
        let port = spawn_mock(move |line, headers, mut conn| {
            let path = line.split_whitespace().nth(1).unwrap_or_default().to_string();
            paths_c.lock().unwrap().push(path.clone());
            let cursor = headers.iter().find(|(k, _)| k == "x-radar-cursor").map(|(_, v)| v.as_str());
            let body = if cursor.is_none() {
                format!(
                    r#"{{"cursor":"1.1.1.1","reset":true,"battle":{battle},"frames":[{}],"live":null,"swings":[],"latest":"0.1.15"}}"#,
                    frames[0]
                )
            } else {
                r#"{"cursor":"1.1.1.1","reset":false,"battle":null,"frames":null,"live":null,"swings":null,"latest":"0.1.15"}"#.into()
            };
            write_http(&mut conn, "200 OK", &body);
        });

        let starts = || 1u64;
        let mut state = PollState::new(1);
        let events = Mutex::new(Vec::<&'static str>::new());
        for _ in 0..10 {
            assert!(state.poll_once(port, &starts, &|n| {
                let tag = match n {
                    News::Battle(1, _, _) => "battle",
                    News::Update(1, _) => "update",
                    News::Frame(1, _) => "frame",
                    News::Swings(None, 1, _) => "swings",
                    News::Hint(_) => "hint",
                    _ => "other",
                };
                events.lock().unwrap().push(tag);
                true
            }));
        }
        let paths = seen_paths.lock().unwrap().clone();
        assert_eq!(paths.len(), 10);
        assert!(paths.iter().all(|p| p == "/poll"), "{paths:?}");
        let ev = events.lock().unwrap().clone();
        assert_eq!(ev, vec!["battle", "swings", "hint"]);
    }

    #[test]
    fn poll_initial_frames_and_incremental_frame_do_not_duplicate_and_accept_zero_clock() {
        let battle = fixture_battle();
        let frames = fixture_frames();
        let f0_zero = frames[0].replacen("42.59773635864258", "0.0", 1);
        let f1 = frames[1].clone();
        let step = Arc::new(AtomicU64::new(0));
        let step_c = step.clone();
        let port = spawn_mock(move |_line, _headers, mut conn| {
            let n = step_c.fetch_add(1, Ordering::SeqCst);
            let body = match n {
                // First battle with no frames yet.
                0 => format!(r#"{{"cursor":"1.1.1.0","reset":true,"battle":{battle},"frames":[],"live":null,"swings":[],"latest":null}}"#),
                // First incremental frame has clock == 0.0: must be accepted!
                1 => format!(r#"{{"cursor":"1.1.1.1","reset":false,"battle":null,"frames":null,"live":{f0_zero},"swings":[],"latest":null}}"#),
                // Duplicate clock 0.0 must be skipped.
                2 => format!(r#"{{"cursor":"1.1.1.2","reset":false,"battle":null,"frames":null,"live":{f0_zero},"swings":[],"latest":null}}"#),
                // New incremental frame with later clock must arrive.
                _ => format!(r#"{{"cursor":"1.1.1.3","reset":false,"battle":null,"frames":null,"live":{f1},"swings":[],"latest":null}}"#),
            };
            write_http(&mut conn, "200 OK", &body);
        });

        let starts = || 1u64;
        let mut state = PollState::new(1);
        let clocks = Mutex::new(Vec::<f64>::new());
        for _ in 0..4 {
            assert!(state.poll_once(port, &starts, &|n| {
                if let News::Frame(1, f) = n {
                    clocks.lock().unwrap().push(f.clock);
                }
                true
            }));
        }
        let got = clocks.lock().unwrap().clone();
        assert_eq!(got.len(), 2, "{got:?}");
        assert_eq!(got[0], 0.0);
        assert!(got[1] > 60.0);
    }

    #[test]
    fn poll_corrupt_json_does_not_advance_cursor() {
        let battle = fixture_battle();
        let cursors = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
        let cursors_c = cursors.clone();
        let call = Arc::new(AtomicU64::new(0));
        let call_c = call.clone();
        let port = spawn_mock(move |_line, headers, mut conn| {
            let cur = headers.iter().find(|(k, _)| k == "x-radar-cursor").map(|(_, v)| v.clone());
            cursors_c.lock().unwrap().push(cur);
            let n = call_c.fetch_add(1, Ordering::SeqCst);
            let body = match n {
                0 => format!(r#"{{"cursor":"1.1.1.0","reset":true,"battle":{battle},"frames":[],"live":null,"swings":[],"latest":null}}"#),
                1 => "{not valid json".into(),
                _ => r#"{"cursor":"1.1.2.0","reset":false,"battle":null,"frames":null,"live":null,"swings":null,"latest":null}"#.into(),
            };
            write_http(&mut conn, "200 OK", &body);
        });

        let starts = || 1u64;
        let mut state = PollState::new(1);
        for _ in 0..3 {
            assert!(state.poll_once(port, &starts, &|_| true));
        }
        let seen = cursors.lock().unwrap().clone();
        assert_eq!(seen, vec![None, Some("1.1.1.0".into()), Some("1.1.1.0".into())]);
        assert_eq!(state.cursor, "1.1.2.0");
    }

    #[test]
    fn poll_server_restart_discards_stale_in_flight_reply() {
        let battle = fixture_battle();
        let starts_val = Arc::new(AtomicU64::new(1));
        let starts_in_server = starts_val.clone();
        let port = spawn_mock(move |_line, _headers, mut conn| {
            // Simulate server restart occurring while the HTTP request is in flight.
            starts_in_server.store(2, Ordering::SeqCst);
            let body = format!(r#"{{"cursor":"1.1.1.0","reset":true,"battle":{battle},"frames":[],"live":null,"swings":[],"latest":null}}"#);
            write_http(&mut conn, "200 OK", &body);
        });

        let starts_now = || starts_val.load(Ordering::SeqCst);
        let mut state = PollState::new(1);
        let posted = AtomicBool::new(false);
        assert!(state.poll_once(port, &starts_now, &|_| {
            posted.store(true, Ordering::SeqCst);
            true
        }));
        assert!(!posted.load(Ordering::SeqCst), "stale reply before server restart must be discarded");
        assert!(state.cursor.is_empty());
        assert_eq!(state.starts, 2);
    }

    #[test]
    fn poll_204_falls_back_to_legacy_while_500_and_drop_retry_poll() {
        let battle = fixture_battle();
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_c = seen.clone();
        let step = Arc::new(AtomicU64::new(0));
        let step_c = step.clone();
        let port = spawn_mock(move |line, _headers, mut conn| {
            let path = line.split_whitespace().nth(1).unwrap_or_default().to_string();
            seen_c.lock().unwrap().push(path.clone());
            if path == "/poll" {
                let n = step_c.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    // Simulate closed/timed-out connection (exchange returns None).
                    drop(conn);
                } else if n == 1 {
                    write_http(&mut conn, "500 Internal Server Error", "");
                } else {
                    write_http(&mut conn, "204 No Content", "");
                }
            } else if path == "/battle" {
                write_http(&mut conn, "200 OK", &battle);
            } else if path == "/frames" || path == "/swings" {
                write_http(&mut conn, "200 OK", "[]");
            } else {
                write_http(&mut conn, "204 No Content", "");
            }
        });

        let starts = || 1u64;
        let mut state = PollState::new(1);
        // Tick 1: dropped/timed-out connection must NOT switch to legacy.
        assert!(state.poll_once(port, &starts, &|_| true));
        assert!(!state.legacy);
        // Tick 2: 500 must NOT switch to legacy.
        assert!(state.poll_once(port, &starts, &|_| true));
        assert!(!state.legacy);
        // Tick 3: 204 switches to legacy and fetches /battle, /frames, /swings.
        let got_battle = AtomicBool::new(false);
        assert!(state.poll_once(port, &starts, &|n| {
            if matches!(n, News::Battle(1, _, _)) {
                got_battle.store(true, Ordering::SeqCst);
            }
            true
        }));
        assert!(state.legacy);
        assert!(got_battle.load(Ordering::SeqCst));
        let paths = seen.lock().unwrap().clone();
        assert_eq!(paths[0], "/poll");
        assert_eq!(paths[1], "/poll");
        assert_eq!(paths[2], "/poll");
        assert!(paths.iter().any(|p| p == "/battle"), "{paths:?}");
    }

    #[test]
    fn poll_keeps_running_while_recent_is_blocked_and_drops_stale_account() {
        let battle = fixture_battle();
        let (block_tx, block_rx) = std::sync::mpsc::channel::<()>();
        let block_rx = Arc::new(Mutex::new(block_rx));
        let (recent_entered_tx, recent_entered_rx) = std::sync::mpsc::channel::<()>();
        let recent_entered = Arc::new(Mutex::new(Some(recent_entered_tx)));
        let poll_count = Arc::new(AtomicU64::new(0));
        let poll_count_c = poll_count.clone();

        let port = spawn_mock(move |line, _headers, mut conn| {
            let path = line.split_whitespace().nth(1).unwrap_or_default().to_string();
            if path.starts_with("/recent") {
                if let Some(tx) = recent_entered.lock().unwrap().take() {
                    let _ = tx.send(());
                }
                let _ = block_rx.lock().unwrap().recv();
                let body = r#"{"summary":{"periods":{"today":null,"3d":null,"7d":null},"days":{},"verdicts":{}},"battles":{},"ships":{},"now":"2026-12-19T12:00:00","syncing":false}"#;
                write_http(&mut conn, "200 OK", body);
            } else {
                let n = poll_count_c.fetch_add(1, Ordering::SeqCst);
                let body = if n == 0 {
                    format!(r#"{{"cursor":"1.1.1.0","reset":true,"battle":{battle},"frames":[],"live":null,"swings":[],"latest":null}}"#)
                } else {
                    r#"{"cursor":"1.1.1.0","reset":false,"battle":null,"frames":null,"live":null,"swings":null,"latest":null}"#.into()
                };
                write_http(&mut conn, "200 OK", &body);
            }
        });

        let recent_on = AtomicBool::new(true);
        let account = AtomicI64::new(1001);
        let starts = || 1u64;
        let mut follower = Follower::new(1);
        let recent_posts = Mutex::new(0usize);

        // Run 5 ticks: tick 5 spawns async /recent for account 1001.
        for _ in 0..RECENT_EVERY {
            assert!(follower.step(port, &recent_on, &account, &starts, &|n| {
                if matches!(n, News::Recent(_)) {
                    *recent_posts.lock().unwrap() += 1;
                }
                true
            }));
        }
        recent_entered_rx.recv_timeout(Duration::from_secs(2)).expect("/recent should start asynchronously");

        // While /recent is blocked, live /poll continues unhindered.
        for _ in 0..3 {
            assert!(follower.step(port, &recent_on, &account, &starts, &|_| true));
        }
        assert_eq!(poll_count.load(Ordering::SeqCst), u64::from(RECENT_EVERY) + 3);

        // Switch account before /recent finishes: stale result for 1001 must be dropped.
        account.store(2002, Ordering::SeqCst);
        block_tx.send(()).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while follower.recent_job.as_ref().is_some_and(|h| !h.is_finished()) && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(follower.step(port, &recent_on, &account, &starts, &|n| {
            if matches!(n, News::Recent(_)) {
                *recent_posts.lock().unwrap() += 1;
            }
            true
        }));
        assert_eq!(*recent_posts.lock().unwrap(), 0, "stale /recent response after account switch must be dropped");
    }

    #[test]
    fn local_key_cache_reuses_until_gen_bump_or_403() {
        let reads = AtomicU64::new(0);
        let disk_key = Mutex::new(String::new());
        let cache = Mutex::new(KeyCache::new());
        let read = || {
            reads.fetch_add(1, Ordering::SeqCst);
            disk_key.lock().unwrap().clone()
        };

        // Empty reads are not cached.
        assert_eq!(cached_local_key(&cache, 1, read), "");
        assert_eq!(reads.load(Ordering::SeqCst), 1);
        *disk_key.lock().unwrap() = "key-1".into();
        assert_eq!(cached_local_key(&cache, 1, read), "key-1");
        assert_eq!(cached_local_key(&cache, 1, read), "key-1");
        assert_eq!(reads.load(Ordering::SeqCst), 2);

        // Generation bump refreshes from disk.
        *disk_key.lock().unwrap() = "key-2".into();
        assert_eq!(cached_local_key(&cache, 2, read), "key-2");
        assert_eq!(reads.load(Ordering::SeqCst), 3);

        // 403 invalidates, re-reads once, and retries once only when the key changed.
        let seen_keys = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_c = seen_keys.clone();
        let port = spawn_mock(move |_line, headers, mut conn| {
            let key = headers.iter().find(|(k, _)| k == "x-radar-key").map(|(_, v)| v.clone()).unwrap_or_default();
            seen_c.lock().unwrap().push(key.clone());
            if key == "key-3" {
                write_http(&mut conn, "200 OK", "ok");
            } else {
                write_http(&mut conn, "403 Forbidden", "");
            }
        });
        let starts = || 2u64;
        let resolve = || Some(port);
        // Same key on disk -> no retry.
        let (head, _) = exchange_with(&resolve, "POST /refresh", "", "", POLL_TIMEOUT, &cache, &starts, &read).unwrap();
        assert!(head.starts_with("HTTP/1.1 403"));
        assert_eq!(reads.load(Ordering::SeqCst), 4);
        assert_eq!(seen_keys.lock().unwrap().as_slice(), ["key-2"]);

        // Updated key on disk -> retries once with key-3 and succeeds.
        *disk_key.lock().unwrap() = "key-3".into();
        let (head, body) = exchange_with(&resolve, "POST /refresh", "", "", POLL_TIMEOUT, &cache, &starts, &read).unwrap();
        assert!(head.starts_with("HTTP/1.1 200"));
        assert_eq!(body, "ok");
        assert_eq!(reads.load(Ordering::SeqCst), 5);
        assert_eq!(seen_keys.lock().unwrap().as_slice(), ["key-2", "key-2", "key-3"]);
    }

    #[test]
    fn get_requests_omit_key_header_and_do_not_poison_key_cache() {
        let seen_key_headers = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
        let seen_c = seen_key_headers.clone();
        let port = spawn_mock(move |_line, headers, mut conn| {
            let key = headers.iter().find(|(k, _)| k == "x-radar-key").map(|(_, v)| v.clone());
            seen_c.lock().unwrap().push(key);
            write_http(&mut conn, "200 OK", "ok");
        });

        let reads = AtomicU64::new(0);
        let disk_key = Mutex::new("old-key".to_string());
        let cache = Mutex::new(KeyCache::new());
        let read = || {
            reads.fetch_add(1, Ordering::SeqCst);
            disk_key.lock().unwrap().clone()
        };
        let starts = || 2u64;
        let resolve = || {
            // Simulate server writing its fresh key before reporting its port.
            *disk_key.lock().unwrap() = "new-key".into();
            Some(port)
        };

        let (head, body) = exchange_with(&resolve, "GET /history", "", "", POLL_TIMEOUT, &cache, &starts, &read).unwrap();
        assert!(head.starts_with("HTTP/1.1 200"));
        assert_eq!(body, "ok");
        assert_eq!(reads.load(Ordering::SeqCst), 0, "GET must not read or cache local-api.key");

        let mut ka = KeepAliveConn::new();
        let (head, body) = ka.get(port, "GET /poll", "", POLL_TIMEOUT).unwrap();
        assert!(head.starts_with("HTTP/1.1 200"));
        assert_eq!(body, "ok");

        assert_eq!(*seen_key_headers.lock().unwrap(), vec![None, None], "GET requests must not send X-Radar-Key");
        assert_eq!(cached_local_key(&cache, 2, read), "new-key", "KEY_CACHE must remain unpoisoned for subsequent layout/POST key reads");
        assert_eq!(reads.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn post_resolves_port_before_reading_key_and_snapshots_starts_before_wait() {
        // 1. POST waits for port resolution before reading local-api.key, so it reads the new server's key on first try.
        let seen_keys = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_c = seen_keys.clone();
        let port = spawn_mock(move |_line, headers, mut conn| {
            let key = headers.iter().find(|(k, _)| k == "x-radar-key").map(|(_, v)| v.clone()).unwrap_or_default();
            seen_c.lock().unwrap().push(key.clone());
            if key == "key-2" || key == "key-1" {
                write_http(&mut conn, "200 OK", "ok");
            } else {
                write_http(&mut conn, "403 Forbidden", "");
            }
        });

        let reads = AtomicU64::new(0);
        let disk_key = Mutex::new("key-1".to_string());
        let cache = Mutex::new(KeyCache::new());
        let read = || {
            reads.fetch_add(1, Ordering::SeqCst);
            disk_key.lock().unwrap().clone()
        };
        let starts = || 2u64;
        let resolve_ready = || {
            *disk_key.lock().unwrap() = "key-2".into();
            Some(port)
        };
        let (head, body) = exchange_with(&resolve_ready, "POST /refresh", "", "", POLL_TIMEOUT, &cache, &starts, &read).unwrap();
        assert!(head.starts_with("HTTP/1.1 200"));
        assert_eq!(body, "ok");
        assert_eq!(reads.load(Ordering::SeqCst), 1);
        assert_eq!(seen_keys.lock().unwrap().as_slice(), ["key-2"]);
        assert_eq!(cached_local_key(&cache, 2, read), "key-2");
        assert_eq!(reads.load(Ordering::SeqCst), 1);

        // 2. If port resolution returns None, key is never read or cached.
        let empty_cache = Mutex::new(KeyCache::new());
        let no_reads = AtomicU64::new(0);
        assert!(exchange_with(&|| None, "POST /refresh", "", "", POLL_TIMEOUT, &empty_cache, &|| 1, &|| {
            no_reads.fetch_add(1, Ordering::SeqCst);
            "stale".into()
        })
        .is_none());
        assert_eq!(no_reads.load(Ordering::SeqCst), 0);

        // 3. Concurrent restart bumping STARTS during port_with_wait must not stamp the prior server's key under the newer generation.
        let race_cache = Mutex::new(KeyCache::new());
        let race_starts = AtomicU64::new(1);
        let race_disk = Mutex::new("key-1".to_string());
        let race_reads = AtomicU64::new(0);
        let race_read = || {
            race_reads.fetch_add(1, Ordering::SeqCst);
            race_disk.lock().unwrap().clone()
        };
        let race_resolve = || {
            // Restart starts after STARTS=1 was snapshotted, before server 2 writes key-2.
            race_starts.store(2, Ordering::SeqCst);
            Some(port)
        };
        let (head, _) = exchange_with(
            &race_resolve,
            "POST /refresh",
            "",
            "",
            POLL_TIMEOUT,
            &race_cache,
            &|| race_starts.load(Ordering::SeqCst),
            &race_read,
        )
        .unwrap();
        assert!(head.starts_with("HTTP/1.1 200"));
        // Server 2 now writes key-2; gen 2 lookup must miss gen 1's cached key and read key-2.
        *race_disk.lock().unwrap() = "key-2".into();
        assert_eq!(cached_local_key(&race_cache, 2, race_read), "key-2");
        assert_eq!(race_reads.load(Ordering::SeqCst), 2);

        // 4. A lagging older generation must not downgrade an already-cached newer generation.
        assert_eq!(cached_local_key(&race_cache, 1, || "lagging-key".into()), "lagging-key");
        assert_eq!(cached_local_key(&race_cache, 2, race_read), "key-2");
        assert_eq!(race_reads.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn post_403_retry_resolves_port_and_snapshots_starts_before_refresh() {
        let port = spawn_mock(move |_line, headers, mut conn| {
            let key = headers.iter().find(|(k, _)| k == "x-radar-key").map(|(_, v)| v.clone()).unwrap_or_default();
            if key == "key-2" {
                write_http(&mut conn, "200 OK", "retried");
            } else {
                write_http(&mut conn, "403 Forbidden", "");
            }
        });

        let cache = Mutex::new(KeyCache::new());
        let starts = AtomicU64::new(1);
        let disk_key = Mutex::new("key-1".to_string());
        let calls = AtomicU64::new(0);
        let read = || disk_key.lock().unwrap().clone();
        // Seed gen 1 with stale key-1.
        assert_eq!(cached_local_key(&cache, 1, read), "key-1");

        let resolve = || {
            let n = calls.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                // First attempt runs under gen 1; before retry begins, server 2 starts.
                starts.store(2, Ordering::SeqCst);
            } else {
                // Retry waits for server 2's key-2, while a concurrent restart bumps STARTS to 3 before key-3 exists.
                *disk_key.lock().unwrap() = "key-2".into();
                starts.store(3, Ordering::SeqCst);
            }
            Some(port)
        };
        let (head, body) = exchange_with(
            &resolve,
            "POST /refresh",
            "",
            "",
            POLL_TIMEOUT,
            &cache,
            &|| starts.load(Ordering::SeqCst),
            &read,
        )
        .unwrap();
        assert!(head.starts_with("HTTP/1.1 200"));
        assert_eq!(body, "retried");
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        // Server 3 now writes key-3; gen 3 must not be poisoned by key-2 from retry_starts == 2.
        *disk_key.lock().unwrap() = "key-3".into();
        assert_eq!(cached_local_key(&cache, 3, read), "key-3");
    }

    #[test]
    fn poll_reuses_keep_alive_connection_and_reconnects_after_drop() {
        let battle = fixture_battle();
        let accepts = Arc::new(AtomicU64::new(0));
        let reqs = Arc::new(AtomicU64::new(0));
        let cursors = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (accepts_c, reqs_c, cursors_c) = (accepts.clone(), reqs.clone(), cursors.clone());
        std::thread::spawn(move || {
            for conn in listener.incoming().flatten() {
                let conn_no = accepts_c.fetch_add(1, Ordering::SeqCst);
                let mut reader = BufReader::new(conn);
                loop {
                    let mut head = String::new();
                    let mut line = String::new();
                    let mut eof = false;
                    loop {
                        line.clear();
                        match reader.read_line(&mut line) {
                            Ok(0) | Err(_) => {
                                eof = true;
                                break;
                            }
                            Ok(_) if line == "\r\n" || line == "\n" => break,
                            Ok(_) => head.push_str(&line),
                        }
                    }
                    if eof {
                        break;
                    }
                    let cur = head
                        .lines()
                        .skip(1)
                        .filter_map(|l| l.split_once(':'))
                        .find(|(k, _)| k.eq_ignore_ascii_case("x-radar-cursor"))
                        .map(|(_, v)| v.trim().to_string());
                    cursors_c.lock().unwrap().push(cur);
                    let n = reqs_c.fetch_add(1, Ordering::SeqCst);
                    let body = if n == 0 {
                        format!(r#"{{"cursor":"1.1.1.0","reset":true,"battle":{battle},"frames":[],"live":null,"swings":[],"latest":null}}"#)
                    } else {
                        format!(r#"{{"cursor":"1.1.1.{n}","reset":false,"battle":null,"frames":null,"live":null,"swings":null,"latest":null}}"#)
                    };
                    let reply = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{body}",
                        body.len()
                    );
                    if reader.get_mut().write_all(reply.as_bytes()).is_err() {
                        break;
                    }
                    // Drop the first connection after serving 3 requests to force a transparent reconnect.
                    if conn_no == 0 && n == 2 {
                        break;
                    }
                }
            }
        });

        let starts = || 1u64;
        let mut state = PollState::new(1);
        for _ in 0..4 {
            assert!(state.poll_once(port, &starts, &|_| true));
        }
        assert_eq!(accepts.load(Ordering::SeqCst), 2, "first 3 polls reuse 1 conn, 4th reconnects cleanly");
        assert_eq!(state.cursor, "1.1.1.3");
        assert_eq!(
            *cursors.lock().unwrap(),
            vec![None, Some("1.1.1.0".into()), Some("1.1.1.1".into()), Some("1.1.1.2".into())]
        );

        // Connection: close without Content-Length reads body until EOF.
        let eof_port = spawn_mock(|_line, _headers, mut conn| {
            let _ = conn.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nhello-eof");
        });
        let mut ka = KeepAliveConn::new();
        let (head, body) = ka.get(eof_port, "GET /raw", "", POLL_TIMEOUT).unwrap();
        assert!(head.starts_with("HTTP/1.1 200"));
        assert_eq!(body, "hello-eof");
        assert!(ka.reader.is_none());
    }

    #[test]
    fn read_http_response_rejects_oversized_te_and_1xx_desync() {
        let feed = |bytes: &'static [u8]| {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let handle = std::thread::spawn(move || {
                if let Ok((mut s, _)) = listener.accept() {
                    let _ = s.write_all(bytes);
                }
            });
            let client = TcpStream::connect(addr).unwrap();
            client.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let res = read_http_response(&mut BufReader::new(client));
            let _ = handle.join();
            res
        };
        assert!(matches!(feed(b"HTTP/1.1 200 OK\r\nContent-Length: 18446744073709551615\r\nConnection: keep-alive\r\n\r\n"), Err(ReadErr::Bad)));
        assert!(matches!(feed(b"HTTP/1.1 200 OK\r\nContent-Length: 67108865\r\nConnection: close\r\n\r\n"), Err(ReadErr::Bad)));
        assert!(matches!(feed(b"HTTP/1.1 200 OK\r\nContent-Length: +5\r\nConnection: close\r\n\r\nhello"), Err(ReadErr::Bad)));
        assert!(matches!(feed(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n5\r\nhello\r\n0\r\n\r\n"), Err(ReadErr::Bad)));

        let (_, _, keep) = feed(b"HTTP/1.1 100 Continue\r\nConnection: keep-alive\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok").unwrap();
        assert!(!keep, "1xx must never stay keep-alive and desync following response");

        // Unterminated header exceeding MAX_RESP_HEAD is rejected without unbounded growth.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            if let Ok((mut s, _)) = listener.accept() {
                let chunk = vec![b'a'; 8192];
                for _ in 0..16 {
                    if s.write_all(&chunk).is_err() {
                        break;
                    }
                }
            }
        });
        let client = TcpStream::connect(addr).unwrap();
        client.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        assert!(matches!(read_http_response(&mut BufReader::new(client)), Err(ReadErr::Bad)));
        let _ = handle.join();
    }

    #[test]
    fn poll_and_legacy_tag_live_news_with_starts_generation() {
        let battle = fixture_battle();
        let frames = fixture_frames();
        let step = Arc::new(AtomicU64::new(0));
        let step_c = step.clone();
        let joint = r#"{"rev":3,"active":true,"lib_id":"m","p":0.6,"opening":0.55,"five":0.58,"has_credit":false,"curve":[],"damage_est":[],"d19_stop":null}"#;
        let port = spawn_mock(move |line, _headers, mut conn| {
            let path = line.split_whitespace().nth(1).unwrap_or_default().to_string();
            if path == "/poll" {
                let n = step_c.fetch_add(1, Ordering::SeqCst);
                let body = match n {
                    0 => format!(r#"{{"cursor":"1","reset":true,"battle":{battle},"frames":[],"live":null,"swings":[],"latest":null,"joint":{joint}}}"#),
                    1 => format!(r#"{{"cursor":"2","reset":false,"battle":{battle},"frames":null,"live":{},"swings":[],"latest":null,"joint":{joint}}}"#, frames[0]),
                    _ => {
                        write_http(&mut conn, "204 No Content", "");
                        return;
                    }
                };
                write_http(&mut conn, "200 OK", &body);
            } else if path == "/battle" {
                write_http(&mut conn, "200 OK", &battle);
            } else if path == "/frames" || path == "/swings" {
                write_http(&mut conn, "200 OK", "[]");
            } else if path == "/live" {
                write_http(&mut conn, "200 OK", &frames[1]);
            } else {
                write_http(&mut conn, "204 No Content", "");
            }
        });

        let starts_val = AtomicU64::new(5);
        let starts_now = || starts_val.load(Ordering::SeqCst);
        let mut state = PollState::new(5);
        let seen = Mutex::new(Vec::<(&'static str, u64)>::new());
        let record = |n: News| {
            let tag = match n {
                News::Battle(g, _, _) => ("battle", g),
                News::Update(g, _) => ("update", g),
                News::Frame(g, _) => ("frame", g),
                News::Joint(g, _) => ("joint", g),
                News::Swings(None, g, _) => ("swings", g),
                _ => return true,
            };
            seen.lock().unwrap().push(tag);
            true
        };
        assert!(state.poll_once(port, &starts_now, &record));
        assert!(state.poll_once(port, &starts_now, &record));
        // Advance generation and fall back to legacy polling: every live News carries generation 6.
        starts_val.store(6, Ordering::SeqCst);
        assert!(state.poll_once(port, &starts_now, &record));
        assert!(state.poll_once(port, &starts_now, &record));
        let got = seen.lock().unwrap().clone();
        assert_eq!(
            got,
            vec![
                ("battle", 5),
                ("joint", 5),
                ("swings", 5),
                ("update", 5),
                ("frame", 5),
                ("joint", 5),
                ("swings", 5),
                ("battle", 6),
                ("swings", 6),
                ("frame", 6),
                ("swings", 6),
            ]
        );
    }
}
