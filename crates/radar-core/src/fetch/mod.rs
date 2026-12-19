//! Player lookup the way ApeRadar 2.1.0 does it: vortex for each player's account id, stats, karma and ships,
//! with the public API as the fallback (ApeRadar's older `wgGroup`). Unlike ApeRadar every ship is fetched (PR and
//! average tier need them), and seven-day stats optionally come from Yuyuko.
mod evidence;
mod full;
mod parse;
mod progressive;
pub mod ranked;
mod requests;

pub use evidence::{DeepRefresh, Evidence};
pub(crate) use evidence::CacheHint;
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

/// One account's Yuyuko seven-day stats, asked for when the user opens his row (`cache::seven_days`), with Yuyuko's
/// whole answer for the shared cache.
pub async fn seven_days(region: crate::game::Region, id: &str) -> Result<(Option<Recent>, Value)> {
    let v = requests::yuyuko_answer(&Http::new(ApiConfig::default())?, region, id).await?;
    Ok((parse::parse_recent(&v), v))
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
    /// In-memory provenance for the research pack only.
    #[serde(skip)]
    pub evidence: Evidence,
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
        deep_refresh: Option<DeepRefresh>,
        clan: Option<PlayerClan>,
    },
}

impl RawPlayer {
    /// Nothing fetched yet: a name, and whether it is one of the game's bots.
    pub fn new(name: &str) -> Self {
        let status = if crate::arena::is_bot_name(name) { Status::Bot } else { Status::Unavailable };
        Self { name: name.into(), account_id: None, status, error: None, overall: Combat::default(), solo: Combat::default(), ships: HashMap::new(), karma: None, recent: None, deep: None, clan: None, base_xp: None, pending: Vec::new(), transient: false, evidence: Evidence::default() }
    }

    pub fn waits(&self, what: &str) -> bool {
        self.pending.iter().any(|p| p == what)
    }

