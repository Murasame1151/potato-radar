use super::alerts::{Alert, Who};
use super::decoder::{Decoder, RawSnap, Snap, Zone};
use super::divisions::{self, Division, PlayerPull};
use super::due;
use crate::win::{Players, Token};
use anyhow::{bail, Result};
use radar_model_sys::{call, event, feed_op, op, Event, Feed, FrameIn, FrameOut, FramePlayer, Info, M5In, Personal, PlanView, Record, RichSnap, Thresholds};
use serde::Serialize;
use std::collections::HashMap;

pub use radar_model_sys::{Own, Risk, ShipWeight, ZoneWeight};

/// One player of the running battle, whether or not his stats are known.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PlayerNow {
    pub account: Option<i64>,
    /// Damage dealt to the enemy. The client does not see every hit, so it is at least this much unless `exact`.
    pub damage: i64,
    /// The user's own, which the server reports in full, and everyone's once the battle is settled (`history::Settler`).
    pub exact: bool,
    /// Battle second he was sunk.
    pub sunk: Option<i64>,
    /// `Blame::judge`.
    pub blame: Option<[f64; 2]>,
    /// Damage on top of `damage` for the ships he sank: the blow that sinks a ship comes without a damage record
    /// (`Decoder::credit`). 0 for the user, whose number is exact.
    pub credit: i64,
    /// What he should have dealt by now, as far as the client can see it; `damage + credit` over it, padded
    /// (`due::live`); 0 red .. 7 rainbow (`due::band`). None for a ship the expected values do not know.
    pub due: Option<i64>,
    pub ratio: Option<f64>,
    pub band: Option<u8>,
}

/// One line of the watch output.
#[derive(Debug, Clone, Serialize)]
pub struct Estimate {
    /// battleStage: 2 = loading, 1 = countdown, 0 = running, 3 = over; None before the battle logic exists.
    pub stage: Option<i64>,
    /// Seconds since the battle started; None unless it is running.
    pub sec: Option<i64>,
    /// The user's win probability: the pre-battle number until two minutes in, then the live estimate;
    /// None once the battle is over.
    pub p: Option<f64>,
    /// The minute-5 model's own chance at 5:00 (including personal correction when enabled), for history's 「五分钟胜率」
    /// even when the live curve eases into it smoothly.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub m5: Option<f64>,
    /// None while `p` is still the pre-battle number and once the battle is over.
    pub risk: Option<Risk>,
    pub my_team: Option<i64>,
    /// Scores of team 0 and team 1.
    pub score: [Option<i64>; 2],
    pub zones: Vec<Zone>,
    pub players: Vec<PlayerNow>,
    /// Of the health [the enemy, the user's side] is known to have lost, the share dealt by a named attacker; the
    /// rest fell on ships out of view, so the other side's damage is that much short (`Decoder::named`).
    pub named: [Option<f64>; 2],
    /// None until the roster is in.
    pub own: Option<Own>,
    pub ship_weights: Vec<ShipWeight>,
    pub zone_weights: Vec<ZoneWeight>,
    /// Who stands out against his own level right now (`LiveModel::alerts`), the most pressing first.
    pub alerts: Vec<Alert>,
    /// Before the battle, what each player and each division is worth to his side (`divisions`); empty until the
    pub pulls: Vec<PlayerPull>,
    pub divisions: Vec<Division>,
    /// Where every ship is, in clan and ranked battles only (user, 2026-12-17: "cw和rank需要这些走位坐标"); empty, and
    /// not written, in any other.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub places: Vec<ShipPlace>,
    /// Arms Race pick-ups so far by team 0 and team 1, which move the live chance (`swings` books them); None in a
    /// battle without them, and in logs from before 2026-12-17.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub picks: Option<[i64; 2]>,
    /// 主播模式: (account, name) of those the streamer mod renames, `Player_000`… (`Decoder::streamer`); empty until
    /// the roster is in, and in logs from before 2026-12-17.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub streamer: Vec<(i64, String)>,
}

/// A ship's place on the map (`Decoder::places`), in the game's units to 0.1.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ShipPlace {
    pub account: Option<i64>,
    pub x: f64,
    pub z: f64,
    /// In this client's sight now; false: where it was last seen.
    pub seen: bool,
}

