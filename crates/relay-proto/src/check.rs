use crate::{Account, Combat, DeepStats, Ships, Stats};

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

/// Frags of the ships can be off the account's total by this many (2 of 15 accounts on 2026-12-17 were off by one).
const FRAG_SLACK: u64 = 3;
/// Most per battle: damage and frags.
const MOST_DAMAGE: u64 = 700_000;
const MOST_FRAGS: u64 = 12;
const MOST_XP: u64 = 10_000;

/// Most random battles anyone can play in `secs` (the shortest battle with its queue is some three minutes).
pub fn most_battles(secs: u64) -> u64 {
    3 + secs / 180
}

/// An upload's own consistency: every ship added up gives the account's totals, the deep stats' battles are the
/// account's, and no count says more wins or survivals than battles.
pub fn sound(stats: &Stats) -> bool {
    let a = &stats.account;
    if a.hidden {
        return stats.ships.is_empty() && a.pvp == Combat::default();
    }
    let sum = stats.ships.values().fold(Combat::default(), |s, c| Combat { battles: s.battles + c.battles, wins: s.wins + c.wins, damage: s.damage + c.damage, frags: s.frags + c.frags, survived: s.survived + c.survived });
    let possible = |c: &Combat| c.wins <= c.battles && c.survived <= c.battles;
    let deep_ok = a.deep.as_ref().is_none_or(|d| !d.has_pvp || d.pvp_battles == a.pvp.battles);
    sum.battles == a.pvp.battles && sum.wins == a.pvp.wins && sum.damage == a.pvp.damage && sum.survived == a.pvp.survived && sum.frags.abs_diff(a.pvp.frags) <= FRAG_SLACK && possible(&a.pvp) && possible(&a.solo) && a.solo.battles <= a.pvp.battles && deep_ok
}

/// `new` is `old` plus `played` battles: every count went up by no more than those battles can give.
fn grew(old: &Combat, new: &Combat, played: u64) -> bool {
    let up = |o: u64, n: u64, most: u64| n >= o && n - o <= most;
    up(old.battles, new.battles, played) && up(old.wins, new.wins, played) && up(old.survived, new.survived, played) && up(old.damage, new.damage, played * MOST_DAMAGE) && up(old.frags, new.frags, played * MOST_FRAGS)
}

/// The deep numbers that only random battles move, and the ones that other modes move.
fn deep_split(d: &DeepStats) -> ([u64; 11], [u64; 5]) {
    (
        [d.pvp_battles, d.pvp_xp, d.damage_scouting, d.art_agro, d.torpedo_agro, d.capture_points, d.dropped_capture_points, d.main_hits, d.main_shots, d.div2_battles + d.div3_battles, d.div2_wins + d.div3_wins],
        [d.rank_battles, d.rank_wins, d.rank_xp, d.club_battles, d.club_wins],
    )
}

/// `old` was read `secs` before `new`.
pub fn compare(old: &Account, new: &Account, secs: u64) -> Verdict {
    if old.hidden != new.hidden {
        return Verdict::Unclear;
    }
    if old.hidden {
        return Verdict::Same;
    }
    let Some(played) = new.pvp.battles.checked_sub(old.pvp.battles) else { return Verdict::Contradicts };
    if played > most_battles(secs) {
        return Verdict::Contradicts;
    }
    // other modes keep going while random battles stand still
    let others_grew = |o: &[u64; 5], n: &[u64; 5]| o.iter().zip(n).all(|(o, n)| n >= o && n - o <= most_battles(secs) * MOST_XP);
    let deep = match (&old.deep, &new.deep) {
        (Some(o), Some(n)) => {
            let ((op, oo), (np, no)) = (deep_split(o), deep_split(n));
            let pvp = if played == 0 { op == np } else { op.iter().zip(&np).all(|(o, n)| n >= o) };
            o.created_at == n.created_at && pvp && others_grew(&oo, &no)
        }
        (None, None) => true,
        _ => false,
    };
    let xp = match (old.base_xp, new.base_xp) {
        (Some(o), Some(n)) => n >= o && n - o <= played * MOST_XP,
        (None, None) => true,
        _ => false,
    };
    if !(grew(&old.pvp, &new.pvp, played) && grew(&old.solo, &new.solo, played) && deep && xp) {
        return Verdict::Contradicts;
    }
    if played == 0 && old.pvp == new.pvp && old.solo == new.solo { Verdict::Same } else { Verdict::Later }
}

/// Two readings taken `at_a` and `at_b` (seconds, any clock), in whichever order they happened.
pub fn compare_at(a: &Account, at_a: u64, b: &Account, at_b: u64) -> Verdict {
    // the one with fewer battles is the earlier reading when the clocks say they were close
    let ((old, new), secs) = if (a.pvp.battles, at_a) <= (b.pvp.battles, at_b) { ((a, b), at_b.abs_diff(at_a)) } else { ((b, a), at_a.abs_diff(at_b)) };
    compare(old, new, secs)
}

/// A later upload against a checked earlier one: no ship lost anything.
pub fn ships_grew(old: &Ships, new: &Ships) -> bool {
    old.iter().all(|(id, o)| new.get(id).is_some_and(|n| n.battles >= o.battles && n.wins >= o.wins && n.damage >= o.damage && n.frags >= o.frags && n.survived >= o.survived))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(battles: u64, wins: u64, damage: u64) -> Account {
        let pvp = Combat { battles, wins, damage, frags: battles, survived: battles / 3 };
        let deep = DeepStats { created_at: Some(1), has_pvp: true, pvp_battles: battles, pvp_xp: battles * 1_500, ..Default::default() };
        Account { hidden: false, pvp, solo: Combat { battles: battles / 2, wins: wins / 2, ..Default::default() }, karma: Some(3), base_xp: Some(battles * 1_000), deep: Some(deep) }
    }

    fn stats(ships: &[(u64, u64, u64)]) -> Stats {
        let ships: Ships = ships.iter().enumerate().map(|(i, &(b, w, d))| (i.to_string(), Combat { battles: b, wins: w, damage: d, frags: b, survived: b / 3 })).collect();
        let (b, w, d) = ships.values().fold((0, 0, 0), |s, c| (s.0 + c.battles, s.1 + c.wins, s.2 + c.damage));
        let mut account = account(b, w, d);
        account.pvp.survived = ships.values().map(|c| c.survived).sum();
        Stats { account, ships }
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
        let mut seen = 0;
        for f in std::fs::read_dir(&dir).unwrap().flatten() {
            let name = f.file_name().into_string().unwrap();
            let Some(id) = name.strip_suffix(".acc.json") else { continue };
            let (acc, ships) = (read(f.path()), read(dir.join(format!("{id}.ships.json"))));
            let account = Account::from_vortex(&acc["data"][id]).unwrap();
            let ships = if account.hidden { Ships::new() } else { crate::vortex::parse_vortex_ships(&ships["data"][id]).unwrap() };
            assert!(sound(&Stats { account, ships }), "{id}");
            seen += 1;
        }
        assert!(seen > 0);
    }

    #[test]
    fn no_ship_loses_anything() {
        let old = stats(&[(30, 15, 1_000_000)]).ships;
        assert!(ships_grew(&old, &stats(&[(31, 15, 1_050_000)]).ships));
        assert!(!ships_grew(&old, &stats(&[(30, 14, 1_000_000)]).ships));
        assert!(!ships_grew(&old, &Ships::new()));
    }
}
