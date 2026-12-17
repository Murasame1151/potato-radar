//! the newest release is, asked of every line at once; the release's zip comes over whichever line is fast enough,
//! is checked against that file, and the exe in it takes the running program's place. Every request is a plain GET:
//! nothing about the user or the machine is sent.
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
pub const STUCK: &str = "新版已换好，重开程序即可";

/// What the zip's own signature covers first; then version, zip name, size and hash, a line each.
const PACKED: &str = "potato-radar-update-zip-1";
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
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// `1.2.3` or `1.2.3-rc.1`, with or without a leading v, as something to compare: a pre-release comes before its
/// release.
// shortcut: pre-releases compare as text (rc.10 before rc.2), compare their numbers once one is ever published as
// latest; GitHub's `latest` is never a pre-release
fn version(s: &str) -> Option<([u64; 3], bool, &str)> {
    let s = s.strip_prefix('v').unwrap_or(s);
    let (core, pre) = s.split_once('-').map_or((s, None), |(c, p)| (c, Some(p)));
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
fn lines() -> Vec<String> {
    match std::env::var("RADAR_UPDATE_URL") {
        Ok(given) => given.split(',').map(|s| s.trim().to_owned()).collect(),
        Err(_) => std::iter::once(GITHUB).chain(MIRRORS).map(str::to_owned).collect(),
    }
}

fn wait(secs: f64) -> Duration {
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
    let Ok(mut resp) = client.get(url).send().await else { return Heard::Down };
    if !resp.status().is_success() {
        return Heard::Absent;
    }
    let mut all = Vec::new();
    loop {
        match resp.chunk().await {
            Ok(Some(chunk)) => all.extend_from_slice(&chunk),
            Ok(None) => break,
            Err(_) => return Heard::Down,
        }
        // a release is under a kilobyte; whatever sends more is not one
        if all.len() > 1 << 16 {
            return Heard::Down;
        }
    }
    String::from_utf8(all).ok().and_then(|text| Release::parse(&text, key)).map_or(Heard::Forged, Heard::Good)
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
    let Ok(mut file) = std::fs::File::create(to) else { return Got::Failed };
    let (mut hash, mut got, start) = (digest::Context::new(&digest::SHA256), 0u64, Instant::now());
    loop {
        match timeout(wait(pace.stall), resp.chunk()).await {
            Ok(Ok(Some(chunk))) => {
                got += chunk.len() as u64;
                if got > r.size {
                    return Got::Bad;
                }
                if file.write_all(&chunk).is_err() {
                    return Got::Failed;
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
        }
        if tries.is_empty() && hurry {
            tries.extend(fastest(&speeds).map(|i| (i, false)));
        }
    }
    let _ = std::fs::remove_file(to);
    Err(why)
}

/// Runs `work` to its end on this thread.
fn block<T>(work: impl Future<Output = T>) -> Option<T> {
    Some(tokio::runtime::Builder::new_current_thread().enable_all().build().ok()?.block_on(work))
}
fn client() -> Result<reqwest::Client, &'static str> {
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
            let Ok(Ok(text)) = timeout(wait(PACE.answer), resp.text()).await else { continue };
            if let Some(got) = placed(&text, &key) {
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
    let new = exe.with_extension("new");
    // found out first: megabytes later is late
    std::fs::File::create(&new).map_err(|_| SHUT)?;
    let to = if r.zip.is_some() { exe.with_extension("zip") } else { new.clone() };
    let got = client().and_then(|client| block(download(&client, &lines(), order, r, &to, PACE, progress)).unwrap_or(Err(DOWN)));
    let got = got.and_then(|()| if to == new { Ok(()) } else { unpack(&to, &new, r) }).and_then(|()| swap(&exe, &new).map_err(|_| SHUT));
    if to != new {
        let _ = std::fs::remove_file(&to);
    }
    if got.is_err() {
        let _ = std::fs::remove_file(&new);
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
        let _ = std::fs::write(to.with_file_name(EXPECTED), table);
    }
    std::fs::write(to, exe).map_err(|_| SHUT)
}

/// Puts `new` under the name of `exe`, which is running: Windows lets a running file be renamed, not written over.
/// The program that was running stays beside it as `.old` until the new one deletes it (`clean`).
fn swap(exe: &Path, new: &Path) -> std::io::Result<()> {
    let old = exe.with_extension("old");
    let _ = std::fs::remove_file(&old);
    // NTFS: once the running file has a second name, another file can take its first in one step, so the name is
    // at every moment the old program or the new one
    if std::fs::hard_link(exe, &old).is_ok() {
        return std::fs::rename(new, exe).inspect_err(|_| drop(std::fs::remove_file(&old)));
    }
    aside(exe, new, &old)
}
/// Where there are no hard links (FAT, exFAT): out of the way, then in, and back again if that fails.
fn aside(exe: &Path, new: &Path, old: &Path) -> std::io::Result<()> {
    std::fs::rename(exe, old)?;
    std::fs::rename(new, exe).inspect_err(|_| drop(std::fs::rename(old, exe)))
}

/// Starts the exe again, as this process was started.
pub fn restart() -> std::io::Result<()> {
    std::process::Command::new(std::env::current_exe()?).args(std::env::args_os().skip(1)).spawn().map(drop)
}

/// Deletes what an update left beside the exe: a download that never finished, unless another copy of the program
/// is still writing it, and the program it replaced, which may still be closing, so that is tried for a minute.
pub fn clean() {
    let Ok(exe) = std::env::current_exe() else { return };
    clean_beside(&exe, 120);
}
fn clean_beside(exe: &Path, tries: u32) {
    use std::os::windows::fs::OpenOptionsExt;
    for left in ["new", "zip"].map(|ext| exe.with_extension(ext)) {
        // opened with no sharing: fails while someone has it open
        if std::fs::OpenOptions::new().read(true).share_mode(0).open(&left).is_ok() {
            let _ = std::fs::remove_file(&left);
        }
    }
    let old = exe.with_extension("old");
    for _ in 0..tries {
        if !old.exists() || std::fs::remove_file(&old).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

#[cfg(test)]
mod tests {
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

    fn zipped(files: &[(&str, &[u8])]) -> Vec<u8> {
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
        for (found, running) in [("0.1.1", "0.1.0"), ("0.10.0", "0.9.9"), ("v1.0.0", "0.99.99"), ("1.0.0", "v1.0.0-rc.1"), ("1.0.1-rc.1", "1.0.0")] {
            assert!(newer(found, running) && !newer(running, found), "{found} {running}");
        }
        for (found, running) in [("0.1.0", "0.1.0"), ("nonsense", "0.1.0"), ("1.2", "0.1.0"), ("1.2.3.4", "0.1.0"), ("+1.2.3", "0.1.0"), ("9.9.9", "")] {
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

    /// Stands in for GitHub and the accelerators: each path answers with its bytes; under a line called `slow`, a
    /// hundred bytes every 50 ms; under `late` after 300 ms, under `never` after 5 s. Returns its address, and the
    /// paths it has answered to the end.
    fn serve(files: Vec<(String, Vec<u8>)>) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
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
                    let pieces = body.chunks(if path.starts_with("/slow/") { 100 } else { body.len().max(1) });
                    let last = pieces.len() - 1;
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
        let r = Release { version: "0.1.2".into(), exe: "radar-app.exe".into(), size: 0, sha256: String::new(), notes: Vec::new(), sig: String::new(), zip: Some(zip) };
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
}
