use serde_json::Value;
use std::fs;
use std::path::Path;

/// The schema id the StreamerMode mod's settings are stored under: `<game>/ModPrefs/<id>.json`.
const ID: &str = "cmtkswuwn0007v014temsafnt";
const KEY: &str = "streamerMode.anonymous";
/// The radar's own mod, kept by `contacts.rs` (小本本 puts in the same one): it writes the user's friends to
/// `friends.json` beside itself.
use crate::contacts::{self, newest_build, MOD as FRIENDS_MOD, SOURCE as FRIENDS_SOURCE};

/// Who the mod leaves by his name, and what it calls the rest: everyone else is `prefix` + his place in the roster.
#[derive(Clone, Debug, PartialEq)]
pub struct Rule {
    pub prefix: String,
    pub own: bool,
    pub divmate: bool,
    pub clanmate: bool,
    pub friend: bool,
    /// The user's friends as the radar's mod last wrote them; none without it.
    pub friends: Vec<i64>,
}

impl Default for Rule {
    /// The mod's defaults with TTaroModUtils beside it, and what the radar goes by without the mod.
    fn default() -> Self {
        Self { prefix: "Player_".into(), own: true, divmate: true, clanmate: true, friend: true, friends: Vec::new() }
    }
}

/// The rule of the mod in `game`'s newest build, with the friends the radar's mod there wrote down.
pub fn read(game: &Path) -> Rule {
    let res = newest_build(game).map(|b| b.join("res_mods"));
    let friends = res.as_ref().and_then(|r| json(&r.join("PnFMods").join(FRIENDS_MOD).join("friends.json")));
    let friends = friends.and_then(|f| serde_json::from_value(f["friends"].clone()).ok()).unwrap_or_default();
    Rule { friends, ..settings(res.as_deref()) }
}

/// The mod's settings in `res` (a build's res_mods): its settings over the defaults of its schema; everyone renamed,
/// the user too, without TTaroModUtils to hand it the settings (its own fallback); the defaults without the mod, or
/// with it switched off (the radar's switch still renames).
fn settings(res: Option<&Path>) -> Rule {
    let Some(res) = res else { return Rule::default() };
    let game = res.ancestors().nth(3).unwrap_or(res);
    let mods = res.join("PnFMods");
    if !mods.join("StreamerMode").is_dir() {
        return Rule::default();
    }
    if !mods.join("TTaroModUtils").is_dir() {
        return Rule { own: false, divmate: false, clanmate: false, friend: false, ..Rule::default() };
    }
    let defaults = json(&res.join("ModSchemas").join("ttaro-streamer-mode.schema.json")).map(|s| schema_defaults(&s)).unwrap_or_default();
    let stored = json(&game.join("ModPrefs").join(format!("{ID}.json"))).or_else(|| json(&game.join("ModPrefs").join(format!("{ID}.json.bak"))));
    let get = |key: &str| {
        let path = format!("{KEY}.{key}");
        stored.as_ref().and_then(|s| path.split('.').try_fold(&s["prefs"], |v, k| v.get(k))).or_else(|| defaults.iter().find(|(k, _)| *k == path).map(|(_, v)| v)).cloned()
    };
    let flag = |key: &str| get(key).and_then(|v| v.as_bool()).unwrap_or(true);
    if !flag("enable") {
        return Rule::default();
    }
    // an empty prefix or one that is not text is the shipped one, as the mod's namePrefix() has it
    let prefix = get("namePrefix").and_then(|v| v.as_str().map(str::to_owned)).filter(|p| !p.trim().is_empty()).unwrap_or_else(|| Rule::default().prefix);
    let (own, divmate) = (flag("exclude.ownName"), flag("exclude.divmateName"));
    Rule { prefix, own, divmate, clanmate: flag("exclude.clanmateName"), friend: flag("exclude.friendName"), friends: Vec::new() }
}

/// Whether `game` is a Lesta (Мир кораблей / RU) install: its APIv1 does not expose the contacts hub the
/// friends mod uses, and TTaro's StreamerMode does not run there.
pub fn is_lesta(game: &Path) -> bool {
    if crate::game::detect_region(game).ok() == Some(crate::game::Region::Ru) {
        return true;
    }
    let replays = game.join("replays");
    replays.join("temp.korablireplay").is_file()
        || fs::read_dir(replays)
            .into_iter()
            .flatten()
            .flatten()
            .any(|e| e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("korablireplay")))
}

