//! out the numbers, radar_core::live::LiveModel; what it tells is written to the log here).
use anyhow::{bail, Context, Result};
use radar_core::plan_a::{self, personal, seat};
use radar_core::seal::{self, ClosingStake, Origin, Stake, Stakes};
use radar_core::{arena, battle, expected, fetch, live, win};
use radar_model_sys::{event, Event};
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};

pub(crate) enum Poll {
    /// The game emptied the stream: the battle is over.
    Ended,
    Idle,
    /// `clock` (replay seconds) plus `live::model::Estimate`.
    Line(serde_json::Value),
}

pub(crate) struct LiveFeed {
    model: live::LiveModel,
    players: win::Players,
    /// Who is in a division, by account: empty until the stream's roster is read, then the players are read by their
    /// division win rate (the arena file does not say, so the pre-battle number counts everyone as solo).
    divisions: HashMap<i64, bool>,
    /// What every player should deal in a whole battle (`live::due`), by the expected values on disk when the feed opened.
    expected: expected::ExpectedMap,
    seats: HashMap<i64, live::due::Seat>,
    /// What the alerts know of each player, by account (`live::alerts::seats`).
    who: HashMap<i64, live::alerts::Who>,
    follower: live::Follower,
    /// The game's growing stream; None when the caller hands the bytes over itself (`push`: the replay import).
    file: Option<std::fs::File>,
    read: u64,
    buf: Vec<u8>,
    pub(crate) plan: Option<PlanFeed>,
    /// stake has failed: such a log cannot be uploaded.
    stakes: Option<Stakes>,
    /// Every ship's place goes in each line: a clan or ranked battle (`live::model::Estimate::places`).
    places: bool,
    one_sided: bool,
    research_events: Option<Vec<serde_json::Value>>,
    frames: usize,
    joint: Option<crate::joint::JointRunner>,
    stake_buf: Vec<u8>,
}

#[derive(Clone, Copy)]
pub(crate) struct Plans {
    pub(crate) mode: plan_a::Mode,
}

impl Plans {
    pub(crate) fn load(mode: plan_a::Mode) -> Result<Self> {
        if !mode.available() {
            bail!("{} 版的模型不在", mode.arg());
        }
        Ok(Self { mode })
    }
}

pub(crate) struct PlanFeed {
    mode: plan_a::Mode,
    session: seat::Session,
    personal: Option<(PathBuf, Option<i64>)>,
}

// One extra slot distinguishes an exactly full trace from a dropped event.
const MODEL_EVENTS: usize = 32;

fn division_rows(map: &HashMap<i64, bool>) -> Option<Vec<(i64, bool)>> {
    if map.len() > 64 {
        return None;
    }
    let mut rows: Vec<_> = map.iter().filter(|(id, _)| **id > 0).map(|(&id, &grouped)| (id, grouped)).collect();
    rows.sort_unstable();
    Some(rows)
}

impl LiveFeed {
    pub(crate) fn streamer(&mut self, rule: radar_core::streamer::Rule) {
        self.follower.decoder.streamer_rule = rule;
    }

    pub(crate) fn open(arena: &arena::Arena, view: &battle::BattleView, models: &Path, stream: Option<&Path>, expected: &Path, plan: Option<(Plans, seat::Session, Option<PathBuf>)>) -> Result<Self> {
        let map = expected::cached(expected).unwrap_or_default();
        Self::open_with_expected(arena, view, models, stream, expected, map, plan)
    }

    /// A stream attached later (CN roster check, or WG alias battle whose replay file is not on disk yet).
    pub(crate) fn waiting_with_expected(
        arena: &arena::Arena,
        view: &battle::BattleView,
        models: &Path,
        expected_file: &Path,
        expected: expected::ExpectedMap,
        plan: Option<(Plans, seat::Session, Option<PathBuf>)>,
    ) -> Result<Self> {
        Self::open_with_expected_inner(arena, view, models, None, expected_file, expected, plan, Origin::Live)
    }

    /// A CN stream is attached only after its open handle has passed the roster check.
    pub(crate) fn waiting_for_cn(arena: &arena::Arena, view: &battle::BattleView, models: &Path, expected: &Path, plan: Option<(Plans, seat::Session, Option<PathBuf>)>) -> Result<Self> {
        let map = expected::cached(expected).unwrap_or_default();
        Self::waiting_with_expected(arena, view, models, expected, map, plan)
    }

