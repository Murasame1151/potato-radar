import maps from "../fixtures/map-names-zh.json";
import type { Player } from "./types.ts";

/** Score tone on white: weak, ordinary, good, very good (cuts follow PR_CUTS in rating.rs). */
export const tone = (s: number) => (s < 750 ? "#bd4312" : s < 1350 ? "#14171a" : s < 1750 ? "#137243" : "#6a3cc4");

export const KIND_ZH: Record<string, string> = { AirCarrier: "航母", Battleship: "战列", Cruiser: "巡洋", Destroyer: "驱逐", Submarine: "潜艇", Unknown: "未知" };
/** Chinese map name from the game's zh_sg pack; maps newer than the table fall back to the file name. */
export const mapName = (m: string) => (maps as Record<string, string>)[m.toLowerCase()] ?? m.replace(/^\d+_/, "").replace(/_/g, " ");

const dash = "–";
export const int = (v: number | null | undefined) => (v == null ? dash : Math.round(v).toLocaleString("en"));
export const pct = (v: number | null | undefined, digits = 1) => (v == null ? dash : v.toFixed(digits) + "%");
export const wan = (v: number | null | undefined) => (v == null ? dash : (v / 1e4).toFixed(1) + "万");
/** Our win chance; a rounded 100 drops its decimal, which would not fit the big figure. */
export const chance = (p: number | null) => (p == null ? dash : pct(p * 100, p >= 0.9995 ? 0 : 1));
/** A win-chance change (0..1) in percentage points, signed. */
export const pp = (d: number, digits = 1) => (d < 0 ? "−" : "+") + Math.abs(d * 100).toFixed(digits) + "%";
export const mmss = (s: number) => `${Math.floor(s / 60)}:${String(s % 60).padStart(2, "0")}`;

export const shipName = (p: Player) => p.ship.name_zh ?? p.ship.name;

/** The one figure shown for a player: DD and CV are judged on win rate, BB and CA on damage (user, 2026-12-10). */
export const keyFigure = (p: Player) => {
  const s = p.ship_stats;
  if (!s?.battles) return "没开过";
  return p.ship.kind === "Destroyer" || p.ship.kind === "AirCarrier" ? `胜率 ${pct(s.win_rate, 0)}` : `场均 ${wan(s.avg_damage)}`;
};
