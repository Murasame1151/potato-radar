//! What crosses the boundary. The app's own types where they already were plain data (the decoder's record, the
//! models' outputs, a player's numbers), and the inputs the module reads them from. With the feature `serde` they have
//! the app's serde and Debug; the module is built without it, so none of these names is in it.
#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

use crate::wire;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::string::String;
use alloc::vec::Vec;

/// Capture point: owner team (-1 none), capturing team (-1 none), capture progress 0..1.
#[derive(Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(Debug, Serialize, Deserialize))]
pub struct Zone(pub Option<i64>, pub Option<i64>, pub Option<f64>);
wire!(Zone { 0, 1, 2 });

/// `[battle seconds, score team 0, score team 1, zones, hp per roster entry, damage dealt to the enemy per roster
/// entry]`; hp -1 = never seen. The client is not told of hits on ships it does not see, so damage is a lower bound.
#[derive(Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(Debug, Serialize, Deserialize))]
pub struct Snap(pub i64, pub Option<i64>, pub Option<i64>, pub Vec<Zone>, pub Vec<i64>, pub Vec<i64>);
wire!(Snap { 0, 1, 2, 3, 4, 5 });

/// (account, team, ship type, max health).
pub type RosterRow = (Option<i64>, Option<i64>, Option<i64>, Option<i64>);

#[derive(Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(Debug, Serialize, Deserialize))]
pub struct Record {
    pub file: String,
    pub players: Vec<RosterRow>,
    pub win: Option<i64>,
    pub hold: Option<Vec<(i64, i64)>>,
    pub kill: Option<BTreeMap<String, (i64, i64)>>,
    pub lose: Option<i64>,
    pub n_deaths: usize,
    pub snaps: Vec<Snap>,
}
wire!(Record { file, players, win, hold, kill, lose, n_deaths, snaps });

#[derive(Clone, Copy, PartialEq, Default)]
#[cfg_attr(feature = "serde", derive(Debug))]
pub struct RichShip {
    pub alive: bool,
    pub health: f64,
    pub regen_limit: f64,
    pub regen_used: f64,
    pub burning: i64,
    pub speed: f64,
    pub max_speed: f64,
    pub pos: Option<(f64, f64)>,
}
wire!(RichShip { alive, health, regen_limit, regen_used, burning, speed, max_speed, pos });

/// One player as the models see them. `vals` holds score, pr, wr, ship_wr, ship_dmg, log_battles, ship_log_battles,
/// ship_frags, avg_tier, band_wr, solo_wr, div_wr, ship_str, ship_std; None = unknown (hidden profile, bot, new ship).
#[derive(Clone, Default)]
#[cfg_attr(feature = "serde", derive(Debug, Deserialize))]
pub struct Token {
    pub ally: f64,
    pub me: f64,
    pub tier: f64,
    pub cls: String,
    pub bot: f64,
    pub hidden: f64,
    pub afk: f64,
    /// In a division in this battle: read by his division win rate instead of the solo one. The arena file does not
    /// say; `set_divisions` fills it in once the roster of the battle's stream is read.
    #[cfg_attr(feature = "serde", serde(default))]
    pub in_div: f64,
    #[cfg_attr(feature = "serde", serde(flatten))]
    pub vals: BTreeMap<String, Option<f64>>,
}
wire!(Token { ally, me, tier, cls, bot, hidden, afk, in_div, vals });

impl Token {
    pub fn get(&self, key: &str) -> Option<f64> {
        self.vals.get(key).copied().flatten()
    }
}

/// One player of a battle, as far as his due goes.
#[derive(Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(Debug))]
pub struct DueSeat {
    /// Damage a whole battle is worth of him.
    pub whole: f64,
    /// His damage ratio on the ship, floored; 1 when his stats are hidden or missing: the server average.
    pub ratio: f64,
    pub class: String,
    pub tier: i64,
    pub ally: bool,
}
wire!(DueSeat { whole, ratio, class, tier, ally });

/// `[battle seconds, damage dealt to the enemy by the records, damage taken from him, health (-1 never seen), fires
/// pinned, enemies sunk, damage credited for sinkings (`Decoder::credit`)]`, each per roster entry and as the client was
#[derive(Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(Debug, Serialize, Deserialize))]
pub struct Sample(pub i64, pub Vec<i64>, pub Vec<i64>, pub Vec<i64>, pub Vec<i64>, pub Vec<i64>, pub Vec<i64>, pub [Option<f64>; 2]);
wire!(Sample { 0, 1, 2, 3, 4, 5, 6, 7 });

