//! Plays the packet stream of a battle and keeps what the live model reads: the roster, deaths, every
//! ship's health, the scores and the capture points. A port of the parts of replays_unpack that
//! whatever the reference had already changed.
use super::alerts::{Fires, Sample};
use super::defs::{Defs, Type};
use super::pickle::{self, Obj};
use super::value::{bits_required, decode, Bits, Cur, Value};
use anyhow::{bail, Context, Result};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

mod observations;

pub use observations::{JointCursor, JointWatermark};
pub use radar_model_sys::{Record, RichShip, RosterRow, Snap, Zone};

/// Avatar methods the reference subscribes to: only their arguments are decoded.
const AVATAR_HOOKS: [&str; 8] = ["onBattleEnd", "onArenaStateReceived", "onGameRoomStateChanged", "receiveVehicleDeath", "onAchievementEarned", "receiveDamageStat", "receive_planeDeath", "onNewPlayerSpawnedInBattle"];

/// them, so arguments that do not decode are passed over, not refused.
const SHOT_HOOKS: [&str; 3] = ["receiveArtilleryShots", "receiveTorpedoes", "receiveShotKills"];
const GUN_HOOKS: [&str; 2] = ["shootOnClient", "shootATBAGuns"];
const TORPEDO_HIT: i64 = 99;
const SHELL_HITS: std::ops::RangeInclusive<i64> = 96..=100;

/// each with the replay clock of its packet. Ships are Vehicle entities.
#[derive(Debug, Clone, Default)]
pub struct Deeds {
    /// (clock, victim, attacker, damage): every damage record, one by one.
    pub damage: Vec<(f64, i64, i64, f64)>,
    /// (clock, the ship sunk, by whom).
    pub deaths: Vec<(f64, i64, i64)>,
    /// (clock, owner, ammunition, shells) of every salvo, the secondaries' too.
    pub salvos: Vec<(f64, i64, i64, usize)>,
    /// (clock, owner, torpedoes) of every launch this client was told of.
    pub torpedoes: Vec<(f64, i64, usize)>,
    /// When a ship near this client fired its main guns, and its secondaries: what tells the two kinds of salvo apart.
    pub main: HashMap<i64, Vec<f64>>,
    pub secondary: HashMap<i64, Vec<f64>>,
    /// (clock, owner, ammunition) of every shell that hit a ship.
    pub shell_hits: Vec<(f64, i64, i64)>,
    /// (clock, owner, every ship by its distance from where the torpedo ended, nearest first) of every torpedo that hit a
    /// ship: the record does not say which.
    pub torpedo_hits: Vec<(f64, i64, Vec<(f64, i64)>)>,
    /// (owner, shot) -> its ammunition; None = a torpedo.
    shots: HashMap<(i64, i64), Option<i64>>,
}

#[derive(Debug, Clone)]
pub struct Sight {
    pub clock: f64,
    pub snap: RawSnap,
    /// Vehicle -> (where, in this client's sight). A ship out of sight keeps its last health and place.
    pub ships: HashMap<i64, (Option<(f64, f64)>, bool)>,
    /// (where, radius) of the capture points, in the order of `RawSnap::zones`.
    pub zones: Vec<(Option<(f64, f64)>, Option<f64>)>,
}

/// One roster entry; fields the pickles did not carry stay None.
#[derive(Debug, Clone, Default)]
pub struct Player {
    pub id: i64,
    pub account: Option<i64>,
    pub team: Option<i64>,
    /// preBattleIdOnStart: the same number for everyone in one division, 0 for solo players.
    pub division: Option<i64>,
    /// shipParamsId: the ship type.
    pub ship: Option<i64>,
    pub max_hp: Option<i64>,
    /// shipId: the Vehicle entity.
    pub vehicle: Option<i64>,
    /// avatarId: the player's Avatar entity.
    pub avatar: Option<i64>,
    pub name: Option<String>,
    /// clanID, 0 or None without one.
    pub clan: Option<i64>,
    /// Which list of `onArenaStateReceived` the entry came in: 0 the players, 1 the bots, 2 the observers.
    pub list: usize,
}

#[derive(Debug, Clone)]
pub struct RawSnap {
    /// battleStage: 2 = loading, 1 = countdown, 0 = battle running, 3 = over.
    pub stage: Option<i64>,
    pub left: Option<i64>,
    pub duration: Option<i64>,
    /// (team id, score).
    pub score: Vec<(i64, i64)>,
    pub win: Option<i64>,
    pub lose: Option<i64>,
    /// (reward, period) per hold mission.
    pub hold: Vec<(i64, i64)>,
    /// Ship class -> (reward, penalty) for a sinking.
    pub kill: BTreeMap<String, (i64, i64)>,
    pub zones: Vec<Zone>,
    /// Vehicle entity -> (alive, health rounded). Enemy ships appear once spotted.
    pub ships: HashMap<i64, (bool, i64)>,
    pub rich_ships: HashMap<i64, RichShip>,
    /// Deaths announced so far.
    pub dead: usize,
    /// (victim's vehicle, attacker's vehicle) -> damage the client has been told of so far.
    pub dealt: HashMap<(i64, i64), f64>,
    /// Attacker's vehicle -> fires pinned on him so far (`alerts::Fires`).
    pub fires: HashMap<i64, i64>,
    /// The decoder's credit for sinkings and every ship's known loss of health so far (`Decoder::credit`, `named`).
    pub credit: Pairs,
    pub lost: HashMap<i64, f64>,
    /// Arms Race pick-ups taken so far by team 0 and team 1 (`BattleLogic.state.drop.picked`, seen whoever took them);
    /// None in a battle without them.
    pub picks: Option<[i64; 2]>,
}

/// (victim's vehicle, attacker's vehicle) -> damage.
type Pairs = HashMap<(i64, i64), f64>;

struct Entity {
    def: usize,
    /// Client properties by exposed index; None = never received.
    client: Vec<Option<Value>>,
}

impl Entity {
    fn new(defs: &Defs, def: usize) -> Self {
        Self { def, client: vec![None; defs.entities[def].client.len()] }
    }

    fn set(&mut self, defs: &Defs, index: usize, c: &mut Cur) -> Result<()> {
        let (_, ty) = defs.entities[self.def].client.get(index).context("属性序号越界")?;
        self.client[index] = Some(decode(&defs.types, *ty, c, 1)?);
        Ok(())
    }

    fn get<'a>(&'a self, defs: &Defs, name: &str) -> Option<&'a Value> {
        let i = defs.entities[self.def].client.iter().position(|(n, _)| n == name)?;
        self.client[i].as_ref()
    }

    fn get_at(&self, index: Option<usize>) -> Option<&Value> {
        self.client.get(index?)?.as_ref()
    }
}

/// Property and entity indices resolved once from `Defs` to avoid linear string scans on every packet.
struct HotDefs {
    vehicle_def: Option<usize>,
    vehicle_health: Option<usize>,
    vehicle_is_alive: Option<usize>,
    vehicle_regen_limit: Option<usize>,
    vehicle_regen_used: Option<usize>,
    vehicle_burning: Option<usize>,
    vehicle_speed: Option<usize>,
    vehicle_max_speed: Option<usize>,
    logic_def: Option<usize>,
    logic_stage: Option<usize>,
    logic_duration: Option<usize>,
    logic_time_left: Option<usize>,
    logic_state: Option<usize>,
    logic_result: Option<usize>,
    avatar_def: Option<usize>,
}

impl HotDefs {
    fn new(defs: &Defs) -> Self {
        let ent = |name: &str| defs.entities.iter().position(|e| e.name == name);
        let prop = |def: Option<usize>, name: &str| defs.entities[def?].client.iter().position(|(n, _)| n == name);
        let vehicle_def = ent("Vehicle");
        let logic_def = ent("BattleLogic");
        let avatar_def = ent("Avatar");
        Self {
            vehicle_def,
            vehicle_health: prop(vehicle_def, "health"),
            vehicle_is_alive: prop(vehicle_def, "isAlive"),
            vehicle_regen_limit: prop(vehicle_def, "regenCrewHpLimit"),
            vehicle_regen_used: prop(vehicle_def, "regeneratedHealth"),
            vehicle_burning: prop(vehicle_def, "burningFlags"),
            vehicle_speed: prop(vehicle_def, "serverSpeedRaw"),
            vehicle_max_speed: prop(vehicle_def, "maxServerSpeedRaw"),
            logic_def,
            logic_stage: prop(logic_def, "battleStage"),
            logic_duration: prop(logic_def, "duration"),
            logic_time_left: prop(logic_def, "timeLeft"),
            logic_state: prop(logic_def, "state"),
            logic_result: prop(logic_def, "battleResult"),
            avatar_def,
        }
    }
}

pub struct Decoder {
    research: Option<Box<observations::Trace>>,
    /// 主播模式: how the streamer mod in the user's game renames the players (`streamer`); its defaults until set.
    pub streamer_rule: crate::streamer::Rule,
    /// Collect full ballistic `deeds` (salvos/torpedoes/shots/hits) and `Follower::sights` (only clan battles read them).
    pub track_deeds: bool,
    defs: Arc<Defs>,
    hot: HotDefs,
    entities: HashMap<i64, Entity>,
    /// Entity ids in creation order (the reference's dict order).
    order: Vec<i64>,
    players: Vec<Player>,
    /// Player ids in the order of the latest full `onArenaStateReceived` (list 0) packet: StreamerMode numbers by
    /// each packet's own order, whereas `players` keeps first-seen order when early partial packets arrive (CN server).
    roster_order: Vec<i64>,
    /// (killed vehicle, battle second), in order.
    deaths: Vec<(Option<i64>, Option<i64>)>,
    /// Who sank each of `deaths`.
    killers: Vec<Option<i64>>,
    /// See `RawSnap::dealt`.
    dealt: HashMap<(i64, i64), f64>,
    fires: Fires,
    /// What the server tells this client of its own damage: (weapon, kind) -> total so far; kind 0 = to the enemy,
    /// 2 = spotting, 3 = potential (`OWN_SPOT`, `OWN_AGRO`).
    own_dealt: HashMap<(i64, i64), f64>,
    /// (sunk vehicle, the vehicle that sank it) -> the health the victim was last seen with. The blow that sinks a
    credit: HashMap<(i64, i64), f64>,
    /// Vehicle -> health it is known to have lost: drops seen, a lower health on coming back into view, and what
    /// was left when it sank. Damage to a ship out of the client's view has no record, but shows here later.
    lost: HashMap<i64, f64>,
    /// The player's own Avatar entity.
    me: Option<i64>,
    /// Last Position (0x0a) (x, z) per entity id; persists across entity re-creation.
    epos: HashMap<i64, (f64, f64)>,
    /// Replay clock of the packet being played: whoever feeds the packets sets it (`Follower`).
    pub clock: f64,
    pub deeds: Deeds,
    /// Where every entity was last: `epos`, where it was created (the capture points never move) and the user's own ship,
    place: HashMap<i64, (f64, f64)>,
    /// Entities that left this client's sight (EntityLeave) and have not come back.
    away: std::collections::HashSet<i64>,
}

/// Vehicle -> team from the first matching roster entry (same tie-break as `Decoder::seat`).
/// If a roster lists several players with the same vehicle, later entries do not overwrite the first.
pub(super) fn vehicle_teams(players: &[Player]) -> HashMap<i64, Option<i64>> {
    let mut teams = HashMap::new();
    for p in players {
        if let Some(v) = p.vehicle {
            teams.entry(v).or_insert(p.team);
        }
    }
    teams
}

impl Decoder {
    pub fn new(defs: Defs) -> Self {
        Self::new_shared(Arc::new(defs))
    }

    pub fn new_shared(defs: Arc<Defs>) -> Self {
        let hot = HotDefs::new(&defs);
        Self {
            research: None,
            streamer_rule: Default::default(),
            track_deeds: false,
            defs,
            hot,
            entities: HashMap::new(),
            order: Vec::new(),
            players: Vec::new(),
            roster_order: Vec::new(),
            deaths: Vec::new(),
            killers: Vec::new(),
            dealt: HashMap::new(),
            fires: Fires::default(),
            own_dealt: HashMap::new(),
            credit: HashMap::new(),
            lost: HashMap::new(),
            me: None,
            epos: HashMap::new(),
            clock: 0.0,
            deeds: Deeds::default(),
            place: HashMap::new(),
            away: Default::default(),
        }
    }

