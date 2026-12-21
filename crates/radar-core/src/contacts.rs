//! mod, made to write the groups and 黑名单 too), put in only once the user says yes, and what it writes.
use crate::notes::Group;
use serde::Deserialize;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// The radar's own mod, in `res_mods/PnFMods/`, and its source; 主播模式 (`streamer.rs`) puts in and reads the same one.
pub const MOD: &str = "PotatoRadarFriends";
pub(crate) const SOURCE: &str = include_str!("streamer_friends.py");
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

/// `p` is a folder of its own, or not there yet: not a junction, a link or a file. The radar puts its mod in and takes
/// it out only through such folders, so it never reaches into another install or a folder shared by links (Gemini's
/// review, 2026-12-18). Errors other than "not there" are passed on.
fn own(p: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(p) {
        // a junction or a link to a folder reads as a link, not a folder
        Ok(m) => Ok(m.file_type().is_dir()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(e) => Err(e),
    }
}

/// The builds in `game`'s `bin`: folders of their own named by their number. Anything else in it is not one.
fn builds(game: &Path) -> (Vec<(u64, PathBuf)>, io::Result<()>) {
    let bin = game.join("bin");
    // a bin that is a link holds no build of ours, as a build that is one does not: nothing, not an error that would
    // have the first start's purge tried again forever (Gemini's second review)
    let entries = match own(&bin).and_then(|o| if o { fs::read_dir(&bin).map(Some) } else { Ok(None) }) {
        Ok(Some(entries)) => entries,
        Ok(None) => return (Vec::new(), Ok(())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return (Vec::new(), Ok(())),
        Err(e) => return (Vec::new(), Err(e)),
    };
    let (mut found, mut first) = (Vec::new(), Ok(()));
    for entry in entries {
        match entry {
            Err(e) => first = first.and(Err(e)),
            // DirEntry's file type does not follow a junction or link
            Ok(e) => match (e.file_name().to_str().and_then(|n| n.parse::<u64>().ok()), e.file_type()) {
                (Some(n), Ok(t)) if t.is_dir() => found.push((n, e.path())),
                (Some(_), Err(err)) => first = first.and(Err(err)),
                _ => {}
            },
        }
    }
    (found, first)
}

/// `bin/<build>` with the highest build number: the one the game runs.
pub(crate) fn newest_build(game: &Path) -> Option<PathBuf> {
    builds(game).0.into_iter().max_by_key(|(n, _)| *n).map(|(_, p)| p)
}

/// The mod's folder in `build`, when it, its `res_mods` and its `PnFMods` are each a folder of their own or not there
/// yet; None when any is a junction, a link or a file: what it leads to is not the radar's to write in or take from
/// (Gemini's second review, 2026-12-18: a link of the mod's own name led writes and the mark's removal into its target).
fn mod_dir(build: &Path) -> io::Result<Option<PathBuf>> {
    let pnf = build.join("res_mods").join("PnFMods");
    Ok((own(&build.join("res_mods"))? && own(&pnf)? && own(&pnf.join(MOD))?).then(|| pnf.join(MOD)))
}

/// Where the mod goes in the build the game runs; None without one, or with any of its folders a link.
pub fn dir(game: &Path) -> Option<PathBuf> {
    mod_dir(&newest_build(game)?).ok().flatten()
}

/// Every build holding the mod as a folder of its own (`mod_dir`, never through or at a link) as (build number, the
/// mod's folder); the highest build number of all, from the same look; the first error met on the way, the rest looked
/// at all the same.
pub(crate) fn mod_dirs(game: &Path) -> (Vec<(u64, PathBuf)>, Option<u64>, io::Result<()>) {
    let (builds, mut first) = builds(game);
    let newest = builds.iter().map(|(n, _)| *n).max();
    let mut found = Vec::new();
    for (n, build) in builds {
        match mod_dir(&build) {
            Err(e) => first = first.and(Err(e)),
            Ok(Some(dir)) if crate::own::dir(&dir) => found.push((n, dir)),
            Ok(_) => {}
        }
    }
    (found, newest, first)
}

/// This version of the mod is in the build the game runs (an older one, or none, is not).
pub fn installed(game: &Path) -> bool {
    dir(game).is_some_and(|d| fs::read_to_string(d.join("Main.py")).ok().as_deref() == Some(SOURCE))
}

/// Left in the mod's folder by 小本本, so 主播模式 unticked does not take out a mod the user said yes to here.
pub const KEPT: &str = "kept-for-notes";

/// so an existing loader of the player's is never replaced and a link is never written through.
pub(crate) fn ensure_loader(res: &Path) -> io::Result<()> {
    let loader = res.join("PnFModsLoader.py");
    if crate::own::absent(&loader) {
        match fs::OpenOptions::new().write(true).create_new(true).open(&loader) {
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// is none. Nothing else is touched.
pub fn install(game: &Path) -> std::io::Result<PathBuf> {
    if crate::streamer::is_lesta(game) {
        return Err(io::Error::new(io::ErrorKind::Unsupported, "莱服不支持好友 mod"));
    }
    let dir = dir(game).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no bin/<build> in the game folder, or its res_mods reached by a link"))?;
    fs::create_dir_all(&dir)?;
    crate::cache::replace(&dir.join("Main.py"), SOURCE)?;
    crate::cache::replace(&dir.join(KEPT), "")?;
    if let Some(res) = dir.parent().and_then(Path::parent) {
        ensure_loader(res)?;
    }
    Ok(dir)
}

/// Once its groups are read, the mod has done its work (user, 2026-12-18: "那个mod应该用完一次就直接删掉…除非你开着主播
/// 模式才会留着"). 主播模式 off: out of every build, as 设置's 删除 mod takes it (`streamer::drop_mod`). On: it stays
/// for 主播模式, only no longer marked as 小本本's in any build, so unticking 主播模式 takes it out. A game running it
pub fn used(game: &Path, streamer: bool) -> io::Result<()> {
    if !streamer {
        return crate::streamer::drop_mod(game, true);
    }
    let (dirs, _, mut first) = mod_dirs(game);
    for (_, dir) in dirs {
        // a mark that is a folder or a link will not go as a file, and is said
        if let Err(e) = crate::own::remove_file(&dir.join(KEPT)) {
            first = first.and(Err(e));
        }
    }
    first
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
            // the client's own 黑名单 only: a group of the user's named BlackPearl is his
            let tag = if key.starts_with("IDS_") && ["IGNOR", "BLACK"].iter().any(|k| key.contains(k)) {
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
                       {"key": "group_队友", "people": [[1, "小明"]]}, {"key": "group_空的", "people": []}, {"key": "group_BlackPearl", "people": [[4, "y"]]}]}"#).unwrap();
        let c = read(&game).unwrap();
        let got: Vec<(String, Vec<(String, String)>)> = c.groups("好友", "黑名单").into_iter().map(|g| (g.tag, g.people)).collect();
        let p = |i: &str, n: &str| (i.to_string(), n.to_string());
        assert_eq!(got, [("好友".into(), vec![p("2", ""), p("1", "小明")]), ("黑名单".into(), vec![p("9", "bad")]), ("队友".into(), vec![p("1", "小明")]), ("BlackPearl".into(), vec![p("4", "y")])]);
        // a mod from before 小本本 wrote the ids alone
        fs::write(at.join("friends.json"), r#"{"time": 5, "friends": [7], "how": "hub", "error": ""}"#).unwrap();
        assert_eq!(read(&game).unwrap().groups("好友", "黑名单").len(), 1);
        fs::remove_dir_all(&game).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn install_and_used_do_not_write_through_links_or_empty_a_junction() {
        let root = std::env::temp_dir().join(format!("potato-radar-contacts-safety-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let game = root.join("game");
        let outside = root.join("outside");
        let res = game.join("bin").join("205").join("res_mods");
        let mod_dir = res.join("PnFMods").join(MOD);
        fs::create_dir_all(&mod_dir).unwrap();
        fs::create_dir_all(&outside).unwrap();

        let out_main = outside.join("main.txt");
        let out_kept = outside.join("kept.txt");
        fs::write(&out_main, "keep-main").unwrap();
        fs::write(&out_kept, "keep-mark").unwrap();
        fs::hard_link(&out_main, mod_dir.join("Main.py")).unwrap();
        fs::hard_link(&out_kept, mod_dir.join(KEPT)).unwrap();
        let loader = res.join("PnFModsLoader.py");
        fs::write(&loader, "# theirs").unwrap();

        install(&game).unwrap();
        assert_eq!(fs::read_to_string(&out_main).unwrap(), "keep-main");
        assert_eq!(fs::read_to_string(&out_kept).unwrap(), "keep-mark");
        assert_eq!(fs::read_to_string(mod_dir.join("Main.py")).unwrap(), SOURCE);
        assert_eq!(fs::read_to_string(mod_dir.join(KEPT)).unwrap(), "");
        assert_eq!(fs::read_to_string(&loader).unwrap(), "# theirs");

        fs::remove_file(&loader).unwrap();
        let gone = outside.join("gone");
        fs::create_dir_all(&gone).unwrap();
        crate::own::junction(&loader, &gone).unwrap();
        fs::remove_dir(&gone).unwrap();
        install(&game).unwrap();
        assert!(!gone.exists() && !crate::own::absent(&loader));
        fs::remove_dir(&loader).unwrap();

        // a junction at the mod folder in a newer build is never emptied by used(_, false)
        let newer_pnf = game.join("bin").join("300").join("res_mods").join("PnFMods");
        let linked_mod = newer_pnf.join(MOD);
        let target_mod = outside.join("target_mod");
        fs::create_dir_all(&newer_pnf).unwrap();
        fs::create_dir_all(&target_mod).unwrap();
        fs::write(target_mod.join("keep.txt"), "keep").unwrap();
        crate::own::junction(&linked_mod, &target_mod).unwrap();
        used(&game, false).unwrap();
        assert!(target_mod.join("keep.txt").is_file() && !crate::own::absent(&linked_mod));
        fs::remove_dir(&linked_mod).unwrap();

        fs::remove_dir_all(&root).unwrap();
    }
}
