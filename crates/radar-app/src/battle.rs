//! What the server sends, and what the page makes of it, in Rust: ported from the web UI's types, analysis and
//! format files (the web UI was removed on 2026-12-15; it is in Git history).
use crate::lang::Lang;
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{LazyLock, OnceLock};

thread_local! {
    /// 主播模式 while a page is drawn (`streamer`): None off, else account -> the name the streamer mod gives him.
    static STREAMER: RefCell<Option<HashMap<i64, String>>> = const { RefCell::new(None) };
}

/// are the streamer mod's, as the latest frame has them.
pub fn streamer(m: &Model, on: bool) {
    let names = on.then(|| m.frame.as_ref().map(|f| f.streamer.iter().cloned().collect()).unwrap_or_default());
    STREAMER.set(names);
}

/// `Live::streamer` as logged; a list of another shape (the numbers of 2026-12-17's first build) is none.
fn streamer_names<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<(i64, String)>, D::Error> {
    Ok(serde_json::from_value(serde_json::Value::deserialize(d)?).unwrap_or_default())
}

#[derive(Deserialize, Clone)]
pub struct Ship {
    pub id: String,
    pub name: String,
    pub kind: String,
    /// 0 for a ship the table does not know.
    #[serde(default)]
    pub tier: u8,
    /// A test ship no table has sails as this one (`radar_core::battle::stand_ins`).
    #[serde(default)]
    pub stand_in: Option<String>,
    #[serde(default)]
    pub lesta: bool,
}

#[derive(Deserialize, Clone, Default)]
#[serde(default)]
pub struct RecentMode {
    pub battles: f64,
    pub win_rate: f64,
    pub avg_damage: Option<f64>,
    pub avg_xp: Option<f64>,
}

#[derive(Deserialize, Clone, Default)]
#[serde(default)]
pub struct RecentWindow {
    pub days: u32,
    pub pvp: RecentMode,
    pub pr: Option<f64>,
    pub solo: Option<RecentMode>,
    pub rank: Option<RecentMode>,
    pub club: Option<RecentMode>,
    pub div2: Option<RecentMode>,
    pub div3: Option<RecentMode>,
}

#[derive(Deserialize, Clone, Default)]
#[serde(default)]
pub struct RecentShip {
    pub battles: f64,
    pub win_rate: f64,
    pub avg_damage: f64,
    pub pr: Option<f64>,
}

#[derive(Deserialize, Clone, Copy, Default)]
#[serde(default)]
pub struct ShipModeCombat {
    pub battles: f64,
    pub wins: f64,
    pub damage: f64,
}

#[derive(Deserialize, Clone, Default)]
#[serde(default)]
pub struct ShipModes {
    pub solo: ShipModeCombat,
    pub div2: ShipModeCombat,
    pub div3: ShipModeCombat,
    pub rank: Option<ShipModeCombat>,
}

fn default_seven() -> u32 {
    7
}

#[derive(Deserialize, Clone)]
#[serde(default)]
pub struct Recent {
    #[serde(default = "default_seven")]
    pub days: u32,
    pub battles: f64,
    pub win_rate: f64,
    pub avg_damage: f64,
    pub pr: Option<f64>,
    pub solo: Option<RecentMode>,
    pub rank: Option<RecentMode>,
    pub week: Option<RecentWindow>,
    pub month: Option<RecentWindow>,
    pub ships: HashMap<String, RecentShip>,
}
impl Default for Recent {
    fn default() -> Self {
        Self {
            days: 7,
            battles: 0.0,
            win_rate: 0.0,
            avg_damage: 0.0,
            pr: None,
            solo: None,
            rank: None,
            week: None,
            month: None,
            ships: HashMap::new(),
        }
    }
}

#[derive(Deserialize, Clone)]
pub struct Overall {
    pub battles: f64,
    pub win_rate: f64,
    pub pr: Option<f64>,
    #[serde(default)]
    pub solo_battles: f64,
    pub solo_win_rate: Option<f64>,
    /// Base experience a battle; None from the public API and in battles logged before 2026-12-16.
    #[serde(default)]
    pub avg_xp: Option<f64>,
    #[serde(default)]
    pub div2_battles: Option<f64>,
    #[serde(default)]
    pub div2_win_rate: Option<f64>,
    #[serde(default)]
    pub div3_battles: Option<f64>,
    #[serde(default)]
    pub div3_win_rate: Option<f64>,
}

#[derive(Deserialize, Clone)]
pub struct ShipStats {
    pub battles: f64,
    pub win_rate: Option<f64>,
    pub avg_damage: Option<f64>,
    /// `avg_damage` over the ship's expected damage, raw (missing in logs before 2026-12-18).
    #[serde(default)]
    pub damage_ratio: Option<f64>,
    /// The damage over the server's average for the ship, shrunk towards the account's.
    #[serde(default)]
    pub damage_ratio_adj: Option<f64>,
}

impl ShipStats {
    /// What colours the shown average damage: the raw ratio, the shrunk one for logs that predate it.
    pub fn raw_ratio(&self) -> Option<f64> {
        self.damage_ratio.or(self.damage_ratio_adj)
    }
}

/// What is missing is false: battles logged before 2026-12-12 have `seal_club` and none of the three new marks.
#[derive(Deserialize, Clone, Default)]
#[serde(default)]
pub struct Flags {
    pub novice: bool,
    pub reroll: bool,
    pub low_tier_monster: bool,
    /// 车队组件 since 2026-12-17 (靠车队 before, by another rule).
    pub division_carried: bool,
    pub super_boss: bool,
    pub afk_bot: bool,
}

/// What the local table saw of an account before this battle (radar-core's `seen::Seen`).
#[derive(Deserialize, Clone)]
pub struct Seen {
    pub n: u32,
    /// Mean place by base experience in his team, 0 to 1: small is good.
    pub pct: f64,
    #[serde(default)]
    pub pr: Option<SeenPr>,
}

#[derive(Deserialize, Clone)]
pub struct SeenPr {
    pub estimate: f64,
    pub low: f64,
    pub high: f64,
}