    pub(crate) fn open_with_expected(
        arena: &arena::Arena,
        view: &battle::BattleView,
        models: &Path,
        stream: Option<&Path>,
        expected_file: &Path,
        expected: expected::ExpectedMap,
        plan: Option<(Plans, seat::Session, Option<PathBuf>)>,
    ) -> Result<Self> {
        let origin = if stream.is_some() { Origin::Live } else { Origin::ImportedReplay };
        Self::open_with_expected_inner(arena, view, models, stream, expected_file, expected, plan, origin)
    }

    fn open_with_expected_inner(
        arena: &arena::Arena,
        view: &battle::BattleView,
        models: &Path,
        stream: Option<&Path>,
        expected_file: &Path,
        expected: expected::ExpectedMap,
        plan: Option<(Plans, seat::Session, Option<PathBuf>)>,
        origin: Origin,
    ) -> Result<Self> {
        let mut model = live::LiveModel::new()?;
        // bound to the battle as its log's first line keeps it; a stream we follow is live, bytes handed over are a replay
        let stakes = Stakes::open(seal::identity(&serde_json::to_value(view)?), origin);
        // without definitions for this client version there is no live estimate; the pre-battle numbers do not need them
        let defs = live::Defs::load_cached(&models.join("defs"), arena.client_version_from_xml.as_deref().context("阵容文件里没有 clientVersionFromXml")?)?;
        // side being one division to the game, nothing is said of what rests on whom
        let (clan, read) = (win::clan(view), win::alike(view));
        let places = clan || view.mode == "ranked";
        let one_sided = view.allies.players.is_empty() || view.enemies.players.is_empty();
        let (view, plan) = (&*read, plan.filter(|_| !clan && !one_sided));
        if clan {
            // the logs lie beside the expected values, in the data folder
            model.alike(radar_core::history::clan_usual(&expected_file.with_file_name("live-log")));
        }
        let players = win::players(view);
        // std opens with FILE_SHARE_READ | WRITE | DELETE on Windows, so the game's writes and its clean-up never fail on us
        let file = stream.map(|s| std::fs::File::open(s).with_context(|| format!("打不开 {}", s.display()))).transpose()?;
        if let Some(stream) = stream {
            eprintln!("跟随 {}（客户端 {}）", stream.display(), defs.version);
        }
        let seats = live::due::seats(&serde_json::to_value(view)?, &expected);
        let who = live::alerts::seats(view, &expected);
        model.players(&players, &seats, &who)?;
        let plan = plan.and_then(|(plans, session, personal)| {
            model.plan(plans.mode, personal.is_some()).then(|| {
                model.plan_view(seat::plan_view(view, &session));
                PlanFeed { mode: plans.mode, session, personal: personal.map(|d| (d, None)) }
            })
        });
        let mut dec = live::Decoder::new_shared(defs);
        dec.track_deeds = clan;
        let mut follower = live::Follower::new(dec);
        // a followed temp file has Lesta's numbers; bytes handed over come from `replay::read`, which has renumbered them
        follower.lesta = stream.is_some() && arena.client_version_from_xml.as_deref().is_some_and(live::lesta::is_client);
        Ok(Self { model, players, divisions: HashMap::new(), expected, seats, who, follower, file, read: 0, buf: Vec::new(), plan, stakes, places, one_sided, research_events: None, frames: 0, joint: None, stake_buf: Vec::new() })
    }

    pub(crate) fn enable_joint(&mut self, cfg: crate::joint::JointConfig) {
        self.follower.decoder.enable_research();
        self.joint = Some(crate::joint::JointRunner::new(cfg));
    }

    pub(crate) fn advance_joint(&mut self, base_line: &serde_json::Value, catalog: &radar_core::ships::Catalog, capture: &crate::capture::Capture, view: &battle::BattleView) -> bool {
        let Some(runner) = &mut self.joint else { return false };
        runner.on_frame(base_line, &self.follower.decoder, catalog, capture, view)
    }

    pub(crate) fn finish_joint(&mut self) -> bool {
        let Some(runner) = &mut self.joint else { return false };
        runner.finish()
    }

