//! Desktop app, one file: a window drawn with Win32 and Direct2D (the user's own toolkit, `kit`) with
//! `radar-cli serve` running beside it for as long as the window is open. The server is this same exe started
//! again with `serve`; the replay definitions are built in too (build.rs), the win models are in the linked win module. The window reads the battle, the live estimate
//! and the history on the loopback port Windows assigns to that server.
//! `radar-app PORT` opens only the window, for the server on that port; with `RADAR_PORT` set, the window starts its
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod app;
mod battle;
mod changelog;
mod lang;
mod news;
mod recent;
mod review;
mod update;
mod view;

use kit::window::{self, Config};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

include!(concat!(env!("OUT_DIR"), "/defs.rs"));

/// The server beside the window, while there is one, with what it was started with: `watch` starts it again so.
static SERVER: Mutex<Option<Server>> = Mutex::new(None);
static PORT_REPORTED: std::sync::Condvar = std::sync::Condvar::new();
const PORT_WAIT: Duration = Duration::from_secs(15);
/// How many times `serve` has started a server: the window's follower takes the battle afresh when it moves.
pub static STARTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

struct Backend {
    process: Child,
    // A separate slot per launch: a late reply from a stopped child cannot redirect the next one.
    bound: Arc<OnceLock<u16>>,
}

struct Server {
    /// None when it would not start.
    child: Option<Backend>,
    port: u16,
    game: Option<PathBuf>,
    prefs: view::Prefs,
    since: Instant,
    /// Exits in a row, each soon after its start; when it is started again, once it has exited.
    fails: u32,
    due: Option<Instant>,
}

/// (Re)starts the server on `port`, following `game`, or the install played last when that is None, with the win
/// model of 设置 (`prefs.model`, `prefs.personal`).
pub fn serve(port: u16, game: Option<&Path>, prefs: view::Prefs) {
    // waited for: the port has to be free for the new one
    stop();
    let mut slot = SERVER.lock().unwrap_or_else(|e| e.into_inner());
    // Bump generation after the old child has exited and before exposing the new one so every
    // reply that could come from the old child carries an older generation.
    STARTS.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    let child = start_server(port, game, prefs);
    *slot = Some(Server { child, port, game: game.map(Path::to_path_buf), prefs, since: Instant::now(), fails: 0, due: None });
}

/// Whether the server the window started is running (not exited, not waiting to be started again).
pub fn running() -> bool {
    SERVER.lock().unwrap_or_else(|e| e.into_inner()).as_mut().and_then(|s| s.child.as_mut()).is_some_and(|c| matches!(c.process.try_wait(), Ok(None)))
}

/// A positive positional port is for a window following an external server.
fn server_port(port: u16) -> Option<u16> {
    port_with_wait(port, Duration::ZERO)
}

/// Only request workers wait. The window checks readiness without waiting for the pipe or the watchdog.
fn port_with_wait(port: u16, wait: Duration) -> Option<u16> {
    if port != 0 {
        return Some(port);
    }
    let mut server = if wait.is_zero() {
        SERVER.try_lock().ok()?
    } else {
        let slot = SERVER.lock().unwrap_or_else(|e| e.into_inner());
        PORT_REPORTED.wait_timeout_while(slot, wait, |s| {
            s.as_ref().and_then(|s| s.child.as_ref()).is_some_and(|c| c.bound.get().is_none())
        }).unwrap_or_else(|e| e.into_inner()).0
    };
    let child = server.as_mut()?.child.as_mut()?;
    let port = *child.bound.get()?;
    (port != 0 && matches!(child.process.try_wait(), Ok(None))).then_some(port)
}

fn report_port(bound: &OnceLock<u16>, port: u16) {
    // Hold the same lock as the predicate above so a report cannot race the start of the wait.
    let _slot = SERVER.lock().unwrap_or_else(|e| e.into_inner());
    let _ = bound.set(port);
    PORT_REPORTED.notify_all();
}

/// After a server that ran for `ran` exited, with `fails` such exits before it: the count now, and how long till it
/// 「后台退出后重起」).
fn after_exit(ran: Duration, fails: u32) -> (u32, Duration) {
    let fails = if ran >= Duration::from_secs(120) { 1 } else { fails + 1 };
    (fails, Duration::from_secs([3, 10, 30, 60][(fails as usize - 1).min(3)]))
}