#[derive(Deserialize, Clone)]
pub struct Player {
    #[serde(default)]
    pub pending: Vec<String>,
    pub name: String,
    pub account_id: Option<String>,
    pub is_self: bool,
    pub ship: Ship,
    pub status: String,
    pub error: Option<String>,
    pub karma: Option<i64>,
    pub recent: Option<Recent>,
    pub overall: Option<Overall>,
    pub ship_stats: Option<ShipStats>,
    pub score: Option<f64>,
    pub flags: Flags,
    #[serde(default)]
    pub seen: Option<Seen>,
    /// Ranked battles only: solo and ranked numbers (`radar_core::fetch::ranked`).
    #[serde(default)]
    pub ranked: Option<Ranked>,
    /// On-demand per-ship division modes (fetched on row click via POST /recent7).
    #[serde(default)]
    pub ship_modes: Option<ShipModes>,
}

/// Battles, wins, damage and base experience of one mode.
#[derive(Deserialize, Clone, Copy, Default)]
#[serde(default)]
pub struct RankLine {
    pub battles: f64,
    pub wins: f64,
    pub damage: f64,
    pub xp: f64,
}

impl RankLine {
    pub fn win_rate(&self) -> Option<f64> {
        (self.battles > 0.0).then(|| self.wins * 100.0 / self.battles)
    }
    pub fn avg(&self, total: f64) -> Option<f64> {
        (self.battles > 0.0).then(|| total / self.battles)
    }
}

/// This ship's ranked numbers padded with up to 20 solo battles.
#[derive(Deserialize, Clone, Copy, Default)]
#[serde(default)]
pub struct RankBlend {
    pub win_rate: f64,
    pub damage: f64,
    pub xp: f64,
    pub rank_battles: f64,
    pub solo_battles: f64,
}

#[derive(Deserialize, Clone, Copy, Default)]
#[serde(default)]
pub struct League {
    pub league: u8,
    pub battles: f64,
    pub wins: f64,
}

#[derive(Deserialize, Clone, Default)]
#[serde(default)]
pub struct Season {
    pub name: String,
    pub tier: Option<u8>,
    pub league: Option<u8>,
    pub best_rank: Option<u32>,
    pub battles: f64,
    pub wins: f64,
    pub damage: f64,
}

#[derive(Deserialize, Clone, Default)]
#[serde(default)]
pub struct Ranked {
    pub solo: RankLine,
    pub rank: RankLine,
    pub ship: Option<RankBlend>,
    pub league: Option<League>,
    pub seasons: Vec<Season>,
    /// The ranked numbers on the random battles' scale, mixed with the random ones (`radar_core::fetch::ranked::Equiv`).
    pub eq: Option<RankEquiv>,
}

#[derive(Deserialize, Clone, Copy, Default)]
#[serde(default)]
pub struct RankEquiv {
    pub win_rate: Option<f64>,
    pub pr: Option<f64>,
    pub score: Option<f64>,
    pub ship_win_rate: Option<f64>,
    pub xp: Option<f64>,
}

/// 1 gold, 2 silver, 3 bronze.
pub fn league_name(league: u8) -> &'static str {
    match league {
        1 => "黄金",
        2 => "白银",
        _ => "青铜",
    }
}

/// One season in the opened player: `第9赛季 · 黄金第3段 · 35局 胜率 54.3% · 场均 6.1万`.
pub fn season_line(s: &Season) -> String {
    // parts joined by " · ": the translation takes each on its own
    let mut parts = vec![s.name.clone()];
    match (s.league, s.best_rank) {
        (Some(l), Some(r)) => parts.push(format!("{}第{r}段", league_name(l))),
        (Some(l), None) => parts.push(league_name(l).into()),
        _ => {}
    }
    let rate = if s.battles > 0.0 { format!("{:.1}%", s.wins * 100.0 / s.battles) } else { "–".into() };
    parts.push(format!("{}局 胜率 {rate}", s.battles));
    if s.battles > 0.0 && s.damage > 0.0 {
        parts.push(format!("场均 {}", wan(Some(s.damage / s.battles))));
    }
    parts.join(" · ")
}

#[derive(Deserialize, Clone)]
pub struct Team {
    pub players: Vec<Player>,
    pub avg_score: Option<f64>,
    pub avg_win_rate: Option<f64>,
    pub avg_damage_ratio: Option<f64>,
}

#[derive(Deserialize, Clone)]
pub struct Win {
    pub margin: Option<f64>,
}

#[derive(Deserialize, Clone)]
pub struct Battle {
    pub map: String,
    pub date_time: String,
    pub allies: Team,
    pub enemies: Team,
    pub win: Win,
    #[serde(default)]
    pub pending: Vec<String>,
    #[serde(default)]
    pub imported: bool,
    /// `matchGroup`: "pvp", "ranked".
    #[serde(default)]
    pub mode: String,
}

#[derive(Deserialize, Clone)]
pub struct ShipWeight {
    pub account: i64,
    pub ally: bool,
    pub hp: f64,
    pub seen: bool,
    /// None in an operation, which has no model: worth nothing there.
    #[serde(deserialize_with = "none_is_zero")]
    pub dp: f64,
}

fn none_is_zero<'de, D: serde::Deserializer<'de>>(d: D) -> Result<f64, D::Error> {
    Ok(Option::<f64>::deserialize(d)?.unwrap_or(0.0))
}

#[derive(Deserialize, Clone)]
pub struct ZoneWeight {
    pub zone: usize,
    pub owner: String,
    pub if_ours: Option<f64>,
    pub if_theirs: Option<f64>,
}

#[derive(Deserialize, Clone, Default)]
pub struct PlayerNow {
    pub account: i64,
    pub damage: f64,
    /// Not a lower bound: the user's own, and everyone's once the battle is settled.
    #[serde(default)]
    pub exact: bool,
    pub sunk: Option<f64>,
    pub blame: Option<(f64, f64)>,
    /// Base experience, once the battle is settled, and the median one of those sunk around the same time, for a blamed player.
    pub xp: Option<f64>,
    pub usual_xp: Option<f64>,
    /// Spotting damage, once the battle is settled (clients 15.2 to 15.11).
    pub spot: Option<f64>,
    /// Damage for the ships he sank, on top of `damage`: the blow that sinks a ship comes without a damage record.
    #[serde(default)]
    pub credit: f64,
    /// What he should have dealt by now, as far as this client can see it, and the experience due once the battle is
    /// settled; dealt over due; its band, 0 red .. 7 rainbow.
    pub due: Option<f64>,
    pub due_xp: Option<f64>,
    pub ratio: Option<f64>,
    pub band: Option<u8>,
}

