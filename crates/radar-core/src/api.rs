//! Rate-limited JSON client, a port of ApeRadar `WargamingApi.json`:
//! 15 s timeout, 75 ms spacing between request starts, 6 in flight,
//! retries 429/5xx with Retry-After (≤10 s) or 400·2^n ms backoff (≤4 s).
use crate::game::Region;
use anyhow::{anyhow, Result};
use hyper_util::client::proxy::matcher::Matcher;
use serde_json::Value;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, Semaphore, SemaphorePermit};
use tokio::time::{sleep, Instant};

/// The distribution build sets this from the private registry. Preserve the public source build's default.
pub const DEFAULT_APPLICATION_ID: &str = match option_env!("RADAR_WG_STANDALONE_ID") {
    Some(id) => id,
    None => "5f42693306300848ab3293643856a0b8",
};
const MAX_BODY: usize = 8 << 20;

#[derive(Debug, Clone)]
pub struct ApiConfig {
    pub application_id: String,
    pub timeout: Duration,
    pub spacing: Duration,
    pub concurrency: usize,
    pub retry_attempts: u32,
}

impl Default for ApiConfig {
    fn default() -> Self {
        Self { application_id: DEFAULT_APPLICATION_ID.into(), timeout: Duration::from_millis(15_000), spacing: Duration::from_millis(75), concurrency: 6, retry_attempts: 2 }
    }
}

impl ApiConfig {
    /// Slots bound concurrency. The separate process-wide clock below also counts retries and proxy attempts.
    pub fn vortex() -> Self {
        Self { spacing: VORTEX_GAP, concurrency: 12, ..Default::default() }
    }
}

pub fn wg_base(region: Region) -> Option<&'static str> {
    match region {
        Region::Asia => Some("https://api.worldofwarships.asia/wows/"),
        Region::Na => Some("https://api.worldofwarships.com/wows/"),
        Region::Eu => Some("https://api.worldofwarships.eu/wows/"),
        // api.wowsgame.cn answers, but only to an application id of its own portal
        Region::Ru | Region::Cn => None,
    }
}

/// ids in the replay's roster.
pub fn vortex_base(region: Region) -> &'static str {
    match region {
        Region::Asia => "https://vortex.worldofwarships.asia/api/accounts/",
        Region::Na => "https://vortex.worldofwarships.com/api/accounts/",
        Region::Eu => "https://vortex.worldofwarships.eu/api/accounts/",
        Region::Ru => "https://vortex.korabli.su/api/accounts/",
        Region::Cn => "https://vortex.wowsgame.cn/api/accounts/",
    }
}

pub fn clans_base(region: Region) -> Option<&'static str> {
    match region {
        Region::Asia => Some("https://clans.worldofwarships.asia/api/clanbase/"),
        Region::Na => Some("https://clans.worldofwarships.com/api/clanbase/"),
        Region::Eu => Some("https://clans.worldofwarships.eu/api/clanbase/"),
        Region::Ru | Region::Cn => None,
    }
}

#[derive(Debug)]
struct Failure {
    message: String,
    /// Ask again right away (`json` does, a few times).
    retry: bool,
    /// Worth asking again a little later: the service was unreachable, busy or answered with something odd.
    transient: bool,
    wait: Duration,
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Failure {}

/// A failure worth asking again a little later, for callers that give up on a request themselves.
pub fn busy(message: &str) -> anyhow::Error {
    Failure { message: message.into(), retry: false, transient: true, wait: Duration::ZERO }.into()
}

/// Whether the request behind `error` may well succeed a little later (as opposed to being refused).
pub fn transient(error: &anyhow::Error) -> bool {
    error.downcast_ref::<Failure>().is_some_and(|f| f.transient)
}

/// Debug builds only: RADAR_FAULT names a file, and every request whose URL contains one of its lines fails as if
/// the server could not be reached. Edit the file while the program runs to end or start a fault.
#[cfg(debug_assertions)]
fn injected_fault(url: &str) -> bool {
    std::env::var_os("RADAR_FAULT").and_then(|f| std::fs::read_to_string(f).ok()).is_some_and(|t| t.lines().any(|l| !l.trim().is_empty() && url.contains(l.trim())))
}

/// Hosts asked through the system proxy first, while the program runs: the ones where it answered before a direct
/// connection did. Direct first otherwise (a player's Clash at 127.0.0.1:47890 timed vortex.korabli.su out, 2026-12-18;
/// user: "先默认走直连吧"; "要测速的，速度慢就立刻切换后备").
static PROXIED: std::sync::Mutex<std::collections::BTreeSet<String>> = std::sync::Mutex::new(std::collections::BTreeSet::new());
/// How long the first way may take to answer before the other is tried alongside it. Vortex answers within 0.2–0.7 s
/// from the dev machine in Japan, and directly in 1.4–3.9 s on a player's line in China, whose proxy took 13 s or
const HEDGE: Duration = Duration::from_secs(8);

/// Lesta's vortex, asked from China over lines that choke on many requests at once: at most this many in flight and
/// this far apart whatever the client's own limits allow, the other way tried after `LESTA_HEDGE`, and a way counts as
/// answering only once the whole body is down (user, 2026-12-19: "莱服客户端下载参数改一下"; "线路选择只改莱服").
const LESTA_SLOTS: usize = 6;
const VORTEX_GAP: Duration = Duration::from_millis(200);
static NEXT_VORTEX: Mutex<Option<Instant>> = Mutex::const_new(None);

async fn vortex_turn() {
    let mut next = NEXT_VORTEX.lock().await;
    if let Some(at) = *next {
        tokio::time::sleep_until(at).await;
    }
    *next = Some(Instant::now() + VORTEX_GAP);
}
const LESTA_HEDGE: Duration = Duration::from_secs(5);

tokio::task_local! {
    /// How many requests of the lookup this is set around are past `Http`'s queue and not yet answered, for a caller
    /// that times a lookup without its queueing (`fetch::progressive`).
    pub(crate) static ON_WIRE: std::cell::Cell<u32>;
}

/// Counts a request in `ON_WIRE` from the end of its queueing to its answer, also when it is dropped before that.
struct OnWire;

impl OnWire {
    fn start() -> Self {
        let _ = ON_WIRE.try_with(|n| n.set(n.get() + 1));
        Self
    }
}

impl Drop for OnWire {
    fn drop(&mut self) {
        let _ = ON_WIRE.try_with(|n| n.set(n.get().saturating_sub(1)));
    }
}

/// The rest of `response`'s body, read no further than the chunk that takes it past `MAX_BODY`.
async fn body(response: &mut reqwest::Response) -> reqwest::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        bytes.extend_from_slice(&chunk);
        if bytes.len() > MAX_BODY {
            break;
        }
    }
    Ok(bytes)
}

