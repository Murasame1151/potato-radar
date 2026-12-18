pub mod check;
pub mod vortex;

pub use radar_model_sys::{ClanInfo, DeepStats, PlayerClan};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// One kind of battles' totals, as both vortex and the public API give them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Combat {
    pub battles: u64,
    pub wins: u64,
    pub damage: u64,
    pub frags: u64,
    pub survived: u64,
}

/// Every ship's random battles, by ship id; ships never played are left out.
pub type Ships = HashMap<String, Combat>;

/// What the cache keeps of vortex `/{id}/`. A hidden profile is only the flag.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Account {
    pub hidden: bool,
    pub pvp: Combat,
    pub solo: Combat,
    pub karma: Option<i64>,
    /// `pvp.original_exp`: base experience, without the premium bonus.
    pub base_xp: Option<u64>,
    pub deep: Option<DeepStats>,
}

/// One player's stats: vortex `/{id}/` and `/{id}/ships/pvp/` (no ships when hidden).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Stats {
    pub account: Account,
    pub ships: Ships,
}

/// How long a record counts as up to date, in seconds (user, 2026-12-17: vortex 20 minutes, 2026-12-18 an hour: "vortex的
/// 鲜活度增加一些"; clans 3 days). The deep stats come in the same vortex answer as the account, so they are as fresh as
/// it is. The client has its own copy of this in its build: a client from before takes 20–60 minute rows as shown only.
pub const STATS_FRESH: u64 = 60 * 60;
pub const CLAN_FRESH: u64 = 3 * 86_400;
pub const LADDER_FRESH: u64 = 3 * 86_400;
/// Older than fresh but younger than this: shown at once while the client fetches the player itself (the local
pub const SHOWN: u64 = 7 * 86_400;
/// The most ids of each kind one lookup may ask for.
pub const MOST_IDS: usize = 64;
/// How long the client waits for the cache before fetching directly anyway; a late answer still fills rows.
pub const HEDGE_MS: u64 = 300;
/// At most one verification task per client per this many seconds.
pub const TASK_GAP: u64 = 60;
/// Minimum interval between urgent requests from the same key: 15 minutes (4 an hour at most).
pub const URGENT_WINDOW: u64 = 15 * 60;
/// How long `POST /v1/urgent` waits for a worker (or the server itself) to answer before returning what arrived.
pub const URGENT_WAIT_SECS: u64 = 20;

/// `POST /v1/lookup`: what one battle needs. Ids not asked for get no answer.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Lookup {
    /// `asia` only for now.
    pub region: String,
    /// Stats: account and ships.
    pub accounts: Vec<u64>,
    /// Clan membership.
    pub clans_of: Vec<u64>,
    /// Clan ladder info, by clan id.
    pub ladders: Vec<u64>,
    /// The client takes verification tasks (the setting is on).
    pub help: bool,
    #[serde(default)]
    pub recent: Vec<u64>,
}

/// One account's totals at two of the cache's daily snapshots, the older taken from the newer: what it played between
/// `from` and `to` (Unix seconds of the two fetches). Only checked records are snapshotted.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Recent {
    pub from: u64,
    pub to: u64,
    pub pvp: Combat,
    pub solo: Combat,
    pub base_xp: Option<u64>,
    /// Counters only (two- and three-man divisions, scouting, potential damage, caps, hits, ranked, clan battles);
    /// `created_at` is the account's.
    pub deep: Option<DeepStats>,
    /// The ships played meanwhile.
    pub ships: Ships,
}

/// An account's last week and month, each over the snapshots nearest to it; none where there is no older snapshot.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Recents {
    pub id: u64,
    pub week: Option<Recent>,
    pub month: Option<Recent>,
}

/// `GET /v1/top?region=asia`: one of the accounts with the best solo win rate over the last month, made once a day.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Top {
    pub id: u64,
    pub battles: u64,
    pub wins: u64,
}