impl PlayerNow {
    pub fn dealt(&self) -> f64 {
        self.damage + if self.exact { 0.0 } else { self.credit }
    }
}

/// What a swing of the win chance is put down to: "sink", "health", "zone", "start" (the pre-battle number giving
/// way to the live one), "m5" (the minute-5 model taking over), "pick" (an Arms Race pick-up, `ally` = ours) or
/// "capture" (a zone's capturer changing, `ally` = ours, None = nobody now).
#[derive(Deserialize, Clone)]
pub struct Cause {
    pub kind: String,
    pub account: Option<i64>,
    pub ally: Option<bool>,
    pub zone: Option<usize>,
    pub owner: Option<String>,
    /// Share of its health the ship had before and after.
    pub hp: Option<(f64, f64)>,
    pub seen: Option<bool>,
}

/// The win chance moved from `p0` to `p1` between two battle seconds.
#[derive(Deserialize, Clone)]
pub struct Swing {
    pub to: f64,
    pub p0: f64,
    pub p1: f64,
    pub causes: Vec<Cause>,
    /// [ours, theirs] at its end.
    pub score: Vec<Option<f64>>,
}

/// The swings a battle is told by: the `most` largest that something on the water caused, oldest first, and how many
/// more there are.
pub fn told(swings: &[Swing], most: usize) -> (Vec<&Swing>, usize) {
    let mut all: Vec<&Swing> = swings.iter().filter(|s| s.causes.first().is_none_or(|c| c.kind != "start")).collect();
    let more = all.len().saturating_sub(most);
    all.sort_by(|a, b| (b.p1 - b.p0).abs().total_cmp(&(a.p1 - a.p0).abs()));
    all.truncate(most);
    all.sort_by(|a, b| a.to.total_cmp(&b.to));
    (all, more)
}

#[derive(Deserialize, Clone)]
pub struct Own {
    pub with: f64,
    pub without: f64,
    pub target: f64,
    pub dealt: f64,
    pub division: bool,
    /// None in a log from before 2026-12-16.
    #[serde(default)]
    pub even: Option<f64>,
    /// Damage to three to one; None in a log from before 2026-12-17.
    #[serde(default)]
    pub sure: Option<f64>,
    /// The user's spotting and potential damage as damage worth as much (0 in a log from before 2026-12-17).
    #[serde(default)]
    pub credit: f64,
}

/// The damage line the user goes for, by the chance now (user, 2026-12-17: "中大劣势及以下显示还要c多少才能五五开";
/// "小劣势，均势，优势显示打多少能稳赢75%胜率"; "如果胜率跳到下一档，自动适用新的进度条"): even odds below 30%, three
/// to one below 75%, and above that it is done.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Goal {
    Even(f64),
    Sure(f64),
    Done,
}
impl Own {
    pub fn goal(&self, chance: Option<f64>) -> Option<Goal> {
        let even = self.even.filter(|_| self.target > 0.0)?;
        match (self.sure, chance) {
            (Some(_), Some(p)) if p >= 0.75 => Some(Goal::Done),
            (Some(sure), Some(p)) if p >= 0.30 && sure > 0.0 => Some(Goal::Sure(sure)),
            // a line cut to 0 (nothing needed) is none to go for; the others still stand
            _ => (even > 0.0).then_some(Goal::Even(even)),
        }
    }
    /// What counts towards the goal: the damage dealt, and the spotting and potential damage worth as much.
    pub fn done(&self) -> f64 {
        self.dealt + self.credit
    }
}

#[derive(Deserialize, Clone)]
pub struct Risk {
    pub ours: f64,
    pub theirs: f64,
    pub after: f64,
}

#[derive(Deserialize, Clone)]
pub struct Alert {
    pub account: i64,
    pub ally: bool,
    pub kind: String,
    pub value: f64,
}

impl Alert {
    /// Why he is listed, and the one number that goes with it; None for a kind this build does not know.
    pub fn says(&self) -> Option<(&'static str, String)> {
        Some(match self.kind.as_str() {
            "kill" => ("连杀", format!("{:.0} 艘", self.value)),
            "burst" => ("爆发", wan(Some(self.value))),
            "hot" => ("超常发挥", format!("{:.1}倍", self.value)),
            "fire" => ("点火", format!("{:.0} 把", self.value)),
            "tank" => ("抗线", wan(Some(self.value))),
            "torpedoed" => ("吃雷", format!("{:.0} 条", self.value)),
            "ap" => ("吃AP", format!("{:.0}%", self.value * 100.0)),
            "focused" => ("被集火", format!("{:.0}%", self.value * 100.0)),
            "one_ship" => ("被打穿", format!("{:.0}%", self.value * 100.0)),
            "sunk_in_one" => ("一波沉", format!("{:.0}%", self.value * 100.0)),
            "hurt" => ("大掉血", format!("{:.0}%", self.value * 100.0)),
            "fired" => ("没输出", format!("命中{:.0}%", self.value * 100.0)),
            _ => return None,
        })
    }
}

impl Live {
    /// `Alert::says` for one of this frame's: whoever a clan battle lists for what has just sunk him is told as sunk,
    /// not by the figure (user, 2026-12-17: "全都要实时+赛后一起报"). A wave keeps the name it was first listed by, so
    /// one that began as a big loss and sank him is told so too.
    pub fn says(&self, a: &Alert) -> Option<(&'static str, String)> {
        let (why, figure) = a.says()?;
        let sunk = matches!(a.kind.as_str(), "torpedoed" | "ap" | "focused" | "one_ship" | "hurt") && self.players.iter().any(|p| p.account == a.account && p.sunk.is_some());
        Some((why, if sunk { "沉了".into() } else { figure }))
    }
}