    pub(crate) fn abort_joint(&mut self, reason: &'static str) -> bool {
        let Some(runner) = &mut self.joint else { return false };
        runner.abort(reason)
    }

    pub(crate) fn joint_display(&self) -> Option<&crate::joint::JointDisplay> {
        self.joint.as_ref().map(crate::joint::JointRunner::display)
    }

    pub(crate) fn capture(&mut self) {
        self.follower.decoder.enable_research();
        self.research_events = Some(Vec::new());
    }

    pub(crate) fn second(&self) -> Option<i64> {
        self.follower.decoder.running_second().filter(|s| (0..=86400).contains(s))
    }

    pub(crate) fn take_trace(&mut self, interrupted: bool) -> Option<serde_json::Value> {
        let mut trace = self.follower.decoder.take_research()?;
        let mut events = self.research_events.take().unwrap_or_default();
        let partial = self.follower.incomplete_packet();
        let event_limit = events.len() > MODEL_EVENTS || events.iter().any(|e| e["truncated"] == true);
        trace["quality"]["capture_end"] = if interrupted { "interrupted" } else { "closed" }.into();
        trace["quality"]["partial_packet"] = partial.into();
        trace["quality"]["model_events_truncated"] = event_limit.into();
        if interrupted || partial || event_limit {
            trace["quality"]["truncated"] = true.into();
        }
        events.truncate(MODEL_EVENTS);
        trace["model_events"] = serde_json::Value::Array(events);
        trace["quality"]["variant"] = serde_json::json!(self.plan.as_ref().map(|p| p.mode.arg()));
        if let Some((winner @ (-1..=1), seconds)) = self.follower.decoder.ended() {
            if let Some(mine @ (0..=1)) = self.follower.decoder.me().and_then(|p| p.team) {
                trace["results"] = serde_json::json!({"result_source":"BattleLogic","winner_team":winner,
                    "duration_sec":seconds.filter(|s|(0..=86400).contains(s)),
                    "result":if winner == -1 {"draw"} else if winner == mine {"win"} else {"loss"}});
            }
        }
        Some(trace)
    }

    /// Replaces the in-memory expected values and 90-minute session snapshot; follow with `update()` to rebuild seats.
    pub(crate) fn replace_expected(&mut self, expected: expected::ExpectedMap, session: seat::Session) {
        self.expected = expected;
        if let Some(plan) = &mut self.plan {
            plan.session = session;
        }
    }

    /// The full mode's inputs have come in; `missing` pieces were still missing after every try: this battle's minute 5
    /// is then worked out by the no-request model.
    pub(crate) fn full(&mut self, inputs: seat::FullInputs, missing: usize) {
        if self.plan.is_some() {
            let sec = self.second();
            if let Some(events) = self.research_events.as_mut().filter(|v| v.len() <= MODEL_EVENTS) {
                let clans = inputs.clans.iter().take(64).map(|(id,c)| {
                    serde_json::json!([id,c.clan_id,c.league,c.division,c.public_rating,c.max_league,c.max_division,c.max_public_rating])
                }).collect::<Vec<_>>();
                events.push(serde_json::json!({"kind":"full_inputs","applied_sec":sec,"clock":self.follower.clock,"before_frame":self.frames,
                    "now_utc":inputs.now_utc,"missing":missing,"clans":clans,"truncated":inputs.clans.len()>64}));
            }
            let events = self.model.full(&inputs, missing);
            self.tell(&events);
        }
    }

    /// New player stats: the estimates to come start from them.
    pub(crate) fn update(&mut self, view: &battle::BattleView) {
        let read = win::alike(view);
        let view = &*read;
        self.players = win::players(view);
        win::set_divisions(&mut self.players, &self.divisions);
        self.seats = serde_json::to_value(view).map(|v| live::due::seats(&v, &self.expected)).unwrap_or_default();
        self.who = live::alerts::seats(view, &self.expected);
        if let Err(e) = self.model.players(&self.players, &self.seats, &self.who) {
            eprintln!("{e:#}");
        }
        if let Some(plan) = &self.plan {
            self.model.plan_view(seat::plan_view(view, &plan.session));
        }
    }

