//! Just enough HTTP for the UI on the same machine: GETs with JSON bodies, read by the app and its layout page (no other
//! web page: no CORS, and a request for another host name is refused), and a few POSTs.
use crate::serve::Served;
use radar_core::live;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

/// Pages allowed to change something here: the app's window only. Any web page can send a POST to 127.0.0.1, but
/// the browser always names the page it came from.
const ORIGINS: [&str; 1] = ["http://tauri.localhost"];

/// In the data folder: this run's key (`key`), which every POST carries in `KEY_HEADER`. Any process on the machine,
/// another Windows user's too, can name the app's window as its origin; only this user's can read the file.
pub const KEY_FILE: &str = "local-api.key";
/// Scoped key for the browser-based `/layout` editor (valid only for `POST /layout.json`).
pub const LAYOUT_KEY_FILE: &str = "local-layout.key";
pub const KEY_HEADER: &str = "X-Radar-Key";

fn random_key() -> String {
    let mut b = [0u8; 16];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut b).expect("the system's randomness");
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// A new random key every run of the server.
pub(crate) fn key() -> &'static str {
    static KEY: OnceLock<String> = OnceLock::new();
    KEY.get_or_init(random_key)
}

/// A separate per-run key scoped strictly to `POST /layout.json` from the browser layout page.
pub(crate) fn layout_key() -> &'static str {
    static LAYOUT_KEY: OnceLock<String> = OnceLock::new();
    LAYOUT_KEY.get_or_init(random_key)
}

fn eq_key(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// A request for this machine by name: after DNS rebinding a web page asks as its own origin, under its own host name.
/// None (no Host) is a program, not a browser.
fn local_host(head: &str) -> bool {
    headers(head, "host").all(|h| matches!(h.split_once(':').map_or(h, |(name, _)| name), "127.0.0.1" | "localhost"))
}

const MAX_HEAD: usize = 1 << 16;
const MAX_BODY: usize = 1 << 16;
const HEAD_DEADLINE: Duration = Duration::from_secs(2);
const BODY_DEADLINE: Duration = Duration::from_secs(5);
const MAX_KEEPALIVE_CONNS: usize = 16;
const MAX_KEEPALIVE_REQS: usize = 600;
const KEEPALIVE_IDLE: Duration = Duration::from_secs(5);
const KEEPALIVE_HEAD: &str = "Cache-Control: no-store\r\nConnection: keep-alive\r\nKeep-Alive: timeout=5, max=600\r\n";
const CLOSE_HEAD: &str = "Cache-Control: no-store\r\nConnection: close\r\n";

struct ConnGuard(Arc<AtomicUsize>);

impl Drop for ConnGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

struct BattleMeta {
    version: u128,
    previous: Option<String>,
}

enum Next {
    Done,
    KeepAlive(Vec<u8>),
}

enum Head {
    Ok(String, Vec<u8>),
    Empty,
    TooLarge,
    Timeout,
    Bad,
}

enum Body {
    Ok(String),
    TooLarge,
    Timeout,
    Bad,
}

/// The head of a request, starting from any pipelined bytes in `pending`, read until its blank line (a browser's
/// passes 8 KiB with the cookies other 127.0.0.1 services set), and the bytes of the body/next request read with it.
/// Incomplete, timed-out, or oversized heads are rejected.
fn read_head(conn: &mut TcpStream, pending: &mut Vec<u8>) -> Head {
    let (mut got, mut buf) = (std::mem::take(pending), [0u8; 8192]);
    let mut deadline: Option<Instant> = None;
    let split = loop {
        if let Some(i) = got.windows(4).position(|w| w == b"\r\n\r\n") {
            let end = i + 4;
            if end > MAX_HEAD {
                return Head::TooLarge;
            }
            break end;
        }
        if got.len() >= MAX_HEAD {
            return Head::TooLarge;
        }
        if !got.is_empty() {
            let limit = *deadline.get_or_insert_with(|| Instant::now() + HEAD_DEADLINE);
            let Some(rem) = limit.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()) else {
                return Head::Timeout;
            };
            let next_timeout = conn.read_timeout().ok().flatten().map_or(rem, |cur| cur.min(rem));
            let _ = conn.set_read_timeout(Some(next_timeout));
        }
        let n = match conn.read(&mut buf) {
            Ok(n @ 1..) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
                return if got.is_empty() { Head::Empty } else { Head::Timeout };
            }
            _ if got.is_empty() => return Head::Empty,
            _ => return Head::Bad,
        };
        if deadline.is_some_and(|d| Instant::now() > d) {
            return Head::Timeout;
        }
        got.extend_from_slice(&buf[..n]);
    };
    let rest = got.split_off(split);
    // the head alone is text for sure: a body may stop in the middle of a character
    match String::from_utf8(got) {
        Ok(head) => Head::Ok(head, rest),
        Err(_) => Head::Bad,
    }
}

fn wants_keep_alive(head: &str) -> bool {
    let line = head.lines().next().unwrap_or_default();
    if !line.ends_with(" HTTP/1.1") {
        return false;
    }
    if headers(head, "transfer-encoding").next().is_some() {
        return false;
    }
    let mut cl = headers(head, "content-length");
    if let Some(v) = cl.next() {
        if v.parse::<usize>().ok() != Some(0) || cl.next().is_some() {
            return false;
        }
    }
    let (mut saw_keep, mut saw_close) = (false, false);
    for val in headers(head, "connection") {
        for tok in val.split(',').map(str::trim) {
            if tok.eq_ignore_ascii_case("keep-alive") {
                saw_keep = true;
            } else if tok.eq_ignore_ascii_case("close") {
                saw_close = true;
            }
        }
    }
    saw_keep && !saw_close
}

/// where it reads and saves the layout.
const LAYOUT_PAGE: &str = include_str!("layout.html");
pub(crate) const LAYOUT: &str = "/layout.json";
const GUIDE: [(&str, &[u8]); 2] = [("/layout/old.png", include_bytes!("guide/old.png")), ("/layout/now.png", include_bytes!("guide/now.png"))];

/// The values of header `name` in a request's head.
fn headers<'a>(head: &'a str, name: &'a str) -> impl Iterator<Item = &'a str> {
    head.lines().skip(1).take_while(|l| !l.is_empty()).filter_map(|l| l.split_once(':')).filter(move |(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.trim())
}

/// The single value of header `name`; returns None when absent or duplicated.
fn single_header<'a>(head: &'a str, name: &'a str) -> Option<&'a str> {
    let mut it = headers(head, name);
    let first = it.next()?;
    it.next().is_none().then_some(first)
}

/// (method, path, whether the Origin header is one of `ORIGINS`) of a request's head.
fn parse_request(head: &str) -> (&str, &str, bool) {
    let mut first = head.lines().next().unwrap_or_default().split_whitespace();
    (first.next().unwrap_or_default(), first.next().unwrap_or_default(), single_header(head, "origin").is_some_and(|o| ORIGINS.contains(&o)))
}

/// Cursor for `GET /poll`, carried back in `X-Radar-Cursor`.
const CURSOR_HEADER: &str = "X-Radar-Cursor";
const MAX_CURSOR_LEN: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Cursor {
    server: u128,
    generation: u64,
    version: u128,
    live: usize,
    joint_rev: u64,
}

impl Cursor {
    fn parse(raw: &str) -> Option<Self> {
        if raw.is_empty() || raw.len() > MAX_CURSOR_LEN {
            return None;
        }
        let mut parts = raw.split('.');
        let server = parts.next()?.parse().ok()?;
        let generation = parts.next()?.parse().ok()?;
        let version = parts.next()?.parse().ok()?;
        let live = parts.next()?.parse().ok()?;
        let joint_rev = match parts.next() {
            Some(v) => v.parse().ok()?,
            None => 0,
        };
        if parts.next().is_some() {
            return None;
        }
        Some(Self { server, generation, version, live, joint_rev })
    }

    fn format(self) -> String {
        format!("{}.{}.{}.{}.{}", self.server, self.generation, self.version, self.live, self.joint_rev)
    }
}

fn observe_battle(battle: &str, previous: &mut Option<String>, version: &mut u128) {
    if previous.as_deref() != Some(battle) {
        match previous {
            Some(prev) => {
                prev.clear();
                prev.push_str(battle);
            }
            None => *previous = Some(battle.to_owned()),
        }
        *version = version.wrapping_add(1).max(1);
    }
}

fn encode_poll(
    cursor: Cursor,
    reset: bool,
    battle: Option<&str>,
    frames: Option<&str>,
    live: Option<&str>,
    swings: Option<&str>,
    latest: Option<&str>,
    joint: Option<&crate::joint::JointDisplay>,
) -> String {
    let cursor = serde_json::to_string(&cursor.format()).unwrap_or_else(|_| "\"\"".into());
    let battle = battle.unwrap_or("null");
    let frames = frames.unwrap_or("null");
    let live = live.unwrap_or("null");
    let swings = swings.unwrap_or("null");
    let latest_json = latest.and_then(|v| serde_json::to_string(v).ok());
    let latest = latest_json.as_deref().unwrap_or("null");
    let joint_json = joint.and_then(|v| serde_json::to_string(v).ok());
    let joint = joint_json.as_deref().unwrap_or("null");
    format!(
        "{{\"cursor\":{cursor},\"reset\":{reset},\"battle\":{battle},\"frames\":{frames},\"live\":{live},\"swings\":{swings},\"latest\":{latest},\"joint\":{joint}}}"
    )
}

fn swings_json(state: &Mutex<Served>, key: (u64, u64, usize), frames: Vec<live::swings::Frame>) -> Option<Arc<str>> {
    let encoded: Arc<str> = serde_json::to_string(&live::swings::swings(&frames)).ok()?.into();
    let mut s = state.lock().unwrap();
    if (s.generation, s.frames_gen, s.frames.len()) == key {
        s.swings_cache = Some((key, encoded.clone()));
    }
    Some(encoded)
}

fn cached_swings(s: &Served) -> Result<Arc<str>, ((u64, u64, usize), Vec<live::swings::Frame>)> {
    let key = (s.generation, s.frames_gen, s.frames.len());
    if let Some((k, cached)) = &s.swings_cache {
        if *k == key {
            return Ok(cached.clone());
        }
    }
    Err((key, s.frames.clone()))
}

/// Work a POST asks for that takes seconds (a backup): it runs on a thread of its own, which answers with the JSON it returns.
pub(crate) type Job = Box<dyn FnOnce() -> String + Send>;

const HISTORY_QUEUE: usize = 32;
const RECENT_QUEUE: usize = 2;

struct SlowGet {
    conn: TcpStream,
    path: String,
}

fn reply_json(conn: &mut TcpStream, body: Option<String>, etag: &str, keep_alive: bool) -> bool {
    let head = if keep_alive { KEEPALIVE_HEAD } else { CLOSE_HEAD };
    let reply = match body {
        Some(b) => format!("HTTP/1.1 200 OK\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\n{etag}{head}\r\n{b}", b.len()),
        None => format!("HTTP/1.1 204 No Content\r\n{head}\r\n"),
    };
    conn.write_all(reply.as_bytes()).is_ok()
}

fn reply_busy(conn: &mut TcpStream) {
    let _ = conn.write_all(b"HTTP/1.1 503 Service Unavailable\r\nRetry-After: 1\r\nContent-Length: 0\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n");
}

/// What follows the head of a request whose first bytes are `first`: read on until Content-Length is there.
/// Rejects oversized bodies (413), unsupported/malformed framing (400), and incomplete/timed-out bodies (400/408).
fn body(conn: &mut TcpStream, head: &str, first: &[u8]) -> Body {
    if headers(head, "transfer-encoding").next().is_some() {
        return Body::Bad;
    }
    let mut cl = headers(head, "content-length");
    let length = match cl.next() {
        None => 0usize,
        Some(v) => {
            if cl.next().is_some() {
                return Body::Bad;
            }
            let Ok(n) = v.parse::<usize>() else { return Body::Bad };
            if n > MAX_BODY {
                return Body::TooLarge;
            }
            n
        }
    };
    let mut body = first.to_vec();
    let mut buf = [0u8; 4096];
    let deadline = Instant::now() + BODY_DEADLINE;
    while body.len() < length {
        let Some(rem) = deadline.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()) else {
            return Body::Timeout;
        };
        let next_timeout = conn.read_timeout().ok().flatten().map_or(rem, |cur| cur.min(rem));
        let _ = conn.set_read_timeout(Some(next_timeout));
        match conn.read(&mut buf) {
            Ok(n @ 1..) => {
                if Instant::now() > deadline {
                    return Body::Timeout;
                }
                body.extend_from_slice(&buf[..n]);
            }
            Ok(0) => return Body::Bad,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => return Body::Timeout,
            Err(_) => return Body::Bad,
        }
    }
    body.truncate(length);
    Body::Ok(String::from_utf8_lossy(&body).into_owned())
}

