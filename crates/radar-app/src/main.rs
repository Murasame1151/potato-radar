//! Desktop app, one file: a window drawn with Win32 and Direct2D (the user's own toolkit, `kit`) with
//! `radar-cli serve` running beside it for as long as the window is open. The server is this same exe started
//! again with `serve`; the replay definitions are built in too (build.rs), the win models are in the linked win module. The window reads the battle, the live estimate
//! and the history from that server on 127.0.0.1:5174, so nothing else has to be started by hand.
//! `radar-app PORT` opens only the window, for the server on that port; with `RADAR_PORT` set, the window starts its
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod app;
mod battle;
mod lang;
mod recent;
mod review;
mod update;
mod view;

use kit::window::{self, Config};
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command};
use std::sync::Mutex;

include!(concat!(env!("OUT_DIR"), "/defs.rs"));

/// The server beside the window, while there is one.
static SERVER: Mutex<Option<Child>> = Mutex::new(None);
/// How many times `serve` has started a server: the window's follower takes the battle afresh when it moves.
pub static STARTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// (Re)starts the server on `port`, following `game`, or the install played last when that is None, with the win
/// model of 设置 (`prefs.model`, `prefs.personal`).
pub fn serve(port: u16, game: Option<&Path>, prefs: view::Prefs) {
    // waited for: the port has to be free for the new one
    stop();
    *SERVER.lock().unwrap_or_else(|e| e.into_inner()) = start_server(port, game, prefs);
    STARTS.fetch_add(1, std::sync::atomic::Ordering::Release);
}

pub fn friends_mod(game: &Path, on: bool) {
    // shortcut: a game folder that will not take it says nothing (the window has no log); friends then show as
    // numbers, never by name. Upgrade to a note in 设置 if users report it.
    let _ = radar_core::streamer::keep_mod(game, on);
}

/// Stops the server and waits until it is gone.
pub fn stop() {
    if let Some(mut old) = SERVER.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let _ = old.kill();
        let _ = old.wait();
    }
}

/// This exe as `radar-cli serve`; None when it will not start (the window then keeps waiting for a battle).
fn start_server(port: u16, game: Option<&Path>, prefs: view::Prefs) -> Option<Child> {
    let mut cmd = Command::new(std::env::current_exe().ok()?);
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
    cmd.spawn().ok()
}

/// `dir`\serve.log, to take what the server reports (each battle's timings, lookups that failed): without a console
/// that was lost, and a battle could not be looked into afterwards. Started afresh once it has passed 1 MB.
fn server_log(dir: &Path) -> Option<std::fs::File> {
    let path = dir.join("serve.log");
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > 1 << 20) {
        let _ = std::fs::remove_file(&path);
    }
    std::fs::create_dir_all(dir).ok()?;
    std::fs::OpenOptions::new().create(true).append(true).open(path).ok()
}

/// Removes the copies of the win models older versions wrote to `parent`\app-<id>: the models are in the win module now
fn remove_unpacked(parent: &Path) {
    for old in std::fs::read_dir(parent).into_iter().flatten().flatten().filter(|e| e.file_name().to_string_lossy().starts_with("app-")) {
        // a copy an older version still open is using cannot be renamed: it stays whole, and goes next time
        let gone = old.path().with_extension("gone");
        if std::fs::rename(old.path(), &gone).is_ok() {
            let _ = std::fs::remove_dir_all(gone);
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
    let port = given.or_else(|| std::env::var("RADAR_PORT").ok()?.parse().ok()).unwrap_or(5174);
    let config = Config { title: "海猴通鉴", class: "PotatoRadar", size: app::SIZE, min: app::MIN, icon: Some(1) };
    // the window starts its own server (Radar::new) unless it was given one
    // what an update left behind: the program this one replaced
    std::thread::spawn(update::clean);
    std::thread::spawn(|| remove_unpacked(&radar_core::data::dir().join("model")));
    std::thread::spawn(|| update::place(&radar_core::data::dir()));
    let closed = window::run(config, |start| app::Radar::new(port, given.is_none(), start));
    if let Some(mut child) = SERVER.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let _ = child.kill();
    }
    closed.expect("窗口打不开");
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