    pub(crate) fn cn_roster(&self, arena: &arena::Arena) -> Option<HashMap<String, live::replay::RosterAccount>> {
        live::replay::matched_cn_accounts(&self.follower.decoder, arena)
    }

    pub(crate) fn attached(&self) -> bool {
        self.file.is_some()
    }

    pub(crate) fn idle_offset(&self) -> Option<u64> {
        (self.file.as_ref()?.metadata().ok()?.len() == self.read).then_some(self.read)
    }

    pub(crate) fn follow_verified(&mut self, mut file: std::fs::File) -> std::io::Result<()> {
        use std::io::{Seek, SeekFrom};
        if let Some(previous) = &mut self.file {
            // A reconnect can replace a file under the same name. Continue only at the same
            // byte boundary of an identical stream, never mix a new beginning with old frames.
            if previous.metadata()?.len() != self.read || file.metadata()?.len() <= self.read {
                return Ok(());
            }
            let same = (|| -> std::io::Result<bool> {
                previous.rewind()?;
                file.rewind()?;
                let (mut a, mut b) = ([0; 8192], [0; 8192]);
                let mut left = self.read;
                while left > 0 {
                    let n = left.min(a.len() as u64) as usize;
                    previous.read_exact(&mut a[..n])?;
                    file.read_exact(&mut b[..n])?;
                    if a[..n] != b[..n] { return Ok(false); }
                    left -= n as u64;
                }
                Ok(true)
            })();
            previous.seek(SeekFrom::Start(self.read))?;
            if !same? { return Ok(()); }
        }
        file.seek(SeekFrom::Start(self.read))?;
        self.file = Some(file);
        Ok(())
    }

    pub(crate) fn poll(&mut self) -> Result<Poll> {
        // the game empties the file when the battle ends
        let Some(file) = &mut self.file else { return Ok(Poll::Ended) };
        if file.metadata()?.len() < self.read {
            return Ok(Poll::Ended);
        }
        let mut buf = std::mem::take(&mut self.buf);
        buf.clear();
        self.read += file.read_to_end(&mut buf)? as u64;
        let line = self.push(&buf);
        self.buf = buf;
        line
    }

    /// start may have finished after the battle began).
    fn adapters(&mut self) {
        let Some(plan) = &mut self.plan else { return };
        let Some((data, had)) = &mut plan.personal else { return };
        let dec = &self.follower.decoder;
        let me = self.players.iter().find(|p| p.1.me > 0.0).and_then(|p| p.0).or_else(|| dec.me().and_then(|p| p.account)).filter(|a| *a > 0);
        let sec = dec.running_second().map(|s| s as f64);
        let at_m5 = !self.model.m5_done() && sec.is_some_and(|s| s >= plan_a::M5_S);
        if let Some(me) = me.filter(|me| *had != Some(*me) || at_m5) {
            self.model.personal(Some(personal::load(&personal::file(data, me), plan.mode.hyper())));
            *had = Some(me);
        }
    }

    /// What the module tells about the battle, in the log.
    fn tell(&mut self, events: &[Event]) {
        let mode = self.plan.as_ref().map(|p| p.mode);
        for e in events {
            let reason = match e.kind {
                event::LATE_INPUTS => Some("late"),
                event::MISSING_INPUTS => Some("missing"),
                event::M5_FAILED => Some("failed"),
                event::M5 => Some("m5"),
                _ => None,
            };
            let sec = self.second();
            if let (Some(kind), Some(rows)) = (reason, self.research_events.as_mut().filter(|a| a.len() <= MODEL_EVENTS)) {
                let mut row = serde_json::json!({"kind":kind,"prediction_sec":sec,"clock":self.follower.clock,"before_frame":self.frames});
                if e.kind == event::M5 {
                    row["m5"] = e.x[0].into();
                    row["personal_delta"] = e.x[1].into();
                    row["live_p"] = e.x[2].into();
                    row["model_variant"] = if e.x[3] > 0.0 { "full" } else { "noapi" }.into();
                } else {
                    row["fallback_reason"] = kind.into();
                }
                rows.push(row);
            }
            let why = match e.kind {
                event::LATE_INPUTS => "到第 5 分钟军团和深层战绩还没到齐".to_owned(),
                event::MISSING_INPUTS => format!("军团和深层战绩重试 {} 次后仍缺 {} 项", fetch::FULL_TRIES.len() - 1, e.x[0]),
                event::M5 => {
                    let m = if e.x[3] > 0.0 { plan_a::Mode::Full } else { plan_a::Mode::NoApi };
                    eprintln!("第 5 分钟 {m:?} 模型 {:.3}（个人修正 {:+.3}），实况模型 {:.3}", e.x[0], e.x[1], e.x[2]);
                    continue;
                }
                event::M5_FAILED => {
                    eprintln!("第 5 分钟模型没算出来，接着用实况模型");
                    continue;
                }
                _ => continue,
            };
            if e.x[1] == 1.0 {
                eprintln!("{why}，这一局第 5 分钟改用不加请求版");
            } else if mode.is_some() {
                eprintln!("{why}，也没有不加请求版的模型，这一局第 5 分钟只用实况模型");
            }
        }
    }

