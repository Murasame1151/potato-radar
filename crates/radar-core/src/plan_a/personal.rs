use anyhow::Result;
use std::path::{Path, PathBuf};

pub use radar_model_sys::{Adapter, Hyper, Personal};

pub fn file(data: &Path, account: i64) -> PathBuf {
    data.join(format!("personal-{account}.json"))
}

/// What is on disk, or a fresh pair; a file that does not parse starts afresh too (it is only learned numbers).
pub fn load(path: &Path, hyper: Hyper) -> Personal {
    read(path, hyper).ok().unwrap_or_else(|| Personal::new(hyper))
}

/// `load` for who writes the file back: a file that is there but cannot be read now (locked by a virus scanner, say)
/// is an error, so that it is not overwritten with a fresh pair.
pub fn read(path: &Path, hyper: Hyper) -> Result<Personal> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes).unwrap_or_else(|e| {
            eprintln!("{} 读不懂，个人修正从头学: {e}", path.display());
            Personal::new(hyper)
        })),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Personal::new(hyper)),
        Err(e) => Err(e.into()),
    }
}

/// Written whole beside and swapped in, so a crash never leaves half a file.
pub fn save(p: &Personal, path: &Path) -> Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    std::fs::write(&tmp, serde_json::to_vec(p)?)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}
