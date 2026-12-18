//! Player lookup the way ApeRadar 2.1.0 does it: vortex for each player's account id, stats, karma and ships,
//! with the public API as the fallback (ApeRadar's older `wgGroup`). Unlike ApeRadar every ship is fetched (PR and
//! average tier need them), and seven-day stats optionally come from Yuyuko.
mod full;
mod parse;
mod progressive;
pub mod ranked;
mod requests;

pub use full::{fetch_clan_infos, fetch_full_inputs, FullFetch, FULL_TRIES};
pub use parse::{parse_clan_info, parse_combat, parse_deep, parse_iso_unix, parse_vortex_clan, parse_wg_clan_account, parse_wg_ships};
pub use progressive::fetch_progressive;
pub use requests::{clan_info, YUYUKO_URL};

use crate::api::{ApiConfig, Http};
use crate::plan_a::Mode;
use anyhow::Result;
use parse::{is_hidden, karma_of};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::time::{Duration, Instant};

pub use relay_proto::Combat;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Status {
    Ready,
    Hidden,
    NotFound,
    Bot,
    Unavailable,
}

/// Yuyuko seven-day PVP totals; `days` = days with records.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Recent {
    pub days: u32,
    pub battles: u64,
    pub win_rate: f64,
    pub avg_damage: f64,
    pub pr: Option<f64>,
}

/// One account's Yuyuko seven-day stats, asked for when the user opens his row (`cache::seven_days`).
pub async fn seven_days(region: crate::game::Region, id: &str) -> Result<Option<Recent>> {
    requests::yuyuko_recent(&Http::new(ApiConfig::default())?, region, id).await
}

