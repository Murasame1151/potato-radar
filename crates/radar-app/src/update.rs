//! the newest release is, asked of every line at once; the release's zip comes over whichever line is fast enough,
//! is checked against that file, and the exe in it takes the running program's place. Every request is a plain GET:
//! nothing about the user or the machine is sent.
use crate::changelog;
use ring::{digest, signature};
use serde::Deserialize;
use std::future::Future;
use std::io::Write;
use std::path::Path;
use std::time::{Duration, Instant};
use tokio::time::timeout;

/// exe as another version than the exe believes it is, which every client would fetch again at each start.
const STAMP: &str = concat!("potato-radar-version=", env!("RADAR_VERSION"), ";");
/// The running version: the crate's, unless a test build is told otherwise (build.rs).
pub fn running() -> &'static str {
    // through a black box, so that the mark is in the exe whole
    let stamp = std::hint::black_box(STAMP);
    &stamp[21..stamp.len() - 1]
}
const KEY: &str = match option_env!("RADAR_UPDATE_KEY") {
    Some(k) => k,
    None => "e4dae9e64a1abdc8a44c67d6078b51b6ef1f43a373f183b411d0f32e2224746b",
};
macro_rules! repo {
    () => {
        "github.com/Simohara/potato-radar"
    };
}
const GITHUB: &str = concat!("https://", repo!());
/// 条线路」); the first is also the manual download link. They are other people's servers: what they hand over counts
/// only once it is checked.
const MIRRORS: [&str; 8] = [
    concat!("https://gh-proxy.org/https://", repo!()),
    concat!("https://cors.isteed.cc/", repo!()),
    concat!("https://gh.ddlc.top/https://", repo!()),
    concat!("https://gh.idayer.com/https://", repo!()),
    concat!("https://gitproxy.mrhjx.cn/https://", repo!()),
    concat!("https://cdn.crashmc.com/https://", repo!()),
    concat!("https://cdn.gh-proxy.org/https://", repo!()),
    concat!("https://ghproxy.cxkpro.top/https://", repo!()),
];
/// The first line of what a release's signature covers; then version, exe, size, hash and the notes, a line each.
const SIGNED: &str = "potato-radar-update-1";

// why an update did not happen, as the user is told
pub const DOWN: &str = "连不上更新服务器";
/// The lines answer, but the newest release has no `latest.json`: it was published before there was one.
pub const ABSENT: &str = "没查到更新信息";
pub const FORGED: &str = "更新信息校验不过";
pub const BROKEN: &str = "下载的文件校验不过，已删除";
pub const SHUT: &str = "程序所在的文件夹不能写";
pub const FULL: &str = "磁盘空间不够";
pub const STUCK: &str = "新版已换好，重开程序即可";
/// Another copy of the program in the same folder is updating it.
pub const BUSY: &str = "另一个窗口正在更新";

const ERROR_ACCESS_DENIED: i32 = 5;
const ERROR_SHARING_VIOLATION: i32 = 32;
const DELETE: u32 = 0x0001_0000;
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
const ERROR_HANDLE_DISK_FULL: i32 = 39;
const ERROR_DISK_FULL: i32 = 112;
/// Fixed, bounded set of backup extensions beside the exe; `swap` picks the first free one and `clean_beside`
/// removes only these exact names (never wildcards, globs, or directory listings).
const OLD_EXTS: [&str; 10] = ["old", "old1", "old2", "old3", "old4", "old5", "old6", "old7", "old8", "old9"];

fn is_disk_full(err: &std::io::Error) -> bool {
    err.kind() == std::io::ErrorKind::StorageFull
        || matches!(err.raw_os_error(), Some(ERROR_HANDLE_DISK_FULL | ERROR_DISK_FULL))
}

/// Maps a local filesystem error during an update to the user-facing reason: full disk vs unwritable folder.
fn disk_reason(err: &std::io::Error) -> &'static str {
    if is_disk_full(err) { FULL } else { SHUT }
}

/// What the zip's own signature covers first; then version, zip name, size and hash, a line each.
const PACKED: &str = "potato-radar-update-zip-1";
/// What the release notes' signature covers first; then the version and the whole text.
const LOGGED: &str = "potato-radar-update-log-1";
const EXPECTED: &str = "expected.json";

#[derive(Deserialize, Clone, Debug, PartialEq)]
pub struct Release {
    pub version: String,
    exe: String,
    pub size: u64,
    sha256: String,
    pub notes: Vec<String>,
    sig: String,
    /// The release's zip, the exe in it, under a signature of its own: what this program downloads. It sits beside
    /// the fields above, which v0.1.1 reads and signs alone, so v0.1.1 still takes the release and fetches the exe.
    /// Absent before 0.1.2; then the exe is fetched here too.
    #[serde(default)]
    zip: Option<Zip>,
    /// The release notes of this release and those before it in four languages (`changelog.rs`), under a signature of
    /// their own; clients before them pass both over. Absent before the window that lists them.
    #[serde(default)]
    changelog: Option<String>,
    #[serde(default)]
    changelog_sig: String,
}
#[derive(Deserialize, Clone, Debug, PartialEq)]
struct Zip {
    name: String,
    size: u64,
    sha256: String,
    sig: String,
}
/// A file of a release, as signed: its name in the release, size and SHA-256.
struct Asset<'a> {
    name: &'a str,
    size: u64,
    sha256: &'a str,
}

impl Release {
    /// `text` as a release, if `key` signed all of it and it names a plain exe (and zip).
    fn parse(text: &str, key: &[u8]) -> Option<Release> {
        let r: Release = serde_json::from_str(text).ok()?;
        let size = r.size.to_string();
        let signed: Vec<&str> = [SIGNED, &r.version, &r.exe, &size, &r.sha256].into_iter().chain(r.notes.iter().map(String::as_str)).collect();
        signed_by(key, &signed, &r.sig)?;
        if let Some(z) = &r.zip {
            signed_by(key, &[PACKED, &r.version, &z.name, &z.size.to_string(), &z.sha256], &z.sig)?;
            plain(&z.name, ".zip").then_some(())?;
        }
        if let Some(log) = &r.changelog {
            signed_by(key, &[LOGGED, &r.version, log], &r.changelog_sig)?;
        }
        // signed or not, the names go into an address and the version is compared
        (plain(&r.exe, ".exe") && version(&r.version).is_some()).then_some(r)
    }
    /// What is downloaded: the zip, or the exe of a release without one.
    fn asset(&self) -> Asset<'_> {
        match &self.zip {
            Some(z) => Asset { name: &z.name, size: z.size, sha256: &z.sha256 },
            None => Asset { name: &self.exe, size: self.size, sha256: &self.sha256 },
        }
    }
    /// Bytes to download.
    pub fn bytes(&self) -> u64 {
        self.asset().size
    }
    /// What it changed since `running`, newest first: its signed log, else its plain notes.
    pub fn log(&self, running: &str) -> Vec<changelog::Entry> {
        match &self.changelog {
            Some(text) => changelog::parse(text).into_iter().filter(|e| newer(&e.version, running) && !newer(&e.version, &self.version)).collect(),
            None => vec![changelog::plain(&self.version, &self.notes)],
        }
    }
}

fn signed_by(key: &[u8], lines: &[&str], sig: &str) -> Option<()> {
    signature::UnparsedPublicKey::new(&signature::ED25519, key).verify(lines.join("\n").as_bytes(), &unhex::<64>(sig)?).ok()
}
fn plain(name: &str, ext: &str) -> bool {
    name.ends_with(ext) && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

fn unhex<const N: usize>(s: &str) -> Option<[u8; N]> {
    let mut out = [0; N];
    if s.len() != 2 * N || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}
pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// `1.2.3` or `1.2.3-rc.1`, with or without a leading v, as something to compare: a pre-release comes before its
/// release.
// shortcut: pre-releases compare as text (rc.10 before rc.2), compare their numbers once one is ever published as
// latest; GitHub's `latest` is never a pre-release
fn version(s: &str) -> Option<([u64; 3], bool, &str)> {
    let s = s.strip_prefix('v').unwrap_or(s);
    let (core, pre) = s.split_once('-').map_or((s, None), |(c, p)| (c, Some(p)));
    if let Some(p) = pre
        && (p.is_empty() || !p.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'-')))
    {
        return None;
    }
    let mut n = core.split('.').map(|p| p.parse::<u64>().ok().filter(|_| p.bytes().all(|b| b.is_ascii_digit())));
    let v = [n.next()??, n.next()??, n.next()??];
    n.next().is_none().then_some((v, pre.is_none(), pre.unwrap_or("")))
}
/// `found` is a later version than `running`; false when either is not a version.
pub fn newer(found: &str, running: &str) -> bool {
    matches!((version(found), version(running)), (Some(a), Some(b)) if a > b)
}

/// How patiently a line is met.
#[derive(Clone, Copy)]
pub struct Pace {
    /// Seconds a line has to connect and start answering.
    pub answer: f64,
    /// A download that after `probe` seconds runs below `slow` bytes a second is left for the next line.
    pub probe: f64,
    pub slow: f64,
    /// Seconds without a byte that end a download.
    pub stall: f64,
    /// Seconds the other lines still have after the first signed answer, unless GitHub itself gave it: a mirror may
    /// hand over an older release it kept, and the newest of what comes in by then is taken.
    pub grace: f64,
}
/// 200 kB/s: below that the zip (4 MB) takes over 20 seconds.
pub const PACE: Pace = Pace { answer: 8.0, probe: 5.0, slow: 200e3, stall: 15.0, grace: 1.5 };

fn slow(got: u64, secs: f64, pace: Pace) -> bool {
    secs >= pace.probe && (got as f64) < pace.slow * secs
}
/// Of the lines that were left for being slow, the least slow.
fn fastest(speeds: &[Option<f64>]) -> Option<usize> {
    speeds.iter().enumerate().filter_map(|(i, s)| Some((i, (*s)?))).max_by(|a, b| a.1.total_cmp(&b.1)).map(|a| a.0)
}