/// A cached record: how old it is, and whether it has been checked. An untrusted one is only shown.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Hit<T> {
    pub id: u64,
    /// Seconds since it was fetched upstream: the client keeps this, not its own clock, so a record never lives
    /// longer than here.
    pub age: u64,
    pub trusted: bool,
    pub data: T,
}

impl<T> Hit<T> {
    /// Up to date and checked: the client need not fetch it.
    pub fn fresh(&self, ttl: u64) -> bool {
        self.trusted && self.age <= ttl
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Answer {
    pub accounts: Vec<Hit<Stats>>,
    /// `clan_id` None = in no clan.
    pub clans_of: Vec<Hit<PlayerClan>>,
    pub ladders: Vec<Hit<ClanInfo>>,
    /// Lets the client upload what it fetches itself, for the ids the cache had nothing fresh for.
    pub ticket: Option<String>,
    /// One account to look up and report, when the client is idle.
    pub task: Option<Task>,
    /// For the ids of `Lookup::recent` the cache has two snapshots of.
    #[serde(default)]
    pub recent: Vec<Recents>,
}

/// `POST /v1/upload`: what the client fetched for a ticket's ids, straight from vortex.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Upload {
    pub ticket: String,
    pub stats: Vec<(u64, Stats)>,
    pub clans_of: Vec<(u64, PlayerClan)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum What {
    /// vortex `/{id}/`
    Stats,
    /// vortex `/{id}/clans/`
    Clan,
}

/// Look this account up and say what vortex answers. Nothing else is told: the verifier cannot copy an answer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Task {
    pub id: u64,
    pub region: String,
    pub account: u64,
    pub what: What,
}

/// What a verifier found.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Found {
    Stats(Account),
    /// The clan id; None = in no clan.
    Clan(Option<u64>),
    /// Vortex says there is no such account (404).
    Gone,
    /// The lookup failed: the task goes to someone else.
    Failed,
}

/// `POST /v1/report`
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Report {
    pub task: u64,
    pub found: Found,
}

/// `GET /v1/challenge`: a registration's proof of work.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Challenge {
    pub seed: String,
    pub bits: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Beat {
    /// The game's server (`asia`, `eu`, `na`, `ru`, `cn`), only where the user lets it go.
    pub region: Option<String>,
    /// The app's version (`0.1.12`), to see who has not updated; none from the builds before it.
    #[serde(default)]
    pub version: Option<String>,
}

/// 「防伪造」). Answered 204.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Register {
    /// The roster fingerprint and the start in UTC minutes, as the pack's upload will name them.
    pub battle: String,
    pub start: u64,
    /// `pvp`, `ranked`, `clan` or `pve`.
    pub mode: String,
    pub region: String,
    /// The uploader's own account.
    pub account: u64,
    /// Everyone's (account, ship id); 0 where unknown.
    pub roster: Vec<(u64, u64)>,
}

/// `POST /v1/hello`: the nonce that solves the challenge; the answer is the client's key, `Authorization: Bearer <key>`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Hello {
    pub seed: String,
    pub nonce: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Welcome {
    pub key: String,
}

/// A referee's task (`GET /v1/referee/next`): the same as a verifier's, done by a machine of the author's.
/// It sends back vortex's raw answer (`RefereeReport`), which the server reads itself.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RefereeReport {
    pub task: u64,
    /// The HTTP status vortex answered with; 0 = no answer.
    pub status: u16,
    #[serde(default)]
    pub body: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Place {
    /// `https://<ip>:<port>`, tried in order.
    pub urls: Vec<String>,
    /// PEM of the only CA the client trusts for it.
    pub ca: String,
    /// Unix seconds; the newest signed file wins.
    pub issued: u64,
    /// so the system's roots count too, beside `ca`.
    #[serde(default)]
    pub public: bool,
}

