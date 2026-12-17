use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-env-changed=RADAR_SEAL_LIB_DIR");
    let target = std::env::var("TARGET").unwrap();
    let dir = std::env::var_os("RADAR_SEAL_LIB_DIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap()).join("lib").join(&target));
    let lib = dir.join("radar_seal.lib");
    if !lib.exists() {
        panic!("{} is missing: only x86_64-pc-windows-msvc has the upload seal (tools/build-model-lib.ps1 -Crate radar-seal)", lib.display());
    }
    println!("cargo:rerun-if-changed={}", lib.display());
    println!("cargo:rustc-link-search=native={}", dir.display());
    println!("cargo:rustc-link-lib=static=radar_seal");
}
