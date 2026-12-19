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

/// Whether a `hard_link` error means the filesystem does not support hard links.
/// On Windows FAT32/exFAT/network shares `CreateHardLinkW` yields `ERROR_INVALID_FUNCTION` (1)
/// or `ERROR_NOT_SUPPORTED` (50), both mapped to `ErrorKind::Uncategorized` by Rust std.
fn hard_link_unsupported(e: &std::io::Error) -> bool {
    if e.kind() == ErrorKind::Unsupported {
        return true;
    }
    #[cfg(windows)]
    if matches!(e.raw_os_error(), Some(1 | 50)) {
        return true;
    }
    false
}

impl Backup {
    pub(crate) fn new(data: PathBuf, recent: Arc<Recent>, results: Arc<Mutex<()>>, learner: Option<Learner>) -> Self {
        Self { data, recent, results, learner, busy: Mutex::new(()) }
    }

    /// POST /backup/import or /backup/export with the zip's path as the body: the JSON to answer with, `{error}` when
    /// it did not work. `at` is the local time, [year, month, day, hour, minute, second], for a new zip's entries.
    pub(crate) fn run(&self, import: bool, zip: &Path, at: [u16; 6]) -> String {
        let _busy = match self.busy.try_lock() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return json!({ "error": "上一次还没做完" }).to_string(),
        };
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
        if !safe_export_zip(zip) {
            bail!("备份要存成 .zip");
        }
        let (Some(parent), Some(fname)) = (zip.parent(), zip.file_name().and_then(|n| n.to_str())) else {
            bail!("备份要存成 .zip");
        };
        if !radar_core::own::absent(zip) && !radar_core::own::file(zip) {
            bail!("这个位置写不了");
        }
        let mut names: Vec<String> = [RECENT, RESULTS, SEEN, UI, LAYOUT, NOTES].map(String::from).into();
        names.extend(
            std::fs::read_dir(&self.data)
                .into_iter()
                .flatten()
                .flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
                .filter_map(|e| e.file_name().into_string().ok())
                .filter(|n| account(n).is_some()),
        );
        let mut logs = Vec::new();
        walk(&self.data.join(LOGS), LOGS, &mut logs);
        logs.retain(|n| is_log(n));
        // Prefer `.pack` over `.jsonl` if both exist transiently during `Settler::pack`.
        logs.sort();
        let mut seen_stems = HashSet::new();
        let mut deduped = Vec::with_capacity(logs.len());
        for log in logs.into_iter().rev() {
            if seen_stems.insert(stem(&log).to_string()) {
                deduped.push(log);
            }
        }
        deduped.reverse();
        let logs = deduped;
        let mut battles: BTreeSet<String> = logs.iter().filter_map(|n| battle(n)).collect();
        let (part, part_file) = unique_tmp(parent, fname).context("这个位置写不了")?;
        let written = (|| {
            let mut out = Writer::new(std::io::BufWriter::new(part_file), at);
            let mut files = 0;
            for name in names.iter().chain(&logs) {
                let (entry, bytes) = match read_for_export(&self.data, name) {
                    Err(e) if e.kind() == ErrorKind::NotFound && !is_log(name) => continue,
                    read => read.with_context(|| format!("{name} 读不了"))?,
                };
                if entry == RECENT {
                    battles.extend(ids(&bytes));
                }
                out.add(&entry, &bytes)?;
                files += 1;
            }
            out.finish()?.into_inner().map_err(|e| e.into_error()).and_then(|f| f.sync_all()).context("备份没写完")?;
            anyhow::Ok(files)
        })();
        let files = written.and_then(|files| std::fs::rename(&part, zip).context("这个位置写不了").map(|()| files)).inspect_err(|_| drop(radar_core::own::remove_file(&part)))?;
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
        let mut have: HashSet<String> = have.iter().filter(|n| is_log(n)).map(|n| stem(n).to_ascii_lowercase()).collect();
        let mut logs = 0;
        // one battle, one log: under another extension (the format changed) it is still here
        for name in names.iter().filter(|n| is_log(n) && have.insert(stem(n).to_ascii_lowercase())) {
            match self.write_new(name, &read(name)?) {
                Ok(()) => {
                    battles.extend(battle(name));
                    logs += 1;
                }
                Err(e) if e.downcast_ref::<std::io::Error>().is_some_and(|io| io.kind() == ErrorKind::AlreadyExists) => {}
                Err(e) => return Err(e),
            }
        }