/// The 战犯 mark once the battle is settled (`history::Settler`).
#[derive(Debug, Clone, Copy)]
pub struct Blame {
    /// The mark is judged again by experience once the replay has it.
    pub after: bool,
}

impl Blame {
    /// None without the live model.
    pub fn load() -> Option<Self> {
        call::<_, Info>(op::INFO, &()).filter(|i| i.live).map(|i| Self { after: i.blame_after })
    }

    /// (mark, usual experience) by the experience `xp` of a player sunk at `sunk`.
    pub fn judge_after(&self, t: &Token, sunk: f64, xp: f64) -> Option<([f64; 2], f64)> {
        call::<_, Vec<Option<([f64; 2], f64)>>>(op::BLAME_AFTER, &vec![(t.clone(), sunk, xp)])?.pop().flatten()
    }

    /// Without experience to go by: the settled `damage` clears the live mark (`usual` damage), he did his share after all.
    pub fn cleared(&self, usual: f64, damage: f64) -> bool {
        call::<_, bool>(op::BLAME_CLEARED, &(usual, damage)).unwrap_or(false)
    }
}

/// One battle followed live: the win module's state for it, and what the frames are worked out from.
pub struct LiveModel {
    feed: Feed,
    m5_done: bool,
    alerts: Option<Thresholds>,
    /// A clan battle (`alike`): each account's ship class, and what the ships usually do in the clan battles kept here.
    clan: Option<(HashMap<i64, String>, crate::clan::Usual)>,
    /// Division win rate by account, for the divisions' record.
    div_wr: HashMap<i64, f64>,
}

impl LiveModel {
    pub fn new() -> Result<Self> {
        let Some(feed) = Feed::new() else { bail!("没有实况模型") };
        Ok(Self { feed, m5_done: false, alerts: call::<_, Option<Thresholds>>(op::THRESHOLDS, &()).flatten(), clan: None, div_wr: HashMap::new() })
    }

    /// clan battle's, "fires without result" measured by `usual`. Before `players`.
    pub fn alike(&mut self, usual: crate::clan::Usual) {
        self.feed.call::<_, ()>(feed_op::ALIKE, &());
        self.clan = Some((HashMap::new(), usual));
    }

    /// For each (roster entry of `record`, health): what it cost that ship's own side in win chance that at `sec` it has
    /// the health of `record`'s one snapshot and not that one (`clan::costs`). After `players`.
    pub fn undo(&mut self, my_team: i64, sec: f64, record: &Record, asks: &[(u32, i64)]) -> Option<Vec<f64>> {
        self.feed.call(feed_op::UNDO, &(my_team, sec, record.clone(), asks.to_vec()))
    }

    /// Everyone's numbers: the estimates to come start from them.
    pub fn players(&mut self, players: &Players, seats: &HashMap<i64, due::Seat>, who: &HashMap<i64, Who>) -> Result<()> {
        let seats: Vec<(i64, due::Seat)> = seats.iter().map(|(a, s)| (*a, s.clone())).collect();
        if let Some((classes, _)) = &mut self.clan {
            *classes = who.iter().map(|(a, w)| (*a, w.cls.clone())).collect();
        }
        let who: Vec<(i64, Who)> = who.iter().map(|(a, w)| (*a, w.clone())).collect();
        self.feed.call::<_, ()>(feed_op::PLAYERS, &(players.clone(), seats, who)).ok_or_else(|| anyhow::anyhow!("实况模型不收这份名单"))
    }

    pub fn plan(&mut self, mode: crate::plan_a::Mode, personal: bool) -> bool {
        self.feed.call(feed_op::PLAN, &(mode.index(), personal)).unwrap_or(false)
    }

    pub fn plan_view(&mut self, view: PlanView) {
        self.div_wr = divisions::rates(&view.players);
        self.feed.call::<_, ()>(feed_op::PLAN_VIEW, &view);
    }

    /// The full mode's inputs have come in; `missing` pieces were still missing after every try.
    pub fn full(&mut self, inputs: &crate::plan_a::seat::FullInputs, missing: usize) -> Vec<Event> {
        self.feed.call(feed_op::FULL, &(inputs.wire(), missing as u32)).unwrap_or_default()
    }