/// Starts the window's server again whenever it has exited (a port taken, no game found, a crash): before, the
/// window waited for a battle forever (user, 2026-12-18: "三个都是大问题，派新单子去修"). `stop` takes it out of
/// `SERVER` first, so a stop or a restart from 设置 is no exit here. Runs for as long as the window.
fn watch() {
    loop {
        std::thread::sleep(Duration::from_secs(1));
        let mut slot = SERVER.lock().unwrap_or_else(|e| e.into_inner());
        let Some(s) = slot.as_mut() else { continue };
        if let Some(due) = s.due {
            if Instant::now() >= due {
                STARTS.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                (s.child, s.since, s.due) = (start_server(s.port, s.game.as_deref(), s.prefs), Instant::now(), None);
            }
            continue;
        }
        let code = match s.child.as_mut().map(|c| c.process.try_wait()) {
            Some(Ok(None) | Err(_)) => continue,
            Some(Ok(Some(status))) => status.code().map_or("无".into(), |c| c.to_string()),
            None => "没起来".into(),
        };
        let (fails, wait) = after_exit(s.since.elapsed(), s.fails);
        (s.fails, s.due) = (fails, Some(Instant::now() + wait));
        if let Some(mut log) = server_log(&radar_core::data::dir()) {
            use std::io::Write;
            let _ = writeln!(log, "后台退出了(退出码 {code})，{} 秒后重起", wait.as_secs());
        }
    }
}

pub fn friends_mod(game: &Path, on: bool) -> std::io::Result<()> {
    radar_core::streamer::keep_mod(game, on)
}

/// Stops the server and waits until it is gone.
pub fn stop() {
    if let Some(mut old) = SERVER.lock().unwrap_or_else(|e| e.into_inner()).take().and_then(|s| s.child) {
        PORT_REPORTED.notify_all();
        let _ = old.process.kill();
        let _ = old.process.wait();
    }
}

/// This exe as `radar-cli serve`; None when it will not start (the window then keeps waiting for a battle).
fn start_server(port: u16, game: Option<&Path>, prefs: view::Prefs) -> Option<Backend> {
    let mut cmd = Command::new(std::env::current_exe().ok()?);
    let port = std::env::var("RADAR_PORT").ok().and_then(|v| v.parse::<u16>().ok()).unwrap_or(port);
    cmd.args(["serve", "--karma", "--yuyuko", "--port", &port.to_string(), "--model", prefs.model.arg()]);
    if prefs.personal {
        cmd.arg("--personal");
    }
    // neither till the window about them is answered (`Prefs::share_asked`)
    if prefs.relay && prefs.share_asked {
        cmd.arg("--relay");
        let modes: Vec<&str> = radar_core::upload::MODES.iter().zip(prefs.uploads).filter(|(_, on)| *on).map(|(m, _)| *m).collect();
        if !modes.is_empty() {
            cmd.args(["--upload", &modes.join(",")]);
        }
    }
    if prefs.stats && prefs.share_asked {
        cmd.args(["--beat", update::running()]);
    }
    if let Some(game) = game {
        cmd.arg("--game").arg(game);
    }
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW: no console beside the app window
    if let Some(log) = server_log(&radar_core::data::dir()) {
        cmd.stderr(log);
    }
    launch(&mut cmd).ok()
}

fn launch(cmd: &mut Command) -> std::io::Result<Backend> {
    use std::io::{BufRead, BufReader};
    let mut process = cmd.env("RADAR_REPORT_PORT", "1").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
    let pipe = process.stdout.take().expect("piped stdout");
    let bound = Arc::new(OnceLock::new());
    let ready = bound.clone();
    // Game discovery may take a while. Never wait for the child on the window thread.
    std::thread::spawn(move || {
        let port = BufReader::new(pipe).lines().next().and_then(Result::ok).and_then(|s| s.parse().ok());
        report_port(&ready, port.unwrap_or(0));
    });
    Ok(Backend { process, bound })
}

/// `dir`\serve.log, to take what the server reports (each battle's timings, lookups that failed): without a console
/// that was lost, and a battle could not be looked into afterwards. Started afresh once it has passed 1 MB.
fn server_log(dir: &Path) -> Option<std::fs::File> {
    let path = dir.join("serve.log");
    if std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file() && m.len() > 1 << 20) {
        let _ = radar_core::own::remove_file(&path);
    }
    if !radar_core::own::absent(&path) && !radar_core::own::file(&path) {
        return None;
    }
    std::fs::create_dir_all(dir).ok()?;
    std::fs::OpenOptions::new().create(true).append(true).open(path).ok()
}

/// Removes the copies of the win models older versions wrote to `parent`\app-<id>: the models are in the win module now
fn remove_unpacked(parent: &Path) {
    if !radar_core::own::dir(parent) {
        return;
    }
    for old in std::fs::read_dir(parent).into_iter().flatten().flatten() {
        if !old.file_name().to_string_lossy().starts_with("app-") {
            continue;
        }
        if !old.file_type().is_ok_and(|t| t.is_dir() && !t.is_symlink()) {
            continue;
        }
        // a copy an older version still open is using cannot be renamed: it stays whole, and goes next time
        let mut gone = old.path().into_os_string();
        gone.push(".gone");
        let gone = PathBuf::from(gone);
        if std::fs::rename(old.path(), &gone).is_ok() {
            let _ = radar_core::own::remove_dir_all(&gone);
        }
    }
}

