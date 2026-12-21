use anyhow::{bail, Context, Result};
use serde::Deserialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

/// The definitions built into the program (radar-app's build.rs), by file name ("15_11_0.json").
static BUILTIN: OnceLock<&'static [(&'static str, &'static [u8])]> = OnceLock::new();

/// Definitions `Defs::load` takes before looking in its folder.
pub fn register(files: &'static [(&'static str, &'static [u8])]) {
    let _ = BUILTIN.set(files);
}

#[derive(Debug, Deserialize, PartialEq)]
#[serde(tag = "k", rename_all = "lowercase")]
pub enum Type {
    Int8,
    Int16,
    Int32,
    Int64,
    UInt8,
    UInt16,
    UInt32,
    UInt64,
    Float32,
    Float64,
    Vector2,
    Vector3,
    Vector4,
    Blob,
    String,
    Python,
    Mailbox,
    Dict { allow_none: bool, fields: Vec<(String, usize)> },
    Array { of: usize, size: Option<usize> },
    User { of: usize },
}

#[derive(Debug, Deserialize)]
pub struct Method {
    pub name: String,
    /// Bytes skipped in front of a USER_TYPE argument.
    pub header: usize,
    pub args: Vec<(Option<String>, usize)>,
}

#[derive(Debug, Deserialize)]
pub struct EntityDef {
    pub name: String,
    /// Client properties in exposed order: the index EntityCreate, EntityProperty and NestedProperty use.
    pub client: Vec<(String, usize)>,
    /// Client properties in .def order (CellPlayerCreate).
    pub internal: Vec<(String, usize)>,
    /// BASE_AND_CLIENT properties in .def order (BasePlayerCreate).
    pub base: Vec<(String, usize)>,
    /// Client methods in exposed order: EntityMethod's index.
    pub methods: Vec<Method>,
}

/// Integer key -> field name of the roster pickles.
#[derive(Debug, Deserialize)]
pub struct RosterKeys {
    pub player: HashMap<String, String>,
    pub bot: HashMap<String, String>,
    pub observer: HashMap<String, String>,
}

#[derive(Debug, Deserialize)]
pub struct Defs {
    pub version: String,
    pub types: Vec<Type>,
    /// In entities.xml order; EntityCreate's type is this index + 1.
    pub entities: Vec<EntityDef>,
    pub hooks: HashMap<String, Vec<usize>>,
    pub players: RosterKeys,
}

impl Defs {
    /// `client_version` is `clientVersionFromXml` of the arena JSON ("15,11,0,13699633"). Like the reference,
    /// a build-specific file (15_11_0_13699633.json) wins over the release's (15_11_0.json); the program's own
    /// (`register`) over the folder's.
    pub fn load(dir: &Path, client_version: &str) -> Result<Self> {
        let (file, builtin) = Self::resolve(dir, client_version)?;
        if let Some((name, bytes)) = builtin {
            return serde_json::from_slice(bytes).with_context(|| format!("内置实体定义 {name} 读不懂"));
        }
        serde_json::from_str(&std::fs::read_to_string(&file)?).with_context(|| format!("实体定义 {} 读不懂", file.display()))
    }

    /// Cached `Arc<Defs>` keyed by source path and `(len, mtime)` so repeated lookups across imports or
    /// `roster_ids_wait` polling never re-parse the multi-MB definitions JSON.
    pub fn load_cached(dir: &Path, client_version: &str) -> Result<Arc<Self>> {
        type Stamp = (u64, Option<SystemTime>);
        static BUILTIN_CACHE: OnceLock<Mutex<HashMap<&'static str, Arc<Defs>>>> = OnceLock::new();
        static FILE_CACHE: OnceLock<Mutex<HashMap<PathBuf, (Stamp, Arc<Defs>)>>> = OnceLock::new();
        let (file, builtin) = Self::resolve(dir, client_version)?;
        if let Some((name, bytes)) = builtin {
            let cache = BUILTIN_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
            if let Some(hit) = cache.lock().unwrap_or_else(|e| e.into_inner()).get(name).cloned() {
                return Ok(hit);
            }
            let parsed: Arc<Defs> = Arc::new(serde_json::from_slice(bytes).with_context(|| format!("内置实体定义 {name} 读不懂"))?);
            cache.lock().unwrap_or_else(|e| e.into_inner()).insert(name, Arc::clone(&parsed));
            return Ok(parsed);
        }
        let meta = std::fs::metadata(&file)?;
        let stamp = (meta.len(), meta.modified().ok());
        let cache = FILE_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        if let Some((old, hit)) = cache.lock().unwrap_or_else(|e| e.into_inner()).get(&file).cloned() {
            if old == stamp {
                return Ok(hit);
            }
        }
        let parsed: Arc<Defs> = Arc::new(serde_json::from_str(&std::fs::read_to_string(&file)?).with_context(|| format!("实体定义 {} 读不懂", file.display()))?);
        cache.lock().unwrap_or_else(|e| e.into_inner()).insert(file, (stamp, Arc::clone(&parsed)));
        Ok(parsed)
    }

    fn resolve(dir: &Path, client_version: &str) -> Result<(PathBuf, Option<(&'static str, &'static [u8])>)> {
        let parts: Vec<&str> = client_version.split(',').map(str::trim).collect();
        if parts.len() < 3 || !parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())) {
            bail!("客户端版本 {client_version:?} 格式不对");
        }
        for name in [4, 3].iter().filter(|n| parts.len() >= **n).map(|n| format!("{}.json", parts[..*n].join("_"))) {
            if let Some(hit) = BUILTIN.get().and_then(|b| b.iter().find(|(n, _)| *n == name)) {
                return Ok((PathBuf::new(), Some(*hit)));
            }
            let file = dir.join(&name);
            if file.exists() {
                return Ok((file, None));
            }
        }
        bail!("{} 里没有客户端版本 {client_version} 的实体定义（tools/model/defs.py 生成）", dir.display())
    }
}

#[cfg(test)]
mod tests {
    use super::Defs;
    use serde_json::json;

    #[test]
    fn valid_versions_load_and_fallback_to_three_parts() {
        let dir = std::env::temp_dir().join(format!("potato-radar-defs-valid-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let defs = json!({ "version": "15_11_0", "types": [], "entities": [], "hooks": {}, "players": { "player": {}, "bot": {}, "observer": {} } }).to_string();
        std::fs::write(dir.join("15_11_0.json"), defs).unwrap();
        assert_eq!(Defs::load(&dir, "15,11,0,12345").unwrap().version, "15_11_0");
        assert_eq!(Defs::load(&dir, "15, 11, 0, 12345").unwrap().version, "15_11_0");
        let a = Defs::load_cached(&dir, "15,11,0,12345").unwrap();
        let b = Defs::load_cached(&dir, "15,11,0,12345").unwrap();
        assert!(std::sync::Arc::ptr_eq(&a, &b));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn invalid_versions_are_refused_before_fs_access() {
        let missing = std::env::temp_dir().join(format!("potato-radar-defs-nonexistent-{}", std::process::id()));
        for bad in [r"\\host\share\evil,1,2", r"..\evil,1,2", "15,11", "15,,0", "", "15,11,0,../x"] {
            let err = Defs::load(&missing, bad).unwrap_err().to_string();
            assert!(err.contains("格式不对"), "{bad:?} -> {err}");
        }
    }
}
