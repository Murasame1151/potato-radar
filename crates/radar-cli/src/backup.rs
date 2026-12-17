//! zip merged into the data folder of this running server. What the program can fetch again is not in it.
use crate::learn::Learner;
use crate::serve::Recent;
use anyhow::{bail, Context, Result};
use radar_core::notes::Notes;
use radar_core::plan_a::personal;
use radar_core::recent::store::replay_id;
use radar_core::zip::{Archive, Writer};
use serde_json::{json, Map, Value};
use std::collections::{BTreeSet, HashSet};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const RECENT: &str = "recent.jsonl";
const RESULTS: &str = "history-results.json";
/// The table of everyone met (radar_core::seen, another package's): one line per battle, by its `id`.
const SEEN: &str = "seen.jsonl";
const UI: &str = "ui.json";
/// 玩家备注 (radar_core::notes; user, 2026-12-17: "备份的时候也能一起备份").
const NOTES: &str = radar_core::notes::FILE;
/// The roster's layout (the layout page writes it): 设置 as ui.json is.
const LAYOUT: &str = "layout.json";
/// Every file below it goes along, in whatever format the logs are kept.
const LOGS: &str = "live-log";

pub(crate) struct Backup {
    data: PathBuf,
    recent: Arc<Recent>,
    /// Held by whoever rewrites history-results.json: /history and an import.
    results: Arc<Mutex<()>>,
    learner: Option<Learner>,
    /// One export or import at a time.
    busy: Mutex<()>,
}

impl Backup {
    pub(crate) fn new(data: PathBuf, recent: Arc<Recent>, results: Arc<Mutex<()>>, learner: Option<Learner>) -> Self {
        Self { data, recent, results, learner, busy: Mutex::new(()) }
    }

    /// POST /backup/import or /backup/export with the zip's path as the body: the JSON to answer with, `{error}` when
    /// it did not work. `at` is the local time, [year, month, day, hour, minute, second], for a new zip's entries.
    pub(crate) fn run(&self, import: bool, zip: &Path, at: [u16; 6]) -> String {
        let Ok(_busy) = self.busy.try_lock() else { return json!({ "error": "上一次还没做完" }).to_string() };
        let done = if import { self.import(zip) } else { self.export(zip, at) };
        done.unwrap_or_else(|e| {
            eprintln!("{}没成 {}: {e:#}", if import { "导入" } else { "导出" }, zip.display());
            json!({ "error": e.to_string() }) // the outermost reason, which is worded for the user
        })
        .to_string()
    }

    /// Everything of the user's own into a new zip at `zip`: `{battles, files, bytes}`. Only reads the data folder:
    /// its files are swapped in whole or appended to, so no lock is taken.
    /// shortcut: a battle being played goes in as far as its log has been written, and an import never replaces a log;
    /// leave out the battle on show if such half logs turn up on a second machine.
    fn export(&self, zip: &Path, at: [u16; 6]) -> Result<Value> {
        // the path comes over HTTP: a new .zip may be written, nothing else overwritten
        if !zip.is_absolute() || !zip.extension().is_some_and(|x| x.eq_ignore_ascii_case("zip")) {
            bail!("备份要存成 .zip");
        }
        let mut names: Vec<String> = [RECENT, RESULTS, SEEN, UI, LAYOUT, NOTES].map(String::from).into();
        names.extend(std::fs::read_dir(&self.data).into_iter().flatten().flatten().filter_map(|e| e.file_name().into_string().ok()).filter(|n| account(n).is_some()));
        let mut logs = Vec::new();
        walk(&self.data.join(LOGS), LOGS, &mut logs);
        logs.sort();
        let mut battles: BTreeSet<String> = logs.iter().filter_map(|n| battle(n)).collect();
        let part = suffixed(zip, ".part");
        let written = (|| {
            let mut out = Writer::new(std::io::BufWriter::new(std::fs::File::create(&part).context("这个位置写不了")?), at);
            let mut files = 0;
            for name in names.iter().chain(&logs) {
                let bytes = match std::fs::read(self.data.join(name)) {
                    Err(e) if e.kind() == ErrorKind::NotFound => continue,
                    read => read.with_context(|| format!("{name} 读不了"))?,
                };
                if name == RECENT {
                    battles.extend(ids(&bytes));
                }
                out.add(name, &bytes)?;
                files += 1;
            }
            out.finish()?.into_inner().map_err(|e| e.into_error()).and_then(|f| f.sync_all()).context("备份没写完")?;
            anyhow::Ok(files)
        })();
        let files = written.and_then(|files| std::fs::rename(&part, zip).context("这个位置写不了").map(|()| files)).inspect_err(|_| drop(std::fs::remove_file(&part)))?;
        Ok(json!({ "battles": battles.len(), "files": files, "bytes": std::fs::metadata(zip)?.len() }))
    }