#[derive(Deserialize, Clone, Default)]
pub struct Live {
    pub sec: Option<f64>,
    pub my_team: Option<usize>,
    pub p: Option<f64>,
    pub risk: Option<Risk>,
    pub score: Vec<Option<f64>>,
    #[serde(default)]
    pub players: Vec<PlayerNow>,
    /// Of the health [the enemy, our side] is known to have lost, the share with an attacker's name on it: the damage
    /// of [our, their] players is that much short.
    #[serde(default)]
    pub named: Vec<Option<f64>>,
    pub own: Option<Own>,
    pub ship_weights: Vec<ShipWeight>,
    pub zone_weights: Vec<ZoneWeight>,
    /// 主播模式: (account, name) of everyone the streamer mod renames; empty until the stream's roster is read, and in
    /// frames logged before 2026-12-17. Frames of the first build logged a number; they read as none.
    #[serde(default, deserialize_with = "streamer_names")]
    pub streamer: Vec<(i64, String)>,
    /// The most pressing first; none in frames logged before 2026-12-12.
    #[serde(default)]
    pub alerts: Vec<Alert>,
    /// the stream's roster is read, and in frames logged before 2026-12-16.
    #[serde(default)]
    pub pulls: Vec<radar_core::live::divisions::PlayerPull>,
    #[serde(default)]
    pub divisions: Vec<radar_core::live::divisions::Division>,
}

#[derive(Deserialize, Clone)]
pub struct Frame {
    pub clock: f64,
    pub live: Live,
}

#[derive(Deserialize, Clone, Copy, PartialEq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    Win,
    Loss,
    Draw,
}

/// One item of `/history`: a battle with how it ended; None until the finished replay has it.
#[derive(Deserialize, Clone)]
pub struct Past {
    pub id: String,
    pub battle: Battle,
    pub result: Option<Outcome>,
    pub duration: Option<f64>,
    #[serde(default)]
    pub account: Option<i64>,
}

impl Past {
    /// What was still pending when the battle was logged will never arrive: "–", not a spinner.
    pub fn settled(mut self) -> Past {
        self.battle.settle();
        self
    }
    pub fn own(&self) -> Option<&Player> {
        let a = &self.battle.allies.players;
        a.iter().find(|p| p.is_self).or(a.first())
    }
}

impl Player {
    pub fn waits(&self, what: &str) -> bool {
        self.pending.iter().any(|p| p == what)
    }

    /// The player's name as it goes beside a ship's, to tell two of the same ship apart (user, 2026-12-12: "船名旁边
    /// 还要小字显示玩家名来区分(长度有上限)不显示公会"): at most 12 columns, a Chinese character taking two. The name
    /// the game gives has no clan tag in it.
    pub fn short_name(&self) -> String {
        let name = self.shown_name();
        let wide = |c: char| if c >= '\u{2e80}' { 2 } else { 1 };
        if name.chars().map(wide).sum::<usize>() <= 12 {
            return name;
        }
        let mut room = 11; // the twelfth column is the …
        let kept: String = name.chars().take_while(|c| room >= wide(*c) && { room -= wide(*c); true }).collect();
        kept + "…"
    }

    /// The name as drawn: under 主播模式 (`streamer`) as the streamer mod shows it, `Player_007`, and `Player_???` for
    /// anyone but the game's bots until the stream's roster tells the names; the real name otherwise. The user is
    /// renamed too when the mod renames him (without TTaroModUtils), and keeps his name till then.
    pub fn shown_name(&self) -> String {
        STREAMER.with_borrow(|s| {
            let Some(names) = s.as_ref().filter(|_| self.status != "bot") else { return self.name.clone() };
            // Already renamed in tempArenaInfo.json by the in-game StreamerMode mod (`Player_000`): keep the exact
            // in-game label directly so it never flashes `Player_???` or drifts from the client's numbering.
            if self.name.strip_prefix("Player_").is_some_and(|n| n.len() == 3 && n.bytes().all(|b| b.is_ascii_digit())) {
                return self.name.clone();
            }
            let hidden = || if self.is_self { self.name.clone() } else { "Player_???".into() };
            if names.is_empty() {
                return hidden();
            }
            // Decoder::streamer() only lists players to rename; excluded ones (self/divmate/clanmate/friend) keep their name,
            // while a player whose account id is unknown cannot be matched and stays hidden (audit a02-3).
            let Some(account) = self.account_id.as_deref().and_then(|a| a.parse::<i64>().ok()) else { return hidden() };
            names.get(&account).cloned().unwrap_or_else(|| self.name.clone())
        })
    }

    /// Game AI bots and likely AFK farming bots alike.
    pub fn is_bot(&self) -> bool {
        self.status == "bot" || self.flags.afk_bot
    }

    /// In the window's language, or the English name when `zh` (设置's local names) is off.
    pub fn ship_name(&self, zh: bool) -> &str {
        local_ship_name_for(&self.ship.id, zh, self.ship.lesta).unwrap_or(&self.ship.name)
    }

    /// The one figure shown for a player: DD and CV are judged on win rate, BB and CA on damage.
    pub fn key_figure(&self) -> String {
        match &self.ship_stats {
            Some(s) if s.battles > 0.0 => match self.ship.kind.as_str() {
                "Destroyer" | "AirCarrier" => format!("胜率 {}", pct(s.win_rate, 0)),
                _ => format!("场均 {}", wan(s.avg_damage)),
            },
            _ => "没开过".into(),
        }
    }

    /// What the local table has seen of a hidden profile; None for anyone else or one never seen.
    pub fn seen_text(&self, short: bool) -> Option<String> {
        let s = (self.status == "hidden").then_some(self.seen.as_ref()?)?;
        let (side, p) = if s.pct <= 0.5 { ("前", s.pct) } else { ("后", 1.0 - s.pct) };
        let pct = (p * 100.0).round().max(1.0) as u32;
        // to tens: the band is hundreds wide
        let tens = |v: f64| int(Some((v / 10.0).round() * 10.0));
        Some(match (&s.pr, short) {
            (Some(pr), true) => format!("约{}", tens(pr.estimate)),
            // the side written out: a template cannot split two figures with nothing between them (lang.rs)
            (None, true) if side == "前" => format!("见{}局 前{pct}%", s.n),
            (None, true) => format!("见{}局 后{pct}%", s.n),
            // the estimate first: a narrow pane cuts the end of the line
            (Some(pr), false) => format!("预估 PR {}({}–{}) · 见过 {} 局 · 队内经验{side} {pct}%", tens(pr.estimate), tens(pr.low), tens(pr.high), s.n),
            (None, false) => format!("见过 {} 局 · 队内经验{side} {pct}%", s.n),
        })
    }
}

