//! Plays the packet stream of a battle and keeps what the live model reads: the roster, deaths, every
//! ship's health, the scores and the capture points. A port of the parts of replays_unpack that
//! whatever the reference had already changed.
use super::alerts::{Fires, Sample};
use super::defs::{Defs, Type};
use super::pickle::{self, Obj};
use super::value::{bits_required, decode, Bits, Cur, Value};
use anyhow::{bail, Context, Result};
use std::collections::{BTreeMap, HashMap};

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
}

pub struct Decoder {
    /// 主播模式: how the streamer mod in the user's game renames the players (`streamer`); its defaults until set.
    pub streamer_rule: crate::streamer::Rule,
    defs: Defs,
    entities: HashMap<i64, Entity>,
    /// Entity ids in creation order (the reference's dict order).
    order: Vec<i64>,
    players: Vec<Player>,
    /// (killed vehicle, battle second), in order.
    deaths: Vec<(Option<i64>, Option<i64>)>,
    /// Who sank each of `deaths`.
    killers: Vec<Option<i64>>,
    /// See `RawSnap::dealt`.
    dealt: HashMap<(i64, i64), f64>,
    fires: Fires,
    /// (entity definition, property) of a ship's burning flags, where the client version has them.
    burning: Option<(usize, usize)>,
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

impl Decoder {
    pub fn new(defs: Defs) -> Self {
        let burning = defs.entities.iter().enumerate().find(|(_, e)| e.name == "Vehicle").and_then(|(def, e)| Some((def, e.client.iter().position(|(n, _)| n == "burningFlags")?)));
        Self {
            streamer_rule: Default::default(),
            defs,
            entities: HashMap::new(),
            order: Vec::new(),
            players: Vec::new(),
            deaths: Vec::new(),
            killers: Vec::new(),
            dealt: HashMap::new(),
            fires: Fires::default(),
            burning,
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
        let logic = self.entities.values().find(|e| self.defs.entities[e.def].name == "BattleLogic")?;
        Some(logic.get(&self.defs, "duration")?.int()? - logic.get(&self.defs, "timeLeft")?.int()?)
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
        let players = self.players.iter().filter(|p| p.list == 0).enumerate().filter(|(_, p)| !kept(p));
        players.filter_map(|(i, p)| Some((p.account?, format!("{}{i:03}", r.prefix)))).collect()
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
        let enemy = |v: &i64| self.players.iter().any(|q| q.vehicle == Some(*v) && q.team != p.team);
        credit.iter().filter(|((victim, by), _)| Some(*by) == p.vehicle && enemy(victim)).map(|(_, h)| h).sum::<f64>().round() as i64
    }

    /// Of the health the enemies of `team` are known to have lost, the share that has an attacker's name on it
    /// (damage records and sinkings); None while they have lost nothing. The rest was dealt to ships out of view.
    pub fn named(&self, team: i64) -> Option<f64> {
        self.named_in(&self.dealt, &self.credit, &self.lost, team)
    }

    /// `named` as it stood when the three were copied (`RawSnap`).
    fn named_in(&self, dealt: &Pairs, credit: &Pairs, lost: &HashMap<i64, f64>, team: i64) -> Option<f64> {
        let side = |v: &i64| self.seat(*v).and_then(|q| q.team);
        let ours = |v: &i64| side(v) == Some(team);
        let theirs = |v: &i64| side(v).is_some_and(|t| t != team);
        let lost: f64 = lost.iter().filter(|(v, _)| theirs(v)).map(|(_, h)| h).sum();
        let named: f64 = dealt.iter().chain(credit).filter(|((victim, by), _)| theirs(victim) && ours(by)).map(|(_, d)| d).sum();
        (lost > 0.0).then(|| (named / lost).min(1.0))
    }

    /// Per roster entry, the damage in `dealt` between ships of different teams that he took (`by_victim`) or dealt.
    fn across(&self, dealt: &Pairs, by_victim: bool) -> Vec<i64> {
        let team = |vehicle: i64| self.seat(vehicle).map(|p| p.team);
        let mut sum: HashMap<i64, f64> = HashMap::new();
        for ((victim, by), damage) in dealt {
            if let (Some(a), Some(b)) = (team(*victim), team(*by)) {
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
        if self.defs.entities[e.def].name != "Vehicle" {
            return None;
        }
        e.get(&self.defs, "health").and_then(Value::float)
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
                let flags = self.burning.filter(|b| b.0 == ty - 1).and_then(|b| ent.client[b.1].as_ref()?.int());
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
                let before = self.health(id);
                let ent = self.entities.get_mut(&id).context("实体不存在")?;
                ent.set(&self.defs, index, &mut value)?;
                let flags = ent.client[index].as_ref().filter(|_| self.burning == Some((ent.def, index))).and_then(Value::int);
                self.dropped(id, before);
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
                    Self::read_roster(&mut self.players, c.take(n)?, keys, list)?;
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
        let avatar = self.defs.entities.iter().position(|e| e.name == "Avatar").context("定义里没有 Avatar")?;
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
            let wanted = match def.name.as_str() {
                "Avatar" => SHOT_HOOKS.contains(&m.name.as_str()),
                "Vehicle" => GUN_HOOKS.contains(&m.name.as_str()),
                _ => false,
            };
            if let Some(args) = wanted.then(|| m.args.iter().map(|(_, ty)| decode(&self.defs.types, *ty, &mut c, m.header)).collect::<Result<Vec<_>>>().ok()).flatten() {
                self.deed(id, index, &args);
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
            for hit in args[0].list().unwrap_or_default() {
                if let (Some(by), Some(damage)) = (hit.field(types, "vehicleID").and_then(Value::int), damage(hit)) {
                    *self.dealt.entry((id, by)).or_default() += damage;
                    self.deeds.damage.push((self.clock, id, by, damage));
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
                self.own_dealt.insert((*weapon, *kind), damage);
            }
            return Ok(());
        }
        let Some(at) = self.defs.hooks.get(&m.name) else { return Ok(()) };
        if m.name == "receiveVehicleDeath" {
            let (killed, by) = (args[at[0]].int(), at.get(1).and_then(|i| args[*i].int()));
            if let Some((k, left)) = killed.and_then(|k| Some((k, self.health(k)?))) {
                if left > 0.0 && !self.deaths.iter().any(|d| d.0 == killed) {
                    *self.lost.entry(k).or_default() += left;
                    if let Some(by) = by {
                        *self.credit.entry((k, by)).or_default() += left;
                    }
                }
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
            let blob = match &args[*i] {
                Value::Bytes(b) => b,
                // a STRING that is valid UTF-8 reaches the reference's pickle.loads as text, which it rejects
                Value::Str(b) if std::str::from_utf8(b).is_err() => b,
                _ => bail!("名单参数不是字节串"),
            };
            Self::read_roster(&mut self.players, blob, keys, list)?;
        }
        Ok(())
    }

    /// One call of `SHOT_HOOKS` (on the Avatar) or `GUN_HOOKS` (on the ship `id`), into `deeds`.
    fn deed(&mut self, id: i64, method: usize, args: &[Value]) {
        let (types, t) = (&self.defs.types, self.clock);
        let int = |v: &Value, name: &str| v.field(types, name).and_then(Value::int);
        let list = |v: &'_ Value, name: &str| v.field(types, name).and_then(Value::list).map(<[Value]>::to_vec);
        let packs = || args.first().and_then(Value::list).unwrap_or_default();
        match self.defs.entities[self.entities[&id].def].methods[method].name.as_str() {
            // its first argument tells the weapon: 0 = the main guns
            "shootOnClient" if args.first().is_none_or(|a| a.int() == Some(0)) => self.deeds.main.entry(id).or_default().push(t),
            "shootATBAGuns" => self.deeds.secondary.entry(id).or_default().push(t),
            "receiveArtilleryShots" => {
                for k in packs() {
                    let (Some(owner), Some(ammo), Some(shots)) = (int(k, "ownerID"), int(k, "paramsID"), list(k, "shots")) else { continue };
                    self.deeds.salvos.push((t, owner, ammo, shots.len()));
                    self.deeds.shots.extend(shots.iter().filter_map(|x| Some(((owner, int(x, "shotID")?), Some(ammo)))));
                }
            }
            "receiveTorpedoes" => {
                for k in packs() {
                    let (Some(owner), Some(shots)) = (int(k, "ownerID"), list(k, "torpedoes")) else { continue };
                    self.deeds.torpedoes.push((t, owner, shots.len()));
                    self.deeds.shots.extend(shots.iter().filter_map(|x| Some(((owner, int(x, "shotID")?), None))));
                }
            }
            "receiveShotKills" => {
                for k in packs() {
                    let (Some(owner), Some(hit), Some(ends)) = (int(k, "ownerID"), int(k, "hitType"), list(k, "kills")) else { continue };
                    for x in &ends {
                        match int(x, "shotID").and_then(|shot| self.deeds.shots.get(&(owner, shot))) {
                            Some(None) if hit == TORPEDO_HIT => {
                                let Some(Value::Vec3(x, _, z)) = x.field(types, "pos") else { continue };
                                let ship = |id: &&i64| self.defs.entities[self.entities[*id].def].name == "Vehicle";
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

    fn read_roster(players: &mut Vec<Player>, blob: &[u8], keys: &HashMap<String, String>, from: usize) -> Result<()> {
        let Obj::Seq(list) = pickle::blob(blob)? else { bail!("名单不是列表") };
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
            let at = players.iter().position(|p| p.id == *id).unwrap_or_else(|| {
                players.push(Player { id: *id, list: from, ..Default::default() });
                players.len() - 1
            });
            let p = &mut players[at];
            let int = |v: &Obj| if let Obj::Int(v) = v { Some(*v) } else { None };
            for (name, v) in fields {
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
        }
        Ok(())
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
                    new.push(decode(types, *of, &mut c, 1)?);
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

    pub fn snapshot(&self) -> Option<RawSnap> {
        let (defs, types) = (&self.defs, &self.defs.types);
        let named = |name: &'static str| self.order.iter().map(|id| (*id, &self.entities[id])).filter(move |(_, e)| defs.entities[e.def].name == name);
        let (_, logic) = named("BattleLogic").next()?;
        let int = |e: &Entity, name: &str| e.get(defs, name).and_then(Value::int);
        let state = logic.get(defs, "state").filter(|s| matches!(s, Value::Dict(..)))?;
        let list = |v: &'_ Value, name: &str| -> Option<Vec<Value>> { v.field(types, name).map_or(Some(Vec::new()), |l| l.list().map(<[Value]>::to_vec)) };
        let mut zones = Vec::new();
        for id in list(state, "controlPoints")? {
            let Some(z) = id.int().and_then(|id| self.entities.get(&id)) else { continue };
            let capture = z.get(defs, "componentsState").and_then(|c| c.field(types, "captureLogic"));
            let part = |name: &str| capture.and_then(|c| c.field(types, name));
            zones.push(Zone(int(z, "teamId"), part("invaderTeam").and_then(Value::int), part("progress").and_then(Value::float)));
        }
        let num = |e: &Entity, name: &str| match e.get(defs, name) {
            Some(Value::Float(v)) => Some(*v),
            Some(Value::Int(v)) => Some(*v as f64),
            _ => None,
        };
        let or_def = |v: Option<f64>, d: f64| match v {
            Some(x) if x != 0.0 => x,
            _ => d,
        };
        let ships = named("Vehicle")
            .map(|(id, e)| (id, (int(e, "isAlive").is_some_and(|v| v != 0), e.get(defs, "health").and_then(Value::float).unwrap_or(0.0).round_ties_even() as i64)))
            .collect();
        let rich_ships = named("Vehicle")
            .map(|(id, e)| {
                (
                    id,
                    RichShip {
                        alive: int(e, "isAlive").is_some_and(|v| v != 0),
                        health: num(e, "health").unwrap_or(0.0),
                        regen_limit: or_def(num(e, "regenCrewHpLimit"), 0.0),
                        regen_used: or_def(num(e, "regeneratedHealth"), 0.0),
                        burning: int(e, "burningFlags").unwrap_or(0),
                        speed: or_def(num(e, "serverSpeedRaw"), 0.0),
                        max_speed: or_def(num(e, "maxServerSpeedRaw"), 1.0),
                        pos: self.epos.get(&id).copied(),
                    },
                )
            })
            .collect();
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
        Some(RawSnap {
            stage: int(logic, "battleStage"),
            left: int(logic, "timeLeft"),
            duration: int(logic, "duration"),
            score: rows("teamsScore")?.iter().map(|x| pair(x, "teamId", "score")).collect::<Option<_>>()?,
            win: missions.and_then(|m| m.field(types, "teamWinScore")).and_then(Value::int),
            lose: missions.and_then(|m| m.field(types, "teamLoseScore")).and_then(Value::int),
            hold: rows("hold")?.iter().map(|h| pair(h, "reward", "period")).collect::<Option<_>>()?,
            kill,
            zones,
            ships,
            rich_ships,
            dead: self.deaths.len(),
            dealt: self.dealt.clone(),
            fires: self.fires.count.clone(),
            credit: self.credit.clone(),
            lost: self.lost.clone(),
            picks,
        })
    }

    pub fn samples(&self, snaps: &[RawSnap]) -> Result<Vec<Sample>> {
        let team = |vehicle: Option<i64>| vehicle.and_then(|v| self.seat(v)).map(|p| p.team);
        let running = snaps.iter().filter(|s| s.stage == Some(0) && s.left.is_some());
        let per_player = |f: &dyn Fn(&Player) -> i64| self.players.iter().map(f).collect::<Vec<_>>();
        let sample = |(Snap(sec, _, _, _, hp, dealt), s): (Snap, &RawSnap)| {
            let sunk_by = |p: &Player| self.deaths[..s.dead].iter().zip(&self.killers).filter(|(d, k)| k.is_some() && **k == p.vehicle && team(d.0).is_some_and(|t| t != p.team)).count() as i64;
            let fires = per_player(&|p| p.vehicle.and_then(|v| s.fires.get(&v)).copied().unwrap_or(0));
            let named = [0, 1].map(|team| self.named_in(&s.dealt, &s.credit, &s.lost, team));
            Sample(sec, dealt, self.across(&s.dealt, true), hp, fires, per_player(&sunk_by), per_player(&|p| self.credit_in(&s.credit, p)), named)
        };
        Ok(self.record("", snaps)?.snaps.into_iter().zip(running).map(sample).collect())
    }

    pub fn record(&self, file: &str, snaps: &[RawSnap]) -> Result<Record> {
        let mut out = Vec::new();
        for s in snaps.iter().filter(|s| s.stage == Some(0) && s.left.is_some()) {
            let dead = &self.deaths[..s.dead];
            let hp = self.players.iter().map(|p| match p.vehicle.and_then(|v| s.ships.get(&v)) {
                _ if dead.iter().any(|d| d.0 == p.vehicle) => 0,
                Some((alive, hp)) => if *alive { *hp } else { 0 },
                None => -1,
            });
            let score = |team| s.score.iter().rev().find(|(t, _)| *t == team).map(|(_, v)| *v);
            out.push(Snap(s.duration.context("没有对局时长")? - s.left.unwrap_or(0), score(0), score(1), s.zones.clone(), hp.collect(), self.across(&s.dealt, false)));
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
