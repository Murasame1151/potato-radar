//! The rows on disk (`recent.jsonl`), and filling in battles that have a replay but no row yet.
use super::{digest, log, Row};
use crate::live::replay;
use anyhow::Result;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::SystemTime;

/// (arena JSON, results packet or None while the battle is not over) of a replay file.
pub type Reader<'a> = dyn Fn(&Path) -> Result<(Value, Option<Value>)> + 'a;

pub struct Store {
    path: PathBuf,
    rows: Vec<Row>,
    unsaved: usize,
    retry_read: bool,
    /// Replays that gave no row, as they were (size, written): decrypting one again only helps once the game rewrites it.
    tried: HashMap<PathBuf, (u64, SystemTime)>,
    progress: Arc<Progress>,
    /// Every replay read here also goes into this table; one it lacks is read for that alone.
    seen: Option<Arc<crate::seen::Table>>,
}

/// How far the running sync is, readable without the store's lock: replays opened so far, and to open.
#[derive(Debug, Default)]
pub struct Progress {
    pub done: AtomicUsize,
    pub total: AtomicUsize,
}

impl Store {
    /// The rows in `path`; lines that do not parse are skipped, no file is no rows.
    pub fn open(path: PathBuf) -> Self {
        let rows = Self::read(&path);
        Self { path, retry_read: rows.is_err(), rows: rows.unwrap_or_default(), unsaved: 0, tried: HashMap::new(), progress: Arc::default(), seen: None }
    }

    pub fn with_seen(mut self, seen: Arc<crate::seen::Table>) -> Self {
        self.seen = Some(seen);
        self
    }

    pub fn seen_table(&self) -> Option<Arc<crate::seen::Table>> {
        self.seen.clone()
    }

    fn read(path: &Path) -> Result<Vec<Row>> {
        let bytes = match std::fs::read(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            result => result?,
        };
        Ok(bytes.split(|b| *b == b'\n').filter_map(|l| serde_json::from_slice(l).ok()).collect())
    }

    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    /// The progress of this store's syncs, to keep beside it.
    pub fn progress(&self) -> Arc<Progress> {
        self.progress.clone()
    }

    /// Adds a row for every finished replay in `replay_dirs` (and their subfolders) that has none yet, with what the log of
    /// the same name in `log_dir` adds. Returns how many were added.
    pub fn sync(&mut self, replay_dirs: &[PathBuf], log_dir: &Path) -> Result<usize> {
        self.sync_with(replay_dirs, log_dir, &|p| replay::read(p).map(|(arena, stream)| (arena, replay::results(&stream))))
    }