        let results = if names.iter().any(|n| n == RESULTS) { self.merge_results(&read(RESULTS)?)? } else { 0 };

        let mut rows = 0;
        if names.iter().any(|n| n == RECENT) {
            let theirs: Vec<radar_core::recent::Row> = read(RECENT)?
                .split(|b| *b == b'\n')
                .filter_map(|l| serde_json::from_slice::<radar_core::recent::Row>(l).ok())
                .filter(|r| radar_core::history::is_id(&r.id))
                .collect();
            let added = self.recent.merge(theirs).context("近期战绩没存上")?;
            rows = added.len();
            battles.extend(added);
        }

        let seen = if names.iter().any(|n| n == SEEN) { self.merge_seen(&read(SEEN)?)? } else { 0 };
        let (notes, notes_changed) = if names.iter().any(|n| n == NOTES) { self.merge_notes(&read(NOTES)?)? } else { (0, false) };

        let adapters: Vec<&String> = names.iter().filter(|n| account(n).is_some()).collect();
        let mut swap = || adapters.iter().map(|name| self.merge_personal(name, &read(name)?)).sum::<Result<usize>>();
        let personal = match &self.learner {
            Some(learner) if !adapters.is_empty() => learner.swapping(swap),
            _ => swap(),
        }?;

        // 设置 is this machine's (the game folder, the window): only a machine without any takes the backup's
        let mut ui = false;
        for file in [UI, LAYOUT] {
            if names.iter().any(|n| n == file) {
                let path = self.data.join(file);
                if radar_core::own::absent(&path) {
                    match self.write_new(file, &read(file)?) {
                        Ok(()) => ui = true,
                        Err(e) if e.downcast_ref::<std::io::Error>().is_some_and(|io| io.kind() == ErrorKind::AlreadyExists) => {}
                        Err(e) => return Err(e),
                    }
                } else if !radar_core::own::file(&path) {
                    bail!("{} 不是普通文件", path.display());
                }
            }
        }
        let other = results + seen + notes + personal > 0 || notes_changed || ui;
        Ok(json!({ "battles": battles.len(), "logs": logs, "rows": rows, "results": results, "seen": seen, "notes": notes, "personal": personal, "ui": ui, "other": other }))
    }

    /// The backup's 玩家备注 merged into the ones here (`Notes::merge`). Returns how many people changed and whether
    /// anything in `notes.json` (including custom tags alone) changed. Notes here that cannot be read are not written
    /// over. The window reads the file again once told of the import.
    fn merge_notes(&self, theirs: &[u8]) -> Result<(usize, bool)> {
        let Ok(theirs) = Notes::parse(theirs) else { return Ok((0, false)) };
        let _lock = Notes::lock(&self.data).context("本机的玩家备注读不了")?;
        let mut mine = Notes::read(&self.data).context("本机的玩家备注读不了")?;
        let before = mine.clone();
        let changed = mine.merge(theirs);
        let wrote = mine != before;
        if wrote {
            mine.write(&self.data).context("玩家备注没存上")?;
        }
        Ok((changed, wrote))
    }

    /// A file that is not here yet, written whole elsewhere in the data folder and linked atomically: nothing reads
    /// half of it and an existing file is never overwritten.
    fn write_new(&self, name: &str, bytes: &[u8]) -> Result<()> {
        self.write_new_with(name, bytes, |a, b| std::fs::hard_link(a, b))
    }

    fn write_new_with(&self, name: &str, bytes: &[u8], link: impl FnOnce(&Path, &Path) -> std::io::Result<()>) -> Result<()> {
        let to = self.data.join(name);
        let parent = to.parent().unwrap_or(&self.data);
        let not_own = || std::io::Error::new(ErrorKind::InvalidInput, format!("{} 不是本程序自己的目录", parent.display()));
        let res = (|| -> std::io::Result<()> {
            if !radar_core::own::under(&self.data, parent) {
                return Err(not_own());
            }
            std::fs::create_dir_all(parent)?;
            if !radar_core::own::under(&self.data, parent) {
                return Err(not_own());
            }
            let (tmp, mut tmp_file) = unique_tmp(&self.data, "backup-import")?;
            let step = (|| -> std::io::Result<()> {
                tmp_file.write_all(bytes)?;
                tmp_file.sync_all()?;
                drop(tmp_file);
                match link(&tmp, &to) {
                    Ok(()) => Ok(()),
                    Err(e) if hard_link_unsupported(&e) => {
                        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(&to)?;
                        if let Err(we) = f.write_all(bytes) {
                            drop(f);
                            let _ = radar_core::own::remove_file(&to);
                            return Err(we);
                        }
                        Ok(())
                    }
                    Err(e) => Err(e),
                }
            })();
            let _ = radar_core::own::remove_file(&tmp);
            step
        })();
        res.with_context(|| format!("{name} 写不进数据目录"))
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
            if radar_core::history::is_id(&id) {
                mine.entry(id).or_insert(result);
            }
        }
        let added = mine.len() - before;
        if added > 0 {
            radar_core::cache::replace(&path, Value::Object(mine).to_string()).context("对局结果没存上")?;
        }
        Ok(added)
    }

    /// The lines of battles that have none here, added at the end of the table as its owner adds them. Returns how many.
    fn merge_seen(&self, theirs: &[u8]) -> Result<usize> {
        match self.recent.seen_table() {
            Some(table) => table.merge_bytes(theirs).context("观察表没存上"),
            None => radar_core::seen::merge_file(&self.data.join(SEEN), theirs).context("观察表没存上"),
        }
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
    personal::account_of(name)
}

