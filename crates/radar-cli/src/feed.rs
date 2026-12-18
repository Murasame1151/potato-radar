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

impl LiveFeed {
    pub(crate) fn streamer(&mut self, rule: radar_core::streamer::Rule) {
        self.follower.decoder.streamer_rule = rule;
    }

    pub(crate) fn open(arena: &arena::Arena, view: &battle::BattleView, models: &Path, stream: Option<&Path>, expected: &Path, plan: Option<(Plans, seat::Session, Option<PathBuf>)>) -> Result<Self> {
        let mut model = live::LiveModel::new()?;
        // bound to the battle as its log's first line keeps it; a stream we follow is live, bytes handed over are a replay
        let stakes = Stakes::open(seal::identity(&serde_json::to_value(view)?), if stream.is_some() { Origin::Live } else { Origin::ImportedReplay });
        // without definitions for this client version there is no live estimate; the pre-battle numbers do not need them
        let defs = live::Defs::load(&models.join("defs"), arena.client_version_from_xml.as_deref().context("阵容文件里没有 clientVersionFromXml")?)?;
        // side being one division to the game, nothing is said of what rests on whom
        let (clan, read) = (win::clan(view), win::alike(view));
        let places = clan || view.mode == "ranked";
        let (view, plan) = (&*read, plan.filter(|_| !clan));
        if clan {
            // the logs lie beside the expected values, in the data folder
            model.alike(radar_core::history::clan_usual(&expected.with_file_name("live-log")));
        }
        let players = win::players(view);
        // std opens with FILE_SHARE_READ | WRITE | DELETE on Windows, so the game's writes and its clean-up never fail on us
        let file = stream.map(|s| std::fs::File::open(s).with_context(|| format!("打不开 {}", s.display()))).transpose()?;
        if let Some(stream) = stream {
            eprintln!("跟随 {}（客户端 {}）", stream.display(), defs.version);
        }
        let expected = expected::cached(expected).unwrap_or_default();
        let seats = live::due::seats(&serde_json::to_value(view)?, &expected);
        let who = live::alerts::seats(view, &expected);
        model.players(&players, &seats, &who)?;
        let plan = plan.and_then(|(plans, session, personal)| {
            model.plan(plans.mode, personal.is_some()).then(|| {
                model.plan_view(seat::plan_view(view, &session));
                PlanFeed { mode: plans.mode, session, personal: personal.map(|d| (d, None)) }
            })
        });
        let mut follower = live::Follower::new(live::Decoder::new(defs));
        // a followed temp file has Lesta's numbers; bytes handed over come from `replay::read`, which has renumbered them
        follower.lesta = stream.is_some() && arena.client_version_from_xml.as_deref().is_some_and(live::lesta::is_client);
        Ok(Self { model, players, divisions: HashMap::new(), expected, seats, who, follower, file, read: 0, buf: Vec::new(), plan, stakes, places })
    }

    /// The full mode's inputs have come in; `missing` pieces were still missing after every try: this battle's minute 5
    /// is then worked out by the no-request model.
    pub(crate) fn full(&mut self, inputs: seat::FullInputs, missing: usize) {
        if self.plan.is_some() {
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
        let sec = dec.snapshot().filter(|s| s.stage == Some(0)).and_then(|s| Some((s.duration? - s.left?) as f64));
        let at_m5 = !self.model.m5_done() && sec.is_some_and(|s| s >= plan_a::M5_S);
        if let Some(me) = me.filter(|me| *had != Some(*me) || at_m5) {
            self.model.personal(Some(personal::load(&personal::file(data, me), plan.mode.hyper())));
            *had = Some(me);
        }
    }

    /// What the module tells about the battle, in the log.
    fn tell(&self, events: &[Event]) {
        let mode = self.plan.as_ref().map(|p| p.mode);
        for e in events {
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
            eprintln!("名单读到了，{} 人在队里", self.divisions.values().filter(|d| **d).count());
        }
        self.adapters();
        let (mut live, events) = self.model.estimate(&self.follower.decoder, &self.follower.snaps)?;
        self.tell(&events);
        live.alerts = self.model.alerts(&self.follower.decoder, &self.follower.snaps, &self.follower.sights)?;
        if self.places {
            live.places = self.follower.decoder.places();
        }
        let mut line = serde_json::json!({ "clock": self.follower.clock, "live": live });
        crate::one_battle::sanitize_live(&mut line);
        self.stake(&mut line);
        Ok(Poll::Line(line))
    }

    /// The line as it is about to be logged goes into the stakes, read back from its text as the log will be.
    fn stake(&mut self, line: &mut serde_json::Value) {
        let Some(stakes) = &mut self.stakes else { return };
        match stakes.frame(&seal::logged_frame(&serde_json::from_str(&line.to_string()).unwrap_or_default())) {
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