    /// (killed vehicle, battle second) in death order (`_death_map`).
    pub fn deaths(&self) -> &[(Option<i64>, Option<i64>)] {
        &self.deaths
    }

    /// The battle second by the battle logic's own clock; None before it has one.
    fn second(&self) -> Option<i64> {
        let logic_def = self.hot.logic_def?;
        let logic = self.entities.values().find(|e| e.def == logic_def)?;
        logic.get_at(self.hot.logic_duration)?.int()?.checked_sub(logic.get_at(self.hot.logic_time_left)?.int()?)
    }

    /// The running battle second (`duration - timeLeft`) while BattleLogic's `battleStage` is 0; None otherwise.
    pub fn running_second(&self) -> Option<i64> {
        let logic_def = self.hot.logic_def?;
        let logic = self.order.iter().filter_map(|id| self.entities.get(id)).find(|e| e.def == logic_def)?;
        let stage = logic.get_at(self.hot.logic_stage).and_then(Value::int);
        (stage == Some(0)).then(|| logic.get_at(self.hot.logic_duration).and_then(Value::int)?.checked_sub(logic.get_at(self.hot.logic_time_left).and_then(Value::int)?)).flatten()
    }

    pub fn players(&self) -> &[Player] {
        &self.players
    }

    /// The roster as `Record::players` has it.
    pub fn roster(&self) -> Vec<RosterRow> {
        self.players.iter().map(|p| (p.account, p.team, p.ship, p.max_hp)).collect()
    }

    /// The roster entry sailing `vehicle`.
    fn seat(&self, vehicle: i64) -> Option<&Player> {
        self.players.iter().find(|p| p.vehicle == Some(vehicle))
    }

    /// The user's own roster entry: the one whose Avatar is the entity this client plays.
    pub fn me(&self) -> Option<&Player> {
        self.players.iter().find(|p| p.avatar.is_some() && p.avatar == self.me)
    }

    /// 主播模式 as TTaro's StreamerMode (阿斯兰's 「主播福音-屏蔽全场id」) renames the players by `streamer_rule`: every
    /// player by his place in the players list of the roster from 0, as `Player_000`, but for those the rule leaves
    /// empty until the roster and the user are in. Its contacts it also leaves alone: this cannot know them.
    pub fn streamer(&self) -> Vec<(i64, String)> {
        let Some(me) = self.me() else { return Vec::new() };
        let r = &self.streamer_rule;
        let same = |a: Option<i64>, b: Option<i64>| a.is_some_and(|a| a != 0 && Some(a) == b);
        let friend = |p: &Player| r.friend && p.account.is_some_and(|a| r.friends.contains(&a));
        let kept = |p: &Player| r.own && p.id == me.id || r.divmate && same(me.division, p.division) || r.clanmate && same(me.clan, p.clan) || friend(p);
        let ordered: Vec<&Player> = if self.roster_order.is_empty() {
            self.players.iter().filter(|p| p.list == 0).collect()
        } else {
            let mut out: Vec<&Player> = self
                .roster_order
                .iter()
                .filter_map(|id| self.players.iter().find(|p| p.list == 0 && p.id == *id))
                .collect();
            for p in self.players.iter().filter(|p| p.list == 0) {
                if !self.roster_order.contains(&p.id) {
                    out.push(p);
                }
            }
            out
        };
        ordered
            .into_iter()
            .enumerate()
            .filter(|(_, p)| !kept(p))
            .filter_map(|(i, p)| Some((p.account?, format!("{}{i:03}", r.prefix))))
            .collect()
    }

    /// Accounts of the user and his division mates; empty until the roster is in.
    pub fn group(&self) -> Vec<i64> {
        let Some(me) = self.me() else { return Vec::new() };
        let mate = |p: &&Player| p.id == me.id || p.team == me.team && p.division == me.division && me.division.is_some_and(|d| d != 0);
        self.players.iter().filter(mate).filter_map(|p| p.account).collect()
    }

    /// By account: is the player in a division (two or more of one side sharing a division number)? Empty until the
    pub fn in_division(&self) -> HashMap<i64, bool> {
        let together = |p: &Player| p.division.is_some_and(|d| d != 0) && self.players.iter().filter(|q| q.team == p.team && q.division == p.division).count() > 1;
        self.players.iter().filter_map(|p| Some((p.account?, together(p)))).collect()
    }

    /// The user's own damage to the enemy so far, hits on ships out of sight included; None before the first report.
    pub fn own_damage(&self) -> Option<i64> {
        self.own_stat(0)
    }

}

/// Kinds of `receiveDamageStat` beside the damage (0): spotting and potential damage. Both match the results screen
/// (20 replays of 2026-12-16: 18 to the point, two off by 2 and by 0.3%; `replay::tests::own_spotting_and_potential_damage_match_the_results`).
pub const OWN_SPOT: i64 = 2;
pub const OWN_AGRO: i64 = 3;

impl Decoder {
    /// The user's own total of one kind of `receiveDamageStat` (`OWN_SPOT`, `OWN_AGRO`); None before its first report.
    pub fn own_stat(&self, kind: i64) -> Option<i64> {
        let of = self.own_dealt.iter().filter(|((_, k), _)| *k == kind).map(|(_, v)| v).collect::<Vec<_>>();
        (!of.is_empty()).then(|| of.into_iter().sum::<f64>().round() as i64)
    }

    /// Damage to the enemy `p` gets for the ships he sank, on top of the damage records (`Snap`'s last column).
    pub fn credit(&self, p: &Player) -> i64 {
        self.credit_in(&self.credit, p)
    }

    /// `credit` as it stood when `credit` was copied (`RawSnap::credit`).
    fn credit_in(&self, credit: &Pairs, p: &Player) -> i64 {
        let (Some(pv), Some(pt)) = (p.vehicle, p.team) else { return 0 };
        if credit.is_empty() {
            return 0;
        }
        // If several roster entries share a vehicle, keep the first matching player's team.
        let teams = vehicle_teams(&self.players);
        let enemy = |v: &i64| teams.get(v).copied().flatten().is_some_and(|qt| qt != pt);
        credit.iter().filter(|((victim, by), _)| *by == pv && enemy(victim)).map(|(_, h)| h).sum::<f64>().round() as i64
    }

    /// Per `(attacker vehicle, attacker team)`, total sinking credit dealt to ships on another known team.
    /// If several roster entries share a vehicle, keep the first matching player's team.
    pub(super) fn credit_sums(&self) -> HashMap<(i64, i64), i64> {
        Self::credit_sums_in(&self.credit, &vehicle_teams(&self.players))
    }

    fn credit_sums_in(credit: &Pairs, teams: &HashMap<i64, Option<i64>>) -> HashMap<(i64, i64), i64> {
        let mut sums: HashMap<(i64, i64), f64> = HashMap::new();
        for (&(victim, by), &h) in credit {
            if let (Some(vt), Some(bt)) = (teams.get(&victim).copied().flatten(), teams.get(&by).copied().flatten()) {
                if vt != bt {
                    *sums.entry((by, bt)).or_default() += h;
                }
            }
        }
        sums.into_iter().map(|(k, s)| (k, s.round() as i64)).collect()
    }

    /// Of the health the enemies of `team` are known to have lost, the share that has an attacker's name on it
    /// (damage records and sinkings); None while they have lost nothing. The rest was dealt to ships out of view.
    pub fn named(&self, team: i64) -> Option<f64> {
        self.named_in(&self.dealt, &self.credit, &self.lost, team)
    }

    /// `named` as it stood when the three were copied (`RawSnap`).
    fn named_in(&self, dealt: &Pairs, credit: &Pairs, lost: &HashMap<i64, f64>, team: i64) -> Option<f64> {
        self.named_with_teams(dealt, credit, lost, team, &vehicle_teams(&self.players))
    }

    fn named_with_teams(&self, dealt: &Pairs, credit: &Pairs, lost: &HashMap<i64, f64>, team: i64, teams: &HashMap<i64, Option<i64>>) -> Option<f64> {
        let side = |v: &i64| teams.get(v).copied().flatten();
        let ours = |v: &i64| side(v) == Some(team);
        let theirs = |v: &i64| side(v).is_some_and(|t| t != team);
        let lost: f64 = lost.iter().filter(|(v, _)| theirs(v)).map(|(_, h)| h).sum();
        let named: f64 = dealt.iter().chain(credit).filter(|((victim, by), _)| theirs(victim) && ours(by)).map(|(_, d)| d).sum();
        (lost > 0.0).then(|| (named / lost).min(1.0))
    }

    /// Per roster entry, the damage in `dealt` between ships of different teams that he took (`by_victim`) or dealt.
    fn across_with_teams(&self, dealt: &Pairs, by_victim: bool, teams: &HashMap<i64, Option<i64>>) -> Vec<i64> {
        let mut sum: HashMap<i64, f64> = HashMap::new();
        for ((victim, by), damage) in dealt {
            if let (Some(a), Some(b)) = (teams.get(victim).copied(), teams.get(by).copied()) {
                if a != b {
                    *sum.entry(if by_victim { *victim } else { *by }).or_default() += damage;
                }
            }
        }
        self.players.iter().map(|p| p.vehicle.and_then(|v| sum.get(&v)).map_or(0, |d| d.round_ties_even() as i64)).collect()
    }

    /// Pins new fires of `vehicle` on who set them, by the battle logic's clock.
    fn burn(&mut self, vehicle: i64, flags: Option<i64>) {
        if let Some((sec, flags)) = self.second().zip(flags) {
            self.fires.burn(sec, vehicle, flags);
        }
    }

    /// Health of a ship as last reported; None for anything that is not a ship.
    fn health(&self, id: i64) -> Option<f64> {
        let e = self.entities.get(&id)?;
        if Some(e.def) != self.hot.vehicle_def {
            return None;
        }
        e.get_at(self.hot.vehicle_health).and_then(Value::float)
    }

    /// Books what the ship `id` lost since its health was `before`. A sunk ship's health still moves; that is not damage.
    fn dropped(&mut self, id: i64, before: Option<f64>) {
        if let (Some(a), Some(b)) = (before, self.health(id)) {
            if b < a && !self.deaths.iter().any(|d| d.0 == Some(id)) {
                *self.lost.entry(id).or_default() += a - b;
            }
        }
    }

    /// The battle second a player's ship was sunk.
    pub fn sunk(&self, p: &Player) -> Option<i64> {
        self.deaths.iter().find(|d| d.0.is_some() && d.0 == p.vehicle)?.1
    }

    /// One packet of the stream (type ids of clients 12.6 and later).
    pub fn packet(&mut self, kind: u32, data: &[u8]) -> Result<()> {
        if let Some(trace) = self.research.as_mut() {
            trace.observe_clock(kind, self.clock);
        }
        let result = self.play(kind, data);
        if let Some(mut trace) = self.research.take() {
            if result.is_err() {
                trace.packet_error(self, kind, data);
            } else {
                trace.packet(self, kind, data);
            }
            self.research = Some(trace);
        }
        result
    }