fn read_own(p: &Path) -> std::io::Result<Vec<u8>> {
    if radar_core::own::absent(p) {
        return Err(std::io::Error::new(ErrorKind::NotFound, "文件不存在"));
    }
    if !radar_core::own::file(p) {
        return Err(std::io::Error::new(ErrorKind::InvalidInput, format!("{} 不是普通文件", p.display())));
    }
    std::fs::read(p)
}

/// Reads `name` from `data`, falling back to `.pack` when a `.jsonl` log was packed during `export`.
fn read_for_export(data: &Path, name: &str) -> std::io::Result<(String, Vec<u8>)> {
    let path = data.join(name);
    if is_log(name) {
        let parent = path.parent().unwrap_or(data);
        if !radar_core::own::under(data, parent) {
            return Err(std::io::Error::new(ErrorKind::InvalidInput, format!("{} 不是本程序自己的目录", parent.display())));
        }
    }
    match read_own(&path) {
        Ok(bytes) => Ok((name.to_string(), bytes)),
        Err(e) if e.kind() == ErrorKind::NotFound => {
            if let Some(base) = name.strip_suffix(".jsonl") {
                let packed = format!("{base}.pack");
                if let Ok(bytes) = read_own(&data.join(&packed)) {
                    return Ok((packed, bytes));
                }
            }
            Err(e)
        }
        Err(e) => Err(e),
    }
}

/// Whether a zip entry is a battle log directly under `live-log`: `live-log/<yyyymmdd_hhmmss>.(jsonl|pack)`.
fn is_log(name: &str) -> bool {
    let Some(file) = name.strip_prefix(LOGS).and_then(|n| n.strip_prefix('/')) else {
        return false;
    };
    file.strip_suffix(".jsonl")
        .or_else(|| file.strip_suffix(".pack"))
        .is_some_and(radar_core::history::is_id)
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

/// Every regular file in `dir` and below as `prefix/…/name`, the way a zip names it; links and junctions are skipped.
fn walk(dir: &Path, prefix: &str, out: &mut Vec<String>) {
    if !radar_core::own::dir(dir) {
        return;
    }
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_symlink() {
            continue;
        }
        let Ok(name) = entry.file_name().into_string() else { continue };
        let path = format!("{prefix}/{name}");
        if ft.is_dir() {
            walk(&entry.path(), &path, out);
        } else if ft.is_file() {
            out.push(path);
        }
    }
}

fn unique_tmp(dir: &Path, prefix: &str) -> std::io::Result<(PathBuf, std::fs::File)> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let pid = std::process::id();
    for _ in 0..64 {
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = dir.join(format!("{prefix}.{pid}.{n}.tmp"));
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(f) => return Ok((path, f)),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(ErrorKind::AlreadyExists, "临时文件名冲突"))
}

