use crate::expected::{Expected, ExpectedMap};
use crate::fetch::Combat;
use std::collections::HashMap;

/// Shrinkage constants: ship stats count as much as the prior after this many ship battles.
pub const K_DAMAGE: f64 = 15.0;
pub const K_FRAGS: f64 = 30.0;
pub const K_WINS: f64 = 50.0;
/// An account counts as what it has shown plus this many battles of an average player (every ratio 1, half of them won):
pub const K_ACCOUNT: f64 = 20.0;
/// A ship's prior counts the account's ships of its own tier minus this and above: results below tier 6 do not carry
/// over to tier 8 and above.
pub const TIER_GAP: i32 = 2;
/// What the win models are fed of one player's score stops here; nothing on record goes far beyond it.
pub const SCORE_CAP: f64 = 3000.0;

/// Win rate on ships of the ship's tier ±1.
pub const BAND_PAD: (f64, f64) = (94.0, 0.518);
/// Solo win rate, read for a player who is solo in this battle.
pub const SOLO_PAD: (f64, f64) = (142.0, 0.510);
/// Division win rate (all battles minus solo), read for a player in a division.
pub const DIV_PAD: (f64, f64) = (38.0, 0.565);
/// Ship strength from ShipTool's last-version table: games of its peers' rate added to a ship's own at each skill level.
pub const SHIP_PAD: f64 = 750.0;
/// The skill levels by account win rate (percent), for accounts of `LEVEL_BATTLES` and more,
pub const LEVEL_CUTS: (f64, f64) = (47.5, 55.0);
pub const LEVEL_BATTLES: u64 = 200;
/// and the server's share of battles at each level: the weights of the one number used for everybody else.
pub const LEVEL_SHARE: [f64; 3] = [0.30, 0.54, 0.16];

/// Percent.
pub fn padded_rate(wins: u64, battles: u64, pad: (f64, f64)) -> f64 {
    100.0 * (wins as f64 + pad.0 * pad.1) / (battles as f64 + pad.0)
}

/// 0, 1, 2 = low, medium, high skill by account win rate; None for an account too small for ShipTool to count.
pub fn level(wins: u64, battles: u64) -> Option<usize> {
    (battles >= LEVEL_BATTLES).then(|| {
        let wr = 100.0 * wins as f64 / battles as f64;
        (wr >= LEVEL_CUTS.0) as usize + (wr >= LEVEL_CUTS.1) as usize
    })
}

/// wows-numbers colour bands (also used by old PotatoAlert).
pub const PR_CUTS: [f64; 7] = [750.0, 1100.0, 1350.0, 1550.0, 1750.0, 2100.0, 2450.0];
/// Old PotatoAlert win-rate bands, percent.
pub const WR_CUTS: [f64; 7] = [47.0, 49.0, 52.0, 54.0, 56.0, 60.0, 65.0];
/// Old PotatoAlert battle-count bands.
pub const BATTLE_CUTS: [f64; 5] = [2000.0, 5000.0, 9000.0, 14000.0, 20000.0];