impl Battle {
    pub fn everyone(&self) -> impl Iterator<Item = &Player> {
        self.allies.players.iter().chain(&self.enemies.players)
    }
    /// A battle of the past: nothing is asked for any more, so nothing waits.
    fn settle(&mut self) {
        self.pending.clear();
        for p in self.allies.players.iter_mut().chain(&mut self.enemies.players) {
            p.pending.clear();
        }
    }
    pub fn waits(&self, what: &str) -> bool {
        self.pending.iter().any(|p| p == what)
    }
    pub fn player(&self, account: i64) -> Option<&Player> {
        self.everyone().find(|p| p.account_id.as_deref() == Some(account.to_string().as_str()))
    }
    /// What the history knows the battle by: "13.12.2026 21:58:11" -> "20261213_215811".
    pub fn id(&self) -> Option<String> {
        let d: Vec<&str> = self.date_time.split(['.', ' ', ':']).collect();
        (d.len() == 6).then(|| format!("{}{}{}_{}{}{}", d[2], d[1], d[0], d[3], d[4], d[5]))
    }
}

/// Ship name table parsed on first access so unused languages stay unparsed.
struct ShipTable {
    json: &'static str,
    map: OnceLock<HashMap<String, String>>,
}
impl ShipTable {
    const fn new(json: &'static str) -> Self {
        Self { json, map: OnceLock::new() }
    }
    fn get(&self) -> &HashMap<String, String> {
        self.map.get_or_init(|| serde_json::from_str(self.json).unwrap_or_default())
    }
}

/// The Chinese name of a ship id, from the game's zh_sg language pack.
static ZH: ShipTable = ShipTable::new(include_str!("../../../ui/fixtures/ship-names-zh.json"));
static JA: ShipTable = ShipTable::new(include_str!("../../../ui/fixtures/ship-names-ja.json"));
static TW: ShipTable = ShipTable::new(include_str!("../../../ui/fixtures/ship-names-tw.json"));
static HANT: ShipTable = ShipTable::new(include_str!("../../../ui/fixtures/ship-names-hant.json"));
static LESTA_ZH: ShipTable = ShipTable::new(include_str!("../../../ui/fixtures/ship-names-lesta-zh.json"));
static LESTA_TW: ShipTable = ShipTable::new(include_str!("../../../ui/fixtures/ship-names-lesta-tw.json"));
static LESTA_JA: ShipTable = ShipTable::new(include_str!("../../../ui/fixtures/ship-names-lesta-ja.json"));
static LESTA_HANT: ShipTable = ShipTable::new(include_str!("../../../ui/fixtures/ship-names-lesta-hant.json"));

/// A Japanese or Traditional Chinese ship's name: said as it is in a sentence of either language.
/// Only loads the tables for the current thread's language (`Ja` or `Tw`); falls back to all six for `Zh`/`En`.
pub fn is_ship_name(s: &str) -> bool {
    match crate::lang::now() {
        Lang::Ja => {
            static JA_NAMES: OnceLock<std::collections::HashSet<&'static str>> = OnceLock::new();
            let names = JA_NAMES.get_or_init(|| [&JA, &LESTA_JA].into_iter().flat_map(|t| t.get().values()).map(String::as_str).collect());
            names.contains(s)
        }
        Lang::Tw => {
            static TW_NAMES: OnceLock<std::collections::HashSet<&'static str>> = OnceLock::new();
            let names = TW_NAMES.get_or_init(|| [&TW, &HANT, &LESTA_TW, &LESTA_HANT].into_iter().flat_map(|t| t.get().values()).map(String::as_str).collect());
            names.contains(s)
        }
        Lang::Zh | Lang::En => {
            static ALL_NAMES: OnceLock<std::collections::HashSet<&'static str>> = OnceLock::new();
            let names = ALL_NAMES.get_or_init(|| [&JA, &TW, &HANT, &LESTA_JA, &LESTA_TW, &LESTA_HANT].into_iter().flat_map(|t| t.get().values()).map(String::as_str).collect());
            names.contains(s)
        }
    }
}

/// A ship's name in the window's language (the game's zh_sg, zh_sg converted to Traditional, ja, or zh_tw pack);
/// None in an English window, when `local` is off (except Traditional Chinese, which falls back to `zh_tw`), or for
/// a ship the pack lacks: the English name then.
/// For a ship of Lesta's battles (`lesta`): Lesta's name tables first (they hold its own
/// ships and the ones it names otherwise), WG's for the rest.
pub fn local_ship_name_for(id: &str, local: bool, lesta: bool) -> Option<&'static str> {
    let pick = |wg: &'static ShipTable, ru: &'static ShipTable| lesta.then(|| ru.get().get(id)).flatten().or_else(|| wg.get().get(id)).map(String::as_str);
    match crate::lang::now() {
        Lang::Tw if local => pick(&HANT, &LESTA_HANT),
        Lang::Tw => pick(&TW, &LESTA_TW),
        _ if !local => None,
        Lang::Zh => pick(&ZH, &LESTA_ZH),
        Lang::Ja => pick(&JA, &LESTA_JA),
        Lang::En => None,
    }
}