/// load any mod, when there is none); unticked: the mod taken out of every build. Nothing else is touched.
pub fn keep_mod(game: &Path, on: bool) -> std::io::Result<()> {
    if !on {
        // a build that would not let go does not keep the newest one's from being brought up to date
        let dropped = drop_mod(game, false);
        // 小本本's, left in, brought up to this version: v0.1.12's piled up timers and lagged the game (2026-12-18)
        // shortcut: an upgrade that cannot be written is not said (it is no failure to take the mod out, which the red
        // text of 设置 is about); the first start's purge took every v0.1.12 copy out, so none should be left to upgrade
        let kept = contacts::dir(game).map(|d| d.join("Main.py"));
        if let Some(main) = kept.filter(|m| crate::own::file(m) && fs::read_to_string(m).ok().as_deref() != Some(FRIENDS_SOURCE)) {
            let _ = crate::cache::replace(&main, FRIENDS_SOURCE);
        }
        return dropped;
    }
    if is_lesta(game) {
        return Ok(());
    }
    // not through or at a link: what goes in there could not be taken out again
    let Some(dir) = contacts::dir(game) else { return Ok(()) };
    let Some(res) = dir.parent().and_then(Path::parent).map(Path::to_path_buf) else { return Ok(()) };
    // put into a build that had none (the game updated) while 小本本's import is still to come in an older one: its
    // mark comes along, or 主播模式 off would take the one the game now runs (audit c03-12). Only then: a mark left
    // in an older build that would not go is not carried into a copy already there (Gemini's second review), and only
    // the latest copy's mark counts: one stuck in a build before it is no import still to come (third review)
    let fresh = crate::own::absent(&dir);
    let latest = contacts::mod_dirs(game).0.into_iter().max_by_key(|(n, _)| *n);
    let pending = fresh && latest.is_some_and(|(_, d)| crate::own::file(&d.join(contacts::KEPT)));
    fs::create_dir_all(&dir)?;
    if pending {
        crate::cache::replace(&dir.join(contacts::KEPT), "")?;
    }
    let main = dir.join("Main.py");
    if fs::read_to_string(&main).ok().as_deref() != Some(FRIENDS_SOURCE) {
        crate::cache::replace(&main, FRIENDS_SOURCE)?;
    }
    contacts::ensure_loader(&res)?;
    Ok(())
}

/// The friends mod taken out of every build of `game` (as `contacts::mod_dirs` reaches them: never through a link);
/// `all` takes the one 小本本's 导入好友分组 put in too (设置's 删除 mod button), else that one stays in the build the
/// game runs. One left in an older build is never loaded again, and goes (Gemini's review, 2026-12-18).
pub fn drop_mod(game: &Path, all: bool) -> std::io::Result<()> {
    // every build tried, one that will not go not stopping the rest; the first error said
    // the builds and the newest of them from one look, so a hiccup between two cannot make the newest seem older
    let (dirs, newest, mut first) = contacts::mod_dirs(game);
    // with `bin` not read whole, which build the game runs is not sure: every marked copy kept
    let unsure = first.is_err();
    for (n, dir) in dirs {
        // 小本本's stays in the build the game runs (none with `all`); a mark that cannot be looked at is taken as
        // there: kept rather than taken
        let kept = !all && (unsure || Some(n) == newest) && !crate::own::absent(&dir.join(contacts::KEPT));
        if !kept {
            if let Err(e) = crate::own::remove_dir_all(&dir) {
                first = first.and(Err(e));
            }
        }
    }
    first
}

/// Whether any build of `game` holds the friends mod, whoever put it in.
pub fn mod_in(game: &Path) -> bool {
    !contacts::mod_dirs(game).0.is_empty()
}

/// As `mod_in`, but a folder that could not be looked into counts as holding it: whether to keep saying it did not go.
pub fn mod_maybe_in(game: &Path) -> bool {
    let (dirs, _, looked) = contacts::mod_dirs(game);
    !dirs.is_empty() || looked.is_err()
}

/// Where the friends mod in `game`'s newest build stands, for 设置.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Link {
    /// Not there: not installed, or the folder would not take it.
    Missing,
    /// There, and nothing written yet: the game has not been started since.
    Waiting,
    /// It read the friends, this many.
    Friends(usize),
    /// It ran and could not read them (`error` in friends.json says why).
    Unread,
    /// Lesta (Мир кораблей / RU) install: StreamerMode and the APIv1 friends mod are not supported there.
    Unsupported,
}

