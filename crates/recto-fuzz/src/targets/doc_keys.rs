//! A hostile document-key file (`recto_index::doc_keys`): whatever bytes a body or a whole file is read from, nothing panics, and a body that was believed keeps every cap and writes back byte for byte as it was read. A whole file is opened under a key that isn't its own, so the tag fails; its body is where the rules are, and those are read with no key in the way.

use crate::guard::{Budget, within};
use recto_index::doc_keys::{Doc, LIMITS, Limits, MAX_ENTRIES, Table, decode, encode};
use recto_platform::find_key::FindKey;
use std::time::Duration;

const BUDGET: Budget = Budget {
    time: Duration::from_secs(20),
    memory: 64 * 1024 * 1024,
};

/// The Find key the fuzzed files are sealed with.
fn fk() -> &'static FindKey {
    static KEY: std::sync::OnceLock<FindKey> = std::sync::OnceLock::new();
    KEY.get_or_init(|| FindKey::in_memory().expect("a key"))
}

/// Valid bodies of 0, 1 and 3 entries, and a whole file of the three.
pub fn seeds() -> Vec<Vec<u8>> {
    let mut seeds = Vec::new();
    for count in [0u8, 1, 3] {
        let mut table = Table::empty();
        for at in 0..count {
            table
                .make(
                    &Doc {
                        path: [at + 1; 16],
                        dev: 1,
                        ino: u64::from(at) + 1,
                    },
                    20_000,
                    &LIMITS,
                )
                .expect("randomness");
        }
        seeds.push(table.body().to_vec());
        if count == 3 {
            seeds.push(encode(&table, fk()).expect("a file"));
        }
    }
    seeds
}

pub fn check(data: &[u8]) {
    within("doc_keys", BUDGET, || {
        if let Ok(table) = Table::parse_body(data, &LIMITS) {
            assert!(table.len() <= MAX_ENTRIES);
            assert_eq!(table.body().as_slice(), data, "what was believed writes back as it was read");
            // And it seals and opens again as a file.
            let file = encode(&table, fk()).expect("a file");
            let back = decode(&file, fk(), &LIMITS).expect("what was written reads");
            assert_eq!(back.body().as_slice(), data);
        }
        let _ = decode(data, fk(), &LIMITS);
        // A table made from the bytes (documents they name, a cap that's reached) writes a body that reads back as it was, whatever order the documents came in.
        let small = Limits {
            max_entries: 5,
            max_age_days: 90,
        };
        let mut made = Table::empty();
        for chunk in data.as_chunks::<24>().0.iter().take(12) {
            let doc = Doc {
                path: <[u8; 16]>::try_from(&chunk[..16]).expect("16 bytes"),
                dev: 1,
                ino: u64::from_le_bytes(<[u8; 8]>::try_from(&chunk[16..]).expect("8 bytes")),
            };
            let _ = made.make(&doc, u32::from(chunk[0]), &small);
            assert!(made.len() <= small.max_entries);
        }
        let again = Table::parse_body(&made.body(), &small).expect("what a table writes reads");
        assert_eq!(again.body().as_slice(), made.body().as_slice());
    });
}
