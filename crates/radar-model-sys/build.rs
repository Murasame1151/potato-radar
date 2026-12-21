use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-env-changed=RADAR_MODEL_LIB_DIR");
    println!("cargo:rerun-if-env-changed=RADAR_MODEL_EXPECT_LIB_ID");
    if std::env::var_os("CARGO_FEATURE_HOST").is_none() {
        return;
    }
    let target = std::env::var("TARGET").unwrap();
    let external = std::env::var_os("RADAR_MODEL_LIB_DIR").filter(|v| !v.is_empty());
    let expect = std::env::var("RADAR_MODEL_EXPECT_LIB_ID")
        .ok()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    if expect.is_some() && external.is_none() {
        panic!("RADAR_MODEL_EXPECT_LIB_ID is set, but RADAR_MODEL_LIB_DIR is unset: refusing to fall back to the legacy repository library");
    }
    let dir = external.as_ref().map(PathBuf::from).unwrap_or_else(|| PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap()).join("lib").join(&target));
    let lib = dir.join("radar_model.lib");
    if !lib.exists() {
        panic!("{} is missing: only x86_64-pc-windows-msvc has the win module", lib.display());
    }
    println!("cargo:rerun-if-changed={}", lib.display());
    // which build of the module this is (`LIB_ID`): FNV-1a over its bytes, new with every rebuild of it
    let id = std::fs::read(&lib).unwrap().iter().fold(0xcbf29ce484222325u64, |h, b| (h ^ *b as u64).wrapping_mul(0x100000001b3));
    let id_hex = format!("{id:016x}");
    if let Some(exp) = expect {
        assert!(id_hex == exp, "RADAR_MODEL_LIB_ID mismatch: expected {exp}, got {id_hex} ({})", lib.display());
    }
    if external.is_none() {
        println!("cargo:warning=linking legacy radar_model.lib ({id_hex}); set RADAR_MODEL_LIB_DIR for portable J04+D19 builds");
    }
    println!("cargo:rustc-env=RADAR_MODEL_LIB_ID={id_hex}");
    println!("cargo:rustc-env=RADAR_MODEL_EXTERNAL={}", if external.is_some() { "1" } else { "0" });
    println!("cargo:rustc-link-search=native={}", dir.display());
    println!("cargo:rustc-link-lib=static=radar_model");
}
