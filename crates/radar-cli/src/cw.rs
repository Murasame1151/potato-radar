//! Helpers for cross-server WG clan battles (mixed Asia/EU/NA accounts).
use radar_core::{arena, fetch, game};

pub(crate) fn is_wg_cw(arena: &arena::Arena, region: game::Region) -> bool {
    // Region can still be a previous game's guess. Only the client version identifies Lesta.
    arena.clan() && !arena.lesta() && region != game::Region::Cn
}

/// True when every non-bot seat has a verified account belonging to the battle's own realm.
pub(crate) fn all_in_region(arena: &arena::Arena, players: &[fetch::RawPlayer], region: game::Region) -> bool {
    arena.vehicles.len() == players.len() && players.iter().all(|p| p.status == fetch::Status::Bot || p.wg_region() == Some(region))
}

pub(crate) fn unresolved_row(p: &fetch::RawPlayer) -> fetch::RawPlayer {
    fetch::RawPlayer::new(&p.name)
}

/// Splits a plan into one sub-plan per WG realm while keeping original roster indices aligned,
/// plus indices whose account id/realm is missing or non-WG.
pub(crate) fn split_plan(plan: &fetch::Plan) -> (Vec<(game::Region, fetch::Plan)>, Vec<usize>) {
    let len = plan.players.len();
    let mut unresolved = Vec::new();
    let mut buckets: Vec<(game::Region, fetch::Plan)> = Vec::new();
    for i in 0..len {
        let want_stats = plan.need_stats[i];
        let want_extras = plan.need_extras[i];
        if !want_stats && !want_extras {
            continue;
        }
        let Some(target) = plan.players[i].wg_region() else {
            unresolved.push(i);
            continue;
        };
        let pos = match buckets.iter().position(|(r, _)| *r == target) {
            Some(pos) => pos,
            None => {
                let mut sub = plan.clone();
                sub.need_stats = vec![false; len];
                sub.need_extras = vec![false; len];
                buckets.push((target, sub));
                buckets.len() - 1
            }
        };
        buckets[pos].1.need_stats[i] = want_stats;
        buckets[pos].1.need_extras[i] = want_extras;
    }
    (buckets, unresolved)
}

/// Fetches a WG clan plan directly routed by each account's real realm, preserving original indices.
/// Unresolved seats fail locally without guessing by name. Returns how many stats lookups were asked.
pub(crate) async fn fetch_plan(
    clients: &fetch::Clients,
    battle_region: game::Region,
    plan: &fetch::Plan,
    opts: fetch::Options,
    mut on: impl FnMut(usize, fetch::Update),
) -> usize {
    let (plans, unresolved) = split_plan(plan);
    for i in unresolved {
        if plan.need_stats[i] {
            on(i, fetch::Update::Stats(unresolved_row(&plan.players[i])));
        }
        if plan.need_extras[i] {
            on(i, fetch::Update::Extras(None, None));
        }
    }
    let asked: usize = plans.iter().map(|(_, sub)| sub.need_stats.iter().filter(|n| **n).count()).sum();
    for (target, sub) in plans {
        let mut sub_clients = clients.clone();
        if target != battle_region {
            sub_clients.sink = None;
        }
        fetch::fetch_progressive(&sub_clients, target, &sub, opts, &mut on).await;
    }
    asked
}

/// True when a WG battle has at least one non-bot seat with a verified foreign WG account id.
pub(crate) fn has_foreign_wg(players: &[fetch::RawPlayer], region: game::Region) -> bool {
    region.is_wg() && players.iter().any(|p| p.status != fetch::Status::Bot && p.wg_region().is_some_and(|r| r != region))
}

/// Splits a non-CW WG plan into one sub-plan per WG realm while keeping original roster indices aligned.
/// Seats without a verified foreign WG realm stay in `home` so normal name lookup still applies.
pub(crate) fn split_wg_plan(home: game::Region, plan: &fetch::Plan) -> Vec<(game::Region, fetch::Plan)> {
    let len = plan.players.len();
    let mut buckets: Vec<(game::Region, fetch::Plan)> = Vec::new();
    for i in 0..len {
        let want_stats = plan.need_stats[i];
        let want_extras = plan.need_extras[i];
        if !want_stats && !want_extras {
            continue;
        }
        let target = plan.players[i].wg_region().unwrap_or(home);
        let pos = match buckets.iter().position(|(r, _)| *r == target) {
            Some(pos) => pos,
            None => {
                let mut sub = plan.clone();
                sub.need_stats = vec![false; len];
                sub.need_extras = vec![false; len];
                buckets.push((target, sub));
                buckets.len() - 1
            }
        };
        buckets[pos].1.need_stats[i] = want_stats;
        buckets[pos].1.need_extras[i] = want_extras;
    }
    buckets
}

/// Fetches a mixed-realm non-CW WG plan routed by each seat's real realm, preserving original indices.
pub(crate) async fn fetch_wg_plan(
    clients: &fetch::Clients,
    battle_region: game::Region,
    plan: &fetch::Plan,
    opts: fetch::Options,
    mut on: impl FnMut(usize, fetch::Update),
) -> usize {
    let plans = split_wg_plan(battle_region, plan);
    let asked: usize = plans.iter().map(|(_, sub)| sub.need_stats.iter().filter(|n| **n).count()).sum();
    for (target, sub) in plans {
        let mut sub_clients = clients.clone();
        if target != battle_region {
            sub_clients.sink = None;
        }
        fetch::fetch_progressive(&sub_clients, target, &sub, opts, &mut on).await;
    }
    asked
}