#[derive(Clone)]
#[cfg_attr(feature = "serde", derive(Debug, Deserialize))]
pub struct Who {
    pub ally: bool,
    pub me: bool,
    pub cls: String,
    /// Damage a whole battle is worth of him (as `DueSeat::whole`); None for a ship without a server average.
    pub whole: Option<f64>,
    /// Not one of the game's bots, nor an account that farms.
    pub judged: bool,
}
wire!(Who { ally, me, cls, whole, judged });

/// Why a player is listed; he is listed once, for the first of these that holds.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(Debug, Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum Kind {
    /// Sank enough enemies lately; `value` = how many.
    Kill,
    /// Dealt a large share of a whole battle's due lately; that damage.
    Burst,
    /// Has dealt a multiple of what is due by now and is still dealing at his rate; that multiple.
    Hot,
    /// Set several fires lately; how many.
    Fire,
    /// An ally who took a large share of his own health lately and is still afloat; that damage.
    Tank,
    /// A clan battle's (`feed_op::CLAN_ALERTS`), where a ship that has just sunk by it is listed too. Torpedoes hit him
    /// lately; how many.
    Torpedoed,
    /// Lost a large share of his health in a short while, from several ships and still afloat; that share.
    Hurt,
    /// Fires at his ship's pace, hits far less than it usually does and has dealt a fraction of what it usually has by
    /// now; the share of his shells that hit.
    Fired,
    /// A cruiser or battleship that took a large share of his health in armour-piercing shells lately; that share.
    Ap,
    /// The large share of health lost, as `Hurt`: a destroyer several ships shot at; one ship dealt nearly all of it;
    /// he sank by it. That share.
    Focused,
    OneShip,
    SunkInOne,
}

impl crate::Wire for Kind {
    fn put(&self, w: &mut Vec<u8>) {
        w.push(*self as u8)
    }
    fn take(r: &mut &[u8]) -> Option<Self> {
        [Kind::Kill, Kind::Burst, Kind::Hot, Kind::Fire, Kind::Tank, Kind::Torpedoed, Kind::Hurt, Kind::Fired, Kind::Ap, Kind::Focused, Kind::OneShip, Kind::SunkInOne].get(u8::take(r)? as usize).copied()
    }
}

#[derive(Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(Debug, Serialize, Deserialize))]
pub struct Alert {
    pub account: i64,
    pub ally: bool,
    pub kind: Kind,
    pub value: f64,
}
wire!(Alert { account, ally, kind, value });

/// Chance of sinkings in the next two minutes: our side losing at least two ships more than theirs, and the other way
/// round.
#[derive(Clone, Copy, PartialEq)]
#[cfg_attr(feature = "serde", derive(Debug, Serialize, Deserialize))]
pub struct Risk {
    pub ours: f64,
    pub theirs: f64,
    /// The win probability if `ours` happens.
    pub after: f64,
}
wire!(Risk { ours, theirs, after });

/// How hard the battle is without the user and his division, and what it asks of them (user, 2026-12-11:
/// "排除掉我和队友,然后显示占比多大,现在达成了多少").
#[derive(Clone, Copy, PartialEq)]
#[cfg_attr(feature = "serde", derive(Debug, Serialize))]
pub struct Own {
    /// Pre-battle win probability as it is, and with average players in their seats.
    pub with: f64,
    pub without: f64,
    /// Damage that makes up the difference, and what they were seen to deal so far.
    pub target: f64,
    pub dealt: i64,
    /// Is there a division?
    pub division: bool,
    /// Damage that brings the battle to even odds (user, 2026-12-16: "按五五开线开工").
    pub even: f64,
    /// Damage that brings it to three to one (user, 2026-12-17: "打多少能稳赢75%胜率").
    pub sure: f64,
    /// The user's spotting and potential damage so far, as the damage worth the same base experience; spotting only
    /// for a destroyer, submarine or carrier (user, 2026-12-17: "区分（dd/ss/cv的视野分）和bb与ca的正常分数").
    pub credit: f64,
}
wire!(Own { with, without, target, dealt, division, even, sure, credit });

