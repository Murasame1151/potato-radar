//! fetched, and now and then look one account up for it. Every failure falls back to fetching directly.
use crate::fetch::{Options, RawPlayer, Status};
use crate::game::Region;
use crate::plan_a::Mode;
use crate::relay_calls;
use anyhow::{bail, Context, Result};
use flate2::{write::GzEncoder, Compression};
use relay_proto::*;
use serde::{de::DeserializeOwned, Serialize};
use std::collections::VecDeque;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::{Acquire, Relaxed, Release}};
use std::sync::Mutex;
use std::time::Duration;

pub use relay_proto::{urgent_window, Answer, UrgentAnswer, UrgentLimit, UrgentPlayer, HEARD_MS, HEDGE_MS, LADDER_FRESH, TASK_GAP, URGENT_WAIT_SECS, URGENT_WINDOW, URGENT_WINDOW_RU};

/// What the cache said of one account's week (`Relay::recent`).
#[derive(Debug, Clone, Default)]
pub struct Heard {
    /// What its snapshots have: a week only when `week` takes it.
    pub recent: Option<Recents>,
    /// Yuyuko lately had nothing for the account: not worth asking.
    pub empty: bool,
    /// The cache has no week and wants Yuyuko's answer back (`upload_yuyuko`).
    pub ticket: Option<String>,
}

/// Where the cache is unless a signed address file says otherwise (`relay-place.json`, written by the app).
/// The name first (Cloudflare DNS only, no proxy: the client trusts the cache's own CA alone), the address if the
/// name does not resolve.
const DEFAULT_URLS: &[&str] = &["https://radar.simohara.fun", "https://129.221.181.165"];
const DEFAULT_CA: &str = include_str!("../assets/relay-ca.pem");
pub const PLACE_FILE: &str = "relay-place.json";
pub(crate) const KEY_FILE: &str = "relay-key.txt";
/// After this many failures in a row the cache is left alone for a while.
const FAILS: u32 = 3;
const REST_SECS: u64 = 600;
/// Most verification tasks taken with one battle's lookup (`Lookup::most_tasks`), whatever the server sends.
pub const MOST_TASKS: u8 = 4;
/// Single verification tasks (a server from before) kept waiting for an idle moment; past this the oldest are dropped.
const MAX_TASKS: usize = 8;
/// The most of an answer read from the cache (unzipped): a lookup of 64 accounts with all their ships is about 1.5 MB.
const MAX_BODY: usize = 8 << 20;
/// The most proof of work a challenge may ask (the server asks 20 bits, about a second): more is a hostile server's.
const MOST_POW_BITS: u32 = 22;
/// The longest challenge seed taken (the server's are about 30 characters): each step of the proof of work hashes it.
const MOST_SEED: usize = 128;
/// The longest key taken from the server (it sends `<id>.<48 hex digits>`).
const MOST_KEY: usize = 128;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const PACK_REQUEST_TIMEOUT: Duration = Duration::from_secs(45);
const PACK_LOGICAL_DEADLINE: Duration = Duration::from_secs(55);
const HTTP2_KEEP_ALIVE_INTERVAL: Duration = Duration::from_secs(30);
const POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(1800);

/// The newest release's version as the cache last told it (`Answer::latest`), for the window to look for an update
static LATEST: Mutex<Option<String>> = Mutex::new(None);

/// What the cache last said the newest release is.
pub fn latest() -> Option<String> {
    LATEST.lock().unwrap_or_else(|e| e.into_inner()).clone()
}
fn valid_latest(v: &str) -> bool {
    if v.is_empty() || v.len() > 32 {
        return false;
    }
    let s = v.strip_prefix('v').unwrap_or(v);
    let (core, pre) = s.split_once('-').map_or((s, None), |(c, p)| (c, Some(p)));
    if pre.is_some_and(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'-'))) {
        return false;
    }
    let mut parts = core.split('.');
    let ok_num = |p: Option<&str>| p.is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) && s.parse::<u64>().is_ok());
    ok_num(parts.next()) && ok_num(parts.next()) && ok_num(parts.next()) && parts.next().is_none()
}
fn heard_latest(v: Option<String>) {
    // a version is short and version-shaped; anything else is not one
    if let Some(v) = v.filter(|v| valid_latest(v)) {
        *LATEST.lock().unwrap_or_else(|e| e.into_inner()) = Some(v);
    }
}

#[cfg(any(test, feature = "test-util"))]
pub fn set_latest_for_test(v: Option<String>) {
    *LATEST.lock().unwrap_or_else(|e| e.into_inner()) = v;
}

#[cfg(any(test, feature = "test-util"))]
pub fn heard_latest_for_test(v: Option<String>) {
    heard_latest(v);
}

fn valid_key(s: &str) -> bool {
    !s.is_empty() && s.len() <= MOST_KEY && s.contains('.') && s.bytes().all(|b| b.is_ascii_graphic())
}

#[cfg(test)]
struct TestDns(std::sync::Arc<dyn reqwest::dns::Resolve>);

#[cfg(test)]
impl reqwest::dns::Resolve for TestDns {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        self.0.resolve(name)
    }
}

fn build_http_with(
    tls: Option<&(String, bool)>,
    connect_timeout: Duration,
    #[cfg(test)] dns: Option<std::sync::Arc<dyn reqwest::dns::Resolve>>,
) -> Result<reqwest::Client> {
    #[allow(unused_mut)]
    let mut builder = reqwest::Client::builder()
        .connect_timeout(connect_timeout)
        .timeout(Duration::from_secs(10))
        .http2_keep_alive_interval(HTTP2_KEEP_ALIVE_INTERVAL)
        .http2_keep_alive_while_idle(true)
        .pool_idle_timeout(POOL_IDLE_TIMEOUT)
        // the cache's answers are its own: never followed elsewhere from the player's address
        .redirect(reqwest::redirect::Policy::none());
    #[cfg(test)]
    if let Some(resolver) = dns {
        builder = builder.dns_resolver(std::sync::Arc::new(TestDns(resolver)));
    }
    match tls {
        Some((ca, public)) => builder.tls_built_in_root_certs(*public).add_root_certificate(reqwest::Certificate::from_pem(ca.as_bytes())?).https_only(true).build().map_err(Into::into),
        None => builder.no_proxy().build().map_err(Into::into),
    }
}

fn build_http(tls: Option<&(String, bool)>, connect_timeout: Duration) -> Result<reqwest::Client> {
    build_http_with(
        tls,
        connect_timeout,
        #[cfg(test)]
        None,
    )
}

/// A response's body, read up to `MAX_BODY`: a hostile server's gzip bomb or endless list stops there.
async fn body_capped(mut r: reqwest::Response) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    while let Some(chunk) = r.chunk().await? {
        if chunk.len() > MAX_BODY - body.len() {
            bail!("the cache's answer is over {MAX_BODY} bytes");
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// `body_capped` as JSON.
async fn json_capped<T: DeserializeOwned>(r: reqwest::Response) -> Result<T> {
    Ok(serde_json::from_slice(&body_capped(r).await?)?)
}

/// Seconds on a monotonic clock since its first use: the rest and urgent windows must not move when the wall clock does.
fn now() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_secs()
}

/// What one battle's vortex lookups brought, for the upload (`fetch::Clients::sink`).
#[derive(Default)]
pub struct Sink {
    pub stats: Vec<(u64, Stats)>,
    pub clans: Vec<(u64, PlayerClan)>,
    /// Players refreshed by their one ship (`fetch::progressive`): the server adds it to what it has.
    pub deltas: Vec<relay_proto::ShipDelta>,
}

/// Result of `Relay::urgent`.
#[derive(Debug, Clone)]
pub enum UrgentOutcome {
    Answer(UrgentAnswer),
    Limited(u64),
    Failed,
}

/// Result of `Relay::post_feedback`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FeedbackSend {
    Created(String),
    Existing(String),
    Quota,
    BadRequest,
    Server(u16),
    Network(String),
}

#[derive(Debug)]
struct UrgentReply {
    status: reqwest::StatusCode,
    before: u64,
    header_wait: Option<u64>,
    body: Result<Vec<u8>>,
}

pub struct Relay {
    http: reqwest::Client,
    tls: Option<(String, bool)>,
    urls: Vec<String>,
    preferred: std::sync::atomic::AtomicUsize,
    connected: std::sync::atomic::AtomicBool,
    key_file: PathBuf,
    key: tokio::sync::Mutex<Option<String>>,
    pack_gate: tokio::sync::Semaphore,
    tasks: Mutex<VecDeque<Task>>,
    /// A batch of `check` is running: the next one is dropped meanwhile.
    checking: std::sync::atomic::AtomicBool,
    fails: AtomicU32,
    pack_fails: AtomicU32,
    slow: AtomicU32,
    rest_until: AtomicU64,
    pack_rest_until: AtomicU64,
    pack_rest_step: AtomicU32,
    pack_probing: std::sync::atomic::AtomicBool,
    hedge_rest_until: AtomicU64,
    /// Urgent cooldown deadlines: `[0]` non-RU (`URGENT_WINDOW`), `[1]` RU (`URGENT_WINDOW_RU`), matching the server.
    urgent_until: [AtomicU64; 2],
    /// When this install last registered (proof of work): at most once per `REST_SECS`, whatever answers 401.
    registered: Mutex<Option<std::time::Instant>>,
    #[cfg(test)]
    dns: Option<std::sync::Arc<dyn reqwest::dns::Resolve>>,
    #[cfg(test)]
    after_build_delay: Mutex<Option<Duration>>,
}

/// The address file the app keeps beside the data, if it is readable; else the built-in one.
fn place(data: &Path) -> Place {
    std::fs::read(data.join(PLACE_FILE)).ok().and_then(|b| serde_json::from_slice::<Place>(&b).ok()).filter(|p| !p.urls.is_empty()).unwrap_or_else(|| Place { urls: DEFAULT_URLS.iter().map(|s| s.to_string()).collect(), ca: DEFAULT_CA.into(), issued: 0, public: false })
}

fn gzip(body: &[u8]) -> Result<Vec<u8>> {
    let mut z = GzEncoder::new(Vec::new(), Compression::fast());
    z.write_all(body)?;
    Ok(z.finish()?)
}

#[cfg(feature = "test-util")]
pub fn gunzip_for_test(body: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    std::io::Read::read_to_end(&mut flate2::read::GzDecoder::new(body), &mut out)?;
    Ok(out)
}

/// Request timeout and optional shortened connect timeout for one `send_timeout` attempt with `rem` left before the
/// deadline. Whenever the default `CONNECT_TIMEOUT` would not stay strictly below `req_timeout` (with room for client
/// setup), returns a shortened `connect_timeout < req_timeout` so unanswered SYN-drops still fail over as connect errors.
fn deadline_timeouts(rem: Duration) -> (Duration, Option<Duration>) {
    let margin = (rem / 4).min(Duration::from_millis(200));
    let req_timeout = rem.saturating_sub(margin).max(Duration::from_millis(1));
    let connect_timeout = if req_timeout <= CONNECT_TIMEOUT + Duration::from_millis(200) {
        Some(CONNECT_TIMEOUT.min((req_timeout / 3).max(Duration::from_micros(1))))
    } else {
        None
    };
    (req_timeout, connect_timeout)
}

impl Relay {
    pub fn new(data: &Path) -> Result<Self> {
        let place = place(data);
        let tls = Some((place.ca, place.public));
        let http = build_http(tls.as_ref(), CONNECT_TIMEOUT)?;
        Self::with_http(data, place.urls, http, tls)
    }

    #[cfg(any(test, feature = "test-util"))]
    pub fn new_plain_for_test(data: &Path) -> Result<Self> {
        let place = place(data);
        let http = build_http(None, CONNECT_TIMEOUT)?;
        Self::with_http(data, place.urls, http, None)
    }

    fn with_http(data: &Path, urls: Vec<String>, http: reqwest::Client, tls: Option<(String, bool)>) -> Result<Self> {
        Ok(Self {
            http,
            tls,
            urls,
            preferred: std::sync::atomic::AtomicUsize::new(0),
            connected: std::sync::atomic::AtomicBool::new(false),
            key_file: data.join(KEY_FILE),
            key: tokio::sync::Mutex::new(None),
            pack_gate: tokio::sync::Semaphore::new(1),
            tasks: Mutex::default(),
            checking: Default::default(),
            fails: AtomicU32::new(0),
            pack_fails: AtomicU32::new(0),
            slow: AtomicU32::new(0),
            rest_until: AtomicU64::new(0),
            pack_rest_until: AtomicU64::new(0),
            pack_rest_step: AtomicU32::new(0),
            pack_probing: std::sync::atomic::AtomicBool::new(false),
            hedge_rest_until: AtomicU64::new(0),
            urgent_until: [AtomicU64::new(0), AtomicU64::new(0)],
            registered: Mutex::new(None),
            #[cfg(test)]
            dns: None,
            #[cfg(test)]
            after_build_delay: Mutex::new(None),
        })
    }

    /// Registers ahead of the first battle so its lookup does not wait for proof of work.
    /// Does not make a network request when a key is already on disk.
    pub async fn warm(&self) {
        if self.resting() {
            return;
        }
        match self.ensure_key().await {
            Ok((_, false)) => {}
            r @ (Ok((_, true)) | Err(_)) => {
                self.outcome(&r);
                if let Err(e) = r {
                    eprintln!("共享缓存连不上，先自己拉: {e:#}");
                }
            }
        }
    }

    /// Off for a while after failures in a row.
    pub fn resting(&self) -> bool {
        now() < self.rest_until.load(Acquire)
    }

    /// Pack uploads off for a while after ordinary pack failures in a row, or a global refusal (HTTP 403).
    pub fn pack_resting(&self) -> bool {
        now() < self.pack_rest_until.load(Acquire)
    }

    /// Skipping the pre-fetch hedge wait for a while after repeated hedge timeouts; lookups, uploads and other calls still run.
    pub fn hedge_resting(&self) -> bool {
        now() < self.hedge_rest_until.load(Acquire)
    }

    fn urgent_slot(&self, region: Region) -> &AtomicU64 {
        &self.urgent_until[usize::from(region == Region::Ru)]
    }

    /// Seconds left in the client-side urgent request window for `region` (0 = allowed to send).
    pub fn urgent_wait_for(&self, region: Region) -> u64 {
        self.urgent_slot(region).load(Relaxed).saturating_sub(now())
    }

    /// Seconds left in any active client-side urgent request window (0 = allowed to send).
    pub fn urgent_wait(&self) -> u64 {
        let n = now();
        self.urgent_until[0].load(Relaxed).max(self.urgent_until[1].load(Relaxed)).saturating_sub(n)
    }

    pub(crate) fn rest(&self) {
        let until = now() + REST_SECS;
        self.rest_until.store(until, Release);
        self.pack_rest_until.store(until, Release);
        self.fails.store(0, Release);
        self.pack_fails.store(0, Release);
        self.pack_rest_step.store(0, Release);
        self.pack_probing.store(false, Release);
    }

    /// Records whether a battle's lookup answered within `HEDGE_MS`: `FAILS` timeouts in a row stop waiting for a while,
    /// without resting the cache itself.
    pub fn hedged(&self, in_time: bool) {
        if in_time {
            self.slow.store(0, Relaxed);
        } else if !self.hedge_resting() && self.slow.fetch_add(1, Relaxed) + 1 >= FAILS {
            self.hedge_rest_until.store(now() + REST_SECS, Release);
            self.slow.store(0, Release);
        }
    }

    fn outcome<T>(&self, r: &Result<T>) {
        if r.is_ok() {
            self.fails.store(0, Relaxed);
        } else if !self.resting() && self.fails.fetch_add(1, Relaxed) + 1 >= FAILS {
            self.rest_until.store(now() + REST_SECS, Release);
            self.fails.store(0, Release);
        }
    }

    fn build_attempt_http(&self, connect_timeout: Duration) -> Result<reqwest::Client> {
        build_http_with(
            self.tls.as_ref(),
            connect_timeout,
            #[cfg(test)]
            self.dns.clone(),
        )
    }

    async fn send_inner(
        &self,
        path: &str,
        body: Option<Vec<u8>>,
        key: Option<&str>,
        deadline: Option<tokio::time::Instant>,
        urgent_window: Option<(Region, u64, u64)>,
    ) -> Result<reqwest::Response> {
        let gz = body.as_deref().map(gzip).transpose()?;
        let mut last = None;
        let start = self.preferred.load(Relaxed) % self.urls.len().max(1);
        for off in 0..self.urls.len() {
            let idx = (start + off) % self.urls.len();
            let base = &self.urls[idx];
            let mut timeouts = if let Some(dl) = deadline {
                let rem = dl.saturating_duration_since(tokio::time::Instant::now());
                if rem.is_zero() {
                    bail!("deadline elapsed");
                }
                Some(deadline_timeouts(rem))
            } else {
                None
            };
            let mut http_owned = if let Some((_, Some(ct))) = timeouts {
                Some(self.build_attempt_http(ct)?)
            } else {
                None
            };
            #[cfg(test)]
            {
                let delay = self.after_build_delay.lock().unwrap().take();
                if let Some(delay) = delay {
                    tokio::time::sleep(delay).await;
                }
            }
            if let (Some(dl), Some((req_t, conn_opt))) = (deadline, timeouts) {
                let rem_after = dl.saturating_duration_since(tokio::time::Instant::now());
                if rem_after.is_zero() {
                    bail!("deadline elapsed");
                }
                let mut eff_ct = conn_opt.unwrap_or(CONNECT_TIMEOUT);
                let (req2, ct2) = deadline_timeouts(rem_after);
                if eff_ct >= req2 {
                    // Only rebuild if we previously reused self.http (crossing the 3.4s boundary during scheduling/setup).
                    if conn_opt.is_none() {
                        if let Some(ct) = ct2 {
                            http_owned = Some(self.build_attempt_http(ct)?);
                            timeouts = Some((req2, Some(ct)));
                            eff_ct = ct;
                        } else {
                            bail!("deadline elapsed");
                        }
                    } else {
                        bail!("deadline elapsed");
                    }
                } else {
                    timeouts = Some((req_t, conn_opt));
                }
                let margin = (eff_ct / 2).min(Duration::from_millis(10));
                if dl.saturating_duration_since(tokio::time::Instant::now()) <= eff_ct + margin {
                    bail!("deadline elapsed");
                }
            }
            let client = http_owned.as_ref().unwrap_or(&self.http);
            let url = format!("{base}{path}");
            let mut req = match &gz {
                Some(b) => client.post(&url).header("content-type", "application/json").header("content-encoding", "gzip").body(b.clone()),
                None => client.get(&url),
            };
            if let Some(k) = key {
                req = req.bearer_auth(k);
            }
            if let Some((t, _)) = timeouts {
                req = req.timeout(t);
            }
            if let Some((region, _, window_secs)) = urgent_window {
                self.urgent_slot(region).store(now() + window_secs, Relaxed);
            }
            match req.send().await {
                Ok(r) => {
                    self.preferred.store(idx, Relaxed);
                    self.connected.store(true, Relaxed);
                    return Ok(r);
                }
                // the request may have reached the server: never sent twice (the addresses are one server's)
                Err(e) if !e.is_connect() => {
                    if let Some((region, before, _)) = urgent_window.filter(|_| e.is_builder()) {
                        self.urgent_slot(region).store(before, Relaxed);
                    }
                    return Err(e.into());
                }
                Err(e) => {
                    self.connected.store(false, Relaxed);
                    if let Some((region, before, _)) = urgent_window {
                        self.urgent_slot(region).store(before, Relaxed);
                    }
                    last = Some(e);
                }
            }
        }
        Err(last.map_or_else(|| anyhow::anyhow!("no address for the cache"), Into::into))
    }

    async fn send_timeout(&self, path: &str, body: Option<Vec<u8>>, key: Option<&str>, deadline: Option<tokio::time::Instant>) -> Result<reqwest::Response> {
        self.send_inner(path, body, key, deadline, None).await
    }

    async fn send(&self, path: &str, body: Option<Vec<u8>>, key: Option<&str>) -> Result<reqwest::Response> {
        self.send_timeout(path, body, key, None).await
    }

    /// This install's key, registered on first use (a second or so of proof of work).
    /// Also reports whether this call registered a new key over the network.
    async fn ensure_key(&self) -> Result<(String, bool)> {
        self.ensure_key_within(None).await
    }

    async fn key_within(&self, deadline: Option<tokio::time::Instant>) -> Result<String> {
        self.ensure_key_within(deadline).await.map(|(k, _)| k)
    }

    async fn ensure_key_within(&self, deadline: Option<tokio::time::Instant>) -> Result<(String, bool)> {
        let mut held = self.key.lock().await;
        if let Some(k) = held.as_ref() {
            return Ok((k.clone(), false));
        }
        if let Some(k) = std::fs::read_to_string(&self.key_file).ok().map(|s| s.trim().to_string()).filter(|s| valid_key(s)) {
            *held = Some(k.clone());
            return Ok((k, false));
        }
        if let Some(at) = self.registered.lock().unwrap().filter(|at| at.elapsed() < Duration::from_secs(REST_SECS)) {
            bail!("registered {}s ago: not again so soon", at.elapsed().as_secs());
        }
        let c: Challenge = json_capped(self.send_timeout("/v1/challenge", None, None, deadline).await?.error_for_status()?).await?;
        if c.bits > MOST_POW_BITS || c.seed.is_empty() || c.seed.len() > MOST_SEED {
            bail!("the cache asked for {} bits of proof of work over {} bytes", c.bits, c.seed.len());
        }
        if deadline.is_some_and(|dl| dl.saturating_duration_since(tokio::time::Instant::now()).is_zero()) {
            bail!("deadline elapsed");
        }
        let seed = c.seed.clone();
        let nonce = tokio::task::spawn_blocking(move || pow_solve(&seed, c.bits)).await?;
        let body = serde_json::to_vec(&Hello { seed: c.seed, nonce })?;
        let r = self.send_timeout("/v1/hello", Some(body), None, deadline).await?;
        // Only record registration cooldown once /v1/hello actually answered (not when cancelled or timed out before reaching it).
        let ok = match r.error_for_status() {
            Ok(ok) => ok,
            Err(e) => {
                *self.registered.lock().unwrap_or_else(|e| e.into_inner()) = Some(std::time::Instant::now());
                return Err(e.into());
            }
        };
        let bytes = body_capped(ok).await?;
        *self.registered.lock().unwrap_or_else(|e| e.into_inner()) = Some(std::time::Instant::now());
        let w: Welcome = serde_json::from_slice(&bytes)?;
        if !valid_key(&w.key) {
            bail!("the cache sent a key that is not one");
        }
        crate::cache::replace(&self.key_file, &w.key)?;
        *held = Some(w.key.clone());
        Ok((w.key, true))
    }

    async fn key(&self) -> Result<String> {
        self.ensure_key().await.map(|(k, _)| k)
    }

    /// Drops the key the server refused (401), unless a request that saw the same 401 has registered a new one already.
    async fn forget(&self, refused: &str) {
        let mut held = self.key.lock().await;
        if held.as_deref() == Some(refused) {
            *held = None;
            crate::own::remove_file(&self.key_file).ok();
        }
    }

    async fn post_authed(&self, path: &str, body: Vec<u8>) -> Result<reqwest::Response> {
        let key = self.key().await?;
        let r = self.send(path, Some(body.clone()), Some(&key)).await?;
        let r = if r.status() == reqwest::StatusCode::UNAUTHORIZED {
            // the server forgot the key (a new database): a new one, once
            self.forget(&key).await;
            let key = self.key().await?;
            self.send(path, Some(body), Some(&key)).await?
        } else {
            r
        };
        if r.status() == reqwest::StatusCode::FORBIDDEN {
            self.rest();
        }
        Ok(r)
    }

    async fn post_authed_within(&self, path: &str, body: Vec<u8>, deadline: Option<tokio::time::Instant>) -> Result<reqwest::Response> {
        let key = self.key_within(deadline).await?;
        let r = self.send_timeout(path, Some(body.clone()), Some(&key), deadline).await?;
        let r = if r.status() == reqwest::StatusCode::UNAUTHORIZED {
            self.forget(&key).await;
            let key = self.key_within(deadline).await?;
            self.send_timeout(path, Some(body), Some(&key), deadline).await?
        } else {
            r
        };
        if r.status() == reqwest::StatusCode::FORBIDDEN {
            self.rest();
        }
        Ok(r)
    }

    /// A call, timed for the hourly beat (relay_calls.rs) under the kind its path names.
    async fn call<Q: Serialize, R: DeserializeOwned>(&self, path: &str, q: &Q) -> Result<Option<R>> {
        let started = std::time::Instant::now();
        let r = async {
            let r = self.post_authed(path, serde_json::to_vec(q)?).await?;
            match r.status().as_u16() {
                204 => Ok(None),
                200 => Ok(Some(json_capped(r).await?)),
                s => Err(relay_calls::Answered(s).into()),
            }
        }
        .await;
        let kind = path.strip_prefix("/v1/").unwrap_or(path);
        relay_calls::record(kind, started.elapsed(), r.as_ref().map_or_else(relay_calls::outcome_of, |_| relay_calls::Outcome::Answered));
        if kind == "lookup" {
            eprintln!("共享缓存查询用时 {:.2}s{}", started.elapsed().as_secs_f64(), if r.is_ok() { "" } else { "，没成" });
        }
        r
    }

    /// One battle's lookup. None when the cache is resting, down or says no: the battle goes on without it. It takes up to
    /// `most_tasks` verification tasks along (0 for none; `Answer::tasks`, for `check`). Whatever the server sends, only
    /// tasks of `region` are kept, `MOST_TASKS` at most; a single `Answer::task` (a server from before) waits for `work`
    /// between battles.
    pub async fn lookup(&self, region: Region, accounts: Vec<u64>, clans_of: Vec<u64>, ladders: Vec<u64>, most_tasks: u8) -> Option<Answer> {
        self.lookup_heard(region, accounts, clans_of, ladders, most_tasks, None).await
    }

    /// `lookup`; with `heard`, the answer is asked for streamed and `heard` fires as soon as the server says it has the
    /// list (`Received`), before it answers.
    pub async fn lookup_heard(&self, region: Region, mut accounts: Vec<u64>, mut clans_of: Vec<u64>, mut ladders: Vec<u64>, most_tasks: u8, heard: Option<tokio::sync::oneshot::Sender<()>>) -> Option<Answer> {
        if self.resting() || (accounts.is_empty() && clans_of.is_empty() && ladders.is_empty()) {
            return None;
        }
        accounts.truncate(MOST_IDS);
        clans_of.truncate(MOST_IDS);
        ladders.truncate(MOST_IDS);
        // only the battle's lookup takes tasks (the old single one too, from a server from before)
        let most_tasks = most_tasks.min(MOST_TASKS);
        let q = Lookup { region: region.code().into(), accounts, clans_of, ladders, help: most_tasks > 0, recent: vec![], most_tasks, stream: heard.is_some() };
        let r = match heard {
            Some(heard) => self.lookup_streamed(&q, heard).await,
            None => self.call::<_, Answer>("/v1/lookup", &q).await.and_then(|a| a.context("empty answer")),
        };
        self.outcome(&r);
        let mut a = r.map_err(|e| eprintln!("共享缓存没回: {e:#}")).ok()?;
        a.region = region_code(region.code());
        heard_latest(a.latest.take());
        // the old single task, from a server that sends no batch: between battles
        if let Some(t) = a.task.take().filter(|t| most_tasks > 0 && a.tasks.is_empty() && t.region == region.code() && t.account > 0) {
            let mut q = self.tasks.lock().unwrap();
            q.push_back(t);
            // back-to-back battles or an import pile them up faster than idle moments work them off: the oldest go
            if q.len() > MAX_TASKS {
                q.pop_front();
            }
        }
        a.tasks.retain(|t| t.region == region.code() && t.account > 0);
        a.tasks.truncate(most_tasks.into());
        Some(a)
    }

    /// `/v1/lookup` with `Lookup::stream`: NDJSON, a `Received` line, then the `Answer` line. A server from before sends
    /// the one JSON.
    async fn lookup_streamed(&self, q: &Lookup, heard: tokio::sync::oneshot::Sender<()>) -> Result<Answer> {
        const MAX_RECEIVED_LINE: usize = 256;
        let started = std::time::Instant::now();
        let mut heard_in_time = false;
        let r = async {
            let mut r = self.post_authed("/v1/lookup", serde_json::to_vec(q)?).await?;
            if r.status() != reqwest::StatusCode::OK {
                return Err(relay_calls::Answered(r.status().as_u16()).into());
            }
            if !r.headers().get("content-type").and_then(|v| v.to_str().ok()).is_some_and(|t| t.starts_with("application/x-ndjson")) {
                return json_capped(r).await;
            }
            let (mut body, mut heard, mut total) = (Vec::new(), Some(heard), 0usize);
            while let Some(chunk) = r.chunk().await? {
                if chunk.len() > MAX_BODY - total {
                    bail!("the cache's answer is over {MAX_BODY} bytes");
                }
                total += chunk.len();
                body.extend_from_slice(&chunk);
                if heard.is_some() {
                    match body.iter().position(|&b| b == b'\n') {
                        Some(end) => {
                            if end > MAX_RECEIVED_LINE {
                                bail!("the cache's Received line is over {MAX_RECEIVED_LINE} bytes");
                            }
                            serde_json::from_slice::<relay_proto::Received>(&body[..end])?;
                            if started.elapsed() <= Duration::from_millis(HEDGE_MS) {
                                heard_in_time = true;
                            }
                            heard.take().map(|h| h.send(()));
                            body.drain(..=end);
                        }
                        None if body.len() > MAX_RECEIVED_LINE => {
                            bail!("the cache's Received line is over {MAX_RECEIVED_LINE} bytes");
                        }
                        None => {}
                    }
                }
            }
            if heard.is_some() {
                bail!("a streamed answer without its Received line");
            }
            Ok(serde_json::from_slice(&body)?)
        }
        .await;
        let took = started.elapsed();
        let limit_ms = if heard_in_time { HEARD_MS } else { HEDGE_MS };
        let late = took.as_millis() > u128::from(limit_ms);
        relay_calls::record_with("lookup", took, r.as_ref().map_or_else(relay_calls::outcome_of, |_| relay_calls::Outcome::Answered), late);
        eprintln!("共享缓存查询用时 {:.2}s{}", took.as_secs_f64(), if r.is_ok() { "" } else { "，没成" });
        r
    }

    /// Asks the server to fetch players whose local lookup failed (`POST /v1/urgent`), for every region.
    pub async fn urgent(&self, region: Region, players: Vec<UrgentPlayer>) -> UrgentOutcome {
        // the server may wait URGENT_WAIT_SECS for its helpers
        self.urgent_within(region, players, Duration::from_secs(URGENT_WAIT_SECS + 10)).await
    }

    async fn urgent_tries(&self, region: Region, body: &[u8], window: u64, deadline: tokio::time::Instant) -> Result<UrgentReply> {
        let slot = self.urgent_slot(region);
        let mut key = self.key_within(Some(deadline)).await?;
        for again in [false, true] {
            if deadline.saturating_duration_since(tokio::time::Instant::now()).is_zero() {
                bail!("deadline elapsed");
            }
            let before = slot.load(Relaxed);
            let r = self.send_inner("/v1/urgent", Some(body.to_vec()), Some(&key), Some(deadline), Some((region, before, window))).await;
            match r {
                Err(e) => return Err(e),
                // the server forgot the key (a new database): refused unseen, a new one, once
                Ok(r) if r.status() == reqwest::StatusCode::UNAUTHORIZED && !again => {
                    slot.store(before, Relaxed);
                    self.forget(&key).await;
                    key = self.key_within(Some(deadline)).await?;
                }
                Ok(r) => {
                    let status = r.status();
                    let pre_window = status.is_redirection() || matches!(status.as_u16(), 400 | 401 | 403 | 404 | 405 | 413 | 415 | 422 | 503);
                    if pre_window {
                        slot.store(before, Relaxed);
                    }
                    let header_wait = r.headers().get("retry-after").and_then(|v| v.to_str().ok()).and_then(|s| s.trim().parse::<u64>().ok());
                    let body = if pre_window { Ok(Vec::new()) } else { body_capped(r).await };
                    return Ok(UrgentReply { status, before, header_wait, body });
                }
            }
        }
        unreachable!("the second try returns")
    }

    /// `urgent`, all of it inside `total`: the key (a new one after 401 too), the tries and the answer. The urgent
    /// window counts from each try, as the server's does from receipt (the battle may end before the answer comes); it
    /// is put back only when the try surely did not reach the server.
    async fn urgent_within(&self, region: Region, mut players: Vec<UrgentPlayer>, total: Duration) -> UrgentOutcome {
        if region == Region::Cn {
            players.retain(|p| p.id.is_some_and(|id| id > 0));
        }
        if self.resting() || self.urgent_wait_for(region) > 0 || players.is_empty() {
            return UrgentOutcome::Failed;
        }
        players.truncate(MOST_IDS);
        let body = match serde_json::to_vec(&UrgentRequest { region: region.code().into(), players }) {
            Ok(b) => b,
            Err(_) => return UrgentOutcome::Failed,
        };
        let slot = self.urgent_slot(region);
        let window = urgent_window(region.code());
        let started = std::time::Instant::now();
        let deadline = tokio::time::Instant::now() + total;
        let resp = tokio::time::timeout_at(deadline, self.urgent_tries(region, &body, window, deadline)).await.unwrap_or_else(|e| Err(anyhow::Error::new(e).context(format!("no answer in {total:?}"))));
        let outcome = match &resp {
            Ok(UrgentReply { status: reqwest::StatusCode::OK, body: Ok(_), .. }) => relay_calls::Outcome::Answered,
            Ok(UrgentReply { status: reqwest::StatusCode::OK, body: Err(e), .. }) => relay_calls::outcome_of(e),
            Ok(_) => relay_calls::Outcome::Refused,
            Err(e) => relay_calls::outcome_of(e),
        };
        relay_calls::record("urgent", started.elapsed(), outcome);
        match resp {
            Ok(UrgentReply { status: reqwest::StatusCode::OK, body, .. }) => match body.and_then(|b| Ok(serde_json::from_slice::<UrgentAnswer>(&b)?)) {
                Ok(ans) => {
                    self.outcome(&Ok(()));
                    slot.store(now() + window, Relaxed);
                    UrgentOutcome::Answer(ans)
                }
                Err(e) => {
                    let err: Result<()> = Err(e);
                    self.outcome(&err);
                    UrgentOutcome::Failed
                }
            },
            Ok(UrgentReply { status: reqwest::StatusCode::TOO_MANY_REQUESTS, before, header_wait, body }) => {
                let body_wait = body.ok().and_then(|b| serde_json::from_slice::<UrgentLimit>(&b).ok()).map(|l| l.retry_after);
                match body_wait.or(header_wait) {
                    Some(raw) => {
                        let wait = raw.clamp(1, window);
                        slot.store(now() + wait, Relaxed);
                        UrgentOutcome::Limited(wait)
                    }
                    None => {
                        // bare 429 (pre-handler concurrency/burst limit): server did not consume the 15-minute window
                        slot.store(before, Relaxed);
                        UrgentOutcome::Failed
                    }
                }
            }
            Ok(UrgentReply { status, .. }) => {
                let s = status.as_u16();
                if status == reqwest::StatusCode::FORBIDDEN {
                    self.rest();
                } else {
                    let err: Result<()> = Err(anyhow::anyhow!("urgent HTTP {s}"));
                    self.outcome(&err);
                }
                eprintln!("共享缓存代查失败: HTTP {s}");
                UrgentOutcome::Failed
            }
            Err(e) => {
                let err: Result<()> = Err(e);
                self.outcome(&err);
                eprintln!("共享缓存代查没连上");
                UrgentOutcome::Failed
            }
        }
    }