/// Where releases are asked for, in the order to try. `RADAR_UPDATE_URL` (comma separated) replaces them all, for
/// the tests; what comes from there is checked like the rest.
pub(crate) fn lines() -> Vec<String> {
    match std::env::var("RADAR_UPDATE_URL") {
        Ok(given) => given.split(',').map(|s| s.trim().to_owned()).collect(),
        Err(_) => std::iter::once(GITHUB).chain(MIRRORS).map(str::to_owned).collect(),
    }
}

pub(crate) fn wait(secs: f64) -> Duration {
    Duration::from_secs_f64(secs)
}

/// The page a user can download the newest exe from by hand when no line answers the program: the first mirror,
/// since GitHub itself is what many cannot reach (`lines()` keeps it first).
pub fn manual() -> String {
    let lines = lines();
    format!("{}/releases/latest/download/radar-app.exe", lines.get(1).unwrap_or(&lines[0]))
}

/// What a line said when asked for `latest.json`.
enum Heard {
    Down,
    /// It answers, and has no such file.
    Absent,
    /// A file that is not a release `key` signed.
    Forged,
    Good(Release),
}

async fn hear(client: &reqwest::Client, url: &str, key: &[u8]) -> Heard {
    let Ok(resp) = client.get(url).send().await else { return Heard::Down };
    // only "no such file" is Absent; a line that is busy or broken (429, 5xx) is down
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Heard::Absent;
    }
    if !resp.status().is_success() {
        return Heard::Down;
    }
    let Some(all) = capped(resp, 1 << 16).await else { return Heard::Down };
    String::from_utf8(all).ok().and_then(|text| Release::parse(&text, key)).map_or(Heard::Forged, Heard::Good)
}

/// The whole body, or None when it breaks off or runs past 64 KiB (as unpacked): a release or an address file is a
/// few kilobytes, and whatever sends more is not one.
pub(crate) async fn capped(mut resp: reqwest::Response, cap: u64) -> Option<Vec<u8>> {
    let mut all = Vec::new();
    while let Some(chunk) = resp.chunk().await.ok()? {
        all.extend_from_slice(&chunk);
        if all.len() as u64 > cap {
            return None;
        }
    }
    Some(all)
}

/// Asks every line at once for `latest.json`. Once one hands over a release that `key` signed, the others have
/// `pace.grace` more (none, if that was GitHub itself, the first line), and the newest release heard is taken: a
/// mirror cannot hold the user back by replaying an older one. Returns it and the lines in the order to download
/// from: those that told of it, fastest first; the other lines that answered; then the rest as listed.
async fn ask(client: &reqwest::Client, lines: &[String], key: &[u8], pace: Pace) -> Result<(Vec<usize>, Release), &'static str> {
    let mut set = tokio::task::JoinSet::new();
    for (i, line) in lines.iter().enumerate() {
        let (client, url, key) = (client.clone(), format!("{line}/releases/latest/download/latest.json"), key.to_vec());
        set.spawn(async move { (i, timeout(wait(pace.answer), hear(&client, &url, &key)).await.unwrap_or(Heard::Down)) });
    }
    let (mut heard, mut until) = (Vec::new(), None);
    loop {
        let next = match until {
            Some(t) => match tokio::time::timeout_at(t, set.join_next()).await {
                Ok(next) => next,
                Err(_) => break,
            },
            None => set.join_next().await,
        };
        let (i, h) = match next {
            Some(Ok(got)) => got,
            Some(Err(_)) => continue,
            None => break,
        };
        let good = matches!(h, Heard::Good(_));
        heard.push((i, h));
        if good && i == 0 {
            break;
        }
        if good && until.is_none() {
            until = Some(tokio::time::Instant::now() + wait(pace.grace));
        }
    }
    // from the last heard back: of the newest, the first heard
    let newest = heard.iter().rev().filter_map(|h| if let Heard::Good(r) = &h.1 { Some(r) } else { None }).max_by_key(|r| version(&r.version));
    let Some(r) = newest.cloned() else {
        let why = |what: fn(&Heard) -> bool| heard.iter().any(|h| what(&h.1));
        return Err(if why(|h| matches!(h, Heard::Forged)) { FORGED } else if why(|h| matches!(h, Heard::Absent)) { ABSENT } else { DOWN });
    };
    let mut order: Vec<usize> = heard.iter().filter(|h| matches!(&h.1, Heard::Good(g) if g.version == r.version)).map(|h| h.0).collect();
    order.extend(heard.iter().filter(|h| !matches!(h.1, Heard::Down)).map(|h| h.0));
    order.extend(0..lines.len());
    let mut seen = vec![false; lines.len()];
    order.retain(|&i| !std::mem::replace(&mut seen[i], true));
    Ok((order, r))
}

enum Got {
    Whole,
    /// Left for being slow, at this many bytes a second.
    Slow(f64),
    Failed,
    /// Not the file the release names.
    Bad,
    /// This machine cannot write it (full disk or unwritable folder): no other line does better.
    Disk(&'static str),
}

/// `url` into `to`, counted and hashed on the way. `hurry`: a slow line is left.
async fn fetch(client: &reqwest::Client, url: &str, to: &Path, r: &Asset<'_>, pace: Pace, hurry: bool, progress: &dyn Fn(u64)) -> Got {
    let Ok(Ok(mut resp)) = timeout(wait(pace.answer), client.get(url).send()).await else { return Got::Failed };
    if !resp.status().is_success() {
        return Got::Failed;
    }
    if resp.content_length().is_some_and(|n| n != r.size) {
        return Got::Bad;
    }
    let mut file = match alone(to) {
        Ok(f) => f,
        Err(e) => return Got::Disk(held_or_disk(&e)),
    };
    let (mut hash, mut got, start) = (digest::Context::new(&digest::SHA256), 0u64, Instant::now());
    loop {
        match timeout(wait(pace.stall), resp.chunk()).await {
            Ok(Ok(Some(chunk))) => {
                got += chunk.len() as u64;
                if got > r.size {
                    return Got::Bad;
                }
                if let Err(e) = file.write_all(&chunk) {
                    return Got::Disk(disk_reason(&e));
                }
                hash.update(&chunk);
                progress(got);
                let secs = start.elapsed().as_secs_f64();
                if hurry && got < r.size && slow(got, secs, pace) {
                    return Got::Slow(got as f64 / secs);
                }
            }
            Ok(Ok(None)) => break,
            _ => return Got::Failed,
        }
    }
    if got == r.size && hex(hash.finish().as_ref()) == r.sha256 { Got::Whole } else { Got::Bad }
}

/// The zip (or exe) of `r` into `to`, from the lines in `order`; a line that is down, slow or hands over something
/// else is left for the next. When none was fast, the least slow one is waited for. Whatever is in `to` afterwards
/// has the size and the hash the release names, or `to` is gone.
async fn download(client: &reqwest::Client, lines: &[String], order: &[usize], r: &Release, to: &Path, pace: Pace, progress: &dyn Fn(u64)) -> Result<(), &'static str> {
    let asset = r.asset();
    let url = |i: usize| format!("{}/releases/download/v{}/{}", lines[i], r.version.trim_start_matches('v'), asset.name);
    let (mut speeds, mut why) = (vec![None; lines.len()], DOWN);
    let mut tries: std::collections::VecDeque<(usize, bool)> = order.iter().filter(|&&i| i < lines.len()).map(|&i| (i, true)).collect();
    while let Some((i, hurry)) = tries.pop_front() {
        match fetch(client, &url(i), to, &asset, pace, hurry, progress).await {
            Got::Whole => return Ok(()),
            Got::Slow(speed) => speeds[i] = Some(speed),
            Got::Bad => why = BROKEN,
            Got::Failed => {}
            Got::Disk(reason) => {
                why = reason;
                break;
            }
        }
        if tries.is_empty() && hurry {
            tries.extend(fastest(&speeds).map(|i| (i, false)));
        }
    }
    let _ = unlink(to);
    Err(why)
}

/// Runs `work` to its end on this thread.
pub(crate) fn block<T>(work: impl Future<Output = T>) -> Option<T> {
    Some(tokio::runtime::Builder::new_current_thread().enable_all().build().ok()?.block_on(work))
}
pub(crate) fn client() -> Result<reqwest::Client, &'static str> {
    reqwest::Client::builder().user_agent("potato-radar").build().map_err(|_| DOWN)
}

/// The newest release and the lines to fetch it from, if it is newer than this program. Blocks: for a thread of its
/// own.
pub fn check() -> Result<Option<(Vec<usize>, Release)>, &'static str> {
    let (client, key) = (client()?, unhex::<32>(KEY).ok_or(FORGED)?);
    let (order, r) = block(ask(&client, &lines(), &key, PACE)).ok_or(DOWN)??;
    Ok(newer(&r.version, running()).then_some((order, r)))
}

/// so that its download count goes up by one. The lines are tried one after another, not at once: one user, one count.
/// Nothing about the user goes out. Blocks: for a thread of its own.
pub fn count() -> bool {
    let Ok(client) = client() else { return false };
    // a mirror answers a query it has not seen from GitHub, not from its cache, and GitHub counts it (2026-12-16 measured)
    let fresh = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let lines = lines();
    block(async {
        for line in &lines {
            let url = format!("{line}/releases/download/stats/count.txt?t={fresh}");
            if let Ok(Ok(resp)) = timeout(wait(PACE.answer), client.get(&url).send()).await
                && resp.status().is_success()
            {
                return true;
            }
        }
        false
    })
    .unwrap_or(false)
}

const PLACED: &str = "potato-radar-relay-place-1";