/// One player whose local lookup failed (`POST /v1/urgent`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UrgentPlayer {
    /// Known account id; None when the client only has the player name (e.g. `Status::NotFound`).
    #[serde(default)]
    pub id: Option<u64>,
    /// Player name when `id` is unknown (or for resolving `NotFound`).
    #[serde(default)]
    pub name: Option<String>,
    /// Short failure reason from the client (`timeout`, `connect`, `not_found`, `http_502`, ...).
    pub reason: String,
}

/// `POST /v1/urgent`: ask the shared cache (or a worker) to fetch players the client could not reach.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UrgentRequest {
    pub region: String,
    pub players: Vec<UrgentPlayer>,
}

/// `POST /v1/urgent` 200 answer: records found in the cache or fetched by a worker, plus resolved `name -> id` pairs.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UrgentAnswer {
    /// True when the region is not served by the cache today (request still logged, nothing fetched).
    #[serde(default)]
    pub unsupported: bool,
    #[serde(default)]
    pub accounts: Vec<Hit<Stats>>,
    /// Lower-cased player names resolved server-side to account ids (when the request carried names without ids).
    #[serde(default)]
    pub names: HashMap<String, u64>,
}

/// `POST /v1/urgent` 429 answer: caller is inside the 15-minute window.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UrgentLimit {
    pub retry_after: u64,
}

/// Leading zero bits of `sha256(seed ":" nonce)` a registration has to reach.
pub fn pow_ok(seed: &str, nonce: u64, bits: u32) -> bool {
    let digest = ring::digest::digest(&ring::digest::SHA256, format!("{seed}:{nonce}").as_bytes());
    let mut zeros = 0;
    for b in digest.as_ref() {
        zeros += b.leading_zeros();
        if *b != 0 {
            break;
        }
    }
    zeros >= bits
}

/// The client's side of `pow_ok`.
/// From a random start: the server takes each (seed, nonce) once, so installs asking in the same hour must not all
/// find the same first one.
pub fn pow_solve(seed: &str, bits: u32) -> u64 {
    let mut start = [0u8; 8];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut start).expect("the system's randomness");
    let start = u64::from_le_bytes(start) >> 1;
    (start..).find(|n| pow_ok(seed, *n, bits)).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proof_of_work() {
        let n = pow_solve("abc", 12);
        assert!(pow_ok("abc", n, 12) && !pow_ok("abd", n, 30));
        // two installs of the same hour find different nonces
        assert_ne!(n, pow_solve("abc", 12));
    }

    #[test]
    fn only_a_checked_young_record_is_fresh() {
        let hit = |age, trusted| Hit { id: 1, age, trusted, data: () };
        assert!(hit(60, true).fresh(STATS_FRESH));
        assert!(!hit(60, false).fresh(STATS_FRESH));
        assert!(!hit(STATS_FRESH + 1, true).fresh(STATS_FRESH));
    }

    #[test]
    fn urgent_messages_round_trip() {
        let req = UrgentRequest {
            region: "asia".into(),
            players: vec![
                UrgentPlayer { id: Some(123), name: None, reason: "timeout".into() },
                UrgentPlayer { id: None, name: Some("Alice".into()), reason: "not_found".into() },
            ],
        };
        let req2: UrgentRequest = serde_json::from_slice(&serde_json::to_vec(&req).unwrap()).unwrap();
        assert_eq!(req, req2);
        let ans = UrgentAnswer {
            unsupported: false,
            accounts: vec![Hit { id: 123, age: 5, trusted: true, data: Stats::default() }],
            names: HashMap::from([("alice".into(), 456)]),
        };
        let ans2: UrgentAnswer = serde_json::from_slice(&serde_json::to_vec(&ans).unwrap()).unwrap();
        assert!(!ans2.unsupported && ans2.accounts.len() == 1 && ans2.names.get("alice") == Some(&456));
        let lim: UrgentLimit = serde_json::from_slice(&serde_json::to_vec(&UrgentLimit { retry_after: 42 }).unwrap()).unwrap();
        assert_eq!(lim.retry_after, 42);
    }
}