#[derive(Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(Debug, Serialize, Deserialize))]
pub struct ShipWeight {
    pub account: Option<i64>,
    pub ally: bool,
    /// Ship type (shipParamsId).
    pub ship: Option<i64>,
    /// Share of its own health left; 1 when never spotted.
    pub hp: f64,
    pub seen: bool,
    /// Change in the user's win probability if it sank now: negative for allies, positive for enemies.
    pub dp: f64,
    /// `dp` per full health bar of damage (share floored at 10%).
    pub per_bar: f64,
}
wire!(ShipWeight { account, ally, ship, hp, seen, dp, per_bar });

#[derive(Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(Debug, Serialize, Deserialize))]
pub struct ZoneWeight {
    pub zone: usize,
    /// "ally", "enemy" or "neutral".
    pub owner: String,
    /// Points the zone pays from now to a typical battle end.
    pub points: f64,
    /// Change in win probability if the user's team held it from now on; None when it already does.
    pub if_ours: Option<f64>,
    pub if_theirs: Option<f64>,
}
wire!(ZoneWeight { zone, owner, points, if_ours, if_theirs });

#[derive(Clone, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(Debug, Serialize, Deserialize))]
pub struct DeepStats {
    pub created_at: Option<i64>,
    pub has_pvp: bool,
    pub pvp_battles: u64,
    pub pvp_xp: u64,
    pub damage_scouting: u64,
    pub art_agro: u64,
    pub torpedo_agro: u64,
    pub capture_points: u64,
    pub dropped_capture_points: u64,
    pub main_hits: u64,
    pub main_shots: u64,
    pub rank_battles: u64,
    pub rank_wins: u64,
    pub rank_xp: u64,
    pub club_battles: u64,
    pub club_wins: u64,
    pub div2_battles: u64,
    pub div2_wins: u64,
    pub div3_battles: u64,
    pub div3_wins: u64,
    #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
    pub rank_damage: Option<u64>,
}
wire!(DeepStats { created_at, has_pvp, pvp_battles, pvp_xp, damage_scouting, art_agro, torpedo_agro, capture_points, dropped_capture_points, main_hits, main_shots, rank_battles, rank_wins, rank_xp, club_battles, club_wins, div2_battles, div2_wins, div3_battles, div3_wins ; .. });

#[derive(Clone, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(Debug, Serialize, Deserialize))]
pub struct PlayerClan {
    #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
    pub clan_id: Option<i64>,
    #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
    pub tag: Option<String>,
    #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
    pub role: Option<String>,
    #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
    pub joined_at: Option<i64>,
}
wire!(PlayerClan { clan_id, tag, role, joined_at });

/// Clan ladder info from `clans.worldofwarships.*/api/clanbase/<id>/claninfo/` (never shown in the UI).
#[derive(Clone, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(Debug, Serialize, Deserialize))]
pub struct ClanInfo {
    pub clan_id: i64,
    #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
    pub tag: Option<String>,
    #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
    pub league: Option<i64>,
    #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
    pub division: Option<i64>,
    #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
    pub public_rating: Option<f64>,
    #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
    pub max_league: Option<i64>,
    #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
    pub max_division: Option<i64>,
    #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
    pub max_public_rating: Option<f64>,
}
wire!(ClanInfo { clan_id, tag, league, division, public_rating, max_league, max_division, max_public_rating });

#[derive(Clone)]
#[cfg_attr(feature = "serde", derive(Debug, Deserialize))]
pub struct ShipSpec {
    pub hull_top_hp: f64,
    pub hull_stock_hp: f64,
    pub tier: i64,
    pub has_radar: f64,
    pub radar_range_km: f64,
    pub has_hydro: f64,
    pub has_smoke: f64,
    pub max_ehp_ratio: f64,
    pub min_conceal_km: f64,
    pub rarity_score: f64,
}
wire!(ShipSpec { hull_top_hp, hull_stock_hp, tier, has_radar, radar_range_km, has_hydro, has_smoke, max_ehp_ratio, min_conceal_km, rarity_score });

impl Default for ShipSpec {
    fn default() -> Self {
        Self { hull_top_hp: 0.0, hull_stock_hp: 0.0, tier: 0, has_radar: 0.0, radar_range_km: 0.0, has_hydro: 0.0, has_smoke: 0.0, max_ehp_ratio: 1.0, min_conceal_km: 12.0, rarity_score: 0.0 }
    }
}

/// 90-minute returning-player momentum per account (`s90_n`, `s90_wr`, `s90_dmg`).
#[derive(Clone, Copy, PartialEq)]
#[cfg_attr(feature = "serde", derive(Debug, Serialize, Deserialize))]
pub struct SessionStat {
    pub n: i64,
    pub wr: f64,
    pub dmg: f64,
}
wire!(SessionStat { n, wr, dmg });