/// Which of a map's three names 设置 picks: the ASIA client's Chinese, the China server's, English.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Maps {
    #[default]
    Asia,
    China,
    English,
}
impl Maps {
    /// In the order 设置 lists them.
    pub const ALL: [(Maps, &'static str); 3] = [(Maps::Asia, "亚服中文"), (Maps::China, "国服"), (Maps::English, "英文")];
}
/// plain letters.
static MAP_NAMES: LazyLock<HashMap<String, [String; 4]>> = LazyLock::new(|| serde_json::from_str(include_str!("../assets/map-names.json")).unwrap_or_default());

/// A map's Japanese name, said as it is (`lang`): its kana and kanji are not Chinese left untranslated.
pub fn is_map_name(s: &str) -> bool {
    static NAMES: LazyLock<std::collections::HashSet<&'static str>> = LazyLock::new(|| MAP_NAMES.values().map(|n| n[3].as_str()).collect());
    NAMES.contains(s)
}

pub fn map_name(map: &str, which: Maps) -> String {
    let plain = || map.trim_start_matches(|c: char| c.is_ascii_digit()).trim_start_matches('_').replace('_', " ");
    // an English window has English names, as the Traditional client does; a Japanese one Japanese unless English
    // is picked
    let at = match (crate::lang::now(), which) {
        (Lang::En | Lang::Tw, _) | (Lang::Ja, Maps::English) => 2,
        (Lang::Ja, _) => 3,
        (Lang::Zh, w) => w as usize,
    };
    MAP_NAMES.get(&map.to_lowercase()).map_or_else(plain, |n| n[at].clone())
}

pub fn kind_zh(kind: &str) -> &str {
    KINDS.iter().find(|k| k.0 == kind).map_or(kind, |k| k.1)
}
/// In the order the page lists them.
const KINDS: [(&str, &str); 6] = [("AirCarrier", "航母"), ("Battleship", "战列"), ("Cruiser", "巡洋"), ("Destroyer", "驱逐"), ("Submarine", "潜艇"), ("Unknown", "未知")];

// ---------- numbers as text ----------

fn or_dash(v: Option<f64>, f: impl Fn(f64) -> String) -> String {
    v.map_or("–".into(), f)
}
pub fn int(v: Option<f64>) -> String {
    or_dash(v, |v| {
        let digits = format!("{:.0}", (v + 0.5).floor());
        digits.as_bytes().rchunks(3).rev().map(String::from_utf8_lossy).collect::<Vec<_>>().join(",")
    })
}
pub fn pct(v: Option<f64>, digits: usize) -> String {
    or_dash(v, |v| format!("{v:.digits$}%"))
}
/// Damage: 12.3万 in Simplified Chinese, 12.3萬 in Traditional Chinese, and 123k in non-Chinese languages (En/Ja).
pub fn wan(v: Option<f64>) -> String {
    or_dash(v, |v| match crate::lang::now() {
        Lang::En | Lang::Ja => format!("{:.0}k", v / 1e3),
        Lang::Tw => format!("{:.1}萬", v / 1e4),
        Lang::Zh => format!("{:.1}万", v / 1e4),
    })
}
/// A win-chance change (0..1) in percentage points, signed.
pub fn pp(d: f64, digits: usize) -> String {
    format!("{}{:.digits$}%", if d < 0.0 { "−" } else { "+" }, (d * 100.0).abs())
}
pub fn mmss(sec: f64) -> String {
    format!("{}:{:02}", sec as u32 / 60, sec as u32 % 60)
}

// ---------- analysis ----------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Side {
    Ally,
    Enemy,
    Even,
}

/// WG偏心率: the pre-battle chance without the user and his division, 50 % as 0 and ±100 % at the two ends.
pub fn lean(without: Option<f64>) -> String {
    or_dash(without, |w| {
        let v = ((w - 0.5) * 200.0).round();
        if v == 0.0 { "0%".into() } else { pp(v / 100.0, 0) }
    })
}

/// A win chance in words, eleven bands (user, 2026-12-13): 45-55 even, then to 60, 70, 80 and 90 on either side, and
/// settled beyond. The opening passes the chance without the user's division: a WG偏心率 of ±10, 20, 40, 60, 80 %.
pub fn verdict(p: Option<f64>) -> (&'static str, Side) {
    let Some(p) = p else { return ("暂无预判", Side::Even) };
    let (up, sure) = (p >= 0.5, p.max(1.0 - p));
    let word = |ours, theirs| if up { (ours, Side::Ally) } else { (theirs, Side::Enemy) };
    match sure {
        s if s < 0.55 => ("胶着", Side::Even),
        s if s < 0.6 => word("微优", "微劣"),
        s if s < 0.7 => word("小优", "小劣"),
        s if s < 0.8 => word("顺风", "逆风"),
        s if s < 0.9 => word("大优", "大劣"),
        _ => word("胜券在握", "大势已去"),
    }
}

/// Top and bottom of the enemy's rated humans, which never overlap: the top takes at most half of them.
pub fn threats_and_soft(b: &Battle) -> (Vec<&Player>, Vec<&Player>) {
    let e = rated(&b.enemies);
    let top = e.len().div_ceil(2).min(3);
    (e[..top].to_vec(), e[top..].iter().rev().take(2).copied().collect())
}
fn rated(t: &Team) -> Vec<&Player> {
    let mut v: Vec<_> = t.players.iter().filter(|p| p.score.is_some() && !p.is_bot()).collect();
    v.sort_by(|a, b| b.score.unwrap_or(0.0).total_cmp(&a.score.unwrap_or(0.0)));
    v
}

/// Average score per ship class, ours and theirs, for the classes in this battle.
pub fn classes(b: &Battle) -> Vec<(&'static str, Option<f64>, Option<f64>)> {
    let mean = |t: &Team, kind: &str| {
        let v: Vec<f64> = rated(t).iter().filter(|p| p.ship.kind == kind).filter_map(|p| p.score).collect();
        (!v.is_empty()).then(|| v.iter().sum::<f64>() / v.len() as f64)
    };
    KINDS.iter().filter(|k| b.everyone().any(|p| p.ship.kind == k.0)).map(|k| (k.1, mean(&b.allies, k.0), mean(&b.enemies, k.0))).collect()
}

/// The two ships of one side whose sinking would move our win chance most.
pub fn top2(weights: &[ShipWeight], ally: bool) -> Vec<&ShipWeight> {
    let mut v: Vec<_> = weights.iter().filter(|w| w.ally == ally).collect();
    v.sort_by(|a, b| b.dp.abs().total_cmp(&a.dp.abs()));
    v.truncate(2);
    v
}

#[derive(Deserialize, Clone, Default, Debug, PartialEq)]
#[serde(default)]
pub struct JointDisplay {
    pub rev: u64,
    pub active: bool,
    pub lib_id: String,
    pub p: Option<f64>,
    pub opening: Option<f64>,
    pub five: Option<f64>,
    pub has_credit: bool,
    pub curve: Vec<(i32, u32, f64)>,
    pub damage_est: Vec<(i64, i32)>,
    pub d19_stop: Option<String>,
}

/// One battle as it stands: the newest `/battle`, and what is kept of the live frames.
#[derive(Default)]
pub struct Model {
    pub battle: Option<Battle>,
    /// The newest frame with a win chance: the game stops sending it at the end.
    pub frame: Option<Live>,
    /// What every player has done: a settled battle has one more frame after the end, with the real damage.
    pub did: Vec<PlayerNow>,
    /// `Live::named` of the frame `did` is from; empty once the battle is settled.
    pub named: Vec<Option<f64>>,
    /// Where the win chance swung so far, and why.
    pub swings: Vec<Swing>,
    pub ended: bool,
    /// (battle second, our win chance)
    pub curve: Vec<(f64, f64)>,
    /// The chance of the last frame with `own` before 2:00: 开局预判 of the live battle.
    pub pre: Option<f64>,
    pub clock: f64,
    /// Of a battle from the history: how it ended and how long it took. None = the live one.
    pub past: Option<(Option<Outcome>, Option<f64>)>,
    /// Of a battle from the history: its line in /recent, once that is known.
    pub brief: Option<crate::recent::Brief>,
    /// Of a battle that is over: what it is told by, once the server has worked it out.
    pub review: Option<crate::review::Review>,
    /// Display-only J04 + D19 overlay; never modifies `p()`, `forecast()`, `pre`, `curve`, or `PlayerNow::dealt()`.
    pub joint: Option<JointDisplay>,
}

impl Model {
    /// The curve and what the players did come separately.
    pub fn of_past(p: &Past) -> Model {
        Model { battle: Some(p.battle.clone()), past: Some((p.result, p.duration)), ..Default::default() }
    }

