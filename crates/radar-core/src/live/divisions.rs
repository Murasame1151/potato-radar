//! pulls (`radar_model_sys::Pull`) at even odds, the divisions sorted into 大佬车 / 普通车 / 玩具车 with their 核心.
use radar_model_sys::Pull;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// One player's pull: points of win chance his side would lose, at even odds, with an average player in his seat;
/// below zero he holds it back. An enemy's is for the enemy side.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlayerPull {
    pub account: i64,
    pub points: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// 大佬车
    Boss,
    /// 普通车
    Plain,
    /// 玩具车
    Toy,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Division {
    pub ally: bool,
    pub accounts: Vec<i64>,
    /// The whole division's pull, as `PlayerPull::points`.
    pub points: f64,
    /// The members' division win rate (`Inputs::div_wr`, padded), averaged, leaving out members with 0 division
    /// battles; None when none of them shows a real record.
    pub record: Option<f64>,
    pub kind: Kind,
    /// The member whose pull alone is the largest.
    pub core: Option<i64>,
}

/// (大佬车: points at least, record at least; 玩具车: points at most, record below) by size. Two and three of the
/// the median and the bottom fifth of the record; a three-player division at no pull at all is already a toy.
const CUTS: [(usize, [f64; 4]); 2] = [(2, [15.0, 52.0, -8.0, 46.0]), (3, [24.0, 56.0, 0.0, 49.0])];

pub fn points(logit: f64) -> f64 {
    100.0 / (1.0 + (-logit).exp()) - 50.0
}

fn kind(size: usize, points: f64, record: Option<f64>) -> Kind {
    let [boss, boss_wr, toy, toy_wr] = CUTS.iter().find(|c| c.0 == size.min(3)).map_or(CUTS[0].1, |c| c.1);
    if points <= toy || record.is_some_and(|r| r < toy_wr) {
        Kind::Toy
    } else if points >= boss && record.is_none_or(|r| r >= boss_wr) {
        Kind::Boss
    } else {
        Kind::Plain
    }
}

/// Each ready account's division win rate, leaving out accounts with 0 division battles (whose `div_wr` is the pad alone).
pub fn rates(players: &[radar_model_sys::SeatPlayer]) -> HashMap<i64, f64> {
    players
        .iter()
        .filter(|p| p.status == 0 && p.div_battles != Some(0))
        .filter_map(|p| Some((p.account_id.as_deref()?.parse().ok()?, p.div_wr?)))
        .collect()
}

/// Everyone's pull and the divisions, from the win module's pulls and each account's division win rate.
pub fn read(pulls: &[Pull], div_wr: &HashMap<i64, f64>) -> (Vec<PlayerPull>, Vec<Division>) {
    let players: Vec<PlayerPull> = pulls.iter().filter(|p| p.accounts.len() == 1).map(|p| PlayerPull { account: p.accounts[0], points: points(p.logit) }).collect();
    let divisions = pulls
        .iter()
        .filter(|p| p.accounts.len() > 1)
        .map(|d| {
            let wr: Vec<f64> = d.accounts.iter().filter_map(|a| div_wr.get(a).copied()).collect();
            let record = (!wr.is_empty()).then(|| wr.iter().sum::<f64>() / wr.len() as f64);
            let core = players.iter().filter(|p| d.accounts.contains(&p.account)).max_by(|a, b| a.points.total_cmp(&b.points)).map(|p| p.account);
            let points = points(d.logit);
            Division { ally: d.ally, accounts: d.accounts.clone(), points, record, kind: kind(d.accounts.len(), points, record), core }
        })
        .collect();
    (players, divisions)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pull(accounts: &[i64], ally: bool, logit: f64) -> Pull {
        Pull { accounts: accounts.to_vec(), ally, logit }
    }

    #[test]
    fn points_are_the_chance_moved_at_even_odds() {
        assert_eq!(points(0.0), 0.0);
        assert!((points(0.4) - 9.868).abs() < 1e-3 && (points(-0.4) + 9.868).abs() < 1e-3);
    }

    #[test]
    fn divisions_get_their_kind_and_core() {
        let pulls = [
            pull(&[1], true, 0.5),
            pull(&[2], true, 0.2),
            pull(&[3], false, 0.1),
            pull(&[4], false, 0.6),
            pull(&[5], false, 0.3),
            pull(&[6], true, -0.3),
            pull(&[7], true, -0.1),
            pull(&[1, 2], true, 0.62),
            pull(&[3, 4, 5], false, 1.1),
            pull(&[6, 7], true, -0.4),
        ];
        let wr = HashMap::from([(1, 55.0), (2, 53.0), (3, 60.0), (4, 58.0), (5, 54.0), (6, 51.0)]);
        let (players, divisions) = read(&pulls, &wr);
        assert_eq!(players.len(), 7);
        assert_eq!(players[3], PlayerPull { account: 4, points: points(0.6) });
        let got: Vec<_> = divisions.iter().map(|d| (d.kind, d.core, d.ally)).collect();
        assert_eq!(got, [(Kind::Boss, Some(1), true), (Kind::Boss, Some(4), false), (Kind::Toy, Some(7), true)]);
        assert_eq!(divisions[1].record, Some(57.333333333333336));
        // the record can hold one back, or make a toy of a division the pull alone would not
        assert_eq!(kind(2, 20.0, Some(50.0)), Kind::Plain);
        assert_eq!(kind(2, 5.0, Some(45.0)), Kind::Toy);
        // no record shown: the pull alone
        assert_eq!(kind(3, 30.0, None), Kind::Boss);
        assert_eq!(kind(3, -0.1, None), Kind::Toy);
        assert_eq!(kind(3, 10.0, None), Kind::Plain);
    }

    #[test]
    fn rates_filters_non_ready_zero_div_battles_and_keeps_legacy_none() {
        use radar_model_sys::{PlanView, SeatPlayer};

        let seat = |id: &str, status, div_wr, div_battles| SeatPlayer {
            account_id: Some(id.into()),
            status,
            div_wr,
            div_battles,
            ..Default::default()
        };
        let players = vec![
            seat("1", 0, Some(60.0), Some(50)),
            seat("2", 0, Some(56.5), Some(0)),
            seat("3", 1, Some(65.0), Some(100)),
            seat("4", 2, Some(65.0), Some(100)),
            seat("5", 3, Some(65.0), Some(100)),
            seat("6", 4, Some(65.0), Some(100)),
        ];
        assert_eq!(rates(&players), HashMap::from([(1, 60.0)]));

        let legacy: PlanView = serde_json::from_str(r#"{"players":[{"status":0,"account_id":"7","div_wr":58.0}],"session":[]}"#).unwrap();
        assert_eq!(legacy.players[0].div_battles, None);
        assert_eq!(rates(&legacy.players), HashMap::from([(7, 58.0)]));
    }
}
