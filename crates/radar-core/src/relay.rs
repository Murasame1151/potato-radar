//! fetched, and now and then look one account up for it. Every failure falls back to fetching directly.
use crate::fetch::{Options, RawPlayer, Status};
use crate::game::Region;
use crate::plan_a::Mode;
use anyhow::{bail, Context, Result};
use flate2::{write::GzEncoder, Compression};
use relay_proto::*;
use serde::{de::DeserializeOwned, Serialize};
use std::collections::VecDeque;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub use relay_proto::{Answer, UrgentAnswer, UrgentLimit, UrgentPlayer, HEDGE_MS, LADDER_FRESH, TASK_GAP, URGENT_WAIT_SECS, URGENT_WINDOW};

/// Where the cache is unless a signed address file says otherwise (`relay-place.json`, written by the app).
/// The name first (Cloudflare DNS only, no proxy: the client trusts the cache's own CA alone), the address if the
/// name does not resolve.
const DEFAULT_URLS: &[&str] = &["https://radar.simohara.fun", "https://129.221.181.165"];
const DEFAULT_CA: &str = include_str!("../assets/relay-ca.pem");
pub const PLACE_FILE: &str = "relay-place.json";
const KEY_FILE: &str = "relay-key.txt";
/// After this many failures in a row the cache is left alone for a while.
const FAILS: u32 = 3;
const REST_SECS: u64 = 600;

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// What one battle's vortex lookups brought, for the upload (`fetch::Clients::sink`).
#[derive(Default)]
pub struct Sink {
    pub stats: Vec<(u64, Stats)>,
    pub clans: Vec<(u64, PlayerClan)>,
}

/// Result of `Relay::urgent`.
#[derive(Debug, Clone)]
pub enum UrgentOutcome {
    Answer(UrgentAnswer),
    Limited(u64),
    Failed,
}

pub struct Relay {
    http: reqwest::Client,
    /// Plain vortex, for verification tasks.
    vortex: reqwest::Client,
    urls: Vec<String>,
    key_file: PathBuf,
    key: tokio::sync::Mutex<Option<String>>,
    tasks: Mutex<VecDeque<Task>>,
    fails: AtomicU32,
    rest_until: AtomicU64,
    urgent_until: AtomicU64,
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

impl Relay {
    pub fn new(data: &Path) -> Result<Self> {
        let place = place(data);
        let http = reqwest::Client::builder()
            .tls_built_in_root_certs(place.public)
            .add_root_certificate(reqwest::Certificate::from_pem(place.ca.as_bytes())?)
            .https_only(true)
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(10))
            .http2_keep_alive_interval(Duration::from_secs(30))
            .pool_idle_timeout(Duration::from_secs(300))
            .build()?;
        Self::with_http(data, place.urls, http)
    }

