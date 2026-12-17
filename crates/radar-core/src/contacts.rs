//! mod, made to write the groups and 黑名单 too), put in only once the user says yes, and what it writes.
use crate::notes::Group;
use serde::Deserialize;
use std::fs;
use std::path::{Path, PathBuf};

pub const MOD: &str = "PotatoRadarFriends";
const SOURCE: &str = include_str!("streamer_friends.py");
const FRIENDS: &str = "group_IDS_CHAT_GROUP_FRIENDS";

/// What the mod wrote last: the friends, and every other group it found, by the client's name for it.
#[derive(Deserialize, Default, Debug)]
#[serde(default)]
pub struct Contacts {
    pub time: u64,
    pub friends: Vec<u64>,
    /// The friends with their names; empty from a mod before 小本本, which wrote the ids alone.
    pub names: Vec<(u64, String)>,
    pub groups: Vec<Read>,
    /// `hub` once it has read them, `none` while it cannot (the login screen), with `error`.
    pub how: String,
    pub error: String,
}
#[derive(Deserialize, Default, Debug)]
#[serde(default)]
pub struct Read {
    pub key: String,
    pub people: Vec<(u64, String)>,
}

/// `bin/<build>` with the highest build number: the one the game runs.
fn newest_build(game: &Path) -> Option<PathBuf> {
    let builds = fs::read_dir(game.join("bin")).ok()?.flatten();
    builds.filter_map(|e| Some((e.file_name().to_str()?.parse::<u64>().ok()?, e.path()))).max_by_key(|(n, _)| *n).map(|(_, p)| p)
}

/// Where the mod goes in the build the game runs; None without one.
pub fn dir(game: &Path) -> Option<PathBuf> {
    Some(newest_build(game)?.join("res_mods").join("PnFMods").join(MOD))
}

/// This version of the mod is in the build the game runs (an older one, or none, is not).
pub fn installed(game: &Path) -> bool {
    dir(game).is_some_and(|d| fs::read_to_string(d.join("Main.py")).ok().as_deref() == Some(SOURCE))
}

/// Left in the mod's folder by 小本本, so 主播模式 unticked does not take out a mod the user said yes to here.
pub const KEPT: &str = "kept-for-notes";

/// is none. Nothing else is touched.
pub fn install(game: &Path) -> std::io::Result<PathBuf> {
    let dir = dir(game).ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no bin/<build> in the game folder"))?;
    fs::create_dir_all(&dir)?;
    fs::write(dir.join("Main.py"), SOURCE)?;
    fs::write(dir.join(KEPT), "")?;
    let loader = dir.parent().and_then(Path::parent).map(|res| res.join("PnFModsLoader.py"));
    if let Some(loader) = loader.filter(|l| !l.exists()) {
        fs::write(loader, "")?;
    }
    Ok(dir)
}

/// What the mod in the build the game runs wrote; None before it has written.
pub fn read(game: &Path) -> Option<Contacts> {
    serde_json::from_slice(&fs::read(dir(game)?.join("friends.json")).ok()?).ok()
}

impl Contacts {
    /// The groups as 小本本's tags: the friends as `friends`, 黑名单 as `black`, a group of the user's own by its name;
    /// any other group of the client's own (征募站 and such) not at all.
    pub fn groups(&self, friends: &str, black: &str) -> Vec<Group> {
        let named = |ids: &[u64], names: &[(u64, String)]| -> Vec<(String, String)> {
            ids.iter().map(|i| (i.to_string(), names.iter().find(|n| n.0 == *i).map(|n| n.1.clone()).unwrap_or_default())).collect()
        };
        let mut all = vec![Group { tag: friends.into(), people: named(&self.friends, &self.names) }];
        for g in &self.groups {
            let key = g.key.strip_prefix("group_").unwrap_or(&g.key);
            let tag = if ["IGNOR", "BLACK"].iter().any(|k| key.to_uppercase().contains(k)) {
                black.to_string()
            } else if g.key == FRIENDS || key.starts_with("IDS_") {
                continue;
            } else {
                key.to_string()
            };
            let ids: Vec<u64> = g.people.iter().map(|p| p.0).collect();
            all.push(Group { tag, people: named(&ids, &g.people) });
        }
        all.retain(|g| !g.people.is_empty());
        all
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mod_goes_into_the_newest_build_and_its_groups_become_tags() {
        let game = std::env::temp_dir().join(format!("potato-radar-contacts-{}", std::process::id()));
        let _ = fs::remove_dir_all(&game);
        assert!(!installed(&game) && install(&game).is_err(), "no build: nowhere to go");
        for b in ["100", "205", "not-a-build"] {
            fs::create_dir_all(game.join("bin").join(b)).unwrap();
        }
        let at = install(&game).unwrap();
        assert!(at.ends_with("bin/205/res_mods/PnFMods/PotatoRadarFriends") && installed(&game));
        assert!(game.join("bin/205/res_mods/PnFModsLoader.py").exists() && read(&game).is_none());
        fs::write(at.join("Main.py"), "an older one").unwrap();
        assert!(!installed(&game));
        fs::write(at.join("friends.json"), r#"{"time": 5, "friends": [2, 1], "names": [[1, "小明"]], "how": "hub", "error": "",
            "groups": [{"key": "group_IDS_GROUP_TITLE_IGNOR_LIST", "people": [[9, "bad"]]}, {"key": "group_IDS_CHAT_GROUP_REFERRALS", "people": [[3, "x"]]},
                       {"key": "group_队友", "people": [[1, "小明"]]}, {"key": "group_空的", "people": []}]}"#).unwrap();
        let c = read(&game).unwrap();
        let got: Vec<(String, Vec<(String, String)>)> = c.groups("好友", "黑名单").into_iter().map(|g| (g.tag, g.people)).collect();
        let p = |i: &str, n: &str| (i.to_string(), n.to_string());
        assert_eq!(got, [("好友".into(), vec![p("2", ""), p("1", "小明")]), ("黑名单".into(), vec![p("9", "bad")]), ("队友".into(), vec![p("1", "小明")])]);
        // a mod from before 小本本 wrote the ids alone
        fs::write(at.join("friends.json"), r#"{"time": 5, "friends": [7], "how": "hub", "error": ""}"#).unwrap();
        assert_eq!(read(&game).unwrap().groups("好友", "黑名单").len(), 1);
        fs::remove_dir_all(&game).unwrap();
    }
}
