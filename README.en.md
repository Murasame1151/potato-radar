<p align="center"><img src="crates/radar-app/icons/icon.svg" width="128" alt="海猴通鉴"></p>

# Potato Radar

[简体中文](README.md) | **English** | [日本語](README.ja.md)

A Random Battle match monitor for World of Warships. Pulls both lineups in seconds on load, tracks live win odds, focus targets, and the damage needed to carry, then reads the replay for a post-battle breakdown. Win odds and reviews are all worked out on your own PC.

**[Download Latest](https://github.com/Simohara/potato-radar/releases/latest)** (Windows 10/11 64-bit, single `radar-app.exe` ~55 MB or the zip ~43 MB, portable)

**[Quick start in one picture](screenshots/quickstart.en.png)** (new roster, live win odds, post-battle review, recent stats, day and battle verdicts)

Turn on replays in the game, park the window on a second screen or in a corner, and it pops up when a Random Battle starts. Default width is 1060, with narrow & portrait support (down to 480 px wide with a compact top bar and overflow nav menu, plus 80%–110% **UI Scale** in Settings → Display) and four UI languages: 简体中文 / 繁體中文 / English / 日本語 (follows system language on first run; switch in Settings → Language, and ship/map names follow). All damage stats in English display in `k` (e.g. `123k`).

## Loading In

Three seconds into loading, see whether MM gave you a freebie or stacked the lobby against you.

![Roster tab: Forecast and MM on the left, face-to-face player stats and PR down the centre](screenshots/roster.en.png)

*Player names in the screenshots are made up.*

**Roster & Centre-Line Face-Off**: 24 players sorted by class, defaulting to **ApeRadar** (everyone on two lines—ship name with ship battles / WR / avg DMG on top, player name with account battles / WR / avg base XP below; or switch to **Custom** for key players on two lines). Scores face off down the centre line and swap to live battle damage once the match starts. Ratings use 8 text-colour tiers with no heavy background fill, keeping the 1060 window clean. Scoring leans on per-ship avg damage rather than WR (WR is luck; damage doesn't lie). Players seen in the last 7 days load from cache and refresh in the background without waiting on clan lookups. Click a row to open **Ship / Recent / Account Career** sections: per-ship **Solo / Div2 / Div3** win rates (fetched on demand), side-by-side **7d / 30d** recent stats split by Random / Ranked / Clan Battles (plus recent per-ship stats), and Karma (Recent stats and Karma are display-only and can be toggled off in Settings).

**Divisions, Core & Pull**: Division mates sit grouped at the top of each team under one colour bar, tagged **Carry Div**, **Normal Div**, or **Weak Div** from their pull and div win record, with the main carry marked **Core**. Each player's tier, ship and name sit on one pale block coloured by their **Pull**—how many points of win chance their team would lose if an average player took their ship. The **Display settings** button atop the roster opens a settings page in your browser: pick **ApeRadar** (everyone on two lines, default) or **Custom** (key players on two lines), tick whether divisions sit together (if not, players go by ship class and div mates get a same-colour number chip on the corner), and drag the stats you want into six slots (**Same-Div WR** included, plus Ranked avg damage in Ranked battles, and in-battle damage, XP and HP—one set kept for before the battle and one for after it starts); the same page picks and orders the mini panel’s lines (division mates’ damage and why the odds just jumped among them), and the radar switches as soon as you save.

**Auto Tags After Ship Names**: **Super Unicum** (on the Ofune Power list Japanese players keep, a cut above Unicum), **Unicum** (PR 2,100+), **Reroll** (low games with high T5+ PR and WR; don't mistake for a newbie at T7 and below), **Rookie** (under 100 Randoms), **Bots/AFK** (suspected AFK bot accounts), **Weak Link** (unified on personal pull), **Sealclubber (inflated)** (in T8+ lobbies with stats mostly padded at low tiers), **Div Part** (sailing solo this time, but strong only in divisions: under 50% solo).

**Forecast & MM**: The big number on the left is always a win chance. Before the battle and for its first 2 minutes it is the **Forecast** (opening odds, you and your div included), with a word beside it across 11 tiers (Even, Edge / Slip, Ahead / Down, Favored / Uphill, Big Lead / Heavy Down, Locked In / Cooked). The **MM** line under it grades the matchmaker alone: you and your div swapped out for average players in the same ships, scored −100 to +100 (0 = dead even) as **MM: Jackpot**, **MM: Good**, **MM: Even**, **MM: Bad**, or **MM: Cursed**. It goes once live odds take over at 2 minutes. When matchmaking leans sharply in the first 2 minutes of Random or Ranked, **Focus** shows an **Opening MM breakdown** card (division matchups & key factors) and highlights the opening lean in the sidebar; during countdown, you can also check **Focus** for **Threats** and **Soft Targets**, or **Numbers** for class PR averages and cap values.

**Hidden Stats**: For private profiles you've met locally in past Randoms, the score column shows an estimated class PR in gray (like `~1,180`); click for the 80% range and team XP percentile. Display-only, kept out of win-odds math.

## In Battle

**Live Odds & Paper Weight**: At 2 minutes, the big number switches to live win odds with a trend line (dashed = 50%), tracking ships left, HP, points, and caps (plus pickup diff in Arms Race). Below it sit **2m Double-Sink Risk**, **My Paper Weight** / **Div Paper Weight** (by stats, how many points you add to the win chance over average players in the same ships), and a damage goal that follows your odds: **50/50 Goal** when behind, **75% Goal** from 30% up, **Secured** from 75%. Spotting and potential damage count towards the bar by their XP worth; full turns gold.

**Focus Tab Live Feed**:
- **Alerts** (top): Red enemy threats (**Spree**, **Big Salvo**, **Overperforming**) and green ally callouts (**Tanking**, **Arson**). Small player names sit beside ship names (no clan tags) so duplicate ships stay clear.
- **Focus Fire / Protect**: Top 2 enemies to sink (**WR gain if sunk**) and the 1 ally you can't lose (**WR drop if sunk**).
- **Swings**: Logged live on sharp odds jumps (who sank, ate a massive salvo, or flipped a cap), marked as dots on the chart.

**Clan Battles**: Accounts are often borrowed, so there is no Forecast; everyone counts as equally good and only the live odds speak, from 2 minutes. **Focus** puts execution mistakes first—**Ate Torps**, **Focused** (destroyers), **Ate AP** (cruisers and battleships taking heavy AP in a short time)—each with how far it moved the odds, the freshly sunk included, and lists them again after the battle. No **Protect** here.

**Damage Colours & Live Throwers**: Centre-line live damage is coloured against **that player's own ship average** (red to deep purple, rainbow for monster games; hidden profiles use server ship average). Unspotted totals carry a `+` and fade when too much is unseen; your own number is exact. Above-average players who sink way early with low impact get tagged **Thrower** live—allies, enemies, and yourself included.

**Mini Window**
![Mini window: dark see-through full-width colour bands, crosshair boxes on focus targets, progress band and red flashing alert](screenshots/mini.en.png)

Switch to **Mini** in the top right: dark see-through background with full-width colour bands (only the top odds and callout row takes the match tilt tint), white crosshair boxes on the two focus targets, the damage goal (**Need … for 50%** / **Need … for 75%**) as a full-width progress band below, and a red alert line that flashes three times on new alerts. Hit the lock icon for click-through + always-on-top; click it again to unlock.

Win chance is an estimate—don't flame teammates with it.

## Post-Battle Review

Once a battle ends, the app reads the replay automatically: live numbers swap to exact damage and base XP (no `+`), colours shift to 50/50 damage and base XP, and **Thrower** tags are re-evaluated by base XP across all 24 players.

Each match gets a short verdict (**Carry**, **Feast**, **Miracle**, **Thrown**, **MM Diff**, **Tourist**, etc.—hover for why). **Focus** switches to post-battle layout:
- **Swings** & **Post-Battle**: **Early** / **Mid** / **Late** breakdown, class mirror matchups, your sink cost, top-3 delivery rate, and how you did vs your own average.
- **Highlights**: **Big Salvo**, **Arsonist**, **Melted**, **Clutch Cap**, **Top Spotter**, **Kill Streak**, and **Top Tank**.
- **Standouts** & **Throwers**: Side-by-side numbers for both teams' extremes.

Only Randoms, Ranked and Clan Battles are logged; Co-op, Operations, Events, Brawls, and Training Rooms still show the live radar without saving. Ranked is logged with `Ranked is experimental; odds may be off`. Saved matches stay in **History** with **Random / Ranked / Clan Battles** segmented switching, MM Balance, Opening Odds, and 5m Odds to reopen anytime.

## Recent Stats

![Recent tab: Kokomi-style daily cards, Today's MM luck two-row timeline, Solo/Div breakdown and per-ship table](screenshots/stats.en.png)

Modeled on Kokomi bot cards from local replays, split by **Random / Ranked / Clan Battles** and grouped by day (06:00 AM rollover) with **Last 7d** on top.

**Today's MM luck** stacks two rows left to right: MM Balance on top, W/L on bottom with **Clutch** / **Throw** marks, plus expected vs actual wins and a daily verdict—proof when you carried, receipts when MM stacked the deck. Below sit **Solo** / **2-Div** / **3-Div** stats and a per-ship table (PR, WR, avg DMG, kills) in Kokomi colours. **Long-Term Profile** tracks where losses happen, your best comeback ship, and lowest-WR maps. Hover half a second on any number for a plain-English tooltip.

## Notebook

Open a player to stick on quick tags (**Unicum**, **Good teammate**, **Potato**, **Thrower**, **Liability**, **AFK**, **Stacked div**, **White text**), make tags of your own, and keep several notes (each stamped with the time, map and his ship). Next time you meet him, a small sticker floats on his tier box in the roster. The **Notebook** page in the top right lists everyone you noted; **Import friend groups** puts the game's friends, groups and blacklist on as tags (only adds; the first time a small read-only mod goes into the game, and you are asked first). Backups carry it along.

## Local Data & Settings

Win odds and reviews are worked out on your PC with compact battle logs and automatic background port allocation (no longer hard-coding port 5174); public stats come straight from the official APIs (racing against your system proxy), and with **Share battle info to help improve** on, the author's shared cache is asked first, so players someone just looked up load at once. Data lives in `%LOCALAPPDATA%\potato-radar\` (create a `data` folder next to `radar-app.exe` for portable mode).

Key **Settings**:
- **Language & Display**: 简体中文 / 繁體中文 / English / 日本語; ship and map names (**Asia ZH** / **CN** / **EN**) switch along or separately, plus **UI Scale** (80%–110%).
- **Global Hotkeys**: bind custom **Toggle overlay** and **Switch Focus/Roster** keys in **Settings → Hotkeys**, with conflict detection.
- **Import Replays**: A new install only counts battles played after it; click this to backfill the last 30 days of Randoms from the game's replay folder into History, with a progress count; results show at once, win curves fill in the background.
- **Export Data / Import Data**: Packs personal data into one zip to move PCs; import merges without overwriting existing matches.
- **Auto Update / Check Updates**: Checks on launch (never mid-battle), verifies signature and hash before replacing.
- **Anonymous Count**: The first time each account uses the app on this PC, it downloads one tiny file from GitHub; the download count estimates how many people use it. While it runs, the app also tells the author's server once an hour that it is in use and which version it is, and with "Share battle info to help improve" on, on which game server. No name, account or stats are sent; turn it off in Settings.
- **Share battle info to help improve**: public stats already looked up are shared through the author's server, so battles load faster; below it, tick Random / Ranked / Clan Battle / Operations, and finished battles of those modes are encrypted and sent up, only to improve the win-odds model. Replays themselves are never sent, nor battles in which you sail a test ship. A new version explains this in a window on first launch, and nothing is sent before you click **OK**. This includes names, account and battle IDs, stats and timestamps, divisions and loading status, ship modules, positions and headings, visibility, HP and status, shots, consumables, damage between ships and results. Uploads are grouped by source to evaluate predictions. No device fingerprints.
- **Streamer Mode** (off): compatible with Aslain's StreamerMode mod, matching in-game `Player_000` IDs directly; ticking it puts a small mod in the game that only reads your friends list, and unticking removes it.
- **Replay Playback (Beta)**: Pick a finished replay to scrub second by second and jump via swing chips.
- **Other toggles**: **Full Win-Odds Model** (on), **Personal Adj.** (on), **Show Karma**, **7d Recent Stats**.

## Setup & FAQ

Grab `radar-app.exe` (~55 MB) or the zip (~43 MB) from [Releases](https://github.com/Simohara/potato-radar/releases/latest)—Windows 10/11 64-bit, no install. Unsigned binary, so SmartScreen may warn once. Enable replays in-game; with multiple installs, pick yours in **Settings → Game Dir**; if yours isn't found, use **Pick manually** there. **Help/Tip** at the top right is fully translated in all 4 languages, with 5 FAQ categories, a stats calculation guide, overlay conflict troubleshooting (GamePP, MSI Afterburner / RTSS), built-in feedback, and a support/tipping page.

- **Supported servers?** Asia, NA, EU, China and Lesta (tested primarily on Asia; China and Lesta are new and may have rough edges).
- **Roster blank on load?** Replays are off in-game, or **Settings → Game Dir** points to the wrong install.
- **Someone's stats are empty?** Private profile. Past local Random encounters show a gray `~1,180` class PR estimate (wide margin on 1–2 games).
- **Someone sails a test ship?** A ship missing from the ship table is counted as a ship of the same tier and class on the other side, and the left column says in red `Unidentified ship: data of a similar ship used instead`.
- **Wipe data and start fresh?** Close the app and delete `%LOCALAPPDATA%\potato-radar\` (or `data` next to the exe).
- **Community / feedback**: QQ group `274187814`.

## Building & Credits

See [BUILD.md](BUILD.md) for source builds and CLI usage.

Started as a Rust rewrite of PotatoAlert, following ApeRadar (海猴雷达) for stat lookups. Ship strength from ShipTool, PR baselines from wows-numbers, recent stats from Yuyuko, and stats cards inspired by Kokomi bot.

## Support

Free, ad-free, and never paywalled. If it has helped you out, feel free to buy me a coffee — tipping is completely optional.

[![Buy Me a Coffee](https://img.shields.io/badge/Buy%20Me%20a%20Coffee-ffdd00?style=for-the-badge&logo=buy-me-a-coffee&logoColor=black)](https://buymeacoffee.com/Simohara) [![Afdian](https://img.shields.io/badge/Afdian-793db6?style=for-the-badge)](https://ifdian.net/a/Tsurumi2778)

## Licence

Source code is under [GPL-3.0](LICENSE). Newer win-rate and prediction modules are kept local and no longer published to GitHub; the legacy prebuilt `radar_model.lib` retained in the repository (deprecated, research reference only) is excluded (proprietary, all rights reserved)—see [LICENSE-EXCEPTION](LICENSE-EXCEPTION) and the public I/O interface spec [MODEL_INTERFACE.md](crates/radar-model-sys/lib/x86_64-pc-windows-msvc/MODEL_INTERFACE.md).