impl SessionStat {
    /// No battle with the user in the window.
    pub const NONE: Self = Self { n: 0, wr: 0.5, dmg: 0.0 };
}

#[derive(Clone, Copy, PartialEq)]
#[cfg_attr(feature = "serde", derive(Debug, Serialize, Deserialize))]
pub struct Hyper {
    pub gamma: f64,
    pub lam0: f64,
    pub lam_c: f64,
    pub lam_m: f64,
    pub k_usual: f64,
}
wire!(Hyper { gamma, lam0, lam_c, lam_m, k_usual });

impl Default for Hyper {
    fn default() -> Self {
        Self { gamma: 0.985, lam0: 10.0, lam_c: 12.0, lam_m: 12.0, k_usual: 10.0 }
    }
}

/// overall, by class and solo / division, plus what he usually deals by 300 s per class.
#[derive(Clone, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(Debug, Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(default))]
pub struct Adapter {
    pub hyper: Hyper,
    pub n_battles: u64,
    pub s0: f64,
    pub h0: f64,
    pub sc: BTreeMap<String, f64>,
    pub hc: BTreeMap<String, f64>,
    pub sm: BTreeMap<String, f64>,
    pub hm: BTreeMap<String, f64>,
    pub usual_sum: BTreeMap<String, f64>,
    pub usual_w: BTreeMap<String, f64>,
    /// Battles taken or passed over, newest last: each counts once, across restarts too.
    /// All of them (15 bytes a battle): dropping old ones would have them learned again from a big replays folder.
    pub seen: VecDeque<String>,
}
wire!(Adapter { hyper, n_battles, s0, h0, sc, hc, sm, hm, usual_sum, usual_w, seen });

impl Adapter {
    pub fn new(hyper: Hyper) -> Self {
        Self { hyper, ..Default::default() }
    }

    /// Marks `id` as looked at without learning from it. False if it was before.
    pub fn pass(&mut self, id: &str) -> bool {
        if self.seen.iter().any(|s| s == id) {
            return false;
        }
        self.seen.push_back(id.into());
        true
    }
}

#[derive(Clone, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(Debug, Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(default))]
pub struct Personal {
    pub pre: Adapter,
    pub m5: Adapter,
}
wire!(Personal { pre, m5 });

impl Personal {
    pub fn new(hyper: Hyper) -> Self {
        Self { pre: Adapter::new(hyper), m5: Adapter::new(hyper) }
    }
}

// ---- inputs and outputs of the calls ----

/// Which models the module has.
#[derive(Clone, Copy, Default)]
pub struct Info {
    pub live: bool,
    pub margin: bool,
    /// The live model judges the blame mark again by experience once the replay has it.
    pub blame_after: bool,
    pub plan: [bool; 2],
}
wire!(Info { live, margin, blame_after, plan });

/// The thresholds a finished battle's moments are told by, and "lately" of the live alerts, in seconds.
#[derive(Clone, Copy, PartialEq)]
#[cfg_attr(feature = "serde", derive(Debug))]
pub struct Thresholds {
    pub from: f64,
    pub span: f64,
    pub burst: f64,
    pub fires: f64,
    pub kills: f64,
    /// The share of a side's damage with a name on it counts as at least this much.
    pub named_floor: f64,
}
wire!(Thresholds { from, span, burst, fires, kills, named_floor });

/// One player of a logged frame to judge against his due: settled by damage and experience over the `minute`s the battle
/// lasted, else by the damage seen by then (`named` = the share of his victims' loss with a name on it; None for a log
/// from before it was recorded).
#[derive(Clone)]
pub struct DueIn {
    pub seat: DueSeat,
    pub minute: f64,
    pub settled: bool,
    pub exact: bool,
    pub named: Option<f64>,
    pub dealt: f64,
    pub xp: Option<f64>,
}
wire!(DueIn { seat, minute, settled, exact, named, dealt, xp });

#[derive(Clone, Copy)]
pub struct DueOut {
    pub due: f64,
    /// Settled only.
    pub due_xp: Option<f64>,
    /// Dealt over due (settled: damage and experience averaged), padded while the battle runs.
    pub ratio: f64,
}
wire!(DueOut { due, due_xp, ratio });

