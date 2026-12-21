use crate::{Account, Combat, DeepStats, PlayerClan, ShipDelta, Ships, Stats};

/// Two readings of one account, the earlier one first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// The same numbers (karma aside: it moves by itself).
    Same,
    /// The later one has played more, within what can be played in the time between.
    Later,
    /// Cannot both be true.
    Contradicts,
    /// Says nothing either way: the profile was hidden or opened in between.
    Unclear,
}

impl Verdict {
    pub fn agrees(self) -> bool {
        matches!(self, Verdict::Same | Verdict::Later)
    }
}

/// Frags of the ships can be below the account's total by this many (2 of 15 accounts on 2026-12-17 were off by one).
const FRAG_SLACK: u64 = 3;
/// 「信任」第 2 条): the ships lack some whole battles; or they have one or two extra lost ones with little damage; or
/// their frags run up to 15 over; and the account's damage stops at `DAMAGE_CAP`. User, 2026-12-18: "少的不超过 10 场或 0.5%".
const MOST_MISSING: u64 = 10;
/// ... or 1 / 200 (0.5%) of the account's battles, whichever is more.
const MISSING_SHARE: u64 = 200;
const MOST_EXTRA: u64 = 2;
/// Most damage per extra battle (seen: 71,485 for one).
const EXTRA_DAMAGE: u64 = 100_000;
/// Frags of the ships can be over the account's total by this many (seen: 15).
const FRAG_EXTRA: u64 = 20;
/// Vortex's account damage never reads more than this, whatever the ships add up to.
pub const DAMAGE_CAP: u64 = 4_000_000_001;
/// Most per battle: damage, frags, xp, and deep pvp counters.
const MOST_DAMAGE: u64 = 700_000;
const MOST_FRAGS: u64 = 12;
const MOST_XP: u64 = 10_000;
const DEEP_PVP_CAPS: [u64; 13] = [
    1,          // pvp_battles
    50_000,     // pvp_xp (premium_exp)
    1_000_000,  // damage_scouting
    20_000_000, // art_agro
    20_000_000, // torpedo_agro
    1_000,      // capture_points
    1_000,      // dropped_capture_points
    10_000,     // main_hits
    10_000,     // main_shots
    1,          // div2_battles
    1,          // div3_battles
    1,          // div2_wins
    1,          // div3_wins
];
const DEEP_OTHER_CAPS: [u64; 5] = [1, 1, 50_000, 1, 1];

/// Most random battles anyone can play in `secs` (the shortest battle with its queue is some three minutes).
pub fn most_battles(secs: u64) -> u64 {
    3 + secs / 180
}

/// Upper bound on WG/Lesta account and clan ids (`1..=10_000_000_000`).
pub const MAX_ACCOUNT_ID: u64 = 10_000_000_000;

/// Small clock-skew slack allowed for `Account::last_battle` on client uploads.
pub const LAST_BATTLE_SLACK: u64 = 300;

/// Checks that an uploaded `last_battle` is not in the future beyond `LAST_BATTLE_SLACK`.
pub fn last_battle_sound(last_battle: Option<u64>, now: u64) -> bool {
    last_battle.is_none_or(|t| t <= now.saturating_add(LAST_BATTLE_SLACK))
}

pub fn valid_account_id(id: u64) -> bool {
    (1..=MAX_ACCOUNT_ID).contains(&id)
}

/// Most bytes allowed in an untrusted `PlayerClan` tag or role string.
pub const MOST_CLAN_TAG: usize = 32;
pub const MOST_CLAN_ROLE: usize = 64;

/// Checks that an untrusted `PlayerClan` upload or verifier report has a valid clan id (or clean clanless fields)
/// and bounded, control-char-free strings.
pub fn clan_sound(c: &PlayerClan) -> bool {
    let id_ok = match c.clan_id {
        None => c.tag.is_none() && c.role.is_none() && c.joined_at.is_none(),
        Some(id) => u64::try_from(id).is_ok_and(valid_account_id),
    };
    let ok = |s: &Option<String>, max: usize| {
        s.as_deref().is_none_or(|v| v.len() <= max && !v.chars().any(char::is_control))
    };
    id_ok && ok(&c.tag, MOST_CLAN_TAG) && ok(&c.role, MOST_CLAN_ROLE)
}

/// Checks that a ship key is a canonical positive `u64` decimal string (no leading `'0'`, max 20 digits).
fn valid_ship_key(k: &str) -> bool {
    !k.is_empty()
        && k.len() <= 20
        && !k.starts_with('0')
        && k.bytes().all(|b| b.is_ascii_digit())
        && k.parse::<u64>().is_ok()
}

fn add_ship(s: Combat, c: &Combat) -> Option<Combat> {
    Some(Combat {
        battles: s.battles.checked_add(c.battles)?,
        wins: s.wins.checked_add(c.wins)?,
        damage: s.damage.checked_add(c.damage)?,
        frags: s.frags.checked_add(c.frags)?,
        survived: s.survived.checked_add(c.survived)?,
    })
}

/// A delta must explain the whole change. Full Vortex responses have looser rounding and missing-ship allowances.
pub fn merge_single_ship(base: &Stats, delta: &ShipDelta) -> Option<Stats> {
    let mut stats = Stats { account: delta.account.clone(), ships: Ships::new() };
    if !stats.account.hidden {
        let (id, new) = delta.ship.as_ref()?;
        if let Some(old) = base.ships.get(id) {
            if new.battles < old.battles || new.wins < old.wins || new.damage < old.damage
                || new.survived < old.survived || new.frags < old.frags
            {
                return None;
            }
        }
        stats.ships = base.ships.clone();
        stats.ships.insert(id.clone(), *new);
    }
    let sum = stats.ships.values().try_fold(Combat::default(), add_ship)?;
    let total = &stats.account.pvp;
    (sum.battles == total.battles && sum.wins == total.wins && sum.damage == total.damage
        && sum.survived == total.survived && sum.frags.abs_diff(total.frags) <= FRAG_SLACK
        && sound(&stats)).then_some(stats)
}

/// An upload's own consistency: every ship added up gives the account's totals, the deep stats' battles are the
/// account's, and no count says more wins or survivals than battles.
pub fn sound(stats: &Stats) -> bool {
    let a = &stats.account;
    if a.hidden {
        let deep_ok = a.deep.as_ref().is_none_or(|d| {
            !d.has_pvp && *d == DeepStats { created_at: d.created_at, ..Default::default() }
        });
        return stats.ships.is_empty()
            && a.pvp == Combat::default()
            && a.solo == Combat::default()
            && a.base_xp.is_none()
            && a.last_battle.is_none()
            && deep_ok;
    }
    let Some(sum) = stats.ships.values().try_fold(Combat::default(), add_ship) else {
        return false;
    };
    let possible = |c: &Combat| {
        c.wins <= c.battles
            && c.survived <= c.battles
            && c.damage <= c.battles.saturating_mul(MOST_DAMAGE)
            && c.frags <= c.battles.saturating_mul(MOST_FRAGS)
    };
    let deep_ok = a.deep.as_ref().is_none_or(|d| {
        d.has_pvp
            && d.pvp_battles == a.pvp.battles
            && d.div2_wins <= d.div2_battles
            && d.div3_wins <= d.div3_battles
            && d.rank_wins <= d.rank_battles
            && d.rank_damage.is_none_or(|dmg| dmg <= d.rank_battles.saturating_mul(MOST_DAMAGE))
            && d.club_wins <= d.club_battles
    });
    sums_fit(&sum, &a.pvp)
        && (a.pvp.battles == 0 || !stats.ships.is_empty())
        && possible(&a.pvp)
        && possible(&a.solo)
        && a.solo.battles <= a.pvp.battles
        && stats.ships.iter().all(|(k, c)| valid_ship_key(k) && c.battles > 0 && possible(c))
        && deep_ok
}