    pub fn add(&mut self, f: Frame) {
        if !f.live.players.is_empty() {
            self.did.clone_from(&f.live.players);
            self.named.clone_from(&f.live.named);
        }
        self.clock = f.clock;
        self.ended = f.live.p.is_none() && self.frame.is_some();
        if let Some(p) = f.live.p {
            // the same frame /recent takes 开局预判 from (recent::log::facts): the last before 2:00 with the roster read
            if f.live.own.is_some() && f.live.sec.is_none_or(|s| s < 120.0) {
                self.pre = Some(p);
            }
            self.curve.extend(f.live.sec.map(|sec| (sec, p)));
            self.frame = Some(f.live);
        }
    }

    pub fn p(&self) -> Option<f64> {
        self.frame.as_ref().and_then(|f| f.p).or_else(|| self.forecast())
    }

    /// 开局预判 (user, 2026-12-15: one number wherever it is shown): the chance before 2:00 once the roster is read;
    /// of a battle from the history, what its line in /recent says. Until then the margin made before the roster.
    pub fn forecast(&self) -> Option<f64> {
        let logged = if self.past.is_some() { self.brief.as_ref().and_then(|b| b.margin) } else { self.pre };
        logged.or_else(|| self.battle.as_ref()?.win.margin)
    }

    /// The live frame once its weights say something: for the first two minutes they are all 0.
    pub fn weighed(&self) -> Option<&Live> {
        self.frame.as_ref().filter(|f| !self.ended && f.sec.unwrap_or(0.0) >= 120.0)
    }

    /// Display-only headline win probability: uses J04 when active and enabled, keeping `p()` intact for goal/risk thresholds.
    #[cfg(test)]
    pub fn display_p(&self) -> Option<f64> {
        self.display_p_for(true)
    }

    /// Display-only headline win probability parameterized by `use_j04` so users can toggle back to legacy win-rate.
    pub fn display_p_for(&self, use_j04: bool) -> Option<f64> {
        if use_j04
            && self.past.is_none()
            && let Some(j) = self.joint.as_ref().filter(|j| j.active)
        {
            return j.p.or(j.opening).or_else(|| self.p());
        }
        self.p()
    }

    /// Display-only opening forecast: uses J04 opening expert when active and enabled, keeping `forecast()` intact.
    #[cfg(test)]
    pub fn display_forecast(&self) -> Option<f64> {
        self.display_forecast_for(true)
    }

    /// Display-only opening forecast parameterized by `use_j04`.
    pub fn display_forecast_for(&self, use_j04: bool) -> Option<f64> {
        if use_j04
            && self.past.is_none()
            && let Some(op) = self.joint.as_ref().filter(|j| j.active).and_then(|j| j.opening)
        {
            return Some(op);
        }
        self.forecast()
    }

    /// Display-only curve for live battles parameterized by `use_j04`.
    pub fn display_curve_for(&self, use_j04: bool) -> Vec<(f64, f64)> {
        if use_j04
            && self.past.is_none()
            && let Some(j) = self.joint.as_ref().filter(|j| j.active && !j.curve.is_empty())
        {
            return j.curve.iter().map(|&(s, _, p)| (f64::from(s), p)).collect();
        }
        self.curve.clone()
    }

    /// Display-only D19 positive damage estimate for a unique non-zero `account`.
    pub fn damage_est(&self, account: i64) -> Option<i32> {
        if self.past.is_some() || self.ended || account <= 0 {
            return None;
        }
        let j = self.joint.as_ref()?;
        if !j.active || j.d19_stop.is_some() {
            return None;
        }
        j.damage_est
            .iter()
            .find(|&&(acc, _)| acc == account)
            .map(|&(_, pts)| pts)
            .filter(|&pts| pts > 0)
    }
}

/// 录像回放 (实验): a whole battle from its log, and the second on show.
pub struct Playback {
    pub battle: Battle,
    pub frames: Vec<Frame>,
    /// Every swing of the battle, and the whole curve.
    pub swings: Vec<Swing>,
    pub curve: Vec<(f64, f64)>,
    pub end: f64,
    pub at: f64,
}

impl Playback {
    /// From a log as live-log keeps it (the battle on its first line, then the frames) and its swings; it opens at the
    /// first swing after the opening minutes, or at the end.
    pub fn of_log(log: &[u8], swings: Vec<Swing>) -> Option<Playback> {
        let mut lines = log.split(|b| *b == b'\n');
        let mut first: serde_json::Value = serde_json::from_slice(lines.next()?).ok()?;
        let mut battle: Battle = serde_json::from_value(first.get_mut("battle")?.take()).ok()?;
        battle.settle();
        let frames: Vec<Frame> = lines.filter_map(|l| serde_json::from_slice(l).ok()).collect();
        let curve: Vec<(f64, f64)> = frames.iter().filter_map(|f| Some((f.live.sec?, f.live.p?))).collect();
        let end = frames.iter().filter_map(|f| f.live.sec).fold(0.0, f64::max);
        let at = swings.iter().map(|s| s.to).find(|t| *t >= 120.0).unwrap_or(end);
        Some(Playback { battle, frames, swings, curve, end, at })
    }