/// A roster entry of the stream with what the decoder knows of him now.
#[derive(Clone, Default)]
pub struct FramePlayer {
    pub id: i64,
    pub account: Option<i64>,
    pub team: Option<i64>,
    pub division: Option<i64>,
    pub ship: Option<i64>,
    pub max_hp: Option<i64>,
    pub vehicle: Option<i64>,
    pub name: Option<String>,
    /// Battle second he was sunk.
    pub sunk: Option<i64>,
    /// Damage credited for the ships he sank (`Decoder::credit`).
    pub credit: i64,
}
wire!(FramePlayer { id, account, team, division, ship, max_hp, vehicle, name, sunk, credit });

/// One snapshot of the stream as the rich minute-5 features read it.
#[derive(Clone, Default)]
pub struct RichSnap {
    pub stage: Option<i64>,
    pub left: Option<i64>,
    pub duration: Option<i64>,
    /// Deaths known by then.
    pub dead: usize,
    pub ships: Vec<(i64, RichShip)>,
    /// (victim vehicle, attacker vehicle) -> damage.
    pub dealt: Vec<((i64, i64), f64)>,
}
wire!(RichSnap { stage, left, duration, dead, ships, dealt });

/// The battle up to minute 5, for the minute-5 model.
#[derive(Clone)]
pub struct M5In {
    pub record: Record,
    /// (victim vehicle, killer vehicle) in order.
    pub deaths: Vec<(Option<i64>, Option<i64>)>,
    pub snaps: Vec<RichSnap>,
}
wire!(M5In { record, deaths, snaps });

/// The decoder's state for one live frame.
#[derive(Clone, Default)]
pub struct FrameIn {
    /// battleStage of the latest snapshot; None before the battle logic exists.
    pub stage: Option<i64>,
    pub my_team: Option<i64>,
    /// The user's roster id.
    pub me: Option<i64>,
    /// Accounts of the user and his division.
    pub group: Vec<i64>,
    /// The user's own damage as the server reports it.
    pub own_damage: Option<i64>,
    /// `Decoder::named` of each team in the roster.
    pub named: Vec<(i64, Option<f64>)>,
    pub players: Vec<FramePlayer>,
    /// The latest snapshot as a record (no snapshot yet: None).
    pub record: Option<Record>,
    /// From 5:00 until the module has used it (`FrameOut::m5_done`).
    pub m5: Option<M5In>,
    /// Arms Race pick-ups so far by team 0 and team 1 (`RawSnap::picks`); None in a battle without them.
    pub picks: Option<[i64; 2]>,
    /// The user's own spotting and potential damage as the server reports them; None before the first report.
    pub own_spot: Option<i64>,
    pub own_agro: Option<i64>,
}
wire!(FrameIn { stage, my_team, me, group, own_damage, named, players, record, m5, picks, own_spot, own_agro });

/// Something the app writes in its log; `x` as the kind says.
#[derive(Clone, Copy)]
pub struct Event {
    pub kind: u8,
    pub x: [f64; 4],
}
wire!(Event { kind, x });

/// `Event::kind`s.
pub mod event {
    /// Full mode without its inputs at 5:00. x[1]: 1 = minute 5 by the no-request model, 2 = by the live model alone
    /// (no no-request model either).
    pub const LATE_INPUTS: u8 = 1;
    /// Full mode inputs missing after every try (x[0] = how many); x[1] as for `LATE_INPUTS`.
    pub const MISSING_INPUTS: u8 = 2;
    /// The minute-5 model's chance x[0], the personal correction x[1], the live model's chance x[2]; x[3] = 1 for the
    /// full mode.
    pub const M5: u8 = 4;
    /// The minute-5 model could not be worked out.
    pub const M5_FAILED: u8 = 5;
}

/// The models' numbers for one live frame; `players` in the order of `FrameIn::players`.
#[derive(Clone, Default)]
pub struct FrameOut {
    /// None after the battle.
    pub p: Option<f64>,
    pub risk: Option<Risk>,
    /// None until the roster is in.
    pub own: Option<Own>,
    /// (blame mark, (due by now, dealt over due)).
    pub players: Vec<(Option<[f64; 2]>, Option<(f64, f64)>)>,
    pub ship_weights: Vec<ShipWeight>,
    pub zone_weights: Vec<ZoneWeight>,
    /// The minute-5 model has been worked out (or given up): `FrameIn::m5` is no longer wanted.
    pub m5_done: bool,
    pub events: Vec<Event>,
    pub pulls: Vec<Pull>,
}
wire!(FrameOut { p, risk, own, players, ship_weights, zone_weights, m5_done, events, pulls });

