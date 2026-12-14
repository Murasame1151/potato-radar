// Prototype data: the real fixture plus mocked history. Tauri commands replace this.
import fixture from "../fixtures/battle-with-win.json";
import liveRaw from "../fixtures/live-watch-sample.jsonl?raw";
import zh from "../fixtures/ship-names-zh.json";
import type { BattleView, LiveFrame, Player, Team } from "./types.ts";

/** `radar-cli serve` on this machine. The fixtures below are what shows until it has a real battle.
 * `?server=5176` in the address points the page at another port (a test server beside the real one). */
export const SERVER = `http://127.0.0.1:${new URLSearchParams(location.search).get("server") ?? 5174}`;

const names = zh as Record<string, string>;
/** Ship names per the 船名 setting: Chinese from the game's zh_sg pack (ship-names-zh.json), or English only. */
export const withZh = (b: BattleView, zh = true): BattleView => {
  const fix = (p: Player): Player => ({ ...p, ship: { ...p.ship, name_zh: zh ? p.ship.name_zh ?? names[p.ship.id] : undefined } });
  return { ...b, allies: { ...b.allies, players: b.allies.players.map(fix) }, enemies: { ...b.enemies, players: b.enemies.players.map(fix) } };
};

/** The sample battle as the core emits it (English names only). */
export const sample = fixture as BattleView;
export const current: BattleView = withZh(sample);
/** `radar-cli watch` output replayed from the same battle; the real app appends a line per update.
 * `?at=90` in the address stops the sample at that second (`?at=-1`: not started), to look at the other states. */
export const liveSample: LiveFrame[] = liveRaw.trim().split(/\r?\n/).map(l => JSON.parse(l))
  .filter((f: LiveFrame) => (f.live.sec ?? 0) <= Number(new URLSearchParams(location.search).get("at") ?? Infinity));

/** null = the game hasn't written the results into the replay yet (it does once the battle ends). */
export type Result = "win" | "loss" | "draw" | null;
export interface HistoryEntry { id: string; battle: BattleView; self: Player; result: Result; duration: number | null }

/** One `/history` item from `radar-cli serve` (a live-log file plus the replay's result). */
export interface ServerHistory { id: string; battle: BattleView; result: Result; duration: number | null }
export const fromServer = (h: ServerHistory): HistoryEntry => {
  // a logged battle is final: stages still pending when it was saved will never arrive, so show "–" not a spinner
  // (the log is written when the last player's stats land, so only karma and seven-day stats can be missing)
  const b = withZh(h.battle);
  const done = (t: Team): Team => ({ ...t, players: t.players.map(p => ({ ...p, pending: [] })) });
  const battle: BattleView = { ...b, pending: [], allies: done(b.allies), enemies: done(b.enemies) };
  return { id: h.id, battle, self: battle.allies.players.find(p => p.is_self) ?? battle.allies.players[0], result: h.result, duration: h.duration };
};

// Mock history: the fixture under other dates/maps, one entry showing every non-ready status and both flags.
const variant = (date: string, map: string, mode: string, selfIdx: number, result: Result, edit?: (b: BattleView) => void): HistoryEntry => {
  const b: BattleView = structuredClone(current);
  b.date_time = date;
  b.map = map;
  b.mode = mode;
  b.allies.players.forEach((p, i) => (p.is_self = i === selfIdx));
  edit?.(b);
  return { id: date, battle: b, self: b.allies.players[selfIdx], result, duration: null };
};

export const history: HistoryEntry[] = [
  variant(current.date_time, current.map, current.mode, 1, "loss"), // the fixture's own player sails Bismarck '41
  variant("10.12.2026 06:21:03", "17_NA_fault_line", "pvp", 4, "win"),
  variant("10.12.2026 05:58:40", "28_naval_mission", "ranked", 5, null, b => {
    const [x, y, z] = b.enemies.players;
    Object.assign(x, { status: "bot", overall: null, ship_stats: null, score: null, score_band: null, name: ":Bot:Hartmann" });
    Object.assign(y, { status: "not-found", overall: null, ship_stats: null, score: null, score_band: null });
    Object.assign(z, { status: "unavailable", error: "WG API 超时 (15s)" });
    b.allies.players[4].flags.division_carried = true;
    b.enemies.players[4].flags.seal_club = true;
    b.win = { margin: 0.52 };
  }),
  variant("09.12.2026 23:12:55", "16_OC_bees_to_honey", "pvp", 2, "draw"),
];