    pub fn personal(&mut self, personal: Option<Personal>) {
        self.feed.call::<_, ()>(feed_op::PERSONAL, &personal);
    }

    /// The minute-5 model has been worked out, or given up on.
    pub fn m5_done(&self) -> bool {
        self.m5_done
    }

    /// Everything to show for the battle `dec` is following, from its current state (`snaps` its snapshots so far),
    /// and what to write in the log about it.
    pub fn estimate(&mut self, dec: &Decoder, snaps: &[RawSnap]) -> Result<(Estimate, Vec<Event>)> {
        let snap = dec.snapshot();
        let my_team = dec.me().and_then(|p| p.team);
        let stage = snap.as_ref().and_then(|s| s.stage);
        let picks = snap.as_ref().and_then(|s| s.picks);
        let record = match (snap, my_team) {
            (Some(snap), Some(_)) => Some(dec.record("", &[snap])?),
            _ => None,
        };
        let sec = record.as_ref().and_then(|r| r.snaps.first()).map(|s| s.0);
        let mut teams: Vec<i64> = dec.players().iter().filter_map(|p| p.team).collect();
        teams.sort_unstable();
        teams.dedup();
        let fi = FrameIn {
            stage,
            my_team,
            me: dec.me().map(|p| p.id),
            group: dec.group(),
            own_damage: dec.own_damage(),
            named: teams.into_iter().map(|t| (t, dec.named(t))).collect(),
            players: frame_players(dec),
            record,
            m5: (!self.m5_done && sec.is_some_and(|s| s as f64 >= crate::plan_a::M5_S)).then(|| m5_in(dec, snaps)).flatten(),
            picks,
            own_spot: dec.own_stat(super::decoder::OWN_SPOT),
            own_agro: dec.own_stat(super::decoder::OWN_AGRO),
        };
        let Some(out) = self.feed.call::<_, FrameOut>(feed_op::FRAME, &fi) else { bail!("实况模型没算出这一帧") };
        self.m5_done = out.m5_done;
        let mut e = assemble(dec, &fi, &out);
        (e.pulls, e.divisions) = divisions::read(&out.pulls, &self.div_wr);
        Ok((e, out.events.clone()))
    }

    pub fn alerts(&mut self, dec: &Decoder, snaps: &[RawSnap], sights: &[super::decoder::Sight]) -> Result<Vec<Alert>> {
        let (Some(a), Some(0)) = (&self.alerts, snaps.last().and_then(|s| s.stage)) else { return Ok(Vec::new()) };
        let samples = dec.samples(snaps)?;
        let Some(now) = samples.last() else { return Ok(Vec::new()) };
        let old = samples.iter().rev().find(|s| s.0 as f64 <= now.0 as f64 - a.span);
        // 「实时预警」)
        if let Some((classes, usual)) = &self.clan {
            // the closing packet of a replay carries time 0: never before the last sample
            let clock = sights.last().map_or(dec.clock, |s| s.clock.max(dec.clock));
            let (torps, shells, taken, health) = crate::clan::lately(dec.players(), &dec.deeds, &crate::clan::seen(sights), clock, usual);
            let fired = |(p, (shells, hits)): (&super::decoder::Player, &(f64, f64))| {
                let ([pace, damage, hit_rate], _) = usual.get(p.ship?, classes.get(&p.account?)?)?;
                Some((*shells, *hits, pace, damage, hit_rate))
            };
            let fired: Vec<Option<(f64, f64, f64, f64, f64)>> = dec.players().iter().zip(&shells).map(fired).collect();
            return Ok(self.feed.call(feed_op::CLAN_ALERTS, &(dec.roster(), now.clone(), old.cloned(), health, torps, fired, taken)).unwrap_or_default());
        }
        Ok(self.feed.call(feed_op::ALERTS, &(dec.roster(), now.clone(), old.cloned())).unwrap_or_default())
    }
}

/// The roster with what the decoder knows of everyone now.
pub fn frame_players(dec: &Decoder) -> Vec<FramePlayer> {
    dec.players()
        .iter()
        .map(|p| FramePlayer { id: p.id, account: p.account, team: p.team, division: p.division, ship: p.ship, max_hp: p.max_hp, vehicle: p.vehicle, name: p.name.clone(), sunk: dec.sunk(p), credit: dec.credit(p) })
        .collect()
}

