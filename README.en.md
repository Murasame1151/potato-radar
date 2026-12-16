<p align="center"><img src="crates/radar-app/icons/icon.svg" width="128" alt="海猴通鉴"></p>

# Potato Radar

[简体中文](README.md) | **English** | [日本語](README.ja.md)

A Random Battle match monitor for World of Warships. Pulls both lineups in seconds on load, tracks live win odds, focus targets, and the damage needed to carry, then reads the replay for a post-battle breakdown. All analysis runs on your own PC; nothing goes through any server of the author.

**[Download Latest](https://github.com/Simohara/potato-radar/releases/latest)** (Windows 10/11 64-bit, single `radar-app.exe` ~15 MB or the zip ~6 MB, portable)

**[Quick start in one picture](screenshots/quickstart.en.png)** (new roster, live win odds, post-battle review, recent stats, day and battle verdicts)

Turn on replays in the game, park the window on a second screen or in a corner, and it pops up when a Random Battle starts. Default width is 1060, with four UI languages: 简体中文 / 繁體中文 / English / 日本語 (follows system language on first run; switch in Settings → Language, and ship/map names follow).

## Loading In

Three seconds into loading, see whether MM gave you a freebie or stacked the lobby against you.

![Roster tab: MM Balance and Opening Odds on the left, face-to-face player stats and PR down the centre](screenshots/roster.en.png)

*Player names in the screenshots are made up.*

**Roster & Centre-Line Face-Off**: 24 players sorted by class on two lines each—ship name with ship battles / WR / avg DMG on top, player name with account battles / WR / avg base XP below. Scores face off down the centre line and swap to live battle damage once the match starts. Ratings use 8 text-colour tiers with no heavy background fill, keeping the 1060 window clean. Scoring leans on per-ship avg damage rather than WR (WR is luck; damage doesn't lie). Players seen in the last 7 days load from cache and refresh in the background. Click a row for ship details, solo WR (unpadded by divs), Karma, and 7d recent stats (Karma and 7d stats are display-only and can be toggled off in Settings).

**Divisions, Core & Pull**: Division mates sit grouped at the top of each team under one colour bar, tagged **Carry Div**, **Normal Div**, or **Weak Div** from their pull and div win record, with the main carry marked **Core**. Each player's tier box is coloured by their **Pull**—how many points of win chance their team would lose if an average player took their ship.

**Auto Tags After Ship Names**: **Unicum** (PR 2,100+), **Reroll** (low games with high T5+ PR and WR; don't mistake for a newbie at T7 and below), **Rookie** (under 100 Randoms), **Bots/AFK** (suspected AFK bot accounts), **Sub-Bot** (PR below 750 and not a Rookie), **Sealclubber (inflated)** (in T8+ lobbies with stats mostly padded at low tiers), **Div-carried** (sub-50% solo WR pulled up by divisions).

**MM Balance & Opening Odds**: For the first 2 minutes, the big number on the left is **MM Balance** (−100% to +100%, 0 = dead even): it swaps you and your div out for average players to grade the matchmaker across 11 tiers (Even, Edge / Slip, Ahead / Down, Favored / Uphill, Big Lead / Heavy Down, Locked In / Cooked). **Opening Odds** underneath puts you and your div back in. During countdown, check **Focus** for **Threats** and **Soft Targets**, or **Numbers** for class PR averages and cap values.

**Hidden Stats**: For private profiles you've met locally in past Randoms, the score column shows an estimated class PR in gray (like `~1,180`); click for the 80% range and team XP percentile. Display-only, kept out of win-odds math.

## In Battle

**Live Odds & My Carry**: At 2 minutes, the big number switches to live win odds with a trend line (dashed = 50%), tracking ships left, HP, points, and caps (plus pickup diff in Arms Race). Below it sit **2m Double-Sink Risk**, **My Carry** / **Div Carry** (turns gold with just the percentage at 100%), and **Win Floor**—the estimated damage needed to bring this battle to 50/50.

**Focus Tab Live Feed**:
- **Alerts** (top): Red enemy threats (**Spree**, **Burst**, **Hot Hand**) and green ally callouts (**Tanking**, **Arson**). Small player names sit beside ship names (no clan tags) so duplicate ships stay clear.
- **Focus Fire / Protect**: Top 2 enemies to sink (**WR gain if sunk**) and the 1 ally you can't lose (**WR drop if sunk**).
- **Swings**: Logged live on sharp odds jumps (who sank, ate a massive salvo, or flipped a cap), marked as dots on the chart.

**Damage Colours & Live Throwers**: Centre-line live damage is coloured against **that player's own ship average** (red to deep purple, rainbow for monster games; hidden profiles use server ship average). Unspotted totals carry a `+` and fade when too much is unseen; your own number is exact. Above-average players who sink way early with low impact get tagged **Thrower** live—allies, enemies, and yourself included.

**Mini Window**
![Mini window: dark see-through full-width colour bands, crosshair boxes on focus targets, progress band and red flashing alert](screenshots/mini.en.png)

Switch to **Mini** in the top right: dark see-through background with full-width colour bands (only the top odds and callout row takes the match tilt tint), white crosshair boxes on the two focus targets, a full-width **Still Need** progress band below, and a red alert line that flashes three times on new alerts. Hit the lock icon for click-through + always-on-top; click it again to unlock.

Win chance is an estimate—don't flame teammates with it.

## Post-Battle Review

Once a battle ends, the app reads the replay automatically: live numbers swap to exact damage and base XP (no `+`), colours shift to 50/50 damage and base XP, and **Thrower** tags are re-evaluated by base XP across all 24 players.

Each match gets a short verdict (**Carry**, **Feast**, **Miracle**, **Thrown**, **MM Diff**, **Tourist**, etc.—hover for why). **Focus** switches to post-battle layout:
- **Swings** & **Post-Battle**: **Early** / **Mid** / **Late** breakdown, class mirror matchups, your sink cost, top-3 delivery rate, and how you did vs your own average.
- **Highlights**: **Big Salvo**, **Arsonist**, **Melted**, **Clutch Cap**, **Top Spotter**, **Kill Streak**, and **Top Tank**.
- **Standouts** & **Throwers**: Side-by-side numbers for both teams' extremes.

Only Randoms and Ranked are logged; Co-op, Operations, Events, Brawls, and Training Rooms still show the live radar without saving. Ranked is logged with `Ranked is experimental; odds may be off`. Saved matches stay in **History** with MM Balance, Opening Odds, and 5m Odds to reopen anytime.

## Recent Stats

![Recent tab: Kokomi-style daily cards, Today's MM luck two-row timeline, Solo/Div breakdown and per-ship table](screenshots/stats.en.png)

Modeled on Kokomi bot cards from local replays, grouped by day (06:00 AM rollover) with **Last 7d** on top.

**Today's MM luck** stacks two rows left to right: MM Balance on top, W/L on bottom with **Clutch** / **Throw** marks, plus expected vs actual wins and a daily verdict—proof when you carried, receipts when MM stacked the deck. Below sit **Solo** / **2-Div** / **3-Div** stats and a per-ship table (PR, WR, avg DMG, kills) in Kokomi colours. **Long-Term Profile** tracks where losses happen, your best comeback ship, and lowest-WR maps. Hover half a second on any number for a plain-English tooltip.

## Local Data & Settings

All math runs locally on your PC; public stats come directly from official services and nothing goes through any author server. Data lives in `%LOCALAPPDATA%\potato-radar\` (create a `data` folder next to `radar-app.exe` for portable mode).

Key **Settings**:
- **Language**: 简体中文 / 繁體中文 / English / 日本語; ship and map names (**Asia ZH** / **CN** / **EN**) switch along or separately.
- **Import Replays**: Backfills the last 30 days of Randoms from the game's replay folder into History, with a progress count; results show at once, win curves fill in the background.
- **Export Data / Import Data**: Packs personal data into one zip to move PCs; import merges without overwriting existing matches.
- **Auto Update / Check Updates**: Checks on launch (never mid-battle), verifies signature and hash before replacing.
- **Anonymous Count**: The first time each account uses the app on this PC, it downloads one tiny file from GitHub; the download count estimates how many people use it. No name, account or stats are sent; turn it off in Settings.
- **Replay Playback (Beta)**: Pick a finished replay to scrub second by second and jump via swing chips.
- **Other toggles**: **Full Win-Odds Model** (on), **Personal Adj.** (off), **Show Karma**, **7d Recent Stats**.

## Setup & FAQ

Grab `radar-app.exe` (~15 MB) or the zip (~6 MB) from [Releases](https://github.com/Simohara/potato-radar/releases/latest)—Windows 10/11 64-bit, no install. Unsigned binary, so SmartScreen may warn once. Enable replays in-game; with multiple installs, pick yours in **Settings → Game Dir**; if yours isn't found, use **Pick manually** there.

- **Supported servers?** Asia, NA, EU, China and Lesta (tested primarily on Asia; China and Lesta are new and may have rough edges).
- **Roster blank on load?** Replays are off in-game, or **Settings → Game Dir** points to the wrong install.
- **Someone's stats are empty?** Private profile. Past local Random encounters show a gray `~1,180` class PR estimate (wide margin on 1–2 games).
- **Wipe data and start fresh?** Close the app and delete `%LOCALAPPDATA%\potato-radar\` (or `data` next to the exe).
- **Community / feedback**: QQ group `274187814`.

## Building & Credits

See [BUILD.md](BUILD.md) for source builds and CLI usage.

Started as a Rust rewrite of PotatoAlert, following ApeRadar (海猴雷达) for stat lookups. Ship strength from ShipTool, PR baselines from wows-numbers, recent stats from Yuyuko, and stats cards inspired by Kokomi bot.

## Licence

Source code is under [GPL-3.0](LICENSE), excluding the prebuilt `radar_model.lib` (proprietary, all rights reserved, linked only with this app); see [LICENSE-EXCEPTION](LICENSE-EXCEPTION).