pub fn link(game: &Path) -> Link {
    if is_lesta(game) {
        return Link::Unsupported;
    }
    let Some(dir) = contacts::dir(game) else { return Link::Missing };
    if !dir.join("Main.py").is_file() {
        return Link::Missing;
    }
    match json(&dir.join("friends.json")) {
        None => Link::Waiting,
        Some(f) if f["how"] == "hub" => Link::Friends(f["friends"].as_array().map_or(0, Vec::len)),
        Some(_) => Link::Unread,
    }
}

/// The game folder above `file` (its tempArenaInfo.json, however deep under `replays` or in `profile`): the first one
/// with a `bin`.
pub fn game_of(file: &Path) -> Option<&Path> {
    file.ancestors().skip(1).find(|d| d.join("bin").is_dir())
}

fn json(path: &Path) -> Option<Value> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

/// (key, default) of every setting in a ModSchemas file, wherever in it they sit.
fn schema_defaults(schema: &Value) -> Vec<(String, Value)> {
    let mut found = Vec::new();
    fn walk(v: &Value, found: &mut Vec<(String, Value)>) {
        match v {
            Value::Object(o) => {
                if let (Some(Value::String(k)), Some(d)) = (o.get("key"), o.get("default")) {
                    found.push((k.clone(), d.clone()));
                }
                o.values().for_each(|v| walk(v, found));
            }
            Value::Array(a) => a.iter().for_each(|v| walk(v, found)),
            _ => {}
        }
    }
    walk(schema, &mut found);
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// A game folder with the mod, its framework, its schema and `stored` as its settings (none for None).
    fn game(utils: bool, stored: Option<&str>) -> PathBuf {
        let root = std::env::temp_dir().join(format!("potato-radar-streamer-{}-{utils}-{}", std::process::id(), stored.map_or(0, str::len)));
        let _ = fs::remove_dir_all(&root);
        let res = root.join("bin").join("13699633").join("res_mods");
        fs::create_dir_all(root.join("bin").join("13533378")).unwrap();
        fs::create_dir_all(res.join("PnFMods").join("StreamerMode")).unwrap();
        if utils {
            fs::create_dir_all(res.join("PnFMods").join("TTaroModUtils")).unwrap();
        }
        fs::create_dir_all(res.join("ModSchemas")).unwrap();
        let schema = r#"{"id":"cmtkswuwn0007v014temsafnt","sections":[{"items":[
            {"key":"streamerMode.anonymous.enable","default":true},
            {"key":"streamerMode.anonymous.namePrefix","default":"Player_"},
            {"key":"streamerMode.anonymous.exclude.ownName","default":true},
            {"key":"streamerMode.anonymous.exclude.divmateName","default":true},
            {"key":"streamerMode.anonymous.exclude.clanmateName","default":true}]}]}"#;
        fs::write(res.join("ModSchemas").join("ttaro-streamer-mode.schema.json"), schema).unwrap();
        if let Some(s) = stored {
            fs::create_dir_all(root.join("ModPrefs")).unwrap();
            fs::write(root.join("ModPrefs").join(format!("{ID}.json")), s).unwrap();
        }
        root
    }

    #[test]
    fn the_rule_is_read_as_the_mod_reads_it() {
        // untouched settings: the schema's defaults
        assert_eq!(read(&game(true, None)), Rule::default());
        // what the user changed, kept as TTaroModUtils keeps it: only the changed keys, nested by their dots
        let changed = r#"{"prefs":{"streamerMode":{"anonymous":{"namePrefix":"Anon","exclude":{"divmateName":false}}}},"__migrationVersion":1}"#;
        assert_eq!(read(&game(true, Some(changed))), Rule { prefix: "Anon".into(), divmate: false, ..Rule::default() });
        // an empty prefix is the shipped one
        let blank = r#"{"prefs":{"streamerMode":{"anonymous":{"namePrefix":"  "}}}}"#;
        assert_eq!(read(&game(true, Some(blank))).prefix, "Player_");
        // no TTaroModUtils: everyone, the user and his friends too
        assert_eq!(read(&game(false, None)), Rule { own: false, divmate: false, clanmate: false, friend: false, ..Rule::default() });
        // a friend left alone, as settings stored it
        let friends = r#"{"prefs":{"streamerMode":{"anonymous":{"exclude":{"friendName":false}}}}}"#;
        assert!(!read(&game(true, Some(friends))).friend);
        // the mod switched off, or not there: the defaults
        let off = r#"{"prefs":{"streamerMode":{"anonymous":{"enable":false,"namePrefix":"Anon"}}}}"#;
        assert_eq!(read(&game(true, Some(off))), Rule::default());
        assert_eq!(read(Path::new("Z:/no/such/game")), Rule::default());
        // the game folder above an arena file deep in replays
        let g = game(true, None);
        let file = g.join("replays").join("15.11").join("tempArenaInfo.json");
        assert_eq!(game_of(&file), Some(g.as_path()));
    }

    #[test]
    fn the_friends_mod_goes_in_and_out_with_the_switch() {
        let g = game(true, Some("{}"));
        let (new, old) = (g.join("bin").join("13699633").join("res_mods"), g.join("bin").join("13533378").join("res_mods"));
        let ours = |res: &Path| res.join("PnFMods").join(FRIENDS_MOD);
        // ticked: in the newest build only, with a loader beside it; another mod's loader is left as it is
        fs::write(new.join("PnFModsLoader.py"), "# theirs").unwrap();
        assert_eq!(link(&g), Link::Missing);
        keep_mod(&g, true).unwrap();
        assert_eq!(link(&g), Link::Waiting);
        fs::write(ours(&new).join("friends.json"), r#"{"time": 1, "friends": [], "how": "none", "error": "hub: x"}"#).unwrap();
        assert_eq!(link(&g), Link::Unread);
        assert_eq!(fs::read_to_string(ours(&new).join("Main.py")).unwrap(), FRIENDS_SOURCE);
        assert_eq!(fs::read_to_string(new.join("PnFModsLoader.py")).unwrap(), "# theirs");
        assert!(!ours(&old).exists());
        // what it writes is read back, and the friends kept by their names
        fs::write(ours(&new).join("friends.json"), r#"{"time": 1, "friends": [2001, 2003], "how": "hub", "error": ""}"#).unwrap();
        assert_eq!(read(&g).friends, vec![2001, 2003]);
        assert_eq!(link(&g), Link::Friends(2));
        // unticked: our folder gone from every build, the rest of res_mods untouched
        fs::create_dir_all(ours(&old)).unwrap();
        keep_mod(&g, false).unwrap();
        assert!(!ours(&new).exists() && !ours(&old).exists());
        assert!(new.join("PnFMods").join("StreamerMode").is_dir() && new.join("PnFModsLoader.py").exists());
        assert!(read(&g).friends.is_empty());
        // one 小本本 put in stays when the switch goes off
        crate::contacts::install(&g).unwrap();
        keep_mod(&g, false).unwrap();
        assert!(ours(&new).join("Main.py").exists() && mod_in(&g));
        // and an older version of it is brought up to this one
        fs::write(ours(&new).join("Main.py"), "an older one").unwrap();
        keep_mod(&g, false).unwrap();
        assert_eq!(fs::read_to_string(ours(&new).join("Main.py")).unwrap(), FRIENDS_SOURCE);
        // even while an older build's copy will not go (a file of it held open); and a file named as a later build is
        // no build (Gemini's review, 2026-12-18)
        fs::write(ours(&new).join("Main.py"), "an older one").unwrap();
        fs::write(g.join("bin").join("99999999"), "").unwrap();
        fs::create_dir_all(ours(&old)).unwrap();
        let held = {
            use std::os::windows::fs::OpenOptionsExt;
            fs::OpenOptions::new().write(true).create(true).truncate(true).share_mode(0).open(ours(&old).join("friends.json")).unwrap()
        };
        assert!(keep_mod(&g, false).is_err());
        assert_eq!(fs::read_to_string(ours(&new).join("Main.py")).unwrap(), FRIENDS_SOURCE);
        drop(held);
        fs::remove_file(g.join("bin").join("99999999")).unwrap();
        keep_mod(&g, false).unwrap();
        assert!(!ours(&old).exists());
        // 设置's 删除 mod takes that one too, and only ours
        drop_mod(&g, true).unwrap();
        assert!(!ours(&new).exists() && !mod_in(&g) && new.join("PnFMods").join("StreamerMode").is_dir());
        // never through a link (Gemini's review, 2026-12-18): a build whose res_mods is a junction into another folder,
        // and a folder in bin not named by a number, are neither looked into, put into nor taken from
        let elsewhere = std::env::temp_dir().join(format!("potato-radar-streamer-elsewhere-{}", std::process::id()));
        let _ = fs::remove_dir_all(&elsewhere);
        fs::create_dir_all(ours(&elsewhere)).unwrap();
        fs::write(ours(&elsewhere).join("Main.py"), "theirs").unwrap();
        let linked = g.join("bin").join("99999999");
        fs::create_dir_all(&linked).unwrap();
        let made = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(linked.join("res_mods")).arg(&elsewhere).output().unwrap();
        assert!(made.status.success(), "{made:?}");
        fs::create_dir_all(ours(&g.join("bin").join("backup").join("res_mods"))).unwrap();
        assert!(!mod_in(&g) && link(&g) == Link::Missing && crate::contacts::dir(&g).is_none());
        keep_mod(&g, true).unwrap();
        drop_mod(&g, true).unwrap();
        crate::contacts::used(&g, true).unwrap();
        assert!(crate::contacts::install(&g).is_err());
        assert_eq!(fs::read_dir(ours(&elsewhere)).unwrap().count(), 1);
        assert!(ours(&g.join("bin").join("backup").join("res_mods")).is_dir());
        fs::remove_dir(linked.join("res_mods")).unwrap();
        // nothing written through it
        fs::create_dir_all(linked.join("res_mods").join("PnFMods")).unwrap();
        fs::write(ours(&elsewhere).join(contacts::KEPT), "").unwrap();
        let made = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(ours(&linked.join("res_mods"))).arg(ours(&elsewhere)).output().unwrap();
        assert!(made.status.success(), "{made:?}");
        assert!(!mod_in(&g) && link(&g) == Link::Missing && contacts::dir(&g).is_none());
        keep_mod(&g, true).unwrap();
        keep_mod(&g, false).unwrap();
        contacts::used(&g, true).unwrap();
        drop_mod(&g, true).unwrap();
        assert!(contacts::install(&g).is_err() && ours(&linked.join("res_mods")).exists());
        assert_eq!(fs::read_to_string(ours(&elsewhere).join("Main.py")).unwrap(), "theirs");
        assert!(ours(&elsewhere).join(contacts::KEPT).is_file());
        fs::remove_dir(ours(&linked.join("res_mods"))).unwrap();
        fs::remove_dir_all(&linked).unwrap();
        fs::remove_dir_all(&elsewhere).unwrap();
        // a mark in an older build that would not go is not carried into a copy already in the newest (Gemini's second
        // review): only into one put in fresh
        drop_mod(&g, true).unwrap();
        keep_mod(&g, true).unwrap();
        assert!(!ours(&new).join(contacts::KEPT).exists(), "no older mark: none carried");
        fs::create_dir_all(ours(&old)).unwrap();
        fs::write(ours(&old).join(contacts::KEPT), "").unwrap();
        keep_mod(&g, true).unwrap();
        assert!(!ours(&new).join(contacts::KEPT).exists(), "already there: not carried");
        fs::remove_dir_all(ours(&new)).unwrap();
        keep_mod(&g, true).unwrap();
        assert!(ours(&new).join(contacts::KEPT).is_file(), "put in fresh: carried");
        // the game updated again, the import done in the build between (its mark gone) and one stuck in the oldest:
        // not carried (Gemini's third review)
        fs::remove_file(ours(&new).join(contacts::KEPT)).unwrap();
        let newer = g.join("bin").join("13800000");
        fs::create_dir_all(&newer).unwrap();
        keep_mod(&g, true).unwrap();
        assert!(ours(&newer.join("res_mods")).join("Main.py").is_file() && !ours(&newer.join("res_mods")).join(contacts::KEPT).exists());
        fs::remove_dir_all(&newer).unwrap();
        drop_mod(&g, true).unwrap();
        // a game without res_mods yet gets the loader the game needs
        let bare = std::env::temp_dir().join(format!("potato-radar-streamer-bare-{}", std::process::id()));
        let _ = fs::remove_dir_all(&bare);
        fs::create_dir_all(bare.join("bin").join("1")).unwrap();
        keep_mod(&bare, true).unwrap();
        assert!(bare.join("bin").join("1").join("res_mods").join("PnFModsLoader.py").exists());
    }

    #[cfg(windows)]
    #[test]
    fn keep_mod_and_drop_mod_respect_hard_links_dangling_marks_and_junctions() {
        let root = std::env::temp_dir().join(format!("potato-radar-streamer-safety-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let g = root.join("game");
        let outside = root.join("outside");
        let res = g.join("bin").join("100").join("res_mods");
        let mod_dir = res.join("PnFMods").join(FRIENDS_MOD);
        fs::create_dir_all(&mod_dir).unwrap();
        fs::create_dir_all(&outside).unwrap();

        let loader = res.join("PnFModsLoader.py");
        fs::write(&loader, "# player").unwrap();
        let out_on = outside.join("on.txt");
        fs::write(&out_on, "outside-on").unwrap();
        fs::hard_link(&out_on, mod_dir.join("Main.py")).unwrap();
        keep_mod(&g, true).unwrap();
        assert_eq!(fs::read_to_string(&out_on).unwrap(), "outside-on");
        assert_eq!(fs::read_to_string(mod_dir.join("Main.py")).unwrap(), FRIENDS_SOURCE);
        assert_eq!(fs::read_to_string(&loader).unwrap(), "# player");

        fs::write(mod_dir.join(contacts::KEPT), "").unwrap();
        fs::remove_file(mod_dir.join("Main.py")).unwrap();
        let out_off = outside.join("off.txt");
        fs::write(&out_off, "outside-off").unwrap();
        fs::hard_link(&out_off, mod_dir.join("Main.py")).unwrap();
        keep_mod(&g, false).unwrap();
        assert_eq!(fs::read_to_string(&out_off).unwrap(), "outside-off");
        assert_eq!(fs::read_to_string(mod_dir.join("Main.py")).unwrap(), FRIENDS_SOURCE);

        fs::remove_file(&loader).unwrap();
        let gone_loader = outside.join("gone_loader");
        fs::create_dir_all(&gone_loader).unwrap();
        crate::own::junction(&loader, &gone_loader).unwrap();
        fs::remove_dir(&gone_loader).unwrap();
        keep_mod(&g, true).unwrap();
        assert!(!gone_loader.exists() && !crate::own::absent(&loader));
        fs::remove_dir(&loader).unwrap();

        // dangling junction at KEPT with drop_mod(false): mark is not absent, so mod stays
        fs::remove_file(mod_dir.join(contacts::KEPT)).unwrap();
        let gone_mark = outside.join("gone_mark");
        fs::create_dir_all(&gone_mark).unwrap();
        crate::own::junction(&mod_dir.join(contacts::KEPT), &gone_mark).unwrap();
        fs::remove_dir(&gone_mark).unwrap();
        drop_mod(&g, false).unwrap();
        assert!(mod_dir.join("Main.py").is_file());
        fs::remove_dir(mod_dir.join(contacts::KEPT)).unwrap();

        // junction at the mod folder with drop_mod(true): target folder untouched
        fs::remove_dir_all(&mod_dir).unwrap();
        let target_mod = outside.join("target_mod");
        fs::create_dir_all(&target_mod).unwrap();
        fs::write(target_mod.join("keep.txt"), "keep").unwrap();
        crate::own::junction(&mod_dir, &target_mod).unwrap();
        drop_mod(&g, true).unwrap();
        assert!(target_mod.join("keep.txt").is_file() && !crate::own::absent(&mod_dir));
        fs::remove_dir(&mod_dir).unwrap();

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn lesta_install_never_gets_the_friends_mod() {
        let root = std::env::temp_dir().join(format!("potato-radar-streamer-lesta-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("bin").join("8873943")).unwrap();
        fs::create_dir_all(root.join("replays")).unwrap();
        fs::write(root.join("preferences.xml"), "<active_server>&#1052;&#1048;&#1056; &#1050;&#1054;&#1056;&#1040;&#1041;&#1051;&#1045;&#1049;</active_server>").unwrap();
        assert!(is_lesta(&root));
        assert_eq!(link(&root), Link::Unsupported);
        keep_mod(&root, true).unwrap();
        assert!(!mod_in(&root));
        let err = contacts::install(&root).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::Unsupported);
        assert!(!mod_in(&root));

        // Fresh Lesta folder without preferences.xml still caught by temp.korablireplay
        fs::remove_file(root.join("preferences.xml")).unwrap();
        assert!(!is_lesta(&root));
        fs::write(root.join("replays").join("temp.korablireplay"), b"").unwrap();
        assert!(is_lesta(&root));
        assert_eq!(link(&root), Link::Unsupported);
        fs::remove_dir_all(&root).unwrap();
    }
}
