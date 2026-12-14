use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// The `data` folder beside the running exe when there is one (a copy carried around in a folder), else
/// `%LOCALAPPDATA%\potato-radar`. Asked for afresh on every call: the window and its server are two processes of the
/// same exe and so agree.
pub fn dir() -> PathBuf {
    pick(std::env::current_exe().ok().as_deref(), std::env::var_os("LOCALAPPDATA"))
}

fn pick(exe: Option<&Path>, local: Option<OsString>) -> PathBuf {
    let beside = exe.and_then(Path::parent).map(|d| d.join("data")).filter(|d| d.is_dir());
    beside.unwrap_or_else(|| PathBuf::from(local.unwrap_or_default()).join("potato-radar"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_data_folder_beside_the_exe_wins() {
        let dir = std::env::temp_dir().join(format!("potato-radar-data-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (exe, local) = (dir.join("radar-app.exe"), Some(OsString::from(r"C:\Users\x\AppData\Local")));
        let without = pick(Some(&exe), local.clone());
        // a file of that name is not a data folder
        std::fs::write(dir.join("data"), "").unwrap();
        let file = pick(Some(&exe), local.clone());
        std::fs::remove_file(dir.join("data")).unwrap();
        std::fs::create_dir(dir.join("data")).unwrap();
        let with = pick(Some(&exe), local.clone());
        std::fs::remove_dir_all(&dir).unwrap();
        let usual = PathBuf::from(r"C:\Users\x\AppData\Local\potato-radar");
        assert_eq!((without, file, with), (usual.clone(), usual.clone(), dir.join("data")));
        assert_eq!(pick(None, local), usual);
    }

    #[test]
    fn tests_that_move_localappdata_are_followed() {
        // no test exe has a `data` folder beside it, so the environment decides, as before this function
        assert_eq!(dir(), PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default()).join("potato-radar"));
    }
}
