use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

/// The schema id the StreamerMode mod's settings are stored under: `<game>/ModPrefs/<id>.json`.
const ID: &str = "cmtkswuwn0007v014temsafnt";
const KEY: &str = "streamerMode.anonymous";
/// The radar's own mod, in `res_mods/PnFMods/`: it writes the user's friends to `friends.json` beside itself.
const FRIENDS_MOD: &str = "PotatoRadarFriends";
const FRIENDS_SOURCE: &str = include_str!("streamer_friends.py");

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

/// load any mod, when there is none); unticked: the mod taken out of every build. Nothing else is touched.
pub fn keep_mod(game: &Path, on: bool) -> std::io::Result<()> {
    if !on {
        for build in fs::read_dir(game.join("bin"))?.flatten() {
            let dir = build.path().join("res_mods").join("PnFMods").join(FRIENDS_MOD);
            // 小本本's 导入好友分组 put it in too: it stays
            if dir.is_dir() && !dir.join(crate::contacts::KEPT).exists() {
                fs::remove_dir_all(dir)?;
            }
        }
        return Ok(());
    }
    let Some(res) = newest_build(game).map(|b| b.join("res_mods")) else { return Ok(()) };
    let dir = res.join("PnFMods").join(FRIENDS_MOD);
    fs::create_dir_all(&dir)?;
    let main = dir.join("Main.py");
    if fs::read_to_string(&main).ok().as_deref() != Some(FRIENDS_SOURCE) {
        fs::write(main, FRIENDS_SOURCE)?;
    }
    let loader = res.join("PnFModsLoader.py");
    if !loader.exists() {
        fs::write(loader, "")?;
    }
    Ok(())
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
}

pub fn link(game: &Path) -> Link {
    let Some(dir) = newest_build(game).map(|b| b.join("res_mods").join("PnFMods").join(FRIENDS_MOD)) else { return Link::Missing };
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

/// `bin/<build>` with the highest build number.
fn newest_build(game: &Path) -> Option<PathBuf> {
    let builds = fs::read_dir(game.join("bin")).ok()?.flatten();
    builds.filter_map(|e| Some((e.file_name().to_str()?.parse::<u64>().ok()?, e.path()))).max_by_key(|(n, _)| *n).map(|(_, p)| p)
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
        assert!(ours(&new).join("Main.py").exists());
        // a game without res_mods yet gets the loader the game needs
        let bare = std::env::temp_dir().join(format!("potato-radar-streamer-bare-{}", std::process::id()));
        let _ = fs::remove_dir_all(&bare);
        fs::create_dir_all(bare.join("bin").join("1")).unwrap();
        keep_mod(&bare, true).unwrap();
        assert!(bare.join("bin").join("1").join("res_mods").join("PnFModsLoader.py").exists());
    }
}