    /// it is, so taking the same zip in twice changes nothing the second time. `{battles, logs, rows, results, seen,
    /// notes, personal, ui, other}`: how much came in, `battles` being the battles new to 历史 or 战绩.
    fn import(&self, zip: &Path) -> Result<Value> {
        let mut zip = std::fs::File::open(zip).context("打不开这个文件").and_then(|f| Archive::open(f).context("不是 zip 文件"))?;
        let names = zip.names();
        let known = |n: &str| [RECENT, RESULTS, SEEN, UI, LAYOUT, NOTES].contains(&n) || account(n).is_some() || is_log(n);
        if !names.iter().any(|n| known(n)) {
            // a zip of the game's replays, taken for a backup (seen 2026-12-16)
            if names.iter().any(|n| radar_core::live::replay::is_replay(std::path::Path::new(n))) {
                bail!("这是录像压缩包，不是备份；解压到游戏的 replays 目录，再点「导入录像」");
            }
            bail!("不是海猴通鉴的备份");
        }
        let mut read = |name: &str| zip.read(name).with_context(|| format!("备份里的 {name} 坏了"));
        let mut battles = BTreeSet::new();

        // logs first: by the time a row or a result is here, so is the log it goes with
        let mut have = Vec::new();
        walk(&self.data.join(LOGS), LOGS, &mut have);
        let mut have: HashSet<String> = have.iter().map(|n| stem(n).to_string()).collect();
        let mut logs = 0;
        // one battle, one log: under another extension (the format changed) it is still here
        for name in names.iter().filter(|n| is_log(n) && have.insert(stem(n).to_string())) {
            self.write_new(name, &read(name)?)?;
            battles.extend(battle(name));
            logs += 1;
        }

        let results = if names.iter().any(|n| n == RESULTS) { self.merge_results(&read(RESULTS)?)? } else { 0 };

        let mut rows = 0;
        if names.iter().any(|n| n == RECENT) {
            let theirs = read(RECENT)?.split(|b| *b == b'\n').filter_map(|l| serde_json::from_slice(l).ok()).collect();
            let added = self.recent.merge(theirs).context("近期战绩没存上")?;
            rows = added.len();
            battles.extend(added);
        }

        let seen = if names.iter().any(|n| n == SEEN) { self.merge_seen(&read(SEEN)?)? } else { 0 };
        let notes = if names.iter().any(|n| n == NOTES) { self.merge_notes(&read(NOTES)?)? } else { 0 };

        let adapters: Vec<(&String, Vec<u8>)> = names.iter().filter(|n| account(n).is_some()).map(|n| Ok((n, read(n)?))).collect::<Result<_>>()?;
        let swap = || adapters.iter().map(|(name, theirs)| self.merge_personal(name, theirs)).sum::<Result<usize>>();
        let personal = match &self.learner {
            Some(learner) if !adapters.is_empty() => learner.swapping(swap),
            _ => swap(),
        }?;

        // 设置 is this machine's (the game folder, the window): only a machine without any takes the backup's
        let mut ui = false;
        for file in [UI, LAYOUT] {
            if names.iter().any(|n| n == file) && !self.data.join(file).exists() {
                self.write_new(file, &read(file)?)?;
                ui = true;
            }
        }
        let other = results + seen + notes + personal > 0 || ui;
        Ok(json!({ "battles": battles.len(), "logs": logs, "rows": rows, "results": results, "seen": seen, "notes": notes, "personal": personal, "ui": ui, "other": other }))
    }

