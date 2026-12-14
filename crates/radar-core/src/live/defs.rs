use anyhow::{bail, Context, Result};
use serde::Deserialize;
use std::collections::HashMap;
use std::path::Path;
use std::sync::OnceLock;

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
        let parts: Vec<&str> = client_version.split(',').map(str::trim).collect();
        for name in [4, 3].iter().filter(|n| parts.len() >= **n).map(|n| format!("{}.json", parts[..*n].join("_"))) {
            if let Some((_, bytes)) = BUILTIN.get().and_then(|b| b.iter().find(|(n, _)| *n == name)) {
                return serde_json::from_slice(bytes).with_context(|| format!("内置实体定义 {name} 读不懂"));
            }
            let file = dir.join(&name);
            if file.exists() {
                return serde_json::from_str(&std::fs::read_to_string(&file)?).with_context(|| format!("实体定义 {} 读不懂", file.display()));
            }
        }
        bail!("{} 里没有客户端版本 {client_version} 的实体定义（tools/model/defs.py 生成）", dir.display())
    }
}
