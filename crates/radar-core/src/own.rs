//! Folders and files of the radar's own, for every place that deletes, moves or writes on the player's computer
//! elsewhere (by the player, a tool or a crafted backup) never has a file outside the data folder deleted, moved or
//! overwritten. std reads a link or a junction (a name-surrogate reparse point) as a link, not a folder or a file;
//! other reparse points, such as a cloud drive's placeholders, stay plain folders and files.
use std::fs;
use std::io;
use std::path::Path;

/// `p` is a folder of its own: there, and not a link, a junction or a file.
pub fn dir(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok_and(|m| m.is_dir())
}

/// `p` is a plain file: there, and not a link to one, a folder or a device.
pub fn file(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok_and(|m| m.is_file())
}

/// `p` is not there at all, not even as a dangling link.
pub fn absent(p: &Path) -> bool {
    matches!(fs::symlink_metadata(p), Err(e) if e.kind() == io::ErrorKind::NotFound)
}

fn refused(p: &Path, what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, format!("{} is not {what} of the radar's own", p.display()))
}

/// Deletes `p` only when it is a plain file; one already gone is fine. A link, a junction or a folder is refused and
/// left as it is.
pub fn remove_file(p: &Path) -> io::Result<()> {
    if absent(p) {
        return Ok(());
    }
    if !file(p) {
        return Err(refused(p, "a file"));
    }
    match fs::remove_file(p) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        r => r,
    }
}

/// Deletes the folder `p` with everything in it only when it is a folder of its own; one already gone is fine. A link
/// or a junction is refused and left as it is; std's `remove_dir_all` does not follow the links and junctions inside.
pub fn remove_dir_all(p: &Path) -> io::Result<()> {
    if absent(p) {
        return Ok(());
    }
    if !dir(p) {
        return Err(refused(p, "a folder"));
    }
    match fs::remove_dir_all(p) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        r => r,
    }
}

/// Every folder from `root` down to `dir` that is already there is a folder of its own, and `dir` is under `root` by
/// plain names alone (no `..`, no root or prefix): writing below `dir` stays inside `root`. `root` itself is not
/// checked, a data folder the player chose to link elsewhere being theirs to choose.
pub fn under(root: &Path, dir: &Path) -> bool {
    let Ok(rest) = dir.strip_prefix(root) else { return false };
    // every part a plain name first: a `..` after a folder not made yet would still climb out (Gemini's review)
    if !rest.components().all(|c| matches!(c, std::path::Component::Normal(_))) {
        return false;
    }
    let mut at = root.to_path_buf();
    for part in rest.components() {
        at.push(part);
        if absent(&at) {
            return true;
        }
        if !self::dir(&at) {
            return false;
        }
    }
    true
}

/// Archive destinations have no trusted data folder. Check every prefix from the filesystem root
/// before creating even the first missing folder, then verify the result before writing.
pub fn create_plain_dir_all(path: &Path) -> io::Result<()> {
    let out = std::path::absolute(path)?;
    let root = out.ancestors().last().ok_or_else(|| refused(path, "a folder"))?;
    if !under(root, &out) {
        return Err(refused(path, "a folder"));
    }
    fs::create_dir_all(&out)?;
    if !under(root, &out) || !dir(&out) {
        return Err(refused(path, "a folder"));
    }
    Ok(())
}

/// Test helper: a junction at `link` to the folder `target`, as `mklink /J` makes one (no admin rights needed).
#[cfg(windows)]
#[doc(hidden)]
pub fn junction(link: &Path, target: &Path) -> io::Result<()> {
    let out = std::process::Command::new("cmd").arg("/C").arg("mklink").arg("/J").arg(link).arg(target).output()?;
    if out.status.success() {
        Ok(())
    } else {
        Err(io::Error::other(String::from_utf8_lossy(&out.stderr).into_owned()))
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    fn tmp(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("potato-own-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_junction_is_neither_a_folder_nor_a_file_of_ours_and_nothing_behind_it_goes() {
        let d = tmp("junction");
        let outside = d.join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("keep.jsonl"), b"x").unwrap();
        let data = d.join("data");
        fs::create_dir_all(&data).unwrap();
        let link = data.join("live-log");
        junction(&link, &outside).unwrap();

        assert!(!dir(&link) && !file(&link) && !absent(&link));
        assert!(remove_dir_all(&link).is_err());
        assert!(!under(&data, &link.join("sub")));
        assert!(!under(&data, &link));
        assert!(outside.join("keep.jsonl").is_file(), "nothing behind the junction is touched");
        assert!(remove_file(&link).is_err());
        assert!(outside.join("keep.jsonl").is_file());

        // inside a folder of ours, std's remove_dir_all takes the junction away and leaves what it points at
        let own = data.join("own");
        fs::create_dir_all(&own).unwrap();
        junction(&own.join("inner"), &outside).unwrap();
        remove_dir_all(&own).unwrap();
        assert!(absent(&own) && outside.join("keep.jsonl").is_file());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn audit_x19_cc3_archive_rejects_parent_junction_before_creation() {
        let d = tmp("archive");
        let outside = d.join("outside");
        fs::create_dir(&outside).unwrap();
        let link = d.join("link");
        junction(&link, &outside).unwrap();
        let result = create_plain_dir_all(&link.join("new/sub"));
        let untouched = absent(&outside.join("new"));
        let plain = d.join("plain/sub");
        create_plain_dir_all(&plain).unwrap();
        create_plain_dir_all(&plain).unwrap();
        assert!(dir(&plain));
        remove_dir_all(&d).unwrap();
        assert!(result.is_err() && untouched, "archive must refuse a junction before creating any subfolder");
    }

    #[test]
    fn plain_files_and_folders_go_and_missing_ones_are_fine() {
        let d = tmp("plain");
        let f = d.join("a.jsonl");
        fs::write(&f, b"x").unwrap();
        assert!(file(&f) && !dir(&f));
        assert!(remove_dir_all(&f).is_err(), "a file is no folder");
        remove_file(&f).unwrap();
        assert!(absent(&f));
        remove_file(&f).unwrap();
        let sub = d.join("sub");
        fs::create_dir_all(sub.join("x")).unwrap();
        assert!(remove_file(&sub).is_err(), "a folder is no file");
        assert!(under(&d, &sub.join("x").join("not-yet").join("deeper")));
        assert!(!under(&d, &d.join("..").join("elsewhere")));
        assert!(!under(&d, &d.join("not-yet").join("..").join("..").join("elsewhere")));
        assert!(!under(&d, std::path::Path::new(r"C:\elsewhere")));
        remove_dir_all(&sub).unwrap();
        assert!(absent(&sub));
        remove_dir_all(&sub).unwrap();
        let _ = fs::remove_dir_all(&d);
    }
}