    pub fn apply(&mut self, update: Update) {
        match update {
            // extras may have landed first: they are not part of the stats lookup, keep them
            Update::Stats(mut fresh) => {
                let pending = self.pending.iter().filter(|p| *p != "stats").cloned().collect();
                let karma = if fresh.status == Status::Hidden { None } else { fresh.karma.or(self.karma) };
                if fresh.status != Status::Hidden && fresh.deep.is_none() && self.deep.is_some() {
                    fresh.evidence.carry_deep(&mut self.evidence);
                }
                let deep = if fresh.status == Status::Hidden { fresh.deep } else { fresh.deep.or(self.deep.take()) };
                let clan = fresh.clan.or(self.clan.take());
                // the public API's answer has no base experience: keep the one vortex gave before, while it is a total
                // over the same battles
                let kept = self.base_xp.filter(|_| self.overall.battles == fresh.overall.battles);
                if fresh.status != Status::Hidden && fresh.base_xp.is_none() && kept.is_some() {
                    fresh.evidence.carry_xp(&self.evidence);
                }
                let base_xp = if fresh.status == Status::Hidden { None } else { fresh.base_xp.or(kept) };
                *self = RawPlayer { karma, recent: self.recent.take(), deep, clan, base_xp, pending, ..fresh };
            }
            Update::Extras(karma, recent) => self.apply(Update::ExtrasFull { karma, recent, deep: None, deep_refresh: None, clan: None }),
            Update::ExtrasFull { karma, recent, deep, deep_refresh, clan } => {
                (self.karma, self.recent) = (karma.or(self.karma), recent.unwrap_or(self.recent.take()));
                if deep.is_some() {
                    self.evidence.set_refresh(deep_refresh);
                }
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
            Update::ExtrasFull { karma, recent, deep, clan, .. } => karma.is_some() || recent.is_some() || deep.is_some() || clan.is_some(),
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
        } else if relay_proto::vortex::is_zero_pvp_account(account) {
            (self.overall, self.solo, self.status) = (Combat::default(), Combat::default(), Status::Ready);
            self.base_xp = None;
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
    /// Seats whose positive account id was proven by this battle's replay roster (`Plan::know`).
    /// Cached `players.json` ids alone must not exempt key-named bot seats in `mark_bots`.
    pub(crate) roster_human: Vec<bool>,
    /// The ship each seat plays in this battle (`Plan::know`); empty when unknown.
    pub(crate) ship_ids: Vec<Option<u64>>,
    /// A refresh's per-ship stats from before (`Plan::refresh`): vortex is asked for the account and the one ship of
    /// `ship_ids` only, the rest kept when the totals add up (`relay_proto::check::merge_single_ship`).
    pub(crate) bases: Vec<Option<HashMap<String, Combat>>>,
}

/// Marks a seat as a game-spawned bot and clears any fetch flags/errors.
fn mark_as_bot(p: &mut RawPlayer, need_stats: &mut bool, need_extras: &mut bool) {
    *p = RawPlayer { status: Status::Bot, ..RawPlayer::new(&p.name) };
    *need_stats = false;
    *need_extras = false;
}

fn has_positive_account_id(p: &RawPlayer) -> bool {
    p.account_id.as_deref().and_then(|s| s.trim().parse::<u64>().ok()).is_some_and(|id| id > 0)
}

impl Plan {
    /// Account ids from the replay's roster (`live::replay::accounts`), applied per seat against `arena.vehicles`:
    /// - Own seat (`relation == 0`) is never marked as a bot on a same-named bot's id <= 0.
    /// - A seat flagged by `arena.bot_vehicle` only accepts a positive human id if no bot entry shares that name
    ///   (and never for `:` bots).
    /// - Other seats set `account_id` on a positive id, else mark bot on `has_bot`.
    pub fn know(&mut self, arena: &crate::arena::Arena, ids: &HashMap<String, crate::live::replay::RosterAccount>) {
        self.roster_human.resize(self.players.len(), false);
        self.ship_ids = arena.vehicles.iter().map(|v| v.ship_id.parse().ok()).collect();
        for (i, (((p, need_stats), need_extras), v)) in self
            .players
            .iter_mut()
            .zip(&mut self.need_stats)
            .zip(&mut self.need_extras)
            .zip(&arena.vehicles)
            .enumerate()
        {
            let Some(entry) = ids.get(&v.name) else { continue };
            if v.relation == 0 {
                if let Some(id) = entry.human.filter(|&id| id > 0) {
                    p.account_id = Some(id.to_string());
                    self.roster_human[i] = true;
                }
            } else if arena.bot_vehicle(v) {
                if v.is_bot() || entry.has_bot {
                    mark_as_bot(p, need_stats, need_extras);
                    self.roster_human[i] = false;
                } else if let Some(id) = entry.human.filter(|&id| id > 0) {
                    p.account_id = Some(id.to_string());
                    self.roster_human[i] = true;
                }
            } else if let Some(id) = entry.human.filter(|&id| id > 0) {
                p.account_id = Some(id.to_string());
                self.roster_human[i] = true;
            } else if entry.has_bot {
                mark_as_bot(p, need_stats, need_extras);
                self.roster_human[i] = false;
            }
        }
    }

    /// Marks seats matching `arena.bot_vehicle` as `Status::Bot` (clearing `need_stats`, `need_extras`, and `pending`)
    /// unless this battle's replay roster (`Plan::know`) proved a positive human `account_id` (and never for `:` bots).
    /// Cached `players.json` entries alone do not exempt key-named bot seats.
    pub fn mark_bots(&mut self, arena: &crate::arena::Arena) {
        for (i, (((p, need_stats), need_extras), v)) in self
            .players
            .iter_mut()
            .zip(&mut self.need_stats)
            .zip(&mut self.need_extras)
            .zip(&arena.vehicles)
            .enumerate()
        {
            p.evidence.ship_id = evidence::positive_id(&v.ship_id);
            let roster_proven = self.roster_human.get(i).copied().unwrap_or(false) && has_positive_account_id(p);
            if v.relation != 0 && arena.bot_vehicle(v) && (v.is_bot() || !roster_proven) {
                mark_as_bot(p, need_stats, need_extras);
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
        // for half an answer of its own and fetch just the other half. Keep `Status::Bot` for key/roster bots too.
        let players: Vec<RawPlayer> = self
            .players
            .iter()
            .map(|p| {
                let mut r = RawPlayer { account_id: p.account_id.clone(), ..RawPlayer::new(&p.name) };
                r.evidence.ship_id = p.evidence.ship_id;
                if p.status == Status::Bot {
                    r.status = Status::Bot;
                }
                r
            })
            .collect();
        let bases = self.players.iter().zip(&need_stats).map(|(p, need)| (*need && p.status == Status::Ready && !p.ships.is_empty()).then(|| p.ships.clone())).collect();
        need_stats.contains(&true).then_some(Plan { roster_human: vec![false; players.len()], players, need_stats, need_extras, ship_ids: self.ship_ids.clone(), bases })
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
            Plan { roster_human: vec![false; players.len()], players, need_stats, need_extras, ship_ids: vec![], bases: vec![] }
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
        let plan = Plan { players: vec![RawPlayer::new("Abc"), RawPlayer::new(":Bot:")], need_stats: vec![true, false], need_extras: vec![true, false], roster_human: vec![false, false], ship_ids: vec![], bases: vec![] }.marked();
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

    #[test]
    fn raw_player_new_marks_only_colon_bots() {
        assert_eq!(RawPlayer::new(":Bot:").status, Status::Bot);
        assert_eq!(RawPlayer::new(" :Moore: ").status, Status::Bot);
        assert_eq!(RawPlayer::new("IDS_OP_10_EN_0101").status, Status::Unavailable);
        assert_eq!(RawPlayer::new("IDS_BER_TR_1").status, Status::Unavailable);
        assert_eq!(RawPlayer::new("IDS_SNIPER").status, Status::Unavailable);
    }

    #[test]
    fn plan_know_zero_account_marks_bot_and_refresh_keeps_bot() {
        let arena = crate::arena::parse_arena_bytes(
            br#"{"vehicles":[{"id":1,"name":"CachedHuman","relation":1,"shipId":1},{"id":2,"name":"RosterZeroBot","relation":2,"shipId":1},{"id":3,"name":"RosterNegBot","relation":2,"shipId":1}],"matchGroup":"pvp","playersPerTeam":12}"#,
        )
        .unwrap();
        let mut plan = Plan {
            players: vec![
                RawPlayer { account_id: Some("10".into()), status: Status::Ready, ships: HashMap::from([("7".into(), Combat { battles: 3, ..Default::default() })]), ..RawPlayer::new("CachedHuman") },
                RawPlayer::new("RosterZeroBot"),
                RawPlayer::new("RosterNegBot"),
            ],
            need_stats: vec![false, true, true],
            need_extras: vec![false, true, true],
            roster_human: vec![false; 3],
            ship_ids: vec![],
            bases: vec![],
        }
        .marked();
        plan.know(
            &arena,
            &HashMap::from([
                ("RosterZeroBot".to_string(), crate::live::replay::RosterAccount { human: None, has_bot: true }),
                ("RosterNegBot".to_string(), crate::live::replay::RosterAccount { human: None, has_bot: true }),
            ]),
        );

        assert_eq!((plan.players[1].status, plan.players[1].account_id.as_deref(), plan.need_stats[1], plan.need_extras[1]), (Status::Bot, None, false, false));
        assert!(plan.players[1].pending.is_empty());
        assert_eq!((plan.players[2].status, plan.players[2].account_id.as_deref(), plan.need_stats[2], plan.need_extras[2]), (Status::Bot, None, false, false));
        assert!(plan.players[2].pending.is_empty());

        let refresh = plan.refresh(Options::default()).unwrap();
        assert_eq!(refresh.need_stats, [true, false, false]);
        assert_eq!(refresh.need_extras, [false, false, false]);
        assert_eq!(refresh.players[1].status, Status::Bot);
        assert_eq!(refresh.players[2].status, Status::Bot);
        // the cached row's ships and the ship it plays now go along, for the one-ship refresh
        assert_eq!(refresh.ship_ids, [Some(1), Some(1), Some(1)]);
        assert_eq!(refresh.bases.iter().map(|b| b.as_ref().map(|s| s["7"].battles)).collect::<Vec<_>>(), [Some(3), None, None]);
    }

    #[test]
    fn plan_know_zero_clears_cached_stats_karma_and_recent() {
        let arena = crate::arena::parse_arena_bytes(
            br#"{"vehicles":[{"id":1,"name":"SharedName","relation":2,"shipId":1}],"matchGroup":"pvp","playersPerTeam":12}"#,
        )
        .unwrap();
        let cached = RawPlayer {
            account_id: Some("999".into()),
            status: Status::Ready,
            error: Some("stale".into()),
            overall: Combat { battles: 100, wins: 55, ..Default::default() },
            solo: Combat { battles: 40, wins: 22, ..Default::default() },
            ships: HashMap::from([("123".into(), Combat { battles: 10, wins: 6, ..Default::default() })]),
            karma: Some(12),
            recent: Some(Recent { days: 3, battles: 15, win_rate: 60.0, avg_damage: 75000.0, pr: Some(1800.0) }),
            base_xp: Some(1500),
            transient: true,
            ..RawPlayer::new("SharedName")
        };
        let mut plan = Plan { players: vec![cached], need_stats: vec![false], need_extras: vec![true], roster_human: vec![false], ship_ids: vec![], bases: vec![] }.marked();
        plan.know(&arena, &HashMap::from([("SharedName".to_string(), crate::live::replay::RosterAccount { human: None, has_bot: true })]));

        let p = &plan.players[0];
        assert_eq!(p.name, "SharedName");
        assert_eq!(p.status, Status::Bot);
        assert!(p.account_id.is_none());
        assert!(p.error.is_none() && !p.transient && p.pending.is_empty());
        assert_eq!(p.overall.battles, 0);
        assert_eq!(p.solo.battles, 0);
        assert!(p.ships.is_empty());
        assert!(p.karma.is_none() && p.recent.is_none() && p.deep.is_none() && p.clan.is_none() && p.base_xp.is_none());
        assert!(!plan.need_stats[0] && !plan.need_extras[0]);
    }

    #[test]
    fn event_plan_keeps_ids_sniper_with_positive_id_and_marks_unidentified_key_bots() {
        let event_arena = crate::arena::parse_arena_bytes(
            br#"{"vehicles":[{"id":1,"name":"IDS_SNIPER","relation":1,"shipId":1},{"id":2,"name":"IDS_BER_TR_1","relation":2,"shipId":1},{"id":3,"name":"IDS_OP_10_EN_0101","relation":2,"shipId":1},{"id":4,"name":" :Moore: ","relation":2,"shipId":1}],"matchGroup":"event","playersPerTeam":12}"#,
        )
        .unwrap();
        let make_plan = || {
            Plan {
                players: event_arena.vehicles.iter().map(|v| RawPlayer::new(&v.name)).collect(),
                need_stats: vec![true; 4],
                need_extras: vec![true; 4],
                roster_human: vec![false; 4],
                ship_ids: vec![],
                bases: vec![],
            }
            .marked()
        };

        // Positive roster account id proves IDS_SNIPER is human even in an event battle.
        let mut plan = make_plan();
        plan.know(
            &event_arena,
            &HashMap::from([
                ("IDS_SNIPER".to_string(), crate::live::replay::RosterAccount { human: Some(12345), has_bot: false }),
                ("IDS_BER_TR_1".to_string(), crate::live::replay::RosterAccount { human: None, has_bot: true }),
            ]),
        );
        plan.mark_bots(&event_arena);
        assert_ne!(plan.players[0].status, Status::Bot);
        assert_eq!(plan.players[0].account_id.as_deref(), Some("12345"));
        assert!(plan.need_stats[0]);
        for i in 1..=3 {
            assert_eq!(plan.players[i].status, Status::Bot, "seat {i} should be Bot");
            assert!(!plan.need_stats[i] && !plan.need_extras[i] && plan.players[i].pending.is_empty());
        }

        // Without a roster id in an event battle, IDS_SNIPER is treated as a key-named bot (even if cached in players.json).
        let mut no_id_event = make_plan();
        no_id_event.players[0].account_id = Some("12345".into());
        no_id_event.players[0].status = Status::Ready;
        no_id_event.need_stats[0] = false;
        no_id_event.mark_bots(&event_arena);
        assert_eq!(no_id_event.players[0].status, Status::Bot);
        assert!(no_id_event.players[0].account_id.is_none());
        assert!(!no_id_event.need_stats[0]);

        // Own seat sharing a key bot's name stays human while enemy seat with that name is marked Bot (Bug 1).
        let shared_name_arena = crate::arena::parse_arena_bytes(
            br#"{"vehicles":[{"id":1,"name":"IDS_BER_TR_1","relation":0,"shipId":1},{"id":2,"name":"IDS_BER_TR_1","relation":2,"shipId":1}],"matchGroup":"event","playersPerTeam":12}"#,
        )
        .unwrap();
        let make_shared = || {
            Plan {
                players: shared_name_arena.vehicles.iter().map(|v| RawPlayer::new(&v.name)).collect(),
                need_stats: vec![true; 2],
                need_extras: vec![true; 2],
                roster_human: vec![false; 2],
                ship_ids: vec![],
                bases: vec![],
            }
            .marked()
        };

        // Case (a): only bot's 0 arrived in roster -> own seat (relation 0) is NOT marked Bot.
        let mut bot_zero_only = make_shared();
        bot_zero_only.know(
            &shared_name_arena,
            &HashMap::from([("IDS_BER_TR_1".to_string(), crate::live::replay::RosterAccount { human: None, has_bot: true })]),
        );
        bot_zero_only.mark_bots(&shared_name_arena);
        assert_ne!(bot_zero_only.players[0].status, Status::Bot);
        assert!(bot_zero_only.need_stats[0]);
        assert_eq!(bot_zero_only.players[1].status, Status::Bot);
        assert!(!bot_zero_only.need_stats[1]);

        // Case (b): roster has BOTH human 12345 and bot 0 for IDS_BER_TR_1 -> own seat gets 12345, bot seat stays Bot without 12345.
        let mut both_entries = make_shared();
        both_entries.know(
            &shared_name_arena,
            &HashMap::from([("IDS_BER_TR_1".to_string(), crate::live::replay::RosterAccount { human: Some(12345), has_bot: true })]),
        );
        both_entries.mark_bots(&shared_name_arena);
        assert_ne!(both_entries.players[0].status, Status::Bot);
        assert_eq!(both_entries.players[0].account_id.as_deref(), Some("12345"));
        assert!(both_entries.need_stats[0]);
        assert_eq!(both_entries.players[1].status, Status::Bot);
        assert!(both_entries.players[1].account_id.is_none());
        assert!(!both_entries.need_stats[1]);

        // Case (c): players.json already cached IDS_BER_TR_1 with id 12345 -> own seat stays Ready, enemy bot seat is marked Bot (not exempted by cache).
        let mut cache_hit = Plan {
            players: vec![
                RawPlayer { account_id: Some("12345".into()), status: Status::Ready, ..RawPlayer::new("IDS_BER_TR_1") },
                RawPlayer { account_id: Some("12345".into()), status: Status::Ready, ..RawPlayer::new("IDS_BER_TR_1") },
            ],
            need_stats: vec![false, false],
            need_extras: vec![false, false],
            roster_human: vec![false, false],
            ship_ids: vec![],
            bases: vec![],
        };
        cache_hit.mark_bots(&shared_name_arena);
        assert_eq!(cache_hit.players[0].status, Status::Ready);
        assert_eq!(cache_hit.players[0].account_id.as_deref(), Some("12345"));
        assert_eq!(cache_hit.players[1].status, Status::Bot);
        assert!(cache_hit.players[1].account_id.is_none());

        // In pvp, IDS_SNIPER without a roster id stays a human to be looked up.
        let pvp_arena = crate::arena::parse_arena_bytes(
            br#"{"vehicles":[{"id":1,"name":"IDS_SNIPER","relation":0,"shipId":1}],"matchGroup":"pvp","playersPerTeam":12}"#,
        )
        .unwrap();
        let mut pvp_plan = Plan { players: vec![RawPlayer::new("IDS_SNIPER")], need_stats: vec![true], need_extras: vec![true], roster_human: vec![false], ship_ids: vec![], bases: vec![] }.marked();
        pvp_plan.mark_bots(&pvp_arena);
        assert_ne!(pvp_plan.players[0].status, Status::Bot);
        assert!(pvp_plan.need_stats[0]);

        // Own seat (relation == 0) is never marked Bot even if its name starts with ':' (Bug 4).
        let colon_self_arena = crate::arena::parse_arena_bytes(
            br#"{"vehicles":[{"id":1,"name":":Self:","relation":0,"shipId":1},{"id":2,"name":":Bot:","relation":2,"shipId":1}],"matchGroup":"pvp","playersPerTeam":12}"#,
        )
        .unwrap();
        let mut colon_plan = Plan {
            players: colon_self_arena.vehicles.iter().map(|v| RawPlayer::new(&v.name)).collect(),
            need_stats: vec![true; 2],
            need_extras: vec![true; 2],
            roster_human: vec![false; 2],
            ship_ids: vec![],
            bases: vec![],
        }
        .marked();
        colon_plan.players[0].status = Status::Unavailable;
        colon_plan.mark_bots(&colon_self_arena);
        assert_ne!(colon_plan.players[0].status, Status::Bot);
        assert!(colon_plan.need_stats[0]);
        assert_eq!(colon_plan.players[1].status, Status::Bot);
        assert!(!colon_plan.need_stats[1]);
    }

    #[test]
    fn read_account_accepts_zero_battle_without_pvp_and_rejects_malformed() {
        let opts = Options { karma: true, yuyuko: false, mode: Mode::Full };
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
        let mut p = RawPlayer::new("Player_9235170860");
        assert!(p.read_account(&zero_json, opts));
        assert_eq!(p.status, Status::Ready);
        assert_eq!(p.overall, Combat::default());
        assert_eq!(p.solo, Combat::default());
        assert_eq!(p.base_xp, None);
        assert_eq!(p.deep, Some(DeepStats { created_at: Some(1_718_576_136), has_pvp: true, ..Default::default() }));

        for bad in [
            serde_json::json!({"name": "Player_1"}),
            serde_json::json!({"name": "Player_1", "statistics": null}),
            serde_json::json!({"name": "Player_1", "statistics": []}),
            serde_json::json!({"statistics": {}}),
            serde_json::json!({"name": null, "statistics": {}}),
            serde_json::json!({"name": "", "statistics": {}}),
            serde_json::json!({"name": "Player_1", "statistics": {"pvp": null}}),
            serde_json::json!({"name": "Player_1", "statistics": {"pvp": []}}),
            serde_json::json!({"name": "Player_1", "statistics": {"pvp": 0}}),
        ] {
            let mut r = RawPlayer::new("Player_1");
            assert!(!r.read_account(&bad, opts), "must reject {bad}");
            assert_eq!(r.status, Status::Unavailable);
        }

        let mut hidden = RawPlayer::new("Player_1");
        assert!(hidden.read_account(&serde_json::json!({"name": "Player_1", "hidden_profile": true}), opts));
        assert_eq!(hidden.status, Status::Hidden);
    }
}
