//! Just enough HTTP for the UI on the same machine: GETs with JSON bodies for any origin, and a few POSTs.
use crate::serve::Served;
use radar_core::live;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

/// Pages allowed to change something here: the app's window only. Any web page can send a POST to 127.0.0.1, but
/// the browser always names the page it came from.
const ORIGINS: [&str; 1] = ["http://tauri.localhost"];

/// where it reads and saves the layout.
const LAYOUT_PAGE: &str = include_str!("layout.html");
pub(crate) const LAYOUT: &str = "/layout.json";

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
        let mut buf = [0u8; 8192]; // a browser's request head is past 1 KB at times, and Origin is near its end
        // one that asks nothing (browsers open some in advance) must not hold up the rest
        let _ = conn.set_read_timeout(Some(Duration::from_millis(500)));
        let Ok(n @ 1..) = conn.read(&mut buf) else { continue };
        // the head alone is text for sure: a body may stop in the middle of a character
        let split = buf[..n].windows(4).position(|w| w == b"\r\n\r\n").map_or(n, |i| i + 4);
        let request = std::str::from_utf8(&buf[..split]).unwrap_or_default();
        let (method, path, trusted) = parse_request(request);
        let trusted = trusted || path == LAYOUT && headers(request, "origin").next().is_some_and(|o| own.iter().any(|x| x == o));
        if method == "POST" {
            if let Some(job) = trusted.then(|| long(path, &body(&mut conn, request, &buf[split..n]))).flatten() {
                std::thread::spawn(move || {
                    let answer = job();
                    let _ = conn.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nAccess-Control-Allow-Origin: *\r\nConnection: close\r\n\r\n{answer}", answer.len()).as_bytes());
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
                ("/refresh" | "/import" | "/backup/export" | "/backup/import" | "/replay-view" | "/recent7" | LAYOUT, false) => "403 Forbidden",
                _ => "404 Not Found",
            };
            let _ = conn.write_all(format!("HTTP/1.1 {status}\r\nAccess-Control-Allow-Origin: *\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes());
            continue;
        }
        let head = "Access-Control-Allow-Origin: *\r\nCache-Control: no-store\r\nConnection: close\r\n";
        if path == "/layout" {
            let _ = conn.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n{head}\r\n{LAYOUT_PAGE}", LAYOUT_PAGE.len()).as_bytes());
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
    fn only_the_apps_own_pages_start_an_import() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap();
        let (kick, kicked) = std::sync::mpsc::channel();
        std::thread::spawn(move || http(listener, &Mutex::new(Served::default()), |_| None, move || kick.send(()).unwrap(), |_, _| None));
        let post = |origin: &str| {
            let mut conn = std::net::TcpStream::connect(at).unwrap();
            conn.write_all(format!("POST /import HTTP/1.1\r\n{origin}\r\n").as_bytes()).unwrap();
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
        let asked = send("Origin: http://tauri.localhost\r\n", &[&path[..4], &path[4..]]);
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
        let page = ask("GET /layout HTTP/1.1\r\n\r\n".into());
        assert!(page.starts_with("HTTP/1.1 200") && page.contains("text/html") && page.contains("阵容自定义"));
        assert!(ask("GET /layout.json HTTP/1.1\r\n\r\n".into()).ends_with("\r\n\r\n{\"ape\":true}"));
        let post = |origin: &str| ask(format!("POST /layout.json HTTP/1.1\r\n{origin}Content-Length: 2\r\n\r\n{{}}"));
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
}
