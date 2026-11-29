//! A hostile corpus header (`recto_index::seal`) and a hostile key frame (`recto_platform::find_key`): whatever bytes a `seal.bin` or a helper's stdin holds, nothing panics, a header opens only for the key it names, and a frame that is believed writes back as it was read. Both header shapes are tried (the first byte says which magic goes on the front), with the session's key and with a document's.

use crate::guard::{Budget, within};
use recto_index::corpus::CorpusKey;
use recto_index::seal::{CorpusSeal, HEADER_BYTES, Owner};
use recto_platform::find_key::FindKey;
use std::time::Duration;

const BUDGET: Budget = Budget {
    time: Duration::from_secs(20),
    memory: 64 * 1024 * 1024,
};

fn session() -> &'static FindKey {
    static KEY: std::sync::OnceLock<FindKey> = std::sync::OnceLock::new();
    KEY.get_or_init(|| FindKey::in_memory().expect("a key"))
}

fn document() -> &'static FindKey {
    static KEY: std::sync::OnceLock<FindKey> = std::sync::OnceLock::new();
    KEY.get_or_init(|| FindKey::for_document(session(), [7; 16], &[9; 32]).expect("a document's key"))
}

fn corpus() -> CorpusKey {
    CorpusKey::from_hex(&"ab".repeat(32)).expect("a corpus key")
}

/// A header of each owner, a frame with and without a document, each led by the byte that picks the magic.
pub fn seeds() -> Vec<Vec<u8>> {
    let mut seeds = Vec::new();
    for key in [session(), document()] {
        let (_, header) = CorpusSeal::create(key, corpus()).expect("a header");
        seeds.push([&[0u8][..], &header].concat());
        seeds.push([&[1u8][..], &header].concat());
    }
    for id in [None, Some([3u8; 16])] {
        let bound = FindKey::bound(&[5; 32], recto_platform::find_key::Source::Memory, [6; 32], id);
        let mut frame = Vec::new();
        bound.write_to(&mut frame).expect("a frame");
        seeds.push([&[0u8][..], &frame].concat());
    }
    seeds
}

pub fn check(data: &[u8]) {
    within("seal_header", BUDGET, || {
        let Some((&pick, rest)) = data.split_first() else { return };
        let mut header = rest.to_vec();
        if pick & 1 == 1 && header.len() >= 8 {
            header[..8].copy_from_slice(b"RECTOSL1");
        }
        if pick & 2 == 2 && header.len() >= 8 {
            header[..8].copy_from_slice(b"RECTOSL2");
        }
        let owner = CorpusSeal::owner(&header);
        let _ = CorpusSeal::lasting(&header);
        assert!(
            owner.is_none() || header.len() == HEADER_BYTES || header.len() == 69,
            "an owner for a header of an odd size"
        );
        for key in [session(), document()] {
            if CorpusSeal::open(key, corpus(), &header).is_ok() {
                // A header opens only for the key it names.
                let named = match owner.expect("a header that opens has an owner") {
                    Owner::Session => None,
                    Owner::Document(id) => Some(id),
                };
                assert_eq!(named.as_ref(), key.document(), "a header opened for a key it doesn't name");
            }
        }
        // A frame: believed only whole, and then written back as it was read.
        if let Ok(key) = FindKey::read_from(&mut &rest[..]) {
            assert!(key.binding().is_some(), "a frame gave a key that isn't bound");
            assert_ne!(key.document(), Some(&[0; 16]), "an all-zero id is no document");
            let mut again = Vec::new();
            key.write_to(&mut again).expect("a bound key is written");
            assert_eq!(&rest[..again.len()], again.as_slice(), "a frame doesn't write back as it was read");
        }
    });
}
