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
    /// Replays skipped as test ships, keyed with `(replay_stamp, (ships_extra_stamp, ships_testing_stamp))` so updating either file retries them.
    tried_test: HashMap<PathBuf, ((u64, SystemTime), (Option<(u64, SystemTime)>, Option<(u64, SystemTime)>))>,
    /// Last `(path, size, mtime)` read for a row's log so Settler additions refresh `row.log`.
    log_seen: HashMap<String, (PathBuf, u64, SystemTime)>,
    progress: Arc<Progress>,
    /// Every replay read here also goes into this table; one it lacks is read for that alone.
    seen: Option<Arc<crate::seen::Table>>,
    /// The entity definitions (`live::Defs::load`): with them a Lesta battle tells the seen table some enemies' damage.
    defs: Option<PathBuf>,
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
        Self {
            path,
            retry_read: rows.is_err(),
            rows: rows.unwrap_or_default(),
            unsaved: 0,
            tried: HashMap::new(),
            tried_test: HashMap::new(),
            log_seen: HashMap::new(),
            progress: Arc::default(),
            seen: None,
            defs: None,
        }
    }

    pub fn with_defs(mut self, defs: PathBuf) -> Self {
        self.defs = Some(defs);
        self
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
        Ok(bytes
            .split(|b| *b == b'\n')
            .filter_map(|l| serde_json::from_slice::<Row>(l).ok())
            .filter(|r| crate::history::is_id(&r.id))
            .collect())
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
        self.sync_sighted(replay_dirs, log_dir, crate::live::lesta::add_sighted)
    }

    fn sync_sighted(&mut self, replay_dirs: &[PathBuf], log_dir: &Path, add_sighted: impl Fn(&Path, &Value, &[u8], &mut Value)) -> Result<usize> {
        let defs = self.defs.clone();
        let seen = self.seen.clone();
        self.sync_with(replay_dirs, log_dir, &|p| {
            let need_sighted = seen.as_ref().is_some_and(|s| {
                p.file_name().and_then(|n| n.to_str()).and_then(replay_id).is_some_and(|id| !s.has(id))
            });
            read_replay(p, defs.as_deref().filter(|_| need_sighted), &add_sighted)
        })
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
        let extra_path = self.path.with_file_name("ships-extra.json");
        let catalog_stamp = (file_stamp(&extra_path), file_stamp(&self.path.with_file_name("ships-testing.json")));
        // only the replays to open count, so a sync with nothing new shows 0 / 0 rather than 0 / every replay
        let todo: Vec<(PathBuf, (u64, SystemTime))> = files
            .into_iter()
            .filter(|f| f.file_name().and_then(|n| n.to_str()).and_then(replay_id).is_some_and(|id| read_now(id, before.as_deref()) && (!known.contains(id) || !noted(id))))
            .filter_map(|f| {
                let now = file_stamp(&f)?;
                (self.tried.get(&f) != Some(&now) && self.tried_test.get(&f) != Some(&(now, catalog_stamp))).then_some((f, now))
            })
            .collect();
        self.progress.done.store(0, Ordering::Relaxed);
        self.progress.total.store(todo.len(), Ordering::Relaxed);
        // a battle the player sails in a test ship is neither a row nor seen (`Catalog::plays_test_ship`)
        let catalog = crate::ships::Catalog::load_for(Some(extra_path), false);
        for (file, now) in todo {
            let id = file.file_name().and_then(|n| n.to_str()).and_then(replay_id).unwrap_or_default();
            if !crate::history::is_id(id) {
                self.progress.done.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            // the same battle can sit in two folders
            let has_row = known.contains(id);
            if has_row && noted(id) {
                self.progress.done.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            let (arena, results) = match read(&file) {
                Err(e) => {
                    self.progress.done.fetch_add(1, Ordering::Relaxed);
                    if !transient_io(&e) {
                        self.tried.insert(file, now);
                    }
                    continue;
                }
                Ok((_, None)) => {
                    self.progress.done.fetch_add(1, Ordering::Relaxed);
                    self.tried.insert(file, now);
                    continue;
                }
                Ok((arena, Some(_))) if catalog.plays_test_ship(&arena) => {
                    self.progress.done.fetch_add(1, Ordering::Relaxed);
                    self.tried_test.insert(file, (now, catalog_stamp));
                    continue;
                }
                Ok((arena, Some(results))) => (arena, results),
            };
            let noted = seen.as_ref().is_none_or(|s| s.record(&arena, &results, id));
            let digested = if has_row {
                None
            } else {
                digest::row(&arena, &results, id).and_then(|mut row| {
                    let log_path = log_dir.join(format!("{id}.jsonl"));
                    let stamp = file_stamp(&log_path)
                        .map(|(l, m)| (log_path.clone(), l, m))
                        .or_else(|| {
                            let p = log_dir.join(format!("{id}.pack"));
                            file_stamp(&p).map(|(l, m)| (p, l, m))
                        });
                    if let Some(s) = stamp {
                        self.log_seen.insert(id.to_string(), s);
                    }
                    row.log = log::facts(&log_path, results["accountDBID"].as_i64()?);
                    Some(row)
                })
            };
            self.progress.done.fetch_add(1, Ordering::Relaxed);
            if digested.is_none() && (!has_row || !noted) {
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
        for row in self.rows.iter_mut().filter(|r| r.log.with.is_some() && r.log.pre.is_none() && crate::history::is_id(&r.id)) {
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
        // Refresh `row.log` whenever the Settler (or live tail) adds to the log after the row was first made.
        for row in &mut self.rows {
            if !crate::history::is_id(&row.id) {
                continue;
            }
            let jsonl = log_dir.join(format!("{}.jsonl", row.id));
            let stamp = file_stamp(&jsonl).map(|(l, m)| (jsonl.clone(), l, m)).or_else(|| {
                let pack = log_dir.join(format!("{}.pack", row.id));
                file_stamp(&pack).map(|(l, m)| (pack, l, m))
            });
            let Some(stamp) = stamp else { continue };
            if self.log_seen.get(&row.id) == Some(&stamp) {
                continue;
            }
            self.log_seen.insert(row.id.clone(), stamp);
            let mut fresh = log::facts(&jsonl, row.account.unwrap_or(0));
            if fresh == super::Log::default() {
                continue;
            }
            if fresh.with.is_some() && fresh.pre.is_none() {
                fresh.pre = fresh.margin;
            }
            if row.account.is_none() {
                fresh.blame = row.log.blame;
            }
            if fresh != row.log {
                row.log = fresh;
                reread = true;
            }
        }
        let before = self.rows.len();
        self.rows.retain(|r| matches!(r.mode.as_str(), "ranked" | "clan") || r.mode == "pvp" && !seen.as_ref().is_some_and(|s| s.not_random(&r.id)));
        if self.rows.len() < before {
            let backup = self.path.with_file_name("recent.jsonl.before-modes");
            if crate::own::file(&self.path) && crate::own::absent(&backup) {
                if let Err(e) = std::fs::read(&self.path).and_then(|bytes| crate::cache::replace(&backup, bytes)) {
                    eprintln!("备份 recent.jsonl 失败: {e}");
                }
            }
        }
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
        let new: Vec<Row> = rows.into_iter().filter(|r| crate::history::is_id(&r.id) && known.insert(r.id.clone())).collect();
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
        // a reader never sees half a file: write it whole beside, then swap
        crate::cache::replace(&self.path, text)?;
        Ok(())
    }
}

fn read_replay(p: &Path, defs: Option<&Path>, add_sighted: impl Fn(&Path, &Value, &[u8], &mut Value)) -> Result<(Value, Option<Value>)> {
    replay::read(p).map(|(arena, stream)| {
        let mut results = replay::results(&stream);
        if let (Some(results), Some(defs), true) = (results.as_mut(), defs, crate::arena::random_json(&arena)) {
            add_sighted(defs, &arena, &stream, results);
        }
        (arena, results)
    })
}

/// File `(size, mtime)` for change detection.
fn file_stamp(path: &Path) -> Option<(u64, SystemTime)> {
    let m = path.metadata().ok()?;
    Some((m.len(), m.modified().ok()?))
}

/// Whether `err` wraps a transient OS I/O error (e.g. file locked by the game while flushing).
fn transient_io(err: &anyhow::Error) -> bool {
    err.chain().filter_map(|c| c.downcast_ref::<std::io::Error>()).any(|io| {
        matches!(
            io.kind(),
            std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted | std::io::ErrorKind::TimedOut
        ) || matches!(io.raw_os_error(), Some(32 | 33))
    })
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
    let path = data.join(UNREAD_BEFORE);
    if !crate::own::absent(&data.join("recent.jsonl")) || !crate::own::absent(&path) {
        return Ok(());
    }
    crate::cache::replace(&path, now)
}

/// `yyyymmdd_hhmmss`, the start of a replay's file name.
pub fn replay_id(name: &str) -> Option<&str> {
    let id = name.get(..15)?;
    id.bytes().enumerate().all(|(i, b)| if i == 8 { b == b'_' } else { b.is_ascii_digit() }).then_some(id)
}

/// Every replay (`.wowsreplay`, Lesta's `.korablireplay`) in `dir` and below, but the one the game is still writing.
pub fn replays(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        let path = entry.path();
        if ft.is_dir() {
            replays(&path, out);
        } else if ft.is_file() && replay::is_replay(&path) && path.file_stem().is_some_and(|n| n != "temp") {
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
        std::fs::write(dir.join("20261212_031000_x.wowsreplay"), "done").unwrap();
        let mut store = Store::open(path.clone());
        let mut sync = || store.sync_with(std::slice::from_ref(&dir), &dir, &|_| {
            Ok((arena("15,11,0,1"), Some(packet(1, 0, vec![player(1, 0, 0, true, 700.0)]))))
        });
        std::fs::create_dir(&path).unwrap();
        assert!(sync().is_err());
        assert!(!std::fs::read_dir(&dir).unwrap().flatten().any(|e| e.file_name().to_string_lossy().ends_with(".tmp")));
        std::fs::remove_dir(&path).unwrap();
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
    fn store_sync_keeps_clan_replay_row_and_keeps_seen_without_seats() {
        use serde_json::json;
        let dir = temp("clan-keep");
        let id = "20261217_200000";
        std::fs::write(dir.join(format!("{id}_x.wowsreplay")), "done").unwrap();
        let reads = Cell::new(0);
        let read = |_: &Path| -> Result<(Value, Option<Value>)> {
            reads.set(reads.get() + 1);
            let mut a = arena("15,11,0,1");
            (a["matchGroup"], a["playersPerTeam"]) = (json!("clan"), json!(7));
            Ok((a, Some(packet(1, 0, vec![player(1, 0, 0, true, 700.0)]))))
        };
        let (dirs, recent, seen) = (std::slice::from_ref(&dir), dir.join("recent.jsonl"), dir.join("seen.jsonl"));
        let table = Arc::new(crate::seen::Table::open(seen.clone()));
        let mut store = Store::open(recent.clone()).with_seen(table.clone());
        assert_eq!(store.sync_with(dirs, &dir, &read).unwrap(), 1);
        assert_eq!(reads.get(), 1);
        assert_eq!(store.rows().len(), 1);
        assert_eq!((store.rows()[0].id.as_str(), store.rows()[0].mode.as_str()), (id, "clan"));
        let reopened = Store::open(recent.clone());
        assert_eq!(reopened.rows().len(), 1);
        assert_eq!(reopened.rows()[0].mode, "clan");
        assert!(table.has(id) && table.not_random(id));
        let seen_battles = crate::seen::read(&seen);
        assert_eq!(seen_battles.len(), 1);
        assert!(seen_battles[0].players.is_empty());

        // Second sync does not re-read and keeps the clan row
        assert_eq!(store.sync_with(dirs, &dir, &read).unwrap(), 0);
        assert_eq!(reads.get(), 1);
        assert_eq!(store.rows().len(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn upgrade_rereads_previously_dropped_clan_replay_already_in_seen() {
        use serde_json::json;
        let dir = temp("clan-upgrade");
        let (pvp_id, clan_id) = ("20261217_190000", "20261217_200000");
        let (recent, seen) = (dir.join("recent.jsonl"), dir.join("seen.jsonl"));
        // Simulate state written by an older version: seen has clan with empty players, recent has only pvp
        let pvp_row = crate::recent::digest::row(&arena("15,11,0,1"), &packet(1, 0, vec![player(1, 0, 0, true, 700.0)]), pvp_id).unwrap();
        std::fs::write(&recent, format!("{}\n", serde_json::to_string(&pvp_row).unwrap())).unwrap();
        std::fs::write(&seen, format!("{{\"id\":\"{clan_id}\",\"win\":true,\"p\":[]}}\n")).unwrap();
        std::fs::write(dir.join(format!("{clan_id}_x.wowsreplay")), "done").unwrap();

        let reads = Cell::new(0);
        let read = |_: &Path| -> Result<(Value, Option<Value>)> {
            reads.set(reads.get() + 1);
            let mut a = arena("15,11,0,1");
            (a["matchGroup"], a["playersPerTeam"]) = (json!("clan"), json!(7));
            Ok((a, Some(packet(1, 0, vec![player(1, 0, 0, true, 700.0)]))))
        };
        let dirs = std::slice::from_ref(&dir);
        let mut store = Store::open(recent.clone()).with_seen(Arc::new(crate::seen::Table::open(seen.clone())));
        assert_eq!(store.sync_with(dirs, &dir, &read).unwrap(), 1);
        assert_eq!(reads.get(), 1);
        let got: Vec<(&str, &str)> = store.rows().iter().map(|r| (r.id.as_str(), r.mode.as_str())).collect();
        assert_eq!(got, [(pvp_id, "pvp"), (clan_id, "clan")]);

        // Restart: fresh store must not re-read the clan replay and keeps both rows
        let mut store2 = Store::open(recent).with_seen(Arc::new(crate::seen::Table::open(seen.clone())));
        assert_eq!(store2.sync_with(dirs, &dir, &read).unwrap(), 0);
        assert_eq!(reads.get(), 1);
        let got2: Vec<(&str, &str)> = store2.rows().iter().map(|r| (r.id.as_str(), r.mode.as_str())).collect();
        assert_eq!(got2, [(pvp_id, "pvp"), (clan_id, "clan")]);
        assert!(crate::seen::read(&seen)[0].players.is_empty());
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

    fn lesta_replay(mode_code: i64, player_name: &str) -> Vec<u8> {
        const EMPTY_STREAM: [u8; 8] = [0x77, 0x73, 0x6a, 0xe7, 0x42, 0xfc, 0xe1, 0x50];
        let arena = format!(
            r#"{{"clientVersionFromXml":"26,12,0,8873943","playerName":"{player_name}","vehicles":[{{"id":1,"name":"{player_name}","relation":0,"shipId":1}}],"matchGroup":"pvp","playersPerTeam":12}}"#
        );
        let results = format!(r#"{{"arenaUniqueID":1,"accountDBID":7,"commonList":[1,4622,1797344620,0,9,{mode_code}]}}"#);
        let mut out = vec![0x12, 0x32, 0x34, 0x11];
        out.extend_from_slice(&3u32.to_le_bytes());
        for b in [arena.as_bytes(), results.as_bytes(), b"7.123"] {
            out.extend_from_slice(&(b.len() as u32).to_le_bytes());
            out.extend_from_slice(b);
        }
        out.extend_from_slice(&8u32.to_le_bytes());
        out.extend_from_slice(&8u32.to_le_bytes());
        out.extend_from_slice(&EMPTY_STREAM);
        out
    }

    #[test]
    fn audit_b18_12_store_sync_calls_add_sighted_only_for_random_battles() {
        let dir = temp("b18-12");
        let (training, ranked, random) = (dir.join("training.korablireplay"), dir.join("ranked.korablireplay"), dir.join("random.korablireplay"));
        std::fs::write(&training, lesta_replay(1, "a")).unwrap();
        std::fs::write(&ranked, lesta_replay(4, "a")).unwrap();
        std::fs::write(&random, lesta_replay(0, "a")).unwrap();

        let calls = Cell::new(0);
        let spy = |_: &Path, _: &Value, _: &[u8], _: &mut Value| calls.set(calls.get() + 1);
        read_replay(&training, Some(&dir), spy).unwrap();
        assert_eq!(calls.get(), 0);
        read_replay(&ranked, Some(&dir), spy).unwrap();
        assert_eq!(calls.get(), 0);
        read_replay(&random, Some(&dir), spy).unwrap();
        assert_eq!(calls.get(), 1);
        read_replay(&random, None, spy).unwrap();
        assert_eq!(calls.get(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn audit_b18_23_sync_decodes_no_battle_already_seen() {
        let dir = temp("b18-23");
        std::fs::write(dir.join("seen.jsonl"), "{\"id\":\"20261218_100000\",\"win\":true,\"p\":[[7,1,1,1000,50000,1,600]]}\n").unwrap();
        let table = Arc::new(crate::seen::Table::open(dir.join("seen.jsonl")));
        assert!(table.has("20261218_100000"));
        assert!(!table.has("20261218_110000"));

        std::fs::write(dir.join("20261218_100000_seen.korablireplay"), lesta_replay(0, "already_seen")).unwrap();
        std::fs::write(dir.join("20261218_110000_new.korablireplay"), lesta_replay(0, "new_random")).unwrap();
        std::fs::write(dir.join("20261218_120000_ranked.korablireplay"), lesta_replay(4, "new_ranked")).unwrap();

        let called = std::cell::RefCell::new(Vec::<String>::new());
        let spy = |_: &Path, arena: &Value, _: &[u8], _: &mut Value| {
            called.borrow_mut().push(arena["playerName"].as_str().unwrap_or_default().to_string());
        };

        let mut store = Store::open(dir.join("recent.jsonl")).with_seen(table).with_defs(dir.clone());
        let progress = store.progress();
        store.sync_sighted(std::slice::from_ref(&dir), &dir, spy).unwrap();
        assert_eq!(progress.done.load(Ordering::Relaxed), 3);
        assert_eq!(called.borrow().as_slice(), ["new_random"]);

        called.borrow_mut().clear();
        let mut without_seen = Store::open(dir.join("recent-no-seen.jsonl")).with_defs(dir.clone());
        without_seen.sync_sighted(std::slice::from_ref(&dir), &dir, spy).unwrap();
        assert!(called.borrow().is_empty());

        std::fs::remove_dir_all(dir).unwrap();
    }

    /// main's a2dd96b test on this branch's rule (a Lesta row needs the user's full row, b18-5): given it, the battle has
    /// its row and seats and is not read again after a restart.
    #[test]
    fn lesta_random_replay_without_damage_is_not_reread_on_restart_and_keeps_its_row() {
        use serde_json::json;
        let dir = temp("lesta-seen");
        std::fs::write(dir.join("20261218_050000_x.korablireplay"), "done").unwrap();
        let reads = Cell::new(0);
        let read = |_: &Path| -> Result<(Value, Option<Value>)> {
            reads.set(reads.get() + 1);
            let mut a = arena("26,12,0,8873943");
            a["playersPerTeam"] = json!(12);
            let row = |account: i64, team: i64| {
                let mut r = vec![json!(0); 124];
                (r[0], r[1], r[6], r[7], r[20], r[29], r[31]) = (json!(account), json!(format!("p{account}")), json!(team), json!(3529455312u64), json!(600.0), json!(true), json!(1000));
                r
            };
            let mut results = packet(1, 0, vec![row(1, 0), row(2, 0), row(3, 1), row(4, 1)]);
            results["fullDataList"] = Value::from(vec![json!(0); 602]);
            Ok((a, Some(results)))
        };
        let (dirs, recent, seen) = (std::slice::from_ref(&dir), dir.join("recent.jsonl"), dir.join("seen.jsonl"));
        let mut store = Store::open(recent.clone()).with_seen(Arc::new(crate::seen::Table::open(seen.clone())));
        assert_eq!(store.sync_with(dirs, &dir, &read).unwrap(), 1);
        assert_eq!(reads.get(), 1);
        assert_eq!(store.rows().len(), 1);

        let mut store2 = Store::open(recent).with_seen(Arc::new(crate::seen::Table::open(seen.clone())));
        assert_eq!(store2.sync_with(dirs, &dir, &read).unwrap(), 0);
        assert_eq!(reads.get(), 1);
        assert_eq!(store2.rows().len(), 1);

        let table = crate::seen::Table::open(seen.clone());
        assert!(table.has("20261218_050000") && !table.not_random("20261218_050000"));
        let battles = crate::seen::read(&seen);
        assert_eq!(battles.len(), 1);
        // the user's damage from his full row; the others' unknown (nothing sighted)
        assert_eq!(battles[0].players.iter().map(|p| (p.account, p.damage)).collect::<Vec<_>>(), [(1, Some(0)), (2, None), (3, None), (4, None)]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn transient_read_errors_are_retried_on_next_sync() {
        let dir = temp("transient");
        std::fs::write(dir.join("20261218_120000_x.wowsreplay"), "done").unwrap();
        let mut store = Store::open(dir.join("recent.jsonl"));
        let dirs = std::slice::from_ref(&dir);
        let fail = |_: &Path| -> Result<(Value, Option<Value>)> { Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "locked").into()) };
        assert_eq!(store.sync_with(dirs, &dir, &fail).unwrap(), 0);
        let ok = |_: &Path| -> Result<(Value, Option<Value>)> { Ok((arena("15,11,0,1"), Some(packet(1, 0, vec![player(1, 0, 0, true, 700.0)])))) };
        assert_eq!(store.sync_with(dirs, &dir, &ok).unwrap(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn read_merge_and_sync_drop_unvalidated_battle_ids() {
        let dir = temp("bad-ids");
        let logs = dir.join("live-log");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(
            dir.join("x.jsonl"),
            "{\"battle\":{\"win\":{\"margin\":0.99}}}\n{\"live\":{\"sec\":50,\"p\":0.99,\"own\":{\"with\":0.99}}}\n",
        )
        .unwrap();

        let fixture: Value = serde_json::from_str(include_str!("../../tests/fixtures/recent_rows.json")).unwrap();
        let mk = |id: &str| -> Row {
            let mut r: Row = serde_json::from_value(fixture["rows"][0].clone()).unwrap();
            r.id = id.into();
            r
        };
        let bad_ids = [r"..\x", "../x", r"\\host\share\x", r"C:\x", "CON"];
        let mut lines = String::new();
        for id in bad_ids.iter().copied().chain(std::iter::once("20261216_100000")) {
            lines.push_str(&serde_json::to_string(&mk(id)).unwrap());
            lines.push('\n');
        }
        let recent_path = dir.join("recent.jsonl");
        std::fs::write(&recent_path, &lines).unwrap();

        let mut store = Store::open(recent_path);
        assert_eq!(store.rows().iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["20261216_100000"]);

        let merged = store.merge(bad_ids.iter().copied().map(mk).collect()).unwrap();
        assert!(merged.is_empty());
        assert_eq!(store.rows().iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["20261216_100000"]);

        let mut crafted = mk(r"..\x");
        crafted.log = crate::recent::Log { with: Some(0.5), ..Default::default() };
        store.rows.push(crafted);
        store.sync_with(&[], &logs, &|_| bail!("unused")).unwrap();
        let escaped = store.rows().iter().find(|r| r.id == r"..\x").unwrap();
        assert_eq!((escaped.log.pre, escaped.log.margin), (None, None));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn save_does_not_use_fixed_tmp_name() {
        let dir = temp("fixed-tmp");
        std::fs::create_dir(dir.join("recent.jsonl.tmp")).unwrap();
        let fixture: Value = serde_json::from_str(include_str!("../../tests/fixtures/recent_rows.json")).unwrap();
        let mut r: Row = serde_json::from_value(fixture["rows"][0].clone()).unwrap();
        r.id = "20261216_100000".into();
        let path = dir.join("recent.jsonl");
        let mut store = Store::open(path.clone());
        assert_eq!(store.merge(vec![r]).unwrap(), ["20261216_100000"]);
        assert_eq!(Store::open(path).rows().len(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn replays_skips_circular_junction() {
        let dir = temp("replays-junc");
        let replays_dir = dir.join("replays");
        std::fs::create_dir_all(&replays_dir).unwrap();
        let rep = replays_dir.join("20261216_100000_x.wowsreplay");
        std::fs::write(&rep, b"done").unwrap();
        crate::own::junction(&replays_dir.join("loop"), &replays_dir).unwrap();

        let mut out = Vec::new();
        replays(&replays_dir, &mut out);
        assert_eq!(out, vec![rep]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn seen_table_rejects_unvalidated_battle_ids() {
        let dir = temp("seen-bad-id");
        let path = dir.join(crate::seen::FILE);
        let table = crate::seen::Table::open(path.clone());
        let arena_val = arena("15,11,0,1");
        let pkt = packet(1, 0, vec![player(1, 0, 0, true, 700.0)]);
        for bad in [r"..\x", "../x", r"\\host\share\x", r"C:\x", "CON"] {
            assert!(!table.record(&arena_val, &pkt, bad), "record {bad}");
            assert!(!table.redo(&arena_val, &pkt, bad), "redo {bad}");
            assert!(!table.mark_not_random(bad), "mark_not_random {bad}");
            assert!(!table.has(bad), "has {bad}");
        }
        assert!(crate::own::absent(&path));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn start_unread_skips_dangling_junction() {
        let dir1 = temp("unread-junc1");
        let (data1, target1) = (dir1.join("data"), dir1.join("target"));
        std::fs::create_dir_all(&data1).unwrap();
        std::fs::create_dir_all(&target1).unwrap();
        crate::own::junction(&data1.join(UNREAD_BEFORE), &target1).unwrap();
        std::fs::remove_dir(&target1).unwrap();
        start_unread(&data1, "20261219_000000").unwrap();
        assert!(!target1.exists());
        assert!(!crate::own::absent(&data1.join(UNREAD_BEFORE)));
        let _ = std::fs::remove_dir_all(&dir1);

        let dir2 = temp("unread-junc2");
        let (data2, target2) = (dir2.join("data"), dir2.join("target"));
        std::fs::create_dir_all(&data2).unwrap();
        std::fs::create_dir_all(&target2).unwrap();
        crate::own::junction(&data2.join("recent.jsonl"), &target2).unwrap();
        std::fs::remove_dir(&target2).unwrap();
        start_unread(&data2, "20261219_000000").unwrap();
        assert!(crate::own::absent(&data2.join(UNREAD_BEFORE)));
        let _ = std::fs::remove_dir_all(&dir2);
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
