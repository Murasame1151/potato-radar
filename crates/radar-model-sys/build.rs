use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-env-changed=RADAR_MODEL_LIB_DIR");
    if std::env::var_os("CARGO_FEATURE_HOST").is_none() {
        return;
    }
    let target = std::env::var("TARGET").unwrap();
    let dir = std::env::var_os("RADAR_MODEL_LIB_DIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap()).join("lib").join(&target));
    let lib = dir.join("radar_model.lib");
    if !lib.exists() {
        panic!("{} is missing: only x86_64-pc-windows-msvc has the win module", lib.display());
    }
    println!("cargo:rerun-if-changed={}", lib.display());
    println!("cargo:rustc-link-search=native={}", dir.display());
    println!("cargo:rustc-link-lib=static=radar_model");
}