pub use radar_model_sys::{ClanInfo, DeepStats, PlayerClan};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RawPlayer {
    pub name: String,
    pub account_id: Option<String>,
    pub status: Status,
    pub error: Option<String>,
    pub overall: Combat,
    pub solo: Combat,
    pub ships: HashMap<String, Combat>,
    pub karma: Option<i64>,
    pub recent: Option<Recent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deep: Option<DeepStats>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clan: Option<PlayerClan>,
    /// Random battles' base experience (vortex `pvp.original_exp`); the public API has no such number (its `xp` is
    /// vortex's `premium_exp`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_xp: Option<u64>,
    /// What is still being fetched for this player: "stats" and / or "extras". Never stored.
    #[serde(skip)]
    pub pending: Vec<String>,
    /// The stats lookup failed for a reason that may pass by itself (`Refetch` asks again). Never stored.
    #[serde(skip)]
    pub transient: bool,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Options {
    pub karma: bool,
    /// Yuyuko seven-day stats.
    pub yuyuko: bool,
    pub mode: Mode,
}

impl Options {
    /// What a battle of `arena` is looked up with: a clan battle asks for no clans and no deep stats, nothing reads
    pub fn of(self, arena: &crate::arena::Arena) -> Self {
        if arena.clan() { Self { mode: Mode::NoApi, ..self } } else { self }
    }
}

/// One thing that arrived for one player.
#[derive(Debug, Clone)]
pub enum Update {
    /// The stats lookup is over for this player: status, overall and per-ship stats, karma, or why not.
    Stats(RawPlayer),
    /// Karma and seven-day stats; None where it was not asked for or the lookup failed, and what the player already
    /// has then stays. `Some(None)` = the service has no seven-day stats for this player (the UI shows a dash).
    Extras(Option<i64>, Option<Option<Recent>>),
    /// `Extras` plus `Mode::Full`'s deep account stats and clan membership.
    ExtrasFull {
        karma: Option<i64>,
        recent: Option<Option<Recent>>,
        deep: Option<DeepStats>,
        clan: Option<PlayerClan>,
    },
}

impl RawPlayer {
    /// Nothing fetched yet: a name, and whether it is one of the game's bots.
    pub fn new(name: &str) -> Self {
        let status = if name.starts_with(':') { Status::Bot } else { Status::Unavailable };
        Self { name: name.into(), account_id: None, status, error: None, overall: Combat::default(), solo: Combat::default(), ships: HashMap::new(), karma: None, recent: None, deep: None, clan: None, base_xp: None, pending: Vec::new(), transient: false }
    }

    pub fn waits(&self, what: &str) -> bool {
        self.pending.iter().any(|p| p == what)
    }

    pub fn apply(&mut self, update: Update) {
        match update {
            // extras may have landed first: they are not part of the stats lookup, keep them
            Update::Stats(fresh) => {
                let pending = self.pending.iter().filter(|p| *p != "stats").cloned().collect();
                let karma = if fresh.status == Status::Hidden { None } else { fresh.karma.or(self.karma) };
                let deep = if fresh.status == Status::Hidden { fresh.deep } else { fresh.deep.or(self.deep.take()) };
                let clan = fresh.clan.or(self.clan.take());
                // the public API's answer has no base experience: keep the one vortex gave before
                let base_xp = if fresh.status == Status::Hidden { None } else { fresh.base_xp.or(self.base_xp) };
                *self = RawPlayer { karma, recent: self.recent.take(), deep, clan, base_xp, pending, ..fresh };
            }
            Update::Extras(karma, recent) => self.apply(Update::ExtrasFull { karma, recent, deep: None, clan: None }),
            Update::ExtrasFull { karma, recent, deep, clan } => {
                (self.karma, self.recent) = (karma.or(self.karma), recent.unwrap_or(self.recent.take()));
                self.deep = deep.or(self.deep.take());
                self.clan = clan.or(self.clan.take());
                self.pending.retain(|p| p != "extras");
            }
        }
    }

    /// `apply` for a row that shows cached numbers (`Plan::refresh`): a failed lookup changes nothing.
    /// Returns whether the row took the update.
    pub fn refresh(&mut self, update: Update) -> bool {
        let taken = match &update {
            Update::Stats(fresh) => matches!(fresh.status, Status::Ready | Status::Hidden),
            Update::Extras(karma, recent) => karma.is_some() || recent.is_some(),
            Update::ExtrasFull { karma, recent, deep, clan } => karma.is_some() || recent.is_some() || deep.is_some() || clan.is_some(),
        };
        if taken {
            self.apply(update);
        }
        taken
    }

    fn not_found(&mut self) {
        (self.status, self.error) = (Status::NotFound, Some("该区服未找到匹配账号".into()));
    }

    /// Short reason code for an urgent stats fallback request (`timeout`, `http_502`, `connect`, `not_found`, `other`).
    pub fn failure_reason(&self) -> String {
        if self.status == Status::NotFound {
            return "not_found".into();
        }
        let err = self.error.as_deref().unwrap_or_default();
        let lower = err.to_ascii_lowercase();
        if err.contains("超时") || lower.contains("timeout") || lower.contains("timed out") {
            return "timeout".into();
        }
        if let Some(rest) = err.split("HTTP ").nth(1) {
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if !digits.is_empty() {
                return format!("http_{digits}");
            }
        }
        if err.contains("连接失败") || err.contains("读取响应失败") || lower.contains("connect") || lower.contains("dns") {
            return "connect".into();
        }
        "other".into()
    }

    /// Takes over `data[id]` of vortex `/{id}/` or of account/info (the same shape; only vortex has karma).
    /// False when it holds no answer about the player's stats.
    pub fn read_account(&mut self, account: &Value, opts: Options) -> bool {
        if is_hidden(account) {
            self.status = Status::Hidden;
        } else if account["statistics"]["pvp"].is_object() {
            let stats = &account["statistics"];
            (self.overall, self.solo, self.status) = (parse_combat(&stats["pvp"]), parse_combat(&stats["pvp_solo"]), Status::Ready);
            self.base_xp = stats["pvp"]["original_exp"].as_u64();
            self.karma = karma_of(account).filter(|_| opts.karma);
        } else {
            return false;
        }
        if opts.mode == Mode::Full {
            self.deep = parse_deep(account);
        }
        true
    }
}

/// "stats" and / or "extras", as flagged.
fn needs(stats: bool, extras: bool) -> impl Iterator<Item = String> {
    [(stats, "stats"), (extras, "extras")].into_iter().filter(|(need, _)| *need).map(|(_, what)| what.to_string())
}

/// What is known about a roster before the network is asked, and what `fetch_progressive` still has to get
/// (`cache::PlayerCache::plan` fills this from the cache). All three are in roster order.
#[derive(Clone)]
pub struct Plan {
    pub players: Vec<RawPlayer>,
    /// Account, overall and per-ship stats, and the karma that comes with them (WG).
    pub need_stats: Vec<bool>,
    /// Seven-day stats (Yuyuko), and karma for players whose stats are already here.
    pub need_extras: Vec<bool>,
}

impl Plan {
    /// Account ids from the replay's roster (`live::accounts`): who is in it is looked up by id, without the name search.
    pub fn know(&mut self, ids: &HashMap<String, i64>) {
        for p in &mut self.players {
            if let Some(id) = ids.get(&p.name) {
                p.account_id = Some(id.to_string());
            }
        }
    }

    /// Sets every player's `pending` from the need flags.
    pub fn marked(mut self) -> Self {
        for ((p, stats), extras) in self.players.iter_mut().zip(&self.need_stats).zip(&self.need_extras) {
            p.pending = needs(*stats, *extras).collect();
        }
        self
    }

    /// Asks again for every player this plan took from the cache; None when there is none. Their rows stay as they are
    /// meanwhile, so nothing is marked pending here, and `RawPlayer::refresh` takes the answers.
    pub fn refresh(&self, opts: Options) -> Option<Plan> {
        let need_stats: Vec<bool> = self.players.iter().zip(&self.need_stats).map(|(p, fetched)| !fetched && p.status != Status::Bot).collect();
        let need_extras = need_stats.iter().zip(&self.need_extras).map(|(need, asked)| *need && opts.yuyuko && !asked).collect();
        // Only the account id is carried over: with the cached numbers in it, the public-API fallback would take them
        // for half an answer of its own and fetch just the other half.
        let players = self.players.iter().map(|p| RawPlayer { account_id: p.account_id.clone(), ..RawPlayer::new(&p.name) }).collect();
        need_stats.contains(&true).then_some(Plan { players, need_stats, need_extras })
    }
}

pub const REFETCH_ROUNDS: u32 = 3;
pub const REFETCH_DELAY: Duration = Duration::from_secs(10);

/// When the players whose stats lookup failed are asked for again: 10 s after the last round of stats has
/// ended, at most three times a battle, plus whenever the user asks. Not found and hidden are answers, not failures.
#[derive(Default)]
pub struct Refetch {
    rounds: u32,
    due: Option<Instant>,
}

impl Refetch {
    /// Call it regularly. Returns the next round when it is time for one; its players are `players` with
    /// `pending` set for those asked again. `asked` = the user wants it now: no delay, every kind of failure,
    /// and it does not use up an automatic round.
    pub fn next(&mut self, players: &[RawPlayer], opts: Options, asked: bool, now: Instant) -> Option<Plan> {
        if asked {
            if let Some(plan) = Self::plan(players, opts, |_| true) {
                self.due = None;
                return Some(plan);
            }
        }
        if players.iter().any(|p| p.waits("stats")) {
            self.due = None; // the delay runs from the end of a round
            return None;
        }
        let plan = if self.rounds < REFETCH_ROUNDS { Self::plan(players, opts, |p| p.transient)? } else { return None };
        if now < *self.due.get_or_insert(now + REFETCH_DELAY) {
            return None;
        }
        (self.rounds, self.due) = (self.rounds + 1, None);
        Some(plan)
    }

    fn plan(players: &[RawPlayer], opts: Options, which: impl Fn(&RawPlayer) -> bool) -> Option<Plan> {
        let need_stats: Vec<bool> = players.iter().map(|p| p.status == Status::Unavailable && !p.waits("stats") && which(p)).collect();
        // with a known account id the seven-day stats were asked for already
        let need_extras: Vec<bool> = players.iter().zip(&need_stats).map(|(p, need)| *need && opts.yuyuko && p.account_id.is_none() && !p.waits("extras")).collect();
        need_stats.contains(&true).then(|| {
            let mut players = players.to_vec();
            for ((p, stats), extras) in players.iter_mut().zip(&need_stats).zip(&need_extras) {
                p.pending.extend(needs(*stats, *extras));
            }
            Plan { players, need_stats, need_extras }
        })
    }
}

/// One client per service, so a slow or busy one never takes another's request slots.
#[derive(Clone)]
pub struct Clients {
    pub vortex: Http,
    /// The public API: the fallback for stats.
    pub wg: Http,
    pub yuyuko: Http,
    /// WG clans portal (`clans.worldofwarships.*/api/clanbase/`), only used in `Mode::Full`.
    pub clans: Http,
    /// How many times the usual wait a lookup gets before it counts as failed: the waits are sized for a battle
    /// being played, and a lookup of the slow clients spends most of its time queueing for their two slots.
    pub patience: u32,
    pub sink: Option<std::sync::Arc<std::sync::Mutex<crate::relay::Sink>>>,
}

/// `Clients::slow`: over all services together at most 2 requests in flight and 2 starts a second.
fn slow_config() -> ApiConfig {
    ApiConfig { concurrency: 2, spacing: Duration::from_millis(500), ..Default::default() }
}
/// `Clients::slow`: a sixth of vortex's slots, six times the wait.
const SLOW_PATIENCE: u32 = 6;

impl Clients {
    pub fn new() -> Result<Self> {
        Ok(Self { vortex: Http::new(ApiConfig::vortex())?, wg: Http::new(ApiConfig::default())?, yuyuko: Http::new(ApiConfig::default())?, clans: Http::new(ApiConfig::default())?, patience: 1, sink: None })
    }

    /// Replay import: one shared client (2 in flight, 500 ms spacing) across all services (2026-12-13: "查战绩把rpm放缓，大量访问容易出问题").
    pub fn slow() -> Result<Self> {
        let http = Http::new(slow_config())?;
        Ok(Self { vortex: http.clone(), wg: http.clone(), yuyuko: http.clone(), clans: http, patience: SLOW_PATIENCE, sink: None })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// No spacing and no retries: a test's requests run as fast as `answer` lets them.
    pub fn quick_http() -> Http {
        Http::new(ApiConfig { spacing: Duration::ZERO, retry_attempts: 0, ..Default::default() }).unwrap()
    }

    /// Every service answered by the one test server.
    pub fn clients(http: Http) -> Clients {
        Clients { vortex: http.clone(), wg: http.clone(), yuyuko: http.clone(), clans: http, patience: 1, sink: None }
    }

    /// tokio's paused clock: no real waiting.
    pub fn paused() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread().enable_all().start_paused(true).build().unwrap()
    }

    #[test]
    fn updates_fill_a_row_in_either_order() {
        let plan = Plan { players: vec![RawPlayer::new("Abc"), RawPlayer::new(":Bot:")], need_stats: vec![true, false], need_extras: vec![true, false] }.marked();
        assert_eq!(plan.players[0].pending, ["stats", "extras"]);
        assert!(plan.players[1].pending.is_empty());
        let ready = RawPlayer { status: Status::Ready, account_id: Some("1".into()), ..RawPlayer::new("Abc") };

        // karma lands before the ship stats: the stats update must not wipe it
        let mut p = plan.players[0].clone();
        p.apply(Update::Extras(Some(7), None));
        assert_eq!((p.karma, p.pending.as_slice()), (Some(7), &["stats".to_string()][..]));
        p.apply(Update::Stats(ready.clone()));
        assert!(p.status == Status::Ready && p.karma == Some(7) && p.pending.is_empty());

        // karma comes with the stats, and seven-day stats that find nothing must not wipe it either
        let mut p = plan.players[0].clone();
        p.apply(Update::Stats(RawPlayer { karma: Some(7), ..ready }));
        assert_eq!(p.pending, ["extras"]);
        p.apply(Update::Extras(None, None));
        assert!(p.karma == Some(7) && p.pending.is_empty());
    }

    /// Fails every round, a second after it starts; returns the seconds at which rounds began.
    fn failing(refetch: &mut Refetch, players: &mut [RawPlayer], from: Instant, secs: std::ops::Range<u64>, click_at: u64) -> Vec<u64> {
        let (mut started, mut ends) = (Vec::new(), None);
        for s in secs {
            if ends == Some(s) {
                for p in players.iter_mut() {
                    p.pending.clear();
                }
            }
            if let Some(plan) = refetch.next(players, Options::default(), s == click_at, from + Duration::from_secs(s)) {
                players.clone_from_slice(&plan.players);
                ends = Some(s + 1);
                started.push(s);
            }
        }
        started
    }

    #[test]
    fn refetch_asks_for_the_failed_players_only_and_stops_after_three_rounds() {
        let p = |name: &str, status, transient| RawPlayer { status, transient, ..RawPlayer::new(name) };
        let mut players = vec![
            p("ready", Status::Ready, false),
            p("timeout", Status::Unavailable, true),
            p("hidden", Status::Hidden, false),
            p("gone", Status::NotFound, false),
            p(":Bot:", Status::Bot, false),
            p("refused", Status::Unavailable, false),
            // failed at ships/stats: the account is known, its karma was asked for and is still on its way
            RawPlayer { account_id: Some("7".into()), pending: vec!["extras".into()], ..p("ships", Status::Unavailable, true) },
        ];
        let opts = Options { karma: true, yuyuko: true, mode: Mode::NoApi };
        let (mut refetch, t) = (Refetch::default(), Instant::now());
        assert!(refetch.next(&players, opts, false, t).is_none()); // the 10 s start here
        assert!(refetch.next(&players, opts, false, t + Duration::from_millis(9_900)).is_none());
        let plan = refetch.next(&players, opts, false, t + REFETCH_DELAY).unwrap();
        assert_eq!(plan.need_stats, [false, true, false, false, false, false, true]);
        assert_eq!(plan.need_extras, [false, true, false, false, false, false, false]);
        assert_eq!(plan.players.iter().map(|p| p.pending.join("+")).collect::<Vec<_>>(), ["", "stats+extras", "", "", "", "", "extras+stats"]);
        // the button takes refused players too, but never one that is being asked for right now
        assert_eq!(refetch.next(&plan.players, opts, true, t).unwrap().need_stats, [false, false, false, false, false, true, false]);

        // permanent failure: three rounds, each 10 s after the one before it ended, then nothing
        assert_eq!(failing(&mut Refetch::default(), &mut players, t, 0..200, 999), [10, 21, 32]);
        // a click runs at once, restarts the delay and leaves the three automatic rounds
        assert_eq!(failing(&mut Refetch::default(), &mut players, t, 0..200, 5), [5, 16, 27, 38]);
        assert!(players.iter().all(|p| p.pending.is_empty()));
        // nothing failed: a click does nothing
        assert!(Refetch::default().next(&players[..1], opts, true, t).is_none());
    }

    #[test]
    fn slow_clients_limit_concurrency_and_rate() {
        let slow = Clients::slow().unwrap();
        assert_eq!((slow.vortex.config.concurrency, slow.vortex.config.spacing, slow.vortex.started()), (2, Duration::from_millis(500), 0));

        // answers quicker than the spacing: the spacing holds the rate; slower than three spacings: without the two
        // slots there would be four in flight; a server that takes 4 s an answer: everyone is still found
        for wait in [Duration::from_millis(300), Duration::from_millis(1_600), Duration::from_secs(4)] {
            paused().block_on(slow_roster(wait));
        }
    }

    /// 24 players nobody has looked up before, through clients as slow as `Clients::slow`, each answer after `wait`.
    async fn slow_roster(wait: Duration) {
        {
            let log = std::sync::Arc::new(std::sync::Mutex::new((Vec::<tokio::time::Instant>::new(), 0usize)));
            let seen = log.clone();
            let mut http = Http::new(slow_config()).unwrap();
            http.answer = Some(std::sync::Arc::new(move |url: &str| {
                let now = tokio::time::Instant::now();
                let mut state = seen.lock().unwrap();
                state.0.push(now);
                let in_flight = state.0.iter().filter(|&&s| now.saturating_duration_since(s) < wait).count();
                state.1 = state.1.max(in_flight);
                drop(state);

                let pvp = serde_json::json!({"battles": 10, "wins": 5});
                let body = if url.contains("shinoaki.com") {
                    serde_json::json!({"code": 405})
                } else if let Some(name) = url.split("search/p").nth(1) {
                    let n = name.trim_end_matches('/');
                    serde_json::json!({"status": "ok", "data": [{"name": format!("P{n}"), "spa_id": n.parse::<u64>().unwrap()}]})
                } else {
                    let id = url.split("accounts/").nth(1).and_then(|u| u.split('/').next()).unwrap_or_default();
                    let data = if url.contains("ships/pvp") {
                        serde_json::json!({id: {"statistics": {"99": {"pvp": pvp}}}})
                    } else {
                        serde_json::json!({id: {"statistics": {"pvp": pvp, "pvp_solo": pvp, "basic": {"karma": 3}}}})
                    };
                    serde_json::json!({"status": "ok", "data": data})
                };
                (wait, Some(body))
            }));

            let opts = Options { karma: true, yuyuko: true, mode: Mode::NoApi };
            let names: Vec<String> = (1..=24).map(|n| format!("p{n}")).collect();
            let plan = crate::cache::PlayerCache::load(None).plan(crate::game::Region::Asia, &names, opts, crate::cache::KEEP_SECS);
            let clients = Clients { patience: SLOW_PATIENCE, ..clients(http) };
            let mut found = 0;
            fetch_progressive(&clients, crate::game::Region::Asia, &plan, opts, |_, update| found += usize::from(matches!(update, Update::Stats(p) if p.status == Status::Ready))).await;
            assert_eq!(found, 24, "answers after {wait:?}");

            let (starts, max_in_flight) = {
                let state = log.lock().unwrap();
                (state.0.clone(), state.1)
            };
            assert!(starts.len() >= 48, "expected >= 48 requests, got {}", starts.len());
            assert!(max_in_flight <= 2, "max in flight was {max_in_flight}");
            for w in starts.windows(3) {
                assert!(w[2] - w[0] >= Duration::from_secs(1), "3 starts in {:?} (< 1s)", w[2] - w[0]);
            }
            assert_eq!(clients.vortex.started(), starts.len() as u64);
            assert_eq!(clients.yuyuko.started(), starts.len() as u64);
        }
    }

    #[test]
    fn failure_reasons_are_short_codes() {
        let mut p = RawPlayer::new("x");
        p.status = Status::NotFound;
        assert_eq!(p.failure_reason(), "not_found");

        p.status = Status::Unavailable;
        p.error = Some("战绩服务连接失败：Vortex 超时".into());
        assert_eq!(p.failure_reason(), "timeout");

        p.error = Some("战绩服务返回 HTTP 502".into());
        assert_eq!(p.failure_reason(), "http_502");

        p.error = Some("战绩服务连接失败：connection refused".into());
        assert_eq!(p.failure_reason(), "connect");

        p.error = Some("战绩服务返回了未知内容".into());
        assert_eq!(p.failure_reason(), "other");
    }
}
