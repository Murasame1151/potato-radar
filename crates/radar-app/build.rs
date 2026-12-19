use std::path::{Path, PathBuf};

fn main() {
    // the version this build believes it is (update.rs): the crate's, unless a test build is told otherwise
    println!("cargo:rerun-if-env-changed=RADAR_VERSION");
    println!("cargo:rustc-env=RADAR_VERSION={}", std::env::var("RADAR_VERSION").unwrap_or_else(|_| env!("CARGO_PKG_VERSION").into()));
    println!("cargo:rerun-if-env-changed=RADAR_MODELS");
    println!("cargo:rerun-if-changed=icons/icon.ico");
    let models = std::env::var_os("RADAR_MODELS")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(&std::env::var_os("LOCALAPPDATA").unwrap_or_default()).join("potato-radar/model/export"));
    // include_bytes! reads a relative path from OUT_DIR: made absolute here, from the crate's folder
    let models = std::path::absolute(models).unwrap();
    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    std::fs::write(out_dir.join("defs.rs"), defs_source(&models.join("defs"))).unwrap();
    // resource 1: the icon in Explorer, the title bar and the taskbar
    winresource::WindowsResource::new().set_icon_with_id("icons/icon.ico", "1").set("FileDescription", "海猴通鉴").compile().unwrap();
}

/// `DEFS`: the replay definitions (`radar_core::live::defs`) built into the exe, so that one file is the whole program;
/// estimate.
fn defs_source(dir: &Path) -> String {
    println!("cargo:rerun-if-changed={}", dir.display());
    // only the .json files count, also for the newest version: a stray 16_x.json.bak must not drop every 15_*.json
    let defs: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_file())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|d| d.ends_with(".json"))
        .collect();
    let major = |name: &str| name.split('_').next().and_then(|v| v.parse::<u32>().ok());
    // per server: WG's versions are at 15, Lesta's go by year (26.12; radar_core::live::lesta::is)
    let lesta = |m: &u32| *m >= 20;
    let newest_wg = defs.iter().filter_map(|d| major(d)).filter(|m| !lesta(m)).max();
    let newest_lesta = defs.iter().filter_map(|d| major(d)).filter(lesta).max();
    let mut names: Vec<&String> = defs.iter().filter(|d| major(d).is_some() &&[newest_wg, newest_lesta].contains(&major(d))).collect();
    names.sort();
    if names.is_empty() {
        println!("cargo:warning=no definitions in {}: this build of radar-app has no live estimate", dir.display());
    }
    let files: String = names
        .into_iter()
        .map(|name| {
            let path = dir.join(name);
            println!("cargo:rerun-if-changed={}", path.display());
            format!("    ({name:?}, include_bytes!({path:?})),\n")
        })
        .collect();
    format!("const DEFS: &[(&str, &[u8])] = &[\n{files}];\n")
}