    async fn recent_inner(&self, region: Region, id: u64, limit: Option<Duration>) -> Option<Heard> {
        if self.resting() {
            return None;
        }
        let q = Lookup { region: region.code().into(), recent: vec![id], ..Default::default() };
        let started = std::time::Instant::now();
        let deadline = limit
            .filter(|_| self.urls.len() > 1 && !self.connected.load(Relaxed))
            .map(|d| tokio::time::Instant::now() + d);
        let fetch = async {
            let body = serde_json::to_vec(&q)?;
            let r = match deadline {
                Some(_) => self.post_authed_within("/v1/lookup", body, deadline).await?,
                None => self.post_authed("/v1/lookup", body).await?,
            };
            match r.status().as_u16() {
                200 => json_capped::<Answer>(r).await,
                204 => bail!("empty answer"),
                s => Err(relay_calls::Answered(s).into()),
            }
        };
        let r = match limit {
            // Wrap inside Relay when already connected so pooled connections are reused; pass a deadline while
            // disconnected so a stalled first URL fails over within `limit`.
            Some(d) => match tokio::time::timeout(d, fetch).await {
                Ok(res) => res,
                Err(e) => {
                    self.connected.store(false, Relaxed);
                    Err(anyhow::Error::new(e))
                }
            },
            None => fetch.await,
        };
        let took = started.elapsed();
        relay_calls::record_with("lookup", took, r.as_ref().map_or_else(relay_calls::outcome_of, |_| relay_calls::Outcome::Answered), false);
        eprintln!("共享缓存查询用时 {:.2}s{}", took.as_secs_f64(), if r.is_ok() { "" } else { "，没成" });
        let rate_limited = r.as_ref().err().and_then(|e| e.downcast_ref::<relay_calls::Answered>()).is_some_and(|a| a.0 == 429);
        if !rate_limited {
            self.outcome(&r);
        }
        let a = r.map_err(|e| eprintln!("共享缓存没回近期战绩: {e:#}")).ok()?;
        Some(Heard {
            empty: a.recent_empty.contains(&id),
            ticket: a.ticket.filter(|_| a.recent_none.contains(&id)),
            recent: a.recent.into_iter().find(|x| x.id == id),
        })
    }

    /// What one account played lately, as the cache has it (its snapshots, or a Yuyuko answer some client uploaded); none
    /// when the cache is off or does not answer.
    pub async fn recent(&self, region: Region, id: u64) -> Option<Heard> {
        self.recent_inner(region, id, None).await
    }

    /// `recent` bounded by `limit`, keeping pool reuse, timeout telemetry, and failure breaker updates intact.
    pub async fn recent_within(&self, region: Region, id: u64, limit: Duration) -> Option<Heard> {
        self.recent_inner(region, id, Some(limit)).await
    }

    /// Yuyuko's answer for `id`, which the cache asked for (`Heard::ticket`), slimmed to what it reads.
    pub async fn upload_yuyuko(&self, ticket: &str, id: u64, answer: &serde_json::Value) {
        if self.resting() {
            return;
        }
        let u = Upload { ticket: ticket.into(), yuyuko: vec![(id, yuyuko_slim(answer))], ..Default::default() };
        if let Err(e) = self.call::<_, ()>("/v1/upload", &u).await {
            eprintln!("共享缓存没收下七天战绩: {e:#}");
        }
    }

    /// What this battle fetched itself, for the ids the ticket covers.
    pub async fn upload(&self, ticket: &str, stats: Vec<(u64, Stats)>, clans: Vec<(u64, PlayerClan)>, deltas: Vec<relay_proto::ShipDelta>) {
        let clans: Vec<_> = clans.into_iter().filter(|(_, c)| client_clan_sound(c)).collect();
        if (stats.is_empty() && clans.is_empty() && deltas.is_empty()) || self.resting() {
            return;
        }
        let n = stats.len() + clans.len() + deltas.len();
        let r = self.call::<_, ()>("/v1/upload", &Upload { ticket: ticket.into(), stats, clans_of: clans, deltas, yuyuko: vec![] }).await;
        match r {
            Ok(_) => eprintln!("共享缓存：传上去 {n} 条"),
            Err(e) => eprintln!("共享缓存上传失败: {e:#}"),
        }
    }

    /// it go. It brings how the calls to the server went since the last beat taken (「连接延迟」). True when taken.
    pub async fn beat(&self, region: Option<Region>, version: &str) -> bool {
        if self.resting() {
            return false;
        }
        let (calls, upto) = relay_calls::hour();
        let r = self.call::<_, ()>("/v1/beat", &Beat { region: region.map(|r| r.code().into()), version: Some(version.into()), calls }).await;
        if r.is_ok() {
            relay_calls::sent(upto);
        }
        r.map_err(|e| eprintln!("在线统计没发出去: {e:#}")).is_ok()
    }

    pub async fn register(&self, battle: Register) {
        if self.resting() {
            return;
        }
        if let Err(e) = self.call::<_, ()>("/v1/battle", &battle).await {
            eprintln!("开局登记没发出去: {e:#}");
        }
    }

    /// battle made again from the replay (`put_again`).
    pub async fn put_pack(&self, fingerprint: &str, start: u64, sealed: radar_seal_sys::SealedPack) -> Result<(u16, bool)> {
        self.put_bytes("/v1/pack", fingerprint, start, sealed.into_bytes(), PACK_REQUEST_TIMEOUT).await
    }

    /// The battle made again from the client's own replay and sealed, as the server asked after its pack; the HTTP status.
    pub async fn put_again(&self, fingerprint: &str, start: u64, sealed: radar_seal_sys::SealedPack) -> Result<u16> {
        Ok(self.put_bytes("/v1/again", fingerprint, start, sealed.into_bytes(), PACK_REQUEST_TIMEOUT).await?.0)
    }

    /// A refreshed schema-1 battle log (`POST /v1/pack/research1`), reusing the battle's fingerprint, start time and
    /// client key; returns the HTTP status (201 accepted, 200 duplicate/declined, 404 old server).
    pub async fn put_research1(&self, fingerprint: &str, start: u64, sealed: radar_seal_sys::SealedPack) -> Result<u16> {
        Ok(self.put_bytes("/v1/pack/research1", fingerprint, start, sealed.into_bytes(), PACK_REQUEST_TIMEOUT).await?.0)
    }

    async fn put_bytes(&self, path: &str, fingerprint: &str, start: u64, bytes: Vec<u8>, timeout: Duration) -> Result<(u16, bool)> {
        let _gate = self.pack_gate.acquire().await.ok();
        if self.pack_resting() {
            bail!("pack uploads are resting");
        }
        let logical_deadline = if timeout >= Duration::from_secs(10) {
            tokio::time::Instant::now() + PACK_LOGICAL_DEADLINE.max(timeout)
        } else {
            tokio::time::Instant::now() + timeout + Duration::from_secs(2)
        };
        let post = |key: String| {
            let bytes = bytes.clone();
            async move {
                let mut last = None;
                for base in &self.urls {
                    let rem = logical_deadline.saturating_duration_since(tokio::time::Instant::now());
                    if rem.is_zero() {
                        anyhow::bail!("pack upload deadline elapsed");
                    }
                    let req = self
                        .http
                        .post(format!("{base}{path}"))
                        .bearer_auth(&key)
                        .timeout(timeout.min(rem))
                        .header("content-type", "application/octet-stream")
                        .header("x-battle", fingerprint)
                        .header("x-start", start.to_string());
                    match req.body(bytes.clone()).send().await {
                        Ok(r) => {
                            let status = r.status().as_u16();
                            let again = r.headers().get("x-again").is_some_and(|v| v == "1");
                            let retry_after = r
                                .headers()
                                .get(reqwest::header::RETRY_AFTER)
                                .and_then(|v| v.to_str().ok())
                                .and_then(|s| s.trim().parse::<u64>().ok());
                            return Ok((status, again, retry_after));
                        }
                        Err(e) if !e.is_connect() => return Err(e.into()),
                        Err(e) => last = Some(e),
                    }
                }
                Err(last.map_or_else(|| anyhow::anyhow!("no address for the cache"), Into::into))
            }
        };
        let started = std::time::Instant::now();
        let was_probing = self.pack_rest_step.load(Acquire) > 0 && now() >= self.pack_rest_until.load(Acquire);
        if was_probing {
            self.pack_probing.store(true, Release);
        }
        // a key that cannot be had counts as a failed call too: the client rests instead of sealing a pack every 15 s
        let key_within = || async {
            tokio::time::timeout_at(logical_deadline, self.key())
                .await
                .map_err(|_| anyhow::anyhow!("pack upload deadline elapsed"))?
        };
        let r = match key_within().await {
            Ok(key) => match post(key.clone()).await {
                Ok((401, _, _)) => {
                    // the server forgot the key (a new database): a new one, once
                    if tokio::time::timeout_at(logical_deadline, self.forget(&key)).await.is_err() {
                        Err(anyhow::anyhow!("pack upload deadline elapsed"))
                    } else {
                        match key_within().await {
                            Ok(key) => post(key).await,
                            Err(e) => Err(e),
                        }
                    }
                }
                r => r,
            },
            Err(e) => Err(e),
        };
        let outcome = match &r {
            Ok((s, _, _)) if (200..300).contains(s) => relay_calls::Outcome::Answered,
            Ok(_) => relay_calls::Outcome::Refused,
            Err(e) => relay_calls::outcome_of(e),
        };
        relay_calls::record("pack", started.elapsed(), outcome);
        // a 403 means this key is temporarily refused (penalty tier 2/3 ban): rest globally; other transient/server
        // failures rest only pack uploads, leaving normal lookups alone
        match &r {
            Ok((200..=299, _, _)) => {
                self.pack_fails.store(0, Release);
                self.pack_rest_step.store(0, Release);
                self.pack_rest_until.store(0, Release);
                self.pack_probing.store(false, Release);
            }
            Ok((403, _, _)) => {
                self.pack_probing.store(false, Release);
                self.rest();
            }
            Ok((429, _, retry_after)) => {
                self.pack_probing.store(false, Release);
                let wait = retry_after.unwrap_or(60).clamp(1, 3600);
                self.pack_rest_until.fetch_max(now() + wait, std::sync::atomic::Ordering::AcqRel);
            }
            Ok((503, _, Some(retry_after))) => {
                self.pack_probing.store(false, Release);
                let wait = (*retry_after).clamp(1, 3600);
                self.pack_rest_until.fetch_max(now() + wait, std::sync::atomic::Ordering::AcqRel);
            }
            Ok((s, _, _)) if *s < 500 && !matches!(s, 401 | 408) => {
                self.pack_fails.store(0, Release);
                self.pack_probing.store(false, Release);
            }
            _ => {
                let probing = self.pack_probing.swap(false, std::sync::atomic::Ordering::AcqRel) || was_probing;
                if probing {
                    let step = self.pack_rest_step.fetch_add(1, std::sync::atomic::Ordering::AcqRel).min(3);
                    let secs = (REST_SECS << step).min(3600);
                    self.pack_rest_until.store(now() + secs, Release);
                    self.pack_fails.store(0, Release);
                } else if !self.pack_resting() && self.pack_fails.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1 >= FAILS {
                    self.pack_rest_until.store(now() + REST_SECS, Release);
                    self.pack_rest_step.store(1, Release);
                    self.pack_fails.store(0, Release);
                }
            }
        }
        r.map(|(status, again, _)| (status, again))
    }

    pub async fn post_feedback(&self, text_seal: radar_seal_sys::SealedPack, logs_seal: radar_seal_sys::SealedPack) -> FeedbackSend {
        self.post_feedback_bytes(text_seal.into_bytes(), logs_seal.into_bytes()).await
    }

    pub(crate) async fn post_feedback_bytes(&self, text_bytes: Vec<u8>, logs_bytes: Vec<u8>) -> FeedbackSend {
        #[derive(serde::Deserialize)]
        struct Reply {
            id: String,
        }
        #[derive(serde::Deserialize)]
        struct ErrReply {
            error: Option<String>,
        }
        let text_len = text_bytes.len();
        let mut body = Vec::with_capacity(text_len + logs_bytes.len());
        body.extend_from_slice(&text_bytes);
        body.extend_from_slice(&logs_bytes);

        let send_once = |key: String| {
            let body = body.clone();
            async move {
                let mut last = None;
                for base in &self.urls {
                    let req = self
                        .http
                        .post(format!("{base}/v1/feedback"))
                        .bearer_auth(&key)
                        .timeout(Duration::from_secs(20))
                        .header("content-type", "application/octet-stream")
                        .header("x-text-len", text_len.to_string())
                        .body(body.clone());
                    match req.send().await {
                        Ok(r) => {
                            let status = r.status().as_u16();
                            let bytes = body_capped(r).await?;
                            return Ok((status, bytes));
                        }
                        // the request may have reached the server: never sent twice (the addresses are one server's)
                        Err(e) if !e.is_connect() => return Err(e.into()),
                        Err(e) => last = Some(e),
                    }
                }
                Err(last.map_or_else(|| anyhow::anyhow!("no address for the cache"), Into::into))
            }
        };

        let r = match self.key().await {
            Ok(key) => match send_once(key.clone()).await {
                Ok((401, _)) => {
                    self.forget(&key).await;
                    match self.key().await {
                        Ok(key) => send_once(key).await,
                        Err(e) => Err(e),
                    }
                }
                r => r,
            },
            Err(e) => Err(e),
        };

        match r {
            Ok((201, bytes)) => {
                self.outcome(&Ok(()));
                match serde_json::from_slice::<Reply>(&bytes) {
                    Ok(rep) => FeedbackSend::Created(rep.id),
                    Err(_) => FeedbackSend::Server(201),
                }
            }
            Ok((200, bytes)) => {
                self.outcome(&Ok(()));
                match serde_json::from_slice::<Reply>(&bytes) {
                    Ok(rep) => FeedbackSend::Existing(rep.id),
                    Err(_) => FeedbackSend::Server(200),
                }
            }
            Ok((429, bytes)) => {
                // feedback 429 (quota/cap/rate-limit) is isolated from the shared stats breaker
                if serde_json::from_slice::<ErrReply>(&bytes).ok().and_then(|e| e.error).as_deref() == Some("quota") {
                    FeedbackSend::Quota
                } else {
                    FeedbackSend::Server(429)
                }
            }
            Ok((403, _)) => {
                self.rest();
                FeedbackSend::Server(403)
            }
            Ok((400 | 413, _)) => {
                self.outcome(&Ok(()));
                FeedbackSend::BadRequest
            }
            Ok((code, _)) => {
                let res: Result<()> = if code < 500 && code != 401 && code != 408 { Ok(()) } else { Err(anyhow::anyhow!("HTTP {code}")) };
                self.outcome(&res);
                FeedbackSend::Server(code)
            }
            Err(e) => {
                let msg = e.to_string();
                self.outcome(&Err::<(), _>(e));
                FeedbackSend::Network(msg)
            }
        }
    }

    /// A verification task is waiting.
    pub fn has_task(&self) -> bool {
        !self.tasks.lock().unwrap().is_empty()
    }

    async fn report(&self, task: u64, found: Found) -> Result<()> {
        let r = self.post_authed("/v1/report", serde_json::to_vec(&Report { task, found: found.clone() })?).await?;
        let r = match (&found, r.status()) {
            (Found::ClanFull(c), reqwest::StatusCode::UNPROCESSABLE_ENTITY) => {
                // an older relay does not know "clan-full" (axum Json -> 422): resend once as legacy "clan"
                let legacy = Found::Clan(c.clan_id.filter(|&id| valid_clan_id(id)).map(|id| id as u64));
                self.post_authed("/v1/report", serde_json::to_vec(&Report { task, found: legacy })?).await?
            }
            _ => r,
        };
        match r.status().as_u16() {
            204 => Ok(()),
            s => bail!("the cache answered HTTP {s}"),
        }
    }

    fn claim_checking(&self) -> Option<CheckingGuard<'_>> {
        if self.checking.swap(true, Relaxed) { None } else { Some(CheckingGuard(&self.checking)) }
    }

    /// Looks one queued account up on vortex, as asked, and says what it found. Call it only when idle.
    pub async fn work(&self) {
        self.work_with(|| crate::api::Http::new(crate::api::ApiConfig::vortex())).await;
    }

    async fn work_with(&self, make_vortex: impl FnOnce() -> Result<crate::api::Http>) {
        if self.resting() {
            return;
        }
        // a battle's batch still running: the task waits in the queue
        let Some(_done) = self.claim_checking() else { return };
        if self.resting() {
            return;
        }
        // the newest first: an old one is the likeliest to be stale
        let Some(t) = self.tasks.lock().unwrap().pop_back() else { return };
        let Some(region) = Region::parse(&t.region).filter(|r| r.code() == t.region) else { return };
        match make_vortex() {
            Ok(vortex) => self.check_claimed(&vortex, region, vec![t]).await,
            Err(e) => eprintln!("共享缓存：复查没做: {e:#}"),
        }
    }

    /// Looks the accounts of `tasks` up on vortex through `vortex` (a battle's own client, so its pacing too), one at a
    /// time, and says what each found. Only tasks of `region` are done, `MOST_TASKS` at most, each account once; the URL
    /// is vortex's fixed address and the numeric id. One batch at a time (another meanwhile is dropped), and it stops at
    /// the first lookup vortex does not answer.
    pub async fn check(&self, vortex: &crate::api::Http, region: Region, tasks: Vec<Task>) {
        let Some(_done) = self.claim_checking() else { return };
        self.check_claimed(vortex, region, tasks).await;
    }

    async fn check_claimed(&self, vortex: &crate::api::Http, region: Region, tasks: Vec<Task>) {
        let base = crate::api::vortex_base(region);
        let mut asked = Vec::new();
        for t in tasks.into_iter().filter(|t| t.region == region.code() && t.account > 0).take(MOST_TASKS.into()) {
            if self.resting() {
                return;
            }
            if asked.contains(&(t.what, t.account)) {
                continue;
            }
            asked.push((t.what, t.account));
            let url = match t.what {
                What::Stats => format!("{base}{}/", t.account),
                What::Clan => format!("{base}{}/clans/", t.account),
            };
            let found = found_of(&t, vortex.wg_json(&url).await);
            let stop = found == Found::Failed;
            let r = self.report(t.id, found).await;
            self.outcome(&r);
            if let Err(e) = &r {
                eprintln!("共享缓存：复查结果没送到: {e:#}");
            }
            if stop || r.is_err() {
                return;
            }
        }
    }
}

struct CheckingGuard<'a>(&'a std::sync::atomic::AtomicBool);
impl Drop for CheckingGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Relaxed);
    }
}

// clan ids share the server's account range: relay-proto decides, client and server never drift apart
pub(crate) const MAX_CLAN_ID: i64 = relay_proto::check::MAX_ACCOUNT_ID as i64;

pub(crate) fn valid_clan_id(id: i64) -> bool {
    (1..=MAX_CLAN_ID).contains(&id)
}

/// Vortex `/{id}/clans/`: `null` clan_id (clanless) or one in range, else `None`; the same parse the server uses.
pub(crate) fn parse_checked_vortex_clan(v: &serde_json::Value) -> Option<PlayerClan> {
    relay_proto::vortex::parse_vortex_clan_checked(v)
}

fn client_clan_sound(c: &PlayerClan) -> bool {
    relay_proto::check::clan_sound(c)
}

/// What a task's vortex answer says.
fn found_of(t: &Task, answer: Result<serde_json::Value>) -> Found {
    match (t.what, answer) {
        (What::Stats, Ok(v)) => Account::from_vortex(&v["data"][t.account.to_string()]).map_or(Found::Failed, Found::Stats),
        (What::Clan, Ok(v)) => parse_checked_vortex_clan(&v).map_or(Found::Failed, Found::ClanFull),
        // shortcut: the 404 is read from `api::Http`'s message, which keeps no status; give it one if that text changes
        (_, Err(e)) if e.to_string().ends_with("HTTP 404") => Found::Gone,
        _ => Found::Failed,
    }
}

/// A cached record as the row it stands for, the way `RawPlayer::read_account` reads vortex.
pub fn row(name: &str, id: u64, s: &Stats, opts: Options) -> RawPlayer {
    let a = &s.account;
    let status = if a.hidden { Status::Hidden } else { Status::Ready };
    let deep = (opts.mode == Mode::Full).then(|| a.deep.clone()).flatten();
    let ships = if a.hidden { Ships::new() } else { s.ships.clone() };
    RawPlayer { account_id: Some(id.to_string()), status, overall: a.pvp, solo: a.solo, ships, karma: a.karma.filter(|_| opts.karma && !a.hidden), base_xp: a.base_xp.filter(|_| !a.hidden), deep, ..RawPlayer::new(name) }
}

fn hit_row(p: &RawPlayer, hit: &Hit<Stats>, opts: Options, source: &'static str) -> RawPlayer {
    let mut r = row(&p.name, hit.id, &hit.data, opts);
    r.evidence = crate::fetch::Evidence::cached(source, crate::feedback::unix_now(), Some(hit.age));
    r.evidence.ship_id = p.evidence.ship_id;
    r
}

/// Days a week or month from the cache may span (partial spans `>= 2` days keep their actual `days` count).
const WEEK_DAYS: std::ops::RangeInclusive<u64> = 2..=10;
const MONTH_DAYS: std::ops::RangeInclusive<u64> = 2..=35;

fn mode_from_combat(c: &Combat) -> crate::fetch::RecentMode {
    let b = c.battles as f64;
    crate::fetch::RecentMode {
        battles: c.battles,
        win_rate: if c.battles > 0 { 100.0 * c.wins as f64 / b } else { 0.0 },
        avg_damage: (c.battles > 0).then(|| c.damage as f64 / b),
        avg_xp: None,
    }
}

fn window(
    src: &relay_proto::Recent,
    span: std::ops::RangeInclusive<u64>,
    expected: Option<&crate::expected::ExpectedMap>,
) -> Option<crate::fetch::RecentWindow> {
    let days = src.to.saturating_sub(src.from).saturating_add(43_200) / 86_400;
    if !span.contains(&days)
        || !plausible_combat(&src.pvp)
        || (src.pvp.battles == 0 && !src.ships.is_empty())
        || !src.ships.values().all(|c| c.battles > 0 && plausible_combat(c))
    {
        return None;
    }
    let deep = src.deep.as_ref().filter(|d| d.has_pvp);
    let rate_mode = |battles: u64, wins: u64, dmg: Option<u64>, xp: Option<u64>| {
        (battles > 0 && wins <= battles).then(|| {
            let b = battles as f64;
            crate::fetch::RecentMode {
                battles,
                win_rate: 100.0 * wins as f64 / b,
                avg_damage: dmg.map(|x| x as f64 / b),
                avg_xp: xp.map(|x| x as f64 / b),
            }
        })
    };
    Some(crate::fetch::RecentWindow {
        days: days as u32,
        pvp: mode_from_combat(&src.pvp),
        pr: expected.and_then(|e| crate::rating::overall_ratios(&src.ships, e)).map(crate::rating::pr),
        solo: (src.solo.battles > 0 && plausible_combat(&src.solo)).then(|| mode_from_combat(&src.solo)),
        rank: deep.and_then(|d| rate_mode(d.rank_battles, d.rank_wins, d.rank_damage, (d.rank_xp > 0).then_some(d.rank_xp))),
        club: deep.and_then(|d| rate_mode(d.club_battles, d.club_wins, None, None)),
        div2: deep.and_then(|d| rate_mode(d.div2_battles, d.div2_wins, None, None)),
        div3: deep.and_then(|d| rate_mode(d.div3_battles, d.div3_wins, None, None)),
    })
}

