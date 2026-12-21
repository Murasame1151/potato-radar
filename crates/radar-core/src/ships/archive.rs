//! Export only versioned static data. No credentials, user records or replay paths.
use super::Catalog;
use crate::expected::ExpectedMap;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::sync::OnceLock;

pub const BUILTIN: [(&str, &[u8]); 3] = [
    ("ship_specs", include_bytes!("../../resources/ship_specs.json")),
    ("plan_shiptool", include_bytes!("../../resources/shiptool.json")),
    ("map_names", include_bytes!("../../../radar-app/assets/map-names.json")),
];

pub fn checksum(bytes: &[u8]) -> String {
    crate::seal::hex(&Sha256::digest(bytes))
}

impl Catalog {
    pub fn catalog_json(&self) -> Vec<u8> {
        serde_json::to_vec(&self.ships.iter().collect::<BTreeMap<_, _>>()).expect("catalog with string keys")
    }

    pub fn strength_json(&self) -> Vec<u8> {
        serde_json::to_vec(&self.strength_table.ships.iter().collect::<BTreeMap<_, _>>()).expect("ShipTool with string keys")
    }

    /// Effective table references at the time of the call, not a lookup by replay date.
    pub fn static_refs(&self) -> Value {
        static REFS: OnceLock<Value> = OnceLock::new();
        let mut refs = REFS
            .get_or_init(|| {
                Value::Object(
                    BUILTIN
                        .iter()
                        .map(|&(key, bytes)| (key.to_owned(), Value::String(checksum(bytes))))
                        .collect(),
                )
            })
            .clone();
        refs["catalog"] = checksum(&self.catalog_json()).into();
        refs["shiptool"] = checksum(&self.strength_json()).into();
        refs
    }

    pub fn strength_source(&self) -> (&str, &str) {
        (&self.strength_table.version, &self.strength_table.taken)
    }
}

pub fn expected_json(table: &ExpectedMap) -> Vec<u8> {
    let rows: BTreeMap<_, _> = table.iter().map(|(id, e)| (id, [e.damage, e.frags, e.win_rate])).collect();
    serde_json::to_vec(&rows).expect("expected values with string keys")
}
#[cfg(test)]
mod archive_tests {
    use super::*;
    #[test]
    fn archived_effective_rows_are_deterministic_and_referenced() {
        let mut c = Catalog::load_for(None, false);
        let mut expected = crate::expected::ExpectedMap::new();
        let a = c.static_refs();
        let b = Catalog::load_for(None, false);
        assert_eq!(a, b.static_refs());
        assert_eq!(a["catalog"], checksum(&c.catalog_json()));
        assert_eq!(a["shiptool"], checksum(&c.strength_json()));
        let old = c.table_versions(&expected);
        let id = c.ships.keys().next().unwrap().clone();
        std::sync::Arc::make_mut(&mut c.ships).get_mut(&id).unwrap().nation = "changed".into();
        assert_ne!(a["catalog"], c.static_refs()["catalog"]);
        assert_eq!(old, c.table_versions(&expected)); // schema 1 ignores nation
        expected.insert(
            id,
            crate::expected::Expected {
                damage: 42.5,
                frags: 0.1,
                win_rate: 51.,
            },
        );
        assert_ne!(old.1, c.table_versions(&expected).1);
    }
}
