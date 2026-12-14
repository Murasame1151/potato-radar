import type { BattleView, LiveFrame, Own, Player, PlayerNow, ShipWeight, Team } from "./types.ts";

export interface ClassRow { kind: string; ally: number | null; enemy: number | null }
export interface Analysis { threats: Player[]; soft: Player[]; classes: ClassRow[] }

const ORDER = ["AirCarrier", "Battleship", "Cruiser", "Destroyer", "Submarine", "Unknown"];

/** Game AI bots and likely AFK farming bots alike. */
export const isBot = (p: Player) => p.status === "bot" || p.flags.afk_bot;
// Only humans are ranked: bots never count as threats or soft targets.
const rated = (t: Team) => t.players.filter(p => p.score != null && !isBot(p)).sort((a, b) => b.score! - a.score!);
const mean = (xs: number[]) => (xs.length ? xs.reduce((a, b) => a + b, 0) / xs.length : null);

export function analyse(b: BattleView): Analysis {
  const a = rated(b.allies), e = rated(b.enemies);
  const kinds = ORDER.filter(k => [...b.allies.players, ...b.enemies.players].some(p => p.ship.kind === k));
  // Top and bottom never overlap: the top takes at most half the rated players.
  const top = Math.min(3, Math.ceil(e.length / 2));
  const avg = (t: Player[], kind: string) => mean(t.filter(p => p.ship.kind === kind).map(p => p.score!));
  return {
    threats: e.slice(0, top),
    soft: e.slice(top).slice(-2).reverse(),
    classes: kinds.map(kind => ({ kind, ally: avg(a, kind), enemy: avg(e, kind) })),
  };
}

/** The two ships of one side whose sinking would move our win chance most. */
export const top2 = (ws: ShipWeight[], ally: boolean) => ws.filter(w => w.ally === ally).sort((x, y) => Math.abs(y.dp) - Math.abs(x.dp)).slice(0, 2);

export type Side = "ally" | "enemy" | "even";
/** Our win chance in words, the user's own bands (2026-12-11): 45-55 even, 55-75 slight, 75-90 clear, 90-100 settled. */
export function verdict(p: number | null): { text: string; side: Side } {
  if (p == null) return { text: "暂无预测", side: "even" };
  const up = p >= 0.5, sure = Math.max(p, 1 - p), side = up ? "ally" : "enemy";
  if (sure < 0.55) return { text: "胶着", side: "even" };
  if (sure < 0.75) return { text: up ? "小优" : "小劣", side };
  if (sure < 0.9) return { text: up ? "大优" : "大劣", side };
  return { text: up ? "胜局已定" : "败局已定", side };
}

/** [battle second, our win chance]: live from the frames, for a past battle from `/history/<id>/curve`. */
export type Point = [sec: number, p: number];
export const points = (frames: LiveFrame[]): Point[] => frames.flatMap(f => (f.live.sec != null && f.live.p != null ? [[f.live.sec, f.live.p] as Point] : []));
/** One point per 5 s is enough for a 230px line; the newest one always stays. */
export function thin(c: Point[]): Point[] {
  let last = -5;
  return c.filter(([sec], i) => (sec >= last + 5 || i === c.length - 1) && ((last = sec), true));
}

/** Where the battle on screen stands. `frame` is the newest one with a win chance: the game stops sending it at the end.
 * `did` = what every player has done: a settled battle has one more frame after the end, with the real damage. */
export interface Now { text: string; side: Side; p: number | null; frame: LiveFrame["live"] | null; ended: boolean; weighed: boolean; own?: Own | null; did?: PlayerNow[] }
export function now(b: BattleView, frames: LiveFrame[]): Now {
  const frame = frames.findLast(f => f.live.p != null)?.live ?? null;
  const ended = !!frame && frames[frames.length - 1].live.p == null;
  // for the first two minutes the live number is still the pre-battle one and every weight is 0
  const weighed = !!frame && !ended && (frame.sec ?? 0) >= 120;
  const p = frame ? frame.p : b.win?.margin ?? null;
  return { ...(ended ? { text: "已结束", side: "even" as const } : verdict(p)), p, frame, ended, weighed, own: frame?.own, did: frames.findLast(f => f.live.players?.length)?.live.players };
}