    /// The backup's 玩家备注 merged into the ones here (`Notes::merge`). Returns how many people changed. Notes here
    /// that cannot be read are not written over. The window reads the file again once told of the import.
    fn merge_notes(&self, theirs: &[u8]) -> Result<usize> {
        let Ok(theirs) = Notes::parse(theirs) else { return Ok(0) };
        let mut mine = Notes::read(&self.data).context("本机的玩家备注读不了")?;
        let changed = mine.merge(theirs);
        if changed > 0 {
            mine.write(&self.data).context("玩家备注没存上")?;
        }
        Ok(changed)
    }

    /// A file that is not here yet, written whole elsewhere in the data folder and moved in: nothing reads half of it.
    fn write_new(&self, name: &str, bytes: &[u8]) -> Result<()> {
        let (to, tmp) = (self.data.join(name), self.data.join("backup-import.tmp"));
        let moved = std::fs::create_dir_all(to.parent().unwrap_or(&self.data)).and_then(|()| std::fs::write(&tmp, bytes)).and_then(|()| std::fs::rename(&tmp, &to));
        moved.with_context(|| format!("{name} 写不进数据目录"))
    }

    /// The results of battles that have none here. Returns how many.
    fn merge_results(&self, theirs: &[u8]) -> Result<usize> {
        let Ok(theirs) = serde_json::from_slice::<Map<String, Value>>(theirs) else { return Ok(0) };
        let _held = self.results.lock().unwrap_or_else(|e| e.into_inner());
        let path = self.data.join(RESULTS);
        let mut mine = match std::fs::read(&path) {
            Err(e) if e.kind() == ErrorKind::NotFound => Map::new(),
            // as `history::list`: results that cannot be read now are not written over
            read => match read.ok().and_then(|b| serde_json::from_slice::<Map<String, Value>>(&b).ok()) {
                Some(mine) => mine,
                None => {
                    eprintln!("本机的 {RESULTS} 现在读不了，备份里的对局结果没有并进来");
                    return Ok(0);
                }
            },
        };
        let before = mine.len();
        for (id, result) in theirs {
            mine.entry(id).or_insert(result);
        }
        let added = mine.len() - before;
        if added > 0 {
            radar_core::cache::replace(&path, Value::Object(mine).to_string()).context("对局结果没存上")?;
        }
        Ok(added)
    }

    /// The lines of battles that have none here, added at the end of the table as its owner adds them. Returns how many.
    fn merge_seen(&self, theirs: &[u8]) -> Result<usize> {
        let path = self.data.join(SEEN);
        let mine = match std::fs::read(&path) {
            Err(e) if e.kind() == ErrorKind::NotFound => Vec::new(),
            read => read.context("观察表读不了")?,
        };
        let id = |line: &[u8]| serde_json::from_slice::<Value>(line).ok()?.get("id")?.as_str().map(str::to_owned);
        let mut have: HashSet<String> = mine.split(|b| *b == b'\n').filter_map(id).collect();
        // a table cut off in the middle of a line must not swallow the first one added
        let mut add: Vec<u8> = if mine.is_empty() || mine.ends_with(b"\n") { Vec::new() } else { b"\n".to_vec() };
        let mut added = 0;
        for line in theirs.split(|b| *b == b'\n').filter(|l| id(l).is_some_and(|i| have.insert(i))) {
            add.extend_from_slice(line);
            add.push(b'\n');
            added += 1;
        }
        if added > 0 {
            std::fs::OpenOptions::new().create(true).append(true).open(&path).and_then(|mut f| f.write_all(&add)).context("观察表没存上")?;
        }
        Ok(added)
    }