    #[cfg(test)]
    fn new_plain_for_test(data: &Path) -> Result<Self> {
        let place = place(data);
        let http = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(10))
            .http2_keep_alive_interval(Duration::from_secs(30))
            .pool_idle_timeout(Duration::from_secs(300))
            .build()?;
        Self::with_http(data, place.urls, http)
    }

    fn with_http(data: &Path, urls: Vec<String>, http: reqwest::Client) -> Result<Self> {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert("X-Requested-With", "XMLHttpRequest".parse()?);
        headers.insert("Accept", "application/json".parse()?);
        let vortex = reqwest::Client::builder().default_headers(headers).timeout(Duration::from_secs(15)).redirect(reqwest::redirect::Policy::none()).build()?;
        Ok(Self { http, vortex, urls, key_file: data.join(KEY_FILE), key: tokio::sync::Mutex::new(None), tasks: Mutex::default(), fails: AtomicU32::new(0), rest_until: AtomicU64::new(0), urgent_until: AtomicU64::new(0) })
    }

    /// Registers and opens the connection ahead of the first battle, so its lookup is not the one that waits.
    pub async fn warm(&self) {
        let r = self.key().await;
        self.outcome(&r);
        if let Err(e) = r {
            eprintln!("共享缓存连不上，先自己拉: {e:#}");
        }
    }

    /// Off for a while after failures in a row.
    pub fn resting(&self) -> bool {
        now() < self.rest_until.load(Relaxed)
    }

    /// Seconds left in the client-side 15-minute urgent request window (0 = allowed to send).
    pub fn urgent_wait(&self) -> u64 {
        self.urgent_until.load(Relaxed).saturating_sub(now())
    }

    fn outcome<T>(&self, r: &Result<T>) {
        if r.is_ok() {
            self.fails.store(0, Relaxed);
        } else if self.fails.fetch_add(1, Relaxed) + 1 >= FAILS {
            self.fails.store(0, Relaxed);
            self.rest_until.store(now() + REST_SECS, Relaxed);
        }
    }

    async fn send_timeout(&self, path: &str, body: Option<Vec<u8>>, key: Option<&str>, timeout: Option<Duration>) -> Result<reqwest::Response> {
        let mut last = None;
        for base in &self.urls {
            let url = format!("{base}{path}");
            let mut req = match &body {
                Some(b) => self.http.post(&url).header("content-type", "application/json").header("content-encoding", "gzip").body(gzip(b)?),
                None => self.http.get(&url),
            };
            if let Some(t) = timeout {
                req = req.timeout(t);
            }
            if let Some(k) = key {
                req = req.bearer_auth(k);
            }
            match req.send().await {
                Ok(r) => return Ok(r),
                Err(e) => last = Some(e),
            }
        }
        Err(last.map_or_else(|| anyhow::anyhow!("no address for the cache"), Into::into))
    }

    async fn send(&self, path: &str, body: Option<Vec<u8>>, key: Option<&str>) -> Result<reqwest::Response> {
        self.send_timeout(path, body, key, None).await
    }

    /// This install's key, registered on first use (a second or so of proof of work).
    async fn key(&self) -> Result<String> {
        let mut held = self.key.lock().await;
        if let Some(k) = held.as_ref() {
            return Ok(k.clone());
        }
        if let Some(k) = std::fs::read_to_string(&self.key_file).ok().map(|s| s.trim().to_string()).filter(|s| s.contains('.')) {
            *held = Some(k.clone());
            return Ok(k);
        }
        let c: Challenge = self.send("/v1/challenge", None, None).await?.error_for_status()?.json().await?;
        let seed = c.seed.clone();
        let nonce = tokio::task::spawn_blocking(move || pow_solve(&seed, c.bits)).await?;
        let body = serde_json::to_vec(&Hello { seed: c.seed, nonce })?;
        let w: Welcome = self.send("/v1/hello", Some(body), None).await?.error_for_status()?.json().await?;
        crate::cache::replace(&self.key_file, &w.key)?;
        *held = Some(w.key.clone());
        Ok(w.key)
    }

    async fn call<Q: Serialize, R: DeserializeOwned>(&self, path: &str, q: &Q) -> Result<Option<R>> {
        let body = serde_json::to_vec(q)?;
        let key = self.key().await?;
        let r = self.send(path, Some(body.clone()), Some(&key)).await?;
        let r = if r.status() == reqwest::StatusCode::UNAUTHORIZED {
            // the server forgot the key (a new database): a new one, once
            *self.key.lock().await = None;
            std::fs::remove_file(&self.key_file).ok();
            let key = self.key().await?;
            self.send(path, Some(body), Some(&key)).await?
        } else {
            r
        };
        match r.status().as_u16() {
            204 => Ok(None),
            200 => Ok(Some(r.json().await?)),
            s => bail!("the cache answered HTTP {s}"),
        }
    }

    /// One battle's lookup. None when the cache is resting, down or says no: the battle goes on without it.
    pub async fn lookup(&self, region: Region, accounts: Vec<u64>, clans_of: Vec<u64>, ladders: Vec<u64>) -> Option<Answer> {
        if region != Region::Asia || self.resting() || (accounts.is_empty() && clans_of.is_empty() && ladders.is_empty()) {
            return None;
        }
        let q = Lookup { region: region.code().into(), accounts, clans_of, ladders, help: true, recent: vec![] };
        let r = self.call::<_, Answer>("/v1/lookup", &q).await.and_then(|a| a.context("empty answer"));
        self.outcome(&r);
        let mut a = r.map_err(|e| eprintln!("共享缓存没回: {e:#}")).ok()?;
        if let Some(t) = a.task.take() {
            self.tasks.lock().unwrap().push_back(t);
        }
        Some(a)
    }

    /// Asks the server to fetch players whose local lookup failed (`POST /v1/urgent`).
    /// Sent for every region (the server logs non-Asia requests as unsupported without fetching).
    pub async fn urgent(&self, region: Region, players: Vec<UrgentPlayer>) -> UrgentOutcome {
        if self.resting() || self.urgent_wait() > 0 || players.is_empty() {
            return UrgentOutcome::Failed;
        }
        let body = match serde_json::to_vec(&UrgentRequest { region: region.code().into(), players }) {
            Ok(b) => b,
            Err(_) => return UrgentOutcome::Failed,
        };
        let timeout = Some(Duration::from_secs(URGENT_WAIT_SECS + 10));
        let key = match self.key().await {
            Ok(k) => k,
            Err(e) => {
                let err: Result<()> = Err(e);
                self.outcome(&err);
                return UrgentOutcome::Failed;
            }
        };
        let mut resp = self.send_timeout("/v1/urgent", Some(body.clone()), Some(&key), timeout).await;
        if let Ok(r) = &resp {
            if r.status() == reqwest::StatusCode::UNAUTHORIZED {
                *self.key.lock().await = None;
                std::fs::remove_file(&self.key_file).ok();
                if let Ok(new_key) = self.key().await {
                    resp = self.send_timeout("/v1/urgent", Some(body), Some(&new_key), timeout).await;
                }
            }
        }
        match resp {
            Ok(r) if r.status() == reqwest::StatusCode::OK => match r.json::<UrgentAnswer>().await {
                Ok(ans) => {
                    self.outcome(&Ok(()));
                    self.urgent_until.store(now() + URGENT_WINDOW, Relaxed);
                    UrgentOutcome::Answer(ans)
                }
                Err(e) => {
                    let err: Result<()> = Err(e.into());
                    self.outcome(&err);
                    UrgentOutcome::Failed
                }
            },
            Ok(r) if r.status() == reqwest::StatusCode::TOO_MANY_REQUESTS => {
                let header_wait = r.headers().get("retry-after").and_then(|v| v.to_str().ok()).and_then(|s| s.trim().parse::<u64>().ok());
                let body_wait = r.json::<UrgentLimit>().await.ok().map(|l| l.retry_after);
                let wait = body_wait.or(header_wait).unwrap_or(URGENT_WINDOW).clamp(1, URGENT_WINDOW);
                self.urgent_until.store(now() + wait, Relaxed);
                UrgentOutcome::Limited(wait)
            }
            Ok(r) => {
                let s = r.status().as_u16();
                let err: Result<()> = Err(anyhow::anyhow!("urgent HTTP {s}"));
                self.outcome(&err);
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

    /// What one account played lately, from the cache's daily snapshots; none when it has no two of them, or is off.
    pub async fn recent(&self, region: Region, id: u64) -> Option<Recents> {
        if region != Region::Asia || self.resting() {
            return None;
        }
        let q = Lookup { region: region.code().into(), recent: vec![id], ..Default::default() };
        let r = self.call::<_, Answer>("/v1/lookup", &q).await.and_then(|a| a.context("empty answer"));
        self.outcome(&r);
        r.map_err(|e| eprintln!("共享缓存没回近期战绩: {e:#}")).ok()?.recent.into_iter().find(|x| x.id == id)
    }

    /// What this battle fetched itself, for the ids the ticket covers.
    pub async fn upload(&self, ticket: &str, stats: Vec<(u64, Stats)>, clans: Vec<(u64, PlayerClan)>) {
        if (stats.is_empty() && clans.is_empty()) || self.resting() {
            return;
        }
        let n = stats.len() + clans.len();
        let r = self.call::<_, ()>("/v1/upload", &Upload { ticket: ticket.into(), stats, clans_of: clans }).await;
        match r {
            Ok(_) => eprintln!("共享缓存：传上去 {n} 条"),
            Err(e) => eprintln!("共享缓存上传失败: {e:#}"),
        }
    }

    /// it go. True when taken.
    pub async fn beat(&self, region: Option<Region>, version: &str) -> bool {
        if self.resting() {
            return false;
        }
        let r = self.call::<_, ()>("/v1/beat", &Beat { region: region.map(|r| r.code().into()), version: Some(version.into()) }).await;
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
        self.put_bytes("/v1/pack", fingerprint, start, sealed.into_bytes(), Duration::from_secs(10)).await
    }

    /// The battle made again from the client's own replay and sealed, as the server asked after its pack; the HTTP status.
    pub async fn put_again(&self, fingerprint: &str, start: u64, sealed: radar_seal_sys::SealedPack) -> Result<u16> {
        Ok(self.put_bytes("/v1/again", fingerprint, start, sealed.into_bytes(), Duration::from_secs(10)).await?.0)
    }

    async fn put_bytes(&self, path: &str, fingerprint: &str, start: u64, bytes: Vec<u8>, timeout: Duration) -> Result<(u16, bool)> {
        let post = |key: String| {
            let bytes = bytes.clone();
            async move {
                let mut last = None;
                for base in &self.urls {
                    let req = self.http.post(format!("{base}{path}")).bearer_auth(&key).timeout(timeout).header("content-type", "application/octet-stream").header("x-battle", fingerprint).header("x-start", start.to_string());
                    match req.body(bytes.clone()).send().await {
                        Ok(r) => return Ok((r.status().as_u16(), r.headers().get("x-again").is_some_and(|v| v == "1"))),
                        Err(e) => last = Some(e),
                    }
                }
                Err(last.map_or_else(|| anyhow::anyhow!("no address for the cache"), Into::into))
            }
        };
        let mut r = post(self.key().await?).await;
        if matches!(r, Ok((401, _))) {
            // the server forgot the key (a new database): a new one, once
            *self.key.lock().await = None;
            std::fs::remove_file(&self.key_file).ok();
            r = post(self.key().await?).await;
        }
        // a server that is down, busy or full makes the client rest like failed lookups do
        let answered: Result<()> = if matches!(r, Ok((s, _)) if s < 500 && s != 429) { Ok(()) } else { Err(anyhow::anyhow!("no")) };
        self.outcome(&answered);
        r
    }

    /// A verification task is waiting.
    pub fn has_task(&self) -> bool {
        !self.tasks.lock().unwrap().is_empty()
    }

    /// Looks one account up on vortex, as asked, and says what it found. Call it only when idle.
    pub async fn work(&self) {
        let Some(t) = self.tasks.lock().unwrap().pop_front() else { return };
        let Some(base) = (t.region == "asia").then_some(crate::api::vortex_base(Region::Asia)) else { return };
        let url = match t.what {
            What::Stats => format!("{base}{}/", t.account),
            What::Clan => format!("{base}{}/clans/", t.account),
        };
        let found = match self.vortex.get(&url).send().await {
            Ok(r) if r.status().as_u16() == 404 => Found::Gone,
            Ok(r) if r.status().is_success() => match (t.what, r.json::<serde_json::Value>().await) {
                (What::Stats, Ok(v)) => Account::from_vortex(&v["data"][t.account.to_string()]).map_or(Found::Failed, Found::Stats),
                (What::Clan, Ok(v)) if v["data"].is_object() => Found::Clan(v["data"]["clan_id"].as_u64()),
                _ => Found::Failed,
            },
            _ => Found::Failed,
        };
        if let Err(e) = self.call::<_, ()>("/v1/report", &Report { task: t.id, found }).await {
            eprintln!("共享缓存：复查结果没送到: {e:#}");
        }
    }
}

/// A cached record as the row it stands for, the way `RawPlayer::read_account` reads vortex.
pub fn row(name: &str, id: u64, s: &Stats, opts: Options) -> RawPlayer {
    let a = &s.account;
    let status = if a.hidden { Status::Hidden } else { Status::Ready };
    let deep = (opts.mode == Mode::Full).then(|| a.deep.clone()).flatten();
    RawPlayer { account_id: Some(id.to_string()), status, overall: a.pvp, solo: a.solo, ships: s.ships.clone(), karma: a.karma.filter(|_| opts.karma && !a.hidden), base_xp: a.base_xp.filter(|_| !a.hidden), deep, ..RawPlayer::new(name) }
}

/// Days a week from the cache may span and still stand for 近7天: a snapshot is not taken every day.
const WEEK_DAYS: std::ops::RangeInclusive<u64> = 7..=10;

/// The cache's last week as the seven-day row (`Some(None)`: no battles in it); none when its span is not about a week,
/// and Yuyuko is asked instead. PR without padding, where the expected table is at hand.
pub fn week(r: &Recents, expected: Option<&crate::expected::ExpectedMap>) -> Option<Option<crate::fetch::Recent>> {
    let w = r.week.as_ref()?;
    let days = (w.to.saturating_sub(w.from) + 43_200) / 86_400;
    if !WEEK_DAYS.contains(&days) {
        return None;
    }
    let b = w.pvp.battles as f64;
    Some((w.pvp.battles > 0).then(|| crate::fetch::Recent {
        days: days as u32,
        battles: w.pvp.battles,
        win_rate: 100.0 * w.pvp.wins as f64 / b,
        avg_damage: w.pvp.damage as f64 / b,
        pr: expected.and_then(|e| crate::rating::overall_ratios(&w.ships, e)).map(crate::rating::pr),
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
    players.iter().enumerate().filter(|(_, p)| p.status != Status::Bot).filter_map(|(i, p)| Some((i, p.account_id.as_ref()?.parse().ok()?))).collect()
}

/// Sorts `answer`'s records onto the roster. A fresh row in the full mode carries the clan membership when that is
/// fresh too; without it the minute-5 lookup asks vortex as before.
pub fn round(answer: &Answer, players: &[RawPlayer], opts: Options) -> Round {
    let at: std::collections::HashMap<u64, usize> = ids(players).into_iter().map(|(i, id)| (id, i)).collect();
    let clans: std::collections::HashMap<u64, &PlayerClan> = answer.clans_of.iter().filter(|h| h.fresh(CLAN_FRESH)).map(|h| (h.id, &h.data)).collect();
    let mut out = Round::default();
    for h in answer.accounts.iter().filter(|h| h.age < SHOWN) {
        let Some(&i) = at.get(&h.id) else { continue };
        let mut r = row(&players[i].name, h.id, &h.data, opts);
        if h.fresh(STATS_FRESH) {
            if opts.mode == Mode::Full {
                r.clan = clans.get(&h.id).map(|c| (*c).clone());
            }
            out.fresh.push((i, r, h.age));
        } else {
            out.shown.push((i, r));
        }
    }
    out
}

/// Failed or unfound players from a battle to send in one `POST /v1/urgent` request.
pub fn urgent_players(players: &[RawPlayer]) -> Vec<(usize, UrgentPlayer)> {
    players
        .iter()
        .enumerate()
        .filter(|(_, p)| matches!(p.status, Status::Unavailable | Status::NotFound))
        .take(MOST_IDS)
        .map(|(i, p)| {
            let id = p.account_id.as_deref().and_then(|s| s.parse::<u64>().ok()).filter(|id| *id > 0);
            let name = id.is_none().then(|| p.name.clone());
            (i, UrgentPlayer { id, name, reason: p.failure_reason() })
        })
        .collect()
}

/// Applies the records answered by `POST /v1/urgent` to still-missing rows, returning `(roster_index, age)`.
pub fn apply_urgent(answer: &UrgentAnswer, asked: &[(usize, UrgentPlayer)], players: &mut [RawPlayer], opts: Options) -> Vec<(usize, u64)> {
    if answer.unsupported {
        return Vec::new();
    }
    let by_id: std::collections::HashMap<u64, &Hit<Stats>> = answer.accounts.iter().map(|h| (h.id, h)).collect();
    let mut filled = Vec::new();
    for (idx, up) in asked {
        let Some(p) = players.get_mut(*idx) else { continue };
        if !matches!(p.status, Status::Unavailable | Status::NotFound) {
            continue;
        }
        let id = up.id.or_else(|| up.name.as_ref().and_then(|n| answer.names.get(&n.trim().to_lowercase()).copied()));
        let Some(hit) = id.and_then(|id| by_id.get(&id)) else { continue };
        let fresh = row(&p.name, hit.id, &hit.data, opts);
        p.apply(crate::fetch::Update::Stats(fresh));
        filled.push((*idx, hit.age));
    }
    filled
}

#[cfg(test)]
mod tests {
    use super::*;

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
        // two days of history, or three weeks between snapshots: Yuyuko's turn
        assert!(week(&played(0, 2 * d, 40), None).is_none() && week(&played(0, 21 * d, 40), None).is_none());
        assert!(week(&Recents { id: 1, week: None, month: None }, None).is_none());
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
            let first = a.lookup(Region::Asia, vec![id], vec![], vec![]).await.expect("the first lookup");
            assert!(first.accounts.is_empty());
            let ticket = first.ticket.expect("a ticket for the miss");
            let ships: Ships = [("1".to_string(), Combat { battles: 10, wins: 6, damage: 500_000, frags: 7, survived: 4 })].into();
            let stats = Stats { account: Account { pvp: Combat { battles: 10, wins: 6, damage: 500_000, frags: 7, survived: 4 }, karma: Some(3), ..Default::default() }, ships };
            assert!(check::sound(&stats));
            a.upload(&ticket, vec![(id, stats.clone())], vec![]).await;
            let second = b.lookup(Region::Asia, vec![id], vec![], vec![]).await.expect("the second lookup");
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

        let mut not_found = RawPlayer::new(" MissingOne ");
        not_found.status = Status::NotFound;

        let mut players = vec![ready, hidden, bot, unavail, not_found];
        let asked = urgent_players(&players);
        assert_eq!(asked.len(), 2);
        assert_eq!((asked[0].0, asked[0].1.id, asked[0].1.name.as_deref(), asked[0].1.reason.as_str()), (3, Some(12), None, "timeout"));
        assert_eq!((asked[1].0, asked[1].1.id, asked[1].1.name.as_deref(), asked[1].1.reason.as_str()), (4, None, Some(" MissingOne "), "not_found"));

        let s12 = Stats { account: Account { pvp: Combat { battles: 20, wins: 11, damage: 1_000_000, frags: 15, survived: 8 }, ..Default::default() }, ships: Ships::new() };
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
        relay.urgent_until.store(0, Relaxed);
        match relay.urgent(Region::Eu, req).await {
            UrgentOutcome::Answer(a) => assert!(a.unsupported),
            other => panic!("expected Answer(unsupported), got {other:?}"),
        }
        assert!(relay.urgent_wait() > URGENT_WINDOW - 5);
        srv.await.unwrap();
        let _ = std::fs::remove_dir_all(&dir);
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

        // Case A: http://127.0.0.1:<port> with empty CA -> fails Relay::new (or fails without hitting server)
        std::fs::write(dir.join(PLACE_FILE), serde_json::to_vec(&Place { urls: vec![format!("http://{addr}")], ca: String::new(), issued: 1, public: false }).unwrap()).unwrap();
        if let Ok(r) = Relay::new(&dir) {
            let res = r.urgent(Region::Asia, vec![UrgentPlayer { id: Some(12), name: None, reason: "timeout".into() }]).await;
            assert!(matches!(res, UrgentOutcome::Failed), "expected Failed, got {res:?}");
        }
        assert_eq!(hits.load(Ordering::Relaxed), 0, "Case A must not connect over plain HTTP");

        // Case B: authority-confusion bypass http://127.0.0.1:80@evil.invalid
        std::fs::write(dir.join(PLACE_FILE), serde_json::to_vec(&Place { urls: vec!["http://127.0.0.1:80@evil.invalid".into()], ca: String::new(), issued: 1, public: false }).unwrap()).unwrap();
        if let Ok(r) = Relay::new(&dir) {
            let res = r.urgent(Region::Asia, vec![UrgentPlayer { id: Some(12), name: None, reason: "timeout".into() }]).await;
            assert!(matches!(res, UrgentOutcome::Failed), "Case B must not succeed");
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
}