/// The address JSON of a signed address file, and when it was issued, if the release key signed it and it names
/// https addresses only.
fn placed(text: &str, key: &[u8]) -> Option<(String, u64)> {
    #[derive(Deserialize)]
    struct Signed {
        place: String,
        sig: String,
    }
    let s: Signed = serde_json::from_str(text).ok()?;
    signed_by(key, &[PLACED, &s.place], &s.sig)?;
    let p: serde_json::Value = serde_json::from_str(&s.place).ok()?;
    let urls = p["urls"].as_array()?;
    (!urls.is_empty() && urls.iter().all(|u| u.as_str().is_some_and(|u| u.starts_with("https://"))) && p["ca"].is_string()).then_some(())?;
    Some((s.place, p["issued"].as_u64()?))
}

/// that hands over one the release key signed, written into `data` for the server's next start when it is newer
/// than the one there. Without one the server keeps the address it was built with. Blocks: for a thread of its own.
pub fn place(data: &Path) -> bool {
    let (Ok(client), Some(key)) = (client(), unhex::<32>(KEY)) else { return false };
    let lines = lines();
    let found = block(async {
        for line in &lines {
            let url = format!("{line}/releases/download/relay/relay.json");
            let Ok(Ok(resp)) = timeout(wait(PACE.answer), client.get(&url).send()).await else { continue };
            let Ok(Some(body)) = timeout(wait(PACE.answer), capped(resp, 1 << 16)).await else { continue };
            if let Some(got) = String::from_utf8(body).ok().and_then(|text| placed(&text, &key)) {
                return Some(got);
            }
        }
        None
    })
    .flatten();
    let file = data.join(radar_core::relay::PLACE_FILE);
    let had = std::fs::read_to_string(&file).ok().and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok()).and_then(|v| v["issued"].as_u64()).unwrap_or(0);
    match found {
        Some((text, issued)) if issued > had => radar_core::cache::replace(&file, text).is_ok(),
        _ => false,
    }
}

/// Fetches `r` beside the running exe, checks it, unpacks it and puts the exe in the running one's place; what is
/// left is to start it (`restart`). On an error the running exe is as it was and nothing is left beside it. Blocks:
/// for a thread of its own.
pub fn take(order: &[usize], r: &Release, progress: &dyn Fn(u64)) -> Result<(), &'static str> {
    let exe = std::env::current_exe().map_err(|_| SHUT)?;
    take_at(&exe, &client()?, &lines(), order, r, PACE, progress)
}
fn take_at(exe: &Path, client: &reqwest::Client, lines: &[String], order: &[usize], r: &Release, pace: Pace, progress: &dyn Fn(u64)) -> Result<(), &'static str> {
    // one copy of the program at a time; a few seconds' wait for `clean`, which holds it for milliseconds, and for a
    // lock just let go of: until whoever else has it open lets go too (a virus scanner), it is "being deleted", and
    // opening it is refused, not shared (Gemini's review)
    let mut held = lock(exe);
    for _ in 0..50 {
        let going = |e: &std::io::Error| e.raw_os_error() == Some(ERROR_ACCESS_DENIED) && std::fs::symlink_metadata(lock_path(exe)).is_ok_and(|m| m.is_file());
        if !held.as_ref().is_err_and(|e| busy(e) || going(e)) {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
        held = lock(exe);
    }
    let _held = held.map_err(|e| if busy(&e) { BUSY } else { disk_reason(&e) })?;
    // another copy has just put this very release in place: nothing to fetch, only the restart into it
    let is_it = |at: &Path| std::fs::read(at).is_ok_and(|b| b.len() as u64 == r.size && hex(digest::digest(&digest::SHA256, &b).as_ref()) == r.sha256);
    if is_it(exe) {
        return Ok(());
    }
    let new = exe.with_extension("new");
    // found out first: megabytes later is late
    alone(&new).map_err(|e| held_or_disk(&e))?;
    let to = if r.zip.is_some() { exe.with_extension("zip") } else { new.clone() };
    let got = block(download(client, lines, order, r, &to, pace, progress)).unwrap_or(Err(DOWN));
    let got = got.and_then(|()| if to == new { Ok(()) } else { unpack(&to, &new, r) });
    // once more just before it goes in: nobody holds it between the writing and here, and a copy of an older version
    // (no lock) may have emptied it meanwhile
    let got = got.and_then(|()| if is_it(&new) { Ok(()) } else { Err(BROKEN) }).and_then(|()| swap(exe, &new).map_err(|e| disk_reason(&e)));
    if to != new {
        let _ = unlink(&to);
    }
    if got.is_err() {
        let _ = unlink(&new);
    }
    got
}

/// The exe out of the downloaded zip into `to`. The zip was checked against its signed hash; the exe is checked
/// against its own too, so that a zip of another build is refused here rather than after the restart.
fn unpack(zip: &Path, to: &Path, r: &Release) -> Result<(), &'static str> {
    let mut zip = std::fs::File::open(zip).ok().and_then(|f| radar_core::zip::Archive::open(f).ok()).ok_or(BROKEN)?;
    let exe = (zip.size(&r.exe) == Some(r.size)).then(|| zip.read(&r.exe).ok()).flatten().ok_or(BROKEN)?;
    if hex(digest::digest(&digest::SHA256, &exe).as_ref()) != r.sha256 {
        return Err(BROKEN);
    }
    // the expected values the zip carries (under its signed hash), for the new program to take in at its start
    // (serve.rs); without them it downloads its own
    if let Ok(table) = zip.read(EXPECTED) {
        // a temp file renamed over it: never half written, and a link under the name is replaced, not written through
        let _ = radar_core::cache::replace(&to.with_file_name(EXPECTED), table);
    }
    alone(to).and_then(|mut f| f.write_all(&exe)).map_err(|e| held_or_disk(&e))
}

/// `to`, emptied, for writing, shared with readers only while it is open: a copy of an older version (which takes no
/// lock) can neither empty it nor delete it meanwhile, and a virus scanner reading it does not stop the next line.
/// The name is deleted first and made anew, never opened as found: a symlink or hard link left under it would have
/// the file it points to emptied (Codex review); what is there then fails the making rather than being written.
/// A virus scanner still reading the name just closed makes the deleting or the making fail for a moment: tried again
/// for up to 2 s, so that it does not read as 另一个窗口正在更新 or a folder that cannot be written (Gemini review).
fn alone(to: &Path) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_SHARE_READ: u32 = 1;
    const ERROR_ACCESS_DENIED: i32 = 5;
    for tries in 1.. {
        let got = match unlink(to) {
            Err(e) => Err(e),
            // a link put back meanwhile is not followed: the making fails, and the next try deletes it
            Ok(()) => std::fs::OpenOptions::new().write(true).create_new(true).share_mode(FILE_SHARE_READ).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT).open(to),
        };
        match got {
            Err(e) if tries < 20 && (busy(&e) || e.raw_os_error() == Some(ERROR_ACCESS_DENIED) || e.kind() == std::io::ErrorKind::AlreadyExists) => {
                std::thread::sleep(Duration::from_millis(100));
            }
            got => return got,
        }
    }
    unreachable!()
}

/// Deletes `to` as `clean` does, opened with no sharing: not while anyone has it open (a copy of an older version
/// writing it, which takes no lock, keeps its file; Gemini review), and a link is deleted itself, never what it points
/// to. Not there is not an error.
fn unlink(to: &Path) -> std::io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    match std::fs::OpenOptions::new().access_mode(DELETE).share_mode(0).custom_flags(FILE_FLAG_DELETE_ON_CLOSE | FILE_FLAG_OPEN_REPARSE_POINT).open(to) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        got => got.map(drop),
    }
}

/// Why writing beside the exe failed, for the user: held by someone is 另一个窗口正在更新, not a folder that cannot be
/// written (Gemini review).
fn held_or_disk(e: &std::io::Error) -> &'static str {
    if busy(e) { BUSY } else { disk_reason(e) }
}

/// Failure from `aside`: either `old` could not take `exe` (try another backup name), or `new` could not take `exe`
/// (already rolled back; another backup name will not help).
#[derive(Debug)]
enum AsideErr {
    Blocked(std::io::Error),
    RolledBack(std::io::Error),
}

/// Puts `new` under the name of `exe`, which is running: Windows lets a running file be renamed, not written over.
/// The program that was running stays beside it under one of `OLD_EXTS` until the new one deletes it (`clean`).
fn swap(exe: &Path, new: &Path) -> std::io::Result<()> {
    let mut last = None;
    for ext in OLD_EXTS {
        if exe.extension().is_some_and(|e| e.eq_ignore_ascii_case(ext)) {
            continue;
        }
        let old = exe.with_extension(ext);
        match std::fs::symlink_metadata(&old) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                if is_disk_full(&e) {
                    return Err(e);
                }
                last = Some(e);
                continue;
            }
            Ok(meta) if !meta.is_file() => {
                // Never delete a directory, junction, or symlink occupying a backup slot.
                last = Some(std::io::Error::from(std::io::ErrorKind::AlreadyExists));
                continue;
            }
            Ok(_) => match std::fs::remove_file(&old) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    if is_disk_full(&e) {
                        return Err(e);
                    }
                    last = Some(e);
                    continue;
                }
            },
        }
        // NTFS: once the running file has a second name, another file can take its first in one step, so the name is
        // at every moment the old program or the new one
        match std::fs::hard_link(exe, &old) {
            Ok(()) => return std::fs::rename(new, exe).inspect_err(|_| drop(std::fs::remove_file(&old))),
            Err(e) if is_disk_full(&e) => return Err(e),
            // something took the name since it was cleared: the next name, not the two-step rename that would
            // replace it and leave the exe's name empty for a moment (Gemini's review)
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                last = Some(e);
                continue;
            }
            Err(_) => {}
        }
        match aside(exe, new, &old) {
            Ok(()) => return Ok(()),
            Err(AsideErr::RolledBack(e)) => return Err(e),
            Err(AsideErr::Blocked(e)) => {
                if is_disk_full(&e) {
                    return Err(e);
                }
                last = Some(e);
            }
        }
    }
    Err(last.unwrap_or_else(|| std::io::Error::other("no free backup name")))
}
/// Where there are no hard links (FAT, exFAT): out of the way, then in, and back again if that fails.
fn aside(exe: &Path, new: &Path, old: &Path) -> Result<(), AsideErr> {
    std::fs::rename(exe, old).map_err(AsideErr::Blocked)?;
    std::fs::rename(new, exe).inspect_err(|_| drop(std::fs::rename(old, exe))).map_err(AsideErr::RolledBack)
}