/// The cache's last week and month as the recent stats (`Some(None)`: no battles in either); none when neither span
/// is valid, and Yuyuko is asked instead. PR without padding, where the expected table is at hand.
pub fn week(r: &Recents, expected: Option<&crate::expected::ExpectedMap>) -> Option<Option<crate::fetch::Recent>> {
    let week_win = r.week.as_ref().and_then(|w| window(w, WEEK_DAYS, expected));
    let same_span = week_win.is_some() && matches!((&r.week, &r.month), (Some(w), Some(m)) if (w.from, w.to) == (m.from, m.to));
    let month_win = if same_span { None } else { r.month.as_ref().and_then(|m| window(m, MONTH_DAYS, expected)) };
    if week_win.is_none() && month_win.is_none() {
        return None;
    }
    let has_activity = |w: &crate::fetch::RecentWindow| w.pvp.battles > 0 || w.rank.is_some() || w.club.is_some();
    if !week_win.as_ref().is_some_and(has_activity) && !month_win.as_ref().is_some_and(has_activity) {
        return Some(None);
    }
    let ships = r
        .week
        .as_ref()
        .filter(|_| week_win.is_some())
        .map(|w| {
            w.ships
                .iter()
                .map(|(id, c)| {
                    let b = c.battles as f64;
                    let pr = expected.and_then(|e| {
                        let one = std::collections::HashMap::from([(id.clone(), *c)]);
                        crate::rating::overall_ratios(&one, e).map(crate::rating::pr)
                    });
                    (
                        id.clone(),
                        crate::fetch::RecentShip {
                            battles: c.battles,
                            win_rate: 100.0 * c.wins as f64 / b,
                            avg_damage: c.damage as f64 / b,
                            pr,
                        },
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    let (days, battles, win_rate, avg_damage, pr, solo, rank) = match &week_win {
        Some(w) => (
            w.days,
            w.pvp.battles,
            w.pvp.win_rate,
            w.pvp.avg_damage.unwrap_or(0.0),
            w.pr,
            w.solo.clone(),
            w.rank.clone(),
        ),
        None => (0, 0, 0.0, 0.0, None, None, None),
    };
    Some(Some(crate::fetch::Recent {
        days,
        battles,
        win_rate,
        avg_damage,
        pr,
        solo,
        rank,
        week: week_win,
        month: month_win,
        ships,
    }))
}

/// What the cache gave one roster, by roster index.
#[derive(Default)]
pub struct Round {
    /// Up to date and checked: taken as fetched, with the cache's age (seconds) kept locally.
    pub fresh: Vec<(usize, RawPlayer, u64)>,
    /// Older or not checked yet: shown where nothing local is, then fetched again like a row from the local cache.
    pub shown: Vec<(usize, RawPlayer)>,
}

/// The roster's account ids the cache is asked for, by roster index.
pub fn ids(players: &[RawPlayer]) -> Vec<(usize, u64)> {
    players
        .iter()
        .enumerate()
        .filter(|(_, p)| p.status != Status::Bot)
        .filter_map(|(i, p)| Some((i, p.account_id.as_ref()?.trim().parse::<u64>().ok().filter(|&id| id > 0)?)))
        .collect()
}

// Mirrors private `MOST_DAMAGE` / `MOST_FRAGS` in `crates/relay-proto/src/check.rs`
const MOST_DAMAGE: u64 = 700_000;
const MOST_FRAGS: u64 = 12;

fn plausible_combat(c: &Combat) -> bool {
    c.wins <= c.battles
        && c.survived <= c.battles
        && c.damage <= c.battles.saturating_mul(MOST_DAMAGE)
        && c.frags <= c.battles.saturating_mul(MOST_FRAGS)
}

/// Structural plausibility for server-trusted (`trusted: true`) stats: rejects impossible values without requiring
/// per-ship totals to sum exactly to the account (real vortex accounts can cap account damage at 4,000,000,001,
/// omit removed ships, or differ on frags). Untrusted hits still go through `relay_proto::check::sound`.
pub fn plausible_stats(stats: &Stats) -> bool {
    let a = &stats.account;
    if a.hidden {
        let deep_ok = a.deep.as_ref().is_none_or(|d| {
            !d.has_pvp && *d == DeepStats { created_at: d.created_at, ..Default::default() }
        });
        return stats.ships.is_empty()
            && a.pvp == Combat::default()
            && a.solo == Combat::default()
            && a.base_xp.is_none()
            && deep_ok;
    }
    let no_overflow = stats.ships.values().try_fold(Combat::default(), |s, c| {
        Some(Combat {
            battles: s.battles.checked_add(c.battles)?,
            wins: s.wins.checked_add(c.wins)?,
            damage: s.damage.checked_add(c.damage)?,
            frags: s.frags.checked_add(c.frags)?,
            survived: s.survived.checked_add(c.survived)?,
        })
    }).is_some();
    let deep_ok = a.deep.as_ref().is_none_or(|d| {
        d.has_pvp
            && d.pvp_battles == a.pvp.battles
            && d.div2_wins <= d.div2_battles
            && d.div3_wins <= d.div3_battles
            && d.rank_wins <= d.rank_battles
            && d.rank_damage.is_none_or(|dmg| dmg <= d.rank_battles.saturating_mul(MOST_DAMAGE))
            && d.club_wins <= d.club_battles
    });
    let valid_ship_key = |k: &str| {
        !k.is_empty()
            && k.len() <= 20
            && !k.starts_with('0')
            && k.bytes().all(|b| b.is_ascii_digit())
            && k.parse::<u64>().is_ok()
    };
    no_overflow
        && plausible_combat(&a.pvp)
        && plausible_combat(&a.solo)
        && a.solo.battles <= a.pvp.battles
        && (a.pvp.battles == 0 || !stats.ships.is_empty())
        && stats.ships.iter().all(|(k, c)| valid_ship_key(k) && c.battles > 0 && plausible_combat(c))
        && deep_ok
}

fn accept_hit(hit: &Hit<Stats>) -> bool {
    if hit.trusted { plausible_stats(&hit.data) || relay_proto::check::sound(&hit.data) } else { relay_proto::check::sound(&hit.data) }
}

/// Checks that an untrusted `ClanInfo` ladder entry has a positive clan id and a bounded, control-char-free tag.
pub fn ladder_sound(c: &ClanInfo) -> bool {
    valid_clan_id(c.clan_id)
        && c.tag
            .as_deref()
            .is_none_or(|v| v.len() <= relay_proto::check::MOST_CLAN_TAG && !v.chars().any(char::is_control))
}

/// Sorts `answer`'s records onto the roster. A fresh row in the full mode carries the clan membership when that is
/// fresh too; without it the minute-5 lookup asks vortex as before.
pub fn round(answer: &Answer, players: &[RawPlayer], opts: Options) -> Round {
    let at: std::collections::HashMap<u64, usize> = ids(players).into_iter().map(|(i, id)| (id, i)).collect();
    let mut clans: std::collections::HashMap<u64, &PlayerClan> = std::collections::HashMap::new();
    for h in answer.clans_of.iter().filter(|h| h.fresh(CLAN_FRESH) && client_clan_sound(&h.data)) {
        clans.entry(h.id).or_insert(&h.data);
    }
    let mut out = Round::default();
    let mut seen = std::collections::HashSet::new();
    for h in answer.accounts.iter().filter(|h| h.fresh(STATS_FRESH) && accept_hit(h)) {
        let Some(&i) = at.get(&h.id) else { continue };
        if !seen.insert(h.id) {
            continue;
        }
        let mut r = hit_row(&players[i], h, opts, "relay");
        if opts.mode == Mode::Full {
            r.clan = clans.get(&h.id).map(|c| (*c).clone());
        }
        out.fresh.push((i, r, h.age));
    }
    let shown = answer.region.map_or(SHOWN, shown_for);
    for h in answer.accounts.iter().filter(|h| !h.fresh(STATS_FRESH) && h.age <= shown && accept_hit(h)) {
        let Some(&i) = at.get(&h.id) else { continue };
        if !seen.insert(h.id) {
            continue;
        }
        out.shown.push((i, hit_row(&players[i], h, opts, "relay_shown")));
    }
    out
}

/// Matches the relay server's `valid_search_name` allowlist (1..=64 ASCII `[A-Za-z0-9_.-]`, not `.` or `..`).
fn searchable(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name != "."
        && name != ".."
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

/// Failed, unfound or still missing players from a battle to send in one `POST /v1/urgent` request.
/// On the China server, name search is unsupported, so players without a positive account id are omitted.
pub fn urgent_players(region: Region, players: &[RawPlayer]) -> Vec<(usize, UrgentPlayer)> {
    players
        .iter()
        .enumerate()
        .filter_map(|(i, p)| {
            let trimmed = p.name.trim();
            if !matches!(p.status, Status::Unavailable | Status::NotFound) || crate::arena::is_bot_name(trimmed) {
                return None;
            }
            let id = match p.account_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(s) => Some(s.parse::<u64>().ok().filter(|id| *id > 0)?),
                None => None,
            };
            if region.is_wg()
                && id.is_some_and(|i| match i64::try_from(i).ok().and_then(Region::from_account) {
                    None => true,
                    Some(Region::Ru) => i >= 1_000_000,
                    Some(r) => r != region,
                })
            {
                return None;
            }
            // the raw name, not the trimmed one: a padded name was never looked up locally either (`vortex_search_url`)
            if id.is_none() && (region == Region::Cn || crate::arena::is_streamer_alias(&p.name) || !searchable(&p.name)) {
                return None;
            }
            let name = id.is_none().then(|| trimmed.to_string());
            // a row still being looked up is late, not failed
            let reason = if p.waits("stats") { "timeout".into() } else { p.failure_reason() };
            Some((i, UrgentPlayer { id, name, reason }))
        })
        .take(MOST_IDS)
        .collect()
}

/// Selects non-bot roster rows that still need stats (`need_stats[i] == true`) for proactive server assist (Lesta),
/// tagged with reason `"ru_assist"`.
pub fn urgent_assist_players(region: Region, players: &[RawPlayer], need_stats: &[bool]) -> Vec<(usize, UrgentPlayer)> {
    players
        .iter()
        .enumerate()
        .filter_map(|(i, p)| {
            if !need_stats.get(i).copied().unwrap_or(false) {
                return None;
            }
            let trimmed = p.name.trim();
            if crate::arena::is_bot_name(trimmed) {
                return None;
            }
            let id = match p.account_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(s) => Some(s.parse::<u64>().ok().filter(|id| *id > 0)?),
                None => None,
            };
            if id.is_none() && (region == Region::Cn || !searchable(&p.name)) {
                return None;
            }
            let name = id.is_none().then(|| trimmed.to_string());
            Some((i, UrgentPlayer { id, name, reason: "ru_assist".into() }))
        })
        .take(MOST_IDS)
        .collect()
}

/// Applies the records answered by `POST /v1/urgent` to still-missing rows (failed, or still being looked up), returning
/// `(roster_index, age)`.
pub fn apply_urgent(answer: &UrgentAnswer, asked: &[(usize, UrgentPlayer)], players: &mut [RawPlayer], opts: Options) -> Vec<(usize, u64)> {
    if answer.unsupported {
        return Vec::new();
    }
    // like `round`: a real account, trusted, plausible, and fresh enough to count as fetched; first valid hit per id wins
    let mut by_id: std::collections::HashMap<u64, &Hit<Stats>> = std::collections::HashMap::new();
    for h in answer.accounts.iter().filter(|h| h.fresh(STATS_FRESH) && accept_hit(h)) {
        by_id.entry(h.id).or_insert(h);
    }
    let mut filled = Vec::new();
    for (idx, up) in asked {
        let Some(p) = players.get_mut(*idx) else { continue };
        if !matches!(p.status, Status::Unavailable | Status::NotFound) && !p.waits("stats") {
            continue;
        }
        let local_id = p.account_id.as_deref().and_then(|s| s.trim().parse::<u64>().ok()).filter(|&id| id > 0);
        let id = match (local_id, up.id) {
            (Some(local), Some(asked_id)) if local != asked_id => continue,
            (Some(local), _) => Some(local),
            (None, Some(asked_id)) => Some(asked_id),
            (None, None) => up.name.as_ref().and_then(|n| answer.names.get(&n.trim().to_lowercase()).copied()),
        };
        let Some(hit) = id.filter(|&id| id > 0).and_then(|id| by_id.get(&id)) else { continue };
        let fresh = hit_row(p, hit, opts, "relay_urgent");
        p.apply(crate::fetch::Update::Stats(fresh));
        filled.push((*idx, hit.age));
    }
    filled
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    static LATEST_TEST: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    #[test]
    fn a_cached_week_stands_for_seven_days_only_when_it_spans_about_a_week() {
        let d = 86_400;
        let played = |from: u64, to: u64, battles: u64| Recents {
            id: 1,
            week: Some(relay_proto::Recent { from, to, pvp: Combat { battles, wins: battles * 3 / 5, damage: battles * 60_000, ..Default::default() }, ..Default::default() }),
            month: None,
        };
        let w = week(&played(0, 7 * d, 40), None).unwrap().unwrap();
        assert_eq!((w.days, w.battles, w.win_rate, w.avg_damage, w.pr), (7, 40, 60.0, 60_000.0, None));
        // nothing played in it: said so, Yuyuko not asked
        assert!(matches!(week(&played(0, 8 * d, 0), None), Some(None)));
        // partial span >= 2 days is kept with its actual days count; < 2 days or > 10 days is rejected
        let p2 = week(&played(0, 2 * d, 40), None).unwrap().unwrap();
        assert_eq!((p2.days, p2.battles), (2, 40));
        assert!(week(&played(0, d, 40), None).is_none() && week(&played(0, 21 * d, 40), None).is_none());
        assert!(week(&Recents { id: 1, week: None, month: None }, None).is_none());
    }

    #[test]
    fn recent_retains_month_deep_and_per_ship_pr() {
        let d = 86_400;
        let expected: crate::expected::ExpectedMap = [
            ("1".to_string(), crate::expected::Expected { damage: 50_000.0, frags: 1.0, win_rate: 50.0 }),
        ]
        .into();
        let rec = Recents {
            id: 1,
            week: Some(relay_proto::Recent {
                from: 0,
                to: 4 * d,
                pvp: Combat { battles: 10, wins: 6, damage: 600_000, frags: 12, survived: 5 },
                solo: Combat { battles: 6, wins: 4, damage: 360_000, frags: 7, survived: 3 },
                deep: Some(DeepStats {
                    has_pvp: true,
                    rank_battles: 8,
                    rank_wins: 5,
                    rank_xp: 12_000,
                    rank_damage: Some(480_000),
                    club_battles: 4,
                    club_wins: 3,
                    div2_battles: 4,
                    div2_wins: 2,
                    ..Default::default()
                }),
                ships: [("1".to_string(), Combat { battles: 10, wins: 6, damage: 600_000, frags: 12, survived: 5 })].into(),
                ..Default::default()
            }),
            month: Some(relay_proto::Recent {
                from: 0,
                to: 19 * d,
                pvp: Combat { battles: 50, wins: 28, damage: 2_800_000, frags: 55, survived: 20 },
                solo: Combat { battles: 30, wins: 16, damage: 1_650_000, frags: 30, survived: 12 },
                deep: Some(DeepStats {
                    has_pvp: true,
                    rank_battles: 20,
                    rank_wins: 12,
                    rank_xp: 28_000,
                    rank_damage: Some(1_100_000),
                    club_battles: 10,
                    club_wins: 7,
                    ..Default::default()
                }),
                ..Default::default()
            }),
        };
        let got = week(&rec, Some(&expected)).unwrap().unwrap();
        assert_eq!(got.days, 4);
        assert_eq!(got.week.as_ref().unwrap().days, 4);
        assert_eq!(got.month.as_ref().unwrap().days, 19);
        assert_eq!(got.solo.as_ref().unwrap().battles, 6);
        assert_eq!(got.rank.as_ref().unwrap().avg_damage, Some(60_000.0));
        assert_eq!(got.rank.as_ref().unwrap().avg_xp, Some(1500.0));
        assert_eq!(got.month.as_ref().unwrap().club.as_ref().map(|c| (c.battles, c.win_rate)), Some((10, 70.0)));
        assert!(got.ships.get("1").and_then(|s| s.pr).is_some());

        // Same (from, to) span deduplicates month; month-only does not synthesize fake week
        let same = Recents {
            id: 2,
            week: rec.week.clone(),
            month: rec.week.clone(),
        };
        let s_got = week(&same, Some(&expected)).unwrap().unwrap();
        assert!(s_got.week.is_some() && s_got.month.is_none());

        let month_only = Recents {
            id: 3,
            week: None,
            month: rec.month.clone(),
        };
        let m_got = week(&month_only, Some(&expected)).unwrap().unwrap();
        assert!(m_got.week.is_none() && m_got.month.is_some() && m_got.battles == 0 && m_got.days == 0);

        // M2: When week is rejected (>10 days), same (from, to) in month must NOT be dropped
        let mut long_span = rec.month.clone().unwrap();
        long_span.to = 21 * d;
        let long_both = Recents { id: 4, week: Some(long_span.clone()), month: Some(long_span) };
        let l_got = week(&long_both, Some(&expected)).unwrap().unwrap();
        assert!(l_got.week.is_none() && l_got.month.as_ref().is_some_and(|m| m.days == 21));
    }

    #[test]
    fn week_saturates_huge_span_without_overflow() {
        let huge = |from: u64, to: u64| Recents {
            id: 1,
            week: Some(relay_proto::Recent {
                from,
                to,
                pvp: Combat { battles: 40, wins: 24, damage: 2_400_000, ..Default::default() },
                ..Default::default()
            }),
            month: None,
        };
        assert!(week(&huge(0, u64::MAX), None).is_none());
        assert!(week(&huge(0, u64::MAX - 43_199), None).is_none());
        assert!(week(&huge(u64::MAX, 0), None).is_none());
    }

    #[test]
    fn r5_c7_week_rejects_implausible_pvp_and_ship_stats() {
        let d = 86_400;
        let expected: crate::expected::ExpectedMap = [
            ("1".to_string(), crate::expected::Expected { damage: 50_000.0, frags: 1.0, win_rate: 50.0 }),
            ("2".to_string(), crate::expected::Expected { damage: 50_000.0, frags: 1.0, win_rate: 50.0 }),
        ]
        .into();
        let mk = |pvp: Combat, ships: Ships| Recents {
            id: 1,
            week: Some(relay_proto::Recent { from: 0, to: 7 * d, pvp, ships, ..Default::default() }),
            month: None,
        };
        let valid_ship = Combat { battles: 1, wins: 1, damage: 60_000, frags: 1, survived: 1 };

        // Implausible w.pvp values
        assert!(week(&mk(Combat { battles: 1, wins: 1000, damage: u64::MAX, frags: 0, survived: 0 }, Ships::new()), Some(&expected)).is_none());
        assert!(week(&mk(Combat { battles: 1, wins: 1, damage: 100_000, frags: 13, survived: 1 }, Ships::new()), Some(&expected)).is_none());
        assert!(week(&mk(Combat { battles: 1, wins: 1, damage: 100_000, frags: 1, survived: 2 }, Ships::new()), Some(&expected)).is_none());

        // 0-battle ship carrying u64::MAX damage alongside a 1-battle ship
        let zero_ship: Ships = [("1".to_string(), valid_ship), ("2".to_string(), Combat { battles: 0, damage: u64::MAX, ..Default::default() })].into();
        assert!(week(&mk(valid_ship, zero_ship), Some(&expected)).is_none());

        // Ship with wins > battles
        let bad_ship: Ships = [("1".to_string(), Combat { battles: 1, wins: 2, damage: 60_000, frags: 1, survived: 1 })].into();
        assert!(week(&mk(valid_ship, bad_ship), Some(&expected)).is_none());

        // Zero pvp battles with non-empty ships
        let orphan_ship: Ships = [("1".to_string(), valid_ship)].into();
        assert!(week(&mk(Combat::default(), orphan_ship.clone()), Some(&expected)).is_none());

        // Valid pvp and ship stats pass and compute PR
        let ok = week(&mk(valid_ship, orphan_ship), Some(&expected)).unwrap().unwrap();
        assert!(ok.pr.is_some());
    }

    #[test]
    fn a_record_reads_like_vortex() {
        let v = serde_json::json!({"statistics": {"basic": {"karma": 12}, "pvp": {"battles_count": 45, "wins": 23, "damage_dealt": 1432228, "frags": 13, "survived": 17, "original_exp": 45900}, "pvp_solo": {"battles_count": 40, "wins": 20}}});
        let ships = relay_proto::vortex::parse_vortex_ships(&serde_json::json!({"statistics": {"1": {"pvp": {"battles_count": 45, "wins": 23}}}})).unwrap();
        let opts = Options { karma: true, yuyuko: false, mode: Mode::Full };
        let mut direct = RawPlayer::new("Abc");
        direct.read_account(&v, opts);
        direct.ships = ships.clone();
        let cached = row("Abc", 7, &Stats { account: Account::from_vortex(&v).unwrap(), ships }, opts);
        assert_eq!((cached.status, cached.overall, cached.solo, cached.karma, cached.base_xp, &cached.deep, &cached.ships), (direct.status, direct.overall, direct.solo, direct.karma, direct.base_xp, &direct.deep, &direct.ships));
        let hidden = serde_json::json!({"hidden_profile": true});
        direct.read_account(&hidden, opts);
        let cached = row("Abc", 7, &Stats { account: Account::from_vortex(&hidden).unwrap(), ships: Default::default() }, opts);
        assert_eq!((cached.status, &cached.deep), (Status::Hidden, &direct.deep));
    }

    /// Against a running server (RELAY_E2E_URL, its CA in RELAY_E2E_CA): two installs register, the first is told to
    /// fetch, uploads, and the second is shown the record unchecked; both send a beat. No vortex request is made.
    #[test]
    #[ignore = "needs a running radar-relay"]
    fn two_installs_share_a_record() {
        let (Ok(url), Ok(ca)) = (std::env::var("RELAY_E2E_URL"), std::env::var("RELAY_E2E_CA")) else {
            return eprintln!("skipped: no RELAY_E2E_URL / RELAY_E2E_CA");
        };
        let ca = std::fs::read_to_string(ca).unwrap();
        let install = |n: u32| {
            let dir = std::env::temp_dir().join(format!("relay-e2e-{}-{n}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(PLACE_FILE), serde_json::to_vec(&Place { urls: vec![url.clone()], ca: ca.clone(), issued: 1, public: false }).unwrap()).unwrap();
            Relay::new(&dir).unwrap()
        };
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let (a, b) = (install(1), install(2));
            let id = 900_000_000 + u64::from(std::process::id());
            let first = a.lookup(Region::Asia, vec![id], vec![], vec![], 0).await.expect("the first lookup");
            assert!(first.accounts.is_empty());
            let ticket = first.ticket.expect("a ticket for the miss");
            let ships: Ships = [("1".to_string(), Combat { battles: 10, wins: 6, damage: 500_000, frags: 7, survived: 4 })].into();
            let stats = Stats { account: Account { pvp: Combat { battles: 10, wins: 6, damage: 500_000, frags: 7, survived: 4 }, karma: Some(3), ..Default::default() }, ships };
            assert!(check::sound(&stats));
            a.upload(&ticket, vec![(id, stats.clone())], vec![], vec![]).await;
            let second = b.lookup(Region::Asia, vec![id], vec![], vec![], 0).await.expect("the second lookup");
            let hit = second.accounts.first().expect("the uploaded record");
            assert_eq!((hit.id, hit.trusted, hit.data.account.pvp.battles), (id, false, 10));
            assert!(second.ticket.is_some(), "an unchecked record is fetched again");
            let shown = round(&second, &[RawPlayer { account_id: Some(id.to_string()), ..RawPlayer::new("x") }], Options::default());
            assert_eq!((shown.fresh.len(), shown.shown.len()), (0, 1));
            // the online count: one install names its server, the other does not
            assert!(a.beat(Some(Region::Asia), "0.1.12").await && b.beat(None, "0.1.12").await);
        });
    }

    #[test]
    fn the_built_in_place_has_the_ca() {
        let p = place(Path::new("no such dir"));
        assert!(p.urls[0].starts_with("https://") && p.ca.contains("BEGIN CERTIFICATE"));
        assert!(Relay::new(Path::new("no such dir")).is_ok());
    }

    #[test]
    fn urgent_players_collects_only_unavailable_and_not_found_and_apply_fills_them() {
        let mut ready = RawPlayer::new("ReadyOne");
        ready.status = Status::Ready;
        ready.account_id = Some("10".into());

        let mut hidden = RawPlayer::new("HiddenOne");
        hidden.status = Status::Hidden;
        hidden.account_id = Some("11".into());

        let bot = RawPlayer::new(":Bot:");

        let mut unavail = RawPlayer::new("TimedOut");
        unavail.account_id = Some("12".into());
        unavail.error = Some("战绩服务连接失败：Vortex 超时".into());

        let mut not_found = RawPlayer::new("MissingOne");
        not_found.status = Status::NotFound;

        let mut players = vec![ready, hidden, bot, unavail, not_found];
        let asked = urgent_players(Region::Asia, &players);
        assert_eq!(asked.len(), 2);
        assert_eq!((asked[0].0, asked[0].1.id, asked[0].1.name.as_deref(), asked[0].1.reason.as_str()), (3, Some(12), None, "timeout"));
        assert_eq!((asked[1].0, asked[1].1.id, asked[1].1.name.as_deref(), asked[1].1.reason.as_str()), (4, None, Some("MissingOne"), "not_found"));

        let c12 = Combat { battles: 20, wins: 11, damage: 1_000_000, frags: 15, survived: 8 };
        let s12 = Stats { account: Account { pvp: c12, ..Default::default() }, ships: Ships::from([("1".into(), c12)]) };
        let s13 = Stats { account: Account { hidden: true, ..Default::default() }, ships: Ships::new() };
        let ans = UrgentAnswer {
            unsupported: false,
            accounts: vec![
                Hit { id: 12, age: 30, trusted: true, data: s12 },
                Hit { id: 13, age: 0, trusted: true, data: s13 },
            ],
            names: std::collections::HashMap::from([("missingone".into(), 13)]),
        };
        let filled = apply_urgent(&ans, &asked, &mut players, Options::default());
        assert_eq!(filled, vec![(3, 30), (4, 0)]);
        assert_eq!((players[3].status, players[3].overall.battles, players[3].error.as_deref()), (Status::Ready, 20, None));
        assert_eq!((players[4].status, players[4].account_id.as_deref()), (Status::Hidden, Some("13")));
        let catalog = crate::ships::Catalog::load(None);
        let report = players[3].research("1", &catalog);
        assert_eq!(report["source"], "relay_urgent");
        assert_eq!(report["cache_age"], 30);
        assert!(players[4].research("1", &catalog)["pvp"].is_null());
    }

    #[test]
    fn an_urgent_answer_with_account_0_or_a_record_too_old_to_show_fills_nothing() {
        let mut players = vec![RawPlayer::new("ByName"), RawPlayer::new("Old")];
        players.iter_mut().for_each(|p| p.status = Status::NotFound);
        players[1].account_id = Some("14".into());
        let asked = urgent_players(Region::Asia, &players);
        assert_eq!(asked.len(), 2);
        let c = Combat { battles: 20, ..Default::default() };
        let s = || Stats { account: Account { pvp: c, ..Default::default() }, ships: Ships::from([("1".into(), c)]) };
        let ans = UrgentAnswer {
            unsupported: false,
            accounts: vec![Hit { id: 0, age: 0, trusted: true, data: s() }, Hit { id: 14, age: STATS_FRESH + 1, trusted: true, data: s() }],
            names: std::collections::HashMap::from([("byname".into(), 0)]),
        };
        assert!(apply_urgent(&ans, &asked, &mut players, Options::default()).is_empty());
        assert!(players.iter().all(|p| p.status == Status::NotFound && p.account_id.as_deref() != Some("0")));
    }

    #[test]
    fn the_rest_and_urgent_windows_run_on_a_clock_the_wall_clock_cannot_move() {
        // wall-clock seconds are past 1.7e9; the monotonic clock counts from this process's first use
        assert!(now() < 1_000_000_000);
    }

    #[test]
    fn urgent_players_skips_bots_empty_names_and_non_positive_ids() {
        let mut human = RawPlayer::new("FailedHuman");
        human.account_id = Some("42".into());
        human.error = Some("战绩服务连接失败：Vortex 超时".into());

        let mut ids_sniper = RawPlayer::new("IDS_SNIPER");
        ids_sniper.account_id = Some("77".into());
        ids_sniper.error = Some("战绩服务连接失败：Vortex 超时".into());

        let mut good_name = RawPlayer::new("Good_Name-1.x");
        good_name.account_id = Some("   ".into());
        good_name.status = Status::NotFound;

        let mut op_bot = RawPlayer::new("IDS_OP_CONVOY_FLAGSHIP");
        op_bot.status = Status::Bot;

        let mut event_bot = RawPlayer::new("IDS_BER_TR_1");
        event_bot.status = Status::Bot;

        let mut colon_bot = RawPlayer::new(":Bot:");
        colon_bot.status = Status::Unavailable;

        let mut padded_bot = RawPlayer::new(" :Bot:");
        padded_bot.status = Status::Unavailable;

        let bad_id = |name: &str, id: &str| {
            let mut p = RawPlayer::new(name);
            p.account_id = Some(id.into());
            p.status = Status::Unavailable;
            p
        };
        let bad_name = |name: &str| {
            let mut p = RawPlayer::new(name);
            p.status = Status::NotFound;
            p
        };
        let long_name = "a".repeat(65);

        let mut ids_sniper_name_only = RawPlayer::new("IDS_SNIPER");
        ids_sniper_name_only.status = Status::NotFound;

        let players = vec![
            human,
            op_bot,
            event_bot,
            colon_bot,
            padded_bot,
            bad_name("   "),
            bad_name("\u{200B}"),
            bad_name("Bot 1"),
            bad_name("foo:bar"),
            bad_name("IDS_EVENT/1"),
            bad_name("."),
            bad_name(".."),
            bad_name(&long_name),
            bad_id("ZeroId", " 0 "),
            bad_id("NegId", " -1 "),
            bad_id("I64Min", "-9223372036854775809"),
            bad_id("BadId", "abc"),
            ids_sniper,
            good_name,
            ids_sniper_name_only,
            bad_name("\tPlayer1"),
            bad_name("Player1\n"),
            bad_name(" Player1 "),
            bad_name(&format!("{}Player1", " ".repeat(125))),
        ];
        let asked = urgent_players(Region::Asia, &players);
        assert_eq!(asked.len(), 4);
        assert_eq!((asked[0].0, asked[0].1.id, asked[0].1.name.as_deref()), (0, Some(42), None));
        assert_eq!((asked[1].0, asked[1].1.id, asked[1].1.name.as_deref()), (17, Some(77), None));
        assert_eq!((asked[2].0, asked[2].1.id, asked[2].1.name.as_deref()), (18, None, Some("Good_Name-1.x")));
        assert_eq!((asked[3].0, asked[3].1.id, asked[3].1.name.as_deref()), (19, None, Some("IDS_SNIPER")));
    }

    #[test]
    fn urgent_players_excludes_unresolved_streamer_aliases_while_allowing_id_rows() {
        let mut alias_no_id = RawPlayer::new("Player_001");
        alias_no_id.status = Status::Unavailable;

        let mut alias_with_id = RawPlayer::new("Player_002");
        alias_with_id.account_id = Some("2000000002".into());
        alias_with_id.status = Status::Unavailable;

        let mut two_digit = RawPlayer::new("Player_01");
        two_digit.status = Status::Unavailable;

        let asked = urgent_players(Region::Asia, &[alias_no_id, alias_with_id, two_digit]);
        assert_eq!(asked.len(), 2);
        assert_eq!((asked[0].0, asked[0].1.id, asked[0].1.name.as_deref()), (1, Some(2_000_000_002), None));
        assert_eq!((asked[1].0, asked[1].1.id, asked[1].1.name.as_deref()), (2, None, Some("Player_01")));
    }

    #[test]
    fn urgent_players_skips_foreign_wg_accounts() {
        let mut asia = RawPlayer::new("AsiaMate");
        asia.account_id = Some("2007854337".into());
        asia.status = Status::Unavailable;

        let mut eu = RawPlayer::new("Player_001");
        eu.account_id = Some("749059438".into());
        eu.status = Status::Unavailable;

        let mut cn = RawPlayer::new("CnMate");
        cn.account_id = Some("7000000001".into());
        cn.status = Status::Unavailable;

        let mut ru = RawPlayer::new("RuMate");
        ru.account_id = Some("100000001".into());
        ru.status = Status::Unavailable;

        let mut overflow = RawPlayer::new("OverflowMate");
        overflow.account_id = Some(u64::MAX.to_string());
        overflow.status = Status::Unavailable;

        let asked = urgent_players(Region::Asia, &[asia, eu, cn, ru, overflow]);
        assert_eq!(asked.len(), 1);
        assert_eq!((asked[0].0, asked[0].1.id), (0, Some(2_007_854_337)));
    }

    #[tokio::test]
    async fn china_skips_name_only_players_and_keeps_urgent_window() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let mut no_id = RawPlayer::new("Player_01");
        no_id.status = Status::Unavailable;
        no_id.error = Some("国服只能按录像里的账号编号查，名单还没读到".into());

        let mut not_found = RawPlayer::new("Player_02");
        not_found.status = Status::NotFound;

        let mut with_id = RawPlayer::new("Player_03");
        with_id.account_id = Some("7000000003".into());
        with_id.status = Status::Unavailable;
        with_id.error = Some("战绩服务连接失败：超时".into());

        assert!(urgent_players(Region::Cn, &[no_id.clone(), not_found.clone()]).is_empty());
        let cn_asked = urgent_players(Region::Cn, &[no_id, not_found, with_id]);
        assert_eq!(cn_asked.len(), 1);
        assert_eq!((cn_asked[0].0, cn_asked[0].1.id, cn_asked[0].1.name.as_deref()), (2, Some(7_000_000_003), None));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let counted = hits.clone();
        let srv = tokio::spawn(async move {
            while let Ok((_s, _)) = listener.accept().await {
                counted.fetch_add(1, Ordering::Relaxed);
            }
        });
        let (relay, dir) = relay_at(addr, "cn-no-name-only");
        let out = relay
            .urgent_within(Region::Cn, vec![UrgentPlayer { id: None, name: Some("Player_01".into()), reason: "other".into() }], Duration::from_secs(5))
            .await;
        assert!(matches!(out, UrgentOutcome::Failed));
        assert_eq!(hits.load(Ordering::Relaxed), 0);
        assert_eq!(relay.urgent_wait(), 0);
        srv.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn urgent_players_takes_most_ids_after_filtering_bots() {
        let mut players = Vec::new();
        for i in 1..=(MOST_IDS + 1) {
            let mut bot = RawPlayer::new(&format!("IDS_OP_CONVOY_DD_{i}"));
            bot.status = Status::Bot;
            players.push(bot);
            if i == 1 {
                let mut event_bot = RawPlayer::new("IDS_BER_TR_1");
                event_bot.status = Status::Bot;
                players.push(event_bot);
                players.push(RawPlayer::new(":Moore:"));
            }
            let mut human = RawPlayer::new(&format!("Human_{i}"));
            human.account_id = Some(i.to_string());
            human.error = Some("战绩服务连接失败：Vortex 超时".into());
            players.push(human);
        }

        let asked = urgent_players(Region::Asia, &players);
        assert_eq!(asked.len(), MOST_IDS);
        let ids: Vec<Option<u64>> = asked.iter().map(|(_, u)| u.id).collect();
        let expected: Vec<Option<u64>> = (1..=MOST_IDS as u64).map(Some).collect();
        assert_eq!(ids, expected);
    }

    #[tokio::test]
    async fn urgent_respects_window_and_handles_429_and_non_asia_regions() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let responses = [
                ("POST /v1/urgent", "429 Too Many Requests", r#"{"retry_after":300}"#),
                ("POST /v1/urgent", "200 OK", r#"{"unsupported":true,"accounts":[],"names":{}}"#),
            ];
            for (_, status, body) in responses {
                let (mut s, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf).await;
                let resp = format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                s.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        let dir = std::env::temp_dir().join(format!("radar-relay-urgent-client-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(PLACE_FILE), serde_json::to_vec(&Place { urls: vec![format!("http://{addr}")], ca: String::new(), issued: 1, public: false }).unwrap()).unwrap();
        std::fs::write(dir.join(KEY_FILE), "1.secret\n").unwrap();
        let relay = Relay::new_plain_for_test(&dir).unwrap();
        let req = vec![UrgentPlayer { id: Some(12), name: None, reason: "timeout".into() }];

        // 1. Server returns 429 with retry_after=300: client sets urgent_wait and does not trip resting()
        match relay.urgent(Region::Asia, req.clone()).await {
            UrgentOutcome::Limited(w) => assert_eq!(w, 300),
            other => panic!("expected Limited, got {other:?}"),
        }
        assert!(!relay.resting());
        assert!(relay.urgent_wait() > 250 && relay.urgent_wait() <= 300);
        // 2. Inside window: client does not send a second request
        assert!(matches!(relay.urgent(Region::Asia, req.clone()).await, UrgentOutcome::Failed));

        // 3. Clear client window and send for EU: server returns unsupported=true, window now set to 15 min
        relay.urgent_slot(Region::Asia).store(0, Relaxed);
        match relay.urgent(Region::Eu, req).await {
            UrgentOutcome::Answer(a) => assert!(a.unsupported),
            other => panic!("expected Answer(unsupported), got {other:?}"),
        }
        assert!(relay.urgent_wait() > URGENT_WINDOW - 5);
        srv.await.unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A plain-HTTP stand-in for the cache: answers each connection with the next of `answers` (status line, body,
    /// delay before answering) and hands each request's path and unzipped body back.
    async fn stand_in(answers: Vec<(&'static str, String, Duration)>) -> (std::net::SocketAddr, tokio::task::JoinHandle<Vec<(String, Vec<u8>)>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let mut got = Vec::new();
            for (status, body, delay) in answers {
                let (mut s, _) = listener.accept().await.unwrap();
                let mut req = Vec::new();
                let mut buf = [0u8; 4096];
                let head_end = loop {
                    let n = s.read(&mut buf).await.unwrap();
                    req.extend_from_slice(&buf[..n]);
                    if let Some(at) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                        break at + 4;
                    }
                };
                let head = String::from_utf8_lossy(&req[..head_end]).to_ascii_lowercase();
                let len: usize = head.lines().find_map(|l| l.strip_prefix("content-length:")).map_or(0, |v| v.trim().parse().unwrap());
                while req.len() < head_end + len {
                    let n = s.read(&mut buf).await.unwrap();
                    req.extend_from_slice(&buf[..n]);
                }
                let mut plain = Vec::new();
                if len > 0 {
                    std::io::Read::read_to_end(&mut flate2::read::GzDecoder::new(&req[head_end..head_end + len]), &mut plain).unwrap();
                }
                got.push((head.split_whitespace().nth(1).unwrap_or_default().to_string(), plain));
                tokio::time::sleep(delay).await;
                let resp = format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                // a client that stops reading (the size cap) may close first
                drop(s.write_all(resp.as_bytes()).await);
            }
            got
        });
        (addr, srv)
    }

    fn relay_at(addr: std::net::SocketAddr, name: &str) -> (Relay, PathBuf) {
        let dir = std::env::temp_dir().join(format!("radar-relay-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(PLACE_FILE), serde_json::to_vec(&Place { urls: vec![format!("http://{addr}")], ca: String::new(), issued: 1, public: false }).unwrap()).unwrap();
        std::fs::write(dir.join(KEY_FILE), "1.secret\n").unwrap();
        (Relay::new_plain_for_test(&dir).unwrap(), dir)
    }

    /// A streamed lookup hears `Received` before the answer comes; any region asks; a server from before (one JSON)
    /// still answers and `heard` never fires.
    #[tokio::test]
    async fn a_streamed_lookup_hears_received_before_the_answer() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let answer = serde_json::json!({"accounts": [], "clans_of": [], "ladders": [], "ticket": "t1", "task": null, "none": [7]}).to_string();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let line = answer.clone();
        let srv = tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut req = vec![0u8; 65_536];
            let n = s.read(&mut req).await.unwrap();
            s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nConnection: close\r\n\r\n{\"n\":1}\n").await.unwrap();
            s.flush().await.unwrap();
            tokio::time::sleep(Duration::from_millis(400)).await;
            s.write_all(format!("{line}\n").as_bytes()).await.unwrap();
            String::from_utf8_lossy(&req[..n]).to_string()
        });
        let (relay, dir) = relay_at(addr, "streamed");
        let (tx, rx) = tokio::sync::oneshot::channel();
        let started = std::time::Instant::now();
        let ask = tokio::spawn(async move { relay.lookup_heard(Region::Eu, vec![7], vec![], vec![], 0, Some(tx)).await });
        rx.await.expect("Received was not heard");
        assert!(started.elapsed() < Duration::from_millis(400), "heard only with the answer");
        let a = ask.await.unwrap().expect("the answer");
        assert_eq!((a.ticket.as_deref(), a.none), (Some("t1"), vec![7]));
        let head = srv.await.unwrap();
        assert!(head.starts_with("POST /v1/lookup"), "{head}");

        let (addr, srv) = stand_in(vec![("200 OK", answer, Duration::ZERO)]).await;
        let (relay, dir2) = relay_at(addr, "streamed-old");
        let (tx, rx) = tokio::sync::oneshot::channel();
        assert!(relay.lookup_heard(Region::Ru, vec![7], vec![], vec![], 0, Some(tx)).await.is_some());
        assert!(rx.await.is_err());
        let sent: serde_json::Value = serde_json::from_slice(&srv.await.unwrap()[0].1).unwrap();
        assert_eq!((sent["region"].as_str(), sent["stream"].as_bool()), (Some("ru"), Some(true)));
        for d in [dir, dir2] {
            let _ = std::fs::remove_dir_all(d);
        }
    }

    #[tokio::test]
    async fn r2_c3_streamed_lookups_record_calls_and_classify_http_errors_as_refused() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (_, upto) = relay_calls::hour();
        relay_calls::sent(upto);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let answer = serde_json::json!({"accounts": [], "clans_of": [], "ladders": [], "ticket": "t1", "task": null, "none": [7]}).to_string();
        let srv = tokio::spawn(async move {
            for case in 0..3 {
                let (mut s, _) = listener.accept().await.unwrap();
                let mut req = vec![0u8; 65_536];
                let _ = s.read(&mut req).await.unwrap();
                match case {
                    0 => {
                        let body = format!("{{\"n\":1}}\n{answer}\n");
                        let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nConnection: close\r\n\r\n{body}");
                        s.write_all(resp.as_bytes()).await.unwrap();
                    }
                    1 => {
                        s.write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
                    }
                    _ => {
                        s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nConnection: close\r\n\r\n").await.unwrap();
                    }
                }
                let _ = s.flush().await;
            }
        });

        let (relay, dir) = relay_at(addr, "r2-c3-streamed-calls");
        let (tx, _rx) = tokio::sync::oneshot::channel();
        assert!(relay.lookup_heard(Region::Eu, vec![7], vec![], vec![], 0, Some(tx)).await.is_some());
        let (tx, _rx) = tokio::sync::oneshot::channel();
        assert!(relay.lookup_heard(Region::Eu, vec![7], vec![], vec![], 0, Some(tx)).await.is_none());
        let (tx, _rx) = tokio::sync::oneshot::channel();
        assert!(relay.lookup_heard(Region::Eu, vec![7], vec![], vec![], 0, Some(tx)).await.is_none());
        srv.await.unwrap();

        let (tallies, upto) = relay_calls::hour();
        relay_calls::sent(upto);
        let lookup = tallies.iter().find(|t| t.kind == "lookup").unwrap_or_else(|| panic!("{tallies:?}"));
        assert_eq!((lookup.calls, lookup.refused, lookup.failed, lookup.timed_out), (3, 1, 1, 0), "{lookup:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn r2_c4_round_keeps_cn_shown_records_up_to_14_days_and_others_to_7_days() {
        let mk_stats = || {
            let c = Combat { battles: 10, wins: 5, damage: 500_000, frags: 8, survived: 4 };
            Stats { account: Account { pvp: c, ..Default::default() }, ships: Ships::from([("1001".into(), c)]) }
        };
        let mk_player = |id: u64| RawPlayer { account_id: Some(id.to_string()), ..RawPlayer::new(&format!("p{id}")) };
        let s = mk_stats();
        let cn_answer = serde_json::json!({
            "accounts": [
                {"id": 1, "age": 10 * 86_400, "trusted": true, "data": s},
                {"id": 2, "age": 14 * 86_400, "trusted": true, "data": s},
                {"id": 3, "age": 14 * 86_400 + 1, "trusted": true, "data": s}
            ],
            "clans_of": [],
            "ladders": [],
            "ticket": null,
            "task": null
        })
        .to_string();
        let asia_answer = serde_json::json!({
            "accounts": [
                {"id": 1, "age": 7 * 86_400, "trusted": true, "data": s},
                {"id": 2, "age": 7 * 86_400 + 1, "trusted": true, "data": s},
                {"id": 3, "age": 10 * 86_400, "trusted": true, "data": s}
            ],
            "clans_of": [],
            "ladders": [],
            "ticket": null,
            "task": null
        })
        .to_string();
        let (addr, srv) = stand_in(vec![("200 OK", cn_answer, Duration::ZERO), ("200 OK", asia_answer, Duration::ZERO)]).await;
        let (relay, dir) = relay_at(addr, "r2-c4-shown-for");
        let players = vec![mk_player(1), mk_player(2), mk_player(3)];

        let cn_got = relay.lookup_heard(Region::Cn, vec![1, 2, 3], vec![], vec![], 0, None).await.unwrap();
        let cn_round = round(&cn_got, &players, Options::default());
        assert_eq!(cn_round.shown.iter().map(|(i, _)| *i).collect::<Vec<_>>(), vec![0, 1]);

        let asia_got = relay.lookup_heard(Region::Asia, vec![1, 2, 3], vec![], vec![], 0, None).await.unwrap();
        let asia_round = round(&asia_got, &players, Options::default());
        assert_eq!(asia_round.shown.iter().map(|(i, _)| *i).collect::<Vec<_>>(), vec![0]);

        let _ = srv.await;
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Lookups over real connections are timed from start to answer: one answered at once, one answered past
    /// `HEDGE_MS` (late), one refused with 503, one to a closed port (failed); the next beat carries that tally, sound
    #[tokio::test]
    async fn calls_are_timed_and_the_beat_brings_them() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (beats_tx, mut beats) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
        let srv = tokio::spawn(async move {
            let mut lookups = 0;
            while let Ok((mut s, _)) = listener.accept().await {
                // the request: headers, then its body
                let mut got = Vec::new();
                let mut buf = [0u8; 8192];
                let head_end = loop {
                    let n = s.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        break None;
                    }
                    got.extend_from_slice(&buf[..n]);
                    if let Some(i) = got.windows(4).position(|w| w == b"\r\n\r\n") {
                        break Some(i + 4);
                    }
                };
                let Some(head_end) = head_end else { continue };
                let head = String::from_utf8_lossy(&got[..head_end]).to_lowercase();
                let len = head.lines().find_map(|l| l.strip_prefix("content-length:")).and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(0);
                while got.len() < head_end + len {
                    let n = s.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    got.extend_from_slice(&buf[..n]);
                }
                let answer: &[u8] = if head.starts_with("post /v1/beat ") {
                    let mut body = Vec::new();
                    std::io::Read::read_to_end(&mut flate2::read::GzDecoder::new(&got[head_end..]), &mut body).unwrap();
                    beats_tx.send(body).unwrap();
                    b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                } else {
                    lookups += 1;
                    match lookups {
                        2 => {
                            tokio::time::sleep(Duration::from_millis(HEDGE_MS + 150)).await;
                            b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        }
                        3 => b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        _ => b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    }
                };
                let _ = s.write_all(answer).await;
            }
        });
        // a relay each, so failures in a row do not rest the cache between them
        for i in 0..3 {
            let (relay, dir) = relay_at(addr, &format!("timed-{i}"));
            relay.lookup(Region::Asia, vec![1], vec![], vec![], 0).await;
            let _ = std::fs::remove_dir_all(&dir);
        }
        let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap();
        let (relay, dir) = relay_at(closed, "timed-closed");
        relay.lookup(Region::Asia, vec![1], vec![], vec![], 0).await;
        let _ = std::fs::remove_dir_all(&dir);

        let (relay, dir) = relay_at(addr, "timed-beat");
        assert!(relay.beat(Some(Region::Asia), "0.1.15").await);
        let beat: Beat = serde_json::from_slice(&beats.recv().await.unwrap()).unwrap();
        let lookup = beat.calls.iter().find(|t| t.kind == "lookup").unwrap_or_else(|| panic!("{beat:?}"));
        assert_eq!((lookup.calls, lookup.refused, lookup.failed, lookup.timed_out), (4, 1, 1, 0), "{lookup:?}");
        // the slow answer; Windows also takes some 2 s to be refused by a closed port, Linux none
        assert!((1..=2).contains(&lookup.late), "{lookup:?}");
        assert!(lookup.max_ms as u64 > HEDGE_MS && lookup.p50_ms < 500, "{lookup:?}");
        assert!(beat.calls.iter().all(CallTally::sound), "{beat:?}");
        // the next beat brings the first beat's own call, not the lookups again
        assert!(relay.beat(Some(Region::Asia), "0.1.15").await);
        let beat: Beat = serde_json::from_slice(&beats.recv().await.unwrap()).unwrap();
        assert_eq!(beat.calls.iter().map(|t| (t.kind.as_str(), t.calls)).collect::<Vec<_>>(), [("beat", 1)], "{beat:?}");
        srv.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A call that ran out of time, at the client's timeout or at a deadline, is told apart from one that could not
    /// connect and from an HTTP error.
    #[tokio::test]
    async fn failed_calls_are_told_apart() {
        use relay_calls::{outcome_of, Answered, Outcome};
        let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = silent.local_addr().unwrap();
        let held = tokio::spawn(async move {
            let mut open = Vec::new();
            while let Ok((s, _)) = silent.accept().await {
                open.push(s);
            }
        });
        let client = reqwest::Client::builder().timeout(Duration::from_millis(150)).no_proxy().build().unwrap();
        let e: anyhow::Error = client.get(format!("http://{addr}/")).send().await.unwrap_err().into();
        assert_eq!(outcome_of(&e), Outcome::TimedOut, "{e:#}");
        // Windows takes some 2 s to be refused by a closed port: room for that
        let patient = reqwest::Client::builder().timeout(Duration::from_secs(10)).no_proxy().build().unwrap();
        let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap();
        let e: anyhow::Error = patient.get(format!("http://{closed}/")).send().await.unwrap_err().into();
        assert_eq!(outcome_of(&e), Outcome::Failed, "{e:#}");
        let e = anyhow::Error::new(tokio::time::timeout(Duration::ZERO, std::future::pending::<()>()).await.unwrap_err()).context("no answer in 1s");
        assert_eq!(outcome_of(&e), Outcome::TimedOut);
        assert_eq!(outcome_of(&anyhow::anyhow!("deadline elapsed")), Outcome::TimedOut);
        assert_eq!(outcome_of(&anyhow::Error::new(Answered(429))), Outcome::Refused);
        assert_eq!(outcome_of(&anyhow::anyhow!("empty answer")), Outcome::Failed);
        held.abort();
    }

    fn task(id: u64, region: &str, what: &str) -> serde_json::Value {
        serde_json::json!({"id": id, "region": region, "account": 1000 + id, "what": what})
    }

    /// The newest release a lookup's answer names is kept for `GET /latest`; an answer without one (an older server)
    /// leaves what was told before.
    #[tokio::test]
    async fn a_lookup_keeps_the_newest_release_the_cache_tells() {
        let _guard = LATEST_TEST.lock().await;
        set_latest_for_test(None);
        let with = serde_json::json!({"accounts": [], "clans_of": [], "ladders": [], "ticket": null, "task": null, "latest": "0.1.14"}).to_string();
        let without = serde_json::json!({"accounts": [], "clans_of": [], "ladders": [], "ticket": null, "task": null}).to_string();
        let (addr, srv) = stand_in(vec![("200 OK", with, Duration::ZERO), ("200 OK", without, Duration::ZERO)]).await;
        let (relay, dir) = relay_at(addr, "latest");
        let a = relay.lookup(Region::Asia, vec![7], vec![], vec![], 0).await.unwrap();
        assert!(a.latest.is_none() && latest().as_deref() == Some("0.1.14"));
        relay.lookup(Region::Asia, vec![7], vec![], vec![], 0).await.unwrap();
        assert_eq!(latest().as_deref(), Some("0.1.14"));
        set_latest_for_test(None);
        srv.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn heard_latest_enforces_length_bounds() {
        let _guard = LATEST_TEST.lock().await;
        set_latest_for_test(None);
        assert_eq!(latest(), None);

        heard_latest(None);
        assert_eq!(latest(), None);

        heard_latest(Some(String::new()));
        assert_eq!(latest(), None);

        heard_latest(Some("a".repeat(33)));
        assert_eq!(latest(), None);

        let max_ok = "0.1.15-rc.1234567890123456789012";
        assert_eq!(max_ok.len(), 32);
        heard_latest(Some(max_ok.into()));
        assert_eq!(latest().as_deref(), Some(max_ok));

        heard_latest(Some("v0.1.15".into()));
        assert_eq!(latest().as_deref(), Some("v0.1.15"));

        heard_latest(Some("0.1.15".into()));
        assert_eq!(latest().as_deref(), Some("0.1.15"));

        // Invalid subsequent values (length, non-semver, or disallowed characters) must not overwrite a previously accepted hint.
        for bad in [
            String::new(),
            "0.1.15-rc.12345678901234567890123".into(),
            "not-a-version".into(),
            "a".repeat(32),
            "0.1".into(),
            "0.1.15-".into(),
            "0.1.15.1".into(),
            "v".into(),
            "+1.2.3".into(),
            "-".into(),
            "0.1.15\r\n".into(),
            "0.1.15\0".into(),
            "0.1.15 bad".into(),
            "0.1.15/x".into(),
            "0.1.15中文".into(),
        ] {
            heard_latest(Some(bad));
        }
        heard_latest(None);
        assert_eq!(latest().as_deref(), Some("0.1.15"));

        heard_latest(Some("0.1.15-rc.1+build_2".into()));
        assert_eq!(latest().as_deref(), Some("0.1.15-rc.1+build_2"));

        set_latest_for_test(None);
    }

    #[tokio::test]
    async fn a_battle_lookup_asks_for_four_tasks_and_keeps_four_of_its_region_at_most() {
        // a server sending seven batched tasks, two of another region, and the old single one too
        let tasks: Vec<_> = (1..=7).map(|i| task(i, if i == 2 || i == 5 { "eu" } else { "asia" }, "stats")).collect();
        let body = serde_json::json!({"accounts": [], "clans_of": [], "ladders": [], "ticket": null, "task": task(9, "asia", "clan"), "tasks": tasks}).to_string();
        // a server from before: the single task only, of this region or another
        let old = |region: &str| serde_json::json!({"accounts": [], "clans_of": [], "ladders": [], "ticket": null, "task": task(8, region, "stats")}).to_string();
        let mut answers = vec![("200 OK", body.clone(), Duration::ZERO), ("200 OK", body, Duration::ZERO), ("200 OK", old("eu"), Duration::ZERO)];
        answers.extend((0..10).map(|_| ("200 OK", old("asia"), Duration::ZERO)));
        let (addr, srv) = stand_in(answers).await;
        let (relay, dir) = relay_at(addr, "tasks");
        let a = relay.lookup(Region::Asia, vec![7], vec![], vec![], MOST_TASKS).await.unwrap();
        let kept: Vec<_> = a.tasks.iter().map(|t| (t.id, t.region.as_str())).collect();
        assert_eq!(kept, vec![(1, "asia"), (3, "asia"), (4, "asia"), (6, "asia")]);
        // a single task beside a batch is not taken as a fifth
        assert!(a.task.is_none() && !relay.has_task());
        // a lookup that takes none (the clans' ladders, a replay's import) keeps none, whatever comes
        let a = relay.lookup(Region::Asia, vec![7], vec![], vec![], 0).await.unwrap();
        assert!(a.tasks.is_empty() && a.task.is_none() && !relay.has_task());
        // the old single task waits for the gap between battles, as before: of this region only, MAX_TASKS queued at most
        relay.lookup(Region::Asia, vec![7], vec![], vec![], MOST_TASKS).await.unwrap();
        assert!(!relay.has_task());
        for _ in 0..10 {
            relay.lookup(Region::Asia, vec![7], vec![], vec![], MOST_TASKS).await.unwrap();
        }
        assert_eq!(relay.tasks.lock().unwrap().len(), MAX_TASKS);
        let got = srv.await.unwrap();
        let asked: Vec<(u64, bool)> = got.iter().map(|(_, b)| serde_json::from_slice::<serde_json::Value>(b).unwrap()).map(|q| (q["most_tasks"].as_u64().unwrap(), q["help"].as_bool().unwrap())).collect();
        assert_eq!((got[0].0.as_str(), &asked[..3]), ("/v1/lookup", &[(4, true), (0, false), (4, true)][..]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn an_answer_over_the_size_cap_is_dropped() {
        let huge = format!(r#"{{"accounts":[],"clans_of":[],"ladders":[],"ticket":"{}"}}"#, "x".repeat(MAX_BODY));
        let (addr, srv) = stand_in(vec![("200 OK", huge, Duration::ZERO)]).await;
        let (relay, dir) = relay_at(addr, "huge");
        assert!(relay.lookup(Region::Asia, vec![7], vec![], vec![], 0).await.is_none());
        srv.await.unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_request_that_reached_the_cache_is_not_sent_again_to_its_other_address() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        // the first address takes the request and never answers; the second counts what reaches it
        let (silent, _held) = {
            let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = l.local_addr().unwrap();
            (addr, tokio::spawn(async move {
                let mut open = Vec::new();
                while let Ok((s, _)) = l.accept().await {
                    open.push(s);
                }
            }))
        };
        let hits = Arc::new(AtomicUsize::new(0));
        let second = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let other = second.local_addr().unwrap();
        let counted = hits.clone();
        let srv = tokio::spawn(async move {
            while let Ok((_s, _)) = second.accept().await {
                counted.fetch_add(1, Ordering::Relaxed);
            }
        });
        let (_, dir) = relay_at(silent, "twice");
        std::fs::write(dir.join(PLACE_FILE), serde_json::to_vec(&Place { urls: vec![format!("http://{silent}"), format!("http://{other}")], ca: String::new(), issued: 1, public: false }).unwrap()).unwrap();
        let relay = Relay::new_plain_for_test(&dir).unwrap();
        let started = std::time::Instant::now();
        assert!(relay.lookup(Region::Asia, vec![7], vec![], vec![], 0).await.is_none());
        // and the other calls keep their 10 s
        assert!(started.elapsed() < Duration::from_secs(13), "{:?}", started.elapsed());
        assert_eq!(hits.load(Ordering::Relaxed), 0);
        // an address that cannot be reached at all still hands over to the next
        let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap();
        std::fs::write(dir.join(PLACE_FILE), serde_json::to_vec(&Place { urls: vec![format!("http://{closed}"), format!("http://{other}")], ca: String::new(), issued: 1, public: false }).unwrap()).unwrap();
        let relay = Relay::new_plain_for_test(&dir).unwrap();
        // (Windows takes about 2 s to give up on a closed local port)
        let _ = tokio::time::timeout(Duration::from_secs(8), relay.lookup(Region::Asia, vec![7], vec![], vec![], 0)).await;
        assert_eq!(hits.load(Ordering::Relaxed), 1);
        srv.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn check_does_four_tasks_of_its_region_from_vortex_and_reports_each() {
        let reports = (0..4).map(|_| ("204 No Content", String::new(), Duration::ZERO)).collect();
        let (addr, srv) = stand_in(reports).await;
        let (relay, dir) = relay_at(addr, "check");
        let asked = Arc::new(Mutex::new(Vec::<String>::new()));
        let mut vortex = crate::api::Http::new(crate::api::ApiConfig::vortex()).unwrap();
        let seen = asked.clone();
        vortex.answer = Some(Arc::new(move |url: &str| {
            seen.lock().unwrap().push(url.to_string());
            let id = url.trim_end_matches('/').rsplit('/').find(|s| s.parse::<u64>().is_ok()).unwrap().to_string();
            (Duration::ZERO, Some(serde_json::json!({"status": "ok", "data": {id: {"statistics": {"pvp": {"battles_count": 10, "wins": 5}}}, "clan_id": 77}})))
        }));
        // six of this region, one of another, one with a hostile-looking region: four done, in order
        let mut tasks: Vec<Task> = (1..=6).map(|i| serde_json::from_value(task(i, "asia", if i == 2 { "clan" } else { "stats" })).unwrap()).collect();
        tasks.insert(1, serde_json::from_value(task(50, "eu", "stats")).unwrap());
        tasks.insert(0, serde_json::from_value(task(51, "asia/../x", "stats")).unwrap());
        relay.check(&vortex, Region::Asia, tasks).await;
        let base = crate::api::vortex_base(Region::Asia);
        assert_eq!(*asked.lock().unwrap(), vec![format!("{base}1001/"), format!("{base}1002/clans/"), format!("{base}1003/"), format!("{base}1004/")]);
        let got = srv.await.unwrap();
        let reported: Vec<(String, serde_json::Value)> = got.iter().map(|(p, b)| (p.clone(), serde_json::from_slice(b).unwrap())).collect();
        assert!(reported.iter().all(|(p, _)| p == "/v1/report"));
        assert_eq!(reported.iter().map(|(_, r)| r["task"].as_u64().unwrap()).collect::<Vec<_>>(), vec![1, 2, 3, 4]);
        // the whole membership, as main's referees read it (audit r01-2), not the bare clan id
        assert_eq!(reported[1].1["found"], serde_json::json!({"clan-full": {"clan_id": 77}}));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn check_runs_one_batch_at_a_time_asks_each_account_once_and_stops_when_vortex_fails() {
        let (addr, srv) = stand_in(vec![("204 No Content", String::new(), Duration::ZERO), ("204 No Content", String::new(), Duration::ZERO)]).await;
        let (relay, dir) = relay_at(addr, "check-stop");
        let asked = Arc::new(Mutex::new(Vec::<String>::new()));
        let mut vortex = crate::api::Http::new(crate::api::ApiConfig { retry_attempts: 0, ..crate::api::ApiConfig::vortex() }).unwrap();
        let seen = asked.clone();
        // account 1002 cannot be looked up; the others can
        vortex.answer = Some(Arc::new(move |url: &str| {
            seen.lock().unwrap().push(url.to_string());
            (Duration::ZERO, (!url.contains("1002")).then(|| serde_json::json!({"status": "ok", "data": {"1001": {"statistics": {"pvp": {"battles_count": 10, "wins": 5}}}}})))
        }));
        let tasks = |ids: &[u64]| ids.iter().map(|i| serde_json::from_value::<Task>(task(*i, "asia", "stats")).unwrap()).collect::<Vec<_>>();
        // a batch while another runs is dropped
        relay.checking.store(true, Relaxed);
        relay.check(&vortex, Region::Asia, tasks(&[1])).await;
        assert!(asked.lock().unwrap().is_empty());
        relay.checking.store(false, Relaxed);
        // the same account twice is asked once; the failure is reported and ends the batch
        let mut batch = tasks(&[1, 2, 3]);
        batch.insert(1, Task { id: 7, ..batch[0].clone() });
        relay.check(&vortex, Region::Asia, batch).await;
        let base = crate::api::vortex_base(Region::Asia);
        assert_eq!(*asked.lock().unwrap(), vec![format!("{base}1001/"), format!("{base}1002/")]);
        let got = srv.await.unwrap();
        let reported: Vec<serde_json::Value> = got.iter().map(|(_, b)| serde_json::from_slice(b).unwrap()).collect();
        assert_eq!((reported[0]["task"].as_u64(), reported[1]["task"].as_u64(), &reported[1]["found"]), (Some(1), Some(2), &serde_json::json!("failed")));
        assert!(!relay.checking.load(Relaxed), "the next batch may run");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn check_stops_when_a_report_does_not_go_through_and_a_queued_task_waits_for_the_batch() {
        let (addr, srv) = stand_in(vec![("500 Internal Server Error", String::new(), Duration::ZERO)]).await;
        let (relay, dir) = relay_at(addr, "check-report");
        let asked = Arc::new(Mutex::new(0));
        let mut vortex = crate::api::Http::new(crate::api::ApiConfig::vortex()).unwrap();
        let seen = asked.clone();
        vortex.answer = Some(Arc::new(move |_: &str| {
            *seen.lock().unwrap() += 1;
            (Duration::ZERO, Some(serde_json::json!({"status": "ok", "data": {}})))
        }));
        let tasks = (1..=3).map(|i| serde_json::from_value::<Task>(task(i, "asia", "clan")).unwrap()).collect();
        relay.check(&vortex, Region::Asia, tasks).await;
        assert_eq!(*asked.lock().unwrap(), 1, "no more vortex lookups once the cache does not take the reports");
        srv.await.unwrap();
        // between battles, a task queued while a batch runs stays queued
        relay.tasks.lock().unwrap().push_back(serde_json::from_value(task(9, "asia", "stats")).unwrap());
        relay.checking.store(true, Relaxed);
        relay.work().await;
        assert!(relay.has_task());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_vortex_404_is_reported_as_gone() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = s.read(&mut buf).await;
            s.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
        });
        let vortex = crate::api::Http::new(crate::api::ApiConfig { retry_attempts: 0, ..crate::api::ApiConfig::vortex() }).unwrap();
        let t: Task = serde_json::from_value(task(1, "asia", "stats")).unwrap();
        assert_eq!(found_of(&t, vortex.wg_json(&format!("http://{addr}/1001/")).await), Found::Gone);
        assert_eq!(found_of(&t, Err(anyhow::anyhow!("战绩服务连接失败：超时"))), Found::Failed);
        srv.await.unwrap();
    }

    #[tokio::test]
    async fn a_hostile_challenge_is_refused_without_working_on_it() {
        let long_seed = format!(r#"{{"seed":"{}","bits":20}}"#, "s".repeat(1_000_000));
        let over_seed = format!(r#"{{"seed":"{}","bits":1}}"#, "s".repeat(MOST_SEED + 1));
        for (name, challenge) in [
            ("pow", r#"{"seed":"x","bits":64}"#.to_string()),
            ("pow-23", r#"{"seed":"1.ab","bits":23}"#.to_string()),
            ("empty-seed", r#"{"seed":"","bits":1}"#.to_string()),
            ("seed-over-128", over_seed),
            ("seed", long_seed),
        ] {
            let (addr, srv) = stand_in(vec![("200 OK", challenge, Duration::ZERO)]).await;
            let (relay, dir) = relay_at(addr, name);
            std::fs::remove_file(dir.join(KEY_FILE)).unwrap();
            let err = tokio::time::timeout(Duration::from_secs(5), relay.key()).await.expect("refused at once").unwrap_err();
            assert!(err.to_string().contains("proof of work"), "{name}: {err}");
            srv.await.unwrap();
            let _ = std::fs::remove_dir_all(&dir);
        }
        // a key that is not one is not kept (isolated predicates: missing dot, non-graphic, whitespace, over MOST_KEY)
        for (tag, bad_key) in [
            ("nodot", "1_bad".to_string()),
            ("crlf", "1.bad\r\nX: 1".to_string()),
            ("space", "1.bad key".to_string()),
            ("long", format!("1.{}", "a".repeat(MOST_KEY))),
        ] {
            let body = serde_json::json!({"key": bad_key}).to_string();
            let (addr, srv) = stand_in(vec![("200 OK", r#"{"seed":"1.ab","bits":1}"#.into(), Duration::ZERO), ("200 OK", body, Duration::ZERO)]).await;
            let (relay, dir) = relay_at(addr, &format!("badkey-{tag}"));
            std::fs::remove_file(dir.join(KEY_FILE)).unwrap();
            assert!(relay.key().await.is_err() && !dir.join(KEY_FILE).exists(), "{tag}");
            srv.await.unwrap();
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[tokio::test]
    async fn a_server_answering_401_again_and_again_gets_one_registration_per_rest() {
        let (addr, srv) = stand_in(vec![("200 OK", r#"{"seed":"1.ab","bits":1}"#.into(), Duration::ZERO), ("200 OK", r#"{"key":"5.abc"}"#.into(), Duration::ZERO)]).await;
        let (relay, dir) = relay_at(addr, "again");
        std::fs::remove_file(dir.join(KEY_FILE)).unwrap();
        assert_eq!(relay.key().await.unwrap(), "5.abc");
        srv.await.unwrap();
        // a second request refused for the old key meanwhile leaves the new one alone
        relay.forget("4.old").await;
        assert_eq!((relay.key().await.unwrap(), std::fs::read_to_string(dir.join(KEY_FILE)).unwrap().trim()), ("5.abc".to_string(), "5.abc"));
        // the new key refused too: forgotten, and no registration again so soon (nothing is asked of the server)
        relay.forget("5.abc").await;
        assert!(!dir.join(KEY_FILE).exists());
        let err = relay.key().await.unwrap_err();
        assert!(err.to_string().contains("not again so soon"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_redirect_from_the_cache_is_not_followed() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let elsewhere = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = elsewhere.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let counted = hits.clone();
        let other = tokio::spawn(async move {
            while let Ok((_s, _)) = elsewhere.accept().await {
                counted.fetch_add(1, Ordering::Relaxed);
            }
        });
        let (addr, srv) = {
            // the stand-in's status line carries the header; built here with the real address
            let line: &'static str = Box::leak(format!("307 Temporary Redirect\r\nLocation: http://{target}/v1/lookup").into_boxed_str());
            stand_in(vec![(line, String::new(), Duration::ZERO)]).await
        };
        let (relay, dir) = relay_at(addr, "redirect");
        assert!(relay.lookup(Region::Asia, vec![7], vec![], vec![], 0).await.is_none());
        srv.await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(hits.load(Ordering::Relaxed), 0);
        other.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn an_urgent_answer_whose_body_stalls_still_ends_at_the_deadline() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = s.read(&mut buf).await;
            s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 100\r\n\r\n{").await.unwrap();
            tokio::time::sleep(Duration::from_secs(30)).await;
        });
        let (relay, dir) = relay_at(addr, "urgent-stall");
        let started = std::time::Instant::now();
        let out = relay.urgent_within(Region::Asia, vec![UrgentPlayer { id: Some(12), name: None, reason: "timeout".into() }], Duration::from_secs(2)).await;
        assert!(matches!(out, UrgentOutcome::Failed) && started.elapsed() < Duration::from_secs(4), "{out:?} {:?}", started.elapsed());
        srv.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn the_urgent_window_counts_from_a_try_that_reached_the_cache_and_all_of_it_keeps_one_deadline() {
        let player = || vec![UrgentPlayer { id: Some(12), name: None, reason: "timeout".into() }];
        // taken and never answered (or the battle ends first): the server counts it, so does the client
        let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = silent.local_addr().unwrap();
        let held = tokio::spawn(async move {
            let mut open = Vec::new();
            while let Ok((s, _)) = silent.accept().await {
                open.push(s);
            }
        });
        let (relay, dir) = relay_at(addr, "urgent-deadline");
        let started = std::time::Instant::now();
        assert!(matches!(relay.urgent_within(Region::Asia, player(), Duration::from_secs(2)).await, UrgentOutcome::Failed));
        assert!(started.elapsed() < Duration::from_secs(4) && relay.urgent_wait() > URGENT_WINDOW - 10, "{:?} {}", started.elapsed(), relay.urgent_wait());
        held.abort();
        let _ = std::fs::remove_dir_all(&dir);
        // nothing listening: never reached, so no window
        let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap();
        let (relay, dir) = relay_at(closed, "urgent-closed");
        assert!(matches!(relay.urgent_within(Region::Asia, player(), Duration::from_secs(8)).await, UrgentOutcome::Failed));
        assert_eq!(relay.urgent_wait(), 0);
        let _ = std::fs::remove_dir_all(&dir);
        // refused for an old key, then the new key's registration hangs: still within the deadline, and no window
        let (addr, srv) = stand_in(vec![("401 Unauthorized", String::new(), Duration::ZERO), ("200 OK", r#"{"seed":"x","bits":1}"#.into(), Duration::from_secs(30))]).await;
        let (relay, dir) = relay_at(addr, "urgent-401");
        let started = std::time::Instant::now();
        assert!(matches!(relay.urgent_within(Region::Asia, player(), Duration::from_secs(2)).await, UrgentOutcome::Failed));
        assert!(started.elapsed() < Duration::from_secs(4), "{:?}", started.elapsed());
        assert_eq!(relay.urgent_wait(), 0);
        srv.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn urgent_waits_for_a_server_that_takes_longer_than_other_calls_may() {
        let answer = r#"{"unsupported":false,"accounts":[],"names":{}}"#.to_string();
        let (addr, srv) = stand_in(vec![("200 OK", answer, Duration::from_secs(12))]).await;
        let (relay, dir) = relay_at(addr, "urgent-wait");
        let out = relay.urgent(Region::Asia, vec![UrgentPlayer { id: Some(12), name: None, reason: "timeout".into() }]).await;
        assert!(matches!(out, UrgentOutcome::Answer(_)), "cut before the server answered: {out:?}");
        srv.await.unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_row_still_being_looked_up_is_asked_for_as_late() {
        let mut late = RawPlayer::new("Slow");
        late.account_id = Some("5".into());
        late.pending = vec!["stats".into()];
        let asked = urgent_players(Region::Asia, &[late]);
        assert_eq!((asked[0].1.id, asked[0].1.reason.as_str()), (Some(5), "timeout"));
    }

    #[tokio::test]
    async fn relay_new_rejects_plain_http_and_authority_bypass() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        // Case A: empty CA / plain http URL should either fail to construct or never hit a plain HTTP listener
        let dir = std::env::temp_dir().join(format!("radar-relay-no-http-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = hits.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            while let Ok((mut s, _)) = listener.accept().await {
                hits_srv.fetch_add(1, Ordering::Relaxed);
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf).await;
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}").await;
            }
        });
        std::fs::write(dir.join(KEY_FILE), "1.secret\n").unwrap();

        // Case A: http://127.0.0.1:<port> with empty CA -> https_only(true) must reject before connecting
        std::fs::write(dir.join(PLACE_FILE), serde_json::to_vec(&Place { urls: vec![format!("http://{addr}")], ca: String::new(), issued: 1, public: false }).unwrap()).unwrap();
        let r = Relay::new(&dir).unwrap();
        let res = r.urgent(Region::Asia, vec![UrgentPlayer { id: Some(12), name: None, reason: "timeout".into() }]).await;
        assert!(matches!(res, UrgentOutcome::Failed), "Case A must reject plain HTTP, got {res:?}");
        assert_eq!(hits.load(Ordering::Relaxed), 0, "Case A must not connect over plain HTTP");

        // Case B: authority-confusion bypasses with valid DEFAULT_CA -> https_only(true) must reject before connecting
        for bad_url in [format!("http://evil.invalid@{addr}"), format!("http://127.0.0.1:80@{addr}")] {
            std::fs::write(dir.join(PLACE_FILE), serde_json::to_vec(&Place { urls: vec![bad_url.clone()], ca: DEFAULT_CA.into(), issued: 1, public: false }).unwrap()).unwrap();
            let r = Relay::new(&dir).unwrap();
            let res = r.urgent(Region::Asia, vec![UrgentPlayer { id: Some(12), name: None, reason: "timeout".into() }]).await;
            assert!(matches!(res, UrgentOutcome::Failed), "Case B ({bad_url}) must fail, got {res:?}");
            assert_eq!(hits.load(Ordering::Relaxed), 0, "Case B ({bad_url}) must not connect over plain HTTP");
        }

        // Case C: http://127.0.0.1:<port> with valid DEFAULT_CA -> https_only(true) must reject before connecting
        std::fs::write(dir.join(PLACE_FILE), serde_json::to_vec(&Place { urls: vec![format!("http://{addr}")], ca: DEFAULT_CA.into(), issued: 1, public: false }).unwrap()).unwrap();
        let r = Relay::new(&dir).unwrap();
        let res = r.urgent(Region::Asia, vec![UrgentPlayer { id: Some(12), name: None, reason: "timeout".into() }]).await;
        assert!(matches!(res, UrgentOutcome::Failed), "Case C must reject plain HTTP");
        assert_eq!(hits.load(Ordering::Relaxed), 0, "Case C must not connect over plain HTTP");

        srv.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ids_keeps_only_positive_non_bot_account_ids() {
        let mut p0 = RawPlayer::new("Human");
        p0.account_id = Some("42".into());
        let mut p1 = RawPlayer::new("Zero");
        p1.account_id = Some("0".into());
        let mut p2 = RawPlayer::new("Neg");
        p2.account_id = Some("-1".into());
        let mut p3 = RawPlayer::new("Bot");
        p3.status = Status::Bot;
        p3.account_id = Some("99".into());
        assert_eq!(ids(&[p0, p1, p2, p3]), vec![(0, 42)]);
    }

    #[tokio::test]
    async fn clan_full_report_falls_back_to_legacy_clan_on_422() {
        use flate2::read::GzDecoder;
        use std::io::Read as _;
        use std::sync::atomic::{AtomicU16, Ordering};
        use std::sync::{Arc, Mutex as StdMutex};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        #[derive(serde::Deserialize)]
        struct OldReport {
            #[allow(dead_code)]
            task: u64,
            #[allow(dead_code)]
            found: OldFound,
        }
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "kebab-case")]
        #[allow(dead_code)]
        enum OldFound {
            Stats(Account),
            Clan(Option<u64>),
            Gone,
            Failed,
        }

        let seen: Arc<StdMutex<Vec<serde_json::Value>>> = Arc::default();
        let status_override = Arc::new(AtomicU16::new(0));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen_srv = seen.clone();
        let status_srv = status_override.clone();
        let srv = tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = listener.accept().await else { break };
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let header_end = loop {
                    let n = s.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        break None;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break Some(pos + 4);
                    }
                };
                let Some(end) = header_end else { continue };
                let headers = String::from_utf8_lossy(&buf[..end]);
                let len: usize = headers
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.trim().eq_ignore_ascii_case("content-length").then(|| v.trim().parse().ok())?
                    })
                    .unwrap_or(0);
                while buf.len() < end + len {
                    let n = s.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                let mut raw = Vec::new();
                GzDecoder::new(&buf[end..end + len]).read_to_end(&mut raw).unwrap();
                let val: serde_json::Value = serde_json::from_slice(&raw).unwrap();
                seen_srv.lock().unwrap().push(val.clone());

                let forced = status_srv.load(Ordering::Relaxed);
                let resp = if forced != 0 {
                    format!("HTTP/1.1 {forced} Forced\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                } else if serde_json::from_value::<OldReport>(val).is_ok() {
                    "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                } else {
                    "HTTP/1.1 422 Unprocessable Entity\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                };
                let _ = s.write_all(resp.as_bytes()).await;
            }
        });

        let dir = std::env::temp_dir().join(format!("radar-relay-clan-fallback-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(PLACE_FILE), serde_json::to_vec(&Place { urls: vec![format!("http://{addr}")], ca: String::new(), issued: 1, public: false }).unwrap()).unwrap();
        std::fs::write(dir.join(KEY_FILE), "1.secret\n").unwrap();
        let relay = Relay::new_plain_for_test(&dir).unwrap();

        // 1. ClanFull with clan_id=Some(42): 422 -> resends once as {"clan": 42} -> 204
        let full = PlayerClan { clan_id: Some(42), tag: Some("TAG".into()), role: Some("private".into()), joined_at: Some(1_000) };
        relay.report(7, Found::ClanFull(full)).await.unwrap();
        {
            let got = seen.lock().unwrap();
            assert_eq!(got.len(), 2);
            assert!(got[0]["found"]["clan-full"].is_object());
            assert_eq!(got[1]["task"], 7);
            assert_eq!(got[1]["found"], serde_json::json!({"clan": 42}));
        }

        // 2. ClanFull with clan_id=None: 422 -> resends once as {"clan": null} -> 204
        seen.lock().unwrap().clear();
        relay.report(8, Found::ClanFull(PlayerClan::default())).await.unwrap();
        {
            let got = seen.lock().unwrap();
            assert_eq!(got.len(), 2);
            assert!(got[0]["found"]["clan-full"].is_object());
            assert_eq!(got[1]["task"], 8);
            assert_eq!(got[1]["found"], serde_json::json!({"clan": null}));
        }

        // 3. Non-422 error (500) on ClanFull: no resend
        seen.lock().unwrap().clear();
        status_override.store(500, Ordering::Relaxed);
        assert!(relay.report(9, Found::ClanFull(PlayerClan::default())).await.is_err());
        assert_eq!(seen.lock().unwrap().len(), 1);

        // 4. 422 on non-ClanFull (Gone): no resend
        seen.lock().unwrap().clear();
        status_override.store(422, Ordering::Relaxed);
        assert!(relay.report(10, Found::Gone).await.is_err());
        assert_eq!(seen.lock().unwrap().len(), 1);

        // 5. 422 on both ClanFull and legacy resend: retries at most once (2 requests total), returns Err
        seen.lock().unwrap().clear();
        status_override.store(422, Ordering::Relaxed);
        assert!(relay.report(11, Found::ClanFull(PlayerClan::default())).await.is_err());
        assert_eq!(seen.lock().unwrap().len(), 2);

        srv.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn post_authed_uses_forget_and_keeps_newer_key() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = listener.accept().await else { break };
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let header_end = loop {
                    let n = s.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        break None;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break Some(pos + 4);
                    }
                };
                let Some(end) = header_end else { continue };
                let headers = String::from_utf8_lossy(&buf[..end]).to_string();
                let len: usize = headers
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.trim().eq_ignore_ascii_case("content-length").then(|| v.trim().parse().ok())?
                    })
                    .unwrap_or(0);
                while buf.len() < end + len {
                    let n = s.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                let first_line = headers.lines().next().unwrap_or("");
                let (status, body) = if first_line.starts_with("GET /v1/challenge") {
                    ("200 OK", r#"{"seed":"0.abc","bits":0}"#)
                } else if first_line.starts_with("POST /v1/hello") {
                    ("200 OK", r#"{"key":"2.new"}"#)
                } else if headers.to_ascii_lowercase().contains("authorization: bearer 2.new") {
                    ("204 No Content", "")
                } else {
                    ("401 Unauthorized", "")
                };
                let resp = format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                let _ = s.write_all(resp.as_bytes()).await;
            }
        });

        let dir = std::env::temp_dir().join(format!("radar-relay-forget-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(PLACE_FILE), serde_json::to_vec(&Place { urls: vec![format!("http://{addr}")], ca: String::new(), issued: 1, public: false }).unwrap()).unwrap();
        std::fs::write(dir.join(KEY_FILE), "1.old\n").unwrap();
        let relay = Relay::new_plain_for_test(&dir).unwrap();

        // 1. Direct forget checks: matching key is cleared and file removed; stale refusal does not clear a newer key
        assert_eq!(relay.key().await.unwrap(), "1.old");
        relay.forget("1.old").await;
        assert!(relay.key.lock().await.is_none());
        assert!(!dir.join(KEY_FILE).exists());

        std::fs::write(dir.join(KEY_FILE), "2.new\n").unwrap();
        assert_eq!(relay.key().await.unwrap(), "2.new");
        relay.forget("1.old").await;
        assert_eq!(relay.key.lock().await.as_deref(), Some("2.new"));
        assert!(dir.join(KEY_FILE).exists());

        // 2. post_authed hitting 401 on 1.old forgets it, re-registers 2.new, and retries to 204
        *relay.key.lock().await = None;
        std::fs::write(dir.join(KEY_FILE), "1.old\n").unwrap();
        let resp = relay.post_authed("/v1/battle", b"{}".to_vec()).await.unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::NO_CONTENT);
        assert_eq!(relay.key.lock().await.as_deref(), Some("2.new"));
        assert_eq!(std::fs::read_to_string(dir.join(KEY_FILE)).unwrap(), "2.new");

        srv.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn post_feedback_handles_201_200_429_401_and_headers() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<(String, usize, usize)>::new()));
        let seen_srv = seen.clone();
        let srv = tokio::spawn(async move {
            let responses = [
                ("GET /v1/challenge", "200 OK", r#"{"seed":"0.abc","bits":0}"#),
                ("POST /v1/hello", "200 OK", r#"{"key":"2.new"}"#),
                ("POST /v1/feedback", "201 Created", r#"{"id":"F20261218-01020304"}"#),
                ("POST /v1/feedback", "429 Too Many Requests", r#"{"error":"quota"}"#),
            ];
            let mut idx = 0usize;
            while let Ok((mut s, _)) = listener.accept().await {
                let mut buf = vec![0u8; 8192];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let raw = String::from_utf8_lossy(&buf[..n]);
                let first = raw.lines().next().unwrap_or("");
                if first.starts_with("POST /v1/feedback") {
                    let auth = raw.lines().find(|l| l.to_ascii_lowercase().starts_with("authorization:")).unwrap_or("").to_string();
                    let tlen = raw.lines().find_map(|l| l.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case("x-text-len")).and_then(|(_, v)| v.trim().parse::<usize>().ok())).unwrap_or(0);
                    let body_len = raw.split_once("\r\n\r\n").map_or(0, |(_, b)| b.len());
                    seen_srv.lock().unwrap().push((auth, tlen, body_len));
                    if raw.contains("Bearer 1.old") {
                        let resp = "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                        let _ = s.write_all(resp.as_bytes()).await;
                        continue;
                    }
                }
                if idx >= responses.len() {
                    break;
                }
                let (_, status, body) = responses[idx];
                idx += 1;
                let resp = format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                let _ = s.write_all(resp.as_bytes()).await;
            }
        });

        let dir = std::env::temp_dir().join(format!("radar-relay-feedback-client-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(PLACE_FILE), serde_json::to_vec(&Place { urls: vec![format!("http://{addr}")], ca: String::new(), issued: 1, public: false }).unwrap()).unwrap();
        std::fs::write(dir.join(KEY_FILE), "1.old\n").unwrap();
        let relay = Relay::new_plain_for_test(&dir).unwrap();

        let res1 = relay.post_feedback_bytes(vec![b'a'; 12], vec![b'b'; 20]).await;
        assert_eq!(res1, FeedbackSend::Created("F20261218-01020304".into()));
        let res2 = relay.post_feedback_bytes(vec![b'a'; 12], vec![b'b'; 20]).await;
        assert_eq!(res2, FeedbackSend::Quota);
        let calls = seen.lock().unwrap();
        assert_eq!(calls.len(), 3);
        assert!(calls[0].0.contains("1.old") && calls[1].0.contains("2.new") && calls[1].1 == 12 && calls[1].2 == 32);

        srv.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn audit_s21_c1_post_feedback_caps_body_and_propagates_read_error() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        async fn drain_request(s: &mut tokio::net::TcpStream) -> bool {
            let mut req = Vec::new();
            let mut buf = [0u8; 4096];
            let head_end = loop {
                let Ok(n) = s.read(&mut buf).await else { return false };
                if n == 0 {
                    return false;
                }
                req.extend_from_slice(&buf[..n]);
                if let Some(at) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                    break at + 4;
                }
            };
            let head = String::from_utf8_lossy(&req[..head_end]).to_ascii_lowercase();
            let clen: usize = head.lines().find_map(|l| l.strip_prefix("content-length:")).and_then(|v| v.trim().parse().ok()).unwrap_or(0);
            while req.len() < head_end + clen {
                let Ok(n) = s.read(&mut buf).await else { return false };
                if n == 0 {
                    return false;
                }
                req.extend_from_slice(&buf[..n]);
            }
            true
        }

        // Sub-case A: gzip-encoded 201 response decompressing past MAX_BODY must fail with Network, not OOM/Created.
        let big_plain = format!(r#"{{"id":"F20261218-01020304","pad":"{}"}}"#, "a".repeat(MAX_BODY + 64 * 1024));
        let gz = gzip(big_plain.as_bytes()).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let gz_srv = gz.clone();
        let srv_cap = tokio::spawn(async move {
            if let Ok((mut s, _)) = listener.accept().await {
                if drain_request(&mut s).await {
                    let head = format!("HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", gz_srv.len());
                    let _ = s.write_all(head.as_bytes()).await;
                    let _ = s.write_all(&gz_srv).await;
                }
            }
        });
        let (relay, dir_cap) = relay_at(addr, "s21-c1-cap");
        let res_cap = relay.post_feedback_bytes(vec![b'a'; 12], vec![b'b'; 20]).await;
        assert!(matches!(res_cap, FeedbackSend::Network(_)), "oversized gzip body must fail as Network, got {res_cap:?}");
        srv_cap.abort();
        let _ = std::fs::remove_dir_all(&dir_cap);

        // Sub-case B: mid-stream EOF/read error on 201 Created and 200 OK must return Network, not Server(201/200).
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv_eof = tokio::spawn(async move {
            for status in ["201 Created", "200 OK"] {
                if let Ok((mut s, _)) = listener.accept().await {
                    if drain_request(&mut s).await {
                        let resp = format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: 64\r\nConnection: close\r\n\r\n{{\"id\":\"F2026");
                        let _ = s.write_all(resp.as_bytes()).await;
                        drop(s);
                    }
                }
            }
        });
        let (relay, dir_eof) = relay_at(addr, "s21-c1-eof");
        let res_201 = relay.post_feedback_bytes(vec![b'a'; 12], vec![b'b'; 20]).await;
        assert!(matches!(res_201, FeedbackSend::Network(_)), "truncated 201 body must return Network, got {res_201:?}");
        let res_200 = relay.post_feedback_bytes(vec![b'a'; 12], vec![b'b'; 20]).await;
        assert!(matches!(res_200, FeedbackSend::Network(_)), "truncated 200 body must return Network, got {res_200:?}");
        srv_eof.abort();
        let _ = std::fs::remove_dir_all(&dir_eof);
    }

    #[tokio::test]
    async fn audit_s21_c3_feedback_429_does_not_trip_shared_breaker() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let responses = [
                ("429 Too Many Requests", r#"{"error":"cap"}"#),
                ("429 Too Many Requests", r#"{"error":"cap"}"#),
                ("429 Too Many Requests", r#"{"error":"cap"}"#),
                ("429 Too Many Requests", ""),
                ("429 Too Many Requests", r#"{"error":"quota"}"#),
                ("200 OK", r#"{"accounts":[],"clans_of":[],"ladders":[],"ticket":null,"task":null}"#),
            ];
            for (status, body) in responses {
                let Ok((mut s, _)) = listener.accept().await else { break };
                let mut req = Vec::new();
                let mut buf = [0u8; 4096];
                let head_end = loop {
                    let n = s.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        break None;
                    }
                    req.extend_from_slice(&buf[..n]);
                    if let Some(at) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                        break Some(at + 4);
                    }
                };
                if let Some(end) = head_end {
                    let head = String::from_utf8_lossy(&req[..end]).to_ascii_lowercase();
                    let clen: usize = head.lines().find_map(|l| l.strip_prefix("content-length:")).and_then(|v| v.trim().parse().ok()).unwrap_or(0);
                    while req.len() < end + clen {
                        let n = s.read(&mut buf).await.unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        req.extend_from_slice(&buf[..n]);
                    }
                    let resp = format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                    let _ = s.write_all(resp.as_bytes()).await;
                }
            }
        });

        let (relay, dir) = relay_at(addr, "s21-c3");
        for i in 0..4 {
            let res = relay.post_feedback_bytes(vec![b'a'; 12], vec![b'b'; 20]).await;
            assert_eq!(res, FeedbackSend::Server(429), "call #{i} should return Server(429)");
            assert!(!relay.resting(), "feedback 429 #{i} must not rest shared relay");
            assert_eq!(relay.fails.load(Relaxed), 0, "feedback 429 #{i} must not increment fails");
        }

        // Even when fails is already at FAILS - 1, a normal 429 quota reply must not trip rest().
        relay.fails.store(FAILS - 1, Relaxed);
        let q = relay.post_feedback_bytes(vec![b'a'; 12], vec![b'b'; 20]).await;
        assert_eq!(q, FeedbackSend::Quota);
        assert!(!relay.resting(), "feedback 429 quota must not trip shared relay breaker");
        assert_eq!(relay.fails.load(Relaxed), FAILS - 1, "feedback 429 quota must leave fails untouched");

        assert!(relay.lookup(Region::Asia, vec![7], vec![], vec![], 0).await.is_some(), "stats lookup must not be paused");
        srv.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn audit_s21_c4_post_feedback_does_not_retry_non_connect_error_on_next_url() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        async fn drain_request(s: &mut tokio::net::TcpStream) -> bool {
            let mut req = Vec::new();
            let mut buf = [0u8; 4096];
            let head_end = loop {
                let Ok(n) = s.read(&mut buf).await else { return false };
                if n == 0 {
                    return false;
                }
                req.extend_from_slice(&buf[..n]);
                if let Some(at) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                    break at + 4;
                }
            };
            let head = String::from_utf8_lossy(&req[..head_end]).to_ascii_lowercase();
            let clen: usize = head.lines().find_map(|l| l.strip_prefix("content-length:")).and_then(|v| v.trim().parse().ok()).unwrap_or(0);
            while req.len() < head_end + clen {
                let Ok(n) = s.read(&mut buf).await else { return false };
                if n == 0 {
                    return false;
                }
                req.extend_from_slice(&buf[..n]);
            }
            true
        }

        // Part 1: URL 1 accepts and reads the POST body then drops without replying (non-connect error) -> must NOT hit URL 2.
        let listener1 = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr1 = listener1.local_addr().unwrap();
        let srv1 = tokio::spawn(async move {
            if let Ok((mut s, _)) = listener1.accept().await {
                let _ = drain_request(&mut s).await;
                drop(s);
            }
        });

        let listener2 = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr2 = listener2.local_addr().unwrap();
        let url2_hits = Arc::new(AtomicUsize::new(0));
        let hits2 = url2_hits.clone();
        let srv2 = tokio::spawn(async move {
            let responses = [("201 Created", r#"{"id":"F20261218-11223344"}"#)];
            for (status, body) in responses {
                let Ok((mut s, _)) = listener2.accept().await else { break };
                hits2.fetch_add(1, Ordering::Relaxed);
                if drain_request(&mut s).await {
                    let resp = format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                    let _ = s.write_all(resp.as_bytes()).await;
                }
            }
        });

        let dir1 = std::env::temp_dir().join(format!("radar-relay-s21-c4-nonconn-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir1);
        std::fs::create_dir_all(&dir1).unwrap();
        std::fs::write(
            dir1.join(PLACE_FILE),
            serde_json::to_vec(&Place { urls: vec![format!("http://{addr1}"), format!("http://{addr2}")], ca: String::new(), issued: 1, public: false }).unwrap(),
        )
        .unwrap();
        std::fs::write(dir1.join(KEY_FILE), "1.secret\n").unwrap();
        let relay1 = Relay::new_plain_for_test(&dir1).unwrap();
        let res1 = relay1.post_feedback_bytes(vec![b'a'; 12], vec![b'b'; 20]).await;
        assert!(matches!(res1, FeedbackSend::Network(_)), "non-connect error must not retry URL 2, got {res1:?}");
        assert_eq!(url2_hits.load(Ordering::Relaxed), 0, "URL 2 must not be hit after non-connect error on URL 1");
        srv1.abort();
        let _ = std::fs::remove_dir_all(&dir1);

        // Part 2: connect error on URL 1 MUST still fail over to URL 2.
        let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap();
        let dir2 = std::env::temp_dir().join(format!("radar-relay-s21-c4-conn-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir2);
        std::fs::create_dir_all(&dir2).unwrap();
        std::fs::write(
            dir2.join(PLACE_FILE),
            serde_json::to_vec(&Place { urls: vec![format!("http://{closed}"), format!("http://{addr2}")], ca: String::new(), issued: 1, public: false }).unwrap(),
        )
        .unwrap();
        std::fs::write(dir2.join(KEY_FILE), "1.secret\n").unwrap();
        let relay2 = Relay::new_plain_for_test(&dir2).unwrap();
        let res2 = relay2.post_feedback_bytes(vec![b'a'; 12], vec![b'b'; 20]).await;
        assert_eq!(res2, FeedbackSend::Created("F20261218-11223344".into()));
        assert_eq!(url2_hits.load(Ordering::Relaxed), 1);
        srv2.abort();
        let _ = std::fs::remove_dir_all(&dir2);
    }

    #[tokio::test]
    async fn urgent_pre_window_rejections_restore_window_and_403_rests() {
        let player = || vec![UrgentPlayer { id: Some(12), name: None, reason: "timeout".into() }];
        for (tag, status) in [
            ("400", "400 Bad Request"),
            ("413", "413 Payload Too Large"),
            ("404", "404 Not Found"),
            ("405", "405 Method Not Allowed"),
            ("415", "415 Unsupported Media Type"),
            ("422", "422 Unprocessable Entity"),
            ("503", "503 Service Unavailable"),
            ("307", "307 Temporary Redirect\r\nLocation: http://127.0.0.1:1/"),
            ("403", "403 Forbidden"),
        ] {
            let (addr, srv) = stand_in(vec![(status, String::new(), Duration::ZERO)]).await;
            let (relay, dir) = relay_at(addr, &format!("urgent-prewin-{tag}"));
            let out = relay.urgent_within(Region::Asia, player(), Duration::from_secs(5)).await;
            assert!(matches!(out, UrgentOutcome::Failed), "{tag}: {out:?}");
            assert_eq!(relay.urgent_wait(), 0, "{tag} must not consume urgent window");
            assert_eq!(relay.resting(), tag == "403", "{tag} resting mismatch");
            srv.await.unwrap();
            let _ = std::fs::remove_dir_all(&dir);
        }

        // Post-window failures (e.g. 408 / 500) must keep the urgent window consumed.
        for (tag, status) in [("408", "408 Request Timeout"), ("500", "500 Internal Server Error")] {
            let (addr, srv) = stand_in(vec![(status, String::new(), Duration::ZERO)]).await;
            let (relay, dir) = relay_at(addr, &format!("urgent-postwin-{tag}"));
            let out = relay.urgent_within(Region::Asia, player(), Duration::from_secs(5)).await;
            assert!(matches!(out, UrgentOutcome::Failed), "{tag}: {out:?}");
            assert!(relay.urgent_wait() > URGENT_WINDOW - 10, "{tag} must keep urgent window consumed");
            srv.await.unwrap();
            let _ = std::fs::remove_dir_all(&dir);
        }

        // Second 401 after re-registration must also restore urgent_until.
        let (addr, srv) = stand_in(vec![
            ("401 Unauthorized", String::new(), Duration::ZERO),
            ("200 OK", r#"{"seed":"0.abc","bits":0}"#.into(), Duration::ZERO),
            ("200 OK", r#"{"key":"2.new"}"#.into(), Duration::ZERO),
            ("401 Unauthorized", String::new(), Duration::ZERO),
        ])
        .await;
        let (relay, dir) = relay_at(addr, "urgent-second-401");
        let out = relay.urgent_within(Region::Asia, player(), Duration::from_secs(5)).await;
        assert!(matches!(out, UrgentOutcome::Failed));
        assert_eq!(relay.urgent_wait(), 0, "second 401 must not consume urgent window");
        srv.await.unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn urgent_deadline_expiry_and_cancellation_do_not_burn_window() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::AsyncReadExt;

        let player = || vec![UrgentPlayer { id: Some(12), name: None, reason: "timeout".into() }];

        // 1. Zero remaining duration before sending (both urgent_within and direct send_timeout): returns without hitting server or burning window.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let counted = hits.clone();
        let srv = tokio::spawn(async move {
            while let Ok((_s, _)) = listener.accept().await {
                counted.fetch_add(1, Ordering::Relaxed);
            }
        });
        let (relay, dir) = relay_at(addr, "urgent-zero-dl");
        assert!(matches!(relay.urgent_within(Region::Asia, player(), Duration::ZERO).await, UrgentOutcome::Failed));
        assert_eq!(relay.urgent_wait(), 0);
        assert!(relay.send_timeout("/v1/urgent", Some(b"{}".to_vec()), Some("1.secret"), Some(tokio::time::Instant::now())).await.is_err());
        assert_eq!(hits.load(Ordering::Relaxed), 0);
        srv.abort();
        let _ = std::fs::remove_dir_all(&dir);

        // 2. 401 re-registration stalling on /v1/hello past deadline inside urgent_within aborts near deadline, keeps window 0, and does not poison registration.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let paths = Arc::new(Mutex::new(Vec::<String>::new()));
        let paths_srv = paths.clone();
        let srv = tokio::spawn(async move {
            use tokio::io::AsyncWriteExt;
            loop {
                let Ok((mut s, _)) = listener.accept().await else { break };
                let mut req = Vec::new();
                let mut buf = [0u8; 4096];
                let head_end = loop {
                    let n = s.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        break None;
                    }
                    req.extend_from_slice(&buf[..n]);
                    if let Some(pos) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                        break Some(pos + 4);
                    }
                };
                let Some(end) = head_end else { continue };
                let head = String::from_utf8_lossy(&req[..end]).to_string();
                let path = head.lines().next().and_then(|l| l.split_whitespace().nth(1)).unwrap_or("").to_string();
                paths_srv.lock().unwrap().push(path.clone());
                let (status, resp_body) = match path.as_str() {
                    "/v1/challenge" => ("200 OK", r#"{"seed":"0.abc","bits":0}"#),
                    "/v1/hello" => {
                        tokio::time::sleep(Duration::from_millis(120)).await;
                        ("200 OK", r#"{"key":"2.new"}"#)
                    }
                    "/v1/urgent" => ("401 Unauthorized", ""),
                    _ => ("500 Internal Server Error", ""),
                };
                let resp = format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}", resp_body.len());
                let _ = s.write_all(resp.as_bytes()).await;
            }
        });
        let (relay, dir) = relay_at(addr, "urgent-401-past-dl-count");
        let started = std::time::Instant::now();
        let out = relay.urgent_within(Region::Asia, player(), Duration::from_millis(60)).await;
        assert!(matches!(out, UrgentOutcome::Failed));
        assert!(started.elapsed() < Duration::from_millis(115), "urgent_within must abort near deadline");
        assert_eq!(relay.urgent_wait(), 0);
        assert!(!dir.join(KEY_FILE).exists(), "timed-out /v1/hello must not save key");
        assert!(relay.registered.lock().unwrap().is_none(), "cancelled registration must not poison self.registered");
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert_eq!(*paths.lock().unwrap(), vec!["/v1/urgent", "/v1/challenge", "/v1/hello"]);
        srv.abort();
        let _ = std::fs::remove_dir_all(&dir);

        // 3. Deadline expires during connect to a closed port: window stays 0.
        let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap();
        let (relay, dir) = relay_at(closed, "urgent-connect-dl");
        let out = relay.urgent_within(Region::Asia, player(), Duration::from_millis(200)).await;
        assert!(matches!(out, UrgentOutcome::Failed));
        assert_eq!(relay.urgent_wait(), 0);
        let _ = std::fs::remove_dir_all(&dir);

        // 4. Outer future cancellation AFTER POST /v1/urgent was received by server MUST preserve the 15-minute window (Bug 3).
        let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let s_addr = silent.local_addr().unwrap();
        let (got_tx, got_rx) = tokio::sync::oneshot::channel();
        let held = tokio::spawn(async move {
            let mut open = Vec::new();
            let mut got_tx = Some(got_tx);
            while let Ok((mut s, _)) = silent.accept().await {
                let mut buf = [0u8; 4096];
                if s.read(&mut buf).await.unwrap_or(0) > 0 {
                    if let Some(tx) = got_tx.take() {
                        let _ = tx.send(());
                    }
                }
                open.push(s);
            }
        });
        let (relay, dir) = relay_at(s_addr, "urgent-outer-cancel");
        {
            let fut = relay.urgent_within(Region::Asia, player(), Duration::from_secs(10));
            tokio::pin!(fut);
            tokio::select! {
                _ = &mut fut => panic!("silent server should not finish before cancellation"),
                _ = got_rx => {}
            }
        }
        assert!(relay.urgent_wait() > URGENT_WINDOW - 10, "cancelling after POST reached server must keep 15-min window, got {}", relay.urgent_wait());
        held.abort();
        let _ = std::fs::remove_dir_all(&dir);

        // 5. Outer deadline firing after POST was received by a silent server also preserves the 15-minute window.
        let silent2 = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let s2_addr = silent2.local_addr().unwrap();
        let held2 = tokio::spawn(async move {
            let mut open = Vec::new();
            while let Ok((mut s, _)) = silent2.accept().await {
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf).await;
                open.push(s);
            }
        });
        let (relay, dir) = relay_at(s2_addr, "urgent-silent-timeout");
        let out = relay.urgent_within(Region::Asia, player(), Duration::from_millis(250)).await;
        assert!(matches!(out, UrgentOutcome::Failed));
        assert!(relay.urgent_wait() > URGENT_WINDOW - 10);
        held2.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn urgent_within_hello_stall_does_not_poison_registration() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let player = || vec![UrgentPlayer { id: Some(12), name: None, reason: "timeout".into() }];
        let stall_hello = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let stall_srv = stall_hello.clone();
        let paths = Arc::new(Mutex::new(Vec::<String>::new()));
        let paths_srv = paths.clone();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = listener.accept().await else { break };
                let mut req = Vec::new();
                let mut buf = [0u8; 4096];
                let head_end = loop {
                    let n = s.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        break None;
                    }
                    req.extend_from_slice(&buf[..n]);
                    if let Some(pos) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                        break Some(pos + 4);
                    }
                };
                let Some(end) = head_end else { continue };
                let head = String::from_utf8_lossy(&req[..end]).to_string();
                let path = head.lines().next().and_then(|l| l.split_whitespace().nth(1)).unwrap_or("").to_string();
                paths_srv.lock().unwrap().push(path.clone());
                let (status, resp_body) = match path.as_str() {
                    "/v1/challenge" => ("200 OK", r#"{"seed":"0.abc","bits":0}"#.to_string()),
                    "/v1/hello" => {
                        if stall_srv.load(std::sync::atomic::Ordering::Relaxed) {
                            tokio::time::sleep(Duration::from_millis(500)).await;
                        }
                        ("200 OK", r#"{"key":"2.good"}"#.to_string())
                    }
                    "/v1/lookup" => ("200 OK", r#"{"accounts":[],"clans_of":[],"ladders":[],"ticket":null,"task":null}"#.to_string()),
                    _ => ("500 Internal Server Error", String::new()),
                };
                let resp = format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}", resp_body.len());
                let _ = s.write_all(resp.as_bytes()).await;
            }
        });

        let (relay, dir) = relay_at(addr, "urgent-hello-stall");
        std::fs::remove_file(dir.join(KEY_FILE)).unwrap();

        let started = std::time::Instant::now();
        let out = relay.urgent_within(Region::Asia, player(), Duration::from_millis(80)).await;
        assert!(matches!(out, UrgentOutcome::Failed));
        assert!(started.elapsed() < Duration::from_millis(250), "must finish near 80ms deadline");
        assert_eq!(relay.urgent_wait(), 0);
        assert!(!dir.join(KEY_FILE).exists());

        // Subsequent lookup/key must NOT be blocked by self.registered after /v1/hello stalled/cancelled.
        stall_hello.store(false, std::sync::atomic::Ordering::Relaxed);
        let ans = relay.lookup(Region::Asia, vec![12], vec![], vec![], 0).await;
        assert!(ans.is_some(), "subsequent lookup must succeed immediately without 600s cooldown");
        assert_eq!(std::fs::read_to_string(dir.join(KEY_FILE)).unwrap(), "2.good");
        assert!(!paths.lock().unwrap().iter().any(|p| p == "/v1/urgent"));

        srv.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    struct StallDns(Duration);

    impl reqwest::dns::Resolve for StallDns {
        fn resolve(&self, _name: reqwest::dns::Name) -> reqwest::dns::Resolving {
            let delay = self.0;
            Box::pin(async move {
                tokio::time::sleep(delay).await;
                Err("stalled dns".into())
            })
        }
    }

    #[tokio::test]
    async fn urgent_cancellation_before_reaching_server_restores_window() {
        let player = || vec![UrgentPlayer { id: Some(12), name: None, reason: "timeout".into() }];
        let (addr, srv) = stand_in(vec![("200 OK", r#"{"accounts":[]}"#.into(), Duration::ZERO)]).await;

        // 1. timeout_at cancels while send_inner is still in after_build_delay (before req.send()).
        let (relay, dir) = relay_at(addr, "urgent-cancel-build-delay");
        *relay.after_build_delay.lock().unwrap() = Some(Duration::from_millis(500));
        let out = relay.urgent_within(Region::Asia, player(), Duration::from_millis(80)).await;
        assert!(matches!(out, UrgentOutcome::Failed));
        assert_eq!(relay.urgent_wait(), 0, "cancel during pre-send setup must keep urgent_wait == 0");
        let _ = std::fs::remove_dir_all(&dir);

        // 2. after_build_delay leaves less remaining time than connect_timeout -> bails without touching urgent_until.
        let (relay, dir) = relay_at(addr, "urgent-cancel-past-ct");
        *relay.after_build_delay.lock().unwrap() = Some(Duration::from_millis(170));
        let out = relay.urgent_within(Region::Asia, player(), Duration::from_millis(200)).await;
        assert!(matches!(out, UrgentOutcome::Failed));
        assert_eq!(relay.urgent_wait(), 0, "bailing when rem <= ct must keep urgent_wait == 0");
        let _ = std::fs::remove_dir_all(&dir);

        // 3. Hanging DNS resolution hits connect_timeout before deadline -> restores urgent_wait == 0.
        let dir = std::env::temp_dir().join(format!("radar-relay-urgent-dns-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(PLACE_FILE), serde_json::to_vec(&Place { urls: vec!["http://slow.test:12345".into()], ca: String::new(), issued: 1, public: false }).unwrap()).unwrap();
        std::fs::write(dir.join(KEY_FILE), "1.secret\n").unwrap();
        let dns: Arc<dyn reqwest::dns::Resolve> = Arc::new(StallDns(Duration::from_secs(10)));
        let mut relay = Relay::new_plain_for_test(&dir).unwrap();
        relay.dns = Some(dns.clone());
        relay.http = build_http_with(None, CONNECT_TIMEOUT, Some(dns)).unwrap();
        let out = relay.urgent_within(Region::Asia, player(), Duration::from_millis(200)).await;
        assert!(matches!(out, UrgentOutcome::Failed));
        assert_eq!(relay.urgent_wait(), 0, "DNS stall timeout must restore urgent_wait == 0");
        let _ = std::fs::remove_dir_all(&dir);

        srv.abort();
    }

    #[tokio::test]
    async fn send_timeout_single_clock_read_fails_over_under_delay_and_3s_boundary() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ok_addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = listener.accept().await else { break };
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf).await;
                let resp = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 15\r\nConnection: close\r\n\r\n{\"accounts\":[]}";
                let _ = s.write_all(resp.as_bytes()).await;
            }
        });

        let dns: Arc<dyn reqwest::dns::Resolve> = Arc::new(StallDns(Duration::from_secs(10)));
        let mk_relay = |name: &str, delay: Duration| {
            let dir = std::env::temp_dir().join(format!("radar-relay-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join(PLACE_FILE),
                serde_json::to_vec(&Place {
                    urls: vec!["http://slow.test:12345".into(), format!("http://{ok_addr}")],
                    ca: String::new(),
                    issued: 1,
                    public: false,
                })
                .unwrap(),
            )
            .unwrap();
            std::fs::write(dir.join(KEY_FILE), "1.secret\n").unwrap();
            let mut relay = Relay::new_plain_for_test(&dir).unwrap();
            relay.dns = Some(dns.clone());
            relay.http = build_http_with(None, CONNECT_TIMEOUT, Some(dns.clone())).unwrap();
            *relay.after_build_delay.lock().unwrap() = Some(delay);
            (relay, dir)
        };

        // Case A1: 800ms total with 350ms build/scheduling delay still fails over from slow.test to URL 1.
        let (relay_a, dir_a) = mk_relay("failover-800ms", Duration::from_millis(350));
        let out_a = relay_a
            .urgent_within(Region::Asia, vec![UrgentPlayer { id: Some(12), name: None, reason: "timeout".into() }], Duration::from_millis(800))
            .await;
        assert!(matches!(out_a, UrgentOutcome::Answer(_)), "800ms with 350ms delay must fail over to URL 1, got {out_a:?}");
        let _ = std::fs::remove_dir_all(&dir_a);

        // Case A2 (1.9): 400ms total with 280ms build delay (leaving req2 < ct=100ms) must not hit !e.is_connect() and burn window.
        let (relay_a2, dir_a2) = mk_relay("failover-400ms-burn", Duration::from_millis(280));
        let out_a2 = relay_a2
            .urgent_within(Region::Asia, vec![UrgentPlayer { id: Some(12), name: None, reason: "timeout".into() }], Duration::from_millis(400))
            .await;
        assert!(matches!(out_a2, UrgentOutcome::Failed));
        assert_eq!(relay_a2.urgent_wait(), 0, "short remaining budget after build delay must never burn urgent window");
        let _ = std::fs::remove_dir_all(&dir_a2);

        // Case B: 3.45s boundary (above 3.4s pre-build) drifting by 260ms into <= 3.2s must still keep connect_timeout < req_timeout and fail over.
        let (relay_b, dir_b) = mk_relay("failover-3450ms", Duration::from_millis(260));
        let out_b = relay_b
            .urgent_within(Region::Asia, vec![UrgentPlayer { id: Some(12), name: None, reason: "timeout".into() }], Duration::from_millis(3450))
            .await;
        assert!(matches!(out_b, UrgentOutcome::Answer(_)), "3.45s boundary with 260ms delay must fail over to URL 1, got {out_b:?}");
        let _ = std::fs::remove_dir_all(&dir_b);

        srv.abort();
    }

    #[tokio::test]
    async fn urgent_within_fails_over_on_connect_refused_and_does_not_resend_after_stall() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::AsyncReadExt;

        let player = || vec![UrgentPlayer { id: Some(12), name: None, reason: "timeout".into() }];

        // 1. Connect refused on URL 0 falls over to URL 1 and succeeds, setting urgent_until once.
        let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap();
        let (ok_addr, srv) = stand_in(vec![("200 OK", r#"{"unsupported":false,"accounts":[],"names":{}}"#.into(), Duration::ZERO)]).await;
        let (_, dir) = relay_at(closed, "urgent-failover");
        std::fs::write(dir.join(PLACE_FILE), serde_json::to_vec(&Place { urls: vec![format!("http://{closed}"), format!("http://{ok_addr}")], ca: String::new(), issued: 1, public: false }).unwrap()).unwrap();
        let relay = Relay::new_plain_for_test(&dir).unwrap();
        let out = relay.urgent_within(Region::Asia, player(), Duration::from_secs(10)).await;
        assert!(matches!(out, UrgentOutcome::Answer(ref a) if !a.unsupported), "{out:?}");
        assert!(relay.urgent_wait() > URGENT_WINDOW - 10);
        let got = srv.await.unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0, "/v1/urgent");
        let _ = std::fs::remove_dir_all(&dir);

        // 2. URL 0 accepts POST and stalls -> NOT resent to URL 1, and 15-minute window stays.
        let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let silent_addr = silent.local_addr().unwrap();
        let took_req = Arc::new(AtomicUsize::new(0));
        let took_srv = took_req.clone();
        let held = tokio::spawn(async move {
            let mut open = Vec::new();
            while let Ok((mut s, _)) = silent.accept().await {
                let mut buf = [0u8; 4096];
                if s.read(&mut buf).await.unwrap_or(0) > 0 {
                    took_srv.fetch_add(1, Ordering::Relaxed);
                }
                open.push(s);
            }
        });
        let second = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let other_addr = second.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let counted = hits.clone();
        let second_srv = tokio::spawn(async move {
            while let Ok((_s, _)) = second.accept().await {
                counted.fetch_add(1, Ordering::Relaxed);
            }
        });
        let (_, dir) = relay_at(silent_addr, "urgent-no-resend");
        std::fs::write(dir.join(PLACE_FILE), serde_json::to_vec(&Place { urls: vec![format!("http://{silent_addr}"), format!("http://{other_addr}")], ca: String::new(), issued: 1, public: false }).unwrap()).unwrap();
        let relay = Relay::new_plain_for_test(&dir).unwrap();
        let out = relay.urgent_within(Region::Asia, player(), Duration::from_millis(900)).await;
        assert!(matches!(out, UrgentOutcome::Failed), "{out:?}");
        assert_eq!(took_req.load(Ordering::Relaxed), 1);
        assert_eq!(hits.load(Ordering::Relaxed), 0);
        assert!(relay.urgent_wait() > URGENT_WINDOW - 10);
        held.abort();
        second_srv.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn urgent_401_reregisters_and_succeeds_within_one_deadline() {
        let (addr, srv) = stand_in(vec![
            ("401 Unauthorized", String::new(), Duration::ZERO),
            ("200 OK", r#"{"seed":"0.abc","bits":0}"#.into(), Duration::ZERO),
            ("200 OK", r#"{"key":"2.new"}"#.into(), Duration::ZERO),
            ("200 OK", r#"{"unsupported":false,"accounts":[],"names":{}}"#.into(), Duration::ZERO),
        ])
        .await;
        let (relay, dir) = relay_at(addr, "urgent-401-ok");
        let out = relay.urgent_within(Region::Asia, vec![UrgentPlayer { id: Some(12), name: None, reason: "timeout".into() }], Duration::from_secs(5)).await;
        assert!(matches!(out, UrgentOutcome::Answer(_)), "{out:?}");
        assert_eq!(std::fs::read_to_string(dir.join(KEY_FILE)).unwrap(), "2.new");
        assert!(relay.urgent_wait() > URGENT_WINDOW - 10);
        srv.await.unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn feedback_r2_2_transient_429_is_server_not_quota() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let bodies = ["", r#"{"error":"rate_limit"}"#, r#"{"error":"quota"}"#];
            for body in bodies {
                let Ok((mut s, _)) = listener.accept().await else { break };
                let mut buf = vec![0u8; 4096];
                let _ = s.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 429 Too Many Requests\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes()).await;
            }
        });

        let dir = std::env::temp_dir().join(format!("radar-relay-fb-r2-2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(PLACE_FILE), serde_json::to_vec(&Place { urls: vec![format!("http://{addr}")], ca: String::new(), issued: 1, public: false }).unwrap()).unwrap();
        std::fs::write(dir.join(KEY_FILE), "1.valid\n").unwrap();
        let relay = Relay::new_plain_for_test(&dir).unwrap();

        assert_eq!(relay.post_feedback_bytes(vec![b'a'; 12], vec![b'b'; 20]).await, FeedbackSend::Server(429));
        assert_eq!(relay.post_feedback_bytes(vec![b'a'; 12], vec![b'b'; 20]).await, FeedbackSend::Server(429));
        assert_eq!(relay.post_feedback_bytes(vec![b'a'; 12], vec![b'b'; 20]).await, FeedbackSend::Quota);

        srv.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn post_authed_calls_rest_immediately_on_403() {
        for tag in ["lookup", "upload", "beat", "register", "report"] {
            let (addr, srv) = stand_in(vec![("403 Forbidden", String::new(), Duration::ZERO)]).await;
            let (relay, dir) = relay_at(addr, &format!("403-rest-{tag}"));
            match tag {
                "lookup" => {
                    assert!(relay.lookup(Region::Asia, vec![7], vec![], vec![], 0).await.is_none());
                }
                "upload" => {
                    relay.upload("ticket", vec![(7, Stats::default())], vec![], vec![]).await;
                }
                "beat" => {
                    assert!(!relay.beat(Some(Region::Asia), "0.1.13").await);
                }
                "register" => {
                    relay.register(Register { battle: "fp".into(), start: 1, mode: "pvp".into(), region: "asia".into(), account: 1001, roster: vec![(1001, 501)] }).await;
                }
                "report" => {
                    assert!(relay.report(1, Found::Clan(None)).await.is_err());
                }
                _ => unreachable!(),
            }
            assert!(relay.resting(), "{tag}: single 403 must rest relay immediately");
            assert_eq!(relay.fails.load(Relaxed), 0, "{tag}: fails should reset on immediate rest");
            srv.await.unwrap();
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn round_rejects_unsound_stats_in_both_fresh_and_shown_buckets() {
        let c = Combat { battles: 20, wins: 11, damage: 1_000_000, frags: 15, survived: 8 };
        let sound = Stats { account: Account { pvp: c, ..Default::default() }, ships: Ships::from([("1".into(), c)]) };
        let unsound_wins = Stats { account: Account { pvp: Combat { battles: 10, wins: 99, ..c }, ..Default::default() }, ships: Ships::new() };
        let unsound_ship = Stats { account: Account { pvp: c, ..Default::default() }, ships: Ships::from([("bad_key".into(), c)]) };

        let mut p1 = RawPlayer::new("FreshSound");
        p1.account_id = Some("1".into());
        let mut p2 = RawPlayer::new("FreshUnsound");
        p2.account_id = Some("2".into());
        let mut p3 = RawPlayer::new("ShownSound");
        p3.account_id = Some("3".into());
        let mut p4 = RawPlayer::new("ShownUnsound");
        p4.account_id = Some("4".into());

        let answer = Answer {
            accounts: vec![
                Hit { id: 1, age: 0, trusted: true, data: sound.clone() },
                Hit { id: 2, age: 0, trusted: true, data: unsound_wins },
                Hit { id: 3, age: STATS_FRESH + 1, trusted: false, data: sound },
                Hit { id: 4, age: STATS_FRESH + 1, trusted: false, data: unsound_ship },
            ],
            clans_of: vec![],
            ladders: vec![],
            ticket: None,
            task: None,
            latest: None,
            tasks: vec![],
            recent: vec![],
            recent_none: vec![],
            recent_empty: vec![],
            none: vec![],
            region: None,
        };
        let got = round(&answer, &[p1, p2, p3, p4], Options::default());
        assert_eq!(got.fresh.iter().map(|(i, ..)| *i).collect::<Vec<_>>(), vec![0]);
        assert_eq!(got.shown.iter().map(|(i, _)| *i).collect::<Vec<_>>(), vec![2]);
        let catalog = crate::ships::Catalog::load(None);
        assert_eq!(got.fresh[0].1.research("1", &catalog)["source"], "relay");
        let report = got.shown[0].1.research("1", &catalog);
        assert_eq!(report["source"], "relay_shown");
        assert_eq!(report["cache_age"], STATS_FRESH + 1);
    }

    #[test]
    fn apply_urgent_requires_trusted_sound_fresh_and_preserves_local_account_id() {
        let c = Combat { battles: 20, wins: 11, damage: 1_000_000, frags: 15, survived: 8 };
        let sound_stats = || Stats { account: Account { pvp: c, ..Default::default() }, ships: Ships::from([("1".into(), c)]) };
        let unsound_stats = Stats { account: Account { pvp: Combat { battles: 10, wins: 999, ..c }, ..Default::default() }, ships: Ships::new() };

        let mut p_untrusted = RawPlayer::new("Untrusted");
        p_untrusted.account_id = Some("10".into());
        p_untrusted.status = Status::Unavailable;

        let mut p_unsound = RawPlayer::new("Unsound");
        p_unsound.account_id = Some("11".into());
        p_unsound.status = Status::Unavailable;

        let mut p_stale = RawPlayer::new("Stale");
        p_stale.account_id = Some("12".into());
        p_stale.status = Status::Unavailable;

        let mut p_fresh = RawPlayer::new("Fresh");
        p_fresh.account_id = Some("13".into());
        p_fresh.status = Status::Unavailable;

        let mut p_alice = RawPlayer::new("Alice");
        p_alice.status = Status::Unavailable;

        let mut p_mismatched = RawPlayer::new("Mismatched");
        p_mismatched.account_id = Some("14".into());
        p_mismatched.status = Status::Unavailable;

        let mut players = vec![p_untrusted, p_unsound, p_stale, p_fresh, p_alice, p_mismatched];
        let asked = urgent_players(Region::Asia, &players);
        // Alice was asked by name before her own lookup resolved account_id = 9001 and failed on ships.
        players[4].account_id = Some("9001".into());
        // Mismatched was asked with id 14 before its local account_id changed to 9014.
        players[5].account_id = Some("9014".into());

        let ans = UrgentAnswer {
            unsupported: false,
            accounts: vec![
                Hit { id: 10, age: 0, trusted: false, data: sound_stats() },
                Hit { id: 11, age: 0, trusted: true, data: unsound_stats },
                Hit { id: 12, age: STATS_FRESH + 1, trusted: true, data: sound_stats() },
                Hit { id: 13, age: STATS_FRESH, trusted: true, data: sound_stats() },
                Hit { id: 2001, age: 0, trusted: true, data: sound_stats() },
                Hit { id: 14, age: 0, trusted: true, data: sound_stats() },
                Hit { id: 9014, age: 0, trusted: true, data: sound_stats() },
            ],
            names: std::collections::HashMap::from([("alice".into(), 2001)]),
        };

        // unsupported=true must ignore all hits even when valid fresh sound accounts are present.
        let mut unsupported_players = players.clone();
        let unsupported_ans = UrgentAnswer { unsupported: true, ..ans.clone() };
        assert!(apply_urgent(&unsupported_ans, &asked, &mut unsupported_players, Options::default()).is_empty());
        assert_eq!(unsupported_players[3].status, Status::Unavailable);

        let filled = apply_urgent(&ans, &asked, &mut players, Options::default());
        assert_eq!(filled, vec![(3, STATS_FRESH)]);
        assert_eq!(players[0].status, Status::Unavailable);
        assert_eq!(players[1].status, Status::Unavailable);
        assert_eq!(players[2].status, Status::Unavailable);
        assert_eq!(players[3].status, Status::Ready);
        assert_eq!((players[4].status, players[4].account_id.as_deref()), (Status::Unavailable, Some("9001")));
        assert_eq!((players[5].status, players[5].account_id.as_deref()), (Status::Unavailable, Some("9014")));
    }

    #[tokio::test]
    async fn corrupted_relay_key_file_is_ignored_and_replaced() {
        for (tag, bad) in [
            ("nul", "1.bad\0key".to_string()),
            ("space", "1.bad key".to_string()),
            ("long", format!("1.{}", "a".repeat(MOST_KEY))),
        ] {
            let (addr, srv) = stand_in(vec![
                ("200 OK", r#"{"seed":"0.abc","bits":0}"#.into(), Duration::ZERO),
                ("200 OK", r#"{"key":"2.good"}"#.into(), Duration::ZERO),
            ])
            .await;
            let (relay, dir) = relay_at(addr, &format!("bad-key-file-{tag}"));
            std::fs::write(dir.join(KEY_FILE), &bad).unwrap();
            assert_eq!(relay.key().await.unwrap(), "2.good", "{tag}");
            assert_eq!(std::fs::read_to_string(dir.join(KEY_FILE)).unwrap(), "2.good");
            srv.await.unwrap();
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[tokio::test]
    async fn put_bytes_stops_after_non_connect_error_and_falls_back_on_connect_error() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let s_addr = silent.local_addr().unwrap();
        let held = tokio::spawn(async move {
            let mut open = Vec::new();
            while let Ok((s, _)) = silent.accept().await {
                open.push(s);
            }
        });
        let hits = Arc::new(AtomicUsize::new(0));
        let second = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let other = second.local_addr().unwrap();
        let counted = hits.clone();
        let srv = tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            while let Ok((mut s, _)) = second.accept().await {
                counted.fetch_add(1, Ordering::Relaxed);
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf).await;
                let _ = s.write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
            }
        });

        let (_, dir) = relay_at(s_addr, "put-non-connect");
        std::fs::write(dir.join(PLACE_FILE), serde_json::to_vec(&Place { urls: vec![format!("http://{s_addr}"), format!("http://{other}")], ca: String::new(), issued: 1, public: false }).unwrap()).unwrap();
        let relay = Relay::new_plain_for_test(&dir).unwrap();
        assert!(relay.put_bytes("/v1/pack", "fp", 1, vec![1, 2, 3], Duration::from_millis(200)).await.is_err());
        assert_eq!(hits.load(Ordering::Relaxed), 0, "must not resend pack after timeout");

        // Connect error (closed port) still falls back to second address.
        let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap();
        std::fs::write(dir.join(PLACE_FILE), serde_json::to_vec(&Place { urls: vec![format!("http://{closed}"), format!("http://{other}")], ca: String::new(), issued: 1, public: false }).unwrap()).unwrap();
        let relay = Relay::new_plain_for_test(&dir).unwrap();
        let (status, _) = relay.put_bytes("/v1/pack", "fp", 1, vec![1, 2, 3], Duration::from_secs(5)).await.unwrap();
        assert_eq!(status, 204);
        assert_eq!(hits.load(Ordering::Relaxed), 1);

        held.abort();
        srv.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn feedback_r3_1_cap_429_is_server_not_quota() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let bodies = [r#"{"error":"cap"}"#, r#"{"error":"quota"}"#];
            for body in bodies {
                let Ok((mut s, _)) = listener.accept().await else { break };
                let mut buf = vec![0u8; 4096];
                let _ = s.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 429 Too Many Requests\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes()).await;
            }
        });

        let dir = std::env::temp_dir().join(format!("radar-relay-fb-r3-1-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(PLACE_FILE), serde_json::to_vec(&Place { urls: vec![format!("http://{addr}")], ca: String::new(), issued: 1, public: false }).unwrap()).unwrap();
        std::fs::write(dir.join(KEY_FILE), "1.valid\n").unwrap();
        let relay = Relay::new_plain_for_test(&dir).unwrap();

        assert_eq!(relay.post_feedback_bytes(vec![b'a'; 12], vec![b'b'; 20]).await, FeedbackSend::Server(429));
        assert_eq!(relay.post_feedback_bytes(vec![b'a'; 12], vec![b'b'; 20]).await, FeedbackSend::Quota);

        srv.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    #[ignore = "release gate p20-3"]
    async fn audit_p20_three_pack_errors_leave_lookup_available() {
        let (addr, srv) = stand_in(vec![("503 Busy", String::new(), Duration::ZERO); 4]).await;
        let (relay, dir) = relay_at(addr, "pack-only-rest");
        for _ in 0..3 {
            assert_eq!(relay.put_bytes("/v1/pack", "fp", 1, vec![], Duration::from_secs(5)).await.unwrap().0, 503);
        }
        assert!(!relay.resting() && relay.pack_resting());
        assert!(relay.put_bytes("/v1/pack", "fp", 1, vec![], Duration::from_secs(5)).await.is_err());
        relay.lookup(Region::Asia, vec![42], vec![], vec![], 0).await;
        assert_eq!(srv.await.unwrap()[3].0, "/v1/lookup");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    #[ignore = "release gate p20-11"]
    async fn audit_p20_lookup_rest_does_not_block_packs_but_refusal_blocks_both() {
        let (addr, srv) = stand_in(vec![("503 Busy", String::new(), Duration::ZERO), ("403 Forbidden", String::new(), Duration::ZERO)]).await;
        let (relay, dir) = relay_at(addr, "lookup-only-rest");
        let put = || relay.put_bytes("/v1/pack", "fp", 1, vec![], Duration::from_secs(5));
        assert_eq!(put().await.unwrap().0, 503);
        relay.outcome(&Ok(()));
        assert_eq!(relay.pack_fails.load(Relaxed), 1);
        for _ in 0..3 {
            relay.outcome::<()>(&Err(anyhow::anyhow!("offline")));
        }
        assert!(relay.resting() && !relay.pack_resting());
        assert_eq!(put().await.unwrap().0, 403);
        assert!(relay.resting() && relay.pack_resting());
        srv.await.unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn put_bytes_401_reregisters_and_403_rests_immediately() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        async fn stand_in_raw(answers: Vec<(&'static str, &'static str)>) -> (std::net::SocketAddr, tokio::task::JoinHandle<Vec<(String, Vec<u8>)>>) {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let srv = tokio::spawn(async move {
                let mut got = Vec::new();
                for (status, body) in answers {
                    let (mut s, _) = listener.accept().await.unwrap();
                    let mut req = Vec::new();
                    let mut buf = [0u8; 4096];
                    let head_end = loop {
                        let n = s.read(&mut buf).await.unwrap();
                        req.extend_from_slice(&buf[..n]);
                        if let Some(at) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                            break at + 4;
                        }
                    };
                    let head = String::from_utf8_lossy(&req[..head_end]).to_ascii_lowercase();
                    let len: usize = head.lines().find_map(|l| l.strip_prefix("content-length:")).map_or(0, |v| v.trim().parse().unwrap());
                    while req.len() < head_end + len {
                        let n = s.read(&mut buf).await.unwrap();
                        req.extend_from_slice(&buf[..n]);
                    }
                    let path = head.lines().next().and_then(|l| l.split_whitespace().nth(1)).unwrap_or("").to_string();
                    got.push((path, req[head_end..head_end + len].to_vec()));
                    let reply = format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                    s.write_all(reply.as_bytes()).await.unwrap();
                }
                got
            });
            (addr, srv)
        }

        // 1. 401 -> forgets old key, registers once, retries /v1/pack with new key and succeeds.
        let (addr, srv) = stand_in_raw(vec![
            ("401 Unauthorized", ""),
            ("200 OK", r#"{"seed":"0.abc","bits":0}"#),
            ("200 OK", r#"{"key":"2.new"}"#),
            ("204 No Content", ""),
        ])
        .await;
        let (relay, dir) = relay_at(addr, "put-401");
        let (status, again) = relay.put_bytes("/v1/pack", "fp", 1, vec![1, 2, 3], Duration::from_secs(5)).await.unwrap();
        assert_eq!((status, again), (204, false));
        assert_eq!(std::fs::read_to_string(dir.join(KEY_FILE)).unwrap(), "2.new");
        assert!(!relay.resting());
        assert_eq!(relay.fails.load(Relaxed), 0);
        let reqs = srv.await.unwrap();
        assert_eq!(reqs.iter().map(|(p, _)| p.as_str()).collect::<Vec<_>>(), ["/v1/pack", "/v1/challenge", "/v1/hello", "/v1/pack"]);
        let _ = std::fs::remove_dir_all(&dir);

        // 2. Single 403 immediately sets resting() == true.
        let (addr, srv) = stand_in_raw(vec![("403 Forbidden", "")]).await;
        let (relay, dir) = relay_at(addr, "put-403");
        let (status, again) = relay.put_bytes("/v1/pack", "fp", 1, vec![1, 2, 3], Duration::from_secs(5)).await.unwrap();
        assert_eq!((status, again), (403, false));
        assert!(relay.resting(), "first 403 on put_bytes must immediately rest");
        srv.await.unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn work_skips_when_resting_and_runs_newest_task_with_its_own_region() {
        let (addr, srv) = stand_in(vec![("204 No Content", String::new(), Duration::ZERO)]).await;
        let (relay, dir) = relay_at(addr, "work-region");
        let relay = Arc::new(relay);
        {
            let mut q = relay.tasks.lock().unwrap();
            q.push_back(serde_json::from_value(task(1, "asia", "stats")).unwrap());
            q.push_back(serde_json::from_value(task(2, "eu", "stats")).unwrap());
        }
        // While resting, work() does not pop any task.
        relay.rest();
        relay.work().await;
        assert_eq!(relay.tasks.lock().unwrap().len(), 2);

        // Once awake, work_with pops the newest task (id 2, eu), sets checking=true, queries EU vortex, and reports it.
        relay.rest_until.store(0, Relaxed);
        let asked = Arc::new(Mutex::new(Vec::<(String, bool)>::new()));
        let seen = asked.clone();
        let relay_chk = relay.clone();
        let mut vortex = crate::api::Http::new(crate::api::ApiConfig::vortex()).unwrap();
        vortex.answer = Some(Arc::new(move |url: &str| {
            seen.lock().unwrap().push((url.to_string(), relay_chk.checking.load(Relaxed)));
            (Duration::ZERO, Some(serde_json::json!({"status": "ok", "data": {"1002": {"statistics": {"pvp": {"battles_count": 10, "wins": 5}}}}})))
        }));
        relay.work_with(|| Ok(vortex)).await;
        assert!(!relay.checking.load(Relaxed));
        assert_eq!(relay.tasks.lock().unwrap().len(), 1);
        assert_eq!(relay.tasks.lock().unwrap()[0].id, 1);
        assert_eq!(*asked.lock().unwrap(), vec![(format!("{}1002/", crate::api::vortex_base(Region::Eu)), true)]);
        let got = srv.await.unwrap();
        let rep: serde_json::Value = serde_json::from_slice(&got[0].1).unwrap();
        assert_eq!(rep["task"], 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn lookup_and_urgent_truncate_ids_to_most_ids() {
        let (addr, srv) = stand_in(vec![
            ("204 No Content", String::new(), Duration::ZERO),
            ("200 OK", r#"{"unsupported":false,"accounts":[],"names":{}}"#.into(), Duration::ZERO),
        ])
        .await;
        let (relay, dir) = relay_at(addr, "most-ids");
        let ids: Vec<u64> = (1..=100).collect();
        let _ = relay.lookup(Region::Asia, ids.clone(), ids.clone(), ids, 0).await;
        let up: Vec<UrgentPlayer> = (1..=100).map(|id| UrgentPlayer { id: Some(id), name: None, reason: "timeout".into() }).collect();
        let _ = relay.urgent_within(Region::Asia, up, Duration::from_secs(5)).await;
        let got = srv.await.unwrap();
        let lookup_q: serde_json::Value = serde_json::from_slice(&got[0].1).unwrap();
        assert_eq!(lookup_q["accounts"].as_array().unwrap().len(), MOST_IDS);
        assert_eq!(lookup_q["clans_of"].as_array().unwrap().len(), MOST_IDS);
        assert_eq!(lookup_q["ladders"].as_array().unwrap().len(), MOST_IDS);
        let urgent_q: serde_json::Value = serde_json::from_slice(&got[1].1).unwrap();
        assert_eq!(urgent_q["players"].as_array().unwrap().len(), MOST_IDS);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn body_capped_enforces_limit_on_urgent_registration_and_gzip_bombs() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let huge = format!(r#"{{"unsupported":false,"accounts":[],"names":{{"x":1}},"pad":"{}"}}"#, "x".repeat(MAX_BODY));
        let (addr, srv) = stand_in(vec![
            ("200 OK", huge.clone(), Duration::ZERO),
            ("200 OK", format!(r#"{{"seed":"{}","bits":0}}"#, "s".repeat(MAX_BODY)), Duration::ZERO),
            ("200 OK", r#"{"seed":"0.abc","bits":0}"#.into(), Duration::ZERO),
            ("200 OK", format!(r#"{{"key":"1.{}"}}"#, "a".repeat(MAX_BODY)), Duration::ZERO),
        ])
        .await;
        let (relay, dir) = relay_at(addr, "body-caps");
        // 1. /v1/urgent over MAX_BODY -> Failed
        assert!(matches!(relay.urgent_within(Region::Asia, vec![UrgentPlayer { id: Some(12), name: None, reason: "timeout".into() }], Duration::from_secs(5)).await, UrgentOutcome::Failed));
        // 2. /v1/challenge over MAX_BODY -> Err
        std::fs::remove_file(dir.join(KEY_FILE)).unwrap();
        *relay.key.lock().await = None;
        assert!(relay.key().await.is_err());
        // 3. /v1/hello over MAX_BODY -> Err
        *relay.registered.lock().unwrap() = None;
        assert!(relay.key().await.is_err());
        srv.await.unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        // 4. Small gzip bomb expanding past MAX_BODY on /v1/lookup is dropped cleanly.
        let bomb = gzip(&vec![b' '; MAX_BODY + 4096]).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let b_addr = listener.local_addr().unwrap();
        let b_srv = tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = s.read(&mut buf).await;
            let head = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", bomb.len());
            let _ = s.write_all(head.as_bytes()).await;
            let _ = s.write_all(&bomb).await;
        });
        let (relay, dir) = relay_at(b_addr, "gzip-bomb");
        assert!(relay.lookup(Region::Asia, vec![7], vec![], vec![], 0).await.is_none());
        b_srv.await.unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn unsound_vortex_shapes() -> [(u64, Stats); 3] {
        // Real Vortex shapes from crates/radar-relay/src/api_tests.rs:2452-2479; after 4c884bf relaxed
        // check::sound for DAMAGE_CAP and FRAG_EXTRA, s1 and s3 sit just past sums_fit's tolerance while
        // remaining structurally plausible.
        let s1 = Stats {
            account: Account {
                pvp: Combat { battles: 90_000, wins: 48_000, damage: 3_000_000_000, frags: 70_000, survived: 35_000 },
                ..Default::default()
            },
            ships: Ships::from([
                ("1001".into(), Combat { battles: 50_000, wins: 27_000, damage: 2_000_000_000, frags: 40_000, survived: 20_000 }),
                ("1002".into(), Combat { battles: 40_000, wins: 21_000, damage: 2_505_032_952, frags: 30_000, survived: 15_000 }),
            ]),
        };
        let s2 = Stats {
            account: Account {
                pvp: Combat { battles: 500, wins: 280, damage: 25_000_000, frags: 450, survived: 200 },
                ..Default::default()
            },
            ships: Ships::from([("1001".into(), Combat { battles: 475, wins: 266, damage: 24_018_087, frags: 419, survived: 189 })]),
        };
        let s3 = Stats {
            account: Account {
                pvp: Combat { battles: 200, wins: 110, damage: 10_000_000, frags: 150, survived: 80 },
                ..Default::default()
            },
            ships: Ships::from([("1001".into(), Combat { battles: 200, wins: 110, damage: 10_000_000, frags: 175, survived: 80 })]),
        };
        for (id, s) in [(2_008_067_362, &s1), (2_008_511_299, &s2), (2_004_813_661, &s3)] {
            assert!(!relay_proto::check::sound(s), "{id} should fail check::sound");
        }
        [(2_008_067_362, s1), (2_008_511_299, s2), (2_004_813_661, s3)]
    }

    #[test]
    fn row_copies_no_ships_for_hidden_account() {
        let stats = Stats {
            account: Account { hidden: true, ..Default::default() },
            ships: Ships::from([("1".into(), Combat { battles: 10, ..Default::default() })]),
        };
        let r = row("Hidden", 7, &stats, Options::default());
        assert_eq!(r.status, Status::Hidden);
        assert!(r.ships.is_empty());
    }

    #[test]
    fn round_accepts_trusted_unsound_vortex_shapes_and_rejects_untrusted_or_impossible() {
        let shapes = unsound_vortex_shapes();
        let mk_player = |name: &str, id: u64| {
            let mut p = RawPlayer::new(name);
            p.account_id = Some(id.to_string());
            p
        };

        // 1. All 3 real shapes with trusted: true, age: 0 -> accepted in fresh; plus one with age > STATS_FRESH in shown.
        let mut players: Vec<RawPlayer> = shapes.iter().enumerate().map(|(i, (id, _))| mk_player(&format!("T{i}"), *id)).collect();
        let shown_id = 3_000_000_001u64;
        players.push(mk_player("TShown", shown_id));
        let mut accounts: Vec<Hit<Stats>> = shapes.iter().map(|(id, s)| Hit { id: *id, age: 0, trusted: true, data: s.clone() }).collect();
        accounts.push(Hit { id: shown_id, age: STATS_FRESH + 1, trusted: true, data: shapes[0].1.clone() });
        let got = round(&Answer { accounts, ..Default::default() }, &players, Options::default());
        assert_eq!(got.fresh.iter().map(|(i, ..)| *i).collect::<Vec<_>>(), vec![0, 1, 2]);
        assert_eq!(got.shown.iter().map(|(i, _)| *i).collect::<Vec<_>>(), vec![3]);

        // 2. All 3 real shapes with trusted: false, age: 0 -> all rejected.
        let untrusted_players: Vec<RawPlayer> = shapes.iter().enumerate().map(|(i, (id, _))| mk_player(&format!("U{i}"), *id)).collect();
        let untrusted_accounts: Vec<Hit<Stats>> = shapes.iter().map(|(id, s)| Hit { id: *id, age: 0, trusted: false, data: s.clone() }).collect();
        let got_untrusted = round(&Answer { accounts: untrusted_accounts, ..Default::default() }, &untrusted_players, Options::default());
        assert!(got_untrusted.fresh.is_empty() && got_untrusted.shown.is_empty());

        // 3. Valid edge cases with trusted: true -> accepted.
        let valid_hidden = Stats {
            account: Account { hidden: true, deep: Some(DeepStats { created_at: Some(123), has_pvp: false, ..Default::default() }), ..Default::default() },
            ships: Ships::new(),
        };
        let valid_zero = Stats { account: Account::default(), ships: Ships::new() };
        let edge_players = vec![mk_player("HiddenOk", 4_001), mk_player("ZeroOk", 4_002)];
        let edge_ans = Answer {
            accounts: vec![
                Hit { id: 4_001, age: 0, trusted: true, data: valid_hidden },
                Hit { id: 4_002, age: 0, trusted: true, data: valid_zero },
            ],
            ..Default::default()
        };
        let got_edge = round(&edge_ans, &edge_players, Options::default());
        assert_eq!(got_edge.fresh.iter().map(|(i, ..)| *i).collect::<Vec<_>>(), vec![0, 1]);

        // 4. Impossible cases with trusted: true -> all rejected.
        let base_c = Combat { battles: 20, wins: 10, damage: 1_000_000, frags: 15, survived: 8 };
        let base_open = || Stats { account: Account { pvp: base_c, ..Default::default() }, ships: Ships::from([("1001".into(), base_c)]) };
        let impossible: Vec<(&str, Stats)> = vec![
            ("pvp wins > battles", { let mut s = base_open(); s.account.pvp.wins = 21; s }),
            ("solo wins > battles", { let mut s = base_open(); s.account.solo = Combat { battles: 5, wins: 6, ..Default::default() }; s }),
            ("ship wins > battles", { let mut s = base_open(); s.ships.get_mut("1001").unwrap().wins = 21; s }),
            ("pvp survived > battles", { let mut s = base_open(); s.account.pvp.survived = 21; s }),
            ("ship survived > battles", { let mut s = base_open(); s.ships.get_mut("1001").unwrap().survived = 21; s }),
            ("pvp damage > cap", { let mut s = base_open(); s.account.pvp.damage = 20 * 700_000 + 1; s }),
            ("ship damage > cap", { let mut s = base_open(); s.ships.get_mut("1001").unwrap().damage = 20 * 700_000 + 1; s }),
            ("pvp frags > cap", { let mut s = base_open(); s.account.pvp.frags = 20 * 12 + 1; s }),
            ("ship frags > cap", { let mut s = base_open(); s.ships.get_mut("1001").unwrap().frags = 20 * 12 + 1; s }),
            ("solo.battles > pvp.battles", { let mut s = base_open(); s.account.solo.battles = 21; s }),
            ("pvp.battles > 0 with empty ships", { let mut s = base_open(); s.ships.clear(); s }),
            ("hidden with ships", Stats { account: Account { hidden: true, ..Default::default() }, ships: Ships::from([("1001".into(), base_c)]) }),
            ("hidden with pvp", Stats { account: Account { hidden: true, pvp: base_c, ..Default::default() }, ships: Ships::new() }),
            ("hidden with solo", Stats { account: Account { hidden: true, solo: base_c, ..Default::default() }, ships: Ships::new() }),
            ("hidden with base_xp", Stats { account: Account { hidden: true, base_xp: Some(1), ..Default::default() }, ships: Ships::new() }),
            ("hidden with deep has_pvp", Stats { account: Account { hidden: true, deep: Some(DeepStats { has_pvp: true, ..Default::default() }), ..Default::default() }, ships: Ships::new() }),
            ("non-digit ship key", Stats { account: Account { pvp: base_c, ..Default::default() }, ships: Ships::from([("12a".into(), base_c)]) }),
            ("empty ship key", Stats { account: Account { pvp: base_c, ..Default::default() }, ships: Ships::from([("".into(), base_c)]) }),
            ("zero-battle ship", { let mut s = base_open(); s.ships.insert("1002".into(), Combat::default()); s }),
            ("ship damage u64 overflow", {
                let b0 = u64::MAX / 700_000 + 1;
                Stats {
                    account: Account { pvp: Combat { battles: b0 + 10, wins: 10, damage: 200_000, frags: 10, survived: 0 }, ..Default::default() },
                    ships: Ships::from([
                        ("1001".into(), Combat { battles: b0, wins: 5, damage: u64::MAX, frags: 5, survived: 0 }),
                        ("1002".into(), Combat { battles: 10, wins: 5, damage: 200_001, frags: 5, survived: 0 }),
                    ]),
                }
            }),
            ("ship battles u64 overflow", Stats {
                account: Account { pvp: Combat { battles: 1, ..Default::default() }, ..Default::default() },
                ships: Ships::from([
                    ("1001".into(), Combat { battles: u64::MAX, ..Default::default() }),
                    ("1002".into(), Combat { battles: 1, ..Default::default() }),
                ]),
            }),
            ("deep div2_wins > div2_battles", { let mut s = base_open(); s.account.deep = Some(DeepStats { has_pvp: true, pvp_battles: 20, div2_battles: 5, div2_wins: 6, ..Default::default() }); s }),
            ("deep div3_wins > div3_battles", { let mut s = base_open(); s.account.deep = Some(DeepStats { has_pvp: true, pvp_battles: 20, div3_battles: 5, div3_wins: 6, ..Default::default() }); s }),
            ("deep rank_wins > rank_battles", { let mut s = base_open(); s.account.deep = Some(DeepStats { has_pvp: true, pvp_battles: 20, rank_battles: 5, rank_wins: 6, ..Default::default() }); s }),
            ("deep club_wins > club_battles", { let mut s = base_open(); s.account.deep = Some(DeepStats { has_pvp: true, pvp_battles: 20, club_battles: 5, club_wins: 6, ..Default::default() }); s }),
        ];
        for (label, stats) in impossible {
            let p = [mk_player("Bad", 5_000)];
            let ans = Answer { accounts: vec![Hit { id: 5_000, age: 0, trusted: true, data: stats }], ..Default::default() };
            let res = round(&ans, &p, Options::default());
            assert!(res.fresh.is_empty() && res.shown.is_empty(), "{label} must be rejected by round");
        }
    }

    #[test]
    fn apply_urgent_accepts_trusted_unsound_vortex_shapes_and_rejects_untrusted_or_impossible() {
        let shapes = unsound_vortex_shapes();
        let mk_missing = |name: &str, id: u64| {
            let mut p = RawPlayer::new(name);
            p.account_id = Some(id.to_string());
            p.status = Status::Unavailable;
            p
        };

        // 1. All 3 real shapes with trusted: true, age: 0 -> all 3 filled.
        let mut players: Vec<RawPlayer> = shapes.iter().enumerate().map(|(i, (id, _))| mk_missing(&format!("T{i}"), *id)).collect();
        let asked = urgent_players(Region::Asia, &players);
        let ans = UrgentAnswer {
            unsupported: false,
            accounts: shapes.iter().map(|(id, s)| Hit { id: *id, age: 0, trusted: true, data: s.clone() }).collect(),
            names: Default::default(),
        };
        let filled = apply_urgent(&ans, &asked, &mut players, Options::default());
        assert_eq!(filled, vec![(0, 0), (1, 0), (2, 0)]);
        for (p, (_, s)) in players.iter().zip(&shapes) {
            assert_eq!(p.status, Status::Ready);
            assert_eq!(p.overall, s.account.pvp);
            assert_eq!(p.ships, s.ships);
        }

        // 2. All 3 real shapes with trusted: false, age: 0 -> all rejected.
        let mut untrusted_players: Vec<RawPlayer> = shapes.iter().enumerate().map(|(i, (id, _))| mk_missing(&format!("U{i}"), *id)).collect();
        let untrusted_asked = urgent_players(Region::Asia, &untrusted_players);
        let untrusted_ans = UrgentAnswer {
            unsupported: false,
            accounts: shapes.iter().map(|(id, s)| Hit { id: *id, age: 0, trusted: false, data: s.clone() }).collect(),
            names: Default::default(),
        };
        assert!(apply_urgent(&untrusted_ans, &untrusted_asked, &mut untrusted_players, Options::default()).is_empty());
        assert!(untrusted_players.iter().all(|p| p.status == Status::Unavailable));

        // 3. Impossible cases with trusted: true, age: 0 -> all rejected.
        let base_c = Combat { battles: 20, wins: 10, damage: 1_000_000, frags: 15, survived: 8 };
        let base_open = || Stats { account: Account { pvp: base_c, ..Default::default() }, ships: Ships::from([("1001".into(), base_c)]) };
        let b0 = u64::MAX / 700_000 + 1;
        let impossible: Vec<(&str, Stats)> = vec![
            ("wins > battles", { let mut s = base_open(); s.account.pvp.wins = 21; s }),
            ("hidden with ships", Stats { account: Account { hidden: true, ..Default::default() }, ships: Ships::from([("1001".into(), base_c)]) }),
            ("non-digit ship key", Stats { account: Account { pvp: base_c, ..Default::default() }, ships: Ships::from([("bad_key".into(), base_c)]) }),
            ("u64 sum overflow", Stats {
                account: Account { pvp: Combat { battles: b0 + 10, wins: 10, damage: 200_000, frags: 10, survived: 0 }, ..Default::default() },
                ships: Ships::from([
                    ("1001".into(), Combat { battles: b0, wins: 5, damage: u64::MAX, frags: 5, survived: 0 }),
                    ("1002".into(), Combat { battles: 10, wins: 5, damage: 200_001, frags: 5, survived: 0 }),
                ]),
            }),
            ("pvp.battles > 0 with empty ships", { let mut s = base_open(); s.ships.clear(); s }),
            ("deep div2_wins > div2_battles", { let mut s = base_open(); s.account.deep = Some(DeepStats { has_pvp: true, pvp_battles: 20, div2_battles: 5, div2_wins: 6, ..Default::default() }); s }),
        ];
        for (label, stats) in impossible {
            let mut p = vec![mk_missing("Bad", 6_000)];
            let ask = urgent_players(Region::Asia, &p);
            let bad_ans = UrgentAnswer {
                unsupported: false,
                accounts: vec![Hit { id: 6_000, age: 0, trusted: true, data: stats }],
                names: Default::default(),
            };
            assert!(apply_urgent(&bad_ans, &ask, &mut p, Options::default()).is_empty(), "{label} must be rejected by apply_urgent");
            assert_eq!(p[0].status, Status::Unavailable, "{label}");
        }
    }

    #[test]
    fn audit_s18_c4_plausible_stats_rejects_mismatched_open_deep_pvp() {
        let base_c = Combat { battles: 20, wins: 10, damage: 1_000_000, frags: 15, survived: 8 };
        let base_open = || Stats {
            account: Account { pvp: base_c, ..Default::default() },
            ships: Ships::from([("1001".into(), base_c)]),
        };
        let mk_player = |name: &str, id: u64| {
            let mut p = RawPlayer::new(name);
            p.account_id = Some(id.to_string());
            p
        };

        let cases = [
            (
                "zeroed pvp with non-zero deep.pvp_battles",
                Stats {
                    account: Account {
                        pvp: Combat::default(),
                        deep: Some(DeepStats { has_pvp: true, pvp_battles: 5000, ..Default::default() }),
                        ..Default::default()
                    },
                    ships: Ships::from([("1001".into(), base_c)]),
                },
            ),
            (
                "open account with has_pvp=false and huge pvp_battles",
                {
                    let mut s = base_open();
                    s.account.deep = Some(DeepStats { has_pvp: false, pvp_battles: u64::MAX, ..Default::default() });
                    s
                },
            ),
            (
                "open account with has_pvp=false and matching battles",
                {
                    let mut s = base_open();
                    s.account.deep = Some(DeepStats { has_pvp: false, pvp_battles: 20, ..Default::default() });
                    s
                },
            ),
            (
                "open account with mismatched pvp_battles",
                {
                    let mut s = base_open();
                    s.account.deep = Some(DeepStats { has_pvp: true, pvp_battles: 21, ..Default::default() });
                    s
                },
            ),
        ];

        for (label, stats) in cases {
            assert!(!plausible_stats(&stats), "{label} must fail plausible_stats");
            let p = [mk_player("Bad", 5_100)];
            let ans = Answer { accounts: vec![Hit { id: 5_100, age: 0, trusted: true, data: stats }], ..Default::default() };
            let got = round(&ans, &p, Options::default());
            assert!(got.fresh.is_empty() && got.shown.is_empty(), "{label} must be rejected by round");
        }

        let mut ok = base_open();
        ok.account.deep = Some(DeepStats { has_pvp: true, pvp_battles: 20, ..Default::default() });
        assert!(plausible_stats(&ok));
    }

    #[test]
    fn plausible_caps_match_relay_proto_sound() {
        let one = |damage: u64, frags: u64| {
            let c = Combat { battles: 1, wins: 1, damage, frags, survived: 1 };
            Stats { account: Account { pvp: c, ..Default::default() }, ships: Ships::from([("1001".into(), c)]) }
        };
        assert!(relay_proto::check::sound(&one(MOST_DAMAGE, 0)));
        assert!(plausible_stats(&one(MOST_DAMAGE, 0)));
        assert!(!relay_proto::check::sound(&one(MOST_DAMAGE + 1, 0)));
        assert!(!plausible_stats(&one(MOST_DAMAGE + 1, 0)));

        assert!(relay_proto::check::sound(&one(0, MOST_FRAGS)));
        assert!(plausible_stats(&one(0, MOST_FRAGS)));
        assert!(!relay_proto::check::sound(&one(0, MOST_FRAGS + 1)));
        assert!(!plausible_stats(&one(0, MOST_FRAGS + 1)));
    }

    #[tokio::test]
    async fn urgent_429_bare_header_and_clamping() {
        let (addr, srv) = stand_in(vec![
            ("429 Too Many Requests", String::new(), Duration::ZERO),
            ("429 Too Many Requests\r\nRetry-After: 120", String::new(), Duration::ZERO),
            ("429 Too Many Requests", r#"{"retry_after":0}"#.into(), Duration::ZERO),
            ("429 Too Many Requests", r#"{"retry_after":999999}"#.into(), Duration::ZERO),
            ("429 Too Many Requests\r\nRetry-After: 0", String::new(), Duration::ZERO),
            ("429 Too Many Requests\r\nRetry-After: 999999", String::new(), Duration::ZERO),
        ])
        .await;
        let (relay, dir) = relay_at(addr, "urgent-429-cases");
        let req = || vec![UrgentPlayer { id: Some(12), name: None, reason: "timeout".into() }];

        // 1. Bare 429 (empty body, no Retry-After): fails without consuming the 15-minute window
        assert!(matches!(relay.urgent_within(Region::Asia, req(), Duration::from_secs(5)).await, UrgentOutcome::Failed));
        assert_eq!(relay.urgent_wait(), 0);
        assert!(!relay.resting());

        // 2. Retry-After header without body (called immediately without resetting urgent_until to prove bare 429 left it 0)
        match relay.urgent_within(Region::Asia, req(), Duration::from_secs(5)).await {
            UrgentOutcome::Limited(w) => assert_eq!(w, 120),
            other => panic!("expected Limited(120), got {other:?}"),
        }
        assert!(relay.urgent_wait() > 100 && relay.urgent_wait() <= 120);
        assert!(!relay.resting());

        // 3. Body retry_after=0 is clamped to 1
        relay.urgent_slot(Region::Asia).store(0, Relaxed);
        match relay.urgent_within(Region::Asia, req(), Duration::from_secs(5)).await {
            UrgentOutcome::Limited(w) => assert_eq!(w, 1),
            other => panic!("expected Limited(1) for body 0, got {other:?}"),
        }
        assert!(relay.urgent_wait() <= 1);

        // 4. Body retry_after=999999 is clamped to URGENT_WINDOW
        relay.urgent_slot(Region::Asia).store(0, Relaxed);
        match relay.urgent_within(Region::Asia, req(), Duration::from_secs(5)).await {
            UrgentOutcome::Limited(w) => assert_eq!(w, URGENT_WINDOW),
            other => panic!("expected Limited(URGENT_WINDOW) for body huge, got {other:?}"),
        }
        assert!(relay.urgent_wait() > URGENT_WINDOW - 5 && relay.urgent_wait() <= URGENT_WINDOW);

        // 5. Header Retry-After=0 is clamped to 1
        relay.urgent_slot(Region::Asia).store(0, Relaxed);
        match relay.urgent_within(Region::Asia, req(), Duration::from_secs(5)).await {
            UrgentOutcome::Limited(w) => assert_eq!(w, 1),
            other => panic!("expected Limited(1) for header 0, got {other:?}"),
        }
        assert!(relay.urgent_wait() <= 1);

        // 6. Header Retry-After=999999 is clamped to URGENT_WINDOW
        relay.urgent_slot(Region::Asia).store(0, Relaxed);
        match relay.urgent_within(Region::Asia, req(), Duration::from_secs(5)).await {
            UrgentOutcome::Limited(w) => assert_eq!(w, URGENT_WINDOW),
            other => panic!("expected Limited(URGENT_WINDOW) for header huge, got {other:?}"),
        }
        assert!(relay.urgent_wait() > URGENT_WINDOW - 5 && relay.urgent_wait() <= URGENT_WINDOW);

        srv.await.unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn trusted_acceptance_is_superset_of_check_sound_for_empty_ships() {
        let mk_empty_ships = |battles: u64, wins: u64, damage: u64, frags: u64, survived: u64| Stats {
            account: Account {
                pvp: Combat { battles, wins, damage, frags, survived },
                ..Default::default()
            },
            ships: Ships::new(),
        };

        // 0 battles + empty ships is accepted by both untrusted and trusted paths.
        let zero = mk_empty_ships(0, 0, 0, 0, 0);
        assert!(relay_proto::check::sound(&zero));
        assert!(plausible_stats(&zero));
        assert!(accept_hit(&Hit { id: 2000, age: 0, trusted: false, data: zero.clone() }));
        assert!(accept_hit(&Hit { id: 2000, age: 0, trusted: true, data: zero.clone() }));
        let mut p0 = RawPlayer::new("Zero");
        p0.account_id = Some("2000".into());
        let r0 = round(&Answer { accounts: vec![Hit { id: 2000, age: 0, trusted: true, data: zero.clone() }], ..Default::default() }, std::slice::from_ref(&p0), Options::default());
        assert_eq!(r0.fresh.len(), 1);
        let mut m0 = vec![{
            let mut m = RawPlayer::new("Zero");
            m.account_id = Some("2000".into());
            m.status = Status::Unavailable;
            m
        }];
        let asked0 = urgent_players(Region::Asia, &m0);
        assert_eq!(apply_urgent(&UrgentAnswer { unsupported: false, accounts: vec![Hit { id: 2000, age: 0, trusted: true, data: zero }], names: Default::default() }, &asked0, &mut m0, Options::default()), vec![(0, 0)]);

        // 1..=11 battles with empty ships is rejected by BOTH untrusted check::sound and trusted plausible_stats (r5-server 1.2).
        for (id, battles, wins, damage, frags, survived) in [
            (2001, 1, 1, 30_000, 1, 1),
            (2002, 5, 3, 150_000, 4, 2),
            (2003, 10, 5, 300_000, 8, 4),
            (2004, 11, 5, 330_000, 8, 4),
        ] {
            let stats = mk_empty_ships(battles, wins, damage, frags, survived);
            assert!(!relay_proto::check::sound(&stats), "{id} must fail check::sound");
            assert!(!plausible_stats(&stats), "{id} must fail plausible_stats");
            assert!(!accept_hit(&Hit { id, age: 0, trusted: false, data: stats.clone() }));
            assert!(!accept_hit(&Hit { id, age: 0, trusted: true, data: stats.clone() }));

            let mut p = RawPlayer::new("P");
            p.account_id = Some(id.to_string());
            let r = round(
                &Answer { accounts: vec![Hit { id, age: 0, trusted: true, data: stats.clone() }], ..Default::default() },
                std::slice::from_ref(&p),
                Options::default(),
            );
            assert!(r.fresh.is_empty() && r.shown.is_empty(), "{id} empty-ships hit must be rejected by round");

            let mut missing = vec![{
                let mut m = RawPlayer::new("P");
                m.account_id = Some(id.to_string());
                m.status = Status::Unavailable;
                m
            }];
            let asked = urgent_players(Region::Asia, &missing);
            let ans = UrgentAnswer {
                unsupported: false,
                accounts: vec![Hit { id, age: 0, trusted: true, data: stats }],
                names: Default::default(),
            };
            assert!(apply_urgent(&ans, &asked, &mut missing, Options::default()).is_empty());
            assert_eq!(missing[0].status, Status::Unavailable);
        }

        // Non-empty ships short by <= 10 pass both; short by > 10 fails check::sound yet passes trusted plausible_stats (superset).
        let mk_short = |acct_battles: u64, ship_battles: u64| Stats {
            account: Account { pvp: Combat { battles: acct_battles, wins: 5, damage: 200_000, frags: 5, survived: 3 }, ..Default::default() },
            ships: Ships::from([("1001".into(), Combat { battles: ship_battles, wins: 5, damage: 200_000, frags: 5, survived: 3 })]),
        };
        let short_ok = mk_short(15, 5);
        assert!(relay_proto::check::sound(&short_ok));
        assert!(accept_hit(&Hit { id: 2005, age: 0, trusted: false, data: short_ok.clone() }));
        assert!(accept_hit(&Hit { id: 2005, age: 0, trusted: true, data: short_ok }));

        let short_more = mk_short(25, 5);
        assert!(!relay_proto::check::sound(&short_more));
        assert!(plausible_stats(&short_more));
        assert!(!accept_hit(&Hit { id: 2006, age: 0, trusted: false, data: short_more.clone() }));
        assert!(accept_hit(&Hit { id: 2006, age: 0, trusted: true, data: short_more }));
    }

    #[test]
    fn apply_urgent_and_accept_hit_take_zero_battle_account_from_vortex() {
        let zero_json = serde_json::json!({
            "statistics": {
                "mastery_sign": "…",
                "mark_of_excellence": {"personal": {}, "division": {}}
            },
            "name": "Player_9235170860",
            "created_at": 1_718_576_136.0,
            "activated_at": 1_718_576_136.0,
            "visibility_settings": false
        });
        let account = Account::from_vortex(&zero_json).expect("zero-battle account must parse");
        let stats = Stats { account, ships: Ships::new() };
        let hit = Hit { id: 2_052_264_044, age: 0, trusted: true, data: stats };
        assert!(relay_proto::check::sound(&hit.data));
        assert!(accept_hit(&hit));

        let mut players = vec![{
            let mut p = RawPlayer::new("Player_9235170860");
            p.account_id = Some("2052264044".into());
            p.status = Status::Unavailable;
            p
        }];
        let asked = urgent_players(Region::Asia, &players);
        let ans = UrgentAnswer { unsupported: false, accounts: vec![hit], names: Default::default() };
        let opts = Options { karma: true, yuyuko: false, mode: Mode::Full };
        assert_eq!(apply_urgent(&ans, &asked, &mut players, opts), vec![(0, 0)]);
        assert_eq!(players[0].status, Status::Ready);
        assert_eq!(players[0].overall.battles, 0);
        assert!(players[0].ships.is_empty());
        assert_eq!(players[0].deep.as_ref().and_then(|d| d.created_at), Some(1_718_576_136));
    }

    #[tokio::test]
    async fn urgent_401_with_failed_reregistration_keeps_window_zero() {
        let player = || vec![UrgentPlayer { id: Some(12), name: None, reason: "timeout".into() }];

        // A. 401 when registration cooldown (REST_SECS) blocks re-registration -> Failed and urgent_wait() == 0
        let (addr, srv) = stand_in(vec![("401 Unauthorized", String::new(), Duration::ZERO)]).await;
        let (relay, dir) = relay_at(addr, "urgent-401-cooldown");
        *relay.registered.lock().unwrap() = Some(std::time::Instant::now());
        let out = relay.urgent_within(Region::Asia, player(), Duration::from_secs(5)).await;
        assert!(matches!(out, UrgentOutcome::Failed));
        assert_eq!(relay.urgent_wait(), 0);
        srv.await.unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        // B. 401 when server returns an invalid PoW challenge (bits > MOST_POW_BITS) -> Failed and urgent_wait() == 0
        let (addr, srv) = stand_in(vec![
            ("401 Unauthorized", String::new(), Duration::ZERO),
            ("200 OK", r#"{"seed":"0.abc","bits":99}"#.into(), Duration::ZERO),
        ])
        .await;
        let (relay, dir) = relay_at(addr, "urgent-401-bad-challenge");
        let out = relay.urgent_within(Region::Asia, player(), Duration::from_secs(5)).await;
        assert!(matches!(out, UrgentOutcome::Failed));
        assert_eq!(relay.urgent_wait(), 0);
        srv.await.unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn check_retries_clan_task_with_legacy_found_clan_on_422() {
        let (addr, srv) = stand_in(vec![
            ("422 Unprocessable Entity", String::new(), Duration::ZERO),
            ("204 No Content", String::new(), Duration::ZERO),
        ])
        .await;
        let (relay, dir) = relay_at(addr, "check-clan-422");
        let mut vortex = crate::api::Http::new(crate::api::ApiConfig::vortex()).unwrap();
        vortex.answer = Some(Arc::new(|_| {
            (Duration::ZERO, Some(serde_json::json!({"status": "ok", "data": {"clan_id": 42, "role": "private", "joined_at": 1000, "clan": {"tag": "TAG"}}})))
        }));

        let t: Task = serde_json::from_value(task(7, "asia", "clan")).unwrap();
        relay.check(&vortex, Region::Asia, vec![t]).await;

        let got = srv.await.unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].0, "/v1/report");
        assert_eq!(got[1].0, "/v1/report");
        let first: serde_json::Value = serde_json::from_slice(&got[0].1).unwrap();
        let second: serde_json::Value = serde_json::from_slice(&got[1].1).unwrap();
        assert_eq!(first["task"], 7);
        assert_eq!(first["found"]["clan-full"]["clan_id"], 42);
        assert_eq!(second["task"], 7);
        assert_eq!(second["found"], serde_json::json!({"clan": 42}));
        assert!(!relay.resting());
        assert_eq!(relay.fails.load(Relaxed), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn deadline_timeouts_keep_connect_below_request_timeout() {
        for ms in [10, 100, 2_900, 3_000, 3_050, 3_100, 3_199, 3_200, 3_201, 3_399, 3_400, 3_500, 10_000] {
            let (req_t, conn_opt) = deadline_timeouts(Duration::from_millis(ms));
            let effective_conn = conn_opt.unwrap_or(CONNECT_TIMEOUT);
            assert!(
                effective_conn < req_t,
                "remaining {ms}ms produced connect={effective_conn:?} >= req={req_t:?}"
            );
        }
        // In the (3.0s, 3.2s] bug gap, a shortened connect_timeout must be chosen so reqwest never times out as non-connect.
        for gap_ms in [3_050, 3_100, 3_200] {
            assert!(deadline_timeouts(Duration::from_millis(gap_ms)).1.is_some(), "expected shortened connect_timeout at {gap_ms}ms");
        }
    }

    #[tokio::test]
    async fn lookup_and_check_ignore_zero_account_tasks() {
        let bad_stats = serde_json::json!({"id": 1, "region": "asia", "account": 0, "what": "stats"});
        let bad_clan = serde_json::json!({"id": 2, "region": "asia", "account": 0, "what": "clan"});
        let good_stats = serde_json::json!({"id": 3, "region": "asia", "account": 2001, "what": "stats"});
        let ans_batch = serde_json::json!({
            "accounts": [], "clans_of": [], "ladders": [], "ticket": null,
            "task": null, "tasks": [bad_stats, bad_clan, good_stats]
        })
        .to_string();
        let ans_single = serde_json::json!({
            "accounts": [], "clans_of": [], "ladders": [], "ticket": null,
            "task": bad_stats
        })
        .to_string();
        let (addr, srv) = stand_in(vec![
            ("200 OK", ans_batch, Duration::ZERO),
            ("200 OK", ans_single, Duration::ZERO),
            ("204 No Content", String::new(), Duration::ZERO),
        ])
        .await;
        let (relay, dir) = relay_at(addr, "zero-account-tasks");

        let a = relay.lookup(Region::Asia, vec![7], vec![], vec![], MOST_TASKS).await.unwrap();
        assert_eq!(a.tasks.iter().map(|t| (t.id, t.account)).collect::<Vec<_>>(), vec![(3, 2001)]);

        let a_single = relay.lookup(Region::Asia, vec![7], vec![], vec![], MOST_TASKS).await.unwrap();
        assert!(a_single.task.is_none() && !relay.has_task());

        let mut vortex = crate::api::Http::new(crate::api::ApiConfig::vortex()).unwrap();
        let asked = Arc::new(Mutex::new(Vec::<String>::new()));
        let asked_v = asked.clone();
        vortex.answer = Some(Arc::new(move |url| {
            asked_v.lock().unwrap().push(url.to_string());
            (Duration::ZERO, Some(serde_json::json!({"status": "ok", "data": {"2001": {"statistics": {"pvp": {"battles_count": 5, "wins": 3}}}}})))
        }));
        let batch_tasks: Vec<Task> = serde_json::from_value(serde_json::json!([bad_stats, bad_clan, good_stats])).unwrap();
        relay.check(&vortex, Region::Asia, batch_tasks).await;

        let got = srv.await.unwrap();
        assert_eq!(asked.lock().unwrap().len(), 1);
        assert!(asked.lock().unwrap()[0].contains("/2001/"));
        let reported: serde_json::Value = serde_json::from_slice(&got[2].1).unwrap();
        assert_eq!(reported["task"], 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn round_deduplicates_hits_and_filters_unsound_clans() {
        let mk_stats = |battles: u64| Stats {
            account: Account { pvp: Combat { battles, wins: 1, damage: 50_000, frags: 1, survived: 1 }, ..Default::default() },
            ships: Ships::from([("1001".into(), Combat { battles, wins: 1, damage: 50_000, frags: 1, survived: 1 })]),
        };
        let mut players = vec![
            RawPlayer::new("P1"),
            RawPlayer::new("P2"),
            RawPlayer::new("P3"),
            RawPlayer::new("P4"),
            RawPlayer::new("P5"),
            RawPlayer::new("P6"),
            RawPlayer::new("P7"),
        ];
        for (i, id) in ["2001", "2002", "2003", "2004", "2005", "2006", "2007"].into_iter().enumerate() {
            players[i].account_id = Some(id.into());
        }

        // Duplicate account hits (fresh+shown, shown+fresh, untrusted+fresh) must emit once and prefer fresh trusted;
        // invalid hit before valid hit must not block valid hit; clans_of keeps first valid entry per id.
        let bad_stats = Stats { account: Account { pvp: Combat { battles: 5, wins: 99, ..Default::default() }, ..Default::default() }, ships: Ships::new() };
        let ans = Answer {
            accounts: vec![
                Hit { id: 2001, age: 10, trusted: true, data: mk_stats(10) },
                Hit { id: 2001, age: 20, trusted: true, data: mk_stats(20) },
                Hit { id: 2001, age: STATS_FRESH + 10, trusted: true, data: mk_stats(30) },
                Hit { id: 2002, age: 0, trusted: true, data: bad_stats },
                Hit { id: 2002, age: 5, trusted: true, data: mk_stats(12) },
                Hit { id: 2003, age: 5, trusted: true, data: mk_stats(15) },
                Hit { id: 2004, age: STATS_FRESH + 10, trusted: true, data: mk_stats(41) },
                Hit { id: 2004, age: 5, trusted: true, data: mk_stats(42) },
                Hit { id: 2005, age: STATS_FRESH + 20, trusted: false, data: mk_stats(51) },
                Hit { id: 2005, age: 5, trusted: true, data: mk_stats(52) },
                Hit { id: 2006, age: 5, trusted: true, data: mk_stats(61) },
                Hit { id: 2007, age: 5, trusted: true, data: mk_stats(71) },
            ],
            clans_of: vec![
                Hit { id: 2001, age: 0, trusted: true, data: PlayerClan { clan_id: Some(1), tag: Some("A".repeat(33)), role: Some("ok".into()), joined_at: Some(1) } },
                Hit { id: 2002, age: 0, trusted: true, data: PlayerClan { clan_id: Some(2), tag: Some("OK".into()), role: Some("bad\x1b[31m".into()), joined_at: Some(1) } },
                Hit { id: 2003, age: 0, trusted: true, data: PlayerClan { clan_id: Some(3), tag: Some("TAG".into()), role: Some("officer".into()), joined_at: Some(1) } },
                Hit { id: 2003, age: 1, trusted: true, data: PlayerClan { clan_id: Some(4), tag: Some("LATER".into()), role: Some("private".into()), joined_at: Some(2) } },
                Hit { id: 2004, age: 0, trusted: true, data: PlayerClan { clan_id: Some(0), tag: Some("ZERO".into()), role: None, joined_at: None } },
                Hit { id: 2005, age: 0, trusted: true, data: PlayerClan { clan_id: Some(-1), tag: Some("NEG".into()), role: None, joined_at: None } },
                Hit { id: 2006, age: 0, trusted: true, data: PlayerClan { clan_id: Some(MAX_CLAN_ID + 1), tag: Some("BIG".into()), role: None, joined_at: None } },
                Hit { id: 2007, age: 0, trusted: true, data: PlayerClan { clan_id: None, tag: Some("GHOST".into()), role: None, joined_at: None } },
            ],
            ..Default::default()
        };
        let r = round(&ans, &players, Options { mode: Mode::Full, ..Default::default() });
        assert_eq!(r.fresh.len(), 7);
        assert!(r.shown.is_empty(), "later fresh hit must prevent earlier shown/untrusted hit from going to shown");
        assert_eq!(r.fresh[0].1.overall.battles, 10);
        assert_eq!(r.fresh.iter().find(|(i, _, _)| *i == 3).unwrap().1.overall.battles, 42);
        assert_eq!(r.fresh.iter().find(|(i, _, _)| *i == 4).unwrap().1.overall.battles, 52);
        assert!(r.fresh[0].1.clan.is_none(), "oversized clan tag must be dropped");
        assert!(r.fresh[1].1.clan.is_none(), "control-char clan role must be dropped");
        assert_eq!(r.fresh[2].1.clan.as_ref().and_then(|c| c.tag.as_deref()), Some("TAG"));
        assert!(r.fresh[3].1.clan.is_none(), "clan_id == 0 must be dropped");
        assert!(r.fresh[4].1.clan.is_none(), "clan_id < 0 must be dropped");
        assert!(r.fresh[5].1.clan.is_none(), "clan_id > MAX_CLAN_ID must be dropped");
        assert!(r.fresh[6].1.clan.is_none(), "clan_id None with tag must be dropped");

        assert!(!ladder_sound(&ClanInfo { clan_id: 0, tag: Some("OK".into()), ..Default::default() }));
        assert!(!ladder_sound(&ClanInfo { clan_id: -1, tag: Some("OK".into()), ..Default::default() }));
        assert!(!ladder_sound(&ClanInfo { clan_id: MAX_CLAN_ID + 1, tag: Some("OK".into()), ..Default::default() }));
        assert!(!ladder_sound(&ClanInfo { clan_id: 10, tag: Some("A".repeat(33)), ..Default::default() }));
        assert!(!ladder_sound(&ClanInfo { clan_id: 10, tag: Some("BAD\x00".into()), ..Default::default() }));
        assert!(ladder_sound(&ClanInfo { clan_id: MAX_CLAN_ID, tag: Some("GOOD".into()), ..Default::default() }));
    }

    #[test]
    fn found_of_clan_requires_clan_id_key() {
        let t: Task = serde_json::from_value(task(2, "asia", "clan")).unwrap();
        assert_eq!(found_of(&t, Ok(serde_json::json!({"status": "ok", "data": {}}))), Found::Failed);
        assert_eq!(found_of(&t, Ok(serde_json::json!({"status": "ok", "data": null}))), Found::Failed);
        assert_eq!(found_of(&t, Ok(serde_json::json!({"status": "ok", "data": {"other": 1}}))), Found::Failed);
        // Non-null non-integer or out-of-range clan_id must return Found::Failed, not Found::ClanFull(clanless).
        for bad_clan_id in [
            serde_json::json!("42"),
            serde_json::json!(false),
            serde_json::json!(true),
            serde_json::json!({}),
            serde_json::json!([]),
            serde_json::json!(42.5),
            serde_json::json!(0),
            serde_json::json!(-1),
            serde_json::json!(MAX_CLAN_ID + 1),
        ] {
            let v = serde_json::json!({"status": "ok", "data": {"clan_id": bad_clan_id, "clan": {"tag": "BAD"}, "role": "officer"}});
            assert_eq!(found_of(&t, Ok(v)), Found::Failed, "bad clan_id {bad_clan_id} must fail");
        }
        assert_eq!(
            found_of(&t, Ok(serde_json::json!({"status": "ok", "data": {"clan_id": null, "clan": {"tag": "STALE"}, "role": "officer"}}))),
            Found::ClanFull(PlayerClan::default()),
        );
        assert_eq!(
            found_of(
                &t,
                Ok(serde_json::json!({
                    "status": "ok",
                    "data": {"clan_id": MAX_CLAN_ID, "clan": {"tag": "MAX"}, "role": "officer"}
                })),
            ),
            Found::ClanFull(PlayerClan {
                clan_id: Some(MAX_CLAN_ID),
                tag: Some("MAX".into()),
                role: Some("officer".into()),
                joined_at: None,
            }),
        );
        assert_eq!(
            found_of(
                &t,
                Ok(serde_json::json!({
                    "status": "ok",
                    "data": {"clan_id": 42, "clan": {"tag": "TAG"}, "role": "commander"}
                })),
            ),
            Found::ClanFull(PlayerClan {
                clan_id: Some(42),
                tag: Some("TAG".into()),
                role: Some("commander".into()),
                joined_at: None,
            }),
        );
    }

    #[test]
    fn apply_urgent_keeps_first_valid_hit_across_stale_unsound_and_duplicate_entries() {
        let mk_stats = |battles: u64| Stats {
            account: Account {
                pvp: Combat { battles, wins: 1, damage: 50_000, frags: 1, survived: 1 },
                ..Default::default()
            },
            ships: Ships::from([("1001".into(), Combat { battles, wins: 1, damage: 50_000, frags: 1, survived: 1 })]),
        };
        let unsound_stats = Stats {
            account: Account {
                pvp: Combat { battles: 10, wins: 999, damage: 50_000, frags: 1, survived: 1 },
                ..Default::default()
            },
            ships: Ships::new(),
        };
        let mut players: Vec<RawPlayer> = ["12", "13", "14", "15", "16"]
            .into_iter()
            .enumerate()
            .map(|(i, id)| RawPlayer {
                account_id: Some(id.into()),
                status: Status::Unavailable,
                ..RawPlayer::new(&format!("P{i}"))
            })
            .collect();
        let asked = urgent_players(Region::Asia, &players);
        let ans = UrgentAnswer {
            unsupported: false,
            accounts: vec![
                Hit { id: 12, age: 5, trusted: true, data: mk_stats(20) },
                Hit { id: 12, age: STATS_FRESH + 100, trusted: true, data: mk_stats(30) },
                Hit { id: 13, age: 3, trusted: true, data: mk_stats(25) },
                Hit { id: 13, age: 0, trusted: true, data: unsound_stats.clone() },
                Hit { id: 14, age: 4, trusted: true, data: mk_stats(30) },
                Hit { id: 14, age: 0, trusted: false, data: mk_stats(35) },
                Hit { id: 15, age: 1, trusted: true, data: mk_stats(40) },
                Hit { id: 15, age: 2, trusted: true, data: mk_stats(50) },
                Hit { id: 16, age: STATS_FRESH + 10, trusted: true, data: mk_stats(55) },
                Hit { id: 16, age: 0, trusted: true, data: unsound_stats },
                Hit { id: 16, age: 6, trusted: true, data: mk_stats(60) },
            ],
            names: Default::default(),
        };

        let filled = apply_urgent(&ans, &asked, &mut players, Options::default());
        assert_eq!(filled, vec![(0, 5), (1, 3), (2, 4), (3, 1), (4, 6)]);
        for (p, expected_battles) in players.iter().zip([20, 25, 30, 40, 60]) {
            assert_eq!(p.status, Status::Ready);
            assert_eq!(p.overall.battles, expected_battles);
        }
    }
    #[tokio::test]
    async fn hedge_timeouts_trip_breaker_and_late_success_does_not_reset_it() {
        let empty = serde_json::json!({"accounts": [], "clans_of": [], "ladders": [], "ticket": null, "task": null}).to_string();
        let (addr, srv) = stand_in(vec![
            ("200 OK", empty.clone(), Duration::ZERO),
            ("200 OK", empty, Duration::ZERO),
        ])
        .await;
        let (relay, dir) = relay_at(addr, "hedge-slow");

        relay.hedged(false);
        relay.hedged(false);
        assert!(!relay.hedge_resting());
        assert!(!relay.resting());
        assert_eq!(relay.slow.load(Relaxed), 2);

        // An in-time answer resets the consecutive hedge-timeout counter.
        relay.hedged(true);
        assert!(!relay.hedge_resting());
        assert_eq!(relay.slow.load(Relaxed), 0);

        relay.hedged(false);
        relay.hedged(false);
        assert!(!relay.hedge_resting());
        assert_eq!(relay.slow.load(Relaxed), 2);

        // A late lookup succeeding calls `outcome(&Ok(_))`, which must NOT reset `slow`.
        assert!(relay.lookup(Region::Asia, vec![7], vec![], vec![], 0).await.is_some());
        assert!(!relay.hedge_resting());
        assert!(!relay.resting());
        assert_eq!(relay.slow.load(Relaxed), 2);

        // A 3rd consecutive hedge timeout trips only the hedge breaker and leaves global `resting()` false.
        relay.hedged(false);
        assert!(relay.hedge_resting());
        assert!(!relay.resting());
        assert_eq!(relay.slow.load(Relaxed), 0);

        // While hedge-resting, normal lookups still go to the server.
        assert!(relay.lookup(Region::Asia, vec![7], vec![], vec![], 0).await.is_some());
        assert!(relay.hedge_resting());
        assert!(!relay.resting());

        // `hedged(false)` during hedge rest does not extend `hedge_rest_until` or count `slow`.
        let pinned = now() + 50;
        relay.hedge_rest_until.store(pinned, Release);
        assert!(relay.hedge_resting());
        relay.hedged(false);
        relay.hedged(false);
        relay.hedged(false);
        assert_eq!(relay.hedge_rest_until.load(Relaxed), pinned);
        assert_eq!(relay.slow.load(Relaxed), 0);

        // Global `rest()` does not touch hedge state (`slow` or `hedge_rest_until`).
        relay.hedge_rest_until.store(0, Release);
        relay.hedged(false);
        relay.rest();
        assert!(relay.resting());
        assert!(!relay.hedge_resting());
        assert_eq!(relay.slow.load(Relaxed), 1);
        assert_eq!(relay.fails.load(Relaxed), 0);

        assert_eq!(srv.await.unwrap().len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn warm_skips_network_when_key_on_disk_and_registers_when_missing() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        assert_eq!(HTTP2_KEEP_ALIVE_INTERVAL, Duration::from_secs(30));
        assert_eq!(POOL_IDLE_TIMEOUT, Duration::from_secs(1800));

        // 1. Key on disk -> warm() makes zero network requests, loads key, leaves fails untouched.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let accepts = Arc::new(AtomicUsize::new(0));
        let accepts_srv = accepts.clone();
        let srv = tokio::spawn(async move {
            while let Ok((_s, _)) = listener.accept().await {
                accepts_srv.fetch_add(1, Ordering::Relaxed);
            }
        });
        let (relay, dir) = relay_at(addr, "warm-on-disk");
        relay.fails.store(2, Relaxed);
        relay.warm().await;
        assert_eq!(accepts.load(Ordering::Relaxed), 0);
        assert_eq!(relay.fails.load(Relaxed), 2);
        assert!(!relay.resting());
        assert_eq!(relay.key.lock().await.as_deref(), Some("1.secret"));
        srv.abort();
        let _ = std::fs::remove_dir_all(&dir);

        // 2. Resting with no key on disk -> warm() skips all network I/O.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let r_addr = listener.local_addr().unwrap();
        let accepts = Arc::new(AtomicUsize::new(0));
        let accepts_srv = accepts.clone();
        let r_srv = tokio::spawn(async move {
            while let Ok((_s, _)) = listener.accept().await {
                accepts_srv.fetch_add(1, Ordering::Relaxed);
            }
        });
        let (relay, dir) = relay_at(r_addr, "warm-resting");
        std::fs::remove_file(dir.join(KEY_FILE)).unwrap();
        relay.rest();
        relay.warm().await;
        assert_eq!(accepts.load(Ordering::Relaxed), 0);
        r_srv.abort();
        let _ = std::fs::remove_dir_all(&dir);

        // 3. No key on disk -> registers via /v1/challenge + /v1/hello and resets fails.
        let (addr, srv) = stand_in(vec![
            ("200 OK", r#"{"seed":"0.abc","bits":0}"#.into(), Duration::ZERO),
            ("200 OK", r#"{"key":"2.warm"}"#.into(), Duration::ZERO),
        ])
        .await;
        let (relay, dir) = relay_at(addr, "warm-reg");
        std::fs::remove_file(dir.join(KEY_FILE)).unwrap();
        relay.fails.store(2, Relaxed);
        relay.warm().await;
        let got = srv.await.unwrap();
        let paths: Vec<&str> = got.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(paths, vec!["/v1/challenge", "/v1/hello"]);
        assert_eq!(std::fs::read_to_string(dir.join(KEY_FILE)).unwrap(), "2.warm");
        assert_eq!(relay.fails.load(Relaxed), 0);
        assert!(!relay.resting());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn put_research1_reuses_headers_auth_and_handles_404_401_201_200_403() {
        use std::collections::HashMap;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        struct SeenReq {
            method: String,
            path: String,
            headers: HashMap<String, String>,
            body: Vec<u8>,
        }

        let (seen_tx, mut seen_rx) = tokio::sync::mpsc::unbounded_channel::<SeenReq>();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let mut research_calls = 0usize;
            loop {
                let Ok((mut s, _)) = listener.accept().await else { break };
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let head_end = loop {
                    let n = s.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        break None;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(at) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break Some(at + 4);
                    }
                };
                let Some(head_end) = head_end else { continue };
                let head_text = String::from_utf8_lossy(&buf[..head_end]).into_owned();
                let mut lines = head_text.lines();
                let mut first = lines.next().unwrap_or_default().split_whitespace();
                let method = first.next().unwrap_or_default().to_string();
                let path = first.next().unwrap_or_default().to_string();
                let mut headers = HashMap::new();
                for line in lines {
                    if let Some((k, v)) = line.split_once(':') {
                        headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
                    }
                }
                let len: usize = headers.get("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
                while buf.len() < head_end + len {
                    let n = s.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                let body = buf.get(head_end..head_end + len).unwrap_or_default().to_vec();
                let (status, resp_body) = match (method.as_str(), path.as_str()) {
                    ("GET", "/v1/challenge") => ("200 OK", r#"{"seed":"0.r1","bits":0}"#),
                    ("POST", "/v1/hello") => ("200 OK", r#"{"key":"2.refreshed"}"#),
                    ("POST", "/v1/pack/research1") => {
                        research_calls += 1;
                        match research_calls {
                            1 => ("404 Not Found", ""),
                            2 => ("401 Unauthorized", ""),
                            3 => ("201 Created", ""),
                            4 => ("200 OK", ""),
                            _ => ("403 Forbidden", ""),
                        }
                    }
                    _ => ("500 Internal Server Error", ""),
                };
                let _ = seen_tx.send(SeenReq { method, path, headers, body });
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                    resp_body.len()
                );
                let _ = s.write_all(resp.as_bytes()).await;
            }
        });

        let (relay, dir) = relay_at(addr, "research1");
        let fp = "0123456789abcdef0123456789abcdef";
        let start = 29_956_207u64;
        let start_str = start.to_string();
        let make_sealed = || crate::seal::seal(&crate::log_pack::pack(b"{\"battle\":{}}\n").unwrap()).unwrap();

        // 1. 404 from an older server: returns 404 without resting, preserves headers and sealed body.
        let sealed = make_sealed();
        let expected = sealed.as_bytes().to_vec();
        assert_eq!(relay.put_research1(fp, start, sealed).await.unwrap(), 404);
        assert!(!relay.resting());
        let r1 = seen_rx.recv().await.unwrap();
        assert_eq!((r1.method.as_str(), r1.path.as_str()), ("POST", "/v1/pack/research1"));
        assert_eq!(r1.headers.get("authorization").map(String::as_str), Some("Bearer 1.secret"));
        assert_eq!(r1.headers.get("x-battle").map(String::as_str), Some(fp));
        assert_eq!(r1.headers.get("x-start").map(String::as_str), Some(start_str.as_str()));
        assert_eq!(r1.headers.get("content-type").map(String::as_str), Some("application/octet-stream"));
        assert_eq!(r1.body, expected);

        // 2. 401 triggers challenge + hello refresh and retries once with the new key -> 201.
        let sealed = make_sealed();
        let expected = sealed.as_bytes().to_vec();
        assert_eq!(relay.put_research1(fp, start, sealed).await.unwrap(), 201);
        assert!(!relay.resting());
        let r2 = seen_rx.recv().await.unwrap();
        let chal = seen_rx.recv().await.unwrap();
        let hello = seen_rx.recv().await.unwrap();
        let r3 = seen_rx.recv().await.unwrap();
        assert_eq!((r2.method.as_str(), r2.path.as_str()), ("POST", "/v1/pack/research1"));
        assert_eq!(r2.headers.get("authorization").map(String::as_str), Some("Bearer 1.secret"));
        assert_eq!((chal.method.as_str(), chal.path.as_str()), ("GET", "/v1/challenge"));
        assert_eq!((hello.method.as_str(), hello.path.as_str()), ("POST", "/v1/hello"));
        assert_eq!((r3.method.as_str(), r3.path.as_str()), ("POST", "/v1/pack/research1"));
        assert_eq!(r3.headers.get("authorization").map(String::as_str), Some("Bearer 2.refreshed"));
        assert_eq!(r3.headers.get("x-battle").map(String::as_str), Some(fp));
        assert_eq!(r3.headers.get("x-start").map(String::as_str), Some(start_str.as_str()));
        assert_eq!(r3.headers.get("content-type").map(String::as_str), Some("application/octet-stream"));
        assert_eq!(r3.body, expected);

        // 3. 200 duplicate/declined keeps refreshed key and does not rest.
        let sealed = make_sealed();
        let expected = sealed.as_bytes().to_vec();
        assert_eq!(relay.put_research1(fp, start, sealed).await.unwrap(), 200);
        assert!(!relay.resting());
        let r4 = seen_rx.recv().await.unwrap();
        assert_eq!((r4.method.as_str(), r4.path.as_str()), ("POST", "/v1/pack/research1"));
        assert_eq!(r4.headers.get("authorization").map(String::as_str), Some("Bearer 2.refreshed"));
        assert_eq!(r4.body, expected);

        // 4. 403 trips resting.
        let sealed = make_sealed();
        assert_eq!(relay.put_research1(fp, start, sealed).await.unwrap(), 403);
        assert!(relay.resting());
        let r5 = seen_rx.recv().await.unwrap();
        assert_eq!((r5.method.as_str(), r5.path.as_str()), ("POST", "/v1/pack/research1"));
        assert_eq!(r5.headers.get("authorization").map(String::as_str), Some("Bearer 2.refreshed"));

        srv.abort();
        let _ = srv.await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn lookup_streamed_caps_total_body_and_received_line() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let serve_chunks = |chunks: Vec<Vec<u8>>| async move {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let srv = tokio::spawn(async move {
                let (mut s, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf).await;
                let total: usize = chunks.iter().map(Vec::len).sum();
                let head = format!("HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n");
                let _ = s.write_all(head.as_bytes()).await;
                for c in chunks {
                    let _ = s.write_all(&c).await;
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            });
            (addr, srv)
        };

        // Case 1: 5 MiB Received + 5 MiB Answer = 10 MiB > MAX_BODY (8 MiB) must be rejected.
        let mut first = vec![b' '; 5 << 20];
        first.extend_from_slice(br#"{"n":1}"#);
        first.push(b'\n');
        let mut second = vec![b' '; 5 << 20];
        second.extend_from_slice(br#"{"accounts":[],"clans_of":[],"ladders":[],"ticket":null,"task":null}"#);
        let (addr, srv) = serve_chunks(vec![first, second]).await;
        let (relay, dir) = relay_at(addr, "stream-cap-total");
        let (tx, _rx) = tokio::sync::oneshot::channel();
        let got = relay.lookup_heard(Region::Asia, vec![7], vec![], vec![], 0, Some(tx)).await;
        srv.abort();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(got.is_none(), "lookup_streamed accepted > MAX_BODY across Received + Answer");

        // Case 2: oversized Received line (> 256 bytes) must be rejected.
        let mut long_first = vec![b' '; 512];
        long_first.extend_from_slice(br#"{"n":1}"#);
        long_first.push(b'\n');
        let ok_second = br#"{"accounts":[],"clans_of":[],"ladders":[],"ticket":null,"task":null}"#.to_vec();
        let (addr, srv) = serve_chunks(vec![long_first, ok_second]).await;
        let (relay, dir) = relay_at(addr, "stream-cap-first");
        let (tx, _rx) = tokio::sync::oneshot::channel();
        let got = relay.lookup_heard(Region::Asia, vec![7], vec![], vec![], 0, Some(tx)).await;
        srv.abort();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(got.is_none(), "lookup_streamed accepted oversized Received line");
    }

    #[tokio::test]
    async fn streamed_and_recent_late_classification() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let clear = || {
            let (_, upto) = relay_calls::hour();
            relay_calls::sent(upto);
        };
        let serve_ndjson = |delay_first: Duration, delay_second: Duration| async move {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let srv = tokio::spawn(async move {
                let (mut s, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf).await;
                let first = b"{\"n\":1}\n";
                let second = br#"{"accounts":[],"clans_of":[],"ladders":[],"ticket":null,"task":null}"#;
                let head = format!("HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", first.len() + second.len());
                let _ = s.write_all(head.as_bytes()).await;
                if !delay_first.is_zero() {
                    tokio::time::sleep(delay_first).await;
                }
                let _ = s.write_all(first).await;
                let _ = s.flush().await;
                if !delay_second.is_zero() {
                    tokio::time::sleep(delay_second).await;
                }
                let _ = s.write_all(second).await;
            });
            (addr, srv)
        };

        // Case A: Received arrives immediately (<= HEDGE_MS), Answer at HEDGE_MS + 150ms (<= HEARD_MS) -> NOT late.
        clear();
        let (addr, srv) = serve_ndjson(Duration::ZERO, Duration::from_millis(HEDGE_MS + 150)).await;
        let (relay, dir) = relay_at(addr, "late-heard-ok");
        let (tx, _rx) = tokio::sync::oneshot::channel();
        assert!(relay.lookup_heard(Region::Asia, vec![7], vec![], vec![], 0, Some(tx)).await.is_some());
        srv.abort();
        let _ = std::fs::remove_dir_all(&dir);
        let (tallies, _) = relay_calls::hour();
        let lk = tallies.iter().find(|t| t.kind == "lookup").unwrap();
        assert_eq!((lk.calls, lk.late), (1, 0), "streamed lookup with timely Received must not be late: {lk:?}");

        // Case B: Received delayed past HEDGE_MS -> late.
        clear();
        let (addr, srv) = serve_ndjson(Duration::from_millis(HEDGE_MS + 150), Duration::ZERO).await;
        let (relay, dir) = relay_at(addr, "late-unheard");
        let (tx, _rx) = tokio::sync::oneshot::channel();
        assert!(relay.lookup_heard(Region::Asia, vec![7], vec![], vec![], 0, Some(tx)).await.is_some());
        srv.abort();
        let _ = std::fs::remove_dir_all(&dir);
        let (tallies, _) = relay_calls::hour();
        let lk = tallies.iter().find(|t| t.kind == "lookup").unwrap();
        assert_eq!((lk.calls, lk.late), (1, 1), "streamed lookup with late Received must be late: {lk:?}");

        // Case C: recent lookup taking HEDGE_MS + 150ms -> NOT late.
        clear();
        let (addr, srv) = stand_in(vec![(
            "200 OK",
            r#"{"accounts":[],"clans_of":[],"ladders":[],"ticket":null,"task":null}"#.into(),
            Duration::from_millis(HEDGE_MS + 150),
        )])
        .await;
        let (relay, dir) = relay_at(addr, "late-recent");
        assert!(relay.recent(Region::Asia, 7).await.is_some());
        srv.abort();
        let _ = std::fs::remove_dir_all(&dir);
        let (tallies, _) = relay_calls::hour();
        let lk = tallies.iter().find(|t| t.kind == "lookup").unwrap();
        assert_eq!((lk.calls, lk.late), (1, 0), "recent lookup must not be counted against HEDGE_MS: {lk:?}");
    }

    #[tokio::test]
    async fn r4_c4_recent_timeout_records_telemetry_and_trips_breaker() {
        let (_, upto) = relay_calls::hour();
        relay_calls::sent(upto);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            while let Ok((s, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let _keep = s;
                    tokio::time::sleep(Duration::from_secs(5)).await;
                });
            }
        });
        let (relay, dir) = relay_at(addr, "recent-timeout");
        for _ in 0..FAILS {
            let _ = relay.recent_within(Region::Asia, 7, Duration::from_millis(50)).await;
        }
        srv.abort();
        let _ = std::fs::remove_dir_all(&dir);
        let (tallies, _) = relay_calls::hour();
        let lk = tallies.iter().find(|t| t.kind == "lookup").unwrap();
        assert_eq!((lk.timed_out, lk.late), (FAILS, 0), "recent_within timeout must record TimedOut and not late: {lk:?}");
        assert!(relay.resting(), "recent_within timeout must trip Relay failure breaker");
    }

    #[tokio::test]
    async fn r5_c4_recent_within_3s_fails_over_on_dns_stall_and_prefers_working_url() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ok_addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = listener.accept().await else { break };
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf).await;
                let body = r#"{"accounts":[],"clans_of":[],"ladders":[],"ticket":null,"task":null,"recent":[],"recent_empty":[7],"recent_none":[]}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes()).await;
            }
        });

        let dns: Arc<dyn reqwest::dns::Resolve> = Arc::new(StallDns(Duration::from_secs(10)));
        let dir = std::env::temp_dir().join(format!("radar-relay-recent-failover-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(PLACE_FILE),
            serde_json::to_vec(&Place {
                urls: vec!["http://slow.test:12345".into(), format!("http://{ok_addr}")],
                ca: String::new(),
                issued: 1,
                public: false,
            })
            .unwrap(),
        )
        .unwrap();
        std::fs::write(dir.join(KEY_FILE), "1.secret\n").unwrap();
        let mut relay = Relay::new_plain_for_test(&dir).unwrap();
        relay.dns = Some(dns.clone());
        relay.http = build_http_with(None, CONNECT_TIMEOUT, Some(dns)).unwrap();

        let heard = relay.recent_within(Region::Asia, 7, Duration::from_secs(3)).await;
        assert!(heard.as_ref().is_some_and(|h| h.empty), "recent_within(3s) must fail over to URL 1 on DNS stall, got {heard:?}");
        assert!(!relay.resting());

        let started = std::time::Instant::now();
        let heard2 = relay.recent_within(Region::Asia, 7, Duration::from_secs(3)).await;
        let elapsed = started.elapsed();
        assert!(heard2.as_ref().is_some_and(|h| h.empty), "second recent_within must succeed, got {heard2:?}");
        assert!(elapsed < Duration::from_millis(500), "second recent_within must prefer working URL 1, took {elapsed:?}");
        assert!(!relay.resting());

        srv.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn r5_c2_recent_429_does_not_trip_shared_breaker() {
        let empty = r#"{"accounts":[],"clans_of":[],"ladders":[],"ticket":null,"task":null}"#.to_string();
        let mut replies = Vec::new();
        for _ in 0..=FAILS {
            replies.push(("429 Too Many Requests", String::new(), Duration::ZERO));
        }
        replies.push(("200 OK", empty, Duration::ZERO));
        let (addr, srv) = stand_in(replies).await;
        let (relay, dir) = relay_at(addr, "recent-429");
        for i in 0..FAILS {
            assert!(relay.recent(Region::Asia, 7).await.is_none());
            assert!(!relay.resting(), "recent 429 #{i} must not rest shared relay");
            assert_eq!(relay.fails.load(Relaxed), 0, "recent 429 #{i} must not increment fails");
        }
        relay.fails.store(FAILS - 1, Relaxed);
        assert!(relay.recent(Region::Asia, 7).await.is_none());
        assert!(!relay.resting(), "recent 429 at FAILS-1 must not trip breaker");
        assert_eq!(relay.fails.load(Relaxed), FAILS - 1, "recent 429 must leave fails untouched");
        assert!(relay.lookup(Region::Asia, vec![7], vec![], vec![], 0).await.is_some());
        srv.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn pack_timeouts_open_pack_breaker_without_resting_general_relay_or_resetting_on_lookup() {
        let lookup_ok = r#"{"accounts":[],"clans_of":[],"ladders":[],"ticket":null,"task":null}"#.to_string();
        let (addr, srv) = stand_in(vec![
            ("408 Request Timeout", String::new(), Duration::ZERO),
            ("200 OK", lookup_ok.clone(), Duration::ZERO),
            ("408 Request Timeout", String::new(), Duration::ZERO),
            ("408 Request Timeout", String::new(), Duration::ZERO),
            ("200 OK", lookup_ok, Duration::ZERO),
        ])
        .await;
        let (relay, dir) = relay_at(addr, "pack-breaker");
        assert_eq!(relay.put_bytes("/v1/pack", "fp", 1, vec![], Duration::from_millis(200)).await.unwrap().0, 408);
        assert_eq!(relay.pack_fails.load(Relaxed), 1);
        assert!(!relay.pack_resting());
        assert!(!relay.resting());

        // Interleaved successful lookup must not reset pack_fails.
        assert!(relay.lookup(Region::Asia, vec![7], vec![], vec![], 0).await.is_some());
        assert_eq!(relay.pack_fails.load(Relaxed), 1);

        assert_eq!(relay.put_bytes("/v1/pack", "fp", 1, vec![], Duration::from_millis(200)).await.unwrap().0, 408);
        assert!(!relay.pack_resting());
        assert_eq!(relay.put_bytes("/v1/pack", "fp", 1, vec![], Duration::from_millis(200)).await.unwrap().0, 408);
        assert!(relay.pack_resting(), "3 pack timeouts must open pack breaker");
        assert!(!relay.resting(), "pack timeouts must not trip general relay resting");
        assert!(relay.lookup(Region::Asia, vec![7], vec![], vec![], 0).await.is_some());

        srv.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn put_bytes_serializes_concurrent_pack_uploads() {
        use std::sync::atomic::AtomicUsize;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let inflight = Arc::new(AtomicUsize::new(0));
        let max_inflight = Arc::new(AtomicUsize::new(0));
        let inf = inflight.clone();
        let max_inf = max_inflight.clone();
        let srv = tokio::spawn(async move {
            while let Ok((mut s, _)) = listener.accept().await {
                let inf = inf.clone();
                let max_inf = max_inf.clone();
                tokio::spawn(async move {
                    let cur = inf.fetch_add(1, Relaxed) + 1;
                    max_inf.fetch_max(cur, Relaxed);
                    let mut buf = [0u8; 4096];
                    let _ = s.read(&mut buf).await;
                    tokio::time::sleep(Duration::from_millis(60)).await;
                    inf.fetch_sub(1, Relaxed);
                    let _ = s.write_all(b"HTTP/1.1 201 Created\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
                });
            }
        });
        let (relay, dir) = relay_at(addr, "pack-serial");
        let r1 = relay.put_bytes("/v1/pack", "fp1", 1, vec![1], Duration::from_secs(5));
        let r2 = relay.put_bytes("/v1/again", "fp2", 2, vec![2], Duration::from_secs(5));
        let (a, b) = tokio::join!(r1, r2);
        assert_eq!(a.unwrap().0, 201);
        assert_eq!(b.unwrap().0, 201);
        assert_eq!(max_inflight.load(Relaxed), 1, "concurrent pack uploads must serialize");
        srv.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn put_bytes_aborts_queued_upload_when_preceding_upload_opens_breaker() {
        let (addr, srv) = stand_in(vec![
            ("429 Too Many Requests\r\nRetry-After: 120", String::new(), Duration::from_millis(40)),
            ("201 Created", String::new(), Duration::ZERO),
        ])
        .await;
        let (relay, dir) = relay_at(addr, "pack-queued-rest");
        let r1 = relay.put_bytes("/v1/pack", "fp1", 1, vec![], Duration::from_secs(5));
        let r2 = relay.put_bytes("/v1/again", "fp2", 2, vec![], Duration::from_secs(5));
        let (a, b) = tokio::join!(r1, r2);
        assert_eq!(a.unwrap().0, 429);
        assert!(b.is_err(), "queued upload must bail once preceding upload opened pack_resting()");
        assert!(relay.pack_resting(), "pack_resting() must stay active");
        srv.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn put_bytes_bounds_key_acquisition_with_logical_deadline() {
        let (addr, srv) = stand_in(vec![("201 Created", String::new(), Duration::ZERO)]).await;
        let (relay, dir) = relay_at(addr, "pack-key-deadline");
        let _ = std::fs::remove_file(dir.join(KEY_FILE));
        let _held = relay.key.lock().await;
        let started = std::time::Instant::now();
        let res = relay.put_bytes("/v1/pack", "fp", 1, vec![], Duration::from_millis(100)).await;
        assert!(res.is_err());
        assert!(started.elapsed() < Duration::from_secs(4), "key lock must not hang past logical deadline");
        srv.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn urgent_uses_two_minute_window_for_ru_and_fifteen_minutes_for_asia() {
        let empty = serde_json::to_string(&UrgentAnswer { accounts: vec![], names: std::collections::HashMap::new(), unsupported: false }).unwrap();
        let (addr_ru, srv_ru) = stand_in(vec![("200 OK", empty.clone(), Duration::ZERO)]).await;
        let (relay_ru, dir_ru) = relay_at(addr_ru, "urgent-win-ru");
        let _ = relay_ru.urgent(Region::Ru, vec![UrgentPlayer { id: Some(101), name: None, reason: "ru_assist".into() }]).await;
        let wait_ru = relay_ru.urgent_wait();
        assert!(wait_ru > 60 && wait_ru <= URGENT_WINDOW_RU, "RU urgent window must be ~120s, got {wait_ru}");
        srv_ru.abort();
        let _ = std::fs::remove_dir_all(&dir_ru);

        let (addr_asia, srv_asia) = stand_in(vec![("200 OK", empty, Duration::ZERO)]).await;
        let (relay_asia, dir_asia) = relay_at(addr_asia, "urgent-win-asia");
        let _ = relay_asia.urgent(Region::Asia, vec![UrgentPlayer { id: Some(102), name: None, reason: "timeout".into() }]).await;
        let wait_asia = relay_asia.urgent_wait();
        assert!(wait_asia > 600 && wait_asia <= URGENT_WINDOW, "Asia urgent window must be ~900s, got {wait_asia}");
        srv_asia.abort();
        let _ = std::fs::remove_dir_all(&dir_asia);

        let mut stale = RawPlayer { account_id: Some("201".into()), status: Status::Ready, pending: vec!["stats".into()], ..RawPlayer::new("StaleRu") };
        stale.overall.battles = 10;
        let mut landed = RawPlayer { account_id: Some("202".into()), status: Status::Ready, ..RawPlayer::new("FreshRu") };
        landed.overall.battles = 20;
        let mut players = vec![stale, landed];
        let asked = urgent_assist_players(Region::Ru, &players, &[true, false]);
        assert_eq!(asked.len(), 1);
        assert_eq!(asked[0].0, 0);
        assert_eq!(asked[0].1.reason, "ru_assist");

        let mut fresh_stats = Stats::default();
        fresh_stats.account.pvp = Combat { battles: 99, wins: 50, damage: 5_000_000, frags: 99, survived: 40 };
        fresh_stats.account.solo = fresh_stats.account.pvp;
        fresh_stats.ships.insert("3248404240".into(), fresh_stats.account.pvp);
        let ans = UrgentAnswer {
            accounts: vec![
                Hit { id: 201, age: 5, trusted: true, data: fresh_stats.clone() },
                Hit { id: 202, age: 5, trusted: true, data: fresh_stats },
            ],
            names: std::collections::HashMap::new(),
            unsupported: false,
        };
        let filled = apply_urgent(&ans, &asked, &mut players, Options::default());
        assert_eq!(filled, vec![(0, 5)]);
        assert_eq!(players[0].overall.battles, 99, "stale-cached row awaiting stats must be upgraded");
        assert_eq!(players[1].overall.battles, 20, "already-landed row must not be overwritten");
    }

    #[tokio::test]
    async fn urgent_ru_and_non_ru_windows_are_isolated() {
        let empty = serde_json::to_string(&UrgentAnswer { accounts: vec![], names: std::collections::HashMap::new(), unsupported: false }).unwrap();
        let req = |id| vec![UrgentPlayer { id: Some(id), name: None, reason: "timeout".into() }];

        // 1. RU urgent sets only the RU slot: non-RU urgent_wait_for stays 0 and an Asia request succeeds immediately
        // without overwriting RU's 2-minute window; EU shares the non-RU slot with Asia.
        let (addr1, srv1) = stand_in(vec![("200 OK", empty.clone(), Duration::ZERO), ("200 OK", empty.clone(), Duration::ZERO)]).await;
        let (relay1, dir1) = relay_at(addr1, "urgent-iso-ru-asia");
        assert!(matches!(relay1.urgent(Region::Ru, req(1)).await, UrgentOutcome::Answer(_)));
        let ru_wait = relay1.urgent_wait_for(Region::Ru);
        assert!(ru_wait > 60 && ru_wait <= URGENT_WINDOW_RU, "RU wait must be ~120s, got {ru_wait}");
        assert_eq!(relay1.urgent_wait_for(Region::Asia), 0, "RU cooldown must not block Asia");
        assert_eq!(relay1.urgent_wait_for(Region::Eu), 0, "RU cooldown must not block EU");
        assert!(matches!(relay1.urgent(Region::Ru, req(2)).await, UrgentOutcome::Failed), "second RU inside window must be blocked");
        assert!(matches!(relay1.urgent(Region::Asia, req(3)).await, UrgentOutcome::Answer(_)), "Asia must proceed while RU is cooling down");
        let asia_wait = relay1.urgent_wait_for(Region::Asia);
        assert!(asia_wait > 600 && asia_wait <= URGENT_WINDOW, "Asia wait must be ~900s, got {asia_wait}");
        assert!(relay1.urgent_wait_for(Region::Eu) > 600, "EU shares the non-RU slot with Asia");
        let ru_wait_after = relay1.urgent_wait_for(Region::Ru);
        assert!(ru_wait_after > 60 && ru_wait_after <= URGENT_WINDOW_RU, "Asia call must not overwrite RU slot, got {ru_wait_after}");
        let got1 = srv1.await.unwrap();
        assert_eq!(got1.len(), 2);
        assert_eq!(serde_json::from_slice::<serde_json::Value>(&got1[0].1).unwrap()["region"], "ru");
        assert_eq!(serde_json::from_slice::<serde_json::Value>(&got1[1].1).unwrap()["region"], "asia");
        let _ = std::fs::remove_dir_all(&dir1);

        // 2. Vice versa: Asia urgent leaves RU unblocked; a pre-window rollback (503) on RU restores only the RU slot
        // and leaves Asia's 15-minute window intact, then the next RU request succeeds immediately.
        let (addr2, srv2) = stand_in(vec![
            ("200 OK", empty.clone(), Duration::ZERO),
            ("503 Service Unavailable", String::new(), Duration::ZERO),
            ("200 OK", empty, Duration::ZERO),
        ])
        .await;
        let (relay2, dir2) = relay_at(addr2, "urgent-iso-asia-ru");
        assert!(matches!(relay2.urgent(Region::Asia, req(4)).await, UrgentOutcome::Answer(_)));
        assert!(relay2.urgent_wait_for(Region::Asia) > 600 && relay2.urgent_wait_for(Region::Asia) <= URGENT_WINDOW);
        assert_eq!(relay2.urgent_wait_for(Region::Ru), 0, "Asia cooldown must not block RU");
        assert!(matches!(relay2.urgent(Region::Asia, req(5)).await, UrgentOutcome::Failed), "second Asia inside window must be blocked");
        assert!(matches!(relay2.urgent(Region::Ru, req(6)).await, UrgentOutcome::Failed), "503 fails without consuming RU window");
        assert_eq!(relay2.urgent_wait_for(Region::Ru), 0, "503 rollback must keep RU slot at 0");
        assert!(relay2.urgent_wait_for(Region::Asia) > 600, "RU rollback must not clear Asia slot");
        assert!(matches!(relay2.urgent(Region::Ru, req(7)).await, UrgentOutcome::Answer(_)), "RU must proceed while Asia is cooling down");
        let ru_wait2 = relay2.urgent_wait_for(Region::Ru);
        assert!(ru_wait2 > 60 && ru_wait2 <= URGENT_WINDOW_RU, "RU wait must be ~120s, got {ru_wait2}");
        assert!(relay2.urgent_wait_for(Region::Asia) > 600 && relay2.urgent_wait_for(Region::Asia) <= URGENT_WINDOW, "Asia slot must remain ~900s");
        let got2 = srv2.await.unwrap();
        assert_eq!(got2.len(), 3);
        assert_eq!(serde_json::from_slice::<serde_json::Value>(&got2[0].1).unwrap()["region"], "asia");
        assert_eq!(serde_json::from_slice::<serde_json::Value>(&got2[1].1).unwrap()["region"], "ru");
        assert_eq!(serde_json::from_slice::<serde_json::Value>(&got2[2].1).unwrap()["region"], "ru");
        let _ = std::fs::remove_dir_all(&dir2);
    }
}