/// The ships' sum `s` against the account's `a`: equal, or off only the way vortex itself is (see `MOST_MISSING`):
/// `n` whole battles missing from the ships (every other count short by what `n` battles can give, never over), or
/// up to `MOST_EXTRA` extra lost battles; frags may also be up to `FRAG_EXTRA` over.
fn sums_fit(s: &Combat, a: &Combat) -> bool {
    let capped = a.damage == DAMAGE_CAP && s.damage >= DAMAGE_CAP;
    let frags_over_ok = s.frags <= a.frags.saturating_add(FRAG_EXTRA);
    if s.battles <= a.battles {
        let n = a.battles - s.battles;
        let short = |sv: u64, av: u64, most: u64| sv <= av && av - sv <= most;
        n <= MOST_MISSING.max(a.battles / MISSING_SHARE)
            && short(s.wins, a.wins, n)
            && short(s.survived, a.survived, n)
            && (capped || short(s.damage, a.damage, n.saturating_mul(MOST_DAMAGE)))
            && s.frags.saturating_add(n.saturating_mul(MOST_FRAGS)).saturating_add(FRAG_SLACK) >= a.frags
            && frags_over_ok
    } else {
        let n = s.battles - a.battles;
        let over = |sv: u64, av: u64, most: u64| sv >= av && sv - av <= most;
        n <= MOST_EXTRA
            && s.wins == a.wins
            && over(s.survived, a.survived, n)
            && (capped || over(s.damage, a.damage, n.saturating_mul(EXTRA_DAMAGE)))
            && s.frags.saturating_add(FRAG_SLACK) >= a.frags
            && frags_over_ok
    }
}

/// `new` is `old` plus `played` battles: every count went up by no more than those battles can give.
fn grew(old: &Combat, new: &Combat, played: u64) -> bool {
    let up = |o: u64, n: u64, most: u64| n >= o && n - o <= most;
    up(old.battles, new.battles, played)
        && up(old.wins, new.wins, played)
        && up(old.survived, new.survived, played)
        && up(old.damage, new.damage, played.saturating_mul(MOST_DAMAGE))
        && up(old.frags, new.frags, played.saturating_mul(MOST_FRAGS))
}

/// The deep numbers that only random battles move, and the ones that other modes move.
fn deep_split(d: &DeepStats) -> ([u64; 13], [u64; 5]) {
    (
        [
            d.pvp_battles,
            d.pvp_xp,
            d.damage_scouting,
            d.art_agro,
            d.torpedo_agro,
            d.capture_points,
            d.dropped_capture_points,
            d.main_hits,
            d.main_shots,
            d.div2_battles,
            d.div3_battles,
            d.div2_wins,
            d.div3_wins,
        ],
        [d.rank_battles, d.rank_wins, d.rank_xp, d.club_battles, d.club_wins],
    )
}

/// `old` was read `secs` before `new`.
pub fn compare(old: &Account, new: &Account, secs: u64) -> Verdict {
    if old.hidden != new.hidden {
        return Verdict::Unclear;
    }
    if old.hidden {
        let clean = |a: &Account| {
            a.pvp == Combat::default()
                && a.solo == Combat::default()
                && a.base_xp.is_none()
                && a.last_battle.is_none()
                && a.deep.as_ref().is_none_or(|d| !d.has_pvp && *d == DeepStats { created_at: d.created_at, ..Default::default() })
        };
        let created_ok = match (&old.deep, &new.deep) {
            (Some(o), Some(n)) => o.created_at == n.created_at,
            _ => true,
        };
        return if created_ok && clean(old) && clean(new) { Verdict::Same } else { Verdict::Contradicts };
    }
    let Some(played) = new.pvp.battles.checked_sub(old.pvp.battles) else { return Verdict::Contradicts };
    if played > most_battles(secs) {
        return Verdict::Contradicts;
    }
    // other modes keep going while random battles stand still
    let others_grew = |o: &[u64; 5], n: &[u64; 5]| o.iter().zip(n).zip(DEEP_OTHER_CAPS).all(|((o, n), cap)| n >= o && n - o <= most_battles(secs).saturating_mul(cap));
    let deep = match (&old.deep, &new.deep) {
        (Some(o), Some(n)) => {
            let ((op, oo), (np, no)) = (deep_split(o), deep_split(n));
            let pvp = if played == 0 {
                op == np
            } else {
                op.iter()
                    .zip(&np)
                    .zip(DEEP_PVP_CAPS)
                    .all(|((o, n), cap)| n >= o && n - o <= played.saturating_mul(cap))
                    && (!o.has_pvp || n.pvp_battles - o.pvp_battles == played)
                    && (n.div2_battles - o.div2_battles)
                        .checked_add(n.div3_battles - o.div3_battles)
                        .is_some_and(|d| d <= played)
                    && n.div2_wins - o.div2_wins <= n.div2_battles - o.div2_battles
                    && n.div3_wins - o.div3_wins <= n.div3_battles - o.div3_battles
            };
            let d_rank = n.rank_battles.saturating_sub(o.rank_battles);
            let rank_dmg_ok = match (o.rank_damage, n.rank_damage) {
                (Some(od), Some(nd)) => nd >= od && nd - od <= d_rank.saturating_mul(MOST_DAMAGE),
                // Like base_xp: only before the first ranked battle is a missing rank_damage known to be zero.
                (None, Some(nd)) if o.rank_battles == 0 => nd <= n.rank_battles.saturating_mul(MOST_DAMAGE),
                (Some(0), None) if o.rank_battles == 0 && n.rank_battles == 0 => true,
                (None, None) => true,
                _ => false,
            };
            o.has_pvp == n.has_pvp && o.created_at == n.created_at && pvp && others_grew(&oo, &no) && rank_dmg_ok
        }
        (None, None) => true,
        _ => false,
    };
    let xp = match (old.base_xp, new.base_xp) {
        (Some(o), Some(n)) => n >= o && n - o <= played.saturating_mul(MOST_XP),
        (None, None) => true,
        // Vortex omits pvp before the first random battle. Only then is the missing total known to be zero.
        (None, Some(n)) if old.pvp.battles == 0 && played > 0 => n <= played.saturating_mul(MOST_XP),
        // Otherwise one side with it and the other without is no match: a client could strip it from a true reading
        // (a verifier's reading would still "agree") or put any number against a record that has none. The price: an
        // anchor made from a public API pull has none, so an honest upload cannot vouch for itself against it and
        // waits for a referee; the next vortex pull of the account gives the anchor its number back.
        _ => false,
    };
    let last_battle_ok = match (old.last_battle, new.last_battle) {
        (Some(o), Some(n)) => n >= o,
        _ => true,
    };
    if !(grew(&old.pvp, &new.pvp, played) && grew(&old.solo, &new.solo, played) && deep && xp && last_battle_ok) {
        return Verdict::Contradicts;
    }
    if played == 0 && old.pvp == new.pvp && old.solo == new.solo { Verdict::Same } else { Verdict::Later }
}