fn is_windows_reserved(name: &str) -> bool {
    let base = name.split('.').next().unwrap_or("").trim_end_matches(' ');
    matches!(
        base.to_ascii_uppercase().as_str(),
        "CON" | "PRN" | "AUX" | "NUL"
            | "COM1" | "COM2" | "COM3" | "COM4" | "COM5" | "COM6" | "COM7" | "COM8" | "COM9"
            | "LPT1" | "LPT2" | "LPT3" | "LPT4" | "LPT5" | "LPT6" | "LPT7" | "LPT8" | "LPT9"
    )
}

fn safe_segment(s: &str) -> bool {
    !s.is_empty() && !s.contains(':') && !s.ends_with(['.', ' ']) && !s.bytes().any(|b| b < 0x20) && !is_windows_reserved(s)
}

fn safe_export_zip(zip: &Path) -> bool {
    let Some(raw) = zip.to_str() else { return false };
    // `Path` drops a trailing slash, the rename at the end would not
    if raw.ends_with(['\\', '/']) || !zip.is_absolute() || !zip.extension().is_some_and(|x| x.eq_ignore_ascii_case("zip")) {
        return false;
    }
    if raw.starts_with(r"\\?\") || raw.starts_with(r"\\.\") || raw.starts_with("//?/") || raw.starts_with("//./") {
        return false;
    }
    let mut has_disk = false;
    for c in zip.components() {
        match c {
            std::path::Component::Prefix(p) => match p.kind() {
                std::path::Prefix::Disk(_) => has_disk = true,
                std::path::Prefix::UNC(server, share) => {
                    let (Some(srv), Some(shr)) = (server.to_str(), share.to_str()) else { return false };
                    // mixed-slash device paths like `\\?/...` parse as Prefix::UNC("?", ...)
                    if matches!(srv, "?" | ".") || !safe_segment(srv) || !safe_segment(shr) {
                        return false;
                    }
                }
                _ => return false,
            },
            std::path::Component::RootDir => {}
            std::path::Component::Normal(seg) => {
                let Some(s) = seg.to_str() else { return false };
                if !safe_segment(s) {
                    return false;
                }
            }
            std::path::Component::CurDir | std::path::Component::ParentDir => return false,
        }
    }
    let rest = if has_disk { &raw[2..] } else { raw };
    if rest.contains(':') || rest.split(['\\', '/']).any(|s| s == "." || s == "..") {
        return false;
    }
    let Some(fname) = zip.file_name().and_then(|n| n.to_str()) else { return false };
    safe_segment(fname)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn suffixed(path: &Path, suffix: &str) -> PathBuf {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        name.into()
    }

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
            (SEEN, "{\"id\":\"20261201_000000\",\"p\":[[1,1,1,500,10000,1,600]]}"), // cut off: no newline at its end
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
        assert_eq!(read(SEEN), "{\"id\":\"20261201_000000\",\"p\":[[1,1,1,500,10000,1,600]]}\n{\"id\":\"20261202_000000\",\"p\":[]}\n");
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
            ("live-log/20261202_000000.pack", ""),
        ]);
        let zip = from.join("a.zip");
        run(&theirs, false, &zip);
        let (data, backup) = folder("empty", &[]);
        assert_eq!(run(&backup, true, &zip), json!({ "battles": 2, "logs": 2, "rows": 2, "results": 1, "seen": 1, "notes": 1, "personal": 1, "ui": true, "other": true }));
        std::fs::remove_file(&zip).unwrap();
        // the lock the notes were merged under (Notes::lock) stays, empty
        let mut got = files(&data);
        got.retain(|f| f.0 != "/notes.lock");
        assert_eq!(got, files(&from));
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

    #[test]
    fn export_skips_tmp_files_and_reads_packed_fallback() {
        let (data, backup) = folder("export_pack", &[
            ("live-log/20261212_025530.jsonl", "{\"battle\":{}}\n"),
            ("live-log/20261213_010203.pack.tmp", "half"),
        ]);
        let zip = data.join("out.zip");
        let said = run(&backup, false, &zip);
        assert!(said["error"].is_null(), "{said}");
        let names = Archive::open(std::fs::File::open(&zip).unwrap()).unwrap().names();
        assert_eq!(names, ["live-log/20261212_025530.jsonl"]);

        // Simulate `Settler::pack` converting `.jsonl` to `.pack` after listing
        std::fs::remove_file(data.join("live-log/20261212_025530.jsonl")).unwrap();
        std::fs::write(data.join("live-log/20261212_025530.pack"), b"PACKED").unwrap();
        let (entry, bytes) = read_for_export(&data, "live-log/20261212_025530.jsonl").unwrap();
        assert_eq!(entry, "live-log/20261212_025530.pack");
        assert_eq!(bytes, b"PACKED");
        std::fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn write_new_falls_back_on_windows_unsupported_hard_link_errors() {
        let (data, backup) = folder("write_new_fallback", &[]);
        // ERROR_INVALID_FUNCTION (1, FAT32/exFAT) and ERROR_NOT_SUPPORTED (50, SMB/network)
        backup
            .write_new_with("live-log/20261215_000001.jsonl", b"first\n", |_, _| Err(std::io::Error::from_raw_os_error(1)))
            .expect("os error 1 should fall back to create_new");
        assert_eq!(std::fs::read_to_string(data.join("live-log/20261215_000001.jsonl")).unwrap(), "first\n");
        assert!(!data.join("backup-import.tmp").exists());

        backup
            .write_new_with("live-log/20261215_000002.jsonl", b"second\n", |_, _| Err(std::io::Error::from_raw_os_error(50)))
            .expect("os error 50 should fall back to create_new");
        assert_eq!(std::fs::read_to_string(data.join("live-log/20261215_000002.jsonl")).unwrap(), "second\n");
        assert!(!data.join("backup-import.tmp").exists());

        // Existing file must never be overwritten even on fallback
        let err = backup
            .write_new_with("live-log/20261215_000001.jsonl", b"overwrite\n", |_, _| Err(std::io::Error::from_raw_os_error(1)))
            .unwrap_err();
        assert_eq!(err.downcast_ref::<std::io::Error>().map(|io| io.kind()), Some(ErrorKind::AlreadyExists));
        assert_eq!(std::fs::read_to_string(data.join("live-log/20261215_000001.jsonl")).unwrap(), "first\n");
        assert!(!data.join("backup-import.tmp").exists());
        std::fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn importing_custom_note_tags_only_reports_other_true() {
        let (data, backup) = folder("custom_tags_only", &[]);
        let zip = data.join("tags.zip");
        let mut out = Writer::new(Vec::new(), AT);
        out.add(NOTES, br#"{"custom":["audit-custom-tag"],"people":{}}"#).unwrap();
        std::fs::write(&zip, out.finish().unwrap()).unwrap();

        let said = run(&backup, true, &zip);
        assert!(said["error"].is_null(), "{said}");
        // Notes::merge counts a new custom tag as one change (audit c03-10)
        assert_eq!(said["notes"], 1);
        assert_eq!(said["other"], true, "custom-tag-only import should set other=true: {said}");
        assert!(Notes::read(&data).unwrap().custom.iter().any(|t| t == "audit-custom-tag"));

        // Re-importing the same zip changes nothing and reports other=false
        let said2 = run(&backup, true, &zip);
        assert_eq!(said2["other"], false, "repeat import should set other=false: {said2}");
        std::fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn importing_lesta_uncounted_random_keeps_its_recent_row_across_sync() {
        let id = "20261218_050000";
        let (src, _) = folder("uncounted_src", &[
            (RECENT, &rows(&[id], 12345.0)),
            (SEEN, &format!("{{\"id\":\"{id}\",\"win\":true,\"p\":[],\"uncounted\":true}}\n")),
        ]);
        let zip = src.join("uncounted.zip");
        let mut out = Writer::new(Vec::new(), AT);
        out.add(RECENT, rows(&[id], 12345.0).as_bytes()).unwrap();
        out.add(SEEN, format!("{{\"id\":\"{id}\",\"win\":true,\"p\":[],\"uncounted\":true}}\n").as_bytes()).unwrap();
        std::fs::write(&zip, out.finish().unwrap()).unwrap();

        let data = std::env::temp_dir().join(format!("potato-radar-backup-uncounted-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        let table = Arc::new(radar_core::seen::Table::open(data.join(SEEN)));
        let store = radar_core::recent::store::Store::open(data.join(RECENT)).with_seen(table.clone());
        let backup = Backup::new(data.clone(), Arc::new(Recent::open(store)), Arc::default(), None);

        let said = run(&backup, true, &zip);
        assert!(said["error"].is_null(), "{said}");
        assert_eq!(said["rows"], 1);
        assert_eq!(said["seen"], 1);
        assert!(!table.not_random(id), "uncounted Lesta random battle must stay random in memory after import");

        // Syncing right after import (without restart) must NOT delete the Lesta random battle row.
        backup.recent.sync_now(&[], &data.join(LOGS));
        let kept = backup.recent.rows();
        assert_eq!(kept.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), vec![id]);

        std::fs::remove_dir_all(&src).unwrap();
        std::fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn is_log_and_import_reject_valid_battle_names_under_bad_folders() {
        let (data, backup) = folder("bad_dirs", &[(RECENT, &rows(&["20261201_000000"], 2.0))]);
        let before = files(&data);
        let deep = format!("live-log/{}20261216_110000.jsonl", "a/".repeat(200));
        let long_seg = format!("live-log/{}/20261216_110000.jsonl", "a".repeat(300));
        let bad = [
            "live-log/../20261216_110000.jsonl",
            "live-log/./20261216_110000.jsonl",
            "live-log//20261216_110000.jsonl",
            "live-log/C:/20261216_110000.jsonl",
            r"live-log/a\b/20261216_110000.jsonl",
            "live-log/DIR~1/20261216_110000.jsonl",
            "live-log/sub./20261216_110000.jsonl",
            "live-log/sub /20261216_110000.jsonl",
            "live-log/CON/20261216_110000.jsonl",
            "live-log/nul.txt/20261216_110000.jsonl",
            "live-log/a\x01b/20261216_110000.jsonl",
            "live-log/sub/20261216_110000.jsonl",
            &deep,
            &long_seg,
        ];
        let mut out = Writer::new(Vec::new(), AT);
        for name in bad {
            assert!(!is_log(name), "is_log should reject {name}");
            out.add(name, b"evil").unwrap();
        }
        let zip = data.join("bad.zip");
        std::fs::write(&zip, out.finish().unwrap()).unwrap();
        assert_eq!(run(&backup, true, &zip)["error"], "不是海猴通鉴的备份");
        std::fs::remove_file(&zip).unwrap();
        assert_eq!(files(&data), before);
        std::fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn import_skips_already_exists_log_and_continues_merging() {
        let (data, backup) = folder("already_exists", &[]);
        // A pre-existing directory occupying the target log path triggers AlreadyExists on write_new
        std::fs::create_dir_all(data.join(LOGS).join("20261216_110000.jsonl")).unwrap();
        let mut out = Writer::new(Vec::new(), AT);
        out.add("live-log/20261216_110000.jsonl", b"bad\n").unwrap();
        out.add("live-log/20261216_120000.jsonl", b"good\n").unwrap();
        out.add(RESULTS, br#"{"20261216_120000":{"result":"win","duration":900}}"#).unwrap();
        let zip = data.join("dup.zip");
        std::fs::write(&zip, out.finish().unwrap()).unwrap();

        let said = run(&backup, true, &zip);
        assert!(said["error"].is_null(), "{said}");
        assert_eq!(said["logs"], 1);
        assert_eq!(said["results"], 1);
        assert_eq!(std::fs::read_to_string(data.join(LOGS).join("20261216_120000.jsonl")).unwrap(), "good\n");
        std::fs::remove_dir_all(&data).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn export_and_import_refuse_junctions_in_live_log() {
        // Export: junction inside live-log pointing outside + circular junction must not leak or recurse infinitely
        let dir = std::env::temp_dir().join(format!("potato-radar-backup-junc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let outside = dir.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("20261216_120000.jsonl"), "secret\n").unwrap();

        let data = dir.join("data");
        let logs = data.join(LOGS);
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(logs.join("20261216_110000.jsonl"), "mine\n").unwrap();
        radar_core::own::junction(&logs.join("ext"), &outside).unwrap();
        radar_core::own::junction(&logs.join("loop"), &logs).unwrap();

        let backup = Backup::new(data.clone(), Arc::new(Recent::open(radar_core::recent::store::Store::open(data.join(RECENT)))), Arc::default(), None);
        let zip = dir.join("out.zip");
        let said = run(&backup, false, &zip);
        assert!(said["error"].is_null(), "{said}");
        let names = Archive::open(std::fs::File::open(&zip).unwrap()).unwrap().names();
        assert_eq!(names, ["live-log/20261216_110000.jsonl"]);

        // Export when live-log itself is a junction: outside's files are not exported
        let data2 = dir.join("data2");
        std::fs::create_dir_all(&data2).unwrap();
        radar_core::own::junction(&data2.join(LOGS), &outside).unwrap();
        let backup2 = Backup::new(data2.clone(), Arc::new(Recent::open(radar_core::recent::store::Store::open(data2.join(RECENT)))), Arc::default(), None);
        let zip2 = dir.join("out2.zip");
        let said2 = run(&backup2, false, &zip2);
        assert!(said2["error"].is_null(), "{said2}");
        let names2 = Archive::open(std::fs::File::open(&zip2).unwrap()).unwrap().names();
        assert!(names2.is_empty(), "junction at live-log must not export outside files: {names2:?}");

        // Import when live-log is a junction to outside: must fail and write nothing into outside
        let mut out = Writer::new(Vec::new(), AT);
        out.add("live-log/20261216_130000.jsonl", b"injected\n").unwrap();
        let evil = dir.join("evil.zip");
        std::fs::write(&evil, out.finish().unwrap()).unwrap();
        let imp = run(&backup2, true, &evil);
        assert!(imp["error"].is_string(), "import through junction must fail: {imp}");
        assert!(!outside.join("20261216_130000.jsonl").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn export_rejects_unsafe_zip_paths_and_leaves_preexisting_part_alone() {
        let (data, backup) = folder("export_safe", &[(UI, r#"{"width":900}"#)]);
        for bad in [
            r"C:\x\target.exe:hidden.zip",
            r"C:\x\..\out.zip",
            r"C:\x\.\out.zip",
            r"\\.\C:\out.zip",
            r"\\?\C:\out.zip",
            r"C:\x\out.zip.",
            r"C:\x\out.zip ",
            r"C:\x.\out.zip",
            r"C:\x \out.zip",
            r"C:\x\CON.zip",
            r"C:\x\nul.zip",
            "out.zip",
        ] {
            let said = run(&backup, false, Path::new(bad));
            assert_eq!(said["error"], "备份要存成 .zip", "expected rejection for {bad}: {said}");
        }

        // Pre-existing <zip>.part must not be truncated or deleted on success or error
        let zip = data.join("ok.zip");
        let part = suffixed(&zip, ".part");
        std::fs::write(&part, "keep-part").unwrap();
        let said = run(&backup, false, &zip);
        assert!(said["error"].is_null(), "{said}");
        assert_eq!(std::fs::read_to_string(&part).unwrap(), "keep-part");

        let blocked = data.join("blocked.zip");
        std::fs::create_dir(&blocked).unwrap();
        let blocked_part = suffixed(&blocked, ".part");
        std::fs::write(&blocked_part, "keep-part-on-err").unwrap();
        let err = run(&backup, false, &blocked);
        assert!(err["error"].is_string());
        assert_eq!(std::fs::read_to_string(&blocked_part).unwrap(), "keep-part-on-err");
        assert!(!std::fs::read_dir(&data).unwrap().flatten().any(|e| e.file_name().to_string_lossy().ends_with(".tmp")));
        std::fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn import_rejects_non_canonical_personal_account_names() {
        assert_eq!(account("personal-2900000001.json"), Some(2_900_000_001));
        for bad in [
            "personal-+123.json",
            "personal-0123.json",
            "personal-0.json",
            "personal-.json",
            "personal-123456789012345678901.json",
        ] {
            assert_eq!(account(bad), None, "{bad}");
        }

        let (data, backup) = folder("personal_strict", &[]);
        let mut out = Writer::new(Vec::new(), AT);
        let p = personal(4, 3);
        out.add("personal-+123.json", p.as_bytes()).unwrap();
        out.add("personal-0123.json", p.as_bytes()).unwrap();
        out.add("personal-2900000001.json", p.as_bytes()).unwrap();
        let zip = data.join("p.zip");
        std::fs::write(&zip, out.finish().unwrap()).unwrap();

        let said = run(&backup, true, &zip);
        assert!(said["error"].is_null(), "{said}");
        assert_eq!(said["personal"], 1);
        assert!(!data.join("personal-+123.json").exists());
        assert!(!data.join("personal-0123.json").exists());
        assert!(data.join("personal-2900000001.json").is_file());
        std::fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn safe_export_zip_blocks_mixed_unc_and_reserved_segments_and_allows_normal_unc() {
        let (data, backup) = folder("export_safe_unc", &[(UI, r#"{"width":900}"#)]);
        for bad in [
            r"\\?/GLOBALROOT/Device/HarddiskVolume1/out.zip",
            r"\\?/UNC/127.0.0.1/c$/out.zip",
            r"\\./GLOBALROOT/Device/HarddiskVolume1/out.zip",
            r"\\./C:/out.zip",
            r"//?/C:/out.zip",
            r"//./C:/out.zip",
            r"\\\share\out.zip",
            r"C:\tmp\CON .zip",
            r"C:\tmp\out.zip\",
            "C:/tmp/out.zip/",
            r"C:\tmp\NUL   .zip",
            r"C:\CON\out.zip",
            r"C:\a\nul.txt\out.zip",
            r"C:\a\PRN \out.zip",
        ] {
            assert!(!safe_export_zip(Path::new(bad)), "expected safe_export_zip=false for {bad}");
            assert_eq!(run(&backup, false, Path::new(bad))["error"], "备份要存成 .zip", "{bad}");
        }
        for ok in [
            r"\\server\share\out.zip",
            r"\\192.168.1.10\backup\2026\out.zip",
            r"C:\tmp\out.zip",
            r"C:\tmp\console.zip",
        ] {
            assert!(safe_export_zip(Path::new(ok)), "expected safe_export_zip=true for {ok}");
        }
        std::fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn import_drops_non_id_keys_in_history_results() {
        let (data, backup) = folder("results_filter", &[]);
        let mut out = Writer::new(Vec::new(), AT);
        out.add(
            RESULTS,
            br#"{"20261216_120000":{"result":"win","duration":900},"../evil":{"result":"win","duration":1},"not-an-id":{"result":"loss","duration":2},"20261216_120000.jsonl":{"result":"win","duration":3}}"#,
        )
        .unwrap();
        let zip = data.join("r.zip");
        std::fs::write(&zip, out.finish().unwrap()).unwrap();

        let said = run(&backup, true, &zip);
        assert!(said["error"].is_null(), "{said}");
        assert_eq!(said["results"], 1);
        let got: Value = serde_json::from_str(&std::fs::read_to_string(data.join(RESULTS)).unwrap()).unwrap();
        assert_eq!(got, json!({ "20261216_120000": { "result": "win", "duration": 900 } }));
        std::fs::remove_dir_all(&data).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn import_refuses_junction_at_ui_json() {
        let dir = std::env::temp_dir().join(format!("potato-radar-backup-ui-junc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let outside = dir.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("keep.txt"), b"keep").unwrap();

        let data = dir.join("data");
        std::fs::create_dir_all(&data).unwrap();
        let ui_link = data.join(UI);
        radar_core::own::junction(&ui_link, &outside).unwrap();

        let mut out = Writer::new(Vec::new(), AT);
        out.add(UI, br#"{"width":900}"#).unwrap();
        let zip = dir.join("ui.zip");
        std::fs::write(&zip, out.finish().unwrap()).unwrap();

        let backup = Backup::new(data.clone(), Arc::new(Recent::open(radar_core::recent::store::Store::open(data.join(RECENT)))), Arc::default(), None);
        let said = run(&backup, true, &zip);
        assert!(said["error"].is_string(), "import must refuse junction at ui.json: {said}");
        assert_eq!(std::fs::read(outside.join("keep.txt")).unwrap(), b"keep");
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 1);
        assert!(!radar_core::own::absent(&ui_link));

        // Dangling junction at ui.json must also be refused
        let outside2 = dir.join("outside2");
        std::fs::create_dir_all(&outside2).unwrap();
        let data2 = dir.join("data2");
        std::fs::create_dir_all(&data2).unwrap();
        let ui_dangling = data2.join(UI);
        radar_core::own::junction(&ui_dangling, &outside2).unwrap();
        std::fs::remove_dir(&outside2).unwrap();
        let backup2 = Backup::new(data2.clone(), Arc::new(Recent::open(radar_core::recent::store::Store::open(data2.join(RECENT)))), Arc::default(), None);
        let said2 = run(&backup2, true, &zip);
        assert!(said2["error"].is_string(), "import must refuse dangling junction at ui.json: {said2}");
        assert!(!outside2.exists());
        assert!(!radar_core::own::absent(&ui_dangling));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