    fn play(&mut self, kind: u32, data: &[u8]) -> Result<()> {
        let mut c = Cur { b: data };
        let lax = |n: i32| usize::try_from(n).unwrap_or(usize::MAX);
        match kind {
            0x0 => {
                let id = c.i32()? as i64;
                c.i16()?;
                self.player_create(id, c.blob32()?, true)
            }
            0x1 => {
                let id = c.i32()? as i64;
                c.take(32)?;
                self.player_create(id, c.blob32()?, false)
            }
            0x2 => c.take(5).map(drop),
            0x3 => {
                let id = c.i32()? as i64;
                c.take(8)?;
                self.known(id)?;
                self.away.remove(&id);
                Ok(())
            }
            0x4 => {
                let id = c.i32()? as i64;
                self.known(id)?;
                self.away.insert(id);
                Ok(())
            }
            0x5 => {
                let id = c.i32()? as i64;
                let ty = c.i16()? as usize;
                // vehicle id, space id, position, direction
                let at = c.take(32)?;
                let f = |i: usize| f32::from_le_bytes(at[i..i + 4].try_into().unwrap()) as f64;
                self.place.insert(id, (f(8), f(16)));
                let mut state = Cur { b: c.blob32()? };
                if ty == 0 || ty > self.defs.entities.len() {
                    bail!("实体类型 {ty} 不存在");
                }
                let mut ent = Entity::new(&self.defs, ty - 1);
                for _ in 0..state.u8()? {
                    let index = state.u8()? as usize;
                    ent.set(&self.defs, index, &mut state)?;
                }
                if !state.b.is_empty() {
                    bail!("实体 {id} 的初始属性后面还有 {} 字节", state.b.len());
                }
                // a ship that comes into view burning: the reference's property callbacks run on creation too
                let flags = (self.hot.vehicle_def == Some(ty - 1)).then_some(self.hot.vehicle_burning).flatten().and_then(|idx| ent.client.get(idx)?.as_ref()?.int());
                // a ship that comes back into view is created anew, with the health it has now
                let before = self.health(id);
                self.insert(id, ent);
                self.away.remove(&id);
                self.dropped(id, before);
                self.burn(id, flags);
                Ok(())
            }
            0x7 => {
                let id = c.u32()? as i64;
                let index = c.u32()? as usize;
                let mut value = Cur { b: c.blob32()? };
                let ent = self.entities.get_mut(&id).context("实体不存在")?;
                let is_vehicle = self.hot.vehicle_def == Some(ent.def);
                let track_hp = is_vehicle && self.hot.vehicle_health == Some(index);
                let before = if track_hp { ent.get_at(self.hot.vehicle_health).and_then(Value::float) } else { None };
                ent.set(&self.defs, index, &mut value)?;
                let after = if track_hp { ent.get_at(self.hot.vehicle_health).and_then(Value::float) } else { None };
                let flags = ent.client[index].as_ref().filter(|_| is_vehicle && self.hot.vehicle_burning == Some(index)).and_then(Value::int);
                if let (Some(a), Some(b)) = (before, after) {
                    if b < a && !self.deaths.iter().any(|d| d.0 == Some(id)) {
                        *self.lost.entry(id).or_default() += a - b;
                    }
                }
                self.burn(id, flags);
                Ok(())
            }
            0x8 => {
                let id = c.u32()? as i64;
                let index = c.u32()? as usize;
                self.method(id, index, c.blob32()?)
            }
            0xa => {
                let id = c.i32()? as i64;
                c.take(4)?; // vehicleId
                let x = f32::from_le_bytes(c.take(4)?.try_into().unwrap()) as f64;
                c.take(4)?; // y
                let z = f32::from_le_bytes(c.take(4)?.try_into().unwrap()) as f64;
                c.take(25)?; // positionError (12) + yaw/pitch/roll (12) + is_error (1)
                self.known(id)?;
                self.epos.insert(id, (x, z));
                self.place.insert(id, (x, z));
                Ok(())
            }
            // the user's own ship, or the one he watches once sunk (two entity ids, the second 0, then the position);
            // 0x2b before the packet types after 0x22 moved up one. The reference still waits for it there.
            0x2c => {
                let word = |i: usize| data.get(i..i + 4).map(|b| <[u8; 4]>::try_from(b).unwrap());
                if let (Some(id), Some([0, 0, 0, 0]), Some(x), Some(z)) = (word(0), word(4), word(8), word(16)) {
                    self.place.insert(i32::from_le_bytes(id) as i64, (f32::from_le_bytes(x) as f64, f32::from_le_bytes(z) as f64));
                }
                Ok(())
            }
            0x16 => {
                let n = lax(c.i32()?);
                std::str::from_utf8(c.take_lax(n)).map(drop).map_err(Into::into)
            }
            // battle results: the reference only parses the JSON here (its unpacking of the lists is not mirrored)
            0x22 => {
                let n = lax(c.i32()?);
                serde_json::from_slice::<serde_json::Value>(c.take_lax(n)).map(drop).map_err(Into::into)
            }
            0x23 => {
                let id = c.u32()? as i64;
                let slice = c.u8()? == 1;
                let size = c.u8()? as i8;
                c.take_lax(3);
                if c.b.len() as i64 != size as i64 {
                    bail!("嵌套属性包长度不符");
                }
                self.nested(id, slice, c.b)
            }
            0x28 => {
                c.take(12)?;
                let mut n = c.i32()?;
                if 16 + n as i64 + 64 != data.len() as i64 - 1 {
                    c.take_lax(132);
                    n = c.i32()?;
                }
                std::str::from_utf8(c.take_lax(lax(n))).map(drop).map_err(Into::into)
            }
            // shortcut: the reference can also fail here when the linked entity has no position yet; never seen
            0x2b => c.take(32).map(drop),
            // Lesta's roster (`lesta::adapt`): u32, u32, u8, then blocks of u32 length: something else, the players, the
            // bots, the observers
            super::lesta::ROSTER => {
                c.take(9)?;
                let n = c.u32()? as usize;
                c.take(n)?;
                let keys = &self.defs.players;
                for (list, keys) in [&keys.player, &keys.bot, &keys.observer].into_iter().enumerate() {
                    let n = c.u32()? as usize;
                    let batch = Self::read_roster(&mut self.players, c.take(n)?, keys, list, self.research.as_deref_mut(), self.clock)?;
                    if list == 0 && !batch.is_empty() && batch.len() >= self.roster_order.len() {
                        self.roster_order = batch;
                    }
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn known(&self, id: i64) -> Result<()> {
        self.entities.contains_key(&id).then_some(()).context("实体不存在")
    }

    fn insert(&mut self, id: i64, ent: Entity) {
        if self.entities.insert(id, ent).is_none() {
            self.order.push(id);
        }
    }

    /// BasePlayerCreate / CellPlayerCreate: the player's own Avatar, properties in .def order.
    fn player_create(&mut self, id: i64, state: &[u8], base: bool) -> Result<()> {
        let avatar = self.hot.avatar_def.context("定义里没有 Avatar")?;
        // an entity that already exists is updated in place; a new one is only registered once every property is read
        let mut ent = self.entities.remove(&id);
        let existed = ent.is_some();
        let e = ent.get_or_insert_with(|| Entity::new(&self.defs, avatar));
        let def = &self.defs.entities[e.def];
        let mut c = Cur { b: state };
        let read = (|| {
            for (name, ty) in if base { &def.base } else { &def.internal } {
                let value = decode(&self.defs.types, *ty, &mut c, 1)?;
                if !base {
                    let i = def.client.iter().position(|(n, _)| n == name).context("属性不在客户端列表里")?;
                    e.client[i] = Some(value);
                }
            }
            anyhow::Ok(())
        })();
        if let (true, Some(e)) = (existed || read.is_ok(), ent) {
            self.entities.insert(id, e);
            if !existed {
                self.order.push(id);
            }
        }
        if base && read.is_ok() {
            self.me = Some(id);
        }
        read
    }

    fn method(&mut self, id: i64, index: usize, data: &[u8]) -> Result<()> {
        let def = &self.defs.entities[self.entities.get(&id).context("实体不存在")?.def];
        let m = def.methods.get(index).context("方法序号越界")?;
        let subscribed = match def.name.as_str() {
            "Avatar" => AVATAR_HOOKS.contains(&m.name.as_str()),
            "Vehicle" => m.name == "receiveDamagesOnShip",
            _ => false,
        };
        let mut c = Cur { b: data };
        if !subscribed {
            if let Some(trace) = self.research.as_mut() {
                let method = m.name.as_str();
                let extra = match (def.name.as_str(), method) {
                    ("Avatar", "receivePlaneRocketPacks" | "receivePlaneSkipBombPacks" | "receivePlaneProjectilePack") => Some("aircraft"),
                    ("Avatar", "receiveDepthChargesPacks") => Some("depth"),
                    ("Avatar", "ownSmokeCreated" | "clientInsideSmoke" | "vehicleLeaveSmoke") => Some("smoke"),
                    ("Vehicle", "onConsumableUsed" | "consumableUsed") => Some("consumables"),
                    ("Vehicle", "onConsumableInterrupted" | "onConsumablePaused") => Some("consumable_status"),
                    _ => None,
                };
                if let Some(channel) = extra {
                    let limit = if def.name == "Vehicle" { 4096 } else { 16 << 10 };
                    let read = || m.args.iter().map(|(_, ty)| decode(&self.defs.types, *ty, &mut c, m.header)).collect::<Result<Vec<_>>>();
                    match (data.len() <= limit).then(read).and_then(Result::ok).filter(|_| c.b.is_empty()) {
                        Some(args) if def.name == "Avatar" => trace.air_or_smoke(self.clock, method, &args, &self.defs.types, &self.players),
                        Some(args) if args.len() == 1 + usize::from(channel == "consumables") => trace.consumable(self.clock, id, &args, method),
                        _ => trace.channel_error(channel),
                    }
                    return Ok(());
                }
            }
            let wanted = (self.track_deeds || self.research.is_some())
                && match def.name.as_str() {
                    "Avatar" => SHOT_HOOKS.contains(&m.name.as_str()),
                    "Vehicle" => GUN_HOOKS.contains(&m.name.as_str()),
                    _ => false,
                };
            if let Some(args) = wanted.then(|| m.args.iter().map(|(_, ty)| decode(&self.defs.types, *ty, &mut c, m.header)).collect::<Result<Vec<_>>>().ok()).flatten() {
                self.deed(id, index, &args);
            } else if let Some(trace) = self.research.as_mut().filter(|_| wanted) {
                trace.channel_error(if def.name == "Vehicle" { "guns" } else { "shots" });
            }
            return Ok(());
        }
        let args = m.args.iter().map(|(_, ty)| decode(&self.defs.types, *ty, &mut c, m.header)).collect::<Result<Vec<_>>>()?;
        if def.name == "Vehicle" {
            let (types, sec) = (&self.defs.types, self.second());
            let players = &self.players;
            let seat = |vehicle: i64| players.iter().find(|p| p.vehicle == Some(vehicle));
            // (team, health) of the ship that was hit: a fire's ticks are a share of its health
            let victim = seat(id).and_then(|p| Some((p.team, p.max_hp.filter(|h| *h != 0)? as f64)));
            // Lesta splits a record's damage into instantDamage and periodicDamage (fires, floods)
            let damage = |hit: &Value| {
                let part = |name: &str| hit.field(types, name).and_then(Value::float);
                part("damage").or_else(|| Some(part("instantDamage")? + part("periodicDamage")?))
            };
            for hit in args.first().and_then(Value::list).unwrap_or_default() {
                if let (Some(by), Some(damage)) = (hit.field(types, "vehicleID").and_then(Value::int), damage(hit)) {
                    *self.dealt.entry((id, by)).or_default() += damage;
                    self.deeds.damage.push((self.clock, id, by, damage));
                    if let Some(trace) = self.research.as_deref_mut() {
                        let part = |key| hit.field(types, key).and_then(Value::float);
                        trace.damage(self.clock, by, id, damage, part("instantDamage").zip(part("periodicDamage")));
                    }
                    if let (Some(sec), Some((team, health)), Some(attacker)) = (sec, victim, seat(by)) {
                        if attacker.team != team {
                            self.fires.damage(sec, id, by, damage, health);
                        }
                    }
                }
            }
            return Ok(());
        }
        if m.name == "receiveDamageStat" {
            let Some(Value::Bytes(blob) | Value::Str(blob)) = args.first() else { bail!("伤害统计不是字节串") };
            let Obj::Dict(stats) = pickle::blob(blob)? else { bail!("伤害统计不是字典") };
            // (weapon, kind: 0 = the enemy) -> [hits, damage], both since the battle began; only weapons with news are sent
            for (key, value) in &stats {
                let (Obj::Seq(key), Obj::Seq(value)) = (key, value) else { continue };
                let ([Obj::Int(weapon), Obj::Int(kind)], [_, damage]) = (key.as_slice(), value.as_slice()) else { continue };
                let damage = match damage {
                    Obj::Float(v) => *v,
                    Obj::Int(v) => *v as f64,
                    _ => continue,
                };
                let previous = self.own_dealt.insert((*weapon, *kind), damage);
                if let Some(trace) = self.research.as_deref_mut().filter(|_| previous != Some(damage)) {
                    trace.own(self.clock, *weapon, *kind, damage);
                }
            }
            if let Some(trace) = self.research.as_mut() {
                trace.own_targets(self.clock, args.get(1));
            }
            return Ok(());
        }
        let Some(at) = self.defs.hooks.get(&m.name) else { return Ok(()) };
        if m.name == "receiveVehicleDeath" {
            let killed = at.first().and_then(|&i| args.get(i)).and_then(Value::int);
            let by = at.get(1).and_then(|&i| args.get(i)).and_then(Value::int);
            let mut credit = None;
            if let Some((k, left)) = killed.and_then(|k| Some((k, self.health(k)?))) {
                if left > 0.0 && !self.deaths.iter().any(|d| d.0 == killed) {
                    *self.lost.entry(k).or_default() += left;
                    if let Some(by) = by {
                        *self.credit.entry((k, by)).or_default() += left;
                        credit = Some(left);
                    }
                }
            }
            if let Some(trace) = self.research.as_deref_mut() {
                trace.death(self.clock, killed, by, args.get(2).and_then(Value::int), credit);
            }
            self.deaths.push((killed, self.second()));
            self.killers.push(by);
            if let Some(pair) = killed.zip(by) {
                self.deeds.deaths.push((self.clock, pair.0, pair.1));
            }
            return Ok(());
        }
        let keys = &self.defs.players;
        for (list, (i, keys)) in at.iter().zip([&keys.player, &keys.bot, &keys.observer]).enumerate() {
            let Some(arg) = args.get(*i) else { bail!("名单参数下标越界") };
            let blob = match arg {
                Value::Bytes(b) => b,
                // a STRING that is valid UTF-8 reaches the reference's pickle.loads as text, which it rejects
                Value::Str(b) if std::str::from_utf8(b).is_err() => b,
                _ => bail!("名单参数不是字节串"),
            };
            let batch = Self::read_roster(&mut self.players, blob, keys, list, self.research.as_deref_mut(), self.clock)?;
            if list == 0 && !batch.is_empty() && batch.len() >= self.roster_order.len() {
                self.roster_order = batch;
            }
        }
        Ok(())
    }

    /// One call of `SHOT_HOOKS` (on the Avatar) or `GUN_HOOKS` (on the ship `id`), into `deeds`.
    fn deed(&mut self, id: i64, method: usize, args: &[Value]) {
        let (types, t) = (&self.defs.types, self.clock);
        let int = |v: &Value, name: &str| v.field(types, name).and_then(Value::int);
        let list = |v: &'_ Value, name: &str| v.field(types, name).and_then(Value::list).map(<[Value]>::to_vec);
        let packs = || args.first().and_then(Value::list).unwrap_or_default();
        let name = self.defs.entities[self.entities[&id].def].methods[method].name.as_str();
        if let Some(trace) = self.research.as_mut().filter(|_| GUN_HOOKS.contains(&name)) {
            trace.gun(t, id, name, args.first().and_then(Value::int));
        }
        match name {
            // its first argument tells the weapon: 0 = the main guns
            "shootOnClient" if self.track_deeds && args.first().is_none_or(|a| a.int() == Some(0)) => self.deeds.main.entry(id).or_default().push(t),
            "shootATBAGuns" if self.track_deeds => self.deeds.secondary.entry(id).or_default().push(t),
            "receiveArtilleryShots" => {
                for k in packs() {
                    let (Some(owner), Some(ammo), Some(shots)) = (int(k, "ownerID"), int(k, "paramsID"), list(k, "shots")) else { continue };
                    if self.track_deeds {
                        self.deeds.salvos.push((t, owner, ammo, shots.len()));
                    }
                    if let Some(trace) = self.research.as_deref_mut() {
                        trace.shots(t, owner, Some(ammo), shots.len(), 0);
                    }
                    if self.track_deeds {
                        self.deeds.shots.extend(shots.iter().filter_map(|x| Some(((owner, int(x, "shotID")?), Some(ammo)))));
                    }
                }
            }
            "receiveTorpedoes" => {
                for k in packs() {
                    let (Some(owner), Some(shots)) = (int(k, "ownerID"), list(k, "torpedoes")) else { continue };
                    if self.track_deeds {
                        self.deeds.torpedoes.push((t, owner, shots.len()));
                    }
                    if let Some(trace) = self.research.as_deref_mut() {
                        trace.shots(t, owner, int(k, "paramsID"), shots.len(), 1);
                    }
                    if self.track_deeds {
                        self.deeds.shots.extend(shots.iter().filter_map(|x| Some(((owner, int(x, "shotID")?), None))));
                    }
                }
            }
            "receiveShotKills" if self.track_deeds => {
                let vehicle_def = self.hot.vehicle_def;
                for k in packs() {
                    let (Some(owner), Some(hit), Some(ends)) = (int(k, "ownerID"), int(k, "hitType"), list(k, "kills")) else { continue };
                    for x in &ends {
                        match int(x, "shotID").and_then(|shot| self.deeds.shots.get(&(owner, shot))) {
                            Some(None) if hit == TORPEDO_HIT => {
                                let Some(Value::Vec3(x, _, z)) = x.field(types, "pos") else { continue };
                                let ship = |id: &&i64| Some(self.entities[*id].def) == vehicle_def;
                                let mut near: Vec<(f64, i64)> = self.order.iter().filter(ship).filter_map(|id| self.place.get(id).map(|p| ((p.0 - x).hypot(p.1 - z), *id))).collect();
                                near.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
                                self.deeds.torpedo_hits.push((t, owner, near));
                            }
                            Some(Some(ammo)) if SHELL_HITS.contains(&hit) => self.deeds.shell_hits.push((t, owner, *ammo)),
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
    }

    /// Where each roster ship is, or was last seen, in roster order; ships never placed yet are left out.
    pub fn places(&self) -> Vec<super::model::ShipPlace> {
        let tenth = |v: f64| (v * 10.0).round() / 10.0;
        self.players
            .iter()
            .filter_map(|p| {
                let v = p.vehicle?;
                let (x, z) = *self.place.get(&v)?;
                Some(super::model::ShipPlace { account: p.account, x: tenth(x), z: tenth(z), seen: !self.away.contains(&v) })
            })
            .collect()
    }

    pub fn sight(&self) -> Option<Sight> {
        let snap = self.snapshot().filter(|s| s.stage == Some(0) && s.left.is_some())?;
        let (defs, types) = (&self.defs, &self.defs.types);
        let logic = self.order.iter().map(|id| &self.entities[id]).find(|e| defs.entities[e.def].name == "BattleLogic")?;
        let points = logic.get(defs, "state")?.field(types, "controlPoints").and_then(Value::list).unwrap_or_default();
        let radius = |z: &Entity| match z.get(defs, "radius") {
            Some(Value::Float(v)) => Some(*v),
            Some(Value::Int(v)) => Some(*v as f64),
            _ => None,
        };
        // the same ones, in the same order, as `snapshot` has in `zones`
        let zones = points.iter().filter_map(|id| id.int().and_then(|id| Some((self.place.get(&id).copied(), radius(self.entities.get(&id)?))))).collect();
        let ships = snap.rich_ships.keys().map(|id| (*id, (self.place.get(id).copied(), !self.away.contains(id)))).collect();
        Some(Sight { clock: self.clock, snap, ships, zones })
    }

    /// Returns the player ids in this packet's own order.
    fn read_roster(players: &mut Vec<Player>, blob: &[u8], keys: &HashMap<String, String>, from: usize, mut trace: Option<&mut observations::Trace>, clock: f64) -> Result<Vec<i64>> {
        let Obj::Seq(list) = pickle::roster(blob, trace.is_some())? else { bail!("名单不是列表") };
        let mut order = Vec::with_capacity(list.len());
        for info in list {
            let Obj::Seq(pairs) = info else { bail!("名单条目不是列表") };
            let mut fields = Vec::with_capacity(pairs.len());
            for pair in &pairs {
                let Obj::Seq(kv) = pair else { bail!("名单字段不是键值对") };
                let [Obj::Int(k), v] = kv.as_slice() else { bail!("名单字段不是键值对") };
                fields.push((keys.get(&k.to_string()).with_context(|| format!("名单字段 {k} 不认识"))?.as_str(), v));
            }
            let id = fields.iter().rev().find(|(n, _)| *n == "id").context("名单条目没有 id")?.1;
            let Obj::Int(id) = id else { bail!("名单条目的 id 不是整数") };
            order.push(*id);
            let at = players.iter().position(|p| p.id == *id).unwrap_or_else(|| {
                players.push(Player { id: *id, list: from, ..Default::default() });
                players.len() - 1
            });
            let p = &mut players[at];
            let int = |v: &Obj| if let Obj::Int(v) = v { Some(*v) } else { None };
            for &(name, v) in &fields {
                match name {
                    "accountDBID" => p.account = int(v),
                    "teamId" => p.team = int(v),
                    "preBattleIdOnStart" => p.division = int(v),
                    "clanID" => p.clan = int(v),
                    "shipParamsId" => p.ship = int(v),
                    "maxHealth" => p.max_hp = int(v),
                    "shipId" => p.vehicle = int(v),
                    "avatarId" => p.avatar = int(v),
                    "name" => p.name = if let Obj::Bytes(b) = v { Some(String::from_utf8_lossy(b).into_owned()) } else { None },
                    _ => {}
                }
            }
            if let Some(t) = trace.as_deref_mut() {
                t.roster(clock, p, &fields);
            }
        }
        Ok(order)
    }

    /// NestedProperty.read_and_apply: a bit-packed path into one client property, then either a new
    /// value for a dict field or list element, or a list slice to replace.
    fn nested(&mut self, id: i64, slice: bool, payload: &[u8]) -> Result<()> {
        let types = &self.defs.types;
        let ent = self.entities.get_mut(&id).context("实体不存在")?;
        let mut bits = Bits::new(payload);
        if bits.get(1)? == 0 {
            bail!("嵌套属性路径是空的");
        }
        let index = bits.get(bits_required(ent.client.len()))?;
        let mut obj = ent.client.get_mut(index).context("属性序号越界")?.as_mut().context("属性还没收到过")?;
        // the path goes on while the continue bit is set and the object is a non-empty container
        while bits.get(1)? == 1 {
            let items = match obj {
                Value::Dict(_, v) | Value::List(_, v) if v.is_empty() => break,
                Value::Dict(_, v) | Value::List(_, v) => v,
                _ => bail!("嵌套属性路径走到了标量上"),
            };
            let index = bits.get(bits_required(items.len()))?;
            obj = items.get_mut(index).context("嵌套属性路径越界")?;
        }
        match obj {
            Value::Dict(ty, vals) => {
                if slice {
                    bail!("字典不能切片");
                }
                let Type::Dict { fields, .. } = &types[*ty] else { bail!("类型表不一致") };
                let index = bits.get(bits_required(vals.len()))?;
                let (_, field) = fields.get(index).context("字段序号越界")?;
                vals[index] = decode(types, *field, &mut Cur { b: bits.rest() }, 1)?;
            }
            Value::List(of, vals) => {
                let width = bits_required(vals.len() + slice as usize);
                let first = bits.get(width)?;
                let last = if slice { bits.get(width)? } else { 0 };
                let mut c = Cur { b: bits.rest() };
                let mut new = Vec::new();
                while !c.b.is_empty() {
                    let before = c.b.len();
                    new.push(decode(types, *of, &mut c, 1)?);
                    if c.b.len() >= before {
                        bail!("嵌套列表元素未消耗字节");
                    }
                }
                if slice {
                    let first = first.min(vals.len());
                    vals.splice(first..last.clamp(first, vals.len()), new);
                } else {
                    // no data = the element becomes None
                    *vals.get_mut(first).context("列表序号越界")? = new.into_iter().next().unwrap_or(Value::None);
                }
            }
            _ => bail!("嵌套属性的目标不是容器"),
        }
        Ok(())
    }

    /// How the game says the battle ended: (BattleLogic's `battleResult.winnerTeamId`, seconds played by its `duration`
    /// less `timeLeft`). The winner is -2 while the battle is on. None without a BattleLogic that has them.
    pub fn ended(&self) -> Option<(i64, Option<i64>)> {
        let logic_def = self.hot.logic_def?;
        let logic = self.order.iter().map(|id| &self.entities[id]).find(|e| e.def == logic_def)?;
        let winner = logic.get_at(self.hot.logic_result)?.field(&self.defs.types, "winnerTeamId")?.int()?;
        let duration = logic.get_at(self.hot.logic_duration).and_then(Value::int);
        let left = logic.get_at(self.hot.logic_time_left).and_then(Value::int);
        Some((winner, duration.zip(left).and_then(|(d, left)| d.checked_sub(left))))
    }

    pub fn snapshot(&self) -> Option<RawSnap> {
        self.build_snapshot(true).map(|s| s.into_raw(self))
    }

    /// Snapshot state needed by `LiveModel::estimate()` without cloning `dealt`, `fires`, `credit`, or `lost`.
    /// Returns `(stage, picks, record)` where `record` is `Some` only when `need_record` is true.
    pub(super) fn snapshot_for_frame(&self, need_record: bool, teams: &HashMap<i64, Option<i64>>) -> Result<Option<(Option<i64>, Option<[i64; 2]>, Option<Record>)>> {
        let Some(base) = self.build_snapshot(need_record) else { return Ok(None) };
        let (stage, picks) = (base.stage, base.picks);
        let record = if need_record {
            let mut snaps = Vec::new();
            if stage == Some(0) && base.left.is_some() {
                let sec = base.duration.context("没有对局时长")?.checked_sub(base.left.unwrap_or(0)).context("对局时长溢出")?;
                let dead = &self.deaths;
                let hp = self.players.iter().map(|p| match p.vehicle.and_then(|v| base.ships.get(&v)) {
                    _ if dead.iter().any(|d| d.0 == p.vehicle) => 0,
                    Some((alive, hp)) => if *alive { *hp } else { 0 },
                    None => -1,
                });
                let score = |team| base.score.iter().rev().find(|(t, _)| *t == team).map(|(_, v)| *v);
                snaps.push(Snap(sec, score(0), score(1), base.zones, hp.collect(), self.across_with_teams(&self.dealt, false, teams)));
            }
            Some(Record {
                file: String::new(),
                players: self.roster(),
                win: base.win,
                hold: Some(base.hold),
                kill: Some(base.kill),
                lose: base.lose,
                n_deaths: self.deaths.len(),
                snaps,
            })
        } else {
            None
        };
        Ok(Some((stage, picks, record)))
    }

    fn build_snapshot(&self, with_ships: bool) -> Option<SnapBase> {
        let (defs, types, hot) = (&self.defs, &self.defs.types, &self.hot);
        let logic_def = hot.logic_def?;
        let logic = self.order.iter().map(|id| &self.entities[id]).find(|e| e.def == logic_def)?;
        let state = logic.get_at(hot.logic_state).filter(|s| matches!(s, Value::Dict(..)))?;
        let list = |v: &'_ Value, name: &str| -> Option<Vec<Value>> { v.field(types, name).map_or(Some(Vec::new()), |l| l.list().map(<[Value]>::to_vec)) };
        let mut zones = Vec::new();
        for id in list(state, "controlPoints")? {
            let Some(z) = id.int().and_then(|id| self.entities.get(&id)) else { continue };
            let capture = z.get(defs, "componentsState").and_then(|c| c.field(types, "captureLogic"));
            let part = |name: &str| capture.and_then(|c| c.field(types, name));
            zones.push(Zone(z.get(defs, "teamId").and_then(Value::int), part("invaderTeam").and_then(Value::int), part("progress").and_then(Value::float)));
        }
        let num = |e: &Entity, idx: Option<usize>| match e.get_at(idx) {
            Some(Value::Float(v)) => Some(*v),
            Some(Value::Int(v)) => Some(*v as f64),
            _ => None,
        };
        let or_def = |v: Option<f64>, d: f64| match v {
            Some(x) if x != 0.0 => x,
            _ => d,
        };
        let (ships, rich_ships) = if with_ships {
            let vehicle_def = hot.vehicle_def;
            let vehicles = || self.order.iter().map(|id| (*id, &self.entities[id])).filter(move |(_, e)| Some(e.def) == vehicle_def);
            let ships = vehicles()
                .map(|(id, e)| (id, (e.get_at(hot.vehicle_is_alive).and_then(Value::int).is_some_and(|v| v != 0), e.get_at(hot.vehicle_health).and_then(Value::float).unwrap_or(0.0).round_ties_even() as i64)))
                .collect();
            let rich_ships = vehicles()
                .map(|(id, e)| {
                    (
                        id,
                        RichShip {
                            alive: e.get_at(hot.vehicle_is_alive).and_then(Value::int).is_some_and(|v| v != 0),
                            health: num(e, hot.vehicle_health).unwrap_or(0.0),
                            regen_limit: or_def(num(e, hot.vehicle_regen_limit), 0.0),
                            regen_used: or_def(num(e, hot.vehicle_regen_used), 0.0),
                            burning: e.get_at(hot.vehicle_burning).and_then(Value::int).unwrap_or(0),
                            speed: or_def(num(e, hot.vehicle_speed), 0.0),
                            max_speed: or_def(num(e, hot.vehicle_max_speed), 1.0),
                            pos: self.epos.get(&id).copied(),
                        },
                    )
                })
                .collect();
            (ships, rich_ships)
        } else {
            (HashMap::new(), HashMap::new())
        };
        // missions may be None: then every list is empty and the scores to win and lose are unknown
        let missions = state.field(types, "missions").filter(|m| matches!(m, Value::Dict(..)));
        let rows = |name: &str| missions.map_or(Some(Vec::new()), |m| list(m, name));
        let pair = |v: &Value, a: &str, b: &str| Some((v.field(types, a)?.int()?, v.field(types, b)?.int()?));
        let mut kill = BTreeMap::new();
        for k in rows("kill")? {
            let Value::Str(class) = k.field(types, "shipType")? else { return None };
            kill.insert(String::from_utf8_lossy(class).into_owned(), pair(&k, "reward", "penalty")?);
        }
        // one pick-up can name two ships of the same team: it counts once, for the team of the first one known
        let picks = state.field(types, "drop").filter(|d| matches!(d, Value::Dict(..))).map(|d| {
            let mut n = [0; 2];
            for pick in list(d, "picked").unwrap_or_default() {
                let owners = list(&pick, "owners").unwrap_or_default();
                if let Some(t @ (0 | 1)) = owners.iter().find_map(|o| o.int().and_then(|v| self.seat(v)).and_then(|p| p.team)) {
                    n[t as usize] += 1;
                }
            }
            n
        });
        Some(SnapBase {
            stage: logic.get_at(hot.logic_stage).and_then(Value::int),
            left: logic.get_at(hot.logic_time_left).and_then(Value::int),
            duration: logic.get_at(hot.logic_duration).and_then(Value::int),
            score: rows("teamsScore")?.iter().map(|x| pair(x, "teamId", "score")).collect::<Option<_>>()?,
            win: missions.and_then(|m| m.field(types, "teamWinScore")).and_then(Value::int),
            lose: missions.and_then(|m| m.field(types, "teamLoseScore")).and_then(Value::int),
            hold: rows("hold")?.iter().map(|h| pair(h, "reward", "period")).collect::<Option<_>>()?,
            kill,
            zones,
            ships,
            rich_ships,
            picks,
        })
    }

    fn snap_hp(&self, s: &RawSnap) -> Vec<i64> {
        let dead = self.deaths.get(..s.dead).unwrap_or(&self.deaths);
        self.players
            .iter()
            .map(|p| match p.vehicle.and_then(|v| s.ships.get(&v)) {
                _ if dead.iter().any(|d| d.0 == p.vehicle) => 0,
                Some((alive, hp)) => if *alive { *hp } else { 0 },
                None => -1,
            })
            .collect()
    }

    fn sample_of(&self, s: &RawSnap, sec: i64, teams: &HashMap<i64, Option<i64>>) -> Sample {
        let dead = self.deaths.get(..s.dead).unwrap_or(&self.deaths);
        let team = |vehicle: Option<i64>| vehicle.and_then(|v| teams.get(&v).copied());
        let per_player = |f: &dyn Fn(&Player) -> i64| self.players.iter().map(f).collect::<Vec<_>>();
        let sunk_by = |p: &Player| dead.iter().zip(&self.killers).filter(|(d, k)| k.is_some() && **k == p.vehicle && team(d.0).is_some_and(|t| t != p.team)).count() as i64;
        let fires = per_player(&|p| p.vehicle.and_then(|v| s.fires.get(&v)).copied().unwrap_or(0));
        let named = [0, 1].map(|t| self.named_with_teams(&s.dealt, &s.credit, &s.lost, t, teams));
        let credits = Self::credit_sums_in(&s.credit, teams);
        let dealt = self.across_with_teams(&s.dealt, false, teams);
        let took = self.across_with_teams(&s.dealt, true, teams);
        let hp = self.snap_hp(s);
        Sample(sec, dealt, took, hp, fires, per_player(&sunk_by), per_player(&|p| p.vehicle.zip(p.team).and_then(|k| credits.get(&k).copied()).unwrap_or(0)), named)
    }

    /// Only the two snapshots `LiveModel::alerts` reads (the latest running one and the latest one at least `span` s earlier),
    /// avoiding O(T) `Sample` rebuilds on every frame.
    pub(super) fn alert_samples(&self, snaps: &[RawSnap], span: f64) -> Result<Option<(Sample, Option<Sample>)>> {
        let mut running = snaps.iter().enumerate().rev().filter(|(_, s)| s.stage == Some(0) && s.left.is_some());
        let Some((now_idx, now_snap)) = running.next() else { return Ok(None) };
        let now_sec = now_snap.duration.context("没有对局时长")?.checked_sub(now_snap.left.unwrap_or(0)).context("对局时长溢出")?;
        let cutoff = now_sec as f64 - span;
        let mut old_snap = None;
        if (now_sec as f64) <= cutoff {
            old_snap = Some((now_snap, now_sec));
        } else {
            for (_, s) in snaps[..now_idx].iter().enumerate().rev().filter(|(_, s)| s.stage == Some(0) && s.left.is_some()) {
                let sec = s.duration.context("没有对局时长")?.checked_sub(s.left.unwrap_or(0)).context("对局时长溢出")?;
                if (sec as f64) <= cutoff {
                    old_snap = Some((s, sec));
                    break;
                }
            }
        }
        let teams = vehicle_teams(&self.players);
        let now = self.sample_of(now_snap, now_sec, &teams);
        let old = old_snap.map(|(s, sec)| self.sample_of(s, sec, &teams));
        Ok(Some((now, old)))
    }

    pub fn samples(&self, snaps: &[RawSnap]) -> Result<Vec<Sample>> {
        let teams = vehicle_teams(&self.players);
        let mut out = Vec::new();
        for s in snaps.iter().filter(|s| s.stage == Some(0) && s.left.is_some()) {
            let sec = s.duration.context("没有对局时长")?.checked_sub(s.left.unwrap_or(0)).context("对局时长溢出")?;
            out.push(self.sample_of(s, sec, &teams));
        }
        Ok(out)
    }

    pub fn record(&self, file: &str, snaps: &[RawSnap]) -> Result<Record> {
        let teams = vehicle_teams(&self.players);
        let mut out = Vec::new();
        for s in snaps.iter().filter(|s| s.stage == Some(0) && s.left.is_some()) {
            let score = |team| s.score.iter().rev().find(|(t, _)| *t == team).map(|(_, v)| *v);
            let sec = s.duration.context("没有对局时长")?.checked_sub(s.left.unwrap_or(0)).context("对局时长溢出")?;
            out.push(Snap(sec, score(0), score(1), s.zones.clone(), self.snap_hp(s), self.across_with_teams(&s.dealt, false, &teams)));
        }
        let last = snaps.last();
        Ok(Record {
            file: file.into(),
            players: self.roster(),
            win: last.and_then(|s| s.win),
            hold: last.map(|s| s.hold.clone()),
            kill: last.map(|s| s.kill.clone()),
            lose: last.and_then(|s| s.lose),
            n_deaths: self.deaths.len(),
            snaps: out,
        })
    }
}

struct SnapBase {
    stage: Option<i64>,
    left: Option<i64>,
    duration: Option<i64>,
    score: Vec<(i64, i64)>,
    win: Option<i64>,
    lose: Option<i64>,
    hold: Vec<(i64, i64)>,
    kill: BTreeMap<String, (i64, i64)>,
    zones: Vec<Zone>,
    ships: HashMap<i64, (bool, i64)>,
    rich_ships: HashMap<i64, RichShip>,
    picks: Option<[i64; 2]>,
}

impl SnapBase {
    fn into_raw(self, dec: &Decoder) -> RawSnap {
        RawSnap {
            stage: self.stage,
            left: self.left,
            duration: self.duration,
            score: self.score,
            win: self.win,
            lose: self.lose,
            hold: self.hold,
            kill: self.kill,
            zones: self.zones,
            ships: self.ships,
            rich_ships: self.rich_ships,
            dead: dec.deaths.len(),
            dealt: dec.dealt.clone(),
            fires: dec.fires.count.clone(),
            credit: dec.credit.clone(),
            lost: dec.lost.clone(),
            picks: self.picks,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::defs::{EntityDef, RosterKeys};

    fn empty_defs(entities: Vec<EntityDef>) -> Defs {
        Defs {
            version: "test".into(),
            types: Vec::new(),
            entities,
            hooks: HashMap::new(),
            players: RosterKeys {
                player: HashMap::new(),
                bot: HashMap::new(),
                observer: HashMap::new(),
            },
        }
    }

    #[test]
    fn credit_in_requires_both_teams_to_be_known_and_different() {
        let mut d = Decoder::new(empty_defs(Vec::new()));
        let player = |id, vehicle, team| Player { id, vehicle: Some(vehicle), team, ..Default::default() };
        let attacker = player(1, 100, Some(0));
        let no_team_attacker = player(2, 200, None);
        d.players = vec![
            attacker.clone(),
            no_team_attacker.clone(),
            player(3, 300, Some(1)),
            player(4, 400, Some(0)),
            player(5, 500, None),
        ];
        let credit = HashMap::from([
            ((300, 100), 1000.0),
            ((400, 100), 2000.0),
            ((500, 100), 3000.0),
            ((999, 100), 4000.0),
            ((300, 200), 5000.0),
            ((500, 200), 6000.0),
        ]);
        assert_eq!(d.credit_in(&credit, &attacker), 1000);
        assert_eq!(d.credit_in(&credit, &no_team_attacker), 0);

        d.credit = credit.clone();
        let sums = d.credit_sums();
        assert_eq!(sums.get(&(100, 0)).copied().unwrap_or(0), 1000);
        assert_eq!(sums.get(&(200, 0)).copied().unwrap_or(0), 0);
    }

    #[test]
    fn credit_in_keeps_first_players_team_when_vehicle_is_shared() {
        let mut d = Decoder::new(empty_defs(Vec::new()));
        let player = |id, vehicle, team| Player { id, vehicle: Some(vehicle), team, ..Default::default() };
        let attacker = player(1, 100, Some(0));
        d.players = vec![
            attacker.clone(),
            // First entry for vehicle 300 has team None; a later entry with team Some(1) must not override it.
            player(2, 300, None),
            player(3, 300, Some(1)),
            // First entry for vehicle 400 has team Some(1); a later entry with team Some(0) must not override it.
            player(4, 400, Some(1)),
            player(5, 400, Some(0)),
            // First entry for vehicle 500 has team Some(0); a later entry with team Some(1) must not override it.
            player(6, 500, Some(0)),
            player(7, 500, Some(1)),
        ];
        d.credit = HashMap::from([
            ((300, 100), 1000.0),
            ((400, 100), 2000.0),
            ((500, 100), 4000.0),
        ]);
        assert_eq!(d.credit_in(&d.credit, &attacker), 2000);
        assert_eq!(d.credit_sums().get(&(100, 0)).copied().unwrap_or(0), 2000);
    }

    #[test]
    fn research_visibility_is_separate_from_model_places_and_missing_hp() {
        let mut defs =
            empty_defs(vec![EntityDef { name: "Vehicle".into(), client: vec![("health".into(), 0)], internal: vec![], base: vec![], methods: vec![] }]);
        defs.types.push(Type::Float32);
        let mut d = Decoder::new(defs);
        assert_eq!(d.take_research(), None);
        d.enable_research();
        d.players.push(Player { id: 1, vehicle: Some(9), team: Some(0), ..Default::default() });
        let create = [9i32.to_le_bytes().as_slice(), &[1, 0], &[0; 32], &[1, 0, 0, 0, 0]].concat();
        d.packet(5, &create).unwrap();
        d.clock = 1.0;
        d.packet(7, &[9, 0, 0, 0, 0, 0, 0, 0, 4, 0, 0, 0, 0, 0, 0, 0]).unwrap();
        let mut pos = [0; 45];
        pos[0] = 9;
        for (t, x) in [(1.0, 30f32), (2.0, 40.), (2.5, 50.)] {
            d.clock = t;
            pos[8..12].copy_from_slice(&x.to_le_bytes());
            d.packet(10, &pos).unwrap();
        }
        d.clock = 3.0;
        d.packet(4, &9i32.to_le_bytes()).unwrap();
        assert!(d.packet(4, &[]).is_err());
        assert!(!d.places()[0].seen);
        let mut enter = [0; 12];
        enter[0] = 9;
        d.packet(3, &enter).unwrap();
        let capture = d.take_research().unwrap();
        assert_eq!(capture["quality"]["decode_errors"], 1);
        let state = &capture["ship_state"];
        assert_eq!(state["visibility"][0][4], 1);
        assert_eq!(state["visibility"][1][4], 0);
        assert_eq!(state["visibility"][2][4], 1);
        assert_eq!(state["positions"].as_array().unwrap().len(), 3);
        assert_eq!(state["positions"][1][1], 2000);
        assert_eq!(state["positions"][1][4], 400);
        assert_eq!(state["positions"][2][1], 2500);
        assert_eq!(state["positions"][2][4], 500);
        assert_eq!(capture["quality"]["position_flush"][0], serde_json::json!([state["positions"][2][2], 3000, null]));
        assert_eq!(capture["quality"]["channels"]["visibility"]["errors"], 1);
        assert_eq!(capture["quality"]["channels"]["damage"]["supported"], false);
        assert!(state["health"][0][4].is_null());
        assert_eq!(state["health"][1][4], 0.0);
        assert!(d.take_research().is_none());
    }

    #[test]
    fn research_attitude_reads_the_packet_not_the_direction_of_motion() {
        let mut defs = empty_defs(vec![EntityDef {
            name: "Vehicle".into(),
            client: vec![("speedSignDir".into(), 0), ("ruddersAngle".into(), 1)],
            internal: vec![],
            base: vec![],
            methods: vec![],
        }]);
        defs.types = vec![Type::Int8, Type::Float32];
        let mut d = Decoder::new(defs);
        d.enable_research();
        let mut entity = Entity::new(&d.defs, 0);
        entity.client[0] = Some(Value::Int(-1));
        entity.client[1] = Some(Value::Float(0.25));
        d.insert(9, entity);
        let mut data = [0; 45];
        data[0] = 9;
        data[32..36].copy_from_slice(&1.25f32.to_le_bytes());
        d.packet(10, &data).unwrap();
        d.clock = 2.;
        data[8..12].copy_from_slice(&(-10f32).to_le_bytes());
        data[20..24].copy_from_slice(&(-0.75f32).to_le_bytes());
        d.packet(44, &data[..32]).unwrap();
        d.clock = 4.;
        data[32..36].copy_from_slice(&f32::NAN.to_le_bytes());
        d.packet(10, &data).unwrap();
        let trace = d.take_research().unwrap();
        let a = trace["ship_state"]["attitude"].as_array().unwrap();
        assert_eq!(a.len(), 2);
        assert_eq!(a[0][4], 1.25f32.to_bits());
        assert_eq!(a[0][7], -1);
        assert_eq!(a[0][8], 0.25f32.to_bits());
        assert_eq!(a[1][4], (-0.75f32).to_bits());
        assert_eq!(trace["quality"]["channels"]["attitude"]["errors"], 1);
        assert_eq!(d.place[&9].0, -10.);
    }

    #[test]
    fn research_tracks_dynamic_max_health_and_observed_dot_only() {
        let mut defs = empty_defs(vec![EntityDef {
            name: "Vehicle".into(),
            client: vec![
                ("maxHealth".into(), 0),
                ("dotDamage".into(), 1),
                ("visibilityFlags".into(), 2),
                ("isOnForsage".into(), 2),
            ],
            internal: vec![],
            base: vec![],
            methods: vec![],
        }]);
        defs.types = vec![
            Type::Float32,
            Type::Dict {
                allow_none: false,
                fields: vec![("burnDamage".into(), 0), ("floodDamage".into(), 0)],
            },
            Type::UInt8,
        ];
        let mut d = Decoder::new(defs);
        d.enable_research();
        d.insert(11, Entity::new(&d.defs, 0));
        for (clock, key, value) in [
            (3., 0, 10_000f32.to_le_bytes().to_vec()),
            (4., 1, [0f32.to_le_bytes(), 200f32.to_le_bytes()].concat()),
            (5., 2, vec![3]),
            (6., 3, vec![1]),
            (7., 0, 10_500f32.to_le_bytes().to_vec()),
            (8., 0, 10_500f32.to_le_bytes().to_vec()),
        ] {
            d.clock = clock;
            let packet = [vec![11, 0, 0, 0, key, 0, 0, 0, value.len() as u8, 0, 0, 0], value].concat();
            d.packet(7, &packet).unwrap();
        }
        let t = d.take_research().unwrap();
        let s = &t["ship_state"];
        assert_eq!(s["max_health"].as_array().unwrap().len(), 2);
        assert_eq!(s["max_health"][1][1], 7000);
        assert_eq!(s["max_health"][1][4], 10500.);
        assert_eq!(s["dot"][0][4], 0.);
        assert_eq!(s["dot"][0][5], 200.);
        assert_eq!(s["visibility_raw"][0][4], 3);
        assert_eq!(s["conditions"][0][4], 1);
    }

    #[test]
    fn research_vision_begins_with_the_cell_avatar() {
        let fields=vec![("visibilityDistances".into(),0),("weatherParams".into(),1)];
        let mut defs=empty_defs(vec![EntityDef{name:"Avatar".into(),client:fields.clone(),internal:fields,base:vec![],methods:vec![]}]);
        defs.types=vec![
            Type::Dict{allow_none:false,fields:vec![("byShip".into(),2)]},
            Type::Dict{allow_none:false,fields:vec![("maxVisibilityDistance".into(),2)]},
            Type::Float32,
        ];
        let mut d=Decoder::new(defs);
        d.enable_research();
        d.packet(0,&[1,0,0,0,0,0,0,0,0,0]).unwrap();
        let mut packet=vec![0;36];
        packet[0]=1;
        packet.extend(8u32.to_le_bytes());
        packet.extend(20f32.to_le_bytes());
        packet.extend(45f32.to_le_bytes());
        d.clock=2.25;
        d.packet(1,&packet).unwrap();
        let t=d.take_research().unwrap();
        assert_eq!(t["ship_state"]["vision"][0][1],2250);
        assert_eq!(t["ship_state"]["vision"][0][3],20.0);
        assert_eq!(t["ship_state"]["weather_limits"][0][3],45.0);
        assert_eq!(t["ship_state"]["visibility"],serde_json::json!([]));
    }

    fn research_picks(count: usize, players: Vec<Player>) -> serde_json::Value {
        let mut defs = empty_defs(vec![EntityDef {
            name: "BattleLogic".into(), client: vec![("state".into(), 0)], internal: vec![], base: vec![], methods: vec![],
        }]);
        let dict = |names: &[&str]| Type::Dict {
            allow_none: false,
            fields: names.iter().map(|n| (n.to_string(), 0)).collect(),
        };
        defs.types = vec![
            dict(&["drop", "missions"]), dict(&["picked"]), dict(&["paramsId", "owners"]),
            dict(&["teamsScore", "teamWinScore"]), dict(&["teamId", "score"]),
        ];
        let mut d = Decoder::new(defs);
        d.enable_research();
        d.players = players;
        let mut logic = Entity::new(&d.defs, 0);
        let pick = Value::Dict(2, vec![Value::Int(4251862960), Value::List(0, vec![Value::Int(9)])]);
        let score = Value::Dict(4, vec![Value::Int(0), Value::Int(300)]);
        logic.client[0] = Some(Value::Dict(0, vec![
            Value::Dict(1, vec![Value::List(2, vec![pick; count])]),
            Value::Dict(3, vec![Value::List(4, vec![score]), Value::Int(1000)]),
        ]));
        d.insert(1, logic);
        let mut trace = d.research.take().unwrap();
        for p in &d.players {
            trace.roster(1., p, &[]);
        }
        d.clock = 2.;
        trace.packet(&d, 0x23, &1i32.to_le_bytes());
        d.research = Some(trace);
        d.take_research().unwrap()
    }

    #[test]
    fn audit_x19_cb1_pick_limit_keeps_mission_scores() {
        let t = research_picks(257, vec![]);
        assert_eq!(t["quality"]["channels"]["picks"]["truncated"], true);
        assert_eq!(t["quality"]["channels"]["pick_details"]["truncated"], true);
        assert_eq!(t["ship_state"]["score"][0][4], 300);
        assert_eq!(t["rules"]["initial_score"]["0"], 300);
        assert_eq!(t["rules"]["win_score"], 1000);
    }

    #[test]
    fn audit_x19_cb5_conflicting_vehicle_has_no_pick_team() {
        let player = |id, team| Player { id, team: Some(team), vehicle: Some(9), ..Default::default() };
        let valid = research_picks(1, vec![player(1, 0)]);
        assert_eq!(valid["ship_state"]["picks"][0][3], 1);
        let t = research_picks(1, vec![player(1, 0), player(2, 1)]);
        assert_eq!(t["roster"], serde_json::json!([]));
        assert_eq!(t["ship_state"]["picks"][0][3], 0);
        assert_eq!(t["ship_state"]["picks"][0][4], 0);
    }

    #[test]
    fn audit_x19_cb4_clock_rewind_resumes_regeneration() {
        let mut defs = empty_defs(vec![EntityDef {
            name: "Vehicle".into(), client: vec![("regenerationHealth".into(), 0)], internal: vec![], base: vec![], methods: vec![],
        }]);
        defs.types = vec![Type::UInt8];
        let mut d = Decoder::new(defs);
        d.enable_research();
        d.insert(11, Entity::new(&d.defs, 0));
        for (clock, hp) in [(100., 10), (5., 20), (6., 30), (7., 40)] {
            d.clock = clock;
            d.packet(7, &[11, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, hp]).unwrap();
        }
        let t = d.take_research().unwrap();
        let rows = t["ship_state"]["conditions"].as_array().unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[1][5], 20.);
        assert_eq!(rows[2][5], 40.);
    }

    #[test]
    fn research_arms_race_keeps_pick_and_buff_times_apart() {
        let class = |name: &str| EntityDef {
            name: name.into(),
            client: vec![("state".into(), 0)],
            internal: vec![],
            base: vec![],
            methods: vec![],
        };
        let mut defs = empty_defs(vec![class("BattleLogic"), class("Vehicle")]);
        let dict = |names: &[&str]| Type::Dict {
            allow_none: false,
            fields: names.iter().map(|n| (n.to_string(), 0)).collect(),
        };
        defs.types = vec![
            dict(&["drop"]),
            dict(&["picked"]),
            dict(&["paramsId", "owners"]),
            dict(&["buffs"]),
            dict(&["buffItems"]),
            dict(&["paramsId", "level", "duration"]),
        ];
        let mut d = Decoder::new(defs);
        d.enable_research();
        let mut logic = Entity::new(&d.defs, 0);
        let pick = Value::Dict(2, vec![Value::Int(4251862960), Value::List(0, vec![Value::Int(27)])]);
        let absent=Value::Dict(2,vec![Value::Int(9),Value::Other]);
        let repeated=Value::Dict(2,vec![Value::Int(10),Value::List(0,vec![Value::Int(27),Value::Int(27)])]);
        let empty=Value::Dict(2,vec![Value::Int(11),Value::List(0,vec![])]);
        logic.client[0] = Some(Value::Dict(0, vec![Value::Dict(1, vec![Value::List(0, vec![pick,absent,repeated,empty])])]));
        let mut ship = Entity::new(&d.defs, 1);
        let buff = Value::Dict(5, vec![Value::Int(4243179440), Value::Int(1), Value::Float(15.)]);
        ship.client[0] = Some(Value::Dict(3, vec![Value::Dict(4, vec![Value::List(0, vec![buff])])]));
        d.insert(1, logic);
        d.insert(27, ship);
        let mut trace = d.research.take().unwrap();
        for (clock, id) in [(22., 1i32), (23., 27), (24., 27)] {
            d.clock = clock;
            trace.packet(&d, 0x23, &id.to_le_bytes());
        }
        d.research = Some(trace);
        let t = d.take_research().unwrap();
        let s = &t["ship_state"];
        assert_eq!(s["pick_details"][0][1], 22000);
        assert_eq!(s["pick_details"][0][4], 4251862960u32);
        assert_eq!(s["pick_details"][0][5], serde_json::json!([27]));
        assert_eq!(s["pick_details"].as_array().unwrap().len(),2);
        assert_eq!(s["pick_details"][1][5],serde_json::json!([]));
        assert_eq!(t["quality"]["channels"]["pick_details"]["errors"],2);
        assert_eq!(t["quality"]["channels"]["picks"]["errors"],2);
        assert_eq!(s["buffs"][0][1], 23000);
        assert_eq!(s["buffs"][0][4][0][0], 4243179440u32);
        assert_eq!(s["buffs"][0][4][0][4], 15.);
        assert_eq!(s["buffs"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn research_marks_stream_gaps_but_not_the_closing_clock() {
        let mut d = Decoder::new(empty_defs(vec![]));
        d.enable_research();
        for (kind, time) in [(9, 1.), (9, 9.), (9, 2.), (u32::MAX, 0.)] {
            d.clock = time;
            d.packet(kind, &[]).unwrap();
        }
        let t = d.take_research().unwrap();
        assert_eq!(t["quality"]["segment_count"], 3);
        assert_eq!(t["ship_state"]["boundaries"][0], serde_json::json!([null, 9000, 1, 1, 1000, null]));
        assert_eq!(t["ship_state"]["boundaries"][1], serde_json::json!([null, 2000, 2, 2, 9000, null]));
        assert!(t["quality"]["reconnect_count"].is_null());
    }

    #[test]
    fn research_roster_omits_configs_and_preserves_solo_and_loaded() {
        let mut defs = empty_defs(vec![]);
        for (k, name) in ["id", "shipId", "preBattleIdOnStart", "shipComponents", "shipConfigDump", "isClientLoaded", "maxHealth"].iter().enumerate() {
            defs.players.player.insert(k.to_string(), name.to_string());
        }
        let mut d = Decoder::new(defs);
        d.enable_research();
        let data = b"\x80\x02]](K\0K\x05\x86K\x01K\x08\x86K\x02K\0\x86K\x03}U\x04hullU\x06B_Hulls\x86K\x04U\x06secret\x86K\x05\x89\x86K\x06K\x64\x86ea.";
        let empty = b"\x80\x02].";
        let mut packet = vec![0; 13];
        for b in [data.as_slice(), empty, empty] {
            packet.extend((b.len() as u32).to_le_bytes());
            packet.extend(b);
        }
        d.packet(crate::live::lesta::ROSTER, &packet).unwrap();
        let capture = d.take_research().unwrap();
        let seat = &capture["roster"][0];
        assert_eq!(seat["seat_id"], 8);
        assert_eq!(seat["prebattle_id_start"], 0);
        assert_eq!(seat["max_hp"], 100);
        assert_eq!(seat["ship_components"]["hull"], "B_Hull");
        assert_eq!(capture["ship_state"]["loading"][0][5], 0);
        assert!(!capture.to_string().contains("secret"));
    }

    #[test]
    fn research_excludes_duplicate_entities_and_keeps_legacy_roster_unchanged() {
        let mut defs = empty_defs(vec![]);
        defs.players.player = [("0".into(), "id".into()), ("1".into(), "shipId".into()), ("2".into(), "accountDBID".into())].into();
        let mut d = Decoder::new(defs);
        d.enable_research();
        let mut packet = vec![0; 13];
        let mut data = b"\x80\x02]".to_vec();
        for (id, vehicle, account) in [(1, 9, 5), (2, 9, 6), (3, 0, 7), (4, 12, 8), (5, 13, 8)] {
            data.extend([b']', b'(', b'K', 0, b'K', id, 0x86, b'K', 1, b'K', vehicle, 0x86, b'K', 2, b'K', account, 0x86, b'e', b'a']);
        }
        data.push(b'.');
        for b in [data.as_slice(), b"\x80\x02].", b"\x80\x02]."] {
            packet.extend((b.len() as u32).to_le_bytes());
            packet.extend(b);
        }
        d.packet(crate::live::lesta::ROSTER, &packet).unwrap();
        let capture = d.take_research().unwrap();
        let seats = capture["roster"].as_array().unwrap();
        assert_eq!(seats.len(), 2);
        assert_eq!(seats[0]["seat_id"], 12);
        assert!(seats.iter().all(|s| s["account_id"].is_null()));
        assert_eq!(d.players().len(), 5);
        d.enable_research();
        d.packet(crate::live::lesta::ROSTER, &packet).unwrap();
        d.players[3].account=Some(99);
        d.players.resize(64,Player::default());
        d.players.push(Player{account:Some(99),..Default::default()});
        let over=d.take_research().unwrap();
        assert_eq!(over["quality"]["truncated"],true);
        assert!(over["roster"][0]["account_id"].is_null());
    }

    #[test]
    fn research_lesta_components_damage_and_consumable_have_their_own_layout() {
        use super::super::defs::Method;
        let mut defs = empty_defs(vec![EntityDef {
            name: "Vehicle".into(),
            client: vec![],
            internal: vec![],
            base: vec![],
            methods: vec![
                Method {
                    name: "consumableUsed".into(),
                    header: 1,
                    args: vec![(None, 4), (None, 0)],
                },
                Method {
                    name: "receiveDamagesOnShip".into(),
                    header: 1,
                    args: vec![(None, 3)],
                },
                Method {
                    name: "onConsumableUsed".into(),
                    header: 1,
                    args: vec![(None, 5), (None, 0)],
                },
                Method {
                    name: "onConsumableInterrupted".into(),
                    header: 1,
                    args: vec![(None, 4)],
                },
            ],
        }]);
        defs.version = "26_12_0".into();
        defs.types = vec![
            Type::Float32,
            Type::Int32,
            Type::Dict {
                allow_none: false,
                fields: vec![("vehicleID".into(), 1), ("instantDamage".into(), 0), ("periodicDamage".into(), 0)],
            },
            Type::Array { of: 2, size: None },
            Type::Int8,
            Type::Blob,
        ];
        let mut d = Decoder::new(defs);
        d.enable_research();
        d.insert(1, Entity::new(&d.defs, 0));
        d.players.push(Player {
            id: 9,
            vehicle: Some(1),
            ..Default::default()
        });
        let ship = Obj::Dict(vec![
            (Obj::Bytes(b"hull".to_vec()), Obj::Bytes(b"A_Hull".to_vec())),
            (Obj::Bytes(b"unknown".to_vec()), Obj::Bytes(b"secret".to_vec())),
        ]);
        d.research.as_mut().unwrap().roster(1., &d.players[0], &[("k37", &ship)]);
        d.method(1, 0, &[9, 0, 0, 224, 65]).unwrap();
        d.method(1, 1, &[&[1][..], &2i32.to_le_bytes(), &3.5f32.to_le_bytes(), &2f32.to_le_bytes()].concat())
            .unwrap();
        d.method(1, 3, &[9]).unwrap();
        let c = d.take_research().unwrap();
        assert_eq!(c["roster"][0]["ship_components"]["hull"], "A_Hull");
        assert!(!c.to_string().contains("secret"));
        assert_eq!(c["combat_events"]["consumables"][0][5], 9);
        assert_eq!(c["combat_events"]["consumable_status"][0][4], 9);
        assert_eq!(c["combat_events"]["damage"][0][5], 5.5);
        assert_eq!(c["combat_events"]["damage_parts"][0], serde_json::json!([null, 0, 3, 2, 3.5, 2.0]));
        Arc::get_mut(&mut d.defs).unwrap().version = "15_11_0".into();
        d.enable_research();
        d.method(1, 2, &[2, 1, 8, 0, 0, 224, 65]).unwrap();
        d.method(1, 2, &[2, 2, 9, 0, 0, 224, 65]).unwrap();
        d.method(1, 2, &[2, 1, 8, 0]).unwrap();
        let c = d.take_research().unwrap();
        assert_eq!(c["combat_events"]["consumables"][0][5], 8);
        assert!(c["combat_events"]["consumables"][1][5].is_null());
        assert_eq!(c["quality"]["channels"]["consumables"]["errors"], 2);
    }

    #[test]
    fn research_plane_events_link_only_to_a_known_ship() {
        use super::super::defs::Method;
        let mut defs = empty_defs(vec![EntityDef {
            name: "Avatar".into(),
            client: vec![],
            internal: vec![],
            base: vec![],
            methods: vec![Method {
                name: "receivePlaneRocketPacks".into(),
                header: 1,
                args: vec![(None, 5)],
            }],
        }]);
        defs.types = vec![
            Type::UInt32,
            Type::Int64,
            Type::UInt8,
            Type::Array { of: 2, size: None },
            Type::Dict {
                allow_none: false,
                fields: vec![("bombParamsId".into(), 0), ("squadronId".into(), 1), ("projectiles".into(), 3)],
            },
            Type::Array { of: 4, size: None },
        ];
        let mut d = Decoder::new(defs);
        d.enable_research();
        d.insert(1, Entity::new(&d.defs, 0));
        d.players.push(Player {
            id: 2,
            vehicle: Some(9),
            ..Default::default()
        });
        for id in [9, 10] {
            let plane = 0x200000000i64 + id;
            let data = [&[1][..], &50u32.to_le_bytes(), &plane.to_le_bytes(), &[3, 1, 2, 3]].concat();
            d.method(1, 0, &data).unwrap();
        }
        let capture = d.take_research().unwrap();
        assert_eq!(capture["combat_events"]["aircraft"][0], serde_json::json!([null, 0, 1, 0x200000009i64, 9, 50, 3, 2]));
        assert!(capture["combat_events"]["aircraft"][1][4].is_null());
        assert!(d.deeds.shots.is_empty());
    }

    #[test]
    fn research_keeps_observed_damage_separate_from_raw_death_and_credit() {
        use super::super::defs::Method;
        let mut defs = empty_defs(vec![
            EntityDef {
                name: "Vehicle".into(),
                client: vec![("health".into(), 0)],
                internal: vec![],
                base: vec![],
                methods: vec![Method { name: "receiveDamagesOnShip".into(), header: 1, args: vec![(None, 3)] }],
            },
            EntityDef {
                name: "Avatar".into(),
                client: vec![],
                internal: vec![],
                base: vec![],
                methods: vec![Method { name: "receiveVehicleDeath".into(), header: 1, args: vec![(None, 1); 3] }],
            },
        ]);
        defs.types = vec![
            Type::Float32,
            Type::Int32,
            Type::Dict { allow_none: false, fields: vec![("damage".into(), 0), ("vehicleID".into(), 1)] },
            Type::Array { of: 2, size: None },
        ];
        defs.hooks.insert("receiveVehicleDeath".into(), vec![0, 1]);
        let mut d = Decoder::new(defs);
        d.enable_research();
        d.insert(2, Entity::new(&d.defs, 1));
        let mut vessel = Entity::new(&d.defs, 0);
        vessel.client[0] = Some(Value::Float(108.0));
        d.insert(3, vessel);
        let damage = [&[1][..], &12.5f32.to_le_bytes(), &4i32.to_le_bytes()].concat();
        d.method(3, 0, &damage).unwrap();
        let death = [3, 0, 0, 0, 4, 0, 0, 0, 9, 0, 0, 0];
        d.method(2, 0, &death).unwrap();
        d.method(2, 0, &death).unwrap();
        let capture = d.take_research().unwrap();
        assert_eq!(capture["combat_events"]["damage"][0], serde_json::json!([null, 0, 1, 4, 3, 12.5]));
        assert_eq!(capture["combat_events"]["deaths"][0], serde_json::json!([null, 0, 2, 4, 3, 9, 108.0]));
        assert!(capture["combat_events"]["deaths"][1][6].is_null());
    }

    #[test]
    fn research_clock_uses_running_stage_and_does_not_extend_to_closing_packet() {
        let mut defs = empty_defs(vec![EntityDef {
            name: "BattleLogic".into(),
            client: vec![("battleStage".into(), 0), ("duration".into(), 0), ("timeLeft".into(), 0)],
            internal: vec![],
            base: vec![],
            methods: vec![],
        }]);
        defs.types.push(Type::Int32);
        let mut d = Decoder::new(defs);
        d.enable_research();
        d.insert(1, Entity::new(&d.defs, 0));
        d.clock = 12.5;
        for (index, n) in [(1i32, 1200i32), (2, 1196), (0, 0), (2, 1195), (0, 2)] {
            let data = [1i32.to_le_bytes(), index.to_le_bytes(), 4i32.to_le_bytes(), n.to_le_bytes()].concat();
            d.packet(7, &data).unwrap();
        }
        d.clock = 0.0;
        d.packet(0xff, &[]).unwrap();
        let capture = d.take_research().unwrap();
        assert_eq!(capture["rules"]["duration_limit"], 1200);
        assert_eq!(capture["rules"]["clock_start_ms"], 12500);
        assert_eq!(capture["quality"]["last_valid_sec"], 5);
        assert!(capture["ship_state"]["clock"].as_array().unwrap().last().unwrap()[0].is_null());
    }

    #[test]
    fn research_ended_rejects_an_overflowing_duration() {
        let mut defs=empty_defs(vec![EntityDef {
            name:"BattleLogic".into(),
            client:vec![("duration".into(),0),("timeLeft".into(),0),("battleResult".into(),0)],
            internal:Vec::new(),base:Vec::new(),methods:Vec::new(),
        }]);
        defs.types=vec![crate::live::defs::Type::Dict{allow_none:false,fields:vec![("winnerTeamId".into(),0)]}];
        let mut d=Decoder::new(defs);
        let mut e=Entity::new(&d.defs,0);
        e.client[0]=Some(Value::Int(i64::MIN));
        e.client[1]=Some(Value::Int(1));
        e.client[2]=Some(Value::Dict(0,vec![Value::Int(0)]));
        d.insert(1,e);
        assert_eq!(d.ended(),Some((0,None)));
    }

    #[test]
    fn running_second_reads_battle_logic_only_at_stage_zero() {
        let defs = empty_defs(vec![EntityDef {
            name: "BattleLogic".into(),
            client: vec![("battleStage".into(), 0), ("duration".into(), 0), ("timeLeft".into(), 0)],
            internal: Vec::new(),
            base: Vec::new(),
            methods: Vec::new(),
        }]);
        let mut d = Decoder::new(defs);
        assert_eq!(d.running_second(), None);

        let set_logic = |d: &mut Decoder, stage: Option<i64>, duration: Option<i64>, left: Option<i64>| {
            let mut ent = Entity::new(&d.defs, 0);
            ent.client[0] = stage.map(Value::Int);
            ent.client[1] = duration.map(Value::Int);
            ent.client[2] = left.map(Value::Int);
            d.entities.clear();
            d.order.clear();
            d.insert(1, ent);
        };

        for stage in [1, 2, 3] {
            set_logic(&mut d, Some(stage), Some(1200), Some(900));
            assert_eq!(d.running_second(), None);
        }
        set_logic(&mut d, Some(0), Some(1200), Some(900));
        assert_eq!(d.running_second(), Some(300));

        set_logic(&mut d, Some(0), Some(i64::MIN), Some(1));
        assert_eq!(d.running_second(), None);
    }

    #[test]
    fn streamer_uses_latest_full_roster_packet_order() {
        // Mirrors a real CN replay (2026-12-20): an early partial packet pushes Stgg44 & Youchu first, then the full
        // onArenaStateReceived arrives ordered [Montana, Cxft, SideiMo(me), Stgg44, Youchu]. StreamerMode numbers by
        // the full packet's own order (Montana=Player_000, Stgg44=Player_003), not first-seen order.
        let mut d = Decoder::new(empty_defs(Vec::new()));
        let keys = HashMap::from([("0".into(), "id".into()), ("1".into(), "accountDBID".into()), ("2".into(), "avatarId".into())]);
        let pack = |rows: &[(i64, i64, i64)]| -> Vec<u8> {
            // Protocol 0 list of [(0, id), (1, acct), (2, ava)] tuples
            let mut b = b"(\x00".to_vec();
            b.clear();
            b.push(b'(');
            for &(id, acct, ava) in rows {
                b.extend_from_slice(format!("((I0\nI{id}\nt(I1\nI{acct}\nt(I2\nI{ava}\ntl").as_bytes());
            }
            b.extend_from_slice(b"l.");
            b
        };
        let mut feed = |rows: &[(i64, i64, i64)]| {
            let batch = Decoder::read_roster(&mut d.players, &pack(rows), &keys, 0, None, 0.0).unwrap();
            if !batch.is_empty() && batch.len() >= d.roster_order.len() {
                d.roster_order = batch;
            }
        };
        feed(&[(538052536, 7047929479, 1464476), (538052540, 7048368394, 1464480)]);
        feed(&[
            (1508001, 7049930027, 1464464),
            (538185443, 7064637662, 1464466),
            (538100867, 7064037631, 1464472),
            (538052536, 7047929479, 1464476),
            (538052540, 7048368394, 1464480),
        ]);
        // A later 1-player patch packet must not clobber the full 5-player order
        feed(&[(538052536, 7047929479, 1464476)]);
        d.me = Some(1464472);
        let got: HashMap<i64, String> = d.streamer().into_iter().collect();
        assert_eq!(got.get(&7049930027).map(String::as_str), Some("Player_000"));
        assert_eq!(got.get(&7064637662).map(String::as_str), Some("Player_001"));
        assert!(!got.contains_key(&7064037631), "self keeps own name and occupies 002");
        assert_eq!(got.get(&7047929479).map(String::as_str), Some("Player_003"));
        assert_eq!(got.get(&7048368394).map(String::as_str), Some("Player_004"));
    }

    #[test]
    fn alert_samples_matches_samples_and_rejects_duration_overflow() {
        let mut d = Decoder::new(empty_defs(Vec::new()));
        d.players = vec![
            Player { id: 1, account: Some(10), vehicle: Some(100), team: Some(0), ..Default::default() },
            Player { id: 2, account: Some(20), vehicle: Some(200), team: Some(1), ..Default::default() },
        ];
        d.deaths = vec![(Some(200), Some(50))];
        d.killers = vec![Some(100)];
        let make_snap = |left, dealt, lost, dead| RawSnap {
            stage: Some(0),
            left: Some(left),
            duration: Some(1200),
            score: vec![(0, 300), (1, 200)],
            win: Some(1000),
            lose: Some(0),
            hold: Vec::new(),
            kill: BTreeMap::new(),
            zones: Vec::new(),
            ships: HashMap::from([(100, (true, 40_000)), (200, (true, 20_000))]),
            rich_ships: HashMap::new(),
            dead,
            dealt: HashMap::from([((200, 100), dealt)]),
            fires: HashMap::from([(100, dead as i64)]),
            credit: HashMap::new(),
            lost: HashMap::from([(200, lost)]),
            picks: None,
        };
        let snaps = vec![
            make_snap(1190, 0.0, 0.0, 0),
            make_snap(1000, 10_000.0, 12_000.0, 0),
            make_snap(900, 20_000.0, 25_000.0, 1),
        ];
        let full = d.samples(&snaps).unwrap();
        let (now, old) = d.alert_samples(&snaps, 180.0).unwrap().unwrap();
        assert_eq!(now, full[2]);
        assert_eq!(old.unwrap(), full[0]);
        assert_eq!(d.alert_samples(&snaps, 0.0).unwrap().unwrap().1.unwrap(), full[2]);

        let mut bad = make_snap(1, 0.0, 0.0, 0);
        bad.duration = Some(i64::MIN);
        assert!(d.alert_samples(&[bad.clone()], 180.0).is_err());
        assert!(d.samples(&[bad]).is_err());
    }

    #[test]
    fn non_cw_decoder_skips_ballistic_deeds_unless_enabled() {
        use super::super::defs::Method;
        let defs = |name: &str| EntityDef {
            name: name.into(),
            client: Vec::new(),
            internal: Vec::new(),
            base: Vec::new(),
            methods: vec![Method { name: "shootATBAGuns".into(), header: 1, args: Vec::new() }],
        };
        let mut d = Decoder::new(empty_defs(vec![defs("Vehicle")]));
        d.insert(1, Entity::new(&d.defs, 0));
        d.method(1, 0, &[]).unwrap();
        assert!(d.deeds.secondary.is_empty());
        d.track_deeds = true;
        d.method(1, 0, &[]).unwrap();
        assert_eq!(d.deeds.secondary.get(&1).map(Vec::len), Some(1));
    }
}