#[derive(Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(Debug))]
pub struct Pull {
    /// One account for a player, two or three for a division.
    pub accounts: Vec<i64>,
    pub ally: bool,
    pub logit: f64,
}
wire!(Pull { accounts, ally, logit });

/// (`seats` of the first line): the personal correction learns from that and from nothing looked up later.
#[derive(Clone, Default)]
#[cfg_attr(feature = "serde", derive(Debug, Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(default))]
pub struct SeatPlayer {
    pub ally: bool,
    pub name: String,
    pub account_id: Option<String>,
    pub is_self: bool,
    pub ship_id: String,
    pub tier: u8,
    pub kind: String,
    /// 0 ready, 1 hidden, 2 not found, 3 bot, 4 unavailable.
    pub status: u8,
    pub afk_account: bool,
    /// (battles, pr, average tier).
    pub overall: Option<(u64, Option<f64>, Option<f64>)>,
    pub score: Option<f64>,
    /// (battles, win rate, damage ratio, frags ratio), the last three adjusted.
    pub ship_stats: Option<(u64, Option<f64>, Option<f64>, Option<f64>)>,
    /// The padded account win rate, and the skill level (`rating::level`), when the account's wins are known.
    pub wr: Option<f64>,
    pub level: Option<usize>,
    pub band_wr: Option<f64>,
    pub solo_wr: Option<f64>,
    pub div_wr: Option<f64>,
    /// Division battles behind `div_wr` (all battles minus solo): 0 means `div_wr` is the pad alone.
    pub div_battles: Option<u64>,
    pub ship_str: Option<f64>,
    pub wr_raw: Option<f64>,
    pub survival_rate: Option<f64>,
    pub dmg_ratio: Option<f64>,
    pub frags_ratio: Option<f64>,
    pub clan: Option<PlayerClan>,
    pub deep: Option<DeepStats>,
    /// ShipTool's [games, wins] of the ship by level, and its hard specs. Not in the log: they come from the tables
    /// in the program by the ship's id.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub shiptool: Option<[[u64; 2]; 3]>,
    #[cfg_attr(feature = "serde", serde(skip))]
    pub spec: Option<ShipSpec>,
}
wire!(SeatPlayer { ally, name, account_id, is_self, ship_id, tier, kind, status, afk_account, overall, score, ship_stats, wr, level, band_wr, solo_wr, div_wr, div_battles, ship_str, wr_raw, survival_rate, dmg_ratio, frags_ratio, clan, deep, shiptool, spec });

/// The players and the session stats of everyone in them.
#[derive(Clone, Default)]
#[cfg_attr(feature = "serde", derive(Debug, Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(default))]
pub struct PlanView {
    pub players: Vec<SeatPlayer>,
    pub session: Vec<(i64, SessionStat)>,
}
wire!(PlanView { players, session });

#[derive(Clone, Default)]
pub struct FullInputs {
    pub clans: Vec<(i64, ClanInfo)>,
    pub now_utc: f64,
}
wire!(FullInputs { clans, now_utc });

/// The pre-battle chance before the roster is in: everyone solo. `mode` 0 no-request, 1 full.
#[derive(Clone, Default)]
pub struct ForecastIn {
    pub mode: u8,
    pub view: PlanView,
    pub personal: Option<Personal>,
}
wire!(ForecastIn { mode, view, personal });

/// One finished battle for the personal correction: the seats as the battle had them, and the battle to 5:00 when
/// it lasted longer (no-request model).
#[derive(Clone, Default)]
pub struct LearnIn {
    pub view: PlanView,
    pub roster: Vec<FramePlayer>,
    pub my_team: i64,
    pub account: i64,
    pub m5: Option<M5In>,
}
wire!(LearnIn { view, roster, my_team, account, m5 });

#[derive(Clone, Default)]
pub struct LearnOut {
    pub cls: String,
    pub in_div: bool,
    pub z_pre: f64,
    pub m5: Option<(f64, Option<f64>)>,
}
wire!(LearnOut { cls, in_div, z_pre, m5 });

#[derive(Clone, Default)]
pub struct StepIn {
    pub adapter: Adapter,
    pub z: f64,
    pub won: bool,
    pub cls: String,
    pub in_div: bool,
    pub worth: Option<f64>,
    pub id: String,
}
wire!(StepIn { adapter, z, won, cls, in_div, worth, id });