    /// The battle as the window showed it live at `at`.
    pub fn model(&self) -> Model {
        let mut m = Model { battle: Some(self.battle.clone()), ..Default::default() };
        // a frame without a second (the settled one after the end) is passed only once the whole battle is on show
        self.frames.iter().take_while(|f| f.live.sec.is_none_or(|s| s <= self.at)).for_each(|f| m.add(f.clone()));
        m.swings = self.swings.iter().filter(|s| s.to <= self.at).cloned().collect();
        m
    }

    /// The swing on show: the last one up to `at`.
    pub fn current(&self) -> Option<usize> {
        self.swings.iter().rposition(|s| s.to <= self.at)
    }
}

/// One point per 5 s is enough for a 230px line; the newest one always stays.
pub fn thin(curve: &[(f64, f64)]) -> Vec<(f64, f64)> {
    let mut last = -5.0;
    let keep = |(i, (sec, _)): &(usize, &(f64, f64))| {
        let keep = *sec >= last + 5.0 || *i == curve.len() - 1;
        if keep {
            last = *sec;
        }
        keep
    };
    curve.iter().enumerate().filter(keep).map(|(_, p)| *p).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn traditional_ship_name_switches_between_hant_and_tw() {
        crate::lang::set(Lang::Tw);
        // non-Chinese ships: OpenCC s2t converted names when on, zh_tw English names when off
        assert_eq!(local_ship_name_for("4074714928", true, false), Some("施里芬"));
        assert_eq!(local_ship_name_for("4074714928", false, false), Some("Schlieffen"));
        assert_eq!(local_ship_name_for("4181669616", true, false), Some("維托里奧·維內托"));
        assert_eq!(local_ship_name_for("4181669616", false, false), Some("Vittorio Veneto"));
        assert_eq!(local_ship_name_for("4074714832", true, false), Some("豐後"));
        assert_eq!(local_ship_name_for("4074714832", false, false), Some("Bungo"));
        // Chinese ship: kept in Traditional characters either way
        assert_eq!(local_ship_name_for("4185797840", true, false), Some("瀋陽"));
        assert_eq!(local_ship_name_for("4185797840", false, false), Some("瀋陽"));
        assert!(is_ship_name("維托里奧·維內托"));
        assert_eq!(crate::lang::t("敌方 維托里奧·維內托 血量 80%→10%(刚点亮)"), "敵方 維托里奧·維內托 血量 80%→10%(剛點亮)");
        // one id, two ships: WG's Rodina Golden, Lesta's Nesokrushimy; and a ship only Lesta has, Veles, converted too
        assert_eq!([local_ship_name_for("3340711376", true, false), local_ship_name_for("3340711376", true, true)], [Some("金色故土"), Some("不破")]);
        assert_eq!(local_ship_name_for("3257808336", true, true), Some("維列斯"));
        assert_eq!(local_ship_name_for("3257808336", true, false), None);
        // Lesta's table names only what it names otherwise: the rest is WG's
        assert_eq!(local_ship_name_for("3248404240", true, true), Some("國土")); // Statenland
        crate::lang::set(Lang::Zh);
        assert_eq!([local_ship_name_for("3340711376", true, false), local_ship_name_for("3340711376", true, true)], [Some("金色故土"), Some("不破")]);
    }

    /// An operation has no model: its frames carry no worth for the ships (`radar-cli watch` on an operation replay,
    /// 2026-12-18), and a frame that did not read was no frame, the damage standing still all battle.
    #[test]
    fn a_frame_without_the_ships_worth_still_reads() {
        let line = r#"{"clock":300.5,"live":{"sec":280,"my_team":0,"p":null,"risk":null,"score":[null,null],"own":null,"zone_weights":[],
            "players":[{"account":-3155687842,"band":null,"blame":null,"credit":0,"damage":0,"due":null,"exact":false,"ratio":null,"sunk":null}],
            "ship_weights":[{"account":2009716432,"ally":true,"dp":null,"hp":0.53,"per_bar":null,"seen":true,"ship":3434526416}]}}"#;
        let f: Frame = serde_json::from_str(line).unwrap();
        assert_eq!((f.live.ship_weights[0].dp, f.live.players[0].account), (0.0, -3155687842));
    }

    #[test]
    fn lazy_single_language_ship_tables_and_missing_ids() {
        let tbl = ShipTable::new(r#"{"123":"TestShip"}"#);
        assert!(tbl.map.get().is_none());
        assert_eq!(tbl.get().get("123").map(String::as_str), Some("TestShip"));
        assert!(tbl.map.get().is_some());
        assert_eq!(tbl.get().get("999"), None);

        for (lang, local, expected) in [
            (Lang::Zh, true, Some("丰后")),
            (Lang::Ja, true, Some("豊後")),
            (Lang::Tw, true, Some("豐後")),
            (Lang::Tw, false, Some("Bungo")),
            (Lang::En, true, None),
            (Lang::Zh, false, None),
            (Lang::Ja, false, None),
        ] {
            crate::lang::set(lang);
            assert_eq!(local_ship_name_for("4074714832", local, false), expected);
            assert_eq!(local_ship_name_for("0", local, false), None);
            assert_eq!(local_ship_name_for("0", local, true), None);
            assert!(!is_ship_name("不存在的船"));
        }
        crate::lang::set(Lang::Ja);
        assert!(is_ship_name("五ヶ瀬"));
        crate::lang::set(Lang::Zh);
    }
}