    /// The next bytes of the stream, wherever they come from: the line they give, Idle when they complete no packet.
    pub(crate) fn push(&mut self, bytes: &[u8]) -> Result<Poll> {
        if self.follower.feed(bytes) == 0 {
            return Ok(Poll::Idle);
        }
        let divisions = self.follower.decoder.in_division();
        if divisions != self.divisions {
            self.divisions = divisions;
            win::set_divisions(&mut self.players, &self.divisions);
            self.model.players(&self.players, &self.seats, &self.who)?;
            let sec = self.second();
            if let Some(events) = self.research_events.as_mut().filter(|v| v.len() <= MODEL_EVENTS) {
                let players = division_rows(&self.divisions);
                events.push(serde_json::json!({"kind":"divisions","applied_sec":sec,"before_frame":self.frames,
                    "clock":self.follower.clock,"by_account":players,"truncated":players.is_none()}));
            }
            eprintln!("名单读到了，{} 人在队里", self.divisions.values().filter(|d| **d).count());
        }
        self.adapters();
        let (mut live, events) = self.model.estimate(&self.follower.decoder, &self.follower.snaps)?;
        self.tell(&events);
        live.alerts = self.model.alerts(&self.follower.decoder, &self.follower.snaps, &self.follower.sights, live.stage)?;
        if self.places {
            live.places = self.follower.decoder.places();
        }
        if self.one_sided {
            live.p = None;
            live.m5 = None;
            live.risk = None;
            live.own = None;
            live.ship_weights.clear();
            live.zone_weights.clear();
            live.pulls.clear();
            live.divisions.clear();
        }
        let mut line = serde_json::json!({ "clock": self.follower.clock, "live": live });
        crate::one_battle::sanitize_live(&mut line);
        self.stake(&mut line);
        self.frames = self.frames.saturating_add(1);
        Ok(Poll::Line(line))
    }

    /// The line as it is about to be logged goes into the stakes, read back from its text as the log will be.
    fn stake(&mut self, line: &mut serde_json::Value) {
        let Some(stakes) = &mut self.stakes else { return };
        self.stake_buf.clear();
        let rounded = serde_json::to_writer(&mut self.stake_buf, line)
            .ok()
            .and_then(|()| serde_json::from_slice::<serde_json::Value>(&self.stake_buf).ok());
        let Some(rounded) = rounded else {
            eprintln!("埋桩失败，这一局不能上传");
            self.stakes = None;
            return;
        };
        match stakes.frame(&seal::logged_frame(&rounded)) {
            Ok(Some(Stake(stake))) => line["stake"] = seal::hex(&stake).into(),
            Ok(None) => {}
            Err(_) => {
                eprintln!("埋桩失败，这一局不能上传");
                self.stakes = None;
            }
        }
    }