/// Parallel backup budget for clients with `concurrency > 2`.
const HEDGE_SLOTS: usize = 2;

#[derive(Default)]
struct HttpMetrics {
    primary: AtomicU64,
    backup: AtomicU64,
    retries: AtomicU64,
    in_flight: AtomicU64,
    peak: AtomicU64,
}

/// Read-only counters of actual network requests made through an `Http` client and its clones.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HttpStats {
    pub primary: u64,
    pub backup: u64,
    pub retries: u64,
    pub in_flight: u64,
    pub peak: u64,
}

struct InFlight<'a>(&'a HttpMetrics);

impl<'a> InFlight<'a> {
    fn enter(metrics: &'a HttpMetrics) -> Self {
        let now = metrics.in_flight.fetch_add(1, Ordering::Relaxed) + 1;
        metrics.peak.fetch_max(now, Ordering::Relaxed);
        Self(metrics)
    }
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.0.in_flight.fetch_sub(1, Ordering::Relaxed);
    }
}

struct Received<'a> {
    response: reqwest::Response,
    whole: Option<Vec<u8>>,
    _flight: InFlight<'a>,
    _hedge: Option<SemaphorePermit<'a>>,
}

#[derive(Clone)]
pub struct Http {
    /// Straight to the host, around any system proxy.
    client: reqwest::Client,
    /// Through the system proxy (reqwest's default), for the hosts in `PROXIED`.
    proxied: reqwest::Client,
    /// Matches whether `proxied` actually routes a given URL through a proxy in this build.
    proxy_matcher: Arc<Matcher>,
    slots: Arc<Semaphore>,
    /// URLs that start with this are Lesta's (tests point it at a server of their own), and take one of `lesta_slots` too.
    lesta: String,
    lesta_slots: Arc<Semaphore>,
    hedge_slots: Arc<Semaphore>,
    next_start: Arc<Mutex<Instant>>,
    started: Arc<AtomicU64>,
    metrics: Arc<HttpMetrics>,
    hedge: Duration,
    pub config: ApiConfig,
    /// Tests: answers requests instead of the network, after a delay; None = the server cannot be reached.
    #[cfg(any(test, feature = "test-util"))]
    pub answer: Option<Arc<dyn Fn(&str) -> (Duration, Option<Value>) + Send + Sync>>,
}

impl Http {
    pub fn new(config: ApiConfig) -> Result<Self> {
        let builder = || reqwest::Client::builder().retry(reqwest::retry::never()).timeout(config.timeout).redirect(reqwest::redirect::Policy::none());
        let hedge_cap = if config.concurrency <= 2 { 0 } else { HEDGE_SLOTS };
        Ok(Self {
            client: builder().no_proxy().build()?,
            proxied: builder().build()?,
            proxy_matcher: Arc::new(Matcher::from_system()),
            slots: Arc::new(Semaphore::new(config.concurrency)),
            lesta: vortex_base(Region::Ru).into(),
            lesta_slots: Arc::new(Semaphore::new(LESTA_SLOTS)),
            hedge_slots: Arc::new(Semaphore::new(hedge_cap)),
            next_start: Arc::new(Mutex::new(Instant::now())),
            started: Arc::new(AtomicU64::new(0)),
            metrics: Arc::new(HttpMetrics::default()),
            hedge: HEDGE,
            config,
            #[cfg(any(test, feature = "test-util"))]
            answer: None,
        })
    }

    /// Number of requests started through this client and its clones.
    pub fn started(&self) -> u64 {
        self.started.load(Ordering::Relaxed)
    }

    /// Snapshot of actual network sends and in-flight counts for this client and its clones.
    pub fn stats(&self) -> HttpStats {
        HttpStats {
            primary: self.metrics.primary.load(Ordering::Relaxed),
            backup: self.metrics.backup.load(Ordering::Relaxed),
            retries: self.metrics.retries.load(Ordering::Relaxed),
            in_flight: self.metrics.in_flight.load(Ordering::Relaxed),
            peak: self.metrics.peak.load(Ordering::Relaxed),
        }
    }

    fn has_proxy_for(&self, url: &str) -> bool {
        let Ok(uri) = url.parse() else { return false };
        self.proxy_matcher.intercept(&uri).is_some()
    }

    async fn pace(&self) {
        let start = {
            let mut next = self.next_start.lock().await;
            let start = (*next).max(Instant::now());
            *next = start + self.config.spacing;
            start
        };
        tokio::time::sleep_until(start).await;
    }

    pub fn wg_url(&self, region: Region, method: &str, params: &[(&str, &str)]) -> Result<String> {
        let base = wg_base(region).ok_or_else(|| anyhow!("此区服使用 Vortex 接口"))?;
        let mut url = reqwest::Url::parse(&format!("{base}{method}/"))?;
        url.query_pairs_mut().extend_pairs(params.iter().copied()).append_pair("application_id", &self.config.application_id);
        Ok(url.into())
    }

