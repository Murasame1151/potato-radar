//! Just enough HTTP for the UI on the same machine: GETs with JSON bodies, read by the app and its layout page (no other
//! web page: no CORS, and a request for another host name is refused), and a few POSTs.
use crate::serve::Served;
use radar_core::live;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime};

/// Pages allowed to change something here: the app's window only. Any web page can send a POST to 127.0.0.1, but
/// the browser always names the page it came from.
const ORIGINS: [&str; 1] = ["http://tauri.localhost"];

/// In the data folder: this run's key (`key`), which every POST carries in `KEY_HEADER`. Any process on the machine,
/// another Windows user's too, can name the app's window as its origin; only this user's can read the file.
pub const KEY_FILE: &str = "local-api.key";
pub const KEY_HEADER: &str = "X-Radar-Key";

/// A new random key every run of the server.
pub(crate) fn key() -> &'static str {
    static KEY: OnceLock<String> = OnceLock::new();
    KEY.get_or_init(|| {
        let mut b = [0u8; 16];
        ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut b).expect("the system's randomness");
        b.iter().map(|x| format!("{x:02x}")).collect()
    })
}

/// A request for this machine by name: after DNS rebinding a web page asks as its own origin, under its own host name.
/// None (no Host) is a program, not a browser.
fn local_host(head: &str) -> bool {
    headers(head, "host").all(|h| matches!(h.split_once(':').map_or(h, |(name, _)| name), "127.0.0.1" | "localhost"))
}

const MAX_HEAD: usize = 1 << 16;

enum Head {
    Ok(String, Vec<u8>),
    Empty,
    TooLarge,
    Bad,
}

/// The head of a request, read until its blank line (a browser's passes 8 KiB with the cookies other 127.0.0.1
/// services set), and the bytes of the body read with it. Incomplete or oversized heads are rejected.
fn read_head(conn: &mut TcpStream) -> Head {
    let (mut got, mut buf) = (Vec::new(), [0u8; 8192]);
    let split = loop {
        let n = match conn.read(&mut buf) {
            Ok(n @ 1..) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            _ if got.is_empty() => return Head::Empty,
            _ => return Head::Bad,
        };
        got.extend_from_slice(&buf[..n]);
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
    };
    let rest = got.split_off(split);
    // the head alone is text for sure: a body may stop in the middle of a character
    match String::from_utf8(got) {
        Ok(head) => Head::Ok(head, rest),
        Err(_) => Head::Bad,
    }
}

/// where it reads and saves the layout.
const LAYOUT_PAGE: &str = include_str!("layout.html");
pub(crate) const LAYOUT: &str = "/layout.json";
const GUIDE: [(&str, &[u8]); 2] = [("/layout/old.png", include_bytes!("guide/old.png")), ("/layout/now.png", include_bytes!("guide/now.png"))];