    /// The battle is over: the line that closes its stakes, to be logged after the last frame.
    pub(crate) fn close(&mut self) -> Option<String> {
        self.stakes.take()?.close().ok().map(|ClosingStake(stake)| serde_json::json!({ "stake": seal::hex(&stake) }).to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fetch::RawPlayer;
    use radar_core::{game::Region, ships::Catalog};

    struct TempDir(PathBuf);

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn packet(kind: u32, time: f32, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(12 + payload.len());
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&kind.to_le_bytes());
        out.extend_from_slice(&time.to_bits().to_le_bytes());
        out.extend_from_slice(payload);
        out
    }

    fn pickle_roster(players: &[&[(u8, i32)]]) -> Vec<u8> {
        let mut out = vec![b']'];
        for entries in players {
            out.push(b']');
            for &(k, v) in *entries {
                out.push(b'(');
                out.extend_from_slice(&[b'K', k, b'J']);
                out.extend_from_slice(&v.to_le_bytes());
                out.extend_from_slice(b"ta");
            }
            out.push(b'a');
        }
        out.push(b'.');
        out
    }

    fn stream_for(players: &[&[(u8, i32)]], my_avatar: i32) -> Vec<u8> {
        let mut base = Vec::new();
        base.extend_from_slice(&my_avatar.to_le_bytes());
        base.extend_from_slice(&0i16.to_le_bytes());
        base.extend_from_slice(&0u32.to_le_bytes());

        let pickled = pickle_roster(players);
        let mut roster = vec![0u8; 9];
        roster.extend_from_slice(&0u32.to_le_bytes());
        roster.extend_from_slice(&(pickled.len() as u32).to_le_bytes());
        roster.extend_from_slice(&pickled);
        for empty in [b"].".as_slice(), b"].".as_slice()] {
            roster.extend_from_slice(&(empty.len() as u32).to_le_bytes());
            roster.extend_from_slice(empty);
        }

        [packet(0x0, 1.0, &base), packet(live::lesta::ROSTER, 2.0, &roster)].concat()
    }

    #[test]
    fn one_sided_battle_skips_plan_a_and_live_predictions() {
        assert!(plan_a::Mode::NoApi.available(), "setup: Plan A models not linked");
        let root = std::env::temp_dir().join(format!("potato-radar-feed-one-sided-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let _guard = TempDir(root.clone());
        let models = root.join("models");
        let defs_dir = models.join("defs");
        std::fs::create_dir_all(&defs_dir).unwrap();
        std::fs::write(
            defs_dir.join("15_99_0.json"),
            serde_json::json!({
                "version": "15_99_0",
                "types": [],
                "entities": [{"name": "Avatar", "client": [], "internal": [], "base": [], "methods": []}],
                "hooks": {},
                "players": {
                    "player": {"0": "id", "1": "accountDBID", "2": "teamId", "3": "maxHealth", "4": "avatarId"},
                    "bot": {},
                    "observer": {}
                }
            })
            .to_string(),
        )
        .unwrap();
        let expected = root.join("expected.json");
        let catalog = Catalog::load(None);
        let plans = Plans::load(plan_a::Mode::NoApi).unwrap();
        let make_plan = || Some((plans, seat::Session::default(), None));

        let arena_1v0 = arena::parse_arena_bytes(
            br#"{"vehicles":[{"id":1,"name":"me","relation":0,"shipId":3248404240}],"matchGroup":"pvp","clientVersionFromXml":"15,99,0,1"}"#,
        )
        .unwrap();
        let view_1v0 = battle::build(
            &arena_1v0,
            Region::Asia,
            vec![RawPlayer { account_id: Some("1".into()), ..RawPlayer::new("me") }],
            &catalog,
            &Default::default(),
        );
        let stream_1v0 = stream_for(&[&[(0, 1), (1, 1), (2, 0), (3, 40_000), (4, 10)]], 10);
        for plan in [make_plan(), None] {
            let mut feed = LiveFeed::open(&arena_1v0, &view_1v0, &models, None, &expected, plan).unwrap();
            assert!(feed.plan.is_none(), "one-sided 1v0 battle must not set up Plan A");
            let Poll::Line(line) = feed.push(&stream_1v0).unwrap() else { panic!("expected Poll::Line for 1v0") };
            assert_eq!(line["live"]["my_team"], 0);
            assert!(line["live"]["p"].is_null(), "expected null live.p for 1v0, got {}", line["live"]["p"]);
            assert!(line["live"]["own"].is_null(), "expected null live.own for 1v0, got {}", line["live"]["own"]);
            assert!(line["live"]["risk"].is_null(), "expected null live.risk for 1v0");
            assert!(line["live"]["m5"].is_null(), "expected null live.m5 for 1v0");
            assert!(line["live"]["pulls"].as_array().unwrap().is_empty(), "expected empty pulls for 1v0");
            assert!(line["live"]["divisions"].as_array().unwrap().is_empty());
            assert!(line["live"]["ship_weights"].as_array().unwrap().is_empty());
            assert!(line["live"]["zone_weights"].as_array().unwrap().is_empty());
        }

        let arena_0v1 = arena::parse_arena_bytes(
            br#"{"vehicles":[{"id":1,"name":"foe","relation":2,"shipId":3248404240}],"matchGroup":"pvp","clientVersionFromXml":"15,99,0,1"}"#,
        )
        .unwrap();
        let view_0v1 = battle::build(
            &arena_0v1,
            Region::Asia,
            vec![RawPlayer { account_id: Some("2".into()), ..RawPlayer::new("foe") }],
            &catalog,
            &Default::default(),
        );
        let stream_0v1 = stream_for(&[&[(0, 1), (1, 2), (2, 1), (3, 40_000), (4, 10)]], 10);
        let mut feed_0v1 = LiveFeed::open(&arena_0v1, &view_0v1, &models, None, &expected, make_plan()).unwrap();
        assert!(feed_0v1.plan.is_none(), "one-sided 0v1 battle must not set up Plan A");
        let Poll::Line(line_0v1) = feed_0v1.push(&stream_0v1).unwrap() else { panic!("expected Poll::Line for 0v1") };
        assert!(line_0v1["live"]["p"].is_null(), "expected null live.p for 0v1, got {}", line_0v1["live"]["p"]);
        assert!(line_0v1["live"]["own"].is_null(), "expected null live.own for 0v1, got {}", line_0v1["live"]["own"]);
        assert!(line_0v1["live"]["pulls"].as_array().unwrap().is_empty(), "expected empty pulls for 0v1");

        let arena_1v1 = arena::parse_arena_bytes(
            br#"{"vehicles":[{"id":1,"name":"me","relation":0,"shipId":3248404240},{"id":2,"name":"foe","relation":2,"shipId":3248404240}],"matchGroup":"pvp","clientVersionFromXml":"15,99,0,1"}"#,
        )
        .unwrap();
        let view_1v1 = battle::build(
            &arena_1v1,
            Region::Asia,
            vec![
                RawPlayer { account_id: Some("1".into()), ..RawPlayer::new("me") },
                RawPlayer { account_id: Some("2".into()), ..RawPlayer::new("foe") },
            ],
            &catalog,
            &Default::default(),
        );
        let stream_1v1 = stream_for(
            &[
                &[(0, 1), (1, 1), (2, 0), (3, 40_000), (4, 10)],
                &[(0, 2), (1, 2), (2, 1), (3, 40_000), (4, 20)],
            ],
            10,
        );
        let mut feed_1v1 = LiveFeed::open(&arena_1v1, &view_1v1, &models, None, &expected, make_plan()).unwrap();
        feed_1v1.capture();
        assert!(feed_1v1.plan.is_some(), "two-sided 1v1 battle must keep Plan A");
        let Poll::Line(line_1v1) = feed_1v1.push(&stream_1v1).unwrap() else { panic!("expected Poll::Line for 1v1") };
        assert!(line_1v1["live"]["p"].as_f64().is_some_and(f64::is_finite), "expected finite live.p for 1v1");
        assert!(line_1v1["live"]["own"].is_object(), "expected live.own for 1v1");
        assert!(!line_1v1["live"]["pulls"].as_array().unwrap().is_empty(), "expected non-empty pulls for 1v1");
        feed_1v1.full(seat::FullInputs::default(),0);
        let trace = feed_1v1.take_trace(true).unwrap();
        assert_eq!(trace["quality"]["capture_end"], "interrupted");
        assert_eq!(trace["model_events"][1]["kind"], "full_inputs");
        assert_eq!(trace["model_events"][1]["before_frame"], 1);
        assert_eq!(trace["quality"]["truncated"], true);
        assert_eq!(trace["model_events"][0]["kind"], "divisions");
        assert_eq!(trace["model_events"][0]["before_frame"], 0);
        assert_eq!(trace["model_events"][0]["by_account"], serde_json::json!([[1,false],[2,false]]));
        for n in [MODEL_EVENTS, MODEL_EVENTS + 1] {
            feed_1v1.capture();
            feed_1v1.research_events = Some(vec![serde_json::json!({}); n]);
            let t = feed_1v1.take_trace(false).unwrap();
            assert_eq!(t["quality"]["truncated"], n > MODEL_EVENTS);
            assert_eq!(t["model_events"].as_array().unwrap().len(), MODEL_EVENTS);
        }
        assert!(division_rows(&(1..=65).map(|id| (id,true)).collect()).is_none());
    }

    #[test]
    fn disk_replacement_does_not_split_feed_and_battle_expected() {
        let root = std::env::temp_dir().join(format!("potato-radar-feed-exp-snap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let _guard = TempDir(root.clone());
        let models = root.join("models");
        let defs_dir = models.join("defs");
        std::fs::create_dir_all(&defs_dir).unwrap();
        std::fs::write(
            defs_dir.join("15_99_0.json"),
            serde_json::json!({
                "version": "15_99_0",
                "types": [],
                "entities": [{"name": "Avatar", "client": [], "internal": [], "base": [], "methods": []}],
                "hooks": {},
                "players": {
                    "player": {"0": "id", "1": "accountDBID", "2": "teamId", "3": "maxHealth", "4": "avatarId"},
                    "bot": {},
                    "observer": {}
                }
            })
            .to_string(),
        )
        .unwrap();

        // Disk expected.json has a DIFFERENT value (99,999) from the in-memory snapshot (50,000).
        let expected_file = root.join("expected.json");
        std::fs::write(
            &expected_file,
            r#"{"data":{"3248404240":{"average_damage_dealt":99999.0,"average_frags":0.8,"win_rate":50.0}}}"#,
        )
        .unwrap();
        let mem_exp1 = expected::ExpectedMap::from([("3248404240".into(), expected::Expected { damage: 50_000.0, frags: 0.8, win_rate: 50.0 })]);
        let mem_exp2 = expected::ExpectedMap::from([("3248404240".into(), expected::Expected { damage: 80_000.0, frags: 0.8, win_rate: 50.0 })]);

        let catalog = Catalog::load(None);
        let arena_1v1 = arena::parse_arena_bytes(
            br#"{"vehicles":[{"id":1,"name":"me","relation":0,"shipId":3248404240},{"id":2,"name":"foe","relation":2,"shipId":3248404240}],"matchGroup":"pvp","clientVersionFromXml":"15,99,0,1"}"#,
        )
        .unwrap();
        let view = battle::build(
            &arena_1v1,
            Region::Asia,
            vec![
                RawPlayer { account_id: Some("1".into()), ..RawPlayer::new("me") },
                RawPlayer { account_id: Some("2".into()), ..RawPlayer::new("foe") },
            ],
            &catalog,
            &mem_exp1,
        );
        let plans = Plans::load(plan_a::Mode::NoApi).unwrap();
        let mut feed = LiveFeed::open_with_expected(&arena_1v1, &view, &models, None, &expected_file, mem_exp1.clone(), Some((plans, seat::Session::default(), None))).unwrap();

        // LiveFeed must use the passed-in snapshot (50,000), NOT re-read disk (99,999)!
        assert_eq!(feed.expected["3248404240"].damage, 50_000.0);

        // Replacing expected + session updates both feed.expected and plan.session without losing LiveModel.
        let past = vec![radar_core::history::PastBattle {
            id: "20261219_110000".into(),
            start_secs: 1000,
            end_secs: 1600,
            players: vec![radar_core::history::PastPlayer { account: 1, ship: "3248404240".into(), damage: Some(100_000), won: true }],
        }];
        let session2 = seat::Session::from_battles(&past, &mem_exp2);
        let expected_dmg_r = (100_000.0 / 80_000.0) - 1.0;
        feed.replace_expected(mem_exp2.clone(), session2);
        feed.update(&view);
        assert_eq!(feed.expected["3248404240"].damage, 80_000.0);
        let stat = feed.plan.as_ref().unwrap().session.get(1);
        assert_eq!(stat.n, 1);
        assert!((stat.dmg - expected_dmg_r).abs() < 1e-9);
    }
}