/// Held while a copy of the program updates the files beside its exe (`take`) and while `clean` deletes them: two
/// copies in one folder never write or delete them at once. `LOCK` in the exe's folder, opened with no sharing, so
/// that a second open fails with a sharing violation (`busy`); Windows closes and deletes it when the process ends,
/// however it ends, so a crash leaves no lock behind.
fn lock(exe: &Path) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    // DELETE is what delete-on-close needs, and all it is opened for; a link planted under the name is what is
    // deleted, not what it points at
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .access_mode(DELETE)
        .share_mode(0)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(lock_path(exe))
}
/// The update lock's name in the exe's folder.
const LOCK: &str = "potato-radar.update.lock";
/// `LOCK` in the folder the update's files go to, by the folder's full name: one lock for the folder however the exe
/// was started (by a short 8.3 name, over a link to it, over a junctioned folder) and while it is briefly not there
/// (FAT's two-step swap), and never the exe itself (Gemini's review).
fn lock_path(exe: &Path) -> std::path::PathBuf {
    let dir = exe.parent().unwrap_or(Path::new(""));
    std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_owned()).join(LOCK)
}
/// The lock is held by another copy of the program (or another thread of this one).
fn busy(e: &std::io::Error) -> bool {
    e.raw_os_error() == Some(ERROR_SHARING_VIOLATION)
}

/// Starts the exe again, as this process was started.
pub fn restart() -> std::io::Result<()> {
    std::process::Command::new(std::env::current_exe()?).args(std::env::args_os().skip(1)).spawn().map(drop)
}