/// Two readings taken `at_a` and `at_b` (seconds, any clock), in whichever order they happened.
pub fn compare_at(a: &Account, at_a: u64, b: &Account, at_b: u64) -> Verdict {
    let ((old, new), secs) = if at_a < at_b || (at_a == at_b && a.pvp.battles <= b.pvp.battles) {
        ((a, b), at_b - at_a)
    } else {
        ((b, a), at_a - at_b)
    };
    compare(old, new, secs)
}

/// A later upload against a checked earlier one that played `played` more battles: no ship lost anything, each
/// ship's counts grew within what its own new battles allow, and all per-ship battle increases fit within `played`.
pub fn ships_grew(old: &Ships, new: &Ships, played: u64) -> bool {
    if !old.keys().all(|id| new.contains_key(id)) {
        return false;
    }
    let zero = Combat::default();
    let mut total = 0u64;
    for (id, n) in new {
        if n.battles == 0 {
            return false;
        }
        let o = old.get(id).unwrap_or(&zero);
        let Some(delta) = n.battles.checked_sub(o.battles) else { return false };
        let Some(sum) = total.checked_add(delta) else { return false };
        if sum > played || !grew(o, n, delta) {
            return false;
        }
        total = sum;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(battles: u64, wins: u64, damage: u64) -> Account {
        let pvp = Combat { battles, wins, damage, frags: battles, survived: battles / 3 };
        let deep = DeepStats { created_at: Some(1), has_pvp: true, pvp_battles: battles, pvp_xp: battles * 1_500, ..Default::default() };
        Account { hidden: false, pvp, solo: Combat { battles: battles / 2, wins: wins / 2, ..Default::default() }, karma: Some(3), base_xp: Some(battles * 1_000), deep: Some(deep), last_battle: None }
    }

    fn stats(ships: &[(u64, u64, u64)]) -> Stats {
        let ships: Ships = ships.iter().enumerate().map(|(i, &(b, w, d))| ((i + 1).to_string(), Combat { battles: b, wins: w, damage: d, frags: b, survived: b / 3 })).collect();
        let (b, w, d) = ships.values().fold((0, 0, 0), |s, c| (s.0 + c.battles, s.1 + c.wins, s.2 + c.damage));
        let mut account = account(b, w, d);
        account.pvp.survived = ships.values().map(|c| c.survived).sum();
        Stats { account, ships }
    }

    #[test]
    fn single_ship_requires_exact_totals_and_monotone_counters() {
        let base = stats(&[(10, 4, 100_000), (5, 2, 50_000)]);
        let delta = |next: &Stats, ship: &str| crate::ShipDelta {
            id: 7, account: next.account.clone(), ship: Some((ship.into(), next.ships[ship])),
        };
        let next = stats(&[(11, 5, 120_000), (5, 2, 50_000)]);
        assert_eq!(merge_single_ship(&base, &delta(&next, "1")), Some(next.clone()));
        assert!(merge_single_ship(&base, &delta(&next, "2")).is_none());
        let new = stats(&[(10, 4, 100_000), (5, 2, 50_000), (1, 1, 400)]);
        assert_eq!(merge_single_ship(&base, &delta(&new, "3")), Some(new));
        let mut d = delta(&next, "1");
        d.account.pvp.frags += FRAG_SLACK;
        assert!(merge_single_ship(&base, &d).is_some());
        d.account.pvp.frags += 1;
        assert!(merge_single_ship(&base, &d).is_none());
        // Frag slack applies to the sum in either direction. Server-side growth limits are separate.
        let mut adjusted = delta(&base, "1");
        adjusted.ship.as_mut().unwrap().1.frags += 1;
        assert!(merge_single_ship(&base, &adjusted).is_some());
        let mut down = next;
        down.ships.get_mut("1").unwrap().damage = 99_999;
        down.account.pvp.damage = 149_999;
        assert!(sound(&down));
        assert!(merge_single_ship(&base, &delta(&down, "1")).is_none());
        let mut hidden = crate::ShipDelta { account: Account { hidden: true, ..Default::default() }, ..Default::default() };
        assert!(merge_single_ship(&base, &hidden).unwrap().ships.is_empty());
        hidden.account.pvp.battles = 1;
        assert!(merge_single_ship(&base, &hidden).is_none());
    }

    #[test]
    fn ships_adding_up_past_u64_are_not_sound() {
        // review of 95f164a (pre-existing): a crafted upload whose ships wrap around to the account's numbers
        let mut st = stats(&[(30, 15, 1_000_000)]);
        st.ships.insert("100".into(), Combat { battles: u64::MAX, wins: u64::MAX, damage: u64::MAX, frags: u64::MAX, survived: u64::MAX });
        st.ships.insert("101".into(), Combat { battles: 1, wins: 1, damage: 1, frags: 1, survived: 1 });
        assert!(!sound(&st));
    }

    #[test]
    fn the_ships_add_up_to_the_account() {
        let good = stats(&[(30, 15, 1_000_000), (9, 3, 200_000)]);
        assert!(sound(&good));
        // frags are allowed a few off (vortex does that), nothing else is
        let mut frags = good.clone();
        frags.account.pvp.frags += 1;
        assert!(sound(&frags));
        let mut damage = good.clone();
        damage.account.pvp.damage += 1;
        assert!(!sound(&damage));
        let mut ship = good.clone();
        ship.ships.get_mut("1").unwrap().wins += 1;
        assert!(!sound(&ship));
        let mut deep = good.clone();
        deep.account.deep.as_mut().unwrap().pvp_battles += 1;
        assert!(!sound(&deep));
        // hidden is only the flag
        assert!(sound(&Stats { account: Account { hidden: true, ..Default::default() }, ships: Ships::new() }));
        assert!(!sound(&Stats { account: Account { hidden: true, ..Default::default() }, ships: good.ships }));
    }

    /// An honest-looking account: the given ships plus the account's own totals moved by `f`.
    fn off(ships: &[(u64, u64, u64)], f: impl FnOnce(&mut Combat)) -> Stats {
        let mut s = stats(ships);
        f(&mut s.account.pvp);
        s.account.deep.as_mut().unwrap().pvp_battles = s.account.pvp.battles;
        s
    }

    #[test]
    fn vortex_own_gaps_pass_and_bigger_or_misshapen_ones_do_not() {
        // ships missing n whole battles: up to max(10, 0.5% of the account's battles)
        let lack = |n: u64, wins: u64, dmg: u64| move |a: &mut Combat| {
            a.battles += n;
            a.wins += wins;
            a.survived += n / 2;
            a.damage += dmg;
            a.frags += n;
        };
        assert!(sound(&off(&[(1000, 500, 40_000_000)], lack(10, 4, 400_000))));
        assert!(!sound(&off(&[(1000, 500, 40_000_000)], lack(11, 4, 400_000))));
        assert!(sound(&off(&[(10_000, 5_000, 400_000_000)], lack(50, 20, 2_000_000))));
        assert!(!sound(&off(&[(10_000, 5_000, 400_000_000)], lack(51, 20, 2_000_000))));
        // the other counts must be short by what those battles can give, never over
        assert!(!sound(&off(&[(1000, 500, 40_000_000)], lack(5, 6, 400_000))), "more wins missing than battles");
        assert!(!sound(&off(&[(1000, 500, 40_000_000)], lack(5, 2, 5 * MOST_DAMAGE + 1))), "more damage missing than 5 battles give");
        assert!(!sound(&off(&[(1000, 500, 40_000_000)], |a| {
            a.battles += 5;
            a.wins -= 1;
        })), "battles missing but wins over");
        // the same battles: only frags may be off (3 under, 20 over), and nothing else
        assert!(sound(&off(&[(1000, 500, 40_000_000)], |a| a.frags -= 20)));
        assert!(!sound(&off(&[(1000, 500, 40_000_000)], |a| a.frags -= 21)));
        assert!(sound(&off(&[(1000, 500, 40_000_000)], |a| a.frags += 3)));
        assert!(!sound(&off(&[(1000, 500, 40_000_000)], |a| a.frags += 4)));
        assert!(!sound(&off(&[(1000, 500, 40_000_000)], |a| a.wins += 1)));
        // ships with up to two extra lost battles of little damage
        let extra = |n: u64, wins: u64, dmg: u64| move |a: &mut Combat| {
            a.battles -= n;
            a.wins -= wins;
            a.damage -= dmg;
        };
        assert!(sound(&off(&[(1000, 500, 40_000_000)], extra(2, 0, 2 * EXTRA_DAMAGE))));
        assert!(!sound(&off(&[(1000, 500, 40_000_000)], extra(3, 0, 0))));
        assert!(!sound(&off(&[(1000, 500, 40_000_000)], extra(1, 1, 0))), "an extra battle that was won");
        assert!(!sound(&off(&[(1000, 500, 40_000_000)], extra(1, 0, EXTRA_DAMAGE + 1))));
        // the account's damage stopped at the cap while the ships run past it
        let mut capped = stats(&[(5_000, 2_600, 3_000_000_000), (4_000, 2_100, 2_500_000_000)]);
        capped.account.pvp.damage = DAMAGE_CAP;
        assert!(sound(&capped));
        capped.account.pvp.damage = DAMAGE_CAP - 1;
        assert!(!sound(&capped));
    }

    #[test]
    fn ship_rows_stay_within_per_battle_bounds() {
        let mut s = stats(&[(2, 1, 100_000), (2, 1, 100_000)]);
        // survived > battles on one ship while totals match
        s.ships.get_mut("1").unwrap().survived = 3;
        s.ships.get_mut("2").unwrap().survived = 0;
        s.account.pvp.survived = 3;
        assert!(!sound(&s));

        // damage > battles * MOST_DAMAGE on one ship while totals match
        let s = stats(&[(1, 1, 800_000), (9, 4, 200_000)]);
        assert!(!sound(&s));

        // frags > battles * MOST_FRAGS on one ship while totals match
        let mut s = stats(&[(1, 1, 100_000), (9, 4, 200_000)]);
        s.ships.get_mut("1").unwrap().frags = 13;
        s.ships.get_mut("2").unwrap().frags = 0;
        s.account.pvp.frags = 13;
        assert!(!sound(&s));

        // battles == 0 with non-zero damage while totals match
        let s = stats(&[(0, 0, 50_000), (10, 5, 50_000)]);
        assert!(!sound(&s));
    }

    #[test]
    fn a_later_reading_may_only_have_played_more() {
        let old = account(1000, 520, 60_000_000);
        assert_eq!(compare(&old, &old, 600), Verdict::Same);
        // karma moves by itself
        assert_eq!(compare(&old, &Account { karma: Some(9), ..old.clone() }, 0), Verdict::Same);
        // two battles in ten minutes
        let mut later = account(1002, 521, 60_150_000);
        later.deep.as_mut().unwrap().created_at = Some(1);
        assert_eq!(compare(&old, &later, 600), Verdict::Later);
        // fewer battles than before: cannot be
        assert_eq!(compare(&later, &old, 600), Verdict::Contradicts);
        // the same battles and other wins: the trick of saying one battle less and anything else is caught
        // once the next reading has as many battles
        assert_eq!(compare(&old, &account(1000, 530, 60_000_000), 600), Verdict::Contradicts);
        // fifty battles in ten minutes
        assert_eq!(compare(&old, &account(1050, 545, 62_000_000), 600), Verdict::Contradicts);
        // more wins than battles played
        let mut wins = later.clone();
        wins.pvp.wins = old.pvp.wins + 3;
        assert_eq!(compare(&old, &wins, 600), Verdict::Contradicts);
        // a ranked battle while random ones stand still
        let mut ranked = old.clone();
        ranked.deep.as_mut().unwrap().rank_battles += 1;
        assert_eq!(compare(&old, &ranked, 600), Verdict::Same);
        // the profile hidden in between: no verdict, nobody is blamed
        assert_eq!(compare(&old, &Account { hidden: true, ..Default::default() }, 60), Verdict::Unclear);
    }

    #[test]
    fn readings_are_put_in_order_by_their_battles() {
        let (a, b) = (account(1000, 520, 60_000_000), account(1001, 521, 60_050_000));
        assert_eq!(compare_at(&b, 100, &a, 40), Verdict::Later);
        assert_eq!(compare_at(&a, 40, &b, 100), Verdict::Later);
    }

    /// Real answers: `RELAY_SAMPLES=<dir of <id>.acc.json and <id>.ships.json> cargo test -p relay-proto -- --ignored`.
    /// Every one has to pass `sound`, or honest uploads would be turned away.
    #[test]
    #[ignore]
    fn real_answers_are_sound() {
        let Some(dir) = std::env::var_os("RELAY_SAMPLES").map(std::path::PathBuf::from) else {
            return eprintln!("skipped: no RELAY_SAMPLES");
        };
        let read = |p: std::path::PathBuf| serde_json::from_slice::<serde_json::Value>(&std::fs::read(p).unwrap()).unwrap();
        let (mut seen, mut unsound) = (0, Vec::new());
        for f in std::fs::read_dir(&dir).unwrap().flatten() {
            let name = f.file_name().into_string().unwrap();
            let Some(id) = name.strip_suffix(".acc.json") else { continue };
            let (acc, ships) = (read(f.path()), read(dir.join(format!("{id}.ships.json"))));
            let account = Account::from_vortex(&acc["data"][id]).unwrap();
            let ships = if account.hidden { Ships::new() } else { crate::vortex::parse_vortex_ships(&ships["data"][id]).unwrap() };
            if !sound(&Stats { account, ships }) {
                unsound.push(id.to_string());
            }
            seen += 1;
        }
        assert!(seen > 0);
        assert!(unsound.is_empty(), "{} of {seen} not sound: {unsound:?}", unsound.len());
    }

    #[test]
    fn no_ship_loses_anything() {
        let old = stats(&[(30, 15, 1_000_000)]).ships;
        assert!(ships_grew(&old, &stats(&[(31, 15, 1_050_000)]).ships, 1));
        assert!(!ships_grew(&old, &stats(&[(30, 14, 1_000_000)]).ships, 0));
        assert!(!ships_grew(&old, &Ships::new(), 0));
    }

    #[test]
    fn ships_grew_bounds_increases_by_account_and_ship_battles() {
        // 2008511299 shape: anchor has 475 battles in ships while account says 500; client adds a 25-battle ship with 0 played
        let anchor_ships = Ships::from([("1001".into(), Combat { battles: 475, wins: 266, damage: 24_018_087, frags: 419, survived: 189 })]);
        let mut forged = anchor_ships.clone();
        forged.insert("9999999".into(), Combat { battles: 25, wins: 14, damage: 981_913, frags: 31, survived: 11 });
        assert!(!ships_grew(&anchor_ships, &forged, 0));

        // Honest +2 battles on an existing ship or a new ship is allowed
        let mut honest = anchor_ships.clone();
        let c = honest.get_mut("1001").unwrap();
        c.battles += 2;
        c.wins += 1;
        c.damage += 120_000;
        c.frags += 2;
        c.survived += 1;
        assert!(ships_grew(&anchor_ships, &honest, 2));

        let mut honest_new = anchor_ships.clone();
        honest_new.insert("2002".into(), Combat { battles: 2, wins: 1, damage: 100_000, frags: 2, survived: 1 });
        assert!(ships_grew(&anchor_ships, &honest_new, 2));

        // Adding damage (or other counts) to a ship with 0 new battles is rejected even if total played > 0
        let two_ships = Ships::from([
            ("1001".into(), Combat { battles: 100, wins: 50, damage: 5_000_000, frags: 80, survived: 40 }),
            ("1002".into(), Combat { battles: 50, wins: 25, damage: 2_000_000, frags: 30, survived: 20 }),
        ]);
        let mut zero_battle_dmg = two_ships.clone();
        zero_battle_dmg.get_mut("1001").unwrap().damage += 50_000;
        zero_battle_dmg.get_mut("1002").unwrap().battles += 2;
        assert!(!ships_grew(&two_ships, &zero_battle_dmg, 2));

        // Excessive damage or wins for a ship's own battle increase is rejected
        let mut too_much_dmg = anchor_ships.clone();
        too_much_dmg.get_mut("1001").unwrap().battles += 1;
        too_much_dmg.get_mut("1001").unwrap().damage += MOST_DAMAGE + 1;
        assert!(!ships_grew(&anchor_ships, &too_much_dmg, 1));

        let mut too_many_wins = anchor_ships.clone();
        too_many_wins.get_mut("1001").unwrap().battles += 1;
        too_many_wins.get_mut("1001").unwrap().wins += 2;
        assert!(!ships_grew(&anchor_ships, &too_many_wins, 1));

        // Total battle increase overflow must not wrap around (deterministic for any HashMap order)
        let mut overflow = anchor_ships.clone();
        overflow.insert("x".into(), Combat { battles: u64::MAX / 2 + 1, ..Default::default() });
        overflow.insert("y".into(), Combat { battles: u64::MAX / 2 + 1, ..Default::default() });
        assert!(!ships_grew(&anchor_ships, &overflow, u64::MAX - 1));

        // Large played must not overflow `played * MOST_DAMAGE` / `MOST_FRAGS`
        let large = Ships::from([("x".into(), Combat { battles: u64::MAX / 2 + 1, damage: 1_000_000, frags: 5, ..Default::default() })]);
        assert!(ships_grew(&Ships::new(), &large, u64::MAX));
    }

    #[test]
    fn zero_battle_ship_is_rejected_by_ships_grew() {
        let anchor_ships = Ships::from([("1001".into(), Combat { battles: 100, wins: 50, damage: 5_000_000, frags: 80, survived: 40 })]);
        let mut with_zero = anchor_ships.clone();
        with_zero.insert("9999999".into(), Combat::default());
        assert!(!ships_grew(&anchor_ships, &with_zero, 0));
    }

    #[test]
    fn ship_keys_must_be_digits_and_have_battles() {
        let mut non_digit_zero = stats(&[(10, 5, 100_000)]);
        non_digit_zero.ships.insert("junk_0".into(), Combat::default());
        assert!(!sound(&non_digit_zero));

        let mut empty_key = stats(&[(10, 5, 100_000)]);
        empty_key.ships.insert(String::new(), Combat { battles: 1, wins: 0, damage: 0, frags: 0, survived: 0 });
        empty_key.account.pvp.battles += 1;
        empty_key.account.deep.as_mut().unwrap().pvp_battles += 1;
        assert!(!sound(&empty_key));

        let mut digit_zero = stats(&[(10, 5, 100_000)]);
        digit_zero.ships.insert("4181604048".into(), Combat::default());
        assert!(!sound(&digit_zero));

        let mut non_digit_nonzero = stats(&[(10, 5, 100_000)]);
        non_digit_nonzero.ships.insert("junk".into(), Combat { battles: 2, wins: 1, damage: 10_000, frags: 1, survived: 0 });
        non_digit_nonzero.account.pvp.battles += 2;
        non_digit_nonzero.account.pvp.wins += 1;
        non_digit_nonzero.account.pvp.damage += 10_000;
        non_digit_nonzero.account.pvp.frags += 1;
        non_digit_nonzero.account.deep.as_mut().unwrap().pvp_battles += 2;
        assert!(!sound(&non_digit_nonzero));
    }

    #[test]
    fn ship_sum_overflow_and_deep_bounds_are_rejected() {
        let b0 = u64::MAX / MOST_DAMAGE + 1;
        let b1 = 10;
        let ships: Ships = [
            ("1".to_string(), Combat { battles: b0, wins: 5, damage: u64::MAX, frags: 5, survived: 0 }),
            ("2".to_string(), Combat { battles: b1, wins: 5, damage: 200_001, frags: 5, survived: 0 }),
        ]
        .into_iter()
        .collect();
        let s = Stats {
            account: Account {
                hidden: false,
                pvp: Combat { battles: b0 + b1, wins: 10, damage: 200_000, frags: 10, survived: 0 },
                solo: Combat::default(),
                karma: Some(3),
                base_xp: None,
                deep: None,
                last_battle: None,
            },
            ships,
        };
        assert!(!sound(&s));

        let old = account(1000, 520, 60_000_000);
        let mut swapped = old.clone();
        swapped.deep.as_mut().unwrap().div2_battles = 10;
        let mut swapped_to_div3 = old.clone();
        swapped_to_div3.deep.as_mut().unwrap().div3_battles = 10;
        assert_eq!(compare(&swapped, &swapped_to_div3, 600), Verdict::Contradicts);

        // No-panic check for extreme u64 inputs (rejected earlier by DEEP_PVP_CAPS; div_sum_over_played below
        // exercises `div2 + div3 <= played`, and `checked_add` overflow is unreachable past `most_battles(u64::MAX)`).
        let mut overflow = account(1002, 521, 60_100_000);
        {
            let d = overflow.deep.as_mut().unwrap();
            d.div2_battles = u64::MAX;
            d.div3_battles = 1;
        }
        assert_eq!(compare(&old, &overflow, 600), Verdict::Contradicts);

        let mut div_sum_over_played = account(1002, 521, 60_100_000);
        {
            let d = div_sum_over_played.deep.as_mut().unwrap();
            d.div2_battles = 2;
            d.div3_battles = 1;
        }
        assert_eq!(compare(&old, &div_sum_over_played, 600), Verdict::Contradicts);

        let mut spike = account(1001, 521, 60_050_000);
        spike.deep.as_mut().unwrap().art_agro = 30_000_000;
        assert_eq!(compare(&old, &spike, 600), Verdict::Contradicts);

        let mut two_divs_in_one_battle = account(1001, 521, 60_050_000);
        {
            let d = two_divs_in_one_battle.deep.as_mut().unwrap();
            d.div2_battles = 1;
            d.div3_battles = 1;
        }
        assert_eq!(compare(&old, &two_divs_in_one_battle, 600), Verdict::Contradicts);
    }

    #[test]
    fn clan_sound_bounds_length_and_rejects_control_chars() {
        let base = PlayerClan::default();
        assert!(clan_sound(&base));
        let with_id = PlayerClan { clan_id: Some(42), ..Default::default() };
        assert!(clan_sound(&PlayerClan {
            clan_id: Some(42),
            tag: Some("A".repeat(MOST_CLAN_TAG)),
            role: Some("r".repeat(MOST_CLAN_ROLE)),
            joined_at: Some(1_700_000_000),
        }));
        assert!(clan_sound(&PlayerClan { clan_id: Some(1), ..Default::default() }));
        assert!(clan_sound(&PlayerClan { clan_id: Some(MAX_ACCOUNT_ID as i64), ..Default::default() }));
        for bad_id in [0, -1, MAX_ACCOUNT_ID as i64 + 1, i64::MAX] {
            assert!(!clan_sound(&PlayerClan { clan_id: Some(bad_id), ..Default::default() }), "clan_id={bad_id} must be rejected");
        }
        assert!(!clan_sound(&PlayerClan { tag: Some("TAG".into()), ..base.clone() }));
        assert!(!clan_sound(&PlayerClan { role: Some("private".into()), ..base.clone() }));
        assert!(!clan_sound(&PlayerClan { joined_at: Some(1_700_000_000), ..base.clone() }));

        assert!(!clan_sound(&PlayerClan { tag: Some("A".repeat(MOST_CLAN_TAG + 1)), ..with_id.clone() }));
        assert!(!clan_sound(&PlayerClan { role: Some("r".repeat(MOST_CLAN_ROLE + 1)), ..with_id.clone() }));
        for bad in ["a\nb", "a\rb", "a\0b", "a\tb", "a\x1bb"] {
            assert!(!clan_sound(&PlayerClan { tag: Some(bad.into()), ..with_id.clone() }));
            assert!(!clan_sound(&PlayerClan { role: Some(bad.into()), ..with_id.clone() }));
        }
    }

    #[test]
    fn public_account_with_battles_requires_non_empty_ships() {
        for battles in [1u64, 5, 10] {
            let s = Stats {
                account: Account {
                    hidden: false,
                    pvp: Combat { battles, wins: 0, damage: 0, frags: 0, survived: 0 },
                    solo: Combat::default(),
                    karma: None,
                    base_xp: None,
                    deep: None,
                    last_battle: None,
                },
                ships: Ships::new(),
            };
            assert!(!sound(&s), "battles={battles} with empty ships must be rejected");
        }
        let zero = Stats { account: Account::default(), ships: Ships::new() };
        assert!(sound(&zero));
    }

    #[test]
    fn ship_keys_reject_zero_leading_zero_and_oversize_digits() {
        for bad in ["0", "0123", "+123", &"1".repeat(21), "99999999999999999999"] {
            let mut ships = Ships::new();
            ships.insert(bad.into(), Combat { battles: 1, wins: 0, damage: 0, frags: 0, survived: 0 });
            let s = Stats {
                account: Account {
                    hidden: false,
                    pvp: Combat { battles: 1, wins: 0, damage: 0, frags: 0, survived: 0 },
                    solo: Combat::default(),
                    karma: None,
                    base_xp: None,
                    deep: None,
                    last_battle: None,
                },
                ships,
            };
            assert!(!sound(&s), "ship key {bad:?} must be rejected");
        }
        for good in ["1".to_string(), u64::MAX.to_string()] {
            let mut ships = Ships::new();
            ships.insert(good.clone(), Combat { battles: 1, wins: 0, damage: 0, frags: 0, survived: 0 });
            let s = Stats {
                account: Account {
                    hidden: false,
                    pvp: Combat { battles: 1, wins: 0, damage: 0, frags: 0, survived: 0 },
                    solo: Combat::default(),
                    karma: None,
                    base_xp: None,
                    deep: None,
                    last_battle: None,
                },
                ships,
            };
            assert!(sound(&s), "ship key {good:?} must be accepted");
        }
    }

    #[test]
    fn isolated_non_damage_ship_sum_overflows_are_rejected() {
        let make = |ships: Ships, pvp: Combat| Stats {
            account: Account { hidden: false, pvp, solo: Combat::default(), karma: None, base_xp: None, deep: None, last_battle: None },
            ships,
        };

        // battles-only overflow (damage == 0)
        let b1 = u64::MAX / 2 + 5;
        let b2 = u64::MAX / 2 + 5;
        let s_battles = make(
            Ships::from([
                ("1".into(), Combat { battles: b1, wins: 0, damage: 0, frags: 0, survived: 0 }),
                ("2".into(), Combat { battles: b2, wins: 0, damage: 0, frags: 0, survived: 0 }),
            ]),
            Combat { battles: 8, wins: 0, damage: 0, frags: 0, survived: 0 },
        );
        assert!(!sound(&s_battles));

        // frags-only overflow (damage == 0)
        let fb = u64::MAX / 4;
        let f1 = u64::MAX / 2 + 10;
        let f2 = u64::MAX / 2 + 10;
        let s_frags = make(
            Ships::from([
                ("1".into(), Combat { battles: fb, wins: 0, damage: 0, frags: f1, survived: 0 }),
                ("2".into(), Combat { battles: fb, wins: 0, damage: 0, frags: f2, survived: 0 }),
            ]),
            Combat { battles: fb * 2, wins: 0, damage: 0, frags: 18, survived: 0 },
        );
        assert!(!sound(&s_frags));

        // Valid rows with wins == battles / survived == battles also overflow battles; invalid rows below isolate
        // `wins.checked_add` and `survived.checked_add` in `try_fold` without overflowing `battles`.
        let w1 = u64::MAX / 2 + 5;
        let w2 = u64::MAX / 2 + 5;
        let s_wins = make(
            Ships::from([
                ("1".into(), Combat { battles: w1, wins: w1, damage: 0, frags: 0, survived: 0 }),
                ("2".into(), Combat { battles: w2, wins: w2, damage: 0, frags: 0, survived: 0 }),
            ]),
            Combat { battles: 8, wins: 8, damage: 0, frags: 0, survived: 0 },
        );
        assert!(!sound(&s_wins));

        let s_wins_only = make(
            Ships::from([
                ("1".into(), Combat { battles: 1, wins: w1, damage: 0, frags: 0, survived: 0 }),
                ("2".into(), Combat { battles: 1, wins: w2, damage: 0, frags: 0, survived: 0 }),
            ]),
            Combat { battles: 2, wins: 2, damage: 0, frags: 0, survived: 0 },
        );
        assert!(!sound(&s_wins_only));

        let sv1 = u64::MAX / 2 + 5;
        let sv2 = u64::MAX / 2 + 5;
        let s_survived = make(
            Ships::from([
                ("1".into(), Combat { battles: sv1, wins: 0, damage: 0, frags: 0, survived: sv1 }),
                ("2".into(), Combat { battles: sv2, wins: 0, damage: 0, frags: 0, survived: sv2 }),
            ]),
            Combat { battles: 8, wins: 0, damage: 0, frags: 0, survived: 8 },
        );
        assert!(!sound(&s_survived));

        let s_survived_only = make(
            Ships::from([
                ("1".into(), Combat { battles: 1, wins: 0, damage: 0, frags: 0, survived: sv1 }),
                ("2".into(), Combat { battles: 1, wins: 0, damage: 0, frags: 0, survived: sv2 }),
            ]),
            Combat { battles: 2, wins: 0, damage: 0, frags: 0, survived: 2 },
        );
        assert!(!sound(&s_survived_only));
    }

    #[test]
    fn only_a_zero_battle_baseline_can_gain_missing_base_xp() {
        let zero = Account { base_xp: None, ..account(0, 0, 0) };
        let first = account(1, 1, 50_000);
        assert_eq!(compare(&zero, &first, 600), Verdict::Later);
        assert_eq!(compare(&zero, &account(0, 0, 0), 600), Verdict::Contradicts);
        assert_eq!(compare(&zero, &Account { base_xp: Some(MOST_XP + 1), ..first }, 600), Verdict::Contradicts);
        let with = account(100, 50, 5_000_000);
        let later = account(105, 52, 5_300_000);
        let without = |a: &Account| Account { base_xp: None, ..a.clone() };
        // both without it: compared on the rest (a client falling back to the public API, an anchor made from one)
        assert_eq!(compare(&without(&with), &without(&later), 3_600), Verdict::Later);
        // one without it: never a match, either way round: stripped from a true reading, or invented against none
        assert_eq!(compare(&without(&with), &later, 3_600), Verdict::Contradicts);
        assert_eq!(compare(&with, &without(&later), 3_600), Verdict::Contradicts);
        assert_eq!(compare(&without(&with), &Account { base_xp: Some(u64::MAX), ..later.clone() }, 3_600), Verdict::Contradicts);
        // both with it: held to its growth
        assert_eq!(compare(&with, &Account { base_xp: Some(1), ..later }, 3_600), Verdict::Contradicts);
    }

    #[test]
    fn compare_both_hidden_checks_clean_fields_and_created_at() {
        let hidden = |created_at: Option<i64>| Account {
            hidden: true,
            deep: created_at.map(|c| DeepStats { created_at: Some(c), has_pvp: false, ..Default::default() }),
            ..Default::default()
        };
        let clean_a = hidden(Some(1_700_000_000));
        assert_eq!(compare(&clean_a, &clean_a, 600), Verdict::Same);
        assert_eq!(compare(&clean_a, &hidden(None), 600), Verdict::Same);
        assert_eq!(compare(&hidden(None), &clean_a, 600), Verdict::Same);
        assert_eq!(compare(&clean_a, &hidden(Some(1_700_000_001)), 600), Verdict::Contradicts);

        let mut dirty_pvp = clean_a.clone();
        dirty_pvp.pvp.battles = 1;
        assert_eq!(compare(&clean_a, &dirty_pvp, 600), Verdict::Contradicts);
        assert_eq!(compare(&dirty_pvp, &clean_a, 600), Verdict::Contradicts);

        let mut dirty_solo = clean_a.clone();
        dirty_solo.solo.battles = 1;
        assert_eq!(compare(&clean_a, &dirty_solo, 600), Verdict::Contradicts);
        assert_eq!(compare(&dirty_solo, &clean_a, 600), Verdict::Contradicts);

        let mut dirty_xp = clean_a.clone();
        dirty_xp.base_xp = Some(100);
        assert_eq!(compare(&clean_a, &dirty_xp, 600), Verdict::Contradicts);
        assert_eq!(compare(&dirty_xp, &clean_a, 600), Verdict::Contradicts);

        let mut dirty_has_pvp = clean_a.clone();
        dirty_has_pvp.deep.as_mut().unwrap().has_pvp = true;
        assert_eq!(compare(&clean_a, &dirty_has_pvp, 600), Verdict::Contradicts);
        assert_eq!(compare(&dirty_has_pvp, &clean_a, 600), Verdict::Contradicts);

        let mut dirty_deep_battles = clean_a.clone();
        dirty_deep_battles.deep.as_mut().unwrap().pvp_battles = 5;
        assert_eq!(compare(&clean_a, &dirty_deep_battles, 600), Verdict::Contradicts);
        assert_eq!(compare(&dirty_deep_battles, &clean_a, 600), Verdict::Contradicts);
    }

    #[test]
    fn hidden_account_with_last_battle_is_unsound_and_contradicts() {
        let clean = Account { hidden: true, ..Default::default() };
        let dirty = Account { hidden: true, last_battle: Some(1), ..Default::default() };
        assert!(sound(&Stats { account: clean.clone(), ships: Ships::new() }));
        assert!(!sound(&Stats { account: dirty.clone(), ships: Ships::new() }));
        assert_eq!(compare(&clean, &dirty, 600), Verdict::Contradicts);
        assert_eq!(compare(&dirty, &clean, 600), Verdict::Contradicts);
    }

    #[test]
    fn compare_at_orders_pins_but_still_rejects_one_sided_xp() {
        let actual = Account { last_battle: Some(20_000), ..account(100, 50, 5_000_000) };
        for last_battle in [Some(1), None, Some(30_000)] {
            let other = Account { last_battle, ..actual.clone() };
            assert_eq!(compare_at(&actual, 30_000, &other, 30_001), if last_battle == Some(1) { Verdict::Contradicts } else { Verdict::Same });
            assert_eq!(compare_at(&other, 30_000, &actual, 30_001), if last_battle == Some(30_000) { Verdict::Contradicts } else { Verdict::Same });
            let no_xp = Account { base_xp: None, ..other };
            assert_eq!(compare_at(&no_xp, 30_000, &actual, 30_001), Verdict::Contradicts);
        }
        assert_eq!(compare_at(&actual, 30_000, &actual, 30_001), Verdict::Same);
    }

    #[test]
    fn last_battle_cannot_go_backwards_but_may_advance_without_random_battles() {
        let base = Account { last_battle: Some(1_000), ..account(100, 50, 5_000_000) };
        let older = Account { last_battle: Some(999), ..base.clone() };
        let older_more_battles = Account { last_battle: Some(999), ..account(101, 51, 5_050_000) };
        let advanced = Account { last_battle: Some(2_000), ..base.clone() };
        let missing = Account { last_battle: None, ..base.clone() };

        assert_eq!(compare(&base, &older, 600), Verdict::Contradicts);
        assert_eq!(compare(&base, &older_more_battles, 600), Verdict::Contradicts);
        assert_eq!(compare(&base, &base, 600), Verdict::Same);
        // Vortex's last_battle_time moves on any mode, not only random battles.
        assert_eq!(compare(&base, &advanced, 600), Verdict::Same);
        // Older clients omit last_battle.
        assert_eq!(compare(&base, &missing, 600), Verdict::Same);
        assert_eq!(compare(&missing, &base, 600), Verdict::Same);

        let now = 1_797_600_000;
        assert!(last_battle_sound(None, now));
        assert!(last_battle_sound(Some(now + LAST_BATTLE_SLACK), now));
        assert!(!last_battle_sound(Some(now + LAST_BATTLE_SLACK + 1), now));
    }

    #[test]
    fn rank_damage_increase_is_bounded_by_rank_battles_played() {
        let mut old = account(100, 50, 5_000_000);
        old.deep.as_mut().unwrap().rank_battles = 10;
        old.deep.as_mut().unwrap().rank_damage = Some(500_000);

        // 0 ranked battles played -> >0 rank_damage increase contradicts
        let mut zero_battles_dmg = old.clone();
        zero_battles_dmg.deep.as_mut().unwrap().rank_damage = Some(500_001);
        assert_eq!(compare(&old, &zero_battles_dmg, 600), Verdict::Contradicts);

        // 1 ranked battle played -> >700_000 rank_damage increase contradicts even if secs allows 3+ battles
        let mut one_battle_huge = old.clone();
        one_battle_huge.deep.as_mut().unwrap().rank_battles = 11;
        one_battle_huge.deep.as_mut().unwrap().rank_damage = Some(500_000 + MOST_DAMAGE + 1);
        assert_eq!(compare(&old, &one_battle_huge, 600), Verdict::Contradicts);

        // 1 ranked battle played -> <=700_000 rank_damage increase is accepted
        let mut one_battle_ok = old.clone();
        one_battle_ok.deep.as_mut().unwrap().rank_battles = 11;
        one_battle_ok.deep.as_mut().unwrap().rank_damage = Some(500_000 + 250_000);
        assert_eq!(compare(&old, &one_battle_ok, 600), Verdict::Same);
    }

    #[test]
    fn only_a_zero_ranked_baseline_can_gain_missing_rank_damage() {
        let with_rank = |pvp_battles: u64, rank_battles: u64, rank_damage: Option<u64>| {
            let mut a = account(pvp_battles, pvp_battles / 2, pvp_battles * 50_000);
            let d = a.deep.as_mut().unwrap();
            d.rank_battles = rank_battles;
            d.rank_damage = rank_damage;
            a
        };

        // (None, Some) with o.rank_battles == 0: allowed up to n.rank_battles * MOST_DAMAGE
        let zero_none = with_rank(100, 0, None);
        assert_eq!(compare(&zero_none, &with_rank(100, 0, Some(0)), 600), Verdict::Same);
        assert_eq!(compare(&zero_none, &with_rank(100, 0, Some(1)), 600), Verdict::Contradicts);
        assert_eq!(compare(&zero_none, &with_rank(100, 1, Some(120_000)), 600), Verdict::Same);
        assert_eq!(compare(&zero_none, &with_rank(100, 1, Some(MOST_DAMAGE)), 600), Verdict::Same);
        assert_eq!(compare(&zero_none, &with_rank(100, 1, Some(MOST_DAMAGE + 1)), 600), Verdict::Contradicts);

        // (None, Some) with o.rank_battles > 0: contradicts (prevents forging against pre-v0.1.16 None)
        let old_none = with_rank(100, 10, None);
        assert_eq!(compare(&old_none, &with_rank(100, 10, Some(500_000)), 600), Verdict::Contradicts);
        assert_eq!(compare(&old_none, &with_rank(100, 11, Some(11 * MOST_DAMAGE)), 600), Verdict::Contradicts);
        assert_eq!(compare(&old_none, &with_rank(100, 10, Some(0)), 600), Verdict::Contradicts);

        // (Some, None): allowed only when both readings have 0 ranked battles and 0 damage (symmetric with (None, Some(0)))
        let old_some = with_rank(100, 10, Some(500_000));
        assert_eq!(compare(&old_some, &with_rank(100, 10, None), 600), Verdict::Contradicts);
        assert_eq!(compare(&old_some, &with_rank(100, 11, None), 600), Verdict::Contradicts);
        assert_eq!(compare(&with_rank(100, 0, Some(0)), &zero_none, 600), Verdict::Same);
        assert_eq!(compare(&with_rank(100, 0, Some(0)), &with_rank(100, 1, None), 600), Verdict::Contradicts);
        assert_eq!(compare(&with_rank(100, 0, Some(1)), &zero_none, 600), Verdict::Contradicts);

        // (None, None): accepted across zero and non-zero ranked baselines
        assert_eq!(compare(&zero_none, &with_rank(100, 0, None), 600), Verdict::Same);
        assert_eq!(compare(&old_none, &with_rank(100, 11, None), 600), Verdict::Same);
        assert_eq!(compare(&old_none, &with_rank(101, 11, None), 600), Verdict::Later);

        // compare_at rejects both directions when one side omits rank_damage on a non-zero ranked account
        assert_eq!(compare_at(&old_some, 1_000, &old_none, 1_060), Verdict::Contradicts);
        assert_eq!(compare_at(&old_none, 1_000, &old_some, 1_060), Verdict::Contradicts);
    }
}
