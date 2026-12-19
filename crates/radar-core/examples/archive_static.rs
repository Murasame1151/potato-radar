//! Offline export from an isolated copy of the radar tables. No network or player lookup.
use anyhow::{ensure, Context, Result};
use radar_core::{
    expected, own,
    ships::{
        archive::{checksum, expected_json, BUILTIN},
        Catalog,
    },
    shiptool,
};
use serde_json::{json, Value};
use std::{fs, io::Write, path::Path};

const MAX_FILE: u64 = 16 << 20;

fn checked(path: &Path) -> Result<bool> {
    if own::absent(path) {
        return Ok(false);
    }
    ensure!(
        own::file(path) && path.metadata()?.len() <= MAX_FILE,
        "expected a regular static input up to 16 MiB"
    );
    Ok(true)
}

fn store(dir: &Path, bytes: &[u8]) -> Result<String> {
    let id = checksum(bytes);
    let path = dir.join(format!("{id}.json"));
    match fs::File::options().create_new(true).write(true).open(&path) {
        Ok(mut f) => {
            f.write_all(bytes)?;
            f.sync_all()?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            ensure!(
                own::file(&path) && path.metadata()?.len() == bytes.len() as u64 && fs::read(&path)? == bytes,
                "damaged or non-regular archive object {id}"
            );
        }
        Err(e) => return Err(e.into()),
    }
    Ok(id)
}

fn export(data: &Path, out: &Path, game: &str) -> Result<String> {
    ensure!(own::dir(data), "input must be a directory of copied static tables");
    let parts = game.split(',').map(str::parse::<u32>).collect::<Result<Vec<_>, _>>()?;
    ensure!(
        matches!(parts.len(), 3 | 4) && game.len() <= 40,
        "specify the client build as comma-separated integers"
    );
    let lesta = parts[0] >= 20;
    let extra = data.join("ships-extra.json");
    let tool = data.join("shiptool.json");
    let exp = data.join("expected.json");
    if checked(&extra)? {
        let _: std::collections::HashMap<String, radar_core::ships::CatalogShip> = serde_json::from_slice(&fs::read(&extra)?)?;
    }
    if checked(&tool)? {
        let t: shiptool::Table = serde_json::from_slice(&fs::read(&tool)?)?;
        ensure!(
            t.ships.len() <= 100_000 && t.ships.values().flatten().all(|&[n, w]| w <= n && n <= u32::MAX as u64),
            "invalid ShipTool rows"
        );
    }
    checked(&data.join("ships-testing.json"))?;
    let (expected, upstream) = if checked(&exp)? {
        let text = fs::read_to_string(&exp)?;
        let v: Value = serde_json::from_str(&text)?;
        (expected::parse(&text)?, v["time"].as_f64().filter(|s| *s > 0. && *s < 253402300800.))
    } else {
        (expected::ExpectedMap::new(), None)
    };
    let catalog = Catalog::load_for(Some(extra), lesta);
    let (ships, values) = catalog.table_versions(&expected);
    let refs = catalog.static_refs();
    own::create_plain_dir_all(out)?;
    for (key, bytes) in BUILTIN {
        ensure!(store(out, bytes)? == refs[key], "builtin hash mismatch");
    }
    ensure!(store(out, &catalog.catalog_json())? == refs["catalog"], "catalog hash mismatch");
    ensure!(store(out, &catalog.strength_json())? == refs["shiptool"], "strength hash mismatch");
    let expected_object = if expected.is_empty() {
        None
    } else {
        Some(store(out, &expected_json(&expected))?)
    };
    let source = |text: &str| -> Result<Value> {
        let t: Value = serde_json::from_str(text)?;
        Ok(json!({"version":t["version"],"date":t["date"]}))
    };
    let wg = source(include_str!("../resources/ships.json"))?;
    let ru = lesta.then(|| source(include_str!("../resources/ships-lesta.json"))).transpose()?;
    let (version, day) = catalog.strength_source();
    let manifest = json!({"kind":"static_snapshot","schema_version":1,"exported_at":radar_core::feedback::unix_now(),
        "service":if lesta {"lesta"}else{"wg"},"client_build_context":game,
        "bundled_wg":wg,"bundled_lesta":ru,"shiptool_version":version,"shiptool_taken":day,
        "ship_table_version":ships,"expected_version":values,"expected_object":expected_object,"expected_time":upstream,
        "static_refs":refs});
    store(out, &serde_json::to_vec(&manifest)?)
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let [dir, out, game] = args.as_slice() else {
        anyhow::bail!("archive_static <static input dir> <archive dir> <15,11,0,13699633>")
    };
    println!(
        "{}.json",
        export(Path::new(dir), Path::new(out), game.to_str().context("client version")?)?
    );
    Ok(())
}

#[test]
fn existing_objects_are_verified_and_never_overwritten() {
    let d = std::env::temp_dir().join(format!("archive-static-{}-{}", std::process::id(), radar_core::feedback::unix_now()));
    fs::create_dir(&d).unwrap();
    let h = store(&d, b"{}").unwrap();
    assert_eq!(store(&d, b"{}").unwrap(), h);
    let path = d.join(format!("{h}.json"));
    fs::write(&path, b"[]").unwrap();
    assert!(store(&d, b"{}").is_err());
    assert_eq!(fs::read(path).unwrap(), b"[]");
}
