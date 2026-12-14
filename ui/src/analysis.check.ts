// Self-check for analysis.ts: `node src/analysis.check.ts` (Node ≥ 23 strips types).
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { analyse, now, verdict, points, thin } from "./analysis.ts";
import type { BattleView, LiveFrame } from "./types.ts";

const b: BattleView = JSON.parse(readFileSync(new URL("../fixtures/battle.json", import.meta.url), "utf8"));
const r = analyse(b);
assert.deepEqual(r.threats.map(p => Math.round(p.score!)), [1441, 1362, 758]);
assert.deepEqual(r.soft.map(p => Math.round(p.score!)), [604, 695]);
assert.ok(r.threats.every(p => !r.soft.includes(p)));
assert.deepEqual(r.classes.map(c => c.kind), ["Battleship", "Cruiser", "Destroyer"]);
assert.equal(r.classes[1].ally, null); // the hidden Scheer and the afk Atago have no say in the average

// A bot keeps whatever score it carries but is never ranked.
const withBot: BattleView = structuredClone(b);
const cuau = withBot.enemies.players.find(p => Math.round(p.score ?? 0) === 604)!;
cuau.status = "bot";
const rb = analyse(withBot);
assert.ok(!rb.soft.includes(cuau) && !rb.threats.includes(cuau));
assert.deepEqual(rb.threats.map(p => Math.round(p.score!)), [1441, 1362]);
assert.deepEqual(rb.soft.map(p => Math.round(p.score!)), [695, 758]); // never empty while humans remain

assert.deepEqual([0.95, 0.9, 0.89, 0.75, 0.74, 0.55, 0.54, 0.5, 0.46, 0.45, 0.26, 0.25, 0.11, 0.1, 0.02].map(p => verdict(p).text),
  ["胜局已定", "胜局已定", "大优", "大优", "小优", "小优", "胶着", "胶着", "胶着", "小劣", "小劣", "大劣", "大劣", "败局已定", "败局已定"]);

const frame = (sec: number | null, p: number | null): LiveFrame => ({ clock: 0, live: { stage: 0, sec, my_team: 0, p, score: [], zones: [], ship_weights: [], zone_weights: [] } });
const B = { ...b, win: { margin: 0.64 } };
const at = (...f: LiveFrame[]) => { const n = now(B, f); return [n.text, n.side, n.p, n.weighed]; };
assert.deepEqual(at(), ["小优", "ally", 0.64, false]); // not started
assert.deepEqual(at(frame(60, 0.85)), ["大优", "ally", 0.85, false]); // early: still the pre-battle call
assert.deepEqual(at(frame(120, 0.64)), ["小优", "ally", 0.64, true]);
assert.deepEqual(at(frame(880, 0.97), frame(null, null)), ["已结束", "even", 0.97, false]); // keeps the last number
assert.deepEqual(points([frame(null, 0.6), frame(3, 0.6), frame(4, null)]), [[3, 0.6]]);
assert.deepEqual(thin([[549, 0.9], [551, 0.8], [554, 0.7], [556, 0.6]]), [[549, 0.9], [554, 0.7], [556, 0.6]]); // keeps where it starts and ends
console.log("analysis ok");
