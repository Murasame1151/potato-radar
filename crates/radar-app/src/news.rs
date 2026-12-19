//! first start of the version for the window after the update and deleted once that window is closed (AGENTS.md,
//! 2026-12-18: "以后都做成小包吧，方便下载exe的人也能拉取到"). This exe's own notes name each picture with its SHA-256,
//! so a picture is taken only as this build knows it, whichever line or zip it came over.
use crate::changelog::Entry;
use crate::update;
use ring::digest;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::time::timeout;

const MAX: u64 = 100 * 1024;
const MOST: usize = 32;
/// A picture is drawn at half its pixels: made at twice the size for a sharp one on a 150–200 % screen.
pub const SHARP: f32 = 2.0;

/// The pictures taken in, by their hash, for the kit, which asks for one by its number for as long as the program runs.
static TAKEN: Mutex<Vec<(String, &'static [u8], (u32, u32))>> = Mutex::new(Vec::new());

/// The picture with hash `want` if it is taken in: its number for the kit and its size in pixels. By hash, not name: a
/// later release's notes may give another picture an old name.
pub fn picture(want: &str) -> Option<(u8, (u32, u32))> {
    let taken = TAKEN.lock().ok()?;
    taken.iter().position(|(sha, ..)| sha == want).map(|i| (i as u8, taken[i].2))
}

/// The bytes of picture `i`; only numbers `picture` handed out are drawn.
pub fn bytes(i: u8) -> &'static [u8] {
    TAKEN.lock().ok().and_then(|t| t.get(i as usize).map(|p| p.1)).unwrap_or_default()
}

/// Width and height of a PNG, if `png` is one of a sensible size.
fn size(png: &[u8]) -> Option<(u32, u32)> {
    if !png.starts_with(b"\x89PNG\r\n\x1a\n") || png.get(12..16)? != b"IHDR" {
        return None;
    }
    let side = |at: usize| Some(u32::from_be_bytes(png.get(at..at + 4)?.try_into().ok()?));
    let (w, h) = (side(16)?, side(20)?);
    ((1..=4096).contains(&w) && (1..=4096).contains(&h)).then_some((w, h))
}

/// A name the notes may give a picture: also the name of its file, so nothing that leaves the folder, and no device
/// name Windows keeps for itself.
fn plain(name: &str) -> bool {
    let stem = name.strip_suffix(".png").unwrap_or("");
    let device = ["con", "prn", "aux", "nul"].contains(&stem) || (stem.len() == 4 && (stem.starts_with("com") || stem.starts_with("lpt")) && stem.as_bytes()[3].is_ascii_digit());
    (1..=40).contains(&stem.len()) && stem.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') && !stem.starts_with('-') && !device
}

fn sha(bytes: &[u8]) -> String {
    update::hex(digest::digest(&digest::SHA256, bytes).as_ref())
}

/// `png` taken in if it is the picture the notes name by `want`, its hash: kept for the rest of the run.
fn take(want: &str, png: Vec<u8>) -> bool {
    // the hash first: nothing else is read of bytes that are not the picture
    if png.len() as u64 > MAX || sha(&png) != want {
        return false;
    }
    let Some(dims) = size(&png) else { return false };
    let Ok(mut taken) = TAKEN.lock() else { return false };
    if !taken.iter().any(|(sha, ..)| sha == want) && taken.len() < u8::MAX as usize {
        taken.push((want.into(), Box::leak(png.into_boxed_slice()), dims));
    }
    true
}

/// Where the pictures wait between their download and the window: in the data folder, not beside the exe.
pub fn dir() -> PathBuf {
    radar_core::data::dir().join("news")
}

/// Every picture of `entries` in every language (name, hash, release), at most `MOST` a release, with a name `plain`
/// takes: the language can be switched while the window is open.
fn wanted<'a>(entries: &[&'a Entry]) -> Vec<(&'a str, &'a str, &'a str)> {
    entries
        .iter()
        .flat_map(|e| e.items.iter().flat_map(|i| i.imgs.iter().flatten()).filter(|(name, _)| plain(name)).take(MOST).map(|(name, sha)| (name.as_str(), sha.as_str(), e.version.as_str())))
        .collect()
}