/// The values of header `name` in a request's head.
fn headers<'a>(head: &'a str, name: &'a str) -> impl Iterator<Item = &'a str> {
    head.lines().skip(1).take_while(|l| !l.is_empty()).filter_map(|l| l.split_once(':')).filter(move |(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.trim())
}

/// (method, path, whether the Origin header is one of `ORIGINS`) of a request's head.
fn parse_request(head: &str) -> (&str, &str, bool) {
    let mut first = head.lines().next().unwrap_or_default().split_whitespace();
    (first.next().unwrap_or_default(), first.next().unwrap_or_default(), headers(head, "origin").next().is_some_and(|o| ORIGINS.contains(&o)))
}

/// Work a POST asks for that takes seconds (a backup): it runs on a thread of its own, which answers with the JSON it returns.
pub(crate) type Job = Box<dyn FnOnce() -> String + Send>;

/// What follows the head of a request whose first bytes are `first`: read on until Content-Length is there.
fn body(conn: &mut TcpStream, head: &str, first: &[u8]) -> String {
    let length = headers(head, "content-length").next().and_then(|v| v.parse().ok()).unwrap_or(0usize).min(1 << 16);
    let mut body = first.to_vec();
    let mut buf = [0u8; 4096];
    while body.len() < length {
        let Ok(n @ 1..) = conn.read(&mut buf) else { break };
        body.extend_from_slice(&buf[..n]);
    }
    body.truncate(length);
    String::from_utf8_lossy(&body).into_owned()
}

/// Serves one connection at a time. `/history…` and `/recent` come from `history`, which reads files: outside the lock.
/// `import` starts the replay import (POST /import). `long` takes the POSTs it knows (path, body) and hands back their work.
pub(crate) fn http(listener: TcpListener, state: &Mutex<Served>, history: impl Fn(&str) -> Option<String>, import: impl Fn(), long: impl Fn(&str, &str) -> Option<Job>) {
    let mut version = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_nanos();
    let mut previous = String::new();
    // the layout page is served from here: it may save its layout, and nothing else
    let port = listener.local_addr().map_or(0, |a| a.port());
    let own = [format!("http://127.0.0.1:{port}"), format!("http://localhost:{port}")];
    for mut conn in listener.incoming().flatten() {
        // one that asks nothing (browsers open some in advance) must not hold up the rest
        let _ = conn.set_read_timeout(Some(Duration::from_millis(500)));
        let (request, first) = match read_head(&mut conn) {
            Head::Ok(head, rest) => (head, rest),
            Head::Empty => continue,
            Head::TooLarge => {
                let _ = conn.write_all(b"HTTP/1.1 431 Request Header Fields Too Large\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                continue;
            }
            Head::Bad => {
                let _ = conn.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                continue;
            }
        };
        let request = request.as_str();
        if !local_host(request) {
            let _ = conn.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            continue;
        }
        let (method, path, trusted) = parse_request(request);
        let trusted = trusted || path == LAYOUT && headers(request, "origin").next().is_some_and(|o| own.iter().any(|x| x == o));
        // and the key of this run, which only this Windows user can read
        let trusted = trusted && headers(request, KEY_HEADER).next() == Some(key());
        if method == "POST" {
            if let Some(job) = trusted.then(|| long(path, &body(&mut conn, request, &first))).flatten() {
                std::thread::spawn(move || {
                    let answer = job();
                    let _ = conn.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}", answer.len()).as_bytes());
                });
                continue;
            }
            let status = match (path, trusted) {
                ("/refresh", true) => {
                    state.lock().unwrap().refresh = true;
                    "202 Accepted"
                }
                ("/import", true) => {
                    import();
                    "202 Accepted"
                }
                ("/refresh" | "/import" | "/backup/export" | "/backup/import" | "/replay-view" | "/recent7" | "/feedback" | LAYOUT, false) => "403 Forbidden",
                _ => "404 Not Found",
            };
            let _ = conn.write_all(format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes());
            continue;
        }
        let head = "Cache-Control: no-store\r\nConnection: close\r\n";
        // the app opens it with the key in the query (`?key=`), which the page sends back with its save
        if path.split('?').next() == Some("/layout") {
            let _ = conn.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n{head}\r\n{LAYOUT_PAGE}", LAYOUT_PAGE.len()).as_bytes());
            continue;
        }
        if let Some((_, png)) = GUIDE.iter().find(|(p, _)| *p == path) {
            let _ = conn.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\n{head}\r\n", png.len()).as_bytes());
            let _ = conn.write_all(png);
            continue;
        }
        let mut etag = String::new();
        let body = if path.starts_with("/history") || path == "/recent" || path.starts_with("/recent?") || path == LAYOUT {
            history(path)
        } else {
            let s = state.lock().unwrap();
            match (path, &s.battle) {
                ("/battle", Some(battle)) => {
                    if *battle != previous {
                        previous.clone_from(battle);
                        version += 1;
                    }
                    drop(s);
                    let tag = format!("\"{version}\"");
                    etag = format!("ETag: {tag}\r\n");
                    if headers(request, "If-None-Match").any(|v| v == tag) {
                        let _ = conn.write_all(format!("HTTP/1.1 304 Not Modified\r\n{etag}{head}\r\n").as_bytes());
                        continue;
                    }
                    Some(previous.clone())
                }
                ("/live", _) => s.live.last().cloned(),
                // the newest release as the shared cache told it: the window looks for an update when it is newer
                ("/latest", _) => radar_core::relay::latest().and_then(|v| serde_json::to_string(&v).ok()),
                ("/frames", Some(_)) => Some(format!("[{}]", s.live.join(","))),
                // where the win probability of the battle on show has swung so far, and why
                ("/swings", Some(_)) => serde_json::to_string(&live::swings::swings(&s.frames)).ok(),
                _ => None,
            }
        };
        let reply = match body {
            Some(b) => format!("HTTP/1.1 200 OK\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\n{etag}{head}\r\n{b}", b.len()),
            None => format!("HTTP/1.1 204 No Content\r\n{head}\r\n"),
        };
        let _ = conn.write_all(reply.as_bytes());
    }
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
        let post = |origin: &str| ask(format!("POST /layout.json HTTP/1.1\r\n{origin}{KEY_HEADER}: {}\r\nContent-Length: 2\r\n\r\n{{}}", key()));
        // the page itself, under either name of this machine
        assert!(post(&format!("Origin: http://127.0.0.1:{}\r\n", at.port())).ends_with("{\"saved\": {}}"));
        assert!(post(&format!("Origin: http://localhost:{}\r\n", at.port())).ends_with("{\"saved\": {}}"));
        // any other page, or a page on another port of this machine, may not
        for bad in ["Origin: https://evil.example\r\n".to_string(), "Origin: http://127.0.0.1:1\r\n".into(), String::new()] {
            assert!(post(&bad).starts_with("HTTP/1.1 403"), "{bad}");
        }
        // and the page's origin gets no other POST
        let refresh = ask(format!("POST /refresh HTTP/1.1\r\nOrigin: http://127.0.0.1:{}\r\n\r\n", at.port()));
        assert!(refresh.starts_with("HTTP/1.1 403"));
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

    #[test]
    fn latest_endpoint_returns_204_before_hint_and_json_string_after() {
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
}