/// The battle so far for the minute-5 model; None when it cannot be read.
pub fn m5_in(dec: &Decoder, snaps: &[RawSnap]) -> Option<M5In> {
    let snaps_out = snaps
        .iter()
        .map(|s| RichSnap { stage: s.stage, left: s.left, duration: s.duration, dead: s.dead, ships: s.rich_ships.iter().map(|(v, r)| (*v, *r)).collect(), dealt: s.dealt.iter().map(|(k, d)| (*k, *d)).collect() })
        .collect();
    Some(M5In { record: dec.record("", snaps).ok()?, deaths: dec.deaths().to_vec(), snaps: snaps_out })
}

fn m5_chance(events: &[Event]) -> Option<f64> {
    let ev = events.iter().find(|ev| ev.kind == event::M5)?;
    if ev.x[1] == 0.0 {
        Some(ev.x[0])
    } else {
        let p = ev.x[0].clamp(1e-6, 1.0 - 1e-6);
        Some(1.0 / (1.0 + (-((p / (1.0 - p)).ln() + ev.x[1])).exp()))
    }
}

/// The line of the watch output from the frame and the module's numbers for it.
fn assemble(dec: &Decoder, fi: &FrameIn, out: &FrameOut) -> Estimate {
    let m5 = m5_chance(&out.events);
    let mut e = Estimate {
        stage: fi.stage,
        sec: None,
        p: out.p,
        m5,
        risk: out.risk,
        my_team: fi.my_team,
        score: [None; 2],
        zones: Vec::new(),
        players: Vec::new(),
        named: [None; 2],
        own: out.own,
        ship_weights: out.ship_weights.clone(),
        zone_weights: out.zone_weights.clone(),
        alerts: Vec::new(),
        pulls: Vec::new(),
        divisions: Vec::new(),
        places: Vec::new(),
        picks: fi.picks,
        streamer: dec.streamer(),
    };
    let (Some(r), Some(my_team)) = (&fi.record, fi.my_team) else { return e };
    let Some(Snap(sec, s0, s1, zones, _, dealt)) = r.snaps.first().cloned() else { return e };
    (e.sec, e.score, e.zones) = (Some(sec), [s0, s1], zones);
    e.players = fi
        .players
        .iter()
        .zip(dealt)
        .zip(out.players.iter().copied().chain(std::iter::repeat((None, None))))
        .map(|((p, seen), (blame, judged))| {
            let exact = fi.own_damage.filter(|_| Some(p.id) == fi.me);
            PlayerNow {
                account: p.account,
                damage: exact.unwrap_or(seen),
                exact: exact.is_some(),
                sunk: p.sunk,
                blame,
                credit: if exact.is_some() { 0 } else { p.credit },
                due: judged.map(|j| j.0.round() as i64),
                ratio: judged.map(|j| j.1),
                band: judged.map(|j| due::band(j.1, blame.is_some())),
            }
        })
        .collect();
    e.named = [dec.named(my_team), dec.players().iter().find_map(|p| p.team.filter(|t| *t != my_team)).and_then(|t| dec.named(t))];
    e
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn m5_chance_reads_event_and_applies_personal_correction() {
        assert_eq!(m5_chance(&[]), None);
        assert_eq!(m5_chance(&[Event { kind: event::M5, x: [0.6, 0.0, 0.5, 1.0] }]), Some(0.6));
        let corr = 0.25;
        let expected = 1.0 / (1.0 + (-(0.6_f64 / 0.4).ln() - corr).exp());
        let got = m5_chance(&[Event { kind: event::M5, x: [0.6, corr, 0.5, 1.0] }]).unwrap();
        assert!((got - expected).abs() < 1e-12);
    }

    #[test]
    fn audit_u18_5_zero_division_battles_not_in_division_record() {
        use crate::arena::{parse_arena_bytes, Arena};
        use crate::battle;
        use crate::fetch::{Combat, RawPlayer, Status};
        use crate::game::Region;
        use crate::plan_a::seat::plan_view;
        use crate::ships::Catalog;
        use radar_model_sys::Pull;

        let catalog = Catalog::load(None);
        let ship_id = "3248404240";
        let make_raw = |name: &str, id: &str, all_b, all_w, solo_b, solo_w| RawPlayer {
            name: name.into(),
            account_id: Some(id.into()),
            status: Status::Ready,
            overall: Combat { battles: all_b, wins: all_w, damage: all_b * 50_000, frags: all_b, survived: all_b / 2 },
            solo: Combat { battles: solo_b, wins: solo_w, ..Default::default() },
            ships: HashMap::from([(ship_id.into(), Combat { battles: 50, wins: 25, damage: 2_500_000, frags: 50, survived: 25 })]),
            ..RawPlayer::new(name)
        };
        let raws = vec![
            make_raw("div_real", "1", 500, 220, 0, 0),
            make_raw("zero_1", "2", 500, 220, 500, 220),
            make_raw("zero_2", "3", 500, 220, 500, 220),
        ];
        let vehicles: Vec<String> = raws.iter().enumerate().map(|(i, r)| format!(r#"{{"id":{},"name":"{}","relation":{},"shipId":{ship_id}}}"#, i + 1, r.name, if i == 0 { 0 } else { 1 })).collect();
        let arena: Arena = parse_arena_bytes(format!(r#"{{"vehicles":[{}],"matchGroup":"pvp"}}"#, vehicles.join(",")).as_bytes()).unwrap();
        let view = battle::build(&arena, Region::Asia, raws, &catalog, &Default::default());
        let expected_real = view.allies.players[0].inputs.div_wr.unwrap();
        assert!(expected_real < 46.0);
        assert!((view.allies.players[1].inputs.div_wr.unwrap() - 56.5).abs() < 1e-9);

        let mut model = LiveModel::new().unwrap();
        let players = crate::win::players(&view);
        model.players(&players, &HashMap::new(), &HashMap::new()).unwrap();
        model.plan_view(plan_view(&view, &Default::default()));
        // Simulate stream roster arrival (`feed.rs:201`) calling `players` again without `plan_view`:
        // it must not overwrite `self.div_wr`.
        model.players(&players, &HashMap::new(), &HashMap::new()).unwrap();

        let pulls = [
            Pull { accounts: vec![1, 2], ally: true, logit: 0.2 },
            Pull { accounts: vec![2, 3], ally: true, logit: 0.66 },
        ];
        let (_, divs) = divisions::read(&pulls, &model.div_wr);
        assert!((divs[0].record.unwrap() - expected_real).abs() < 1e-9, "got {:?}", divs[0].record);
        assert_eq!(divs[0].kind, divisions::Kind::Toy);
        assert_eq!(divs[1].record, None);
        assert_eq!(divs[1].kind, divisions::Kind::Boss);
    }

    #[test]
    fn prebuilt_lib_drops_shiptool_level_in_without_and_excludes_zero_div_battles_in_dirty3() {
        if !crate::plan_a::Mode::NoApi.available() {
            return;
        }
        use crate::arena::parse_arena_bytes;
        use crate::battle;
        use crate::fetch::{Combat, RawPlayer, Status};
        use crate::game::Region;
        use crate::plan_a::seat::plan_view;
        use crate::ships::Catalog;
        use radar_model_sys::SeatPlayer;

        let catalog = Catalog::load(None);
        let ship_id = "3248404240";
        let make_raw = |name: &str, id: &str, all_b, all_w, solo_b, solo_w| RawPlayer {
            name: name.into(),
            account_id: Some(id.into()),
            status: Status::Ready,
            overall: Combat { battles: all_b, wins: all_w, damage: all_b * 50_000, frags: all_b, survived: all_b / 2 },
            solo: Combat { battles: solo_b, wins: solo_w, ..Default::default() },
            ships: HashMap::from([(ship_id.into(), Combat { battles: 50, wins: 25, damage: 2_500_000, frags: 50, survived: 25 })]),
            ..RawPlayer::new(name)
        };
        let logit = |p: f64| (p / (1.0 - p)).ln();

        // 1) M2: `own.without` must use the levelless ShipTool bracket rate, not `me`'s own level.
        let run_without = |level: Option<usize>| -> f64 {
            let arena = parse_arena_bytes(br#"{"vehicles":[{"id":1,"name":"me","relation":0,"shipId":3248404240},{"id":2,"name":"foe","relation":2,"shipId":3248404240}],"matchGroup":"pvp"}"#).unwrap();
            let view = battle::build(&arena, Region::Asia, vec![make_raw("me", "1", 1000, 650, 1000, 650), make_raw("foe", "2", 1000, 500, 1000, 500)], &catalog, &Default::default());
            let mut pv = plan_view(&view, &Default::default());
            for p in &mut pv.players {
                p.shiptool = Some([[1000, 420], [1000, 500], [1000, 620]]);
            }
            pv.players[0].level = level;
            let mut feed = Feed::new().unwrap();
            assert!(feed.call::<_, bool>(feed_op::PLAN, &(0u8, false)).unwrap_or(false));
            feed.call::<_, ()>(feed_op::PLAYERS, &(crate::win::players(&view), Vec::<(i64, due::Seat)>::new(), Vec::<(i64, Who)>::new())).unwrap();
            feed.call::<_, ()>(feed_op::PLAN_VIEW, &pv);
            let fi = FrameIn {
                stage: Some(1),
                my_team: Some(0),
                me: Some(1),
                group: vec![1],
                players: vec![
                    FramePlayer { id: 1, account: Some(1), team: Some(0), max_hp: Some(40_000), ..Default::default() },
                    FramePlayer { id: 2, account: Some(2), team: Some(1), max_hp: Some(40_000), ..Default::default() },
                ],
                ..Default::default()
            };
            feed.call::<_, FrameOut>(feed_op::FRAME, &fi).unwrap().own.unwrap().without
        };
        let without_hi = run_without(Some(2));
        let without_lo = run_without(Some(0));
        assert!((without_hi - without_lo).abs() < 1e-12, "without leaked player's ShipTool level: hi={without_hi} lo={without_lo}");

        // 2) M3 (`dirty3`): enemy 3-div (#2 ~65.1%, #3 ~59.0%, #4 padded 56.5% with 0 div_battles)
        let run_dirty3 = |e3_div_battles: u64| -> f64 {
            let arena = parse_arena_bytes(br#"{"vehicles":[{"id":1,"name":"me","relation":0,"shipId":3248404240},{"id":2,"name":"e1","relation":2,"shipId":3248404240},{"id":3,"name":"e2","relation":2,"shipId":3248404240},{"id":4,"name":"e3","relation":2,"shipId":3248404240}],"matchGroup":"pvp"}"#).unwrap();
            let view = battle::build(&arena, Region::Asia, vec![make_raw("me", "1", 500, 250, 500, 250), make_raw("e1", "2", 1000, 629, 500, 300), make_raw("e2", "3", 1000, 596, 500, 300), make_raw("e3", "4", 500, 220, 500, 220)], &catalog, &Default::default());
            let mut pv = plan_view(&view, &Default::default());
            let e3: &mut SeatPlayer = pv.players.iter_mut().find(|p| p.account_id.as_deref() == Some("4")).unwrap();
            assert!((e3.div_wr.unwrap() - 56.5).abs() < 1e-9);
            e3.div_battles = Some(e3_div_battles);
            let mut feed = Feed::new().unwrap();
            assert!(feed.call::<_, bool>(feed_op::PLAN, &(0u8, false)).unwrap_or(false));
            feed.call::<_, ()>(feed_op::PLAYERS, &(crate::win::players(&view), Vec::<(i64, due::Seat)>::new(), Vec::<(i64, Who)>::new())).unwrap();
            feed.call::<_, ()>(feed_op::PLAN_VIEW, &pv);
            let fi = FrameIn {
                stage: Some(1),
                my_team: Some(0),
                me: Some(1),
                group: vec![1],
                players: (1..=4)
                    .map(|id| FramePlayer { id, account: Some(id), team: Some(if id == 1 { 0 } else { 1 }), division: Some(if id == 1 { 0 } else { 9 }), max_hp: Some(40_000), ..Default::default() })
                    .collect(),
                ..Default::default()
            };
            feed.call::<_, FrameOut>(feed_op::FRAME, &fi).unwrap().own.unwrap().with
        };
        let with_zero = run_dirty3(0);
        let with_real = run_dirty3(500);
        let d_logit = logit(with_zero) - logit(with_real);
        assert!((d_logit - (-0.15)).abs() < 1e-9, "expected dirty3 shift -0.15 in prebuilt lib, got {d_logit} (with_zero={with_zero}, with_real={with_real})");
    }
}