/// Takes in the pictures of `entries`: from `dir` those already there, the others out of their release's zip over the
/// first line that hands over the right ones, written to `dir` too. Whether any were taken now. Blocks: for a thread
/// of its own.
pub fn fetch(entries: &[&Entry], dir: &Path) -> bool {
    fetch_over(entries, dir, &update::lines(), &STOP)
}

/// Set once the window is closed: a `fetch` still running asks no further line and writes nothing more.
static STOP: AtomicBool = AtomicBool::new(false);

/// The window is closed: the pictures are not wanted any more.
pub fn stop() {
    STOP.store(true, Ordering::Relaxed);
}

/// `fetch` over `lines`, until `stop` is set; with no lines, only what `dir` has (the renders take the pictures from
/// the assets).
pub(crate) fn fetch_over(entries: &[&Entry], dir: &Path, lines: &[String], stop: &AtomicBool) -> bool {
    let mut got = false;
    let mut missing: Vec<(&str, &str, &str)> = Vec::new();
    for (name, want, version) in wanted(entries) {
        if stop.load(Ordering::Relaxed) {
            return got;
        }
        if picture(want).is_some() {
            continue;
        }
        // read only a file of at most MAX bytes, in a folder of our own
        let path = dir.join(name);
        let small = radar_core::own::dir(dir) && std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file() && m.len() <= MAX);
        if small && std::fs::read(&path).is_ok_and(|png| take(want, png)) {
            got = true;
        } else {
            missing.push((name, want, version));
        }
    }
    let Ok(client) = update::client() else { return got };
    let mut versions: Vec<&str> = missing.iter().map(|m| m.2).collect();
    versions.dedup();
    for version in versions {
        if stop.load(Ordering::Relaxed) {
            return got;
        }
        let url =|line: &str| format!("{line}/releases/download/v{}/potato-radar-v{0}-news.zip", version.trim_start_matches('v'));
        let of_it: Vec<_> = missing.iter().filter(|m| m.2 == version).collect();
        let found = update::block(async {
            for line in lines {
                if stop.load(Ordering::Relaxed) {
                    return None;
                }
                let Ok(Ok(resp)) = timeout(update::wait(update::PACE.answer), client.get(url(line)).send()).await else { continue };
                if !resp.status().is_success() {
                    continue;
                }
                // a line that hands over something else is left for the next
                let Ok(Some(zip)) = timeout(update::wait(update::PACE.stall), update::capped(resp, MOST as u64 * (MAX + 1024))).await else { continue };
                let Ok(mut zip) = radar_core::zip::Archive::open(Cursor::new(zip)) else { continue };
                let pictures: Vec<_> = of_it.iter().filter_map(|(name, want, _)| zip.size(name).filter(|&n| n <= MAX).and_then(|_| zip.read(name).ok()).filter(|png| sha(png) == *want).map(|png| (*name, *want, png))).collect();
                if pictures.len() == of_it.len() {
                    return Some(pictures);
                }
            }
            None
        })
        .flatten();
        for (name, want, png) in found.into_iter().flatten() {
            // a picture the window cannot draw is not kept, and none once the window is closed
            if stop.load(Ordering::Relaxed) || size(&png).is_none() {
                continue;
            }
            // kept for the next start only as a convenience: a half-written file fails its hash there and is fetched
            // again. Written as a new file, so never through a link someone left under the name (Gemini review 2)
            let path = dir.join(name);
            if std::fs::create_dir_all(dir).is_ok() && radar_core::own::dir(dir) && radar_core::own::remove_file(&path).is_ok() {
                let _ = std::fs::OpenOptions::new().write(true).create_new(true).open(&path).and_then(|mut f| std::io::Write::write_all(&mut f, &png));
            }
            got |= take(want, png);
        }
    }
    got
}