/// 0 = below the first cut (red) .. cuts.len() = top band.
pub fn band(value: f64, cuts: &[f64]) -> u8 {
    cuts.iter().filter(|c| value >= **c).count() as u8
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ratios {
    pub damage: f64,
    pub frags: f64,
    pub wins: f64,
}

/// wows-numbers PR formula.
pub fn pr(r: Ratios) -> f64 {
    let n = |v: f64, floor: f64| ((v - floor) / (1.0 - floor)).max(0.0);
    700.0 * n(r.damage, 0.4) + 300.0 * n(r.frags, 0.1) + 150.0 * n(r.wins, 0.7)
}

/// Damage-only band: PR with frags and wins held at expectation (1.0 each → +450).
pub fn damage_band(damage_ratio: f64) -> u8 {
    band(pr(Ratios { damage: damage_ratio, frags: 1.0, wins: 1.0 }), &PR_CUTS)
}

pub fn shrink(n: f64, ship: f64, k: f64, prior: f64) -> f64 {
    (n * ship + k * prior) / (n + k)
}

fn valid_expected(e: &Expected) -> bool {
    e.damage > 0.0 && e.frags > 0.0 && e.win_rate > 0.0
}

/// Account-wide ratios summed over ships that have expected values, as wows-numbers does.
pub fn overall_ratios(ships: &HashMap<String, Combat>, expected: &ExpectedMap) -> Option<Ratios> {
    let (mut act, mut exp) = ([0.0f64; 3], [0.0f64; 3]);
    for (id, c) in ships {
        let Some(e) = expected.get(id).filter(|e| valid_expected(e)) else { continue };
        let b = c.battles as f64;
        act[0] += c.damage as f64;
        act[1] += c.frags as f64;
        act[2] += c.wins as f64;
        exp[0] += e.damage * b;
        exp[1] += e.frags * b;
        exp[2] += e.win_rate / 100.0 * b;
    }
    (exp.iter().all(|v| *v > 0.0)).then(|| Ratios { damage: act[0] / exp[0], frags: act[1] / exp[1], wins: act[2] / exp[2] })
}

/// Battles on the ships `overall_ratios` counts.
pub fn counted(ships: &HashMap<String, Combat>, expected: &ExpectedMap) -> f64 {
    ships.iter().filter(|(id, _)| expected.get(*id).is_some_and(valid_expected)).map(|(_, c)| c.battles as f64).sum()
}

pub fn padded(n: f64, value: f64, average: f64) -> f64 {
    (n * value + K_ACCOUNT * average) / (n + K_ACCOUNT)
}

/// Percent, with K_ACCOUNT battles at 50 % added.
pub fn padded_win_rate(wins: f64, battles: u64) -> f64 {
    let n = battles as f64;
    100.0 * padded(n, if battles > 0 { wins / n } else { 0.5 }, 0.5)
}

/// `overall_ratios` with K_ACCOUNT average battles added: what the account PR is made of. None without a counted battle.
pub fn account_ratios(ships: &HashMap<String, Combat>, expected: &ExpectedMap) -> Option<Ratios> {
    let n = counted(ships, expected);
    overall_ratios(ships, expected).map(|r| Ratios { damage: padded(n, r.damage, 1.0), frags: padded(n, r.frags, 1.0), wins: padded(n, r.wins, 1.0) })
}

/// What a ship of `ship_tier` is shrunk towards: the account's ships of tier >= ship_tier - TIER_GAP (all of them when
/// the ship's tier is unknown, 0), with K_ACCOUNT average battles added; average when none of them counts.
pub fn prior(ships: &HashMap<String, Combat>, expected: &ExpectedMap, tier: impl Fn(&str) -> Option<u8>, ship_tier: u8) -> Ratios {
    let near: HashMap<String, Combat> = ships.iter().filter(|(id, _)| ship_tier == 0 || tier(id).unwrap_or(0) as i32 >= ship_tier as i32 - TIER_GAP).map(|(id, c)| (id.clone(), *c)).collect();
    account_ratios(&near, expected).unwrap_or(Ratios { damage: 1.0, frags: 1.0, wins: 1.0 })
}

/// Win-rate prior (percent) for a ship of `ship_tier`: starts from `base_wr` (padded solo, or padded overall) and
/// removes the gap between the account's win rate over all ships and over those of tier >= ship_tier - TIER_GAP,
/// both padded with K_ACCOUNT battles at 50 %. Unknown ship tier (0) leaves `base_wr` unchanged.
pub fn prior_win_rate(base_wr: f64, ships: &HashMap<String, Combat>, tier: impl Fn(&str) -> Option<u8>, ship_tier: u8) -> f64 {
    if ship_tier == 0 {
        return base_wr.clamp(0.0, 100.0);
    }
    let (mut all_b, mut all_w, mut near_b, mut near_w) = (0u64, 0u64, 0u64, 0u64);
    for (id, c) in ships {
        if c.battles == 0 {
            continue;
        }
        all_b += c.battles;
        all_w += c.wins;
        if tier(id).unwrap_or(0) as i32 >= ship_tier as i32 - TIER_GAP {
            near_b += c.battles;
            near_w += c.wins;
        }
    }
    let all_tier_wr = padded_win_rate(all_w as f64, all_b);
    let near_tier_wr = padded_win_rate(near_w as f64, near_b);
    (base_wr - (all_tier_wr - near_tier_wr)).clamp(0.0, 100.0)
}

/// Battle-weighted tier over ships with a known tier.
pub fn average_tier(ships: &HashMap<String, Combat>, tier: impl Fn(&str) -> Option<u8>) -> Option<f64> {
    let (mut sum, mut battles) = (0.0, 0.0);
    for (id, c) in ships {
        if let Some(t) = tier(id) {
            sum += t as f64 * c.battles as f64;
            battles += c.battles as f64;
        }
    }
    (battles > 0.0).then(|| sum / battles)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShipScore {
    /// Shrunk ship win rate, percent.
    pub win_rate: f64,
    pub damage_ratio: f64,
    pub frags_ratio: f64,
    pub score: f64,
}

/// Ship-centred score: ship ratios shrunk toward the account (`prior`, its `wins` unused), damage fastest.
/// `prior_wr` is a percent (solo win rate when available).
pub fn ship_score(ship: Combat, e: Expected, prior: Option<Ratios>, prior_wr: f64) -> Option<ShipScore> {
    let n = ship.battles as f64;
    if !valid_expected(&e) {
        return None;
    }
    let own = (n > 0.0).then(|| Ratios { damage: ship.damage as f64 / n / e.damage, frags: ship.frags as f64 / n / e.frags, wins: 0.0 });
    let prior = prior.or(own)?;
    let own = own.unwrap_or(prior);
    let damage_ratio = shrink(n, own.damage, K_DAMAGE, prior.damage);
    let frags_ratio = shrink(n, own.frags, K_FRAGS, prior.frags);
    let win_rate = (ship.wins as f64 + K_WINS * prior_wr / 100.0) / (n + K_WINS) * 100.0;
    let score = pr(Ratios { damage: damage_ratio, frags: frags_ratio, wins: win_rate / e.win_rate });
    Some(ShipScore { win_rate, damage_ratio, frags_ratio, score })
}

#[cfg(test)]
mod tests {
    use super::*;

    const E: Expected = Expected { damage: 50_000.0, frags: 1.0, win_rate: 50.0 };

    fn combat(battles: u64, wins: u64, damage: u64, frags: u64) -> Combat {
        Combat { battles, wins, damage, frags, survived: 0 }
    }

    #[test]
    fn pr_formula() {
        assert_eq!(pr(Ratios { damage: 1.0, frags: 1.0, wins: 1.0 }), 1150.0);
        assert_eq!(pr(Ratios { damage: 0.3, frags: 0.0, wins: 0.5 }), 0.0);
        // 1.3 damage alone: 700 * 0.9/0.6 = 1050
        assert!((pr(Ratios { damage: 1.3, frags: 0.1, wins: 0.7 }) - 1050.0).abs() < 1e-9);
    }

    #[test]
    fn bands() {
        assert_eq!(band(749.0, &PR_CUTS), 0);
        assert_eq!(band(750.0, &PR_CUTS), 1);
        assert_eq!(band(2500.0, &PR_CUTS), 7);
        assert_eq!(band(55.0, &WR_CUTS), 4);
        assert_eq!(damage_band(1.0), 2); // 1150 → 1100..1350 band
    }

    #[test]
    fn shrink_weights_ship_damage_faster_than_wins() {
        let prior = Some(Ratios { damage: 1.0, frags: 1.0, wins: 1.0 });
        // 30 games at 1.3× damage, 80% wins
        let s = ship_score(combat(30, 24, 30 * 65_000, 30), E, prior, 50.0).unwrap();
        assert!((s.damage_ratio - 1.2).abs() < 1e-9); // (30*1.3 + 15*1.0)/45
        assert!((s.win_rate - 61.25).abs() < 1e-9); // (24 + 25)/80
        // no ship games → pure prior
        let z = ship_score(Combat::default(), E, prior, 50.0).unwrap();
        assert_eq!((z.damage_ratio, z.win_rate, z.score), (1.0, 50.0, 1150.0));
        // no prior and no ship games → unknown
        assert!(ship_score(Combat::default(), E, None, 50.0).is_none());
    }

    #[test]
    fn overall_and_tier() {
        let mut ships = HashMap::new();
        ships.insert("a".to_string(), combat(10, 5, 500_000, 10));
        ships.insert("b".to_string(), combat(30, 15, 3_000_000, 30));
        let mut exp = ExpectedMap::new();
        exp.insert("a".into(), E);
        exp.insert("b".into(), Expected { damage: 100_000.0, frags: 1.0, win_rate: 50.0 });
        let r = overall_ratios(&ships, &exp).unwrap();
        assert!((r.damage - 1.0).abs() < 1e-9 && (r.wins - 1.0).abs() < 1e-9);
        let t = average_tier(&ships, |id| Some(if id == "a" { 6 } else { 10 })).unwrap();
        assert!((t - 9.0).abs() < 1e-9);
    }

    #[test]
    fn prior_is_padded_and_counts_only_ships_within_two_tiers() {
        // 20 battles at 2.0 damage on a tier 6, 20 at 0.5 on a tier 4
        let ships = HashMap::from([("six".to_string(), combat(20, 10, 20 * 100_000, 20)), ("four".to_string(), combat(20, 10, 20 * 25_000, 20))]);
        let exp: ExpectedMap = ["six", "four"].iter().map(|id| (id.to_string(), E)).collect();
        let tier = |id: &str| Some(if id == "six" { 6 } else { 4 });
        assert!((prior(&ships, &exp, tier, 8).damage - 1.5).abs() < 1e-9); // (20·2 + 20·1) / 40
        assert!((prior(&ships, &exp, tier, 6).damage - 35.0 / 30.0).abs() < 1e-9); // (40·1.25 + 20) / 60
        assert_eq!(prior(&ships, &exp, tier, 9), Ratios { damage: 1.0, frags: 1.0, wins: 1.0 }); // nothing within two tiers
        assert!((prior(&ships, &exp, tier, 0).damage - 35.0 / 30.0).abs() < 1e-9); // unknown tier: everything
        assert!((account_ratios(&ships, &exp).unwrap().damage - 35.0 / 30.0).abs() < 1e-9);
        assert_eq!(padded_win_rate(0.0, 0), 50.0);
        assert!((padded_win_rate(1.0, 1) - 1100.0 / 21.0).abs() < 1e-9);
    }

    #[test]
    fn zero_expected_ship_is_skipped() {
        let valid_only = HashMap::from([("a".to_string(), combat(10, 5, 500_000, 10))]);
        let mut ships = valid_only.clone();
        ships.insert("z_all".to_string(), combat(20, 15, 2_000_000, 30));
        ships.insert("z_dmg".to_string(), combat(5, 5, 500_000, 10));
        ships.insert("neg_wr".to_string(), combat(5, 5, 500_000, 10));
        let exp = ExpectedMap::from([
            ("a".to_string(), E),
            ("z_all".to_string(), Expected { damage: 0.0, frags: 0.0, win_rate: 0.0 }),
            ("z_dmg".to_string(), Expected { damage: 0.0, frags: 1.0, win_rate: 50.0 }),
            ("neg_wr".to_string(), Expected { damage: 50_000.0, frags: 1.0, win_rate: -1.0 }),
        ]);

        let r = overall_ratios(&ships, &exp).unwrap();
        let vr = overall_ratios(&valid_only, &exp).unwrap();
        assert!((r.damage - vr.damage).abs() < 1e-9 && (r.frags - vr.frags).abs() < 1e-9 && (r.wins - vr.wins).abs() < 1e-9);
        assert!((r.damage - 1.0).abs() < 1e-9 && (r.frags - 1.0).abs() < 1e-9 && (r.wins - 1.0).abs() < 1e-9);
        assert_eq!(counted(&ships, &exp), 10.0);
        assert_eq!(account_ratios(&ships, &exp), account_ratios(&valid_only, &exp));

        let mut invalid_only = ships.clone();
        invalid_only.remove("a");
        assert!(overall_ratios(&invalid_only, &exp).is_none());
        assert_eq!(counted(&invalid_only, &exp), 0.0);
        assert!(account_ratios(&invalid_only, &exp).is_none());
        assert!(ship_score(combat(10, 5, 500_000, 10), Expected { damage: 0.0, frags: 0.0, win_rate: 0.0 }, None, 50.0).is_none());
    }

    #[test]
    fn prior_win_rate_removes_low_tier_gap_and_clamps() {
        let ships = HashMap::from([("t3".to_string(), combat(1000, 680, 0, 0)), ("t8".to_string(), combat(10, 4, 0, 0))]);
        let tier = |id: &str| match id { "t3" => Some(3), "t8" => Some(8), _ => None };
        // Low-tier monster: 1000 @ 68% T3, 10 @ 40% T8; solo base_wr = 68% -> gap removes the low-tier inflation.
        let base_wr = padded_win_rate(680.0, 1000);
        let got = prior_win_rate(base_wr, &ships, tier, 10);
        let want = base_wr - (padded_win_rate(684.0, 1010) - padded_win_rate(4.0, 10));
        assert!((got - want).abs() < 1e-12 && got < 50.0);
        // Unknown ship tier (0): unchanged.
        assert!((prior_win_rate(base_wr, &ships, tier, 0) - base_wr).abs() < 1e-12);
        // All ships near-tier (small N=10): exact identity == base_wr.
        let small = HashMap::from([("t8".to_string(), combat(10, 4, 0, 0))]);
        let small_base = padded_win_rate(4.0, 10);
        assert!((prior_win_rate(small_base, &small, tier, 10) - small_base).abs() < 1e-12);
        // No ships near-tier (sailing T10 with only T3 played): shifts base_wr back to 50% when base == all.
        let low_only = HashMap::from([("t3".to_string(), combat(1000, 680, 0, 0))]);
        assert!((prior_win_rate(base_wr, &low_only, tier, 10) - 50.0).abs() < 1e-12);
        // Zero-battle entries are skipped; ships without expected values still count by tier.
        let mut with_zero = ships.clone();
        with_zero.insert("zero".to_string(), combat(0, 5, 0, 0));
        assert!((prior_win_rate(base_wr, &with_zero, tier, 10) - want).abs() < 1e-12);
        let lesta_mix = HashMap::from([("t3".to_string(), combat(100, 70, 0, 0)), ("t8".to_string(), combat(1000, 550, 0, 0))]);
        assert!((prior_win_rate(padded_win_rate(620.0, 1100), &lesta_mix, tier, 10) - padded_win_rate(550.0, 1000)).abs() < 1e-12);
        // Clamping to [0, 100].
        assert_eq!(prior_win_rate(10.0, &ships, tier, 10), 0.0);
        let high_strong = HashMap::from([("t3".to_string(), combat(1000, 320, 0, 0)), ("t8".to_string(), combat(100, 70, 0, 0))]);
        assert_eq!(prior_win_rate(95.0, &high_strong, tier, 10), 100.0);
    }
}