    /// GET `url` with `headers`, the host's way first (straight to it, or through the system proxy for those in
    /// `PROXIED`). When no proxy matches `url`, uses `self.client` only without hedging. Otherwise: on primary error
    /// switches immediately on the same primary slot; after `self.hedge` (or `LESTA_HEDGE` for Lesta) races the other
    /// route under bounded hedge slots, keeping permits until the response body finishes.
    async fn get<'a>(&'a self, url: &str, headers: &[(&str, &str)], attempt: u32) -> reqwest::Result<Received<'a>> {
        let lesta = url.starts_with(&self.lesta);
        let vortex = lesta || url.starts_with("https://vortex.");
        if vortex {
            vortex_turn().await;
        }
        let send_leg = |client: &'a reqwest::Client, is_backup: bool, is_retry: bool| async move {
            if is_backup {
                self.metrics.backup.fetch_add(1, Ordering::Relaxed);
                if vortex {
                    vortex_turn().await;
                }
            } else {
                self.metrics.primary.fetch_add(1, Ordering::Relaxed);
                if is_retry {
                    self.metrics.retries.fetch_add(1, Ordering::Relaxed);
                }
            }
            let flight = InFlight::enter(&self.metrics);
            let _wire = OnWire::start();
            let mut resp = headers.iter().fold(client.get(url), |r, (k, v)| r.header(*k, *v)).send().await?;
            let whole = if lesta { Some(body(&mut resp).await?) } else { None };
            Ok::<_, reqwest::Error>((resp, whole, flight))
        };
        let data_ok = |resp: &reqwest::Response| !lesta || resp.status().is_success();

        let has_proxy = self.has_proxy_for(url);
        let host = reqwest::Url::parse(url).ok().and_then(|u| u.host_str().map(str::to_owned)).unwrap_or_default();
        let proxied = has_proxy && PROXIED.lock().unwrap().contains(&host);
        let (way, other) = if proxied { (&self.proxied, &self.client) } else { (&self.client, &self.proxied) };
        if !has_proxy {
            let (response, whole, flight) = send_leg(way, false, attempt > 0).await?;
            return Ok(Received { response, whole, _flight: flight, _hedge: None });
        }

        let record_switch = |proxied: bool, host: &str| {
            if host.is_empty() {
                return;
            }
            let mut hosts = PROXIED.lock().unwrap();
            let (now, was) = if proxied {
                hosts.remove(host);
                ("直连", "系统代理")
            } else {
                hosts.insert(host.to_owned());
                ("系统代理", "直连")
            };
            eprintln!("{host} {was}慢或连不上，这次运行里改走{now}");
        };

        let first = send_leg(way, false, attempt > 0);
        tokio::pin!(first);

        // Stage 2: wait for primary up to `LESTA_HEDGE` (Lesta) or `self.hedge`.
        let hedge_wait = if lesta { LESTA_HEDGE } else { self.hedge };
        let failed = tokio::select! {
            r = &mut first => match r {
                Ok((response, whole, flight)) => return Ok(Received { response, whole, _flight: flight, _hedge: None }),
                Err(e) => Some(e),
            },
            _ = sleep(hedge_wait) => None,
        };

        // Serial failover when primary already failed: no overlap, reuse existing primary slot.
        if let Some(e) = failed {
            self.pace().await;
            let (response, whole, flight) = send_leg(other, true, false).await.map_err(|_| e)?;
            if data_ok(&response) {
                record_switch(proxied, &host);
            }
            return Ok(Received { response, whole, _flight: flight, _hedge: None });
        }

        // Stage 3: primary hit hedge timeout; acquire bounded hedge budget while continuing to poll primary.
        let (hedge_permit, keep_permit_for_body) = if self.config.concurrency <= 2 {
            match self.slots.try_acquire() {
                Ok(permit) => (Some(permit), false),
                Err(_) => {
                    match first.await {
                        Ok((response, whole, flight)) => return Ok(Received { response, whole, _flight: flight, _hedge: None }),
                        Err(e) => {
                            self.pace().await;
                            let (response, whole, flight) = send_leg(other, true, false).await.map_err(|_| e)?;
                            if data_ok(&response) {
                                record_switch(proxied, &host);
                            }
                            return Ok(Received { response, whole, _flight: flight, _hedge: None });
                        }
                    }
                }
            }
        } else {
            let acquired = tokio::select! {
                r = &mut first => match r {
                    Ok((response, whole, flight)) => return Ok(Received { response, whole, _flight: flight, _hedge: None }),
                    Err(e) => {
                        self.pace().await;
                        let (response, whole, flight) = send_leg(other, true, false).await.map_err(|_| e)?;
                        if data_ok(&response) {
                            record_switch(proxied, &host);
                        }
                        return Ok(Received { response, whole, _flight: flight, _hedge: None });
                    }
                },
                permit = self.hedge_slots.acquire() => permit.expect("hedge semaphore closed"),
            };
            (Some(acquired), true)
        };

        // Race backup pacing against primary so a finished primary never waits behind pacing.
        let paced = self.pace();
        tokio::pin!(paced);
        let failed_during_pace = tokio::select! {
            r = &mut first => match r {
                Ok((response, whole, flight)) => return Ok(Received { response, whole, _flight: flight, _hedge: None }),
                Err(e) => Some(e),
            },
            () = &mut paced => None,
        };
        if let Some(e) = failed_during_pace {
            drop(hedge_permit);
            paced.await;
            let (response, whole, flight) = send_leg(other, true, false).await.map_err(|_| e)?;
            if data_ok(&response) {
                record_switch(proxied, &host);
            }
            return Ok(Received { response, whole, _flight: flight, _hedge: None });
        }

        // Stage 4: parallel race between primary and backup.
        let second = send_leg(other, true, false);
        tokio::pin!(second);
        let (switched, response, whole, flight, held_hedge) = tokio::select! {
            r = &mut first => match r {
                Ok((response, whole, flight)) => {
                    drop(hedge_permit);
                    (false, response, whole, flight, None)
                }
                Err(e) => {
                    if !keep_permit_for_body {
                        drop(hedge_permit);
                        let (response, whole, flight) = second.await.map_err(|_| e)?;
                        (true, response, whole, flight, None)
                    } else {
                        let (response, whole, flight) = second.await.map_err(|_| e)?;
                        (true, response, whole, flight, hedge_permit)
                    }
                }
            },
            r = &mut second => match r {
                Ok((response, whole, flight)) if data_ok(&response) => {
                    (true, response, whole, flight, if keep_permit_for_body { hedge_permit } else { None })
                }
                Ok((response, whole, flight)) => {
                    drop(hedge_permit);
                    match first.await {
                        Ok((r1, w1, f1)) => (false, r1, w1, f1, None),
                        Err(_) => (false, response, whole, flight, None),
                    }
                }
                Err(_) => {
                    drop(hedge_permit);
                    let (response, whole, flight) = first.await?;
                    (false, response, whole, flight, None)
                }
            },
        };
        if switched && data_ok(&response) {
            record_switch(proxied, &host);
        }
        Ok(Received { response, whole, _flight: flight, _hedge: held_hedge })
    }

    /// A page or a script as text (ShipTool): one attempt, whoever asks only logs a failure.
    pub async fn text(&self, url: &str) -> Result<String> {
        let _slot = self.slots.acquire().await.expect("semaphore closed");
        self.pace().await;
        self.started.fetch_add(1, Ordering::Relaxed);
        let Received { mut response, whole, _flight, _hedge } = self.get(url, &[], 0).await?;
        if !response.status().is_success() {
            return Err(anyhow!("{url} 返回 HTTP {}", response.status().as_u16()));
        }
        let bytes = match whole {
            Some(bytes) => bytes,
            None => body(&mut response).await?,
        };
        if bytes.len() > MAX_BODY {
            return Err(anyhow!("{url} 响应过大"));
        }
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// WG/vortex style: body must be `{"status":"ok", ...}`.
    pub async fn wg_json(&self, url: &str) -> Result<Value> {
        self.json(url, &[], true).await
    }

    pub async fn json(&self, url: &str, headers: &[(&str, &str)], wg_status: bool) -> Result<Value> {
        let mut attempt = 0;
        loop {
            match self.once(url, headers, wg_status, attempt).await {
                Ok(v) => return Ok(v),
                Err(f) => {
                    if attempt >= self.config.retry_attempts || !f.retry {
                        return Err(f.into());
                    }
                    let backoff = Duration::from_millis((400u64 << attempt).min(4000));
                    sleep(if f.wait > Duration::ZERO { f.wait } else { backoff }).await;
                    attempt += 1;
                }
            }
        }
    }

    async fn once(&self, url: &str, headers: &[(&str, &str)], wg_status: bool, attempt: u32) -> Result<Value, Failure> {
        let lesta = url.starts_with(&self.lesta);
        let _narrow = if lesta { Some(self.lesta_slots.acquire().await.expect("semaphore closed")) } else { None };
        let _slot = self.slots.acquire().await.expect("semaphore closed");
        {
            let mut next = self.next_start.lock().await;
            let start = (*next).max(Instant::now());
            *next = start + if lesta { self.config.spacing.max(VORTEX_GAP) } else { self.config.spacing };
            drop(next);
            tokio::time::sleep_until(start).await;
        }
        self.started.fetch_add(1, Ordering::Relaxed);
        let fail = |message: String, retry: bool| Failure { message, retry, transient: retry, wait: Duration::ZERO };
        #[cfg(debug_assertions)]
        if injected_fault(url) {
            return Err(fail("战绩服务连接失败：模拟故障".into(), true));
        }
        #[cfg(any(test, feature = "test-util"))]
        if let Some(answer) = &self.answer {
            let _wire = OnWire::start();
            let (wait, value) = answer(url);
            sleep(wait).await;
            return value.ok_or_else(|| fail("战绩服务连接失败".into(), true));
        }
        let headers = [&[("X-Requested-With", "XMLHttpRequest"), ("Accept", "application/json")][..], headers].concat();
        let Received { mut response, whole, _flight, _hedge } =
            self.get(url, &headers, attempt).await.map_err(|e| fail(format!("战绩服务连接失败：{}", if e.is_timeout() { "超时".into() } else { e.without_url().to_string() }), true))?;
        let _wire = OnWire::start();
        let status = response.status();
        if !status.is_success() {
            let wait = response
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse::<u64>().ok())
                .map(|s| Duration::from_secs(s.min(10)))
                .unwrap_or_default();
            let retry = status.as_u16() == 429 || status.is_server_error();
            return Err(Failure { message: format!("战绩服务返回 HTTP {}", status.as_u16()), retry, transient: retry, wait });
        }
        let bytes = match whole {
            Some(bytes) => bytes,
            None => body(&mut response).await.map_err(|e| fail(format!("读取响应失败：{}", e.without_url()), true))?,
        };
        if bytes.len() > MAX_BODY {
            return Err(fail("战绩响应过大".into(), false));
        }
        let value: Value = serde_json::from_slice(&bytes).map_err(|_| Failure { transient: true, ..fail("战绩服务返回了非 JSON 内容，请稍后重试".into(), false) })?;
        if wg_status && value["status"] != "ok" {
            let message = value["error"]["message"].as_str().unwrap_or("未知响应").to_string();
            // Deviation from ApeRadar: WG reports throttling with HTTP 200, so retry those two.
            let retry = matches!(message.as_str(), "REQUEST_LIMIT_EXCEEDED" | "SOURCE_NOT_AVAILABLE");
            return Err(fail(format!("战绩服务暂不可用：{message}"), retry));
        }
        Ok(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn test_proxy_matcher() -> Arc<Matcher> {
        Arc::new(Matcher::builder().all("http://127.0.0.1:9").build())
    }

    fn no_proxy_matcher() -> Arc<Matcher> {
        Arc::new(Matcher::builder().build())
    }

    #[tokio::test]
    async fn vortex_five_starts_shared_across_independent_clients() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}/", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            for _ in 0..6 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    let mut buf = [0; 1024];
                    let n = stream.read(&mut buf).unwrap();
                    assert_ne!(n, 0);
                    request.extend_from_slice(&buf[..n]);
                }
                stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 15\r\nConnection: close\r\n\r\n{\"status\":\"ok\"}").unwrap();
            }
        });
        let mut a = Http::new(ApiConfig::vortex()).unwrap();
        let mut b = Http::new(ApiConfig::default()).unwrap();
        a.lesta.clone_from(&base);
        b.lesta.clone_from(&base);
        let start = Instant::now();
        let requests = [&a, &b, &a, &b, &a, &b].map(|client| client.wg_json(&base));
        for answer in futures::future::join_all(requests).await {
            assert!(answer.is_ok());
        }
        server.join().unwrap();
        assert!(start.elapsed() >= Duration::from_secs(1));
    }

    #[tokio::test]
    async fn vortex_proxy_queue_is_not_wire_time_and_errors_hide_the_url() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/?application_id=sample-only", listener.local_addr().unwrap());
        let mut http = Http::new(ApiConfig { retry_attempts: 0, ..Default::default() }).unwrap();
        http.lesta = url.clone();
        http.proxied = http.client.clone();
        http.proxy_matcher = test_proxy_matcher();
        ON_WIRE.scope(std::cell::Cell::new(0), async {
            let request = http.wg_json(&url);
            tokio::pin!(request);
            let server = async {
                use tokio::io::AsyncReadExt;
                let (mut s, _) = listener.accept().await.unwrap();
                s.read_exact(&mut [0u8; 4]).await.unwrap();
                drop(s);
                sleep(Duration::from_millis(80)).await;
                assert_eq!(ON_WIRE.with(std::cell::Cell::get), 0);
                let (mut s, _) = listener.accept().await.unwrap();
                s.read_exact(&mut [0u8; 4]).await.unwrap();
            };
            let (result, _) = tokio::join!(request, server);
            assert!(!result.unwrap_err().to_string().contains("sample-only"));
        }).await;
    }

    #[tokio::test]
    async fn oversized_json_stops_before_the_last_chunk() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            assert!(stream.read(&mut [0; 1024]).unwrap() > 0);
            write!(stream, "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n", MAX_BODY + 1).unwrap();
            // No terminating chunk: waiting for EOF would give a retryable read error.
            stream.write_all(&vec![b' '; MAX_BODY + 1]).unwrap();
        });
        let mut http = Http::new(ApiConfig::default()).unwrap();
        http.client = reqwest::Client::builder().no_proxy().build().unwrap();
        http.proxy_matcher = no_proxy_matcher();
        let err = http.once(&url, &[], true, 0).await.unwrap_err();
        server.join().unwrap();
        assert_eq!(err.message, "战绩响应过大");
        assert!(!err.retry);
        assert_eq!(http.started(), 1);
        assert_eq!(http.stats().in_flight, 0);
    }

    /// A host the direct connection cannot reach is asked through the system proxy, then always so. (The first try is
    /// made to fail by a dead proxy on it, the second goes straight to the test server.)
    #[tokio::test]
    async fn a_host_unreachable_directly_is_asked_through_the_proxy() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://localhost:{}/", listener.local_addr().unwrap().port());
        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                assert!(stream.read(&mut [0; 1024]).unwrap() > 0);
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: 15\r\nConnection: close\r\n\r\n{{\"status\":\"ok\"}}").unwrap();
            }
        });
        let mut http = Http::new(ApiConfig { retry_attempts: 0, ..Default::default() }).unwrap();
        // nothing listens on port 9: the first try is refused at once
        http.client = reqwest::Client::builder().proxy(reqwest::Proxy::all("http://127.0.0.1:9").unwrap()).build().unwrap();
        http.proxied = reqwest::Client::builder().no_proxy().build().unwrap();
        http.proxy_matcher = test_proxy_matcher();
        assert_eq!(http.wg_json(&url).await.unwrap()["status"], "ok");
        assert!(PROXIED.lock().unwrap().contains("localhost"));
        assert_eq!(http.wg_json(&url).await.unwrap()["status"], "ok");
        server.join().unwrap();
    }

    /// A way that does not answer (a proxy that takes the connection and says nothing) is not waited out: after
    /// `HEDGE` the other way is asked alongside, answers, and becomes the host's way.
    #[tokio::test]
    async fn a_slow_way_gives_way_to_the_other_after_the_hedge() {
        // a host of its own, which no other test puts into `PROXIED` or finds there
        let listener = std::net::TcpListener::bind("127.0.0.2:0").unwrap();
        let url = format!("http://127.0.0.2:{}/", listener.local_addr().unwrap().port());
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            assert!(stream.read(&mut [0; 1024]).unwrap() > 0);
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: 15\r\nConnection: close\r\n\r\n{{\"status\":\"ok\"}}").unwrap();
        });
        let mut http = Http::new(ApiConfig { retry_attempts: 0, ..Default::default() }).unwrap();
        http.client = reqwest::Client::builder().proxy(reqwest::Proxy::all(format!("http://{}", silent.local_addr().unwrap())).unwrap()).build().unwrap();
        http.proxied = reqwest::Client::builder().no_proxy().build().unwrap();
        http.proxy_matcher = test_proxy_matcher();
        let began = std::time::Instant::now();
        let got = http.wg_json(&url).await.unwrap();
        let took = began.elapsed();
        server.join().unwrap();
        assert_eq!(got["status"], "ok");
        assert!(took >= HEDGE && took < HEDGE + Duration::from_secs(3), "{took:?}");
        assert!(PROXIED.lock().unwrap().contains("127.0.0.2"));
        drop(silent);
    }

    #[tokio::test(start_paused = true)]
    async fn lesta_is_asked_six_at_a_time_200_ms_apart() {
        let starts = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = starts.clone();
        let mut http = Http::new(ApiConfig { spacing: Duration::ZERO, retry_attempts: 0, ..ApiConfig::vortex() }).unwrap();
        http.answer = Some(Arc::new(move |_: &str| {
            log.lock().unwrap().push(Instant::now());
            (Duration::from_secs(2), Some(serde_json::json!({"status": "ok"})))
        }));
        let ask = |region: Region| {
            let (http, starts) = (http.clone(), starts.clone());
            async move {
                starts.lock().unwrap().clear();
                let url = format!("{}1/", vortex_base(region));
                futures::future::join_all((0..24).map(|_| http.wg_json(&url))).await;
                let at = starts.lock().unwrap().clone();
                let gap = at.windows(2).map(|w| w[1] - w[0]).min().unwrap();
                // every request takes 2 s: the starts within 2 s before one are the requests in flight with it
                let at_once = at.iter().map(|s| at.iter().filter(|o| *o <= s && *s - **o < Duration::from_secs(2)).count()).max().unwrap();
                (at.len(), gap, at_once)
            }
        };
        assert_eq!(ask(Region::Ru).await, (24, VORTEX_GAP, LESTA_SLOTS));
        assert_eq!(ask(Region::Asia).await, (24, Duration::ZERO, 12));
    }

    /// Lesta: a way that sends the headers and then stalls in the body has not answered. After `LESTA_HEDGE` (not
    /// `HEDGE`) the other way is asked alongside, brings the whole body, and becomes the host's way.
    #[tokio::test]
    async fn lesta_takes_the_way_that_brings_the_whole_body() {
        let listener = std::net::TcpListener::bind("127.0.0.3:0").unwrap();
        let url = format!("http://127.0.0.3:{}/", listener.local_addr().unwrap().port());
        let server = std::thread::spawn(move || {
            let (mut stalled, _) = listener.accept().unwrap();
            assert!(stalled.read(&mut [0; 1024]).unwrap() > 0);
            write!(stalled, "HTTP/1.1 200 OK\r\nContent-Length: 15\r\nConnection: close\r\n\r\n{{\"status\"").unwrap();
            let (mut stream, _) = listener.accept().unwrap();
            assert!(stream.read(&mut [0; 1024]).unwrap() > 0);
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: 15\r\nConnection: close\r\n\r\n{{\"status\":\"ok\"}}").unwrap();
            stalled
        });
        let mut http = Http::new(ApiConfig { retry_attempts: 0, ..Default::default() }).unwrap();
        http.lesta = url.clone();
        http.proxy_matcher = test_proxy_matcher();
        let began = std::time::Instant::now();
        let got = http.wg_json(&url).await.unwrap();
        let took = began.elapsed();
        drop(server.join().unwrap());
        assert_eq!(got["status"], "ok");
        assert!(took >= LESTA_HEDGE && took < HEDGE, "{took:?}");
        assert!(PROXIED.lock().unwrap().contains("127.0.0.3"));
    }

    /// Lesta: the other way refusing (a proxy's 502) neither ends the race nor becomes the host's way while the first
    /// way, slow as it is, brings the data.
    #[tokio::test]
    async fn lesta_keeps_a_slow_way_over_one_that_refuses() {
        let listener = std::net::TcpListener::bind("127.0.0.4:0").unwrap();
        let url = format!("http://127.0.0.4:{}/", listener.local_addr().unwrap().port());
        let server = std::thread::spawn(move || {
            let (mut slow, _) = listener.accept().unwrap();
            assert!(slow.read(&mut [0; 1024]).unwrap() > 0);
            let (mut refusing, _) = listener.accept().unwrap();
            assert!(refusing.read(&mut [0; 1024]).unwrap() > 0);
            write!(refusing, "HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
            std::thread::sleep(Duration::from_secs(1));
            write!(slow, "HTTP/1.1 200 OK\r\nContent-Length: 15\r\nConnection: close\r\n\r\n{{\"status\":\"ok\"}}").unwrap();
        });
        let mut http = Http::new(ApiConfig { retry_attempts: 0, ..Default::default() }).unwrap();
        http.lesta = url.clone();
        http.proxy_matcher = test_proxy_matcher();
        let got = http.wg_json(&url).await.unwrap();
        server.join().unwrap();
        assert_eq!(got["status"], "ok");
        assert!(!PROXIED.lock().unwrap().contains("127.0.0.4"));
    }

    #[tokio::test]
    async fn no_effective_proxy_never_starts_backup() {
        let mut http = Http::new(ApiConfig { retry_attempts: 0, spacing: Duration::ZERO, ..Default::default() }).unwrap();
        http.client = reqwest::Client::builder().proxy(reqwest::Proxy::all("http://127.0.0.1:9").unwrap()).build().unwrap();
        http.proxied = reqwest::Client::builder().no_proxy().build().unwrap();
        http.proxy_matcher = no_proxy_matcher();
        let err = http.wg_json("http://127.0.0.3:9/").await;
        assert!(err.is_err());
        let stats = http.stats();
        assert_eq!(stats.primary, 1);
        assert_eq!(stats.backup, 0);
        assert_eq!(stats.in_flight, 0);
    }

    #[test]
    fn no_proxy_bypasses_a_configured_proxy() {
        let mut http = Http::new(ApiConfig::default()).unwrap();
        http.proxy_matcher = Arc::new(Matcher::builder().all("http://127.0.0.1:9").no("example.com,127.0.0.0/8").build());
        assert!(!http.has_proxy_for("https://sub.example.com/api"));
        assert!(!http.has_proxy_for("http://127.0.0.4:8080/"));
        assert!(http.has_proxy_for("https://vortex.worldofwarships.asia/api/accounts/"));
    }

    #[test]
    fn http_proxy_does_not_imply_https_proxy() {
        let mut http = Http::new(ApiConfig::default()).unwrap();
        http.proxy_matcher = Arc::new(Matcher::builder().http("http://127.0.0.1:9").build());
        assert!(http.has_proxy_for("http://vortex.worldofwarships.asia/api/accounts/"));
        assert!(!http.has_proxy_for("https://vortex.worldofwarships.asia/api/accounts/"));
    }

    #[tokio::test]
    async fn hedges_have_two_shared_slots() {
        let primary_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let primary_addr = primary_listener.local_addr().unwrap();
        let backup_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let backup_addr = backup_listener.local_addr().unwrap();

        let (release_tx, release_rx) = tokio::sync::watch::channel(false);
        let primary_hits = Arc::new(AtomicU64::new(0));
        let backup_hits = Arc::new(AtomicU64::new(0));

        // Primary hangs until released.
        {
            let rx_tpl = release_rx.clone();
            let hits = primary_hits.clone();
            tokio::spawn(async move {
                while let Ok((mut s, _)) = primary_listener.accept().await {
                    hits.fetch_add(1, Ordering::SeqCst);
                    let mut rx = rx_tpl.clone();
                    tokio::spawn(async move {
                        let mut buf = [0u8; 512];
                        let _ = s.read(&mut buf).await;
                        let _ = rx.wait_for(|&go| go).await;
                    });
                }
            });
        }
        // Backup also hangs until released so hedge permits stay occupied!
        {
            let rx_tpl = release_rx.clone();
            let hits = backup_hits.clone();
            tokio::spawn(async move {
                while let Ok((mut s, _)) = backup_listener.accept().await {
                    hits.fetch_add(1, Ordering::SeqCst);
                    let mut rx = rx_tpl.clone();
                    tokio::spawn(async move {
                        let mut buf = [0u8; 512];
                        let _ = s.read(&mut buf).await;
                        let _ = rx.wait_for(|&go| go).await;
                        let _ = s
                            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 15\r\nConnection: close\r\n\r\n{\"status\":\"ok\"}")
                            .await;
                    });
                }
            });
        }

        let mut http = Http::new(ApiConfig {
            concurrency: 12,
            spacing: Duration::ZERO,
            retry_attempts: 0,
            timeout: Duration::from_secs(5),
            ..Default::default()
        })
        .unwrap();
        http.hedge = Duration::from_millis(40);
        http.client = reqwest::Client::builder().proxy(reqwest::Proxy::all(format!("http://{primary_addr}")).unwrap()).build().unwrap();
        http.proxied = reqwest::Client::builder().proxy(reqwest::Proxy::all(format!("http://{backup_addr}")).unwrap()).build().unwrap();
        http.proxy_matcher = test_proxy_matcher();

        let url = "http://127.0.0.10:80/test";
        let mut set = tokio::task::JoinSet::new();
        for _ in 0..12 {
            let h = http.clone();
            set.spawn(async move { h.wg_json(url).await });
        }

        // Wait until all 12 primaries and 2 hedges are in flight.
        let deadline = Instant::now() + Duration::from_secs(2);
        while (primary_hits.load(Ordering::SeqCst) < 12 || backup_hits.load(Ordering::SeqCst) < 2) && Instant::now() < deadline {
            sleep(Duration::from_millis(10)).await;
        }
        sleep(Duration::from_millis(80)).await;
        assert_eq!(primary_hits.load(Ordering::SeqCst), 12);
        assert_eq!(backup_hits.load(Ordering::SeqCst), 2, "at most 2 parallel hedges may run");
        assert!(http.stats().peak <= 14, "peak in-flight was {}", http.stats().peak);

        let _ = release_tx.send(true);
        while let Some(res) = set.join_next().await {
            assert_eq!(res.unwrap().unwrap()["status"], "ok");
        }
        assert_eq!(http.stats().in_flight, 0);
        PROXIED.lock().unwrap().remove("127.0.0.10");
    }

    #[tokio::test]
    async fn waiting_for_a_hedge_does_not_hold_a_finished_primary() {
        let primary_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let primary_addr = primary_listener.local_addr().unwrap();
        let backup_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let backup_addr = backup_listener.local_addr().unwrap();

        let (release_third_tx, _) = tokio::sync::broadcast::channel::<()>(1);
        let (release_all_tx, _) = tokio::sync::broadcast::channel::<()>(1);
        let backup_hits = Arc::new(AtomicU64::new(0));

        // Primary: requests for /hang stay blocked until release_all; /third waits for release_third then succeeds.
        {
            let third_rx = release_third_tx.clone();
            let all_rx = release_all_tx.clone();
            tokio::spawn(async move {
                while let Ok((mut s, _)) = primary_listener.accept().await {
                    let mut rx_third = third_rx.subscribe();
                    let mut rx_all = all_rx.subscribe();
                    tokio::spawn(async move {
                        let mut buf = [0u8; 1024];
                        let n = s.read(&mut buf).await.unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]);
                        if req.contains("/third") {
                            let _ = rx_third.recv().await;
                        } else {
                            let _ = rx_all.recv().await;
                        }
                        let _ = s
                            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 15\r\nConnection: close\r\n\r\n{\"status\":\"ok\"}")
                            .await;
                    });
                }
            });
        }
        // Backup hangs until release_all so the 2 hedge slots stay occupied.
        {
            let all_rx = release_all_tx.clone();
            let hits = backup_hits.clone();
            tokio::spawn(async move {
                while let Ok((mut s, _)) = backup_listener.accept().await {
                    hits.fetch_add(1, Ordering::SeqCst);
                    let mut rx = all_rx.subscribe();
                    tokio::spawn(async move {
                        let mut buf = [0u8; 512];
                        let _ = s.read(&mut buf).await;
                        let _ = rx.recv().await;
                    });
                }
            });
        }

        let mut http = Http::new(ApiConfig {
            concurrency: 6,
            spacing: Duration::ZERO,
            retry_attempts: 0,
            timeout: Duration::from_secs(5),
            ..Default::default()
        })
        .unwrap();
        http.hedge = Duration::from_millis(30);
        http.client = reqwest::Client::builder().proxy(reqwest::Proxy::all(format!("http://{primary_addr}")).unwrap()).build().unwrap();
        http.proxied = reqwest::Client::builder().proxy(reqwest::Proxy::all(format!("http://{backup_addr}")).unwrap()).build().unwrap();
        http.proxy_matcher = test_proxy_matcher();

        // Saturate the 2 hedge slots with two hanging requests.
        let h1 = {
            let h = http.clone();
            tokio::spawn(async move { h.wg_json("http://127.0.0.11:80/hang1").await })
        };
        let h2 = {
            let h = http.clone();
            tokio::spawn(async move { h.wg_json("http://127.0.0.11:80/hang2").await })
        };
        let deadline = Instant::now() + Duration::from_secs(2);
        while backup_hits.load(Ordering::SeqCst) < 2 && Instant::now() < deadline {
            sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(backup_hits.load(Ordering::SeqCst), 2);

        // Start a 3rd request; let it reach its hedge timeout (waiting for hedge slot), then let its primary finish.
        let h3 = {
            let h = http.clone();
            tokio::spawn(async move { h.wg_json("http://127.0.0.11:80/third").await })
        };
        sleep(Duration::from_millis(70)).await;
        let _ = release_third_tx.send(());

        // Must complete promptly while the 2 hedge slots are still occupied!
        let third_res = tokio::time::timeout(Duration::from_secs(1), h3).await.expect("finished primary was held by hedge wait");
        assert_eq!(third_res.unwrap().unwrap()["status"], "ok");

        let _ = release_all_tx.send(());
        let _ = h1.await;
        let _ = h2.await;
        assert_eq!(http.stats().in_flight, 0);
        PROXIED.lock().unwrap().remove("127.0.0.11");
    }

    #[tokio::test]
    async fn response_body_keeps_the_flight_permit() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (headers_sent_tx, headers_sent_rx) = tokio::sync::oneshot::channel::<()>();
        let (finish_body_tx, finish_body_rx) = tokio::sync::oneshot::channel::<()>();

        tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 512];
            let _ = s.read(&mut buf).await;
            s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 15\r\nConnection: close\r\n\r\n{\"status\":")
                .await
                .unwrap();
            s.flush().await.unwrap();
            let _ = headers_sent_tx.send(());
            let _ = finish_body_rx.await;
            let _ = s.write_all(b"\"ok\"}").await;
        });

        let mut http = Http::new(ApiConfig { spacing: Duration::ZERO, retry_attempts: 0, ..Default::default() }).unwrap();
        http.proxy_matcher = no_proxy_matcher();
        let url = format!("http://{addr}/");
        let h = http.clone();
        let req = tokio::spawn(async move { h.wg_json(&url).await });

        headers_sent_rx.await.unwrap();
        sleep(Duration::from_millis(30)).await;
        assert_eq!(http.stats().in_flight, 1, "in_flight must stay 1 while body is still streaming");
        assert_eq!(http.slots.available_permits(), http.config.concurrency - 1);

        let _ = finish_body_tx.send(());
        assert_eq!(req.await.unwrap().unwrap()["status"], "ok");
        assert_eq!(http.stats().in_flight, 0);
        assert_eq!(http.slots.available_permits(), http.config.concurrency);
    }

    #[tokio::test]
    async fn cancelling_a_race_releases_every_permit() {
        let primary_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let primary_addr = primary_listener.local_addr().unwrap();
        let backup_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let backup_addr = backup_listener.local_addr().unwrap();
        let backup_hit = Arc::new(AtomicU64::new(0));

        tokio::spawn(async move {
            while let Ok((mut s, _)) = primary_listener.accept().await {
                tokio::spawn(async move {
                    let mut buf = [0u8; 512];
                    let _ = s.read(&mut buf).await;
                    sleep(Duration::from_secs(10)).await;
                });
            }
        });
        {
            let hit = backup_hit.clone();
            tokio::spawn(async move {
                while let Ok((mut s, _)) = backup_listener.accept().await {
                    hit.fetch_add(1, Ordering::SeqCst);
                    tokio::spawn(async move {
                        let mut buf = [0u8; 512];
                        let _ = s.read(&mut buf).await;
                        sleep(Duration::from_secs(10)).await;
                    });
                }
            });
        }

        let mut http = Http::new(ApiConfig {
            concurrency: 6,
            spacing: Duration::ZERO,
            retry_attempts: 0,
            timeout: Duration::from_secs(5),
            ..Default::default()
        })
        .unwrap();
        http.hedge = Duration::from_millis(30);
        http.client = reqwest::Client::builder().proxy(reqwest::Proxy::all(format!("http://{primary_addr}")).unwrap()).build().unwrap();
        http.proxied = reqwest::Client::builder().proxy(reqwest::Proxy::all(format!("http://{backup_addr}")).unwrap()).build().unwrap();
        http.proxy_matcher = test_proxy_matcher();

        let h = http.clone();
        let handle = tokio::spawn(async move { h.wg_json("http://127.0.0.12:80/cancel").await });
        let deadline = Instant::now() + Duration::from_secs(2);
        while backup_hit.load(Ordering::SeqCst) < 1 && Instant::now() < deadline {
            sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(http.stats().in_flight, 2);
        assert_eq!(http.hedge_slots.available_permits(), HEDGE_SLOTS - 1);

        handle.abort();
        let _ = handle.await;
        assert_eq!(http.stats().in_flight, 0);
        assert_eq!(http.slots.available_permits(), 6);
        assert_eq!(http.hedge_slots.available_permits(), HEDGE_SLOTS);
    }

    #[tokio::test]
    async fn retry_metrics_are_not_double_counted() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            for attempt in 0..2 {
                let (mut s, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf).await;
                if attempt == 0 {
                    let _ = s
                        .write_all(b"HTTP/1.1 429 Too Many Requests\r\nRetry-After: 0\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .await;
                } else {
                    let _ = s
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 15\r\nConnection: close\r\n\r\n{\"status\":\"ok\"}")
                        .await;
                }
            }
        });

        let mut http = Http::new(ApiConfig { spacing: Duration::ZERO, retry_attempts: 2, ..Default::default() }).unwrap();
        http.proxy_matcher = no_proxy_matcher();
        let url = format!("http://{addr}/");
        assert_eq!(http.wg_json(&url).await.unwrap()["status"], "ok");
        let stats = http.stats();
        assert_eq!(stats.primary, 2);
        assert_eq!(stats.retries, 1);
        assert_eq!(stats.backup, 0);
        assert_eq!(stats.in_flight, 0);
    }

    #[tokio::test]
    async fn slow_clients_never_exceed_their_shared_limit() {
        let primary_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let primary_addr = primary_listener.local_addr().unwrap();
        let backup_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let backup_addr = backup_listener.local_addr().unwrap();
        let (release_tx, _) = tokio::sync::broadcast::channel::<()>(1);
        let primary_hits = Arc::new(AtomicU64::new(0));
        let backup_hits = Arc::new(AtomicU64::new(0));

        {
            let rx_maker = release_tx.clone();
            let hits = primary_hits.clone();
            tokio::spawn(async move {
                while let Ok((mut s, _)) = primary_listener.accept().await {
                    hits.fetch_add(1, Ordering::SeqCst);
                    let mut rx = rx_maker.subscribe();
                    tokio::spawn(async move {
                        let mut buf = [0u8; 512];
                        let _ = s.read(&mut buf).await;
                        let _ = rx.recv().await;
                        let _ = s
                            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 15\r\nConnection: close\r\n\r\n{\"status\":\"ok\"}")
                            .await;
                    });
                }
            });
        }
        {
            let hits = backup_hits.clone();
            tokio::spawn(async move {
                while let Ok((mut s, _)) = backup_listener.accept().await {
                    hits.fetch_add(1, Ordering::SeqCst);
                    tokio::spawn(async move {
                        let mut buf = [0u8; 512];
                        let _ = s.read(&mut buf).await;
                        let _ = s
                            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 15\r\nConnection: close\r\n\r\n{\"status\":\"ok\"}")
                            .await;
                    });
                }
            });
        }

        let mut http = Http::new(ApiConfig {
            concurrency: 2,
            spacing: Duration::ZERO,
            retry_attempts: 0,
            timeout: Duration::from_secs(5),
            ..Default::default()
        })
        .unwrap();
        http.hedge = Duration::from_millis(30);
        http.client = reqwest::Client::builder().proxy(reqwest::Proxy::all(format!("http://{primary_addr}")).unwrap()).build().unwrap();
        http.proxied = reqwest::Client::builder().proxy(reqwest::Proxy::all(format!("http://{backup_addr}")).unwrap()).build().unwrap();
        http.proxy_matcher = test_proxy_matcher();

        // 2 simultaneous requests fill all 2 slots -> parallel hedge must not start (peak <= 2).
        let h1 = {
            let h = http.clone();
            tokio::spawn(async move { h.wg_json("http://127.0.0.13:80/a").await })
        };
        let h2 = {
            let h = http.clone();
            tokio::spawn(async move { h.wg_json("http://127.0.0.13:80/b").await })
        };
        let deadline = Instant::now() + Duration::from_secs(2);
        while primary_hits.load(Ordering::SeqCst) < 2 && Instant::now() < deadline {
            sleep(Duration::from_millis(10)).await;
        }
        sleep(Duration::from_millis(80)).await;
        assert_eq!(backup_hits.load(Ordering::SeqCst), 0, "saturated concurrency=2 pool must not start extra backup");
        assert!(http.stats().peak <= 2, "peak in-flight was {}", http.stats().peak);

        let _ = release_tx.send(());
        assert_eq!(h1.await.unwrap().unwrap()["status"], "ok");
        assert_eq!(h2.await.unwrap().unwrap()["status"], "ok");
        assert_eq!(http.stats().in_flight, 0);
        PROXIED.lock().unwrap().remove("127.0.0.13");
    }

    #[tokio::test]
    async fn text_uses_the_same_budget() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (first_hit_tx, first_hit_rx) = tokio::sync::oneshot::channel::<()>();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
        let first_hit_tx = Arc::new(std::sync::Mutex::new(Some(first_hit_tx)));
        let release_rx = Arc::new(Mutex::new(Some(release_rx)));
        let hits = Arc::new(AtomicU64::new(0));
        let hits_c = hits.clone();

        tokio::spawn(async move {
            for i in 0..2 {
                let (mut s, _) = listener.accept().await.unwrap();
                hits_c.fetch_add(1, Ordering::SeqCst);
                let first_tx = first_hit_tx.clone();
                let rel_rx = release_rx.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 512];
                    let _ = s.read(&mut buf).await;
                    if i == 0 {
                        if let Some(tx) = first_tx.lock().unwrap().take() {
                            let _ = tx.send(());
                        }
                        if let Some(rx) = rel_rx.lock().await.take() {
                            let _ = rx.await;
                        }
                        let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok").await;
                    } else {
                        let _ = s
                            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 15\r\nConnection: close\r\n\r\n{\"status\":\"ok\"}")
                            .await;
                    }
                });
            }
        });

        let mut http = Http::new(ApiConfig { concurrency: 1, spacing: Duration::ZERO, retry_attempts: 0, ..Default::default() }).unwrap();
        http.proxy_matcher = no_proxy_matcher();
        let url = format!("http://{addr}/");
        let t_handle = {
            let h = http.clone();
            let u = url.clone();
            tokio::spawn(async move { h.text(&u).await })
        };
        first_hit_rx.await.unwrap();
        let j_handle = {
            let h = http.clone();
            let u = url.clone();
            tokio::spawn(async move { h.wg_json(&u).await })
        };
        sleep(Duration::from_millis(50)).await;
        assert_eq!(hits.load(Ordering::SeqCst), 1, "json() must wait for text() holding the single slot");
        assert!(http.stats().peak <= 1);

        let _ = release_tx.send(());
        assert_eq!(t_handle.await.unwrap().unwrap(), "ok");
        assert_eq!(j_handle.await.unwrap().unwrap()["status"], "ok");
        assert_eq!(http.stats().peak, 1);
        assert_eq!(http.stats().in_flight, 0);
    }
}