fn main() {
    radar_core::live::defs::register(DEFS);
    let arg = std::env::args().nth(1);
    if arg.as_deref() == Some("serve") {
        if let Err(e) = radar_cli::run() {
            eprintln!("{e:#}");
            std::process::exit(1);
        }
        return;
    }
    let given: Option<u16> = arg.and_then(|a| a.parse().ok());
    let port = given.unwrap_or(radar_cli::DEFAULT_PORT);
    let config = Config { title: "海猴通鉴", class: "PotatoRadar", size: app::SIZE, min: app::MIN, icon: Some(1) };
    // the window starts its own server (Radar::new) unless it was given one
    // what an update left behind: the program this one replaced
    std::thread::spawn(update::clean);
    std::thread::spawn(|| remove_unpacked(&radar_core::data::dir().join("model")));
    std::thread::spawn(|| update::place(&radar_core::data::dir()));
    if given.is_none() {
        std::thread::spawn(watch);
    }
    let closed = window::run(config, |start| app::Radar::new(port, given.is_none(), start));
    stop();
    closed.expect("窗口打不开");
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A server that exits is started again, slower each time it dies at its start, never giving up; one that had run a
    /// while starts the count afresh (2026-12-18: an exited server left the window waiting forever).
    #[test]
    fn an_exited_server_is_started_again_slower_each_time() {
        let soon = Duration::from_secs(1);
        let mut fails = 0;
        let mut waits = Vec::new();
        for _ in 0..6 {
            let wait;
            (fails, wait) = after_exit(soon, fails);
            waits.push(wait.as_secs());
        }
        assert_eq!(waits, [3, 10, 30, 60, 60, 60]);
        assert_eq!(after_exit(Duration::from_secs(600), fails), (1, Duration::from_secs(3)));
    }

    #[test]
    fn the_copies_of_older_versions_go() {
        let parent = std::env::temp_dir().join(format!("potato-radar-old-copies-{}", std::process::id()));
        std::fs::create_dir_all(parent.join("export")).unwrap();
        for old in ["app-1", "app-2/defs"] {
            std::fs::create_dir_all(parent.join(old)).unwrap();
        }
        std::fs::write(parent.join("app-1").join("win_live.json"), b"{}").unwrap();
        remove_unpacked(&parent);
        let left: Vec<String> = std::fs::read_dir(&parent).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        std::fs::remove_dir_all(&parent).unwrap();
        assert_eq!(left, ["export"]);
    }

    #[test]
    fn remove_unpacked_skips_files_avoids_dot_collision_and_ignores_junctions() {
        let root = std::env::temp_dir().join(format!("potato-radar-unpacked-safe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let parent = root.join("model");
        std::fs::create_dir_all(parent.join("export")).unwrap();
        std::fs::create_dir_all(parent.join("app-1.2")).unwrap();
        std::fs::create_dir_all(parent.join("app-1.3")).unwrap();
        std::fs::write(parent.join("app-1.2").join("win_live.json"), b"{}").unwrap();
        std::fs::write(parent.join("app-1.3").join("win_live.json"), b"{}").unwrap();
        std::fs::write(parent.join("app-notes.txt"), b"keep").unwrap();
        std::fs::write(parent.join("app-1.gone"), b"keep").unwrap();

        #[cfg(windows)]
        let outside = {
            let o = root.join("outside");
            std::fs::create_dir_all(&o).unwrap();
            std::fs::write(o.join("keep.txt"), b"keep").unwrap();
            radar_core::own::junction(&parent.join("app-x"), &o).unwrap();
            o
        };

        remove_unpacked(&parent);

        assert!(!parent.join("app-1.2").exists());
        assert!(!parent.join("app-1.3").exists());
        assert!(parent.join("export").is_dir());
        assert_eq!(std::fs::read(parent.join("app-notes.txt")).unwrap(), b"keep");
        assert!(!parent.join("app-notes.gone").exists());
        assert_eq!(std::fs::read(parent.join("app-1.gone")).unwrap(), b"keep");

        #[cfg(windows)]
        {
            assert!(!radar_core::own::absent(&parent.join("app-x")));
            assert!(outside.join("keep.txt").is_file());

            let outside2 = root.join("outside2");
            std::fs::create_dir_all(outside2.join("app-1")).unwrap();
            std::fs::write(outside2.join("app-1").join("win_live.json"), b"{}").unwrap();
            let linked_parent = root.join("linked-model");
            radar_core::own::junction(&linked_parent, &outside2).unwrap();
            remove_unpacked(&linked_parent);
            assert!(outside2.join("app-1").join("win_live.json").is_file());
        }

        let _ = std::fs::remove_dir_all(&root);
    }
}