/// Deletes what an update left beside the exe: a download that never finished, unless another copy of the program
/// is still writing it, and the program it replaced, which may still be closing, so that is tried for a minute. Only
/// under the lock: while another copy updates, its download and the backup it just made are left alone.
pub fn clean() {
    let Ok(exe) = std::env::current_exe() else { return };
    clean_beside(&exe, 120);
}
fn clean_beside(exe: &Path, tries: u32) {
    use std::os::windows::fs::OpenOptionsExt;
    // no exe under its name (a crash between `aside`'s two renames, FAT/exFAT): the backups are the way back, kept
    if !exe.is_file() {
        return;
    }
    let beside = |exts: &[&str]| -> Vec<std::path::PathBuf> {
        exts.iter().filter(|&&ext| !exe.extension().is_some_and(|e| e.eq_ignore_ascii_case(ext))).map(|ext| exe.with_extension(ext)).collect()
    };
    let mut leftovers = beside(&["new", "zip"]);
    let mut pending = beside(&OLD_EXTS);
    // only regular files are ever deleted, so only they are worth the lock
    let there = |p: &std::path::PathBuf| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_file());
    for attempt in 0..tries {
        // nothing left: the lock is not even made (Gemini's review)
        leftovers.retain(there);
        pending.retain(there);
        if leftovers.is_empty() && pending.is_empty() {
            return;
        }
        // held for this round only, so that an update clicked meanwhile waits milliseconds, not a minute
        if let Ok(_held) = lock(exe) {
            // looked at again under the lock: a copy that updated meanwhile may have crashed mid-`aside` (Gemini review)
            if !exe.is_file() {
                return;
            }
            for left in std::mem::take(&mut leftovers) {
                // regular file only (never a directory, junction or symlink); deleted as it is opened with no
                // sharing, in one step, so not while someone has it open (a copy of an older version, which takes no
                // lock), and nobody can open it between the look and the delete (Gemini's review)
                if std::fs::symlink_metadata(&left).is_ok_and(|m| m.is_file()) {
                    let _ = std::fs::OpenOptions::new().access_mode(DELETE).share_mode(0).custom_flags(FILE_FLAG_DELETE_ON_CLOSE | FILE_FLAG_OPEN_REPARSE_POINT).open(&left);
                }
            }
            pending.retain(|old| match std::fs::symlink_metadata(old) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
                Ok(meta) if !meta.is_file() => false,
                Ok(_) => match std::fs::remove_file(old) {
                    Ok(()) => false,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
                    Err(_) => true,
                },
                Err(_) => true,
            });
        }
        if leftovers.is_empty() && pending.is_empty() {
            return;
        }
        if attempt < tries.saturating_sub(1) {
            std::thread::sleep(Duration::from_millis(500));
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use ring::signature::{Ed25519KeyPair, KeyPair};
    use std::io::Read;

    fn pair(seed: u8) -> Ed25519KeyPair {
        Ed25519KeyPair::from_seed_unchecked(&[seed; 32]).unwrap()
    }
    /// `latest.json` for `exe`, signed by `key`.
    fn latest(key: &Ed25519KeyPair, version: &str, exe: &[u8], notes: &[&str]) -> String {
        let (sha, size) = (hex(digest::digest(&digest::SHA256, exe).as_ref()), exe.len().to_string());
        let signed: Vec<&str> = [SIGNED, version, "radar-app.exe", &size, &sha].into_iter().chain(notes.iter().copied()).collect();
        let sig = hex(key.sign(signed.join("\n").as_bytes()).as_ref());
        serde_json::json!({"version": version, "exe": "radar-app.exe", "size": exe.len(), "sha256": sha, "notes": notes, "sig": sig}).to_string()
    }
    fn packed(key: &Ed25519KeyPair, version: &str, exe: &[u8], notes: &[&str], zip: &[u8]) -> String {
        let mut v: serde_json::Value = serde_json::from_str(&latest(key, version, exe, notes)).unwrap();
        let (name, sha) = (format!("potato-radar-v{version}-windows-x64.zip"), hex(digest::digest(&digest::SHA256, zip).as_ref()));
        let sig = hex(key.sign([PACKED, version, &name, &zip.len().to_string(), &sha].join("\n").as_bytes()).as_ref());
        v["zip"] = serde_json::json!({"name": name, "size": zip.len(), "sha256": sha, "sig": sig});
        v.to_string()
    }
    #[test]
    fn the_address_file_counts_only_as_signed() {
        let key = pair(7);
        let signed = |place: &str, by: &Ed25519KeyPair| serde_json::json!({"place": place, "sig": hex(by.sign(format!("{PLACED}\n{place}").as_bytes()).as_ref())}).to_string();
        let place = r#"{"urls":["https://10.0.0.1"],"ca":"-----BEGIN CERTIFICATE-----","issued":5}"#;
        let public = key.public_key().as_ref();
        assert_eq!(placed(&signed(place, &key), public), Some((place.to_string(), 5)));
        assert_eq!(placed(&signed(place, &pair(8)), public), None);
        let mut v: serde_json::Value = serde_json::from_str(&signed(place, &key)).unwrap();
        v["place"] = place.replace("10.0.0.1", "10.0.0.2").into();
        assert_eq!(placed(&v.to_string(), public), None);
        let plain_http = place.replace("https", "http");
        assert_eq!(placed(&signed(&plain_http, &key), public), None);
    }

    pub(crate) fn zipped(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut w = radar_core::zip::Writer::new(Vec::new(), [2026, 12, 14, 0, 0, 0]);
        for (name, data) in files {
            w.add(name, data).unwrap();
        }
        w.finish().unwrap()
    }
    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("potato-radar-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// v0.1.1's reading of `latest.json` (tag v0.1.1, update.rs `Release::parse`), word for word but for the names:
    fn read_as_v011(text: &str, key: &[u8]) -> Option<(String, String, u64, String)> {
        #[derive(Deserialize)]
        struct Old {
            version: String,
            exe: String,
            size: u64,
            sha256: String,
            notes: Vec<String>,
            sig: String,
        }
        let r: Old = serde_json::from_str(text).ok()?;
        let size = r.size.to_string();
        let signed: Vec<&str> = [SIGNED, &r.version, &r.exe, &size, &r.sha256].into_iter().chain(r.notes.iter().map(String::as_str)).collect();
        signature::UnparsedPublicKey::new(&signature::ED25519, key).verify(signed.join("\n").as_bytes(), &unhex::<64>(&r.sig)?).ok()?;
        let plain = r.exe.ends_with(".exe") && r.exe.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b));
        (plain && version(&r.version).is_some()).then_some((r.version, r.exe, r.size, r.sha256))
    }

    #[test]
    fn versions_compare_by_their_numbers() {
        for (found, running) in [("0.1.1", "0.1.0"), ("0.10.0", "0.9.9"), ("v1.0.0", "0.99.99"), ("1.0.0", "v1.0.0-rc.1"), ("1.0.1-rc.1", "1.0.0"), ("1.0.1-rc.1+build_2", "1.0.0")] {
            assert!(newer(found, running) && !newer(running, found), "{found} {running}");
        }
        for (found, running) in [
            ("0.1.0", "0.1.0"),
            ("nonsense", "0.1.0"),
            ("1.2", "0.1.0"),
            ("1.2.3.4", "0.1.0"),
            ("+1.2.3", "0.1.0"),
            ("9.9.9", ""),
            ("999.0.0-", "0.1.0"),
            ("999.0.0-\r\nfoo", "0.1.0"),
            ("999.0.0-a b", "0.1.0"),
            ("999.0.0-a/b", "0.1.0"),
            ("999.0.0-中文", "0.1.0"),
        ] {
            assert!(!newer(found, running), "{found} {running}");
        }
    }

    #[test]
    fn only_what_the_key_signed_is_a_release() {
        let (key, exe) = (pair(1), b"the new program".as_slice());
        let public = key.public_key().as_ref().to_vec();
        let good = latest(&key, "0.2.0", exe, &["修了一个问题", "加了自动更新"]);
        let r = Release::parse(&good, &public).unwrap();
        assert_eq!((r.version.as_str(), r.size, r.notes.len()), ("0.2.0", 15, 2));
        // each part of it is under the signature
        let other = hex(digest::digest(&digest::SHA256, b"another program").as_ref());
        for (from, to) in [("0.2.0", "0.3.0"), ("修了一个问题", "请到某处下载"), ("radar-app.exe", "other.exe"), (":15,", ":16,"), (r.sha256.as_str(), other.as_str())] {
            let forged = good.replace(from, to);
            assert!(forged != good && Release::parse(&forged, &public).is_none(), "{from}");
        }
        // a note more, one less, and two run into one
        assert!(Release::parse(&good.replace(r#""加了自动更新""#, r#""加了自动更新","再来一条""#), &public).is_none());
        assert!(Release::parse(&good.replace(r#"","加了自动更新""#, r#"""#), &public).is_none());
        // someone else's key, however well it signs
        assert!(Release::parse(&latest(&pair(2), "0.2.0", exe, &[]), &public).is_none());
        // an old release handed over again is what it was: not newer, and not to be made newer
        let old = latest(&key, "0.0.9", exe, &[]);
        assert!(Release::parse(&old, &public).is_some_and(|r| !newer(&r.version, "0.1.0")));
        assert!(Release::parse(&old.replace("0.0.9", "9.0.9"), &public).is_none());
        // the key's own signature does not make a path of the name, or a version of anything
        let named = |name: &str, version: &str| {
            let signed = [SIGNED, version, name, "1", "00"].join("\n");
            let text = serde_json::json!({"version": version, "exe": name, "size": 1, "sha256": "00", "notes": [], "sig": hex(key.sign(signed.as_bytes()).as_ref())});
            Release::parse(&text.to_string(), &public).is_some()
        };
        assert_eq!([named("a.exe", "1.0.0"), named("..\\a.exe", "1.0.0"), named("a/b.exe", "1.0.0"), named("a.bat", "1.0.0"), named("a.exe", "new")], [true, false, false, false, false]);
    }

    /// The release notes ride under their own signature, bound to the version: a changed line, another key, or the log
    /// of another release, and the whole file is not taken.
    #[test]
    fn the_release_notes_count_only_as_signed_for_that_version() {
        let (key, exe) = (pair(1), b"the new program".as_slice());
        let public = key.public_key().as_ref().to_vec();
        let log = "## 0.2.0 2026-12-20\n修复 卡顿：不卡了\n  en Stutter: gone\n## 0.1.9 2026-12-19\n改进 快了\n## 0.1.8 2026-12-18\n改进 旧的\n";
        let with = |by: &Ed25519KeyPair, version: &str, text: &str| {
            let mut v: serde_json::Value = serde_json::from_str(&latest(&key, "0.2.0", exe, &["修了"])).unwrap();
            v["changelog"] = text.into();
            v["changelog_sig"] = hex(by.sign([LOGGED, version, log].join("\n").as_bytes()).as_ref()).into();
            v.to_string()
        };
        let r = Release::parse(&with(&key, "0.2.0", log), &public).unwrap();
        assert_eq!(r.log("0.1.8").iter().map(|e| e.version.as_str()).collect::<Vec<_>>(), ["0.2.0", "0.1.9"]);
        assert!(Release::parse(&with(&key, "0.2.0", &log.replace("不卡了", "去某处下载")), &public).is_none());
        assert!(Release::parse(&with(&pair(2), "0.2.0", log), &public).is_none());
        assert!(Release::parse(&with(&key, "0.1.9", log), &public).is_none());
        // without a log, the plain notes of the one release
        let plain = Release::parse(&latest(&key, "0.2.0", exe, &["修了"]), &public).unwrap().log("0.1.0");
        assert_eq!((plain.len(), plain[0].items[0].text(crate::lang::Lang::En)), (1, ("", "修了")));
    }

    #[test]
    fn a_release_signed_by_the_release_tool_is_taken() {
        let public = unhex::<32>("03a107bff3ce10be1d70dd18e74bc09967e4d6309ba50d5f1ddc8664125531b8").unwrap();
        let text = r#"{"version": "1.2.3", "exe": "radar-app.exe", "size": 42, "sha256": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
            "notes": ["第一行", "line two"], "sig": "5a28b6dfcf9eb7ad64b4ee16299769fc52f5d1c5fe151d48f68251be61121da221a2b36c514f4bd9c4d46c645796010e5163b6a18841701fc78a10b1515e5f0d"}"#;
        assert_eq!(Release::parse(text, &public).unwrap().notes, ["第一行", "line two"]);
        // the key built in is a key, and not that one; the version built in is one
        assert!(running() == env!("RADAR_VERSION") && newer("999.0.0", running()));
        assert!(unhex::<32>(KEY).is_some_and(|key| Release::parse(text, &key).is_none()));

        // and with the zip, as `sign` writes it since 0.1.2 (its selftest holds the same two signatures): taken here,
        // the zip to download; taken by v0.1.1 as well, the exe to download
        let zipped = r#"{"version": "1.2.3", "exe": "radar-app.exe", "size": 42, "sha256": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
            "notes": ["第一行", "line two"], "sig": "5a28b6dfcf9eb7ad64b4ee16299769fc52f5d1c5fe151d48f68251be61121da221a2b36c514f4bd9c4d46c645796010e5163b6a18841701fc78a10b1515e5f0d",
            "zip": {"name": "potato-radar-v1.2.3-windows-x64.zip", "size": 17, "sha256": "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210",
            "sig": "a0c6992bb7ddc849858ca8fdfd8af0d577afc75df10818947ecadadef7c973b0767e320bdafb44f83c63d9597c8cf8fea5e110a853aa0c076dc5be72c2b4840d"}}"#;
        let r = Release::parse(zipped, &public).unwrap();
        assert_eq!((r.asset().name, r.bytes()), ("potato-radar-v1.2.3-windows-x64.zip", 17));
        assert_eq!(read_as_v011(zipped, &public).map(|old| (old.1, old.2)), Some(("radar-app.exe".to_owned(), 42)));

        // and with the release notes, under the signature the selftest holds as well
        let mut v: serde_json::Value = serde_json::from_str(zipped).unwrap();
        v["changelog"] = "## 1.2.3 2026-12-20\n修复 卡顿：不卡了\n  tw 卡頓：不卡了\n  en Stutter: gone\n  ja カクつき：解消\n".into();
        v["changelog_sig"] = "728a42ce7faa92fabf4dbbfba37403f2e644e874fd72b73b4eeb1a673e7dc4c36dc41af76bb3b211631aff6a51201c3f2c4d96115b2d9e75d30ba5e8356d9b02".into();
        let r = Release::parse(&v.to_string(), &public).unwrap();
        assert_eq!(r.log("1.2.2")[0].items[0].text(crate::lang::Lang::Ja), ("カクつき：", "解消"));
        assert!(read_as_v011(&v.to_string(), &public).is_some());
    }

    #[test]
    fn github_is_asked_first_and_the_manual_link_goes_over_the_first_mirror() {
        if std::env::var_os("RADAR_UPDATE_URL").is_none() {
            assert_eq!(lines()[..2], ["https://github.com/Simohara/potato-radar", MIRRORS[0]]);
            assert_eq!(manual(), "https://gh-proxy.org/https://github.com/Simohara/potato-radar/releases/latest/download/radar-app.exe");
        }
        assert!(MIRRORS.iter().all(|m| m.starts_with("https://") && m.ends_with("/github.com/Simohara/potato-radar")));
    }

    #[test]
    fn a_slow_line_is_left_and_the_least_slow_one_taken() {
        let pace = Pace { answer: 8.0, probe: 5.0, slow: 200e3, stall: 15.0, grace: 1.5 };
        // direct at 50 kB/s after five seconds: left; an accelerator at 2 MB/s: kept; nothing is judged before five seconds
        assert_eq!([slow(250_000, 5.0, pace), slow(10_000_000, 5.0, pace), slow(1_000, 4.9, pace), slow(1_000_000, 5.0, pace)], [true, false, false, false]);
        // all slow: the fastest of those that answered at all
        assert_eq!(fastest(&[Some(40e3), None, Some(150e3), Some(90e3)]), Some(2));
        assert_eq!(fastest(&[None, None]), None);
    }

    /// Lets the rest of a download under the `hold` line go.
    static RELEASED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    /// Stands in for GitHub and the accelerators: each path answers with its bytes; under a line called `slow`, a
    /// hundred bytes every 50 ms; under `hold`, a hundred bytes of a zip and the rest once `RELEASED`; under `late` after
    /// 300 ms, under `never` after 5 s. Returns its address, and the paths it has answered to the end.
    pub(crate) fn serve(files: Vec<(String, Vec<u8>)>) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = format!("http://{}", listener.local_addr().unwrap());
        let (files, done) = (std::sync::Arc::new(files), std::sync::Arc::<std::sync::Mutex<Vec<String>>>::default());
        let whole = done.clone();
        std::thread::spawn(move || {
            for mut conn in listener.incoming().flatten() {
                let (files, done) = (files.clone(), done.clone());
                std::thread::spawn(move || {
                    let (mut head, mut byte) = (Vec::new(), [0u8]);
                    while !head.ends_with(b"\r\n\r\n") && conn.read_exact(&mut byte).is_ok() {
                        head.push(byte[0]);
                    }
                    let head = String::from_utf8_lossy(&head).into_owned();
                    let path = head.split(' ').nth(1).unwrap_or_default();
                    for (line, ms) in [("/late/", 300), ("/never/", 5000)] {
                        if path.starts_with(line) {
                            std::thread::sleep(Duration::from_millis(ms));
                        }
                    }
                    let Some((_, body)) = files.iter().find(|f| f.0 == path) else {
                        let _ = conn.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                        return;
                    };
                    let _ = conn.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).as_bytes());
                    let held = path.starts_with("/hold/") && path.ends_with(".zip");
                    let pieces = body.chunks(if path.starts_with("/slow/") || held { 100 } else { body.len().max(1) });
                    let last = pieces.len().saturating_sub(1);
                    for (i, piece) in pieces.enumerate() {
                        // said before the last piece goes: whoever has all of it finds it said
                        if i == last {
                            done.lock().unwrap().push(path.to_owned());
                        }
                        if conn.write_all(piece).is_err() {
                            return;
                        }
                        if path.starts_with("/slow/") {
                            std::thread::sleep(Duration::from_millis(50));
                        }
                        while held && !RELEASED.load(std::sync::atomic::Ordering::SeqCst) {
                            std::thread::sleep(Duration::from_millis(10));
                        }
                    }
                });
            }
        });
        (at, whole)
    }

    #[test]
    fn an_update_comes_over_the_line_that_works_and_is_checked() {
        let (key, exe) = (pair(1), (0..2000u32).map(|i| (i * 7) as u8).collect::<Vec<u8>>());
        let public = key.public_key().as_ref().to_vec();
        let json = latest(&key, "0.2.0", &exe, &["更快了"]);
        let mut bent = exe.clone();
        bent[1000] ^= 1;
        let (meta, file) = ("/releases/latest/download/latest.json", "/releases/download/v0.2.0/radar-app.exe");
        let (at, done) = serve(vec![
            (format!("/good{meta}"), json.clone().into_bytes()),
            (format!("/good{file}"), exe.clone()),
            (format!("/slow{file}"), exe.clone()),
            (format!("/forged{meta}"), latest(&pair(2), "0.2.0", &exe, &["更快了"]).into_bytes()),
            (format!("/bent{meta}"), json.replace("更快了", "更慢了").into_bytes()),
            (format!("/bent{file}"), bent),
            (format!("/short{file}"), exe[..1999].to_vec()),
            (format!("/long{file}"), [exe.as_slice(), b"!"].concat()),
        ]);
        let lines = |names: &[&str]| names.iter().map(|n| if *n == "dead" { "http://127.0.0.1:9".to_owned() } else { format!("{at}/{n}") }).collect::<Vec<_>>();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let pace = Pace { answer: 2.0, probe: 0.2, slow: 1e6, stall: 2.0, grace: 1.0 };
        let dir = scratch("update");
        let to = dir.join("radar-app.new");
        block(async {
            // the line that hands over a signed release: not the dead one, not the two that changed it; it goes first
            let (order, r) = ask(&client, &lines(&["dead", "missing", "forged", "bent", "good"]), &public, pace).await.unwrap();
            assert_eq!((order[0], r.version.as_str(), r.notes[0].as_str()), (4, "0.2.0", "更快了"));
            assert_eq!(ask(&client, &lines(&["dead"]), &public, pace).await, Err(DOWN));
            assert_eq!(ask(&client, &lines(&["dead", "missing"]), &public, pace).await, Err(ABSENT));
            assert_eq!(ask(&client, &lines(&["missing", "forged", "bent"]), &public, pace).await, Err(FORGED));
            let seen = std::cell::Cell::new(0);
            let get = |names: &[&str], first: usize| {
                let lines = lines(names);
                let order: Vec<usize> = (first..lines.len()).chain(0..first).collect();
                let (client, r, to, seen) = (&client, &r, &to, &seen);
                async move { download(client, &lines, &order, r, to, pace, &|got| seen.set(got)).await }
            };
            // a file with one bit changed, one byte short or one long is refused and deleted: the old exe stays
            for bad in ["bent", "short", "long"] {
                assert_eq!(get(&[bad, "missing"], 0).await, Err(BROKEN), "{bad}");
                assert!(!to.exists(), "{bad}");
            }
            assert_eq!(get(&["dead", "missing"], 0).await, Err(DOWN));
            // the next line has the real one
            assert_eq!(get(&["missing", "bent", "good"], 0).await, Ok(()));
            assert_eq!((std::fs::read(&to).unwrap(), seen.get()), (exe.clone(), 2000));
            // a slow line is left for the fast one, wherever it stands: it never gets to its end
            let slow_ones = || done.lock().unwrap().iter().filter(|p| p.starts_with("/slow/")).count();
            assert_eq!(get(&["slow", "good"], 0).await, Ok(()));
            assert_eq!(get(&["good", "slow"], 1).await, Ok(()));
            assert_eq!(slow_ones(), 0);
            // nothing but a slow line: left once, then waited for
            assert_eq!(get(&["missing", "slow"], 0).await, Ok(()));
            assert!(slow_ones() == 1 && std::fs::read(&to).unwrap() == exe);
        })
        .unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn every_line_is_asked_at_once_and_the_newest_signed_release_taken() {
        let (key, exe) = (pair(1), b"the new program".to_vec());
        let public = key.public_key().as_ref().to_vec();
        let meta = "/releases/latest/download/latest.json";
        let (at, _) = serve(vec![
            (format!("/good{meta}"), latest(&key, "0.2.0", &exe, &["新的"]).into_bytes()),
            (format!("/late{meta}"), latest(&key, "0.2.0", &exe, &["新的"]).into_bytes()),
            // a release that was real once, kept by a mirror and handed over first
            (format!("/stale{meta}"), latest(&key, "0.1.5", &exe, &["旧的"]).into_bytes()),
            (format!("/forged{meta}"), latest(&pair(2), "9.0.0", &exe, &["请到别处下载"]).into_bytes()),
            // newer still, but past the grace
            (format!("/never{meta}"), latest(&key, "0.3.0", &exe, &[]).into_bytes()),
        ]);
        let lines = |names: &[&str]| names.iter().map(|n| if *n == "dead" { "http://127.0.0.1:9".to_owned() } else { format!("{at}/{n}") }).collect::<Vec<_>>();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let pace = Pace { answer: 2.0, probe: 0.2, slow: 1e6, stall: 2.0, grace: 1.0 };
        block(async {
            // GitHub down; the stale and the forged answer at once, the good one 300 ms later, one more too late
            let start = Instant::now();
            let (order, r) = ask(&client, &lines(&["dead", "stale", "forged", "late", "never"]), &public, pace).await.unwrap();
            let took = start.elapsed().as_secs_f64();
            assert_eq!((r.version.as_str(), r.notes[0].as_str()), ("0.2.0", "新的"));
            // download from the line that told of it, then the others that answered (in the order they did), then the
            // rest as listed
            assert!(order[0] == 3 && [[1, 2], [2, 1]].contains(&[order[1], order[2]]) && order[3..] == [0, 4], "{order:?}");
            // the grace after the first signed answer, not the 2 s a line has
            assert!((0.9..1.8).contains(&took), "{took}");
            // two lines with it: the faster first
            let (order, _) = ask(&client, &lines(&["late", "good", "stale"]), &public, pace).await.unwrap();
            assert_eq!(order, [1, 0, 2]);
            // GitHub itself has it: nobody is waited for
            let start = Instant::now();
            let (order, r) = ask(&client, &lines(&["good", "never", "stale"]), &public, pace).await.unwrap();
            assert!(r.version == "0.2.0" && order[0] == 0 && start.elapsed().as_secs_f64() < 0.8, "{:?}", start.elapsed());
            // only stale ones: that is what there is, and it is not newer than what runs
            let (_, r) = ask(&client, &lines(&["dead", "stale"]), &public, pace).await.unwrap();
            assert!(r.version == "0.1.5" && !newer(&r.version, "0.2.0"));
            // nobody answering in time: given up after the 2 s a line has, all lines at once
            let start = Instant::now();
            assert_eq!(ask(&client, &lines(&["never", "never", "never"]), &public, pace).await, Err(DOWN));
            assert!(start.elapsed().as_secs_f64() < 2.8);
        })
        .unwrap();
    }

    #[test]
    fn the_zip_is_signed_on_its_own_and_its_exe_checked_against_the_release() {
        let (key, exe) = (pair(1), (0..5000u32).map(|i| (i % 251) as u8).collect::<Vec<u8>>());
        let public = key.public_key().as_ref().to_vec();
        let zip = zipped(&[("radar-app.exe", &exe)]);
        let good = packed(&key, "0.2.0", &exe, &["压缩包更新"], &zip);
        let r = Release::parse(&good, &public).unwrap();
        assert_eq!((r.asset().name, r.bytes(), r.size), ("potato-radar-v0.2.0-windows-x64.zip", zip.len() as u64, 5000));
        // v0.1.1 takes the same file, and fetches the exe it names
        assert_eq!(read_as_v011(&good, &public), Some(("0.2.0".into(), "radar-app.exe".into(), 5000, r.sha256.clone())));
        // the zip's part is under its own signature: changed, or signed by another key, the release is refused
        let zip_sha = hex(digest::digest(&digest::SHA256, &zip).as_ref());
        for (from, to) in [("windows-x64.zip", "windows-x64.ZIP"), (zip_sha.as_str(), r.sha256.as_str()), (&format!("\"size\":{}", zip.len()), "\"size\":1")] {
            let forged = good.replacen(from, to, 1);
            assert!(forged != good && Release::parse(&forged, &public).is_none(), "{from}");
        }
        let mut other: serde_json::Value = serde_json::from_str(&good).unwrap();
        other["zip"] = serde_json::from_str::<serde_json::Value>(&packed(&pair(2), "0.2.0", &exe, &["压缩包更新"], &zip)).unwrap()["zip"].clone();
        assert!(Release::parse(&other.to_string(), &public).is_none() && read_as_v011(&other.to_string(), &public).is_some());
        // nor does a signed zip take another release's version, or a path for a name
        let named = |name: &str| {
            let sig = hex(key.sign([PACKED, "0.2.0", name, "1", "00"].join("\n").as_bytes()).as_ref());
            let mut v: serde_json::Value = serde_json::from_str(&good).unwrap();
            v["zip"] = serde_json::json!({"name": name, "size": 1, "sha256": "00", "sig": sig});
            Release::parse(&v.to_string(), &public).is_some()
        };
        assert_eq!([named("a.zip"), named("..\\a.zip"), named("a.exe")], [true, false, false]);

        // unpacked: the exe, checked against its own signed size and hash
        let dir = scratch("unpack");
        let (at, new) = (dir.join("app.zip"), dir.join("app.new"));
        std::fs::write(&at, &zip).unwrap();
        assert_eq!(unpack(&at, &new, &r), Ok(()));
        assert_eq!(std::fs::read(&new).unwrap(), exe);
        // a zip without the expected values leaves none beside; one with them leaves them for the new program
        assert!(!dir.join(EXPECTED).exists());
        std::fs::write(&at, zipped(&[("radar-app.exe", &exe), (EXPECTED, b"{\"time\":1}")])).unwrap();
        assert_eq!(unpack(&at, &new, &r), Ok(()));
        assert_eq!(std::fs::read(dir.join(EXPECTED)).unwrap(), b"{\"time\":1}");
        // a hard link under the name (no rights needed) to a file elsewhere: replaced, that file not written through
        let victim = dir.join("victim.txt");
        std::fs::write(&victim, b"keep").unwrap();
        std::fs::remove_file(dir.join(EXPECTED)).unwrap();
        std::fs::hard_link(&victim, dir.join(EXPECTED)).unwrap();
        assert_eq!(unpack(&at, &new, &r), Ok(()));
        assert_eq!((std::fs::read(&victim).unwrap(), std::fs::read(dir.join(EXPECTED)).unwrap()), (b"keep".to_vec(), b"{\"time\":1}".to_vec()));
        // a zip of another build, without the exe, or not a zip at all: refused
        let mut bent = exe.clone();
        bent[10] ^= 1;
        for bad in [zipped(&[("radar-app.exe", &bent)]), zipped(&[("readme.txt", b"hi")]), exe.clone()] {
            std::fs::write(&at, &bad).unwrap();
            assert_eq!(unpack(&at, &new, &r), Err(BROKEN));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_zip_comes_over_the_lines_and_a_release_without_one_brings_the_exe() {
        let (key, exe) = (pair(1), (0..3000u32).map(|i| (i * 13) as u8).collect::<Vec<u8>>());
        let public = key.public_key().as_ref().to_vec();
        let zip = zipped(&[("radar-app.exe", &exe)]);
        let (meta, files) = ("/releases/latest/download/latest.json", "/releases/download/v0.2.0");
        let mut bent = zip.clone();
        bent[40] ^= 1;
        let (at, _) = serve(vec![
            (format!("/a{meta}"), packed(&key, "0.2.0", &exe, &["压缩包"], &zip).into_bytes()),
            (format!("/a{files}/potato-radar-v0.2.0-windows-x64.zip"), bent),
            (format!("/b{files}/potato-radar-v0.2.0-windows-x64.zip"), zip.clone()),
            (format!("/old{meta}"), latest(&key, "0.2.0", &exe, &["只有 exe"]).into_bytes()),
            (format!("/old{files}/radar-app.exe"), exe.clone()),
        ]);
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let pace = Pace { answer: 2.0, probe: 0.2, slow: 1e6, stall: 2.0, grace: 0.3 };
        let dir = scratch("zipline");
        let to = dir.join("app.zip");
        block(async {
            let lines = vec![format!("{at}/a"), format!("{at}/b")];
            let (order, r) = ask(&client, &lines, &public, pace).await.unwrap();
            // the first line hands over a zip that is off by a bit: the second's is taken
            assert_eq!(download(&client, &lines, &order, &r, &to, pace, &|_| {}).await, Ok(()));
            assert_eq!(std::fs::read(&to).unwrap(), zip);
            let lines = vec![format!("{at}/old")];
            let (order, r) = ask(&client, &lines, &public, pace).await.unwrap();
            assert_eq!(download(&client, &lines, &order, &r, &to, pace, &|_| {}).await, Ok(()));
            assert_eq!(std::fs::read(&to).unwrap(), exe);
        })
        .unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn what_an_update_left_is_deleted_at_the_next_start() {
        let dir = scratch("clean");
        let exe = dir.join("app.exe");
        for name in ["app.exe", "app.new", "app.zip", "app.old"] {
            std::fs::write(dir.join(name), name).unwrap();
        }
        clean_beside(&exe, 1);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        // a download another copy of the program has open stays; the old program, if it will not go, is tried again
        std::fs::write(dir.join("app.zip"), "being written").unwrap();
        let open = std::fs::File::open(dir.join("app.zip")).unwrap();
        clean_beside(&exe, 1);
        assert!(dir.join("app.zip").exists());
        drop(open);
        clean_beside(&exe, 1);
        assert!(!dir.join("app.zip").exists() && exe.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Over the real lines: the zip of v0.1.2 from GitHub and from each mirror, checked as an update's is, and what
    /// they say of the newest release today. A free mirror is now and then over its daily quota (429): each line is
    /// printed, and it fails only when none hands the zip over. The repo was recreated on 2026-12-14 with v0.1.2 only.
    #[test]
    #[ignore = "asks GitHub and the accelerators; run by hand with --nocapture"]
    fn the_real_lines_hand_over_a_release() {
        let sha256 = "aa1fd00e2202871e11f75f107281875973e675ac4a12ae933835640e0c8a2d73".to_owned();
        let zip = Zip { name: "potato-radar-v0.1.2-windows-x64.zip".into(), size: 6_271_966, sha256, sig: String::new() };
        let r = Release { version: "0.1.2".into(), exe: "radar-app.exe".into(), size: 0, sha256: String::new(), notes: Vec::new(), sig: String::new(), zip: Some(zip), changelog: None, changelog_sig: String::new() };
        let to = std::env::temp_dir().join(format!("potato-radar-lines-{}.zip", std::process::id()));
        let client = client().unwrap();
        let mut good = 0;
        for line in lines() {
            let start = Instant::now();
            let got = block(download(&client, std::slice::from_ref(&line), &[0], &r, &to, PACE, &|_| {})).unwrap();
            println!("{line}: {got:?} in {:.1} s", start.elapsed().as_secs_f64());
            good += usize::from(got.is_ok());
        }
        println!("{good} of {} lines handed the zip over", lines().len());
        assert!(good > 0);
        let _ = std::fs::remove_file(&to);
        println!("newest release: {:?}", check().map(|found| found.map(|f| f.1.version)));
    }

    /// The running program the swap test replaces: this test binary, started again to do only this.
    #[test]
    #[ignore = "only sleeps: started by a_running_exe_is_replaced_in_one_step"]
    fn naps() {
        if std::env::var_os("RADAR_NAP").is_some() {
            std::thread::sleep(Duration::from_secs(3));
        }
    }

    #[test]
    fn a_running_exe_is_replaced_in_one_step() {
        let dir = std::env::temp_dir().join(format!("potato-radar-swap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (exe, new, old) = (dir.join("app.exe"), dir.join("app.new"), dir.join("app.old"));
        std::fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
        let was = std::fs::metadata(&exe).unwrap().len();
        let mut running = std::process::Command::new(&exe).args(["--ignored", "--exact", "update::tests::naps"]).env("RADAR_NAP", "1").stdout(std::process::Stdio::null()).spawn().unwrap();
        // what Windows refuses, and why there is more to it than a copy
        assert!(std::fs::write(&exe, b"new").is_err() && std::fs::remove_file(&exe).is_err());
        // an update that cannot be put in place (here: it is not there) leaves the running program under its name
        assert!(swap(&exe, &new).is_err());
        assert!(std::fs::metadata(&exe).unwrap().len() == was && !old.exists());
        std::fs::write(&new, b"the new program").unwrap();
        swap(&exe, &new).unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"the new program");
        assert!(!new.exists() && std::fs::metadata(&old).unwrap().len() == was);
        // the old one goes once it has closed
        assert!(std::fs::remove_file(&old).is_err());
        running.wait().unwrap();
        std::fs::remove_file(&old).unwrap();

        // without hard links: aside and in, and back when the new one will not go in
        std::fs::write(&exe, b"old").unwrap();
        assert!(aside(&exe, &new, &old).is_err());
        assert!(std::fs::read(&exe).unwrap() == b"old" && !old.exists());
        std::fs::write(&new, b"new").unwrap();
        aside(&exe, &new, &old).unwrap();
        assert_eq!((std::fs::read(&exe).unwrap(), std::fs::read(&old).unwrap()), (b"new".to_vec(), b"old".to_vec()));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn swap_survives_a_held_old_and_clean_removes_all_backups() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = scratch("swap-held");
        let exe = dir.join("radar-app.exe");
        std::fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
        let old0 = dir.join("radar-app.old");
        std::fs::copy(&exe, &old0).unwrap();
        // Simulate a previous update's .old image still closing while a second update runs.
        let mut running0 = std::process::Command::new(&old0)
            .args(["--ignored", "--exact", "update::tests::naps"])
            .env("RADAR_NAP", "1")
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let mut running1 = std::process::Command::new(&exe)
            .args(["--ignored", "--exact", "update::tests::naps"])
            .env("RADAR_NAP", "1")
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let old1 = dir.join("radar-app.old1");
        std::fs::write(&old1, b"old1").unwrap();
        let old1_hold = std::fs::OpenOptions::new().read(true).share_mode(0).open(&old1).unwrap();
        let new = dir.join("radar-app.new");
        std::fs::write(&new, b"v2").unwrap();

        swap(&exe, &new).unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"v2");
        assert!(!new.exists());
        let old2 = dir.join("radar-app.old2");
        assert!(old2.exists());

        clean_beside(&exe, 1);
        assert!(old0.exists() && old1.exists() && old2.exists());
        assert_eq!(std::fs::read(&exe).unwrap(), b"v2");

        drop(old1_hold);
        running0.wait().unwrap();
        running1.wait().unwrap();
        clean_beside(&exe, 1);
        assert!(!old0.exists() && !old1.exists() && !old2.exists());
        assert_eq!(std::fs::read(&exe).unwrap(), b"v2");
        std::fs::remove_dir_all(&dir).unwrap();

        // When every slot in the fixed backup set is held, swap fails with SHUT and leaves exe untouched.
        let dir = scratch("swap-all-held");
        let exe = dir.join("radar-app.exe");
        let new = dir.join("radar-app.new");
        std::fs::write(&exe, b"orig").unwrap();
        std::fs::write(&new, b"next").unwrap();
        let mut holds = Vec::new();
        for ext in OLD_EXTS {
            let p = exe.with_extension(ext);
            std::fs::write(&p, b"busy").unwrap();
            holds.push(std::fs::OpenOptions::new().read(true).share_mode(0).open(&p).unwrap());
        }
        let err = swap(&exe, &new).unwrap_err();
        assert_eq!(disk_reason(&err), SHUT);
        assert_eq!(std::fs::read(&exe).unwrap(), b"orig");
        drop(holds);
        clean_beside(&exe, 1);
        for ext in OLD_EXTS {
            assert!(!exe.with_extension(ext).exists(), "{ext} should be removed");
        }
        assert_eq!(std::fs::read(&exe).unwrap(), b"orig");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn writing_beside_never_goes_through_a_link_and_a_missing_exe_keeps_its_backups() {
        let dir = scratch("links");
        // a hard link (no rights needed) under .new to a file elsewhere: that file is not emptied (Codex review)
        let victim = dir.join("victim.txt");
        std::fs::write(&victim, b"keep").unwrap();
        let new = dir.join("radar-app.new");
        std::fs::hard_link(&victim, &new).unwrap();
        alone(&new).and_then(|mut f| f.write_all(b"new")).unwrap();
        assert_eq!(std::fs::read(&victim).unwrap(), b"keep");
        assert_eq!(std::fs::read(&new).unwrap(), b"new");
        // the exe gone from its name (a crash mid-`aside` on FAT): clean leaves .old and .new for the way back
        let exe = dir.join("radar-app.exe");
        std::fs::write(dir.join("radar-app.old"), b"old").unwrap();
        clean_beside(&exe, 2);
        assert!(dir.join("radar-app.old").exists() && new.exists());
        // a copy of an older version (no lock) still writing .zip, opened as std opens (deletes shared): the cleanup
        // after a failed download leaves its file, and the user is told 另一个窗口正在更新 (Gemini review)
        let zip = dir.join("radar-app.zip");
        let mut theirs = std::fs::File::create(&zip).unwrap();
        theirs.write_all(b"theirs").unwrap();
        let e = unlink(&zip).unwrap_err();
        assert_eq!(held_or_disk(&e), BUSY);
        drop(theirs);
        assert_eq!(std::fs::read(&zip).unwrap(), b"theirs");
        unlink(&zip).unwrap();
        assert!(!zip.exists() && unlink(&zip).is_ok());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn clean_beside_deletes_only_the_fixed_backup_set() {
        let dir = scratch("clean-decoys");
        let exe = dir.join("radar-app.exe");
        for name in [
            "radar-app.exe",
            "radar-app.old",
            "radar-app.old1",
            "radar-app.old9",
            "radar-app.new",
            "radar-app.zip",
            "radar-app.old10",
            "radar-app.olden",
            "other.old",
            "radar-app.exe.old",
        ] {
            std::fs::write(dir.join(name), name).unwrap();
        }
        let decoy_dir = dir.join("radar-app.old2");
        std::fs::create_dir_all(&decoy_dir).unwrap();
        std::fs::write(decoy_dir.join("keep.txt"), b"keep").unwrap();

        clean_beside(&exe, 2);

        for gone in ["radar-app.old", "radar-app.old1", "radar-app.old9", "radar-app.new", "radar-app.zip"] {
            assert!(!dir.join(gone).exists(), "{gone} should be removed");
        }
        for kept in ["radar-app.exe", "radar-app.old10", "radar-app.olden", "other.old", "radar-app.exe.old"] {
            assert!(dir.join(kept).exists(), "{kept} must survive");
        }
        assert!(decoy_dir.is_dir() && decoy_dir.join("keep.txt").exists());

        // A directory occupying .old must be skipped (never removed) by swap, which succeeds via .old1.
        let dir_old = dir.join("radar-app.old");
        std::fs::create_dir_all(&dir_old).unwrap();
        std::fs::write(dir_old.join("inside.txt"), b"keep").unwrap();
        let new = dir.join("radar-app.new");
        std::fs::write(&new, b"new-bin").unwrap();
        swap(&exe, &new).unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"new-bin");
        assert!(dir_old.is_dir() && dir_old.join("inside.txt").exists());
        assert!(dir.join("radar-app.old1").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Two copies of the program in one folder update at once: the second is told another is at it and touches
    /// nothing, `clean` at a start meanwhile leaves the download and the backups alone, and the exe that comes out is
    /// the release's, whole.
    #[test]
    fn two_copies_updating_at_once_take_turns() {
        use std::sync::atomic::{AtomicBool, Ordering};
        // bytes deflate cannot shrink, so that the zip is as long as the exe
        let mut x = 0x2545_F491_4F6C_DD1Du64;
        let exe_bytes: Vec<u8> = (0..10_000)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x >> 24) as u8
            })
            .collect();
        let key = pair(1);
        let public = key.public_key().as_ref().to_vec();
        let zip = zipped(&[("radar-app.exe", &exe_bytes)]);
        assert!(zip.len() > 9_000);
        let files = "/releases/download/v0.2.0/potato-radar-v0.2.0-windows-x64.zip";
        // over the held line: the first hundred bytes, the rest once the second copy and the clean are through
        let (at, _) = serve(vec![
            ("/hold/releases/latest/download/latest.json".to_owned(), packed(&key, "0.2.0", &exe_bytes, &["同时更新"], &zip).into_bytes()),
            (format!("/hold{files}"), zip),
        ]);
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let pace = Pace { answer: 30.0, probe: 100.0, slow: 0.0, stall: 30.0, grace: 0.3 };
        let lines = vec![format!("{at}/hold")];
        let (order, r) = block(ask(&client, &lines, &public, pace)).unwrap().unwrap();
        let dir = scratch("two-takers");
        let (exe, old) = (dir.join("app.exe"), dir.join("app.old"));
        std::fs::write(&exe, b"the program").unwrap();
        std::fs::write(&old, b"the program before").unwrap();
        let started = AtomicBool::new(false);
        // the held line lets go however this test ends, so that a failed assert fails at once (Gemini's review)
        struct Open;
        impl Drop for Open {
            fn drop(&mut self) {
                RELEASED.store(true, Ordering::SeqCst);
            }
        }
        RELEASED.store(false, Ordering::SeqCst);
        std::thread::scope(|s| {
            let _open = Open;
            let first = s.spawn(|| take_at(&exe, &client, &lines, &order, &r, pace, &|_| started.store(true, Ordering::SeqCst)));
            let since = Instant::now();
            while !started.load(Ordering::SeqCst) {
                assert!(since.elapsed() < Duration::from_secs(5));
                std::thread::sleep(Duration::from_millis(10));
            }
            // the second copy: told, after the moment it waits, and nothing of the first's is touched
            assert_eq!(take_at(&exe, &client, &lines, &order, &r, pace, &|_| panic!("the second copy downloads")), Err(BUSY));
            // a copy starting meanwhile cleans nothing
            clean_beside(&exe, 1);
            assert!(dir.join("app.zip").exists() && dir.join("app.new").exists());
            assert_eq!(std::fs::read(&old).unwrap(), b"the program before");
            RELEASED.store(true, Ordering::SeqCst);
            assert_eq!(first.join().unwrap(), Ok(()));
        });
        assert_eq!(std::fs::read(&exe).unwrap(), exe_bytes);
        assert_eq!(std::fs::read(&old).unwrap(), b"the program");
        // the second copy clicks again once the first is through: the release is in place, nothing is fetched or moved
        assert_eq!(take_at(&exe, &client, &lines, &order, &r, pace, &|_| panic!("fetched again")), Ok(()));
        assert_eq!(std::fs::read(&old).unwrap(), b"the program");
        // the lock goes with its holder; then the next start cleans up
        assert!(!dir.join(LOCK).exists() && !dir.join("app.zip").exists() && !dir.join("app.new").exists());
        clean_beside(&exe, 1);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A lock left by a program that crashed is no lock: Windows closed it with the process; a file of that name that
    /// is still there (from wherever) is taken over and goes with the lock.
    #[test]
    fn a_lock_left_behind_does_not_block() {
        let dir = scratch("stale-lock");
        let exe = dir.join("app.exe");
        std::fs::write(&exe, b"the program").unwrap();
        std::fs::write(dir.join(LOCK), b"left").unwrap();
        let held = lock(&exe).unwrap();
        assert!(lock(&exe).is_err_and(|e| busy(&e)));
        // another exe in the same folder: the same lock
        assert!(lock(&dir.join("other.exe")).is_err_and(|e| busy(&e)));
        drop(held);
        assert!(!dir.join(LOCK).exists() && exe.exists());
        drop(lock(&exe).unwrap());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn disk_full_io_error_maps_to_full_and_others_to_shut() {
        assert_eq!(disk_reason(&std::io::Error::from(std::io::ErrorKind::StorageFull)), FULL);
        assert_eq!(disk_reason(&std::io::Error::from_raw_os_error(112)), FULL);
        assert_eq!(disk_reason(&std::io::Error::from_raw_os_error(39)), FULL);
        assert_eq!(disk_reason(&std::io::Error::from(std::io::ErrorKind::PermissionDenied)), SHUT);
        assert_eq!(disk_reason(&std::io::Error::from_raw_os_error(5)), SHUT);
        assert_eq!(disk_reason(&std::io::Error::from(std::io::ErrorKind::NotFound)), SHUT);

        let v: serde_json::Value = serde_json::from_str(include_str!("../assets/lang.json")).unwrap();
        let row = v.get(FULL).and_then(|x| x.as_array()).expect("FULL key in lang.json");
        assert_eq!(row.len(), 3);
        assert!(row.iter().all(|s| s.as_str().is_some_and(|t| !t.is_empty())));
    }
}