struct ServerCtx<'a, H, I, L> {
    server_epoch: u128,
    state: &'a Mutex<Served>,
    meta: &'a Mutex<BattleMeta>,
    history: &'a Arc<H>,
    import: &'a Mutex<I>,
    long: &'a Mutex<L>,
    history_tx: &'a std::sync::mpsc::SyncSender<SlowGet>,
    recent_tx: &'a std::sync::mpsc::SyncSender<SlowGet>,
    own: &'a [String; 2],
}

fn handle_one<H, I, L>(
    ctx: &ServerCtx<'_, H, I, L>,
    conn: &mut Option<TcpStream>,
    pending: &mut Vec<u8>,
    allow_keep_alive: bool,
) -> Next
where
    H: Fn(&str) -> Option<String> + Send + Sync + 'static,
    I: Fn() + Send,
    L: Fn(&str, &str) -> Option<Job> + Send,
{
    let Some(stream) = conn.as_mut() else { return Next::Done };
    let (request, first) = match read_head(stream, pending) {
        Head::Ok(head, rest) => (head, rest),
        Head::Empty => return Next::Done,
        Head::TooLarge => {
            let _ = stream.write_all(b"HTTP/1.1 431 Request Header Fields Too Large\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            return Next::Done;
        }
        Head::Timeout => {
            let _ = stream.write_all(b"HTTP/1.1 408 Request Timeout\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            return Next::Done;
        }
        Head::Bad => {
            let _ = stream.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            return Next::Done;
        }
    };
    let request = request.as_str();
    if !local_host(request) {
        let _ = stream.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        return Next::Done;
    }
    let (method, path, app_origin) = parse_request(request);
    let layout_origin = path == LAYOUT && single_header(request, "origin").is_some_and(|o| ctx.own.iter().any(|x| x == o));
    // the app uses the run's main key; the browser layout page uses a separate key scoped only to POST /layout.json
    let got_key = single_header(request, KEY_HEADER);
    let trusted = (app_origin && got_key.is_some_and(|k| eq_key(k, key())))
        || (layout_origin && got_key.is_some_and(|k| eq_key(k, layout_key())));
    if method == "POST" {
        let job = if trusted {
            let data = match body(stream, request, &first) {
                Body::Ok(data) => data,
                Body::TooLarge => {
                    let _ = stream.write_all(b"HTTP/1.1 413 Payload Too Large\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    return Next::Done;
                }
                Body::Timeout => {
                    let _ = stream.write_all(b"HTTP/1.1 408 Request Timeout\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    return Next::Done;
                }
                Body::Bad => {
                    let _ = stream.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    return Next::Done;
                }
            };
            (ctx.long.lock().unwrap())(path, &data)
        } else {
            None
        };
        if let Some(job) = job {
            let mut owned = conn.take().unwrap();
            std::thread::spawn(move || {
                let answer = job();
                let _ = owned.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}", answer.len()).as_bytes());
            });
            return Next::Done;
        }
        let status = match (path, trusted) {
            ("/refresh", true) => {
                ctx.state.lock().unwrap().refresh = true;
                "202 Accepted"
            }
            ("/import", true) => {
                (ctx.import.lock().unwrap())();
                "202 Accepted"
            }
            ("/refresh" | "/import" | "/backup/export" | "/backup/import" | "/replay-view" | "/recent7" | "/feedback" | LAYOUT, false) => "403 Forbidden",
            _ => "404 Not Found",
        };
        let _ = stream.write_all(format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes());
        return Next::Done;
    }
    let keep_alive = allow_keep_alive && method == "GET" && first.len() <= MAX_HEAD && wants_keep_alive(request);
    let head = if keep_alive { KEEPALIVE_HEAD } else { CLOSE_HEAD };
    // the app opens it with the key in the query (`?key=`), which the page sends back with its save
    if path.split('?').next() == Some("/layout") {
        let ok = stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n{head}\r\n{LAYOUT_PAGE}", LAYOUT_PAGE.len()).as_bytes()).is_ok();
        return if keep_alive && ok { Next::KeepAlive(first) } else { Next::Done };
    }
    if let Some((_, png)) = GUIDE.iter().find(|(p, _)| *p == path) {
        let ok = stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\n{head}\r\n", png.len()).as_bytes()).is_ok()
            && stream.write_all(png).is_ok();
        return if keep_alive && ok { Next::KeepAlive(first) } else { Next::Done };
    }
    if path == "/history" || path.starts_with("/history?") || path.starts_with("/history/") {
        let owned = conn.take().unwrap();
        match ctx.history_tx.try_send(SlowGet { conn: owned, path: path.to_owned() }) {
            Ok(()) => {}
            Err(std::sync::mpsc::TrySendError::Full(mut job)) | Err(std::sync::mpsc::TrySendError::Disconnected(mut job)) => {
                reply_busy(&mut job.conn);
            }
        }
        return Next::Done;
    }
    if path == "/recent" || path.starts_with("/recent?") {
        let owned = conn.take().unwrap();
        match ctx.recent_tx.try_send(SlowGet { conn: owned, path: path.to_owned() }) {
            Ok(()) => {}
            Err(std::sync::mpsc::TrySendError::Full(mut job)) | Err(std::sync::mpsc::TrySendError::Disconnected(mut job)) => {
                reply_busy(&mut job.conn);
            }
        }
        return Next::Done;
    }
    let mut etag = String::new();
    let body = if path == "/poll" {
        let client_cursor = {
            let mut iter = headers(request, CURSOR_HEADER);
            match (iter.next(), iter.next()) {
                (Some(raw), None) => Cursor::parse(raw),
                _ => None,
            }
        };
        let (cur, reset, battle, raw_frames, live_frame, swings_src, joint) = {
            let s = ctx.state.lock().unwrap();
            let mut meta = ctx.meta.lock().unwrap();
            match &s.battle {
                None => (Cursor { server: ctx.server_epoch, generation: s.generation, version: 0, live: s.live.len(), joint_rev: s.joint.rev }, false, None, None, None, None, None),
                Some(b) => {
                    let meta = &mut *meta;
                    observe_battle(b, &mut meta.previous, &mut meta.version);
                    let cur = Cursor { server: ctx.server_epoch, generation: s.generation, version: meta.version, live: s.live.len(), joint_rev: s.joint.rev };
                    let reset = !matches!(
                        client_cursor,
                        Some(c)
                            if c.server == cur.server
                                && c.generation == cur.generation
                                && c.version != 0
                                && c.version <= cur.version
                                && c.live <= cur.live
                                && c.joint_rev <= cur.joint_rev
                    );
                    if reset {
                        (cur, true, Some(b.clone()), Some(s.live.clone()), None, Some(cached_swings(&s)), (s.joint.rev > 0 || s.joint.active).then(|| s.joint.clone()))
                    } else {
                        let c = client_cursor.unwrap();
                        let battle = (c.version < cur.version).then(|| b.clone());
                        let (live_frame, swings_src) = if c.live < cur.live {
                            (s.live.last().cloned(), Some(cached_swings(&s)))
                        } else {
                            (None, None)
                        };
                        let joint = (c.joint_rev < cur.joint_rev).then(|| s.joint.clone());
                        (cur, false, battle, None, live_frame, swings_src, joint)
                    }
                }
            }
        };
        let frames = raw_frames.map(|v| format!("[{}]", v.join(",")));
        let swings = swings_src.and_then(|src| match src {
            Ok(cached) => Some(cached),
            Err((key, frames)) => swings_json(ctx.state, key, frames),
        });
        let latest = radar_core::relay::latest();
        Some(encode_poll(cur, reset, battle.as_deref(), frames.as_deref(), live_frame.as_deref(), swings.as_deref(), latest.as_deref(), joint.as_ref()))
    } else if path == LAYOUT {
        (ctx.history)(path)
    } else {
        let s = ctx.state.lock().unwrap();
        match (path, &s.battle) {
            ("/battle", Some(battle)) => {
                let mut meta_guard = ctx.meta.lock().unwrap();
                let meta = &mut *meta_guard;
                observe_battle(battle, &mut meta.previous, &mut meta.version);
                let tag = format!("\"{}\"", meta.version);
                etag = format!("ETag: {tag}\r\n");
                if headers(request, "If-None-Match").any(|v| v == tag) {
                    drop(meta_guard);
                    drop(s);
                    let ok = stream.write_all(format!("HTTP/1.1 304 Not Modified\r\n{etag}{head}\r\n").as_bytes()).is_ok();
                    return if keep_alive && ok { Next::KeepAlive(first) } else { Next::Done };
                }
                meta.previous.clone()
            }
            ("/live", _) => s.live.last().cloned(),
            ("/joint", _) => serde_json::to_string(&s.joint).ok(),
            ("/model-status", _) => {
                drop(s);
                let st = crate::preload::stats();
                Some(serde_json::json!({
                    "lib_id": st.map_or(radar_joint::LIB_ID, |s| s.lib_id),
                    "joint_ready": st.is_some_and(|s| s.ready && !s.disabled),
                    "linked_external": radar_joint::LINKED_EXTERNAL,
                    "edition": crate::preload::edition(st),
                    "warm_up_ms": st.map(|s| s.elapsed_ms),
                }).to_string())
            }
            // the newest release as the shared cache told it: the window looks for an update when it is newer
            ("/latest", _) => {
                drop(s);
                radar_core::relay::latest().and_then(|v| serde_json::to_string(&v).ok())
            }
            ("/frames", Some(_)) => Some(format!("[{}]", s.live.join(","))),
            // where the win probability of the battle on show has swung so far, and why
            ("/swings", Some(_)) => {
                let src = cached_swings(&s);
                drop(s);
                match src {
                    Ok(cached) => Some(cached.to_string()),
                    Err((key, frames)) => swings_json(ctx.state, key, frames).map(|j| j.to_string()),
                }
            }
            _ => None,
        }
    };
    let ok = reply_json(stream, body, &etag, keep_alive);
    if keep_alive && ok { Next::KeepAlive(first) } else { Next::Done }
}

/// Serves real-time GETs directly on the accept thread (with bounded opt-in HTTP/1.1 keep-alive threads) and offloads
/// slow `/history*` and `/recent*` GETs to two fixed bounded worker threads so slow disk/replay reads never block
/// `/poll` or `/battle`. `import` starts the replay import (POST /import). `long` takes the POSTs it knows (path, body)
/// and hands back their work.
pub(crate) fn http(
    listener: TcpListener,
    state: &Mutex<Served>,
    history: impl Fn(&str) -> Option<String> + Send + Sync + 'static,
    import: impl Fn() + Send,
    long: impl Fn(&str, &str) -> Option<Job> + Send,
) {
    let server_epoch = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_nanos();
    let meta = Mutex::new(BattleMeta { version: server_epoch, previous: None });
    let history = Arc::new(history);
    let import = Mutex::new(import);
    let long = Mutex::new(long);
    let (history_tx, history_rx) = std::sync::mpsc::sync_channel::<SlowGet>(HISTORY_QUEUE);
    let (recent_tx, recent_rx) = std::sync::mpsc::sync_channel::<SlowGet>(RECENT_QUEUE);
    for (name, rx) in [("http-history", history_rx), ("http-recent", recent_rx)] {
        let handler = history.clone();
        let _ = std::thread::Builder::new().name(name.into()).spawn(move || {
            while let Ok(mut job) = rx.recv() {
                let body = handler(&job.path);
                reply_json(&mut job.conn, body, "", false);
            }
        });
    }
    // the layout page is served from here: it may save its layout, and nothing else
    let port = listener.local_addr().map_or(0, |a| a.port());
    let own = [format!("http://127.0.0.1:{port}"), format!("http://localhost:{port}")];
    let ctx = ServerCtx {
        server_epoch,
        state,
        meta: &meta,
        history: &history,
        import: &import,
        long: &long,
        history_tx: &history_tx,
        recent_tx: &recent_tx,
        own: &own,
    };
    let active_keepalive = Arc::new(AtomicUsize::new(0));
    std::thread::scope(|scope| {
        for conn in listener.incoming().flatten() {
            // one that asks nothing (browsers open some in advance) must not hold up the rest
            let _ = conn.set_nodelay(true);
            let _ = conn.set_read_timeout(Some(Duration::from_millis(500)));
            let _ = conn.set_write_timeout(Some(Duration::from_secs(2)));
            let reserved = active_keepalive
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| (n < MAX_KEEPALIVE_CONNS).then_some(n + 1))
                .is_ok();
            let mut slot = Some(conn);
            let mut pending = Vec::new();
            match handle_one(&ctx, &mut slot, &mut pending, reserved) {
                Next::KeepAlive(rest) => {
                    let Some(stream) = slot else {
                        if reserved {
                            active_keepalive.fetch_sub(1, Ordering::Relaxed);
                        }
                        continue;
                    };
                    let guard = ConnGuard(active_keepalive.clone());
                    let ctx_ref = &ctx;
                    let _ = std::thread::Builder::new().name("http-keepalive".into()).spawn_scoped(scope, move || {
                        let _guard = guard;
                        let mut slot = Some(stream);
                        let mut pending = rest;
                        for i in 1..MAX_KEEPALIVE_REQS {
                            if let Some(s) = slot.as_ref() {
                                let _ = s.set_read_timeout(Some(KEEPALIVE_IDLE));
                            }
                            let allow = i + 1 < MAX_KEEPALIVE_REQS;
                            match handle_one(ctx_ref, &mut slot, &mut pending, allow) {
                                Next::KeepAlive(next_rest) => pending = next_rest,
                                Next::Done => break,
                            }
                        }
                    });
                }
                Next::Done => {
                    if reserved {
                        active_keepalive.fetch_sub(1, Ordering::Relaxed);
                    }
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn only_the_apps_own_pages_may_post() {
        let request = |origin: &str| format!("POST /refresh HTTP/1.1\r\nHost: 127.0.0.1:5174\r\n{origin}Content-Length: 0\r\n\r\n");
        assert_eq!(parse_request(&request("origin: http://tauri.localhost\r\n")), ("POST", "/refresh", true));
        // the old web UI's dev server, gone since 2026-12-15
        assert_eq!(parse_request(&request("Origin: http://127.0.0.1:5173\r\n")), ("POST", "/refresh", false));
        for bad in ["Origin: https://evil.example\r\n", "Origin: http://tauri.localhost.evil.example\r\n", "Origin: null\r\n", ""] {
            assert!(!parse_request(&request(bad)).2, "{bad}");
        }
        assert_eq!(parse_request("GET /battle HTTP/1.1\r\n\r\n"), ("GET", "/battle", false));
    }

    #[test]
    fn unchanged_battle_needs_no_body_but_updates_still_arrive() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(Served { battle: Some("first".into()), ..Default::default() }));
        let shared = state.clone();
        std::thread::spawn(move || http(listener, &shared, |_| None, || (), |_, _| None));
        let ask = |tag: &str| {
            let mut conn = std::net::TcpStream::connect(at).unwrap();
            conn.write_all(format!("GET /battle HTTP/1.1\r\nIf-None-Match: {tag}\r\n\r\n").as_bytes()).unwrap();
            let mut reply = String::new();
            conn.read_to_string(&mut reply).unwrap();
            reply
        };
        let first = ask("");
        assert!(first.ends_with("\r\n\r\nfirst"));
        let tag = first.lines().find_map(|l| l.strip_prefix("ETag: ")).unwrap();
        let same = ask(tag);
        assert!(same.starts_with("HTTP/1.1 304") && same.ends_with("\r\n\r\n"));
        state.lock().unwrap().battle = Some("updated".into());
        assert!(ask(tag).ends_with("\r\n\r\nupdated"));
        assert!(ask("").ends_with("\r\n\r\nupdated"));
    }

    #[test]
    fn the_layout_page_gets_its_guide_pictures() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap();
        std::thread::spawn(move || http(listener, &Mutex::new(Served::default()), |_| None, || (), |_, _| None));
        let get = |path: &str| {
            let mut conn = std::net::TcpStream::connect(at).unwrap();
            conn.write_all(format!("GET {path} HTTP/1.1\r\n\r\n").as_bytes()).unwrap();
            let mut reply = Vec::new();
            conn.read_to_end(&mut reply).unwrap();
            reply
        };
        for (path, png) in GUIDE {
            assert!(LAYOUT_PAGE.contains(path), "{path} unused by layout.html");
            let reply = get(path);
            assert!(reply.starts_with(b"HTTP/1.1 200 OK\r\nContent-Type: image/png\r\n") && reply.ends_with(png), "{path}");
        }
        assert!(get("/layout/none.png").starts_with(b"HTTP/1.1 204"));
    }

    /// The layout page in four languages: every Chinese text it shows, of the page or of its script, has its line in
    /// `WORDS`, and the script writes Chinese only in '…' strings (which T and F look up), never in a template.
    #[test]
    fn every_text_of_the_layout_page_is_worded() {
        let han = |s: &str| s.chars().any(|c| c >= '\u{2e80}' && c != '\u{3000}' && c != '·' && c != '🔓' && c != '–' && c != '÷' && c != '…');
        let src = LAYOUT_PAGE.replace("\r\n", "\n"); // a checkout with autocrlf has CRLF
        let (page, script) = src.split_once("<script>").unwrap();
        let (head, rest) = script.split_once("const WORDS = {").unwrap();
        let (words, code) = rest.split_once("\n};\n").unwrap();
        let keys: std::collections::HashSet<&str> =
            words.lines().filter_map(|l| l.strip_prefix("  '")).filter_map(|l| l.split_once("': [")).map(|(k, _)| k).collect();
        let mut missing = Vec::new();
        // the page: text between tags and the titles, alt texts and labels
        let page = page.split("<!--").map(|p| p.split_once("-->").map_or(p, |(_, after)| after)).collect::<String>();
        let page = page.split_once("</style>").unwrap().1;
        for piece in page.split('<').filter_map(|p| p.split_once('>')) {
            let (tag, text) = piece;
            for attr in ["title=\"", "alt=\"", "aria-label=\""] {
                if let Some(v) = tag.split_once(attr).map(|(_, v)| v.split('"').next().unwrap()) {
                    (han(v) && !keys.contains(v)).then(|| missing.push(v.to_string()));
                }
            }
            let text = text.trim();
            (han(text) && !keys.contains(text)).then(|| missing.push(text.to_string()));
        }
        let title = LAYOUT_PAGE.split_once("<title>").unwrap().1.split_once("</title>").unwrap().0;
        (!keys.contains(title)).then(|| missing.push(title.to_string()));
        // the script, its comments taken out: each '…' with Chinese in it a key, and no Chinese outside them
        let mut bare = String::new();
        for line in head.lines().chain(code.lines()) {
            let line = line.split_once("//").map_or(line, |(code, _)| code);
            let mut parts = line.split('\'');
            bare += parts.next().unwrap_or("");
            while let (Some(quoted), after) = (parts.next(), parts.next()) {
                // 万 and 萬 are `wan`'s own units, chosen by language there
                (han(quoted) && !keys.contains(quoted) && !["万", "萬"].contains(&quoted)).then(|| missing.push(quoted.to_string()));
                bare += after.unwrap_or("");
            }
            bare.push('\n');
        }
        assert!(missing.is_empty(), "not in WORDS: {missing:#?}");
        let loose: Vec<&str> = bare.lines().filter(|l| han(l)).collect();
        assert!(loose.is_empty(), "Chinese outside a '…' string, so never translated: {loose:#?}");
        // each line of WORDS gives three languages
        for line in words.lines().filter(|l| l.starts_with("  '") && l.ends_with("],")) {
            let to = line.split_once("': [").unwrap().1;
            assert_eq!(to.matches("', '").count() + to.matches("', \"").count(), 2, "{line}");
        }
    }

    #[test]
    fn only_the_apps_own_pages_start_an_import() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap();
        let (kick, kicked) = std::sync::mpsc::channel();
        std::thread::spawn(move || http(listener, &Mutex::new(Served::default()), |_| None, move || kick.send(()).unwrap(), |_, _| None));
        let post = |origin: &str| {
            let mut conn = std::net::TcpStream::connect(at).unwrap();
            conn.write_all(format!("POST /import HTTP/1.1\r\n{origin}{KEY_HEADER}: {}\r\n\r\n", key()).as_bytes()).unwrap();
            let mut reply = String::new();
            conn.read_to_string(&mut reply).unwrap();
            reply[9..12].to_string()
        };
        assert_eq!((post("Origin: https://evil.example\r\n"), kicked.try_recv().is_ok()), ("403".into(), false));
        assert_eq!((post("Origin: http://tauri.localhost\r\n"), kicked.try_recv().is_ok()), ("202".into(), true));
    }

    #[test]
    fn a_long_post_is_answered_from_its_own_thread_with_all_of_its_body() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap();
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let wait = Arc::new(Mutex::new(wait));
        let long = move |path: &str, body: &str| -> Option<Job> {
            let (said, wait) = (format!("{path} {body}"), wait.clone());
            (path == "/backup/export").then(|| -> Job {
                Box::new(move || {
                    let _ = wait.lock().unwrap().recv();
                    said
                })
            })
        };
        std::thread::spawn(move || http(listener, &Mutex::new(Served::default()), |_| None, || (), long));
        let send = |origin: &str, pieces: &[&[u8]]| {
            let body: Vec<u8> = pieces.concat();
            let mut conn = std::net::TcpStream::connect(at).unwrap();
            conn.write_all(format!("POST /backup/export HTTP/1.1\r\n{origin}Content-Length: {}\r\n\r\n", body.len()).as_bytes()).unwrap();
            for piece in pieces {
                conn.write_all(piece).unwrap();
                std::thread::sleep(Duration::from_millis(50));
            }
            conn
        };
        let read = |mut conn: std::net::TcpStream| {
            let mut reply = String::new();
            conn.read_to_string(&mut reply).unwrap();
            reply
        };
        // a Chinese path cut in the middle of a character, as two packets would
        let path = r"D:\备份\海猴通鉴-备份-20261213.zip".as_bytes();
        let asked = send(&format!("Origin: http://tauri.localhost\r\n{KEY_HEADER}: {}\r\n", key()), &[&path[..4], &path[4..]]);
        // while that one works, the rest is served
        assert!(read(send("", &[])).starts_with("HTTP/1.1 403"));
        go.send(()).unwrap();
        assert!(read(asked).ends_with(r"/backup/export D:\备份\海猴通鉴-备份-20261213.zip"));
    }

    #[test]
    fn the_layout_page_is_served_and_only_it_may_save_a_layout() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap();
        let long = |path: &str, body: &str| -> Option<Job> {
            let said = format!("{{\"saved\": {body}}}");
            (path == LAYOUT).then(|| -> Job { Box::new(move || said) })
        };
        std::thread::spawn(move || http(listener, &Mutex::new(Served::default()), |p| (p == LAYOUT).then(|| "{\"ape\":true}".into()), || (), long));
        let ask = |head: String| {
            let mut conn = std::net::TcpStream::connect(at).unwrap();
            conn.write_all(head.as_bytes()).unwrap();
            let mut reply = String::new();
            conn.read_to_string(&mut reply).unwrap();
            reply
        };
        let page = ask("GET /layout?key=x HTTP/1.1\r\n\r\n".into());
        assert!(page.starts_with("HTTP/1.1 200") && page.contains("text/html") && page.contains("阵容自定义"));
        assert!(ask("GET /layout.json HTTP/1.1\r\n\r\n".into()).ends_with("\r\n\r\n{\"ape\":true}"));
        let post = |origin: &str, k: &str| ask(format!("POST /layout.json HTTP/1.1\r\n{origin}{KEY_HEADER}: {k}\r\nContent-Length: 2\r\n\r\n{{}}"));
        // the page itself, under either name of this machine, using its scoped layout key
        assert!(post(&format!("Origin: http://127.0.0.1:{}\r\n", at.port()), layout_key()).ends_with("{\"saved\": {}}"));
        assert!(post(&format!("Origin: http://localhost:{}\r\n", at.port()), layout_key()).ends_with("{\"saved\": {}}"));
        // the master key is not accepted from the browser layout origin
        assert!(post(&format!("Origin: http://127.0.0.1:{}\r\n", at.port()), key()).starts_with("HTTP/1.1 403"));
        // any other page, or a page on another port of this machine, may not
        for bad in ["Origin: https://evil.example\r\n".to_string(), "Origin: http://127.0.0.1:1\r\n".into(), String::new()] {
            assert!(post(&bad, layout_key()).starts_with("HTTP/1.1 403"), "{bad}");
        }
        // and the layout key gets no other POST, even when spoofing the app's origin
        let refresh = ask(format!("POST /refresh HTTP/1.1\r\nOrigin: http://tauri.localhost\r\n{KEY_HEADER}: {}\r\n\r\n", layout_key()));
        assert!(refresh.starts_with("HTTP/1.1 403"));
        let refresh_browser = ask(format!("POST /refresh HTTP/1.1\r\nOrigin: http://127.0.0.1:{}\r\n{KEY_HEADER}: {}\r\n\r\n", at.port(), layout_key()));
        assert!(refresh_browser.starts_with("HTTP/1.1 403"));
    }

    #[test]
    fn a_connection_that_asks_nothing_does_not_hold_up_the_others() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap();
        std::thread::spawn(move || http(listener, &Mutex::new(Served::default()), |_| None, || (), |_, _| None));
        let _idle = std::net::TcpStream::connect(at).unwrap();
        let mut conn = std::net::TcpStream::connect(at).unwrap();
        conn.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        conn.write_all(b"GET /battle HTTP/1.1\r\n\r\n").unwrap();
        let mut head = [0u8; 12];
        conn.read_exact(&mut head).expect("no answer while another connection is idle");
        assert_eq!(&head, b"HTTP/1.1 204");
    }

    #[test]
    fn oversized_or_incomplete_request_heads_are_rejected() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap();
        let saved = Arc::new(Mutex::new(None::<String>));
        let seen = saved.clone();
        std::thread::spawn(move || {
            http(
                listener,
                &Mutex::new(Served::default()),
                |p| p.starts_with("/recent").then(|| "{\"account\":42}".into()),
                || (),
                move |path, body| {
                    (path == LAYOUT).then(|| {
                        *seen.lock().unwrap() = Some(body.to_string());
                        Box::new(|| r#"{"ok":true}"#.to_string()) as Job
                    })
                },
            )
        });
        let send_raw = |bytes: &[u8], shutdown_write: bool| {
            let mut conn = std::net::TcpStream::connect(at).unwrap();
            conn.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let _ = conn.write_all(bytes);
            if shutdown_write {
                let _ = conn.shutdown(std::net::Shutdown::Write);
            }
            let mut reply = String::new();
            let _ = conn.read_to_string(&mut reply);
            reply
        };

        // Scenario A: >64 KiB query pushes Host past the head cap (DNS rebinding bypass)
        let req_a = format!("GET /recent?{} HTTP/1.1\r\nHost: evil.example:{}\r\n\r\n", "a".repeat(75_000), at.port());
        let reply_a = send_raw(req_a.as_bytes(), false);
        assert!(reply_a.starts_with("HTTP/1.1 431"), "expected 431 for oversized GET head, got: {reply_a}");
        assert!(!reply_a.contains("\"account\":42"));

        // Scenario B: Cookie header past 73,728 bytes smuggles JSON into POST /layout.json body
        let smuggled = r#"{"evil":"from_cookie_header"}"#;
        let prefix = format!(
            "POST /layout.json HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: {}\r\nOrigin: http://127.0.0.1:{port}\r\n{KEY_HEADER}: {}\r\nCookie: a=",
            smuggled.len(),
            key(),
            port = at.port(),
        );
        let pad_len = 73_728usize.saturating_sub(prefix.len());
        let req_b = format!("{prefix}{}{smuggled}{}\r\n\r\n{{}}", "x".repeat(pad_len), "y".repeat(2048));
        let reply_b = send_raw(req_b.as_bytes(), false);
        assert!(reply_b.starts_with("HTTP/1.1 431"), "expected 431 for oversized POST head, got: {reply_b}");
        assert!(saved.lock().unwrap().is_none(), "smuggled cookie bytes reached save_layout: {:?}", *saved.lock().unwrap());

        // Scenario C: Incomplete head without blank line followed by EOF
        let reply_c = send_raw(b"GET /recent HTTP/1.1\r\n", true);
        assert!(reply_c.starts_with("HTTP/1.1 400"), "expected 400 for incomplete head, got: {reply_c}");
        assert!(!reply_c.contains("\"account\":42"));
    }

    #[test]
    fn feedback_post_requires_app_origin_and_key() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            http(
                listener,
                &Mutex::new(Served::default()),
                |_| None,
                || (),
                |path, _| (path == "/feedback").then(|| Box::new(|| r#"{"id":"F20261218-01020304"}"#.into()) as Job),
            )
        });
        let post = |headers: &str| {
            let mut conn = std::net::TcpStream::connect(at).unwrap();
            let body = r#"{"text":"hi"}"#;
            conn.write_all(format!("POST /feedback HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n{headers}Content-Length: {}\r\n\r\n{body}", at.port(), body.len()).as_bytes()).unwrap();
            let mut reply = String::new();
            conn.read_to_string(&mut reply).unwrap();
            reply
        };
        assert!(post("Origin: https://evil.example\r\n").starts_with("HTTP/1.1 403"));
        assert!(post("Origin: http://tauri.localhost\r\n").starts_with("HTTP/1.1 403"));
        assert!(post(&format!("Origin: http://tauri.localhost\r\n{KEY_HEADER}: {}\r\n", key())).ends_with(r#"{"id":"F20261218-01020304"}"#));
    }

    static LATEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn latest_endpoint_returns_204_before_hint_and_json_string_after() {
        let _guard = LATEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        radar_core::relay::set_latest_for_test(None);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap();
        std::thread::spawn(move || http(listener, &Mutex::new(Served::default()), |_| None, || (), |_, _| None));
        let get_latest = || {
            let mut conn = std::net::TcpStream::connect(at).unwrap();
            conn.write_all(b"GET /latest HTTP/1.1\r\n\r\n").unwrap();
            let mut reply = String::new();
            conn.read_to_string(&mut reply).unwrap();
            reply
        };

        let before = get_latest();
        assert!(before.starts_with("HTTP/1.1 204 No Content") && before.ends_with("\r\n\r\n"), "{before}");

        // Out-of-bounds hints (empty or >32 bytes) must leave /latest at 204.
        radar_core::relay::heard_latest_for_test(Some(String::new()));
        radar_core::relay::heard_latest_for_test(Some("x".repeat(33)));
        let still_empty = get_latest();
        assert!(still_empty.starts_with("HTTP/1.1 204 No Content") && still_empty.ends_with("\r\n\r\n"), "{still_empty}");

        radar_core::relay::heard_latest_for_test(Some("0.1.15".into()));
        let after = get_latest();
        assert!(after.starts_with("HTTP/1.1 200 OK"), "{after}");
        assert!(after.contains("Content-Type: application/json"), "{after}");
        assert!(after.ends_with("\r\n\r\n\"0.1.15\""), "{after}");

        radar_core::relay::set_latest_for_test(None);
    }

    fn http_get(at: std::net::SocketAddr, path: &str, extra_headers: &str) -> (String, String) {
        let mut conn = std::net::TcpStream::connect(at).unwrap();
        conn.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        conn.write_all(format!("GET {path} HTTP/1.1\r\n{extra_headers}\r\n").as_bytes()).unwrap();
        let mut reply = String::new();
        conn.read_to_string(&mut reply).unwrap();
        let (head, body) = reply.split_once("\r\n\r\n").unwrap_or((reply.as_str(), ""));
        (head.to_string(), body.to_string())
    }

    fn sample_swing_frame(sec: i64, p: f64) -> live::swings::Frame {
        live::swings::Frame {
            sec: Some(sec),
            p: Some(p),
            stage: Some(0),
            my_team: Some(0),
            score: [Some(300), Some(300)],
            zones: Vec::new(),
            ship_weights: Vec::new(),
            zone_weights: Vec::new(),
            picks: None,
        }
    }

    #[test]
    fn poll_without_battle_still_returns_a_reply() {
        let _guard = LATEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        radar_core::relay::set_latest_for_test(None);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap();
        std::thread::spawn(move || http(listener, &Mutex::new(Served::default()), |_| None, || (), |_, _| None));

        let (head, body) = http_get(at, "/poll", "Host: 127.0.0.1\r\n");
        assert!(head.starts_with("HTTP/1.1 200 OK"), "{head}");
        assert!(head.contains("Cache-Control: no-store"), "{head}");
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["reset"], false);
        assert!(v["battle"].is_null());
        assert!(v["frames"].is_null());
        assert!(v["live"].is_null());
        assert!(v["swings"].is_null());
        assert!(v["latest"].is_null());
        let cursor = v["cursor"].as_str().unwrap();
        assert!(Cursor::parse(cursor).is_some(), "invalid cursor: {cursor}");

        radar_core::relay::heard_latest_for_test(Some("0.1.15".into()));
        let (_, body2) = http_get(at, "/poll", &format!("Host: 127.0.0.1\r\n{CURSOR_HEADER}: {cursor}\r\n"));
        let v2: serde_json::Value = serde_json::from_str(&body2).unwrap();
        assert_eq!(v2["reset"], false);
        assert_eq!(v2["latest"], "0.1.15");
        radar_core::relay::set_latest_for_test(None);
    }

    #[test]
    fn poll_first_reply_contains_battle_frames_and_swings() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(Served {
            generation: 1,
            battle: Some(r#"{"map":"Trap","date_time":"19.12.2026 12:00:00"}"#.into()),
            live: vec![r#"{"clock":130.0,"live":{"sec":130,"p":0.50}}"#.into(), r#"{"clock":135.0,"live":{"sec":135,"p":0.65}}"#.into()],
            frames: vec![sample_swing_frame(130, 0.50), sample_swing_frame(135, 0.65)],
            ..Default::default()
        }));
        let shared = state.clone();
        std::thread::spawn(move || http(listener, &shared, |_| None, || (), |_, _| None));

        let (_, poll_body) = http_get(at, "/poll", "Host: 127.0.0.1\r\n");
        let poll: serde_json::Value = serde_json::from_str(&poll_body).unwrap();
        let (_, b_body) = http_get(at, "/battle", "Host: 127.0.0.1\r\n");
        let (_, f_body) = http_get(at, "/frames", "Host: 127.0.0.1\r\n");
        let (_, s_body) = http_get(at, "/swings", "Host: 127.0.0.1\r\n");

        assert_eq!(poll["reset"], true);
        assert!(poll["live"].is_null());
        assert_eq!(poll["battle"], serde_json::from_str::<serde_json::Value>(&b_body).unwrap());
        assert_eq!(poll["frames"], serde_json::from_str::<serde_json::Value>(&f_body).unwrap());
        assert_eq!(poll["swings"], serde_json::from_str::<serde_json::Value>(&s_body).unwrap());
        assert!(!poll["swings"].as_array().unwrap().is_empty());
    }

    #[test]
    fn poll_unchanged_skips_large_fields() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(Served {
            generation: 1,
            battle: Some(r#"{"map":"Trap"}"#.into()),
            live: vec![r#"{"clock":10.0,"live":{}}"#.into()],
            ..Default::default()
        }));
        let shared = state.clone();
        std::thread::spawn(move || http(listener, &shared, |_| None, || (), |_, _| None));

        let (_, first_body) = http_get(at, "/poll", "Host: 127.0.0.1\r\n");
        let first: serde_json::Value = serde_json::from_str(&first_body).unwrap();
        let cursor = first["cursor"].as_str().unwrap();

        let (head2, second_body) = http_get(at, "/poll", &format!("Host: 127.0.0.1\r\n{CURSOR_HEADER}: {cursor}\r\n"));
        assert!(head2.starts_with("HTTP/1.1 200 OK"), "{head2}");
        let second: serde_json::Value = serde_json::from_str(&second_body).unwrap();
        assert_eq!(second["reset"], false);
        assert_eq!(second["cursor"], cursor);
        assert!(second["battle"].is_null());
        assert!(second["frames"].is_null());
        assert!(second["live"].is_null());
        assert!(second["swings"].is_null());
    }

    #[test]
    fn poll_live_changes_without_battle_change() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(Served {
            generation: 1,
            battle: Some(r#"{"map":"Trap"}"#.into()),
            live: vec![r#"{"clock":130.0,"live":{"sec":130,"p":0.50}}"#.into()],
            frames: vec![sample_swing_frame(130, 0.50)],
            ..Default::default()
        }));
        let shared = state.clone();
        std::thread::spawn(move || http(listener, &shared, |_| None, || (), |_, _| None));

        let (_, first_body) = http_get(at, "/poll", "Host: 127.0.0.1\r\n");
        let cursor = serde_json::from_str::<serde_json::Value>(&first_body).unwrap()["cursor"].as_str().unwrap().to_string();

        {
            let mut s = state.lock().unwrap();
            s.live.push(r#"{"clock":135.0,"live":{"sec":135,"p":0.66}}"#.into());
            s.frames.push(sample_swing_frame(135, 0.66));
        }

        let (_, next_body) = http_get(at, "/poll", &format!("Host: 127.0.0.1\r\n{CURSOR_HEADER}: {cursor}\r\n"));
        let next: serde_json::Value = serde_json::from_str(&next_body).unwrap();
        assert_eq!(next["reset"], false);
        assert!(next["battle"].is_null());
        assert!(next["frames"].is_null());
        assert_eq!(next["live"]["clock"], 135.0);
        assert!(!next["swings"].as_array().unwrap().is_empty());
    }

    #[test]
    fn poll_settlement_uses_live_count() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(Served {
            generation: 1,
            battle: Some(r#"{"map":"Trap"}"#.into()),
            live: vec![r#"{"clock":500.0,"live":{"sec":500}}"#.into()],
            frames: vec![sample_swing_frame(500, 0.6)],
            ..Default::default()
        }));
        let shared = state.clone();
        std::thread::spawn(move || http(listener, &shared, |_| None, || (), |_, _| None));

        let (_, first_body) = http_get(at, "/poll", "Host: 127.0.0.1\r\n");
        let cursor = serde_json::from_str::<serde_json::Value>(&first_body).unwrap()["cursor"].as_str().unwrap().to_string();

        // Settlement appends only to `Served.live`, leaving `Served.frames` unchanged.
        state.lock().unwrap().live.push(r#"{"clock":501.0,"live":{"settled":true}}"#.into());

        let (_, settled_body) = http_get(at, "/poll", &format!("Host: 127.0.0.1\r\n{CURSOR_HEADER}: {cursor}\r\n"));
        let settled: serde_json::Value = serde_json::from_str(&settled_body).unwrap();
        assert_eq!(settled["reset"], false);
        assert!(settled["battle"].is_null());
        assert_eq!(settled["live"]["clock"], 501.0);
        assert_eq!(settled["live"]["live"]["settled"], true);
        assert!(settled["swings"].is_array());
    }

    #[test]
    fn poll_resets_on_generation_even_with_same_date() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(Served {
            generation: 1,
            battle: Some(r#"{"map":"Trap","date_time":""}"#.into()),
            live: vec![r#"{"clock":10.0,"live":{}}"#.into()],
            ..Default::default()
        }));
        let shared = state.clone();
        std::thread::spawn(move || http(listener, &shared, |_| None, || (), |_, _| None));

        let (_, b1) = http_get(at, "/poll", "Host: 127.0.0.1\r\n");
        let c1 = serde_json::from_str::<serde_json::Value>(&b1).unwrap()["cursor"].as_str().unwrap().to_string();

        // New battle with identical JSON & empty date_time, but incremented generation.
        *state.lock().unwrap() = Served {
            generation: 2,
            battle: Some(r#"{"map":"Trap","date_time":""}"#.into()),
            ..Default::default()
        };

        let (_, b2) = http_get(at, "/poll", &format!("Host: 127.0.0.1\r\n{CURSOR_HEADER}: {c1}\r\n"));
        let v2: serde_json::Value = serde_json::from_str(&b2).unwrap();
        assert_eq!(v2["reset"], true);
        assert_eq!(v2["battle"]["map"], "Trap");
        assert_eq!(v2["frames"], serde_json::json!([]));
        assert_eq!(v2["swings"], serde_json::json!([]));
    }

    #[test]
    fn poll_bad_cursor_resends_snapshot() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(Served {
            generation: 3,
            battle: Some(r#"{"map":"Ocean"}"#.into()),
            live: vec![r#"{"clock":1.0,"live":{}}"#.into()],
            ..Default::default()
        }));
        let shared = state.clone();
        std::thread::spawn(move || http(listener, &shared, |_| None, || (), |_, _| None));

        let (_, good_body) = http_get(at, "/poll", "Host: 127.0.0.1\r\n");
        let good_cursor = serde_json::from_str::<serde_json::Value>(&good_body).unwrap()["cursor"].as_str().unwrap().to_string();
        let parsed = Cursor::parse(&good_cursor).unwrap();

        let huge_live = format!("{}.{}.{}.999999999", parsed.server, parsed.generation, parsed.version);
        let future_ver = format!("{}.{}.{}.{}", parsed.server, parsed.generation, parsed.version + 10, parsed.live);
        let wrong_epoch = format!("{}.{}.{}.{}", parsed.server + 1, parsed.generation, parsed.version, parsed.live);
        let too_long = "1".repeat(200);

        for bad in ["", "not-a-cursor", "1.2.3", "1.2.3.4.5", &huge_live, &future_ver, &wrong_epoch, &too_long] {
            let (head, body) = http_get(at, "/poll", &format!("Host: 127.0.0.1\r\n{CURSOR_HEADER}: {bad}\r\n"));
            assert!(head.starts_with("HTTP/1.1 200 OK"), "bad cursor {bad}: {head}");
            let v: serde_json::Value = serde_json::from_str(&body).unwrap();
            assert_eq!(v["reset"], true, "expected reset for bad cursor: {bad}");
            assert_eq!(v["battle"]["map"], "Ocean");
            assert_eq!(v["frames"].as_array().unwrap().len(), 1);
        }
    }

    #[test]
    fn poll_and_battle_share_content_version() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(Served {
            generation: 1,
            battle: Some(r#"{"v":1}"#.into()),
            ..Default::default()
        }));
        let shared = state.clone();
        std::thread::spawn(move || http(listener, &shared, |_| None, || (), |_, _| None));

        // First /battle gets ETag.
        let (h1, b1) = http_get(at, "/battle", "Host: 127.0.0.1\r\n");
        assert!(h1.starts_with("HTTP/1.1 200 OK"));
        assert_eq!(b1, r#"{"v":1}"#);
        let etag1 = h1.lines().find_map(|l| l.strip_prefix("ETag: ")).unwrap().to_string();

        // /poll sees the same content without bumping version, so /battle still gets 304.
        let (_, p1) = http_get(at, "/poll", "Host: 127.0.0.1\r\n");
        let cursor1 = serde_json::from_str::<serde_json::Value>(&p1).unwrap()["cursor"].as_str().unwrap().to_string();
        let (h2, _) = http_get(at, "/battle", &format!("Host: 127.0.0.1\r\nIf-None-Match: {etag1}\r\n"));
        assert!(h2.starts_with("HTTP/1.1 304 Not Modified"), "{h2}");

        // Update battle, observe via /poll first, then /battle with old ETag must get 200 and new ETag.
        state.lock().unwrap().battle = Some(r#"{"v":2}"#.into());
        let (_, p2) = http_get(at, "/poll", &format!("Host: 127.0.0.1\r\n{CURSOR_HEADER}: {cursor1}\r\n"));
        let v2: serde_json::Value = serde_json::from_str(&p2).unwrap();
        assert_eq!(v2["reset"], false);
        assert_eq!(v2["battle"]["v"], 2);

        let (h3, b3) = http_get(at, "/battle", &format!("Host: 127.0.0.1\r\nIf-None-Match: {etag1}\r\n"));
        assert!(h3.starts_with("HTTP/1.1 200 OK"), "{h3}");
        assert_eq!(b3, r#"{"v":2}"#);
        let etag2 = h3.lines().find_map(|l| l.strip_prefix("ETag: ")).unwrap().to_string();
        assert_ne!(etag1, etag2);
    }

    #[test]
    fn poll_preserves_local_host_checks() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(Served {
            generation: 1,
            battle: Some(r#"{"map":"Trap"}"#.into()),
            ..Default::default()
        }));
        let shared = state.clone();
        std::thread::spawn(move || http(listener, &shared, |_| None, || (), |_, _| None));

        let (bad_head, bad_body) = http_get(at, "/poll", "Host: evil.example:5174\r\n");
        assert!(bad_head.starts_with("HTTP/1.1 403 Forbidden"), "{bad_head}");
        assert!(bad_body.is_empty());

        let (good_head, _) = http_get(at, "/poll", "Host: 127.0.0.1:5174\r\n");
        assert!(good_head.starts_with("HTTP/1.1 200 OK"), "{good_head}");
        assert!(!good_head.to_ascii_lowercase().contains("access-control-allow-origin"), "{good_head}");
    }

    fn open_get(at: std::net::SocketAddr, path: &str, extra_headers: &str) -> TcpStream {
        let mut conn = TcpStream::connect(at).unwrap();
        conn.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        conn.write_all(format!("GET {path} HTTP/1.1\r\n{extra_headers}\r\n").as_bytes()).unwrap();
        conn
    }

    fn finish_get(mut conn: TcpStream) -> (String, String) {
        let mut reply = String::new();
        conn.read_to_string(&mut reply).unwrap();
        let (head, body) = reply.split_once("\r\n\r\n").unwrap_or((reply.as_str(), ""));
        (head.to_string(), body.to_string())
    }

    #[test]
    fn slow_history_does_not_block_realtime_gets() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(Served {
            generation: 1,
            battle: Some(r#"{"v":1}"#.into()),
            live: vec![r#"{"clock":10.0,"live":{}}"#.into()],
            ..Default::default()
        }));
        let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let entered_tx = Mutex::new(Some(entered_tx));
        let release_rx = Mutex::new(release_rx);

        let shared = state.clone();
        std::thread::spawn(move || {
            http(
                listener,
                &shared,
                move |path| {
                    if path.starts_with("/history") {
                        if let Some(tx) = entered_tx.lock().unwrap().take() {
                            let _ = tx.send(());
                        }
                        let _ = release_rx.lock().unwrap().recv();
                        return Some(r#"["ok"]"#.into());
                    }
                    None
                },
                || (),
                |_, _| None,
            )
        });

        let slow_conn = open_get(at, "/history", "Host: 127.0.0.1\r\n");
        entered_rx.recv_timeout(Duration::from_secs(2)).expect("history worker entered");

        // All real-time GETs succeed while history is blocked, including /battle 200 -> 304 -> 200.
        let (h_poll, _) = http_get(at, "/poll", "Host: 127.0.0.1\r\n");
        assert!(h_poll.starts_with("HTTP/1.1 200 OK"), "{h_poll}");
        let (h_b1, b1) = http_get(at, "/battle", "Host: 127.0.0.1\r\n");
        assert!(h_b1.starts_with("HTTP/1.1 200 OK") && b1 == r#"{"v":1}"#);
        let etag = h_b1.lines().find_map(|l| l.strip_prefix("ETag: ")).unwrap().to_string();
        let (h_b2, _) = http_get(at, "/battle", &format!("Host: 127.0.0.1\r\nIf-None-Match: {etag}\r\n"));
        assert!(h_b2.starts_with("HTTP/1.1 304 Not Modified"));
        state.lock().unwrap().battle = Some(r#"{"v":2}"#.into());
        let (h_b3, b3) = http_get(at, "/battle", &format!("Host: 127.0.0.1\r\nIf-None-Match: {etag}\r\n"));
        assert!(h_b3.starts_with("HTTP/1.1 200 OK") && b3 == r#"{"v":2}"#);
        let (h_live, _) = http_get(at, "/live", "Host: 127.0.0.1\r\n");
        assert!(h_live.starts_with("HTTP/1.1 200 OK"));
        let (h_swings, _) = http_get(at, "/swings", "Host: 127.0.0.1\r\n");
        assert!(h_swings.starts_with("HTTP/1.1 200 OK"));
        let (h_latest, _) = http_get(at, "/latest", "Host: 127.0.0.1\r\n");
        assert!(h_latest.starts_with("HTTP/1.1 200 OK") || h_latest.starts_with("HTTP/1.1 204 No Content"));

        release_tx.send(()).unwrap();
        let (h_slow, b_slow) = finish_get(slow_conn);
        assert!(h_slow.starts_with("HTTP/1.1 200 OK") && b_slow == r#"["ok"]"#);
    }

    #[test]
    fn slow_recent_does_not_block_poll() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap();
        let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let entered_tx = Mutex::new(Some(entered_tx));
        let release_rx = Mutex::new(release_rx);

        std::thread::spawn(move || {
            http(
                listener,
                &Mutex::new(Served::default()),
                move |path| {
                    if path.starts_with("/recent") {
                        if let Some(tx) = entered_tx.lock().unwrap().take() {
                            let _ = tx.send(());
                        }
                        let _ = release_rx.lock().unwrap().recv();
                        return Some(r#"{"ok":true}"#.into());
                    }
                    None
                },
                || (),
                |_, _| None,
            )
        });

        let slow_conn = open_get(at, "/recent", "Host: 127.0.0.1\r\n");
        entered_rx.recv_timeout(Duration::from_secs(2)).expect("recent worker entered");

        let (h_poll, _) = http_get(at, "/poll", "Host: 127.0.0.1\r\n");
        assert!(h_poll.starts_with("HTTP/1.1 200 OK"));

        release_tx.send(()).unwrap();
        let (h_slow, b_slow) = finish_get(slow_conn);
        assert!(h_slow.starts_with("HTTP/1.1 200 OK") && b_slow == r#"{"ok":true}"#);
    }

    #[test]
    fn history_and_recent_have_independent_workers() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap();
        let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let entered_tx = Mutex::new(Some(entered_tx));
        let release_rx = Mutex::new(release_rx);

        std::thread::spawn(move || {
            http(
                listener,
                &Mutex::new(Served::default()),
                move |path| {
                    if path.starts_with("/history") {
                        if let Some(tx) = entered_tx.lock().unwrap().take() {
                            let _ = tx.send(());
                        }
                        let _ = release_rx.lock().unwrap().recv();
                        return Some(r#"["hist"]"#.into());
                    }
                    if path.starts_with("/recent") {
                        return Some(r#"{"recent":1}"#.into());
                    }
                    None
                },
                || (),
                |_, _| None,
            )
        });

        let hist_conn = open_get(at, "/history", "Host: 127.0.0.1\r\n");
        entered_rx.recv_timeout(Duration::from_secs(2)).expect("history worker entered");

        // /recent answers immediately even while /history worker is blocked.
        let (h_rec, b_rec) = http_get(at, "/recent", "Host: 127.0.0.1\r\n");
        assert!(h_rec.starts_with("HTTP/1.1 200 OK") && b_rec == r#"{"recent":1}"#);

        release_tx.send(()).unwrap();
        let (h_hist, b_hist) = finish_get(hist_conn);
        assert!(h_hist.starts_with("HTTP/1.1 200 OK") && b_hist == r#"["hist"]"#);
    }

    #[test]
    fn full_history_queue_returns_503_without_blocking_accept() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap();
        let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let entered_tx = Mutex::new(Some(entered_tx));
        let release_rx = Mutex::new(release_rx);
        let active = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let peak = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let active_c = active.clone();
        let peak_c = peak.clone();

        std::thread::spawn(move || {
            http(
                listener,
                &Mutex::new(Served::default()),
                move |path| {
                    if path.starts_with("/history") {
                        let cur = active_c.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                        peak_c.fetch_max(cur, std::sync::atomic::Ordering::SeqCst);
                        if let Some(tx) = entered_tx.lock().unwrap().take() {
                            let _ = tx.send(());
                            let _ = release_rx.lock().unwrap().recv();
                        }
                        active_c.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                        return Some(format!(r#"{{"p":"{path}"}}"#));
                    }
                    None
                },
                || (),
                |_, _| None,
            )
        });

        // 1 in worker + HISTORY_QUEUE buffered in sync_channel.
        let mut held = Vec::new();
        held.push(open_get(at, "/history?i=0", "Host: 127.0.0.1\r\n"));
        entered_rx.recv_timeout(Duration::from_secs(2)).expect("first history job active");
        for i in 1..=HISTORY_QUEUE {
            held.push(open_get(at, &format!("/history?i={i}"), "Host: 127.0.0.1\r\n"));
        }
        // Give the accept loop a moment to enqueue all HISTORY_QUEUE requests.
        let (h_poll0, _) = http_get(at, "/poll", "Host: 127.0.0.1\r\n");
        assert!(h_poll0.starts_with("HTTP/1.1 200 OK"));

        // Next history request overflows the bounded queue -> fast 503 + Retry-After: 1.
        let (h_busy, b_busy) = http_get(at, "/history?overflow=1", "Host: 127.0.0.1\r\n");
        assert!(h_busy.starts_with("HTTP/1.1 503 Service Unavailable"), "{h_busy}");
        assert!(h_busy.contains("Retry-After: 1"), "{h_busy}");
        assert!(b_busy.is_empty());

        // /poll is completely unaffected while history queue is full.
        let (h_poll, _) = http_get(at, "/poll", "Host: 127.0.0.1\r\n");
        assert!(h_poll.starts_with("HTTP/1.1 200 OK"));

        release_tx.send(()).unwrap();
        for conn in held {
            let (h, _) = finish_get(conn);
            assert!(h.starts_with("HTTP/1.1 200 OK"), "{h}");
        }
        assert_eq!(peak.load(std::sync::atomic::Ordering::SeqCst), 1, "at most 1 history worker may run concurrently");
    }

    #[test]
    fn full_recent_queue_returns_503_without_spawning_workers() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap();
        let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let entered_tx = Mutex::new(Some(entered_tx));
        let release_rx = Mutex::new(release_rx);
        let active = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let peak = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let active_c = active.clone();
        let peak_c = peak.clone();

        std::thread::spawn(move || {
            http(
                listener,
                &Mutex::new(Served::default()),
                move |path| {
                    if path.starts_with("/recent") {
                        let cur = active_c.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                        peak_c.fetch_max(cur, std::sync::atomic::Ordering::SeqCst);
                        if let Some(tx) = entered_tx.lock().unwrap().take() {
                            let _ = tx.send(());
                            let _ = release_rx.lock().unwrap().recv();
                        }
                        active_c.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                        return Some(r#"{"ok":true}"#.into());
                    }
                    None
                },
                || (),
                |_, _| None,
            )
        });

        let mut held = Vec::new();
        held.push(open_get(at, "/recent", "Host: 127.0.0.1\r\n"));
        entered_rx.recv_timeout(Duration::from_secs(2)).expect("first recent job active");
        for i in 1..=RECENT_QUEUE {
            held.push(open_get(at, &format!("/recent?account={i}"), "Host: 127.0.0.1\r\n"));
        }
        let (h_poll0, _) = http_get(at, "/poll", "Host: 127.0.0.1\r\n");
        assert!(h_poll0.starts_with("HTTP/1.1 200 OK"));

        let (h_busy, _) = http_get(at, "/recent?account=999", "Host: 127.0.0.1\r\n");
        assert!(h_busy.starts_with("HTTP/1.1 503 Service Unavailable"), "{h_busy}");

        release_tx.send(()).unwrap();
        for conn in held {
            let (h, _) = finish_get(conn);
            assert!(h.starts_with("HTTP/1.1 200 OK"), "{h}");
        }
        assert_eq!(peak.load(std::sync::atomic::Ordering::SeqCst), 1, "at most 1 recent worker may run concurrently");
    }

    #[test]
    fn slow_get_keeps_account_query_and_204_semantics() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            http(
                listener,
                &Mutex::new(Served::default()),
                |path| match path {
                    "/history?account=2001" => Some(r#"{"account":2001}"#.into()),
                    "/recent?account=2001" => Some(r#"{"recent":2001}"#.into()),
                    _ => None,
                },
                || (),
                |_, _| None,
            )
        });

        let (h1, b1) = http_get(at, "/history?account=2001", "Host: 127.0.0.1\r\n");
        assert!(h1.starts_with("HTTP/1.1 200 OK") && b1 == r#"{"account":2001}"#);
        let (h2, b2) = http_get(at, "/recent?account=2001", "Host: 127.0.0.1\r\n");
        assert!(h2.starts_with("HTTP/1.1 200 OK") && b2 == r#"{"recent":2001}"#);
        let (h3, b3) = http_get(at, "/history/missing/curve", "Host: 127.0.0.1\r\n");
        assert!(h3.starts_with("HTTP/1.1 204 No Content") && b3.is_empty());
    }

    #[test]
    fn rejected_host_never_reaches_slow_worker() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap();
        let called = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let called_c = called.clone();
        std::thread::spawn(move || {
            http(
                listener,
                &Mutex::new(Served::default()),
                move |_| {
                    called_c.store(true, std::sync::atomic::Ordering::SeqCst);
                    Some("{}".into())
                },
                || (),
                |_, _| None,
            )
        });

        let (h1, _) = http_get(at, "/history", "Host: evil.example:5174\r\n");
        assert!(h1.starts_with("HTTP/1.1 403 Forbidden"));
        let (h2, _) = http_get(at, "/recent?account=1", "Host: evil.example:5174\r\n");
        assert!(h2.starts_with("HTTP/1.1 403 Forbidden"));
        assert!(!called.load(std::sync::atomic::Ordering::SeqCst), "rejected Host must never enter slow workers");
    }

    #[test]
    fn poll_delivers_joint_revision_without_advancing_live_len() {
        let state = Arc::new(Mutex::new(Served {
            generation: 1,
            battle: Some(r#"{"map":"test","date_time":"","allies":{"players":[]},"enemies":{"players":[]},"win":{}}"#.into()),
            live: vec![r#"{"clock":10.0,"live":{"sec":5,"p":0.5}}"#.into()],
            ..Default::default()
        }));
        let state_c = state.clone();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap();
        std::thread::spawn(move || http(listener, &state_c, |_| None, || (), |_, _| None));

        // 1) Initial /poll -> reset=true, joint=null
        let (h1, b1) = http_get(at, "/poll", "Host: 127.0.0.1\r\n");
        assert!(h1.starts_with("HTTP/1.1 200"));
        let v1: serde_json::Value = serde_json::from_str(&b1).unwrap();
        assert_eq!(v1["reset"], true);
        assert!(v1["joint"].is_null());
        let cursor1 = v1["cursor"].as_str().unwrap().to_string();

        // 2) Update Served.joint (e.g. delayed prediction or D19 clear) WITHOUT changing live.len()
        {
            let mut s = state.lock().unwrap();
            s.joint.rev = 1;
            s.joint.active = true;
            s.joint.p = Some(0.67);
            s.joint.damage_est = vec![(101, 25000)];
        }
        let (h2, b2) = http_get(at, "/poll", &format!("Host: 127.0.0.1\r\nX-Radar-Cursor: {cursor1}\r\n"));
        assert!(h2.starts_with("HTTP/1.1 200"));
        let v2: serde_json::Value = serde_json::from_str(&b2).unwrap();
        assert_eq!(v2["reset"], false);
        assert!(v2["live"].is_null(), "live frame must stay null when live.len() did not grow");
        assert_eq!(v2["joint"]["rev"], 1);
        assert_eq!(v2["joint"]["p"], 0.67);
        assert_eq!(v2["joint"]["damage_est"], serde_json::json!([[101, 25000]]));

        // 3) Same cursor2 -> joint is null when nothing changed
        let cursor2 = v2["cursor"].as_str().unwrap().to_string();
        let (_, b3) = http_get(at, "/poll", &format!("Host: 127.0.0.1\r\nX-Radar-Cursor: {cursor2}\r\n"));
        let v3: serde_json::Value = serde_json::from_str(&b3).unwrap();
        assert!(v3["joint"].is_null());
    }

    fn read_http_response(conn: &mut impl std::io::BufRead) -> (String, String) {
        let mut head = String::new();
        loop {
            let mut line = String::new();
            let n = conn.read_line(&mut line).unwrap();
            if n == 0 {
                break;
            }
            head.push_str(&line);
            if head.ends_with("\r\n\r\n") {
                break;
            }
        }
        let len = head
            .lines()
            .find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.eq_ignore_ascii_case("content-length").then(|| v.trim().parse::<usize>().ok())?
            })
            .unwrap_or(0);
        let mut body = vec![0u8; len];
        if len > 0 {
            conn.read_exact(&mut body).unwrap();
        }
        (head, String::from_utf8(body).unwrap())
    }

    #[test]
    fn keep_alive_reuses_connection_checks_host_per_request_and_closes_on_post() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(Served {
            generation: 1,
            battle: Some(r#"{"map":"Trap"}"#.into()),
            live: vec![r#"{"clock":130.0,"live":{"sec":130,"p":0.50}}"#.into()],
            frames: vec![sample_swing_frame(130, 0.50), sample_swing_frame(135, 0.66)],
            ..Default::default()
        }));
        let shared = state.clone();
        std::thread::spawn(move || http(listener, &shared, |_| None, || (), |_, _| None));

        let mut conn = TcpStream::connect(at).unwrap();
        conn.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let mut reader = std::io::BufReader::new(conn.try_clone().unwrap());

        // Pipelined GET /battle + GET /swings on one keep-alive connection.
        conn.write_all(
            b"GET /battle HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: keep-alive\r\n\r\n\
              GET /swings HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: keep-alive\r\n\r\n",
        )
        .unwrap();
        let (h1, b1) = read_http_response(&mut reader);
        assert!(h1.starts_with("HTTP/1.1 200 OK") && h1.contains("Connection: keep-alive"), "{h1}");
        assert_eq!(b1, r#"{"map":"Trap"}"#);
        let etag = h1.lines().find_map(|l| l.strip_prefix("ETag: ")).unwrap().trim().to_string();
        let (h2, b2) = read_http_response(&mut reader);
        assert!(h2.starts_with("HTTP/1.1 200 OK") && h2.contains("Connection: keep-alive"), "{h2}");
        assert!(!serde_json::from_str::<serde_json::Value>(&b2).unwrap().as_array().unwrap().is_empty());

        // Third request on the same socket gets 304 and stays alive.
        conn.write_all(format!("GET /battle HTTP/1.1\r\nHost: 127.0.0.1\r\nIf-None-Match: {etag}\r\nConnection: keep-alive\r\n\r\n").as_bytes()).unwrap();
        let (h3, b3) = read_http_response(&mut reader);
        assert!(h3.starts_with("HTTP/1.1 304 Not Modified") && h3.contains("Connection: keep-alive") && b3.is_empty(), "{h3}");

        // Bad Host on an already-trusted keep-alive socket is rejected and closed.
        conn.write_all(b"GET /battle HTTP/1.1\r\nHost: evil.example\r\nConnection: keep-alive\r\n\r\n").unwrap();
        let (h4, _) = read_http_response(&mut reader);
        assert!(h4.starts_with("HTTP/1.1 403 Forbidden") && h4.contains("Connection: close"), "{h4}");
        let mut eof = [0u8; 1];
        assert_eq!(reader.read(&mut eof).unwrap(), 0);

        // POST always replies Connection: close even when client asks keep-alive.
        let mut conn2 = TcpStream::connect(at).unwrap();
        conn2.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        conn2.write_all(format!("POST /refresh HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: http://tauri.localhost\r\n{KEY_HEADER}: {}\r\nConnection: keep-alive\r\n\r\n", key()).as_bytes()).unwrap();
        let mut reply = String::new();
        conn2.read_to_string(&mut reply).unwrap();
        assert!(reply.starts_with("HTTP/1.1 202 Accepted") && reply.contains("Connection: close"), "{reply}");
    }

    #[test]
    fn swings_cache_reuses_and_invalidates_on_frames_change() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(Served {
            generation: 1,
            battle: Some(r#"{"map":"Trap"}"#.into()),
            live: vec![r#"{"clock":130.0,"live":{"sec":130,"p":0.50}}"#.into()],
            frames: vec![sample_swing_frame(130, 0.50), sample_swing_frame(135, 0.66)],
            ..Default::default()
        }));
        let shared = state.clone();
        std::thread::spawn(move || http(listener, &shared, |_| None, || (), |_, _| None));

        let (_, s1) = http_get(at, "/swings", "Host: 127.0.0.1\r\n");
        let cached1 = state.lock().unwrap().swings_cache.as_ref().unwrap().1.clone();
        assert_eq!(&*cached1, s1);

        // Settlement appends only to `live`, leaving `frames` unchanged: cache Arc stays identical.
        let (_, poll1) = http_get(at, "/poll", "Host: 127.0.0.1\r\n");
        let cursor = serde_json::from_str::<serde_json::Value>(&poll1).unwrap()["cursor"].as_str().unwrap().to_string();
        state.lock().unwrap().live.push(r#"{"clock":501.0,"live":{"settled":true}}"#.into());
        let (_, poll2) = http_get(at, "/poll", &format!("Host: 127.0.0.1\r\n{CURSOR_HEADER}: {cursor}\r\n"));
        assert!(serde_json::from_str::<serde_json::Value>(&poll2).unwrap()["swings"].is_array());
        let cached2 = state.lock().unwrap().swings_cache.as_ref().unwrap().1.clone();
        assert!(Arc::ptr_eq(&cached1, &cached2));

        // Bumping frames_gen refreshes the cached entry.
        {
            let mut s = state.lock().unwrap();
            s.frames_gen = s.frames_gen.wrapping_add(1);
            s.frames[1] = sample_swing_frame(135, 0.80);
        }
        let (_, s2) = http_get(at, "/swings", "Host: 127.0.0.1\r\n");
        let cached3 = state.lock().unwrap().swings_cache.as_ref().unwrap().1.clone();
        assert!(!Arc::ptr_eq(&cached1, &cached3));
        assert_ne!(s1, s2);
    }

    #[test]
    fn keep_alive_idle_client_does_not_block_other_clients() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(Served {
            generation: 1,
            battle: Some(r#"{"map":"Trap"}"#.into()),
            ..Default::default()
        }));
        let shared = state.clone();
        std::thread::spawn(move || http(listener, &shared, |_| None, || (), |_, _| None));

        let mut idle = TcpStream::connect(at).unwrap();
        idle.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let mut reader = std::io::BufReader::new(idle.try_clone().unwrap());
        idle.write_all(b"GET /battle HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: keep-alive\r\n\r\n").unwrap();
        let (h, _) = read_http_response(&mut reader);
        assert!(h.starts_with("HTTP/1.1 200 OK") && h.contains("Connection: keep-alive"));

        let t0 = std::time::Instant::now();
        let (h2, _) = http_get(at, "/poll", "Host: 127.0.0.1\r\n");
        assert!(h2.starts_with("HTTP/1.1 200 OK"));
        assert!(t0.elapsed() < Duration::from_millis(500), "idle keep-alive blocked another client: {:?}", t0.elapsed());
    }

    #[test]
    fn battle_304_drops_state_and_meta_locks_before_write_all() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap();
        let mut client = TcpStream::connect(at).unwrap();
        let (mut server, _) = listener.accept().unwrap();
        let _ = server.set_nodelay(true);
        let _ = server.set_read_timeout(Some(Duration::from_secs(2)));
        let _ = client.set_read_timeout(Some(Duration::from_secs(3)));

        // Fill server->client TCP buffers completely so the 304 write_all blocks until client drains.
        server.set_nonblocking(true).unwrap();
        let zeros = [0u8; 16_384];
        let mut filler_bytes = 0usize;
        let mut quiet_rounds = 0u8;
        loop {
            let mut wrote = false;
            for chunk in [&zeros[..], &[0u8; 1024][..], &[0u8; 1][..]] {
                loop {
                    match server.write(chunk) {
                        Ok(0) => break,
                        Ok(n) => {
                            filler_bytes += n;
                            wrote = true;
                            assert!(filler_bytes < 64 * 1024 * 1024, "unexpectedly large loopback TCP buffer");
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(e) => panic!("unexpected write error while filling buffer: {e}"),
                    }
                }
            }
            if wrote {
                quiet_rounds = 0;
            } else {
                quiet_rounds += 1;
                if quiet_rounds >= 2 {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        server.set_nonblocking(false).unwrap();
        server.set_write_timeout(Some(Duration::from_secs(2))).unwrap();

        // Client asks for keep-alive /battle matching the ETag observe_battle will compute (version 1 -> 2).
        client
            .write_all(b"GET /battle HTTP/1.1\r\nHost: 127.0.0.1\r\nIf-None-Match: \"2\"\r\nConnection: keep-alive\r\n\r\n")
            .unwrap();

        let state = Mutex::new(Served { generation: 1, battle: Some(r#"{"v":1}"#.into()), ..Default::default() });
        let meta = Mutex::new(BattleMeta { version: 1, previous: None });
        let history = Arc::new(|_: &str| None::<String>);
        let import = Mutex::new(|| ());
        let long = Mutex::new(|_: &str, _: &str| None::<Job>);
        let (history_tx, _history_rx) = std::sync::mpsc::sync_channel::<SlowGet>(1);
        let (recent_tx, _recent_rx) = std::sync::mpsc::sync_channel::<SlowGet>(1);
        let own = [format!("http://127.0.0.1:{}", at.port()), format!("http://localhost:{}", at.port())];
        let ctx = ServerCtx {
            server_epoch: 1,
            state: &state,
            meta: &meta,
            history: &history,
            import: &import,
            long: &long,
            history_tx: &history_tx,
            recent_tx: &recent_tx,
            own: &own,
        };

        let done = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|scope| {
            let handle = scope.spawn(|| {
                let mut slot = Some(server);
                let mut pending = Vec::new();
                let next = handle_one(&ctx, &mut slot, &mut pending, true);
                done.store(true, Ordering::Release);
                drop(slot);
                next
            });

            // Wait until handle_one has run observe_battle (version 1 -> 2).
            // With M12 unfixed, locking state/meta here blocks until write_timeout (2s).
            let t0 = std::time::Instant::now();
            loop {
                let s_guard = state.lock().unwrap();
                let m_guard = meta.lock().unwrap();
                let observed = m_guard.version == 2;
                drop(m_guard);
                drop(s_guard);
                if observed {
                    break;
                }
                assert!(t0.elapsed() < Duration::from_secs(1), "timed out waiting for /battle observation");
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(
                t0.elapsed() < Duration::from_secs(1),
                "state/meta locks were held across stalled 304 write_all ({:?})",
                t0.elapsed()
            );

            // Confirm handle_one is genuinely stalled inside write_all while both locks remain free.
            std::thread::sleep(Duration::from_millis(50));
            assert!(!done.load(Ordering::Acquire), "304 write_all did not block; buffer saturation failed");
            assert!(state.try_lock().is_ok(), "ctx.state lock held during stalled 304 write_all");
            assert!(meta.try_lock().is_ok(), "ctx.meta lock held during stalled 304 write_all");

            // Drain filler bytes so write_all completes and verify the 304 response arrives intact.
            let mut remaining = filler_bytes;
            let mut sink = [0u8; 16_384];
            while remaining > 0 {
                let want = remaining.min(sink.len());
                let n = client.read(&mut sink[..want]).unwrap();
                assert!(n > 0, "unexpected EOF while draining filler");
                remaining -= n;
            }
            let mut reply = String::new();
            client.read_to_string(&mut reply).unwrap();
            assert!(
                reply.starts_with("HTTP/1.1 304 Not Modified\r\n") && reply.contains("ETag: \"2\"\r\n") && reply.contains("Connection: keep-alive\r\n"),
                "unexpected 304 reply: {reply}"
            );

            assert!(matches!(handle.join().unwrap(), Next::KeepAlive(_)));
        });
    }

    #[test]
    fn trusted_post_reads_body_before_locking_long() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap();
        let mut client = TcpStream::connect(at).unwrap();
        let (server, _) = listener.accept().unwrap();
        let _ = server.set_nodelay(true);
        let _ = server.set_read_timeout(Some(Duration::from_secs(1)));
        let _ = server.set_write_timeout(Some(Duration::from_secs(2)));
        let _ = client.set_read_timeout(Some(Duration::from_secs(3)));

        // Send a trusted POST head and only half the body so body() blocks waiting for the rest.
        let head = format!(
            "POST {LAYOUT} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nOrigin: http://tauri.localhost\r\n{KEY_HEADER}: {}\r\nContent-Length: 10\r\n\r\nabcde",
            at.port(),
            key(),
        );
        client.write_all(head.as_bytes()).unwrap();

        let state = Mutex::new(Served::default());
        let meta = Mutex::new(BattleMeta { version: 1, previous: None });
        let history = Arc::new(|_: &str| None::<String>);
        let import = Mutex::new(|| ());
        let long_called = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let long_called_c = long_called.clone();
        let long = Mutex::new(move |path: &str, data: &str| -> Option<Job> {
            long_called_c.store(true, Ordering::Release);
            let saved = format!("{{\"saved\":\"{data}\"}}");
            (path == LAYOUT).then(|| Box::new(move || saved) as Job)
        });
        let (history_tx, _history_rx) = std::sync::mpsc::sync_channel::<SlowGet>(1);
        let (recent_tx, _recent_rx) = std::sync::mpsc::sync_channel::<SlowGet>(1);
        let own = [format!("http://127.0.0.1:{}", at.port()), format!("http://localhost:{}", at.port())];
        let ctx = ServerCtx {
            server_epoch: 1,
            state: &state,
            meta: &meta,
            history: &history,
            import: &import,
            long: &long,
            history_tx: &history_tx,
            recent_tx: &recent_tx,
            own: &own,
        };

        let started = std::sync::atomic::AtomicBool::new(false);
        let done = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|scope| {
            let mut client = client;
            let handle = scope.spawn(|| {
                let mut slot = Some(server);
                let mut pending = Vec::new();
                started.store(true, Ordering::Release);
                let next = handle_one(&ctx, &mut slot, &mut pending, false);
                done.store(true, Ordering::Release);
                drop(slot);
                next
            });

            let wait_start = std::time::Instant::now();
            while !started.load(Ordering::Acquire) {
                assert!(wait_start.elapsed() < Duration::from_secs(1), "worker thread did not start");
                std::thread::sleep(Duration::from_millis(1));
            }

            // Give handle_one plenty of time to finish read_head and stall inside body().
            // If ctx.long is locked before body(), try_lock() fails here.
            let stall_start = std::time::Instant::now();
            while stall_start.elapsed() < Duration::from_millis(150) {
                assert!(!done.load(Ordering::Acquire), "handle_one exited before remaining POST body arrived");
                assert!(!long_called.load(Ordering::Acquire), "long handler called before full POST body arrived");
                let guard = long.try_lock().expect("ctx.long lock held while reading stalled POST body");
                drop(guard);
                std::thread::sleep(Duration::from_millis(5));
            }

            // Finish sending the POST body and verify the job runs with the full payload.
            client.write_all(b"fghij").unwrap();
            let mut reply = String::new();
            client.read_to_string(&mut reply).unwrap();
            assert!(
                reply.starts_with("HTTP/1.1 200 OK\r\n") && reply.ends_with("\r\n\r\n{\"saved\":\"abcdefghij\"}"),
                "unexpected POST reply: {reply}"
            );
            assert!(long_called.load(Ordering::Acquire), "long handler was not called");
            assert!(matches!(handle.join().unwrap(), Next::Done));
        });
    }

    #[test]
    fn model_status_reports_lib_id_and_edition() {
        let state = Arc::new(Mutex::new(Served::default()));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap();
        std::thread::spawn(move || http(listener, &state, |_| None, || (), |_, _| None));

        let (head, body) = http_get(at, "/model-status", "Host: 127.0.0.1\r\n");
        assert!(head.starts_with("HTTP/1.1 200"));
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["lib_id"], radar_joint::LIB_ID);
        assert_eq!(v["linked_external"], radar_joint::LINKED_EXTERNAL);
        assert!(v["edition"].is_string());
    }

    #[test]
    fn oversized_or_truncated_post_bodies_are_rejected() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap();
        let reached = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen = reached.clone();
        std::thread::spawn(move || {
            http(
                listener,
                &Mutex::new(Served::default()),
                |_| None,
                || (),
                move |path, body| {
                    seen.lock().unwrap().push(format!("{path}:{body}"));
                    Some(Box::new(|| r#"{"ok":true}"#.to_string()) as Job)
                },
            )
        });
        let send = |raw: &[u8]| {
            let mut conn = TcpStream::connect(at).unwrap();
            conn.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            conn.write_all(raw).unwrap();
            let _ = conn.shutdown(std::net::Shutdown::Write);
            let mut reply = String::new();
            let _ = conn.read_to_string(&mut reply);
            reply
        };
        let too_big = format!(
            "POST {LAYOUT} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nOrigin: http://tauri.localhost\r\n{KEY_HEADER}: {}\r\nContent-Length: {}\r\n\r\n",
            at.port(),
            key(),
            MAX_BODY + 1,
        );
        assert!(send(too_big.as_bytes()).starts_with("HTTP/1.1 413"));
        let short = format!(
            "POST {LAYOUT} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nOrigin: http://tauri.localhost\r\n{KEY_HEADER}: {}\r\nContent-Length: 20\r\n\r\nabc",
            at.port(),
            key(),
        );
        assert!(send(short.as_bytes()).starts_with("HTTP/1.1 400"));
        assert!(reached.lock().unwrap().is_empty(), "invalid POST body reached handler: {:?}", *reached.lock().unwrap());
    }
}