/// Deletes from `dir` the pictures any release of this build's notes names, and `dir` itself once it is empty: what
/// `fetch` left, after the window is closed or when it will not open again. Nothing else in `dir` is touched, and
/// nothing at all when `dir` is a link to another folder.
pub fn clean(log: &[Entry], dir: &Path) {
    if !radar_core::own::dir(dir) {
        return;
    }
    for (name, _) in log.iter().flat_map(|e| &e.items).flat_map(|i| i.imgs.iter().flatten()) {
        if plain(name) {
            let _ = radar_core::own::remove_file(&dir.join(name));
        }
    }
    // fails, and so keeps it, while anything else is in it
    let _ = std::fs::remove_dir(dir);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::changelog;

    fn png(w: u32, h: u32, fill: u8) -> Vec<u8> {
        let mut out = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        out.extend(w.to_be_bytes());
        out.extend(h.to_be_bytes());
        out.extend([fill; 20]);
        out
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("potato-radar-news-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn a_name_that_could_leave_the_folder_is_not_a_picture() {
        for good in ["a.png", "switch-2.png", &format!("{}.png", "a".repeat(40))] {
            assert!(plain(good), "{good}");
        }
        for bad in ["../a.png", "a/b.png", "a\\b.png", "A.png", "a.PNG", ".png", "-a.png", "a.png.exe", "a", "c:a.png", "con.png", "nul.png", "com1.png", "lpt9.png", &format!("{}.png", "a".repeat(41))] {
            assert!(!plain(bad), "{bad}");
        }
        assert!(plain("com.png") && plain("console.png"));
    }

    #[test]
    fn a_picture_is_taken_only_as_its_hash_says() {
        let p = png(480, 120, 1);
        assert_eq!(size(&p), Some((480, 120)));
        assert_eq!(size(&png(0, 1, 1)), None);
        assert_eq!(size(&png(5000, 1, 1)), None);
        assert_eq!(size(b"GIF89a"), None);
        // a header cut short anywhere is no picture, and no panic (Gemini review 2026-12-18)
        for cut in 0..24 {
            assert_eq!(size(&p[..cut]), None, "{cut}");
            assert!(!take(&sha(&p[..cut]), p[..cut].to_vec()));
        }
        assert!(!take(&sha(b"other"), p.clone()));
        assert_eq!(picture(&sha(&p)), None);
        let mut big = p.clone();
        big.resize(MAX as usize + 1, 0);
        assert!(!take(&sha(&big), big));
        assert!(take(&sha(&p), p.clone()));
        let (i, dims) = picture(&sha(&p)).unwrap();
        assert_eq!((bytes(i), dims), (p.as_slice(), (480, 120)));
    }

    /// The folder is a junction to another: nothing in that other folder is deleted (Gemini review 2026-12-18).
    #[test]
    fn a_linked_folder_is_left_alone() {
        let (elsewhere, link) = (scratch("elsewhere"), scratch("link"));
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::write(elsewhere.join("kept.png"), "x").unwrap();
        let made = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(&link).arg(&elsewhere).output().unwrap();
        assert!(made.status.success(), "{made:?}");
        let log = changelog::parse("## 0.3.0 2026-12-20\n注意 a\n  img kept.png 00\n");
        clean(&log, &link);
        assert!(elsewhere.join("kept.png").exists());
        std::fs::remove_dir(&link).unwrap();
        std::fs::remove_dir_all(&elsewhere).unwrap();
    }

    /// The window closed before the fetch began: even a picture already in the folder is not taken in (Gemini review 3).
    #[test]
    fn a_stopped_fetch_takes_in_nothing() {
        let cached = png(14, 14, 5);
        let log = changelog::parse(&format!("## 0.3.2 2026-12-22\n注意 a\n  img stopped.png {}\n", sha(&cached)));
        let dir = scratch("stopped");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("stopped.png"), &cached).unwrap();
        assert!(!fetch_over(&log.iter().collect::<Vec<_>>(), &dir, &[], &AtomicBool::new(true)));
        assert_eq!(picture(&sha(&cached)), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A link left under a picture's name in a folder of our own: the picture is not written through it, and the
    /// file it points to stays as it was (Gemini review 2). A picture whose hash is right but whose size is not is not
    /// written at all.
    #[test]
    fn a_picture_is_never_written_through_a_link() {
        let (a, flat) = (png(12, 12, 3), png(0, 12, 4));
        let text = format!("## 0.3.1 2026-12-21\n注意 a\n  img link-a.png {}\n改进 b\n  img link-flat.png {}\n", sha(&a), sha(&flat));
        let log = changelog::parse(&text);
        let entries: Vec<&Entry> = log.iter().collect();
        let zip = crate::update::tests::zipped(&[("link-a.png", &a), ("link-flat.png", &flat)]);
        let (line, _) = crate::update::tests::serve(vec![("/releases/download/v0.3.1/potato-radar-v0.3.1-news.zip".into(), zip)]);
        let (dir, outside) = (scratch("file-link"), scratch("outside"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("target.txt"), "mine").unwrap();
        // a file symlink needs developer mode or admin; without it the case cannot be set up here
        if std::os::windows::fs::symlink_file(outside.join("target.txt"), dir.join("link-a.png")).is_ok() {
            assert!(fetch_over(&entries, &dir, std::slice::from_ref(&line), &AtomicBool::new(false)));
            assert_eq!(std::fs::read_to_string(outside.join("target.txt")).unwrap(), "mine");
            std::fs::remove_file(dir.join("link-a.png")).unwrap();
        } else {
            assert!(fetch_over(&entries, &dir, std::slice::from_ref(&line), &AtomicBool::new(false)));
            assert_eq!(std::fs::read(dir.join("link-a.png")).unwrap(), a);
            std::fs::remove_file(dir.join("link-a.png")).unwrap();
        }
        assert!(!dir.join("link-flat.png").exists());
        std::fs::remove_dir(&dir).unwrap();
        std::fs::remove_dir_all(&outside).unwrap();
    }

    /// A zip as the release has it, served over a test line; the folder as the window leaves it.
    #[test]
    fn pictures_come_out_of_their_zip_and_go_once_seen() {
        let (a, b, a_en) = (png(10, 10, 7), png(20, 10, 8), png(30, 10, 9));
        let text = format!("## 0.3.0 2026-12-20\n注意 a\n  img fetch-a.png {}\n  img-en fetch-a-en.png {}\n改进 b\n  img fetch-b.png {}\n", sha(&a), sha(&a_en), sha(&b));
        let log = changelog::parse(&text);
        let entries: Vec<&Entry> = log.iter().collect();
        let zip = crate::update::tests::zipped(&[("fetch-a.png", &a), ("fetch-a-en.png", &a_en), ("fetch-b.png", &b), ("other.png", &a)]);
        let bad = crate::update::tests::zipped(&[("fetch-a.png", &b), ("fetch-a-en.png", &a_en), ("fetch-b.png", &a)]);
        let (good, _) = crate::update::tests::serve(vec![("/releases/download/v0.3.0/potato-radar-v0.3.0-news.zip".into(), zip)]);
        let (wrong, _) = crate::update::tests::serve(vec![("/releases/download/v0.3.0/potato-radar-v0.3.0-news.zip".into(), bad)]);
        let dir = scratch("fetch");
        // the window already closed: nothing asked, nothing written (Gemini review 2)
        assert!(!fetch_over(&entries, &dir, std::slice::from_ref(&good), &AtomicBool::new(true)) && !dir.exists());
        // a line with other pictures under the names is passed over for the next
        assert!(fetch_over(&entries, &dir, &[wrong, good], &AtomicBool::new(false)));
        assert_eq!(picture(&sha(&a)).map(|p| p.1), Some((10, 10)));
        assert_eq!(picture(&sha(&b)).map(|p| p.1), Some((20, 10)));
        // the English picture too, and an English window picks it; Japanese falls back to the Chinese one
        assert_eq!(picture(&sha(&a_en)).map(|p| p.1), Some((30, 10)));
        assert_eq!(log[0].items[0].img(crate::lang::Lang::En).map(|p| p.0.as_str()), Some("fetch-a-en.png"));
        assert_eq!(log[0].items[0].img(crate::lang::Lang::Ja).map(|p| p.0.as_str()), Some("fetch-a.png"));
        assert_eq!(std::fs::read(dir.join("fetch-b.png")).unwrap(), b);
        assert!(!dir.join("other.png").exists());
        // seen: the pictures go, and the folder with them; something else in it keeps the folder
        std::fs::write(dir.join("mine.txt"), "x").unwrap();
        clean(&log, &dir);
        assert!(!dir.join("fetch-a.png").exists() && !dir.join("fetch-a-en.png").exists() && dir.join("mine.txt").exists());
        std::fs::remove_file(dir.join("mine.txt")).unwrap();
        clean(&log, &dir);
        assert!(!dir.exists());
    }
}
