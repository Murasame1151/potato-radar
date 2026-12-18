//! Rate-limited JSON client, a port of ApeRadar `WargamingApi.json`:
//! 15 s timeout, 75 ms spacing between request starts, 6 in flight,
//! retries 429/5xx with Retry-After (≤10 s) or 400·2^n ms backoff (≤4 s).
use crate::game::Region;
use anyhow::{anyhow, Result};
use serde_json::Value;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, Semaphore};
use tokio::time::{sleep, Instant};

/// ApeRadar's bundled public application id (config/api.json).
pub const DEFAULT_APPLICATION_ID: &str = "5f42693306300848ab3293643856a0b8";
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
    /// Vortex takes more at once than ApeRadar's 6 / 75 ms: a cold roster of 24 (72 requests) took 8.1 s with those,
    pub fn vortex() -> Self {
        Self { spacing: Duration::from_millis(40), concurrency: 12, ..Default::default() }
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

#[derive(Clone)]
pub struct Http {
    /// Straight to the host, around any system proxy.
    client: reqwest::Client,
    /// Through the system proxy (reqwest's default), for the hosts in `PROXIED`.
    proxied: reqwest::Client,
    slots: Arc<Semaphore>,
    next_start: Arc<Mutex<Instant>>,
    started: Arc<AtomicU64>,
    pub config: ApiConfig,
    /// Tests: answers requests instead of the network, after a delay; None = the server cannot be reached.
    #[cfg(test)]
    pub answer: Option<Arc<dyn Fn(&str) -> (Duration, Option<Value>) + Send + Sync>>,
}

impl Http {
    pub fn new(config: ApiConfig) -> Result<Self> {
        let builder = || reqwest::Client::builder().timeout(config.timeout).redirect(reqwest::redirect::Policy::none());
        Ok(Self {
            client: builder().no_proxy().build()?,
            proxied: builder().build()?,
            slots: Arc::new(Semaphore::new(config.concurrency)),
            next_start: Arc::new(Mutex::new(Instant::now())),
            started: Arc::new(AtomicU64::new(0)),
            config,
            #[cfg(test)]
            answer: None,
        })
    }

    /// Number of requests started through this client and its clones.
    pub fn started(&self) -> u64 {
        self.started.load(Ordering::Relaxed)
    }

    pub fn wg_url(&self, region: Region, method: &str, params: &[(&str, &str)]) -> Result<String> {
        let base = wg_base(region).ok_or_else(|| anyhow!("此区服使用 Vortex 接口"))?;
        let mut url = reqwest::Url::parse(&format!("{base}{method}/"))?;
        url.query_pairs_mut().extend_pairs(params.iter().copied()).append_pair("application_id", &self.config.application_id);
        Ok(url.into())
    }

    /// GET `url` with `headers`, the host's way first (straight to it, or through the system proxy for those in
    /// `PROXIED`). When that fails, the other way at once; when it has not answered in `HEDGE`, the other way alongside
    /// it and whichever answers first is taken. The other way answering makes it the host's way from then on. Without a
    /// proxy set the other way is the same one: a retry.
    async fn get(&self, url: &str, headers: &[(&str, &str)]) -> reqwest::Result<reqwest::Response> {
        let request = |client: &reqwest::Client| headers.iter().fold(client.get(url), |r, (k, v)| r.header(*k, *v)).send();
        let host = reqwest::Url::parse(url).ok().and_then(|u| u.host_str().map(str::to_owned)).unwrap_or_default();
        let proxied = PROXIED.lock().unwrap().contains(&host);
        let (way, other) = if proxied { (&self.proxied, &self.client) } else { (&self.client, &self.proxied) };
        let first = request(way);
        tokio::pin!(first);
        let failed = tokio::select! {
            r = &mut first => match r {
                Ok(r) => return Ok(r),
                Err(e) => Some(e),
            },
            _ = sleep(HEDGE) => None,
        };
        let second = request(other);
        tokio::pin!(second);
        // (the other way answered, the answer)
        let (switched, answer) = match failed {
            Some(e) => (true, second.await.map_err(|_| e)),
            None => tokio::select! {
                r = &mut first => match r {
                    Ok(r) => (false, Ok(r)),
                    Err(e) => (true, second.await.map_err(|_| e)),
                },
                r = &mut second => match r {
                    Ok(r) => (true, Ok(r)),
                    Err(_) => (false, first.await),
                },
            },
        };
        if switched && answer.is_ok() {
            let mut hosts = PROXIED.lock().unwrap();
            let (now, was) = if proxied { hosts.remove(&host); ("直连", "系统代理") } else { hosts.insert(host.clone()); ("系统代理", "直连") };
            eprintln!("{host} {was}慢或连不上，这次运行里改走{now}");
        }
        answer
    }

    /// A page or a script as text (ShipTool): one attempt, whoever asks only logs a failure.
    pub async fn text(&self, url: &str) -> Result<String> {
        let response = self.get(url, &[]).await?;
        if !response.status().is_success() {
            return Err(anyhow!("{url} 返回 HTTP {}", response.status().as_u16()));
        }
        Ok(response.text().await?)
    }

    /// WG/vortex style: body must be `{"status":"ok", ...}`.
    pub async fn wg_json(&self, url: &str) -> Result<Value> {
        self.json(url, &[], true).await
    }

    pub async fn json(&self, url: &str, headers: &[(&str, &str)], wg_status: bool) -> Result<Value> {
        let mut attempt = 0;
        loop {
            match self.once(url, headers, wg_status).await {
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

    async fn once(&self, url: &str, headers: &[(&str, &str)], wg_status: bool) -> Result<Value, Failure> {
        let _slot = self.slots.acquire().await.expect("semaphore closed");
        {
            let mut next = self.next_start.lock().await;
            let start = (*next).max(Instant::now());
            *next = start + self.config.spacing;
            drop(next);
            tokio::time::sleep_until(start).await;
        }
        self.started.fetch_add(1, Ordering::Relaxed);
        let fail = |message: String, retry: bool| Failure { message, retry, transient: retry, wait: Duration::ZERO };
        #[cfg(debug_assertions)]
        if injected_fault(url) {
            return Err(fail("战绩服务连接失败：模拟故障".into(), true));
        }
        #[cfg(test)]
        if let Some(answer) = &self.answer {
            let (wait, value) = answer(url);
            sleep(wait).await;
            return value.ok_or_else(|| fail("战绩服务连接失败".into(), true));
        }
        let headers = [&[("X-Requested-With", "XMLHttpRequest"), ("Accept", "application/json")][..], headers].concat();
        let mut response = self.get(url, &headers).await.map_err(|e| fail(format!("战绩服务连接失败：{}", if e.is_timeout() { "超时".into() } else { e.to_string() }), true))?;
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
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|e| fail(format!("读取响应失败：{e}"), true))? {
            if chunk.len() > MAX_BODY - bytes.len() {
                return Err(fail("战绩响应过大".into(), false));
            }
            bytes.extend_from_slice(&chunk);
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
        let err = http.once(&url, &[], true).await.unwrap_err();
        server.join().unwrap();
        assert_eq!(err.message, "战绩响应过大");
        assert!(!err.retry);
        assert_eq!(http.started(), 1);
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
        let began = std::time::Instant::now();
        let got = http.wg_json(&url).await.unwrap();
        let took = began.elapsed();
        server.join().unwrap();
        assert_eq!(got["status"], "ok");
        assert!(took >= HEDGE && took < HEDGE + Duration::from_secs(3), "{took:?}");
        assert!(PROXIED.lock().unwrap().contains("127.0.0.2"));
        drop(silent);
    }
}