    /// The backup's personal correction for one account takes the place of the one here when it has learned from more
    /// battles (or there is none here). Returns 1 when it did. One learned under older rules is left out: the
    /// program would start it afresh anyway.
    fn merge_personal(&self, name: &str, theirs: &[u8]) -> Result<usize> {
        let learned = |bytes: &[u8]| personal::parse(bytes).ok().map(|p| (p.pre.n_battles, p.m5.n_battles));
        let Some(their) = learned(theirs) else { return Ok(0) };
        let path = self.data.join(name);
        let mine = match std::fs::read(&path) {
            Err(e) if e.kind() == ErrorKind::NotFound => None,
            // one that does not parse, or is from older rules, counts as having learned nothing, as `personal::read` takes it
            read => learned(&read.context("本机的个人修正读不了")?),
        };
        if mine.is_some_and(|mine| mine >= their) {
            return Ok(0);
        }
        radar_core::cache::replace(&path, theirs).context("个人修正没存上")?;
        Ok(1)
    }
}

/// The account of `personal-<account>.json`, the personal correction's file.
fn account(name: &str) -> Option<u64> {
    name.strip_prefix("personal-")?.strip_suffix(".json")?.parse().ok()
}

/// Whether a zip entry is a file below live-log, named so that it can only land there.
fn is_log(name: &str) -> bool {
    let plain = |part: &str| !part.is_empty() && part != "." && part != ".." && !part.contains(['\\', ':']);
    name.strip_prefix(LOGS).and_then(|n| n.strip_prefix('/')).is_some_and(|rest| rest.split('/').all(plain))
}

/// A log's path without its extensions: one battle's log has one, whatever format it is kept in.
fn stem(name: &str) -> &str {
    let file = name.rfind('/').map_or(0, |i| i + 1);
    name[file..].find('.').map_or(name, |dot| &name[..file + dot])
}

/// The battle a log is of, when it is named after one.
fn battle(log: &str) -> Option<String> {
    replay_id(&log[log.rfind('/').map_or(0, |i| i + 1)..]).map(str::to_owned)
}

/// The battle ids of recent.jsonl's lines.
fn ids(rows: &[u8]) -> impl Iterator<Item = String> + '_ {
    rows.split(|b| *b == b'\n').filter_map(|l| serde_json::from_slice::<Value>(l).ok()?.get("id")?.as_str().map(str::to_owned))
}

/// Every file in `dir` and below as `prefix/…/name`, the way a zip names it.
fn walk(dir: &Path, prefix: &str, out: &mut Vec<String>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let Ok(name) = entry.file_name().into_string() else { continue };
        let path = format!("{prefix}/{name}");
        if entry.path().is_dir() {
            walk(&entry.path(), &path, out);
        } else {
            out.push(path);
        }
    }
}

