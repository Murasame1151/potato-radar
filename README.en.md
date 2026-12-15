<p align="center"><img src="crates/radar-app/icons/icon.svg" width="128" alt="Haihou Tongjian icon"></p>

# Haihou Tongjian (海猴通鉴)

[中文](README.md) | **English**

A Windows desktop stats radar I wrote for World of Warships random battles. When a match loads, it pulls both teams' stats, tracks live win probability as the fight unfolds, flags who to focus fire or keep alive, and puts together a post-game breakdown from the replay once the match ends.

**Heads up:** the app UI is Chinese only. Ship names and map names can be switched to English in Settings (设置); everything else on screen uses the Chinese labels shown in parentheses below.

**[Download the latest release](https://github.com/Simohara/potato-radar/releases/latest)** (Windows 10 / 11 x64, standalone `radar-app.exe` around 14 MB, or `potato-radar-<version>-windows-x64.zip` around 6 MB, no installer).

Make sure replays are enabled in-game, leave `radar-app.exe` on a second monitor or tucked in a corner, and the lineup appears automatically when you load into a match.

![Roster tab: live win probability and trend line on the left, both teams on the right, with one player expanded to show ship and account stats](screenshots/roster-1000-native.png)

*Player names, account IDs, and clan tags in all screenshots are made up.*

## How to use it during a match

### Loading in (first 2 minutes): reading the hand

Once a match loads, both rosters appear and stats fill in row by row. Anyone you ran into in the past 7 days loads from local cache first and refreshes in the background once the battle gets going.

For the first two minutes, the big number on the left is Matchmaking Edge (分房优劣), not your win chance. It swaps you (and your division) for average players in the same ships to show whether the MM blessed you or screwed you. Zero is dead even, running up to +100% favorable (顺风) or down to -100% uphill (逆风), across 11 labels from Toss-up (胶着) through Slight (微优 / 微劣), Mild (小优 / 小劣), Favorable / Uphill (顺风 / 逆风), Heavy (大优 / 大劣), to Won / Lost (胜局已定 / 败局已定).

Right underneath is Pre-Battle Win Rate (赛前胜率, labeled 开局预判 on the Data and History tabs), which puts you and your div back in. Say the enemy team loads in with three unicums, MM sits at -30%, and your pre-battle win rate is 52%: you know before the countdown finishes that the match is on your shoulders (我得C / 车队得C), so do not expect random teammates to carry it for you.

Next to each ship in Roster (阵容) is a player score centered around 1150 (orange = weak, black = average, green = good, purple = unicum). It leans heavily on average damage in that ship and only uses win rate as a sanity check, since win rate swings with luck while damage is harder to fake. Click any row to see three layers: this match, this ship (ignore tiny sample sizes), and the full account including PR, solo win rate (without div padding), karma (display only, never scored), and recent 7-day stats (both karma and recent stats can be turned off in Settings).

Before reading raw scores, check the flags. Suspected AFK bots show AFK (挂机) right in the score column and WG bots show AI (人机); whichever side has more is basically playing shorthanded. Expanding a player shows tags: Novice (新手, too few games for stats to mean much), Reroll (转生, low battle count with strong tier 5+ PR and win rate, so do not treat them like a newcomer at tier 7 and below), Low-Tier Sealclubber (低级炸鱼怪, appears in tier 8+ games when their stats come mostly from sealclubbing at tier 5 and below, marked `(虚高)` next to PR and win rate), and Div-Carried (靠车队).

Hidden profiles happen a lot. If the radar has seen that player in your local random battles before, it shows a grey estimated PR like `约1,180`, with an expected range and games-seen count when expanded. After only one or two games that guess is very rough, so treat it as a hint only; it never goes into the win rate.

While the timer counts down, glance at Focus (重点) for the enemy's main Threats (硬茬) and Soft Targets (突破口), and Data (数据) for per-class averages (if the enemy BBs are all potatoes, you know which flank is softer) plus how much win probability each Cap (占点) is worth to take or lose.

### After 2 minutes: live flow and targets

At the 2-minute mark, the big number switches to live win probability with a trend line (the dashed line is 50%). It watches the same things you see on screen: ships left, HP, points, and caps. Below it sit 2-Min Collapse Risk (2分钟连沉风险, a heads-up when your team looks prone to losing two or more ships fast, along with roughly where win chance lands if it happens) and your carry damage bar. Once you hit 100% of the damage needed to pull your share, the bar turns gold and leaves just the percentage.

Around minute five, the Focus tab gets busy:

- Alerts (预警) list living players doing far more than usual (red for enemies to watch out for, green for teammates popping off): Kill Streak (连杀), Surging DPM (猛打), Hot Hand (手热), Fire Spree (点火), and friendly Tanking (抗线). Player names sit in small text next to the ship name so duplicate ships stay clear.
- Focus Fire (集火) picks the 2 enemy ships whose death swings win rate the most, and Keep Alive (保它) names the 1 friendly ship your team can least afford to lose (sometimes that is you, which is a cue to stop yoloing and kite). Both show the estimated percentage swing right next to the ship.
- Turning Points (拐点) log sudden win-rate jumps or drops with the cause: a ship going down, a big chunk of HP vanishing, or a cap flipping.

Each player's live damage sits inside a colored block from red, orange, yellow, green, blue, purple, dark purple, up to rainbow for monster games. The color compares them against *their own* usual damage in that ship, not the server average (hidden profiles fall back to the server average). A 40k-average player hitting 80k lights up purple; a 100k unicum sitting at 80k looks yellow. Live numbers carry a `+` because the client only sees damage within observable range, so real damage is at least that high. When a team has a lot of unseen damage, the colors fade to flag uncertainty. Your own damage number is exact.

Above-average players who sink much earlier than peers at their skill level without doing much get a red Blame (战犯) tag, enemy, ally, or yourself.

Playing on one monitor and tired of a big window blocking the screen? Click Mini (小窗) in the top right. It shrinks down to win probability and the top two focus-fire targets (or matchmaking edge and two threats in the first two minutes). Hit the lock icon to pin it on top and let mouse clicks pass straight through to the game; click the lock again to unlock.

![Mini window: win probability, top two focus targets, and the lock/restore buttons](screenshots/mini-native.png)

### After the battle: the breakdown

Once the match ends, damage and base XP swap to exact numbers from the replay, the `+` goes away, and damage blocks switch to a 50/50 split of damage and base XP. Blame tags are re-judged on base XP across the whole lobby, clearing false calls and catching ones missed mid-game.

The Focus tab switches to Post-Battle Breakdown (赛后复盘): Turning Points, an opening / mid-game / endgame strip showing which phase decided the match, class matchups, how much your own death cost (handy when you sink at 17 minutes up 70% and watch the throw happen), whether each side's top three players actually delivered, and how you did versus your own usual numbers.

Below that are Highlights (精彩瞬间): Big Burst (爆发), Arsonist (纵火犯), Melted Under Focus (被集火融化), Key Cap (关键占点), Scout (侦察尖兵), Multi-Sink (接连击沉), and Damage Sponge (挨打王), followed by Overperformers (超常发挥) and Blame (战犯) side by side.

Only Random and Ranked battles are recorded. Training rooms, co-op, operations, events, and brawls still show the live radar, but stay out of history and stats. Ranked is recorded with a visible note (`排位为未开发功能，可能不准`, meaning Ranked is unfinished and may be inaccurate). Recorded games go to History (历史) with matchmaking edge, pre-battle win rate, and 5-minute win rate so you can reopen any match later.

### Between matches: the Stats page

The Stats (战绩) tab follows the Kokomi bot card layout, built entirely from your local replays and grouped by day (days roll over at 6:00 AM, so late-night games stay on the same day) with a 7-day rollup at the top.

The MM strip (今天分房顺不顺) puts Matchmaking Edge on top and Win/Loss on the bottom from left to right, flagging comebacks and throws. Each match and each day gets a short verdict like Carry (带飞局), Farm Fest (吃肉局), Tourist (逛街局), MM-Screwed (制裁局), Thrown Lead (优势翻车), or Pure Suffering (纯坐牢); hover the label to see why.

Below that sit solo, 2-man div, and 3-man div splits, per-ship rows, and a long-term profile showing which phase you lose most often, which ships you turn uphill games in, and your worst maps.

<img src="screenshots/day-1000-native.png" alt="Stats tab: 7-day and daily summary, matchmaking vs results strip, per-battle verdicts, solo/div and per-ship tables" width="720">

Hover over any number in the main window for half a second for a plain-language tooltip (in Chinese).

## Local data, settings, and limits

Everything is computed locally on your machine. History, player cache, the seen-player table, and settings stay in `%LOCALAPPDATA%\potato-radar\`, or in a `data` folder next to `radar-app.exe` for portable mode. Nothing is uploaded anywhere. Other players' public stats are fetched straight from official Wargaming services with no server of mine in between.

One plain disclaimer: win probability is an estimate, and it gets matches wrong all the time. Throws and miracle comebacks happen every session. Use it to read the map and pick targets, not as a final call.

Useful options in Settings (设置):

- Import old replays (导入录像) from your game replay folder to backfill history; shows `正在导入 (x/n)` while running.
- Export and import your own data (导出数据 / 导入数据) as one zip archive (history, stats, settings, seen-player table). Importing merges and deduplicates without wiping existing local records.
- Portable mode: put a `data` folder next to `radar-app.exe` and the radar stores everything there instead.
- Auto-update (自动更新): asks before updating, verifies signature and hash, and never pops up during a battle. Includes a toggle and a manual Check for updates (检查更新) button.
- Replay playback (experimental): open a finished replay and scrub second by second through what the radar saw, with turning points laid out as clickable jump tags.
- Ship names (Chinese / English) and map names (Asia Chinese / CN server / English).

## Download and FAQ

Grab `radar-app.exe` (~14 MB) or `potato-radar-<version>-windows-x64.zip` (~6 MB) from [Releases](https://github.com/Simohara/potato-radar/releases/latest) and run it from anywhere. The exe is not code-signed, so Windows SmartScreen may warn you on first launch. Make sure replays are enabled in World of Warships; if you have more than one install, select the active one under Settings → Game directory.

**Which servers work?**
Asia, NA, and EU. I only play on Asia, so NA and EU are untested; open an issue if something breaks.

**Nothing appears when I enter a battle?**
Usually replays are turned off in-game, or Settings → Game directory is pointing at another WoWS install.

**Why are some players blank?**
Hidden profile. If you have met them in randoms before, you will see a grey estimated PR like `约1,180` from those games, though it is rough with only one or two matches seen.

**How do I clear all data and start over?**
Close the radar and delete `%LOCALAPPDATA%\potato-radar\` (or the `data` folder next to the exe in portable mode).

## Building and credits

To build from source or run the CLI, see [BUILD.md](BUILD.md).

Started as a Rust rewrite of PotatoAlert; stat lookup follows ApeRadar (海猴雷达). Ship strength data comes from ShipTool, PR baselines from wows-numbers, recent stats from Yuyuko, and the stats page layout follows the Kokomi bot cards. Thanks to all of them.

## License

The source is licensed under [GPL-3.0](LICENSE). The prebuilt win-probability module `radar_model.lib` is not: it is closed source, all rights reserved, and may only be used as linked into this program. See [LICENSE-EXCEPTION](LICENSE-EXCEPTION).
