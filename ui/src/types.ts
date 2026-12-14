// Mirrors `BattleView` in crates/radar-core/src/battle.rs (serde output).
export type Region = "ASIA" | "NA" | "EU" | "RU";
export type Status = "ready" | "hidden" | "not-found" | "bot" | "unavailable";
export type Kind = "AirCarrier" | "Battleship" | "Cruiser" | "Destroyer" | "Submarine" | "Unknown";

export interface Ship {
  id: string;
  name: string;
  /** Not in the core yet: zh_sg name from the game's global.mo (see report). */
  name_zh?: string;
  tier: number;
  kind: Kind | string;
  nation: string;
}

/** Yuyuko seven-day PVP total; `days` = days with records within those 7. */
export interface Recent {
  days: number;
  battles: number;
  win_rate: number;
  avg_damage: number;
  pr: number | null;
}

export interface Overall {
  battles: number;
  win_rate: number;
  avg_damage: number;
  survival: number;
  pr: number | null;
  solo_battles: number;
  solo_win_rate: number | null;
  avg_tier: number | null;
  battles_band: number;
  win_rate_band: number;
  damage_band: number | null;
  pr_band: number | null;
}

export interface ShipStats {
  battles: number;
  win_rate: number | null;
  avg_damage: number | null;
  avg_frags: number | null;
  survival: number | null;
  win_rate_adj: number | null;
  damage_ratio_adj: number | null;
  frags_ratio_adj: number | null;
  win_rate_band: number | null;
  damage_band: number | null;
}

export interface Player {
  /** What `radar-cli serve` is still fetching for this row: "stats" = everything but karma and seven-day
   * stats, "extras" = those two. Rows fill one by one; empty or absent when the row is final. */
  pending?: string[];
  name: string;
  account_id: string | null;
  is_self: boolean;
  ship: Ship;
  status: Status;
  error: string | null;
  karma: number | null;
  recent: Recent | null;
  overall: Overall | null;
  ship_stats: ShipStats | null;
  score: number | null;
  score_band: number | null;
  flags: { division_carried: boolean; seal_club: boolean; afk_bot: boolean };
}

export interface Team {
  players: Player[];
  avg_score: number | null;
  avg_win_rate: number | null;
  avg_damage_ratio: number | null;
}

export interface BattleView {
  region: Region;
  map: string;
  mode: string;
  date_time: string;
  allies: Team;
  enemies: Team;
  /** Our pre-battle win chance 0..1; null when the model isn't there. (Logs up to 2026-12-11 also have `endnet`.) */
  win: { margin: number | null };
  /** What some row is still waiting for (the union of the players' `pending`): "stats" = player stats, scores and
   * the win rate; "extras" = karma and seven-day stats. Empty or absent when complete. */
  pending?: string[];
}

/** One live ship: `dp` = change in our win chance if it sank now (ours < 0, theirs > 0); `per_bar` = dp / hp. */
export interface ShipWeight { account: number; ship: number; ally: boolean; hp: number; seen: boolean; dp: number; per_bar: number }
/** `if_ours` / `if_theirs`: change in our win chance if the zone goes to us / them from now; null when it already is. */
export interface ZoneWeight { zone: number; owner: "ally" | "enemy" | "neutral"; points: number; if_ours: number | null; if_theirs: number | null }
/** `damage` is a lower bound (the client does not see every hit) unless `exact`: the user's own, and everyone's once the
 * finished replay has been read (both absent in logs up to 2026-12-11); `sunk` = battle second; `blame` (战犯) = the averages of
 * his own score band he fell short of, [second sunk, damage]. */
export interface PlayerNow { account: number; damage: number; exact?: boolean; sunk: number | null; blame: [number, number] | null }
/** The battle without us (average players in the seats of the user and his `division`), and what it asks of us: `with` /
 * `without` = pre-battle win chances, `target` = the damage that makes up the gap, `dealt` = so far, at least. */
export interface Own { with: number; without: number; target: number; dealt: number; division: boolean }
/** One line of `radar-cli watch`. `p` is our win chance, null after the battle; `risk` (from 2:00 on; absent in logs up to 2026-12-11) is the
 * chance that within two minutes we / they lose at least two ships more than the other side, `after` our win chance if we do; `score` is indexed by team, ours is `score[my_team]`. */
export interface LiveFrame {
  clock: number;
  live: { stage: number | null; sec: number | null; my_team: number | null; p: number | null; risk?: { ours: number; theirs: number; after: number } | null; score: (number | null)[]; zones: number[][]; players?: PlayerNow[]; own?: Own | null; ship_weights: ShipWeight[]; zone_weights: ZoneWeight[] };
}