fn suffixed(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    const AT: [u16; 6] = [2026, 12, 13, 21, 30, 0];

    /// A data folder holding `files`, and the backup over it as a server without `--personal` has it.
    fn folder(name: &str, files: &[(&str, &str)]) -> (PathBuf, Backup) {
        let data = std::env::temp_dir().join(format!("potato-radar-backup-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        for (file, text) in files {
            let path = data.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        std::fs::create_dir_all(&data).unwrap();
        let backup = Backup::new(data.clone(), Arc::new(Recent::open(radar_core::recent::store::Store::open(data.join(RECENT)))), Arc::default(), None);
        (data, backup)
    }

    /// Every file below `data` but recent.jsonl with its text, by name; JSON lines as serde_json words them (a file
    /// written back has its keys in another order).
    fn files(data: &Path) -> Vec<(String, String)> {
        let mut names = Vec::new();
        walk(data, "", &mut names);
        names.sort();
        let text = |n: &String| std::fs::read_to_string(data.join(&n[1..])).unwrap().lines().map(|l| serde_json::from_str::<Value>(l).map_or(l.to_string(), |v| v.to_string())).collect::<Vec<_>>().join("\n");
        names.iter().filter(|n| &n[1..] != RECENT).map(|n| (n.clone(), text(n))).collect()
    }

    /// recent.jsonl with a row for each id, all alike but for `damage`.
    fn rows(ids: &[&str], damage: f64) -> String {
        let fixture: Value = serde_json::from_str(include_str!("../../radar-core/tests/fixtures/recent_rows.json")).unwrap();
        let mut row = fixture["rows"][0].clone();
        row["damage"] = json!(damage);
        ids.iter().map(|id| {
            row["id"] = json!(id);
            format!("{row}\n")
        }).collect()
    }

    fn personal(pre: u64, m5: u64) -> String {
        json!({ "learned": personal::stamp(), "pre": { "n_battles": pre, "seen": ["x"] }, "m5": { "n_battles": m5 }, "kept": "as it was" }).to_string()
    }

    fn run(backup: &Backup, import: bool, zip: &Path) -> Value {
        serde_json::from_str(&backup.run(import, zip, AT)).unwrap()
    }

    #[test]
    fn a_backup_holds_the_users_own_files_and_nothing_that_can_be_fetched_again() {
        let (data, backup) = folder("export", &[
            (RECENT, &rows(&["20261212_025530", "20261101_000000"], 2.0)),
            (RESULTS, r#"{"20261212_025530":{"result":"win","duration":900}}"#),
            (UI, r#"{"width":900}"#),
            (NOTES, r#"{"people":{"1":{"tags":["大佬"]}}}"#),
            ("personal-2900000001.json", &personal(3, 2)),
            ("live-log/20261212_025530.jsonl", "{\"battle\":{}}\n"),
            ("live-log/20261213_010203.pack", ""),
            ("players.json", "{}"),
            ("clans.json", "{}"),
            ("expected.json", "{}"),
            ("ships-extra.json", "{}"),
            ("shiptool.json", "{}"),
            ("serve.log", "x"),
            ("personal-2900000001.json.tmp", "x"),
            ("model/app-1/win_live.json", "{}"),
        ]);
        let zip = data.join("海猴通鉴-备份-20261213.zip");
        let said = run(&backup, false, &zip);
        // three battles: two rows, one of them logged, and one log without a row
        assert_eq!((said["battles"].as_u64(), said["files"].as_u64(), said["bytes"].as_u64()), (Some(3), Some(7), Some(std::fs::metadata(&zip).unwrap().len())));
        let mut names = Archive::open(std::fs::File::open(&zip).unwrap()).unwrap().names();
        names.sort();
        assert_eq!(names, [RESULTS, "live-log/20261212_025530.jsonl", "live-log/20261213_010203.pack", NOTES, "personal-2900000001.json", RECENT, UI]);
        assert!(!suffixed(&zip, ".part").exists());
        // only a .zip is written, and a failure leaves nothing behind
        assert_eq!(run(&backup, false, &data.join(UI))["error"], "备份要存成 .zip");
        assert!(run(&backup, false, &data.join("no-such-folder").join("a.zip"))["error"].is_string());
        std::fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn an_import_adds_what_is_missing_and_keeps_what_is_here() {
        let (from, theirs) = folder("from", &[
            (RECENT, &rows(&["20261201_000000", "20261202_000000"], 2.0)),
            (RESULTS, r#"{"20261201_000000":{"result":"win","duration":1},"20261202_000000":{"result":"loss","duration":2}}"#),
            (SEEN, "{\"id\":\"20261201_000000\",\"p\":[]}\n{\"id\":\"20261202_000000\",\"p\":[]}\n"),
            (UI, r#"{"width":900}"#),
            (NOTES, r#"{"people":{"1":{"tags":["海猴"],"text":"他的话"},"2":{"tags":["坑"]}},"custom":["打野王"]}"#),
            ("personal-2900000001.json", &personal(9, 4)),
            ("personal-2900000002.json", &personal(1, 1)),
            ("personal-2900000003.json", &personal(5, 5)),
            // learned before 2026-12-16, without the owner's own stats: not brought in
            ("personal-2900000004.json", r#"{"pre":{"n_battles":99},"m5":{"n_battles":99}}"#),
            ("live-log/20261201_000000.jsonl", "theirs 1\n"),
            ("live-log/20261202_000000.jsonl", "theirs 2\n"),
            ("live-log/20261203_000000.jsonl", "theirs 3\n"),
        ]);
        let zip = from.join("a.zip");
        assert!(run(&theirs, false, &zip)["error"].is_null());

        let (data, backup) = folder("into", &[
            (RECENT, &rows(&["20261201_000000"], 1.0)),
            (RESULTS, r#"{"20261201_000000":{"result":"draw","duration":7}}"#),
            (SEEN, "{\"id\":\"20261201_000000\",\"p\":[\"mine\"]}"), // cut off: no newline at its end
            (UI, r#"{"width":720}"#),
            (NOTES, r#"{"people":{"1":{"tags":["大佬"],"text":"我的话"}}}"#),
            ("personal-2900000001.json", &personal(2, 2)),
            ("personal-2900000002.json", &personal(1, 1)),
            ("live-log/20261201_000000.jsonl", "mine 1\n"),
            ("live-log/20261202_000000.pack", "mine 2, packed"),
        ]);
        let said = run(&backup, true, &zip);
        // battle 2 is new to 战绩, battle 3 to 历史; battle 2's log is here in another format
        assert_eq!(said, json!({ "battles": 2, "logs": 1, "rows": 1, "results": 1, "seen": 1, "notes": 2, "personal": 2, "ui": false, "other": true }));
        let read = |name: &str| std::fs::read_to_string(data.join(name)).unwrap();
        assert_eq!((read("live-log/20261201_000000.jsonl"), read("live-log/20261203_000000.jsonl")), ("mine 1\n".into(), "theirs 3\n".into()));
        assert!(!data.join("live-log/20261202_000000.jsonl").exists());
        let results: Value = serde_json::from_str(&read(RESULTS)).unwrap();
        assert_eq!(results, json!({ "20261201_000000": { "result": "draw", "duration": 7 }, "20261202_000000": { "result": "loss", "duration": 2 } }));
        assert_eq!(read(SEEN), "{\"id\":\"20261201_000000\",\"p\":[\"mine\"]}\n{\"id\":\"20261202_000000\",\"p\":[]}\n");
        assert_eq!(read(UI), r#"{"width":720}"#);
        // his tags gain theirs, their line comes in after his (both files before 小本本); someone new comes in whole
        let notes = Notes::read(&data).unwrap();
        let one = notes.get("1").unwrap();
        assert_eq!((one.tags.clone(), one.lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>()), (vec!["大佬".into(), "海猴".into()], vec!["我的话", "他的话"]));
        assert_eq!((notes.get("2").unwrap().tags.clone(), notes.custom.clone()), (vec!["坑".to_string()], vec!["打野王".to_string()]));
        // the one that learned more, byte for byte; the same count keeps the one here; an account new here comes in
        assert_eq!([read("personal-2900000001.json"), read("personal-2900000002.json"), read("personal-2900000003.json")], [personal(9, 4), personal(1, 1), personal(5, 5)]);
        assert!(!data.join("personal-2900000004.json").exists());
        // the row here stays as it was, and the server's own copies have the new one without a restart
        let rows_of = |recent: &Recent| recent.rows().iter().map(|r| (r.id.clone(), r.damage)).collect::<Vec<_>>();
        assert_eq!(rows_of(&backup.recent), [("20261201_000000".to_string(), 1.0), ("20261202_000000".to_string(), 2.0)]);
        assert_eq!(rows_of(&Recent::open(radar_core::recent::store::Store::open(data.join(RECENT)))), rows_of(&backup.recent));

        // the same zip again: nothing comes in, no file changes
        let before = files(&data);
        assert_eq!(run(&backup, true, &zip), json!({ "battles": 0, "logs": 0, "rows": 0, "results": 0, "seen": 0, "notes": 0, "personal": 0, "ui": false, "other": false }));
        assert_eq!(files(&data), before);
        assert!(!data.join("backup-import.tmp").exists());
        std::fs::remove_dir_all(&from).unwrap();
        std::fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn an_empty_folder_takes_everything_and_then_equals_the_source() {
        let (from, theirs) = folder("whole", &[
            (RECENT, &rows(&["20261201_000000", "20261202_000000"], 2.0)),
            (RESULTS, r#"{"20261201_000000":{"result":"win","duration":1}}"#),
            (SEEN, "{\"id\":\"20261201_000000\",\"p\":[]}\n"),
            (UI, r#"{"width":900}"#),
            // as the window writes it, so the merged file is the same byte for byte
            (NOTES, &{
                let mut n = Notes::default();
                n.toggle("1", "a", "大佬", 0);
                serde_json::to_string_pretty(&n).unwrap()
            }),
            ("personal-2900000001.json", &personal(9, 4)),
            ("live-log/20261201_000000.jsonl", "theirs 1\n"),
            ("live-log/15.11/20261202_000000.jsonl", ""),
        ]);
        let zip = from.join("a.zip");
        run(&theirs, false, &zip);
        let (data, backup) = folder("empty", &[]);
        assert_eq!(run(&backup, true, &zip), json!({ "battles": 2, "logs": 2, "rows": 2, "results": 1, "seen": 1, "notes": 1, "personal": 1, "ui": true, "other": true }));
        std::fs::remove_file(&zip).unwrap();
        assert_eq!(files(&data), files(&from));
        assert_eq!(backup.recent.rows(), theirs.recent.rows());
        std::fs::remove_dir_all(&from).unwrap();
        std::fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn a_file_that_is_no_backup_changes_nothing() {
        let (data, backup) = folder("not", &[(RECENT, &rows(&["20261201_000000"], 2.0))]);
        let before = files(&data);
        let other = data.join("other.zip");
        let mut zip = Writer::new(Vec::new(), AT);
        // names that would land outside live-log, and a stranger's file
        for name in ["live-log/../players.json", "live-log//x", "live-log/C:/x", "live-log\\x", "live-logs/x", "readme.txt"] {
            zip.add(name, b"x").unwrap();
            assert!(!is_log(name), "{name}");
        }
        std::fs::write(&other, zip.finish().unwrap()).unwrap();
        assert_eq!(run(&backup, true, &other)["error"], "不是海猴通鉴的备份");
        std::fs::write(&other, "not a zip at all, but long enough to look for a directory in").unwrap();
        assert_eq!(run(&backup, true, &other)["error"], "不是 zip 文件");
        assert_eq!(run(&backup, true, &data.join("none.zip"))["error"], "打不开这个文件");
        std::fs::remove_file(&other).unwrap();
        assert_eq!(files(&data), before);
        std::fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn logs_are_told_apart_by_battle_not_by_format() {
        assert_eq!((stem("live-log/20261201_000000.jsonl"), stem("live-log/20261201_000000.pack.gz"), stem("live-log/15.11/a")), ("live-log/20261201_000000", "live-log/20261201_000000", "live-log/15.11/a"));
        assert_eq!((battle("live-log/20261201_000000.jsonl"), battle("live-log/notes.txt")), (Some("20261201_000000".into()), None));
        assert_eq!((account("personal-2900000001.json"), account("personal-2900000001.json.tmp"), account("personal-x.json")), (Some(2900000001), None, None));
    }
}