    /// `sync` with another way to read a replay.
    pub fn sync_with(&mut self, replay_dirs: &[PathBuf], log_dir: &Path, read: &Reader) -> Result<usize> {
        // A temporarily locked file can hold battles whose replays have already expired.
        if self.retry_read {
            self.rows = Self::read(&self.path)?;
            self.retry_read = false;
        }
        let mut known: HashSet<String> = self.rows.iter().map(|r| r.id.clone()).collect();
        let before = self.path.parent().and_then(unread_before);
        let seen = self.seen.clone();
        let noted = |id: &str| seen.as_ref().is_none_or(|s| s.has(id));
        let mut files = Vec::new();
        for dir in replay_dirs {
            replays(dir, &mut files);
        }
        let replay_by_id: HashMap<String, PathBuf> = files.iter().filter_map(|f| Some((replay_id(f.file_name()?.to_str()?)?.to_string(), f.clone()))).collect();
        // only the replays to open count, so a sync with nothing new shows 0 / 0 rather than 0 / every replay
        let todo: Vec<(PathBuf, (u64, SystemTime))> = files
            .into_iter()
            .filter(|f| f.file_name().and_then(|n| n.to_str()).and_then(replay_id).is_some_and(|id| read_now(id, before.as_deref()) && (!known.contains(id) || !noted(id))))
            .filter_map(|f| {
                let now = f.metadata().ok().and_then(|m| Some((m.len(), m.modified().ok()?)))?;
                (self.tried.get(&f) != Some(&now)).then_some((f, now))
            })
            .collect();
        self.progress.done.store(0, Ordering::Relaxed);
        self.progress.total.store(todo.len(), Ordering::Relaxed);
        // a battle the player sails in a test ship is neither a row nor seen (`Catalog::plays_test_ship`)
        let catalog = crate::ships::Catalog::load(Some(self.path.with_file_name("ships-extra.json")));
        for (file, now) in todo {
            let id = file.file_name().and_then(|n| n.to_str()).and_then(replay_id).unwrap_or_default();
            // the same battle can sit in two folders
            let has_row = known.contains(id);
            if has_row && noted(id) {
                self.progress.done.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            let finished = read(&file).ok().and_then(|(arena, results)| Some((arena, results?))).filter(|(arena, _)| !catalog.plays_test_ship(arena));
            let noted = finished.as_ref().is_some_and(|(arena, results)| seen.as_ref().is_none_or(|s| s.record(arena, results, id)));
            let digested = finished.filter(|_| !has_row).and_then(|(arena, results)| {
                let mut row = digest::row(&arena, &results, id)?;
                row.log = log::facts(&log_dir.join(format!("{id}.jsonl")), results["accountDBID"].as_i64()?);
                Some(row)
            });
            self.progress.done.fetch_add(1, Ordering::Relaxed);
            if !noted || !has_row && digested.is_none() {
                self.tried.insert(file, now);
            }
            let Some(row) = digested else { continue };
            known.insert(row.id.clone());
            self.rows.push(row);
            self.unsaved += 1;
        }
        // "pvp" too, and is told by the seen table, which has read every replay by now
        // rows an older version stored without 开局预判 from the log: read once more, the margin standing in where the
        // log has no frame before 2:00
        let mut reread = false;
        for row in self.rows.iter_mut().filter(|r| r.log.with.is_some() && r.log.pre.is_none()) {
            row.log.pre = log::facts(&log_dir.join(format!("{}.jsonl", row.id)), 0).pre.or(row.log.margin);
            reread = true;
        }
        // Old rows without owner account / region / name get them from the replay header, else the live log;
        // rows with neither fall back to the most recent battle's account.
        let mut filled_any = false;
        for row in self.rows.iter_mut().filter(|r| r.account.is_none() || r.region.is_none() || r.name.is_none()) {
            if let Some(path) = replay_by_id.get(&row.id) {
                if let Some((acc, name)) = replay::header_info(path) {
                    if row.account.is_none() && acc.is_some() {
                        row.account = acc;
                        filled_any = true;
                    }
                    if row.name.is_none() && name.is_some() {
                        row.name = name;
                        filled_any = true;
                    }
                }
            }
            if row.account.is_none() || row.region.is_none() || row.name.is_none() {
                if let Some(battle) = crate::history::first_battle(log_dir, &row.id) {
                    let (acc, reg, name) = crate::history::battle_owner(&battle);
                    if row.account.is_none() && acc.is_some() {
                        row.account = acc;
                        filled_any = true;
                    }
                    if row.region.is_none() && reg.is_some() {
                        row.region = reg;
                        filled_any = true;
                    }
                    if row.name.is_none() && name.is_some() {
                        row.name = name;
                        filled_any = true;
                    }
                }
            }
            if row.region.is_none() {
                if let Some(reg) = row.account.and_then(crate::game::Region::from_account) {
                    row.region = Some(reg);
                    filled_any = true;
                }
            }
        }
        if let Some((acc, reg, name)) = self
            .rows
            .iter()
            .filter(|r| r.account.is_some())
            .max_by(|a, b| a.id.cmp(&b.id))
            .map(|r| (r.account, r.region.or_else(|| r.account.and_then(crate::game::Region::from_account)), r.name.clone()))
        {
            for row in self.rows.iter_mut().filter(|r| r.account.is_none()) {
                row.account = acc;
                if row.region.is_none() {
                    row.region = reg;
                }
                if row.name.is_none() {
                    row.name = name.clone();
                }
                filled_any = true;
            }
        }
        let before = self.rows.len();
        self.rows.retain(|r| r.mode == "ranked" || r.mode == "pvp" && !seen.as_ref().is_some_and(|s| s.not_random(&r.id)));
        if self.unsaved > 0 || reread || filled_any || self.rows.len() < before {
            self.save()?;
        }
        Ok(std::mem::take(&mut self.unsaved))
    }

    /// Gives row `id` what a log written after it says (the replay import), and saves. False when there is no such row.
    pub fn set_log(&mut self, id: &str, log: super::Log) -> Result<bool> {
        let Some(row) = self.rows.iter_mut().find(|r| r.id == id) else { return Ok(false) };
        row.log = log;
        self.save()?;
        Ok(true)
    }

    /// Returns the ids added.
    pub fn merge(&mut self, rows: Vec<Row>) -> Result<Vec<String>> {
        if self.retry_read {
            self.rows = Self::read(&self.path)?;
            self.retry_read = false;
        }
        let mut known: HashSet<String> = self.rows.iter().map(|r| r.id.clone()).collect();
        let new: Vec<Row> = rows.into_iter().filter(|r| known.insert(r.id.clone())).collect();
        let ids: Vec<String> = new.iter().map(|r| r.id.clone()).collect();
        // as `sync` counts them: rows a failed save leaves in memory are written by the next one
        self.unsaved += new.len();
        self.rows.extend(new);
        if self.unsaved > 0 {
            self.save()?;
            self.unsaved = 0;
        }
        Ok(ids)
    }

    fn save(&mut self) -> Result<()> {
        self.rows.sort_by(|a, b| a.id.cmp(&b.id));
        let mut text = String::new();
        for row in &self.rows {
            text += &serde_json::to_string(row)?;
            text.push('\n');
        }
        let mut tmp = self.path.clone().into_os_string();
        tmp.push(".tmp");
        // a reader never sees half a file: write it whole beside, then swap
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }
}

/// In the data folder: the moment (a `replay_id`) of the first start; battles before it are left unread until
/// 导入录像 removes the file (user, 2026-12-17: "默认不加载历史只有在设置里点击导入最近30天的录像才会"). No file:
/// every replay is read, as for whoever had the program before.
pub const UNREAD_BEFORE: &str = "unread-before.txt";

/// The moment before which the replays of `data` are left unread.
pub fn unread_before(data: &Path) -> Option<String> {
    let text = std::fs::read_to_string(data.join(UNREAD_BEFORE)).ok()?;
    replay_id(text.trim()).map(str::to_owned)
}

/// Whether the battle of replay `id` is read, under `unread_before`.
pub fn read_now(id: &str, before: Option<&str>) -> bool {
    before.is_none_or(|b| id >= b)
}

/// At the first start (no rows in `data` yet): from now on only.
pub fn start_unread(data: &Path, now: &str) -> std::io::Result<()> {
    if data.join("recent.jsonl").exists() || data.join(UNREAD_BEFORE).exists() {
        return Ok(());
    }
    std::fs::write(data.join(UNREAD_BEFORE), now)
}

/// `yyyymmdd_hhmmss`, the start of a replay's file name.
pub fn replay_id(name: &str) -> Option<&str> {
    let id = name.get(..15)?;
    id.bytes().enumerate().all(|(i, b)| if i == 8 { b == b'_' } else { b.is_ascii_digit() }).then_some(id)
}

/// Every replay (`.wowsreplay`, Lesta's `.korablireplay`) in `dir` and below, but the one the game is still writing.
pub fn replays(dir: &Path, out: &mut Vec<PathBuf>) {
    for path in std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()) {
        if path.is_dir() {
            replays(&path, out);
        } else if replay::is_replay(&path) && path.file_stem().is_some_and(|n| n != "temp") {
            out.push(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recent::digest::tests::{arena, packet, player};
    use anyhow::bail;
    use std::cell::Cell;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("potato-radar-recent-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn retry_reading_the_store_before_merging_new_replays() {
        let dir = temp("locked");
        let path = dir.join("recent.jsonl");
        std::fs::create_dir(&path).unwrap();
        let mut store = Store::open(path.clone());
        let read = |_: &Path| Ok((arena("15,11,0,1"), Some(packet(1, 0, vec![player(1, 0, 0, true, 700.0)]))));
        let dirs = std::slice::from_ref(&dir);
        assert!(store.sync_with(dirs, &dir, &read).is_err());
        std::fs::remove_dir(&path).unwrap();
        let old = dir.join("20261212_031000_x.wowsreplay");
        std::fs::write(&old, "done").unwrap();
        Store::open(path.clone()).sync_with(dirs, &dir, &read).unwrap();
        std::fs::remove_file(old).unwrap();
        std::fs::write(dir.join("20261212_032000_x.wowsreplay"), "done").unwrap();
        assert_eq!(store.sync_with(dirs, &dir, &read).unwrap(), 1);
        assert_eq!(Store::open(path).rows().len(), 2);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn retry_rows_after_a_failed_save() {
        let dir = temp("retry");
        let path = dir.join("recent.jsonl");
        let tmp = dir.join("recent.jsonl.tmp");
        std::fs::write(dir.join("20261212_031000_x.wowsreplay"), "done").unwrap();
        let mut store = Store::open(path.clone());
        let mut sync = || store.sync_with(std::slice::from_ref(&dir), &dir, &|_| {
            Ok((arena("15,11,0,1"), Some(packet(1, 0, vec![player(1, 0, 0, true, 700.0)]))))
        });
        std::fs::create_dir(&tmp).unwrap();
        assert!(sync().is_err());
        std::fs::remove_dir(tmp).unwrap();
        assert_eq!(sync().unwrap(), 1);
        assert_eq!(Store::open(path).rows().len(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rows_are_added_once_and_unfinished_replays_wait_for_a_change() {
        let dir = temp("store");
        let (a, b, logs) = (dir.join("a"), dir.join("b"), dir.join("live-log"));
        for d in [&a, &b.join("15.11"), &logs] {
            std::fs::create_dir_all(d).unwrap();
        }
        // the file's content tells the fake reader what the replay holds
        std::fs::write(a.join("20261212_025530_PASC507-Indianapolis_46_Estuary.wowsreplay"), "done").unwrap();
        std::fs::write(b.join("15.11").join("20261212_025530_PASC507-Indianapolis_46_Estuary.wowsreplay"), "done").unwrap(); // the same one
        std::fs::write(b.join("20261211_200000_x.wowsreplay"), "done").unwrap();
        std::fs::write(b.join("20261212_031000_x.wowsreplay"), "running").unwrap();
        std::fs::write(b.join("20261212_040000_x.wowsreplay"), "broken").unwrap();
        std::fs::write(b.join("temp.wowsreplay"), "done").unwrap();
        std::fs::write(b.join("not-a-replay_000.wowsreplay"), "done").unwrap();
        std::fs::write(logs.join("20261212_025530.jsonl"), "{\"battle\":{\"win\":{\"margin\":0.6}}}\n").unwrap();
        let path = dir.join("recent.jsonl");
        let mut store = Store::open(path.clone());
        let progress = store.progress();
        let counts = || (progress.done.load(Ordering::Relaxed), progress.total.load(Ordering::Relaxed));
        let reads = Cell::new(0);
        let read = |p: &Path| -> Result<(Value, Option<Value>)> {
            let (done, total) = counts();
            assert!(done < total, "{done} / {total} while reading");
            reads.set(reads.get() + 1);
            match std::fs::read_to_string(p)?.as_str() {
                "done" => Ok((arena("15,11,0,1"), Some(packet(1, 0, vec![player(1, 0, 0, true, 700.0)])))),
                "running" => Ok((arena("15,11,0,1"), None)),
                _ => bail!("broken"),
            }
        };
        assert_eq!(store.sync_with(&[a.clone(), b.clone()], &logs, &read).unwrap(), 2);
        assert_eq!(reads.get(), 4);
        // the second copy of the same battle counts as looked at, though it is not opened
        assert_eq!(counts(), (5, 5));
        let ids: Vec<_> = store.rows().iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["20261211_200000", "20261212_025530"]);
        assert_eq!(store.rows()[1].log.margin, Some(0.6));

        // nothing new: no reads, nothing written
        let written = std::fs::metadata(&path).unwrap().modified().unwrap();
        assert_eq!(store.sync_with(&[a.clone(), b.clone()], &logs, &read).unwrap(), 0);
        assert_eq!(reads.get(), 4);
        assert_eq!(counts(), (0, 0));
        assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), written);

        // a row an older version stored without 开局预判 reads its log once more; the margin stands in for a log
        // without frames before 2:00
        let old = crate::recent::Log { margin: Some(0.6), with: Some(0.5), ..Default::default() };
        store.set_log("20261212_025530", old.clone()).unwrap();
        store.set_log("20261211_200000", old).unwrap();
        std::fs::write(logs.join("20261212_025530.jsonl"), "{\"battle\":{\"win\":{\"margin\":0.6}}}\n{\"live\":{\"sec\":50,\"p\":0.3,\"own\":{\"with\":0.5}}}\n").unwrap();
        assert_eq!(store.sync_with(&[a.clone(), b.clone()], &logs, &read).unwrap(), 0);
        assert_eq!(store.rows().iter().map(|r| r.log.pre).collect::<Vec<_>>(), [Some(0.6), Some(0.3)]);
        assert_eq!(Store::open(path.clone()).rows()[1].log.pre, Some(0.3));

        // the battle ends: the replay changes and is read again
        std::fs::write(b.join("20261212_031000_x.wowsreplay"), "done").unwrap();
        assert_eq!(store.sync_with(&[a.clone(), b.clone()], &logs, &read).unwrap(), 1);
        assert_eq!(reads.get(), 5);

        // a fresh process reads the file back, a corrupt line and all
        let mut text = std::fs::read_to_string(&path).unwrap();
        text.insert_str(0, "{\"id\":\"half\n");
        let mut bytes = text.into_bytes();
        bytes.push(0xe4); // a torn multibyte character at EOF
        std::fs::write(&path, bytes).unwrap();
        let again = Store::open(path.clone());
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(again.rows(), store.rows());
        assert_eq!(again.rows().len(), 3);
    }

    #[test]
    fn a_new_install_reads_the_older_replays_only_once_asked() {
        let dir = temp("unread");
        for id in ["20261212_031000", "20261217_210000"] {
            std::fs::write(dir.join(format!("{id}_x.wowsreplay")), "done").unwrap();
        }
        let read = |_: &Path| -> Result<(Value, Option<Value>)> { Ok((arena("15,11,0,1"), Some(packet(1, 0, vec![player(1, 0, 0, true, 700.0)])))) };
        start_unread(&dir, "20261217_200000").unwrap();
        assert_eq!(unread_before(&dir).as_deref(), Some("20261217_200000"));
        let mut store = Store::open(dir.join("recent.jsonl"));
        assert_eq!(store.sync_with(std::slice::from_ref(&dir), &dir, &read).unwrap(), 1, "the battle after the first start only");
        // 导入录像 removes the mark; a start with rows on disk never writes one again
        std::fs::remove_file(dir.join(UNREAD_BEFORE)).unwrap();
        start_unread(&dir, "20261218_000000").unwrap();
        assert_eq!(unread_before(&dir), None);
        assert_eq!(store.sync_with(std::slice::from_ref(&dir), &dir, &read).unwrap(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn every_replay_goes_into_the_seen_table_once() {
        let dir = temp("seen");
        std::fs::write(dir.join("20261212_031000_x.wowsreplay"), "done").unwrap();
        let reads = Cell::new(0);
        let read = |_: &Path| -> Result<(Value, Option<Value>)> {
            reads.set(reads.get() + 1);
            Ok((arena("15,11,0,1"), Some(packet(1, 0, vec![player(1, 0, 0, true, 700.0)]))))
        };
        let (dirs, seen) = (std::slice::from_ref(&dir), dir.join("seen.jsonl"));
        let open = || Store::open(dir.join("recent.jsonl")).with_seen(Arc::new(crate::seen::Table::open(seen.clone())));
        let mut store = open();
        assert_eq!(store.sync_with(dirs, &dir, &read).unwrap(), 1);
        assert_eq!(store.sync_with(dirs, &dir, &read).unwrap(), 0);
        assert_eq!(reads.get(), 1);
        // a row from before the table existed: its replay is read once more, for the table alone
        std::fs::remove_file(&seen).unwrap();
        let mut store = open();
        assert_eq!(store.sync_with(dirs, &dir, &read).unwrap(), 0);
        assert_eq!(store.sync_with(dirs, &dir, &read).unwrap(), 0);
        assert_eq!(open().sync_with(dirs, &dir, &read).unwrap(), 0);
        assert_eq!((reads.get(), store.rows().len(), crate::seen::read(&seen).len()), (2, 1, 1));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rows_of_battles_no_longer_recorded_are_dropped() {
        use serde_json::json;
        let dir = temp("unrecorded");
        let ids = ["20261213_195752", "20261213_200000", "20261213_210000", "20261213_220000"];
        let kind = |id: &str| match &id[9..] {
            "195752" | "012449" => ("pvp", 1),
            "210000" => ("cooperative", 12),
            "220000" => ("ranked", 7),
            _ => ("pvp", 12),
        };
        let results = || packet(1, 0, vec![player(1, 0, 0, true, 700.0)]);
        // the rows as an older version wrote them: one for every kind
        let lines: String = ids
            .iter()
            .map(|id| {
                let mut row = crate::recent::digest::row(&arena("15,11,0,1"), &results(), id).unwrap();
                row.mode = kind(id).0.into();
                format!("{}\n", serde_json::to_string(&row).unwrap())
            })
            .collect();
        std::fs::write(dir.join("recent.jsonl"), lines).unwrap();
        for id in ids {
            std::fs::write(dir.join(format!("{id}_x.wowsreplay")), "done").unwrap();
        }
        let read = |p: &Path| -> Result<(Value, Option<Value>)> {
            let (group, per_team) = kind(replay_id(p.file_name().unwrap().to_str().unwrap()).unwrap());
            let mut a = arena("15,11,0,1");
            (a["matchGroup"], a["playersPerTeam"]) = (json!(group), json!(per_team));
            Ok((a, Some(results())))
        };
        let (dirs, seen) = (std::slice::from_ref(&dir), dir.join("seen.jsonl"));
        let open = || Store::open(dir.join("recent.jsonl")).with_seen(Arc::new(crate::seen::Table::open(seen.clone())));
        let ids_of = |s: &Store| s.rows().iter().map(|r| r.id.clone()).collect::<Vec<_>>();
        let mut store = open();
        store.sync_with(dirs, &dir, &read).unwrap();
        assert_eq!(ids_of(&store), ["20261213_200000", "20261213_220000"]);
        std::fs::write(dir.join("20261214_012449_x.wowsreplay"), "done").unwrap();
        assert_eq!(store.sync_with(dirs, &dir, &read).unwrap(), 0);
        assert_eq!(ids_of(&open()), ["20261213_200000", "20261213_220000"]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn old_rows_backfill_account_and_region_from_replay_log_and_latest() {
        let dir = temp("backfill");
        let (replays, logs) = (dir.join("replays"), dir.join("live-log"));
        std::fs::create_dir_all(&replays).unwrap();
        std::fs::create_dir_all(&logs).unwrap();
        let fixture: Value = serde_json::from_str(include_str!("../../tests/fixtures/recent_rows.json")).unwrap();
        let mk = |id: &str| {
            let mut r: Row = serde_json::from_value(fixture["rows"][0].clone()).unwrap();
            r.id = id.into();
            (r.account, r.region, r.name) = (None, None, None);
            r
        };
        // 1: has replay header (EU), 2: has live-log only (ASIA), 3: has neither -> falls back to newest (2, ASIA)
        let rows = [mk("20261214_100000"), mk("20261216_120000"), mk("20261210_100000")];
        let text: String = rows.iter().map(|r| format!("{}\n", serde_json::to_string(r).unwrap())).collect();
        std::fs::write(dir.join("recent.jsonl"), text).unwrap();

        let mut rep = vec![0x12, 0x32, 0x34, 0x11];
        rep.extend_from_slice(&3u32.to_le_bytes());
        for blk in [&br#"{"playerName":"gabaleuro"}"#[..], b"{}", b"676290577.12345"] {
            rep.extend_from_slice(&(blk.len() as u32).to_le_bytes());
            rep.extend_from_slice(blk);
        }
        std::fs::write(replays.join("20261214_100000_x.wowsreplay"), rep).unwrap();
        std::fs::write(
            logs.join("20261216_120000.jsonl"),
            r#"{"battle":{"region":"ASIA","allies":{"players":[{"is_self":true,"account_id":"2031646775","name":"gabale"}]}}}"#.to_string() + "\n",
        )
        .unwrap();

        let mut store = Store::open(dir.join("recent.jsonl"));
        assert_eq!(store.sync_with(&[replays], &logs, &|_| bail!("unused")).unwrap(), 0);
        let got: HashMap<_, _> = store.rows().iter().map(|r| (r.id.as_str(), (r.account, r.region, r.name.as_deref()))).collect();
        assert_eq!(got["20261214_100000"], (Some(676_290_577), Some(crate::game::Region::Eu), Some("gabaleuro")));
        assert_eq!(got["20261216_120000"], (Some(2_031_646_775), Some(crate::game::Region::Asia), Some("gabale")));
        assert_eq!(got["20261210_100000"], (Some(2_031_646_775), Some(crate::game::Region::Asia), Some("gabale")));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[ignore = "reads the replays and logs of this machine"]
    fn real_replays_match_the_prototype() {
        fn close(a: &Value, b: &Value) -> bool {
            match (a, b) {
                (Value::Number(x), Value::Number(y)) => (x.as_f64().unwrap() - y.as_f64().unwrap()).abs() <= 1e-9,
                (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(x, y)| close(x, y)),
                (Value::Object(x), Value::Object(y)) => x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| close(v, w))),
                _ => a == b,
            }
        }
        let fixture: Value = serde_json::from_str(include_str!("../../tests/fixtures/recent_rows.json")).unwrap();
        let dir = temp("real");
        let logs = crate::data::dir().join("live-log");
        let mut store = Store::open(dir.join("recent.jsonl"));
        store.sync(&[PathBuf::from(r"D:\World_of_Warships\replays")], &logs).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        let mine: HashMap<&str, &Row> = store.rows().iter().map(|r| (r.id.as_str(), r)).collect();
        let mut compared = 0;
        for want in fixture["rows"].as_array().unwrap() {
            let Some(got) = mine.get(want["id"].as_str().unwrap()) else { continue };
            let got = serde_json::to_value(got).unwrap();
            assert!(close(&got, want), "\n got {got}\nwant {want}");
            compared += 1;
        }
        assert!(!mine.is_empty(), "the game folder's replays gave no rows");
        // the game keeps its newest replays only: once the prototype's battles are gone there is nothing to compare
        if compared == 0 {
            eprintln!("skipped: none of the prototype's {} battles is in the game folder any more", fixture["rows"].as_array().unwrap().len());
        }
    }
}
