use super::*;

fn doc(path: u8, dev: u64, ino: u64) -> Doc {
    Doc { path: [path; 16], dev, ino }
}

fn table_of(count: usize, limits: &Limits) -> Table {
    let mut table = Table::empty();
    for at in 0..count {
        let at = u16::try_from(at).unwrap();
        let mut path = [0u8; 16];
        path[..2].copy_from_slice(&at.to_be_bytes());
        table
            .make(
                &Doc {
                    path,
                    dev: 1,
                    ino: u64::from(at) + 1,
                },
                10,
                limits,
            )
            .unwrap();
    }
    table
}

fn lasting() -> FindKey {
    FindKey::for_tests(7)
}

fn bound() -> FindKey {
    FindKey::bound(&[9; 32], recto_platform::find_key::Source::Keychain, [3; 32], None)
}

/// Failure: a table written and read back isn't the one written (a count too narrow for the table, an entry's field in the wrong place), or a rewrite of one table is the same bytes again, so a salt or nonce is reused under one wrap key.
#[test]
fn a_table_reads_back_as_written() {
    // 300 entries is past what a `u8` count holds.
    let limits = Limits {
        max_entries: 300,
        max_age_days: 90,
    };
    for count in [0, 1, 3, 300] {
        let table = table_of(count, &limits);
        let file = encode(&table, &lasting()).unwrap();
        let back = decode(&file, &lasting(), &limits).unwrap();
        assert_eq!(back.len(), count);
        assert_eq!(*back.body(), *table.body(), "{count} entries");
        assert_ne!(file, encode(&table, &lasting()).unwrap(), "a fresh salt and nonce at every write");
    }
}

/// Failure: a file with a byte changed anywhere (the magic, the salt, the nonce, the ciphertext or the tag) is believed. A changed magic is another file's, and the rest is damage.
#[test]
fn a_changed_byte_anywhere_reads_as_damaged_or_not_ours() {
    let file = encode(&table_of(3, &LIMITS), &lasting()).unwrap();
    assert!(decode(&file, &lasting(), &LIMITS).is_ok());
    for at in 0..file.len() {
        let mut changed = file.clone();
        changed[at] ^= 1;
        let expected = if at < MAGIC.len() { Unread::NotOurs } else { Unread::Damaged };
        assert_eq!(decode(&changed, &lasting(), &LIMITS).err(), Some(expected), "byte {at}");
    }
    // Another key opens nothing.
    assert_eq!(decode(&file, &FindKey::for_tests(8), &LIMITS).err(), Some(Unread::Damaged));
    // A full-sized file reads, and nothing shorter than a header and a tag does. (A file past the cap is refused by the store's read, `read_private_file`'s `max`; a byte appended here fails the tag first, so no test of the length check could fail on its own.)
    let full = encode(&table_of(MAX_ENTRIES, &LIMITS), &lasting()).unwrap();
    assert_eq!(full.len(), MAX_FILE_BYTES);
    assert!(decode(&full, &lasting(), &LIMITS).is_ok());
    assert_eq!(decode(&file[..HEADER_BYTES + TAG_BYTES - 1], &lasting(), &LIMITS).err(), Some(Unread::Damaged));
    assert_eq!(decode(b"", &lasting(), &LIMITS).err(), Some(Unread::Damaged));
}

fn entry_bytes(path: u8, id: u8) -> Vec<u8> {
    let mut bytes = vec![path; 16];
    bytes.extend_from_slice(&[0; 16]);
    bytes.extend_from_slice(&[id; 16]);
    bytes.extend_from_slice(&[5; 32]);
    bytes.extend_from_slice(&[0; 4]);
    assert_eq!(bytes.len(), ENTRY_BYTES);
    bytes
}

fn body_of(entries: &[(u8, u8)]) -> Vec<u8> {
    let mut body = u16::try_from(entries.len()).unwrap().to_le_bytes().to_vec();
    for &(path, id) in entries {
        body.extend(entry_bytes(path, id));
    }
    body
}

/// Failure: a body that isn't in order, repeats a path or a key id, claims more entries than the cap, or isn't the length its count says is believed, so a lookup by binary search misses a key or two documents share one.
#[test]
fn a_body_out_of_order_repeated_or_past_its_cap_is_refused() {
    let limits = Limits {
        max_entries: 3,
        max_age_days: 90,
    };
    assert!(Table::parse_body(&body_of(&[(1, 1), (2, 2), (3, 3)]), &limits).is_ok());
    assert!(Table::parse_body(&body_of(&[]), &limits).is_ok());
    for (name, body) in [
        ("unsorted", body_of(&[(2, 1), (1, 2)])),
        ("a path repeated", body_of(&[(1, 1), (1, 2)])),
        ("a key id repeated", body_of(&[(1, 1), (2, 1)])),
        ("past its cap", body_of(&[(1, 1), (2, 2), (3, 3), (4, 4)])),
        ("short", body_of(&[(1, 1)])[..40].to_vec()),
        ("long", [body_of(&[(1, 1)]), vec![0]].concat()),
        ("no count", vec![0]),
    ] {
        assert_eq!(Table::parse_body(&body, &limits).err(), Some(Unread::Damaged), "{name}");
    }
}

/// Failure: a table at its cap takes one more entry and grows past it, or sends away a newer key than the oldest (the store would drop a document's key that was just made), or doesn't decide ties the same way twice.
#[test]
fn make_at_the_cap_forgets_the_oldest() {
    let limits = Limits {
        max_entries: 3,
        max_age_days: 90,
    };
    let mut table = Table::empty();
    // Made on days 5, 3, 3 (a tie, the lowest path hash of the two first).
    for (path, day) in [(1, 5), (2, 3), (3, 3)] {
        table.make(&doc(path, 0, u64::from(path)), day, &limits).unwrap();
    }
    table.make(&doc(4, 0, 4), 9, &limits).unwrap();
    assert_eq!(table.len(), 3);
    let has = |path: u8| table.with_key(&doc(path, 0, 0), |_, _| ()).is_some();
    assert!(has(1) && !has(2) && has(3) && has(4), "the tie went to the lowest path hash");
    // Finding one that's there makes nothing and removes nothing.
    let id = table.make(&doc(1, 0, 1), 20, &limits).unwrap();
    assert_eq!((table.len(), table.holds(id)), (3, true));
}

/// Failure: forgetting a document leaves a copy of its key under the other name it was found by (a renamed file's path, or a file's old path), or takes another document's.
#[test]
fn forget_takes_every_entry_of_the_path_or_of_the_file() {
    let mut table = Table::empty();
    let (a, b, c) = (doc(1, 4, 100), doc(2, 4, 200), doc(3, 4, 300));
    for entry in [&a, &b, &c] {
        table.make(entry, 1, &LIMITS).unwrap();
    }
    // A is asked for by its path with B's file, as when a file was replaced by another that kept its name.
    let asked = Doc {
        path: a.path,
        dev: 4,
        ino: 200,
    };
    assert_eq!(table.forget(&asked), 2);
    assert_eq!(table.len(), 1);
    assert!(table.with_key(&c, |_, _| ()).is_some());
    // Nothing matches at (0, 0): files with no number are not each other.
    let mut table = Table::empty();
    table.make(&doc(1, 0, 0), 1, &LIMITS).unwrap();
    assert_eq!(table.forget(&doc(2, 0, 0)), 0);
}

/// Failure: an entry is dropped a day early or kept a day late.
#[test]
fn an_entry_lasts_its_age_and_not_a_day_more() {
    let limits = Limits {
        max_entries: 3,
        max_age_days: 90,
    };
    let mut table = Table::empty();
    table.make(&doc(1, 0, 1), 10, &limits).unwrap();
    assert_eq!(table.expire(100, &limits), 0);
    assert_eq!(table.len(), 1);
    assert_eq!(table.expire(101, &limits), 1);
    assert!(table.is_empty());
}

/// Failure: a key bound to one corpus (the helper's) seals a table or opens one, which would let a swapped helper hold every document's key.
#[test]
fn a_bound_key_seals_and_opens_no_table() {
    let table = table_of(1, &LIMITS);
    let error = encode(&table, &bound()).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    let file = encode(&table, &lasting()).unwrap();
    assert_eq!(decode(&file, &bound(), &LIMITS).err(), Some(Unread::NotASessionKey));
}

/// Failure: the key shows in the Debug text of an entry, and so in a log line or a panic message.
#[test]
fn an_entry_prints_no_key() {
    let table = Table::parse_body(&body_of(&[(1, 1)]), &LIMITS).unwrap();
    let shown = format!("{table:?}");
    assert!(!shown.contains("5, 5, 5") && shown.contains("not shown"), "{shown}");
}

/// Failure: the sizes the format is written with and read with disagree (the brief's own "92" was 84 by its fields), so a file written whole doesn't read, or a full table is past `MAX_FILE_BYTES` and refused by its own reader. Sizes are held at the numbers they are today: 84 an entry, 86,086 a full file.
#[test]
fn the_entry_and_the_full_file_are_the_size_the_constants_say() {
    let one = table_of(1, &LIMITS).body();
    assert_eq!(one.len(), 2 + ENTRY_BYTES);
    assert_eq!(ENTRY_BYTES, 84);
    assert_eq!(MAX_FILE_BYTES, 86_086);
    assert_eq!(encode(&table_of(MAX_ENTRIES, &LIMITS), &lasting()).unwrap().len(), MAX_FILE_BYTES);
}

/// Failure: a file that moved (found by its inode under a new path) or was saved over (found by path under a new inode) gets a second key, so what was sealed under the first can't be opened after a rename or a save; or the sorted order breaks when a path hash moves, and a lookup by binary search misses it.
#[test]
fn a_match_by_one_identity_re_points_the_other() {
    let mut table = Table::empty();
    let a = Doc {
        path: [5; 16],
        dev: 1,
        ino: 50,
    };
    let id = table.make(&a, 10, &LIMITS).unwrap();
    // Another document, so there is an order to keep.
    table.make(&doc(9, 1, 90), 10, &LIMITS).unwrap();
    table.make(&doc(1, 1, 10), 10, &LIMITS).unwrap();
    // Moved to another path: the same inode finds the key, and the path hash follows.
    let moved = Doc {
        path: [7; 16],
        dev: 1,
        ino: 50,
    };
    assert!(!table.is_current(&moved));
    assert_eq!(table.make(&moved, 11, &LIMITS).unwrap(), id);
    assert_eq!((table.len(), table.is_current(&moved)), (3, true));
    assert!(
        table.with_key(&Doc { path: [7; 16], dev: 1, ino: 0 }, |found, _| found == id).unwrap(),
        "now found by its new path alone"
    );
    // Saved over: the same path under a new inode.
    let saved = Doc {
        path: [7; 16],
        dev: 1,
        ino: 51,
    };
    assert_eq!(table.make(&saved, 12, &LIMITS).unwrap(), id);
    assert_eq!(table.len(), 3);
    assert!(
        table
            .with_key(
                &Doc {
                    path: [3; 16],
                    dev: 1,
                    ino: 51
                },
                |found, _| found == id
            )
            .unwrap(),
        "now found by its new inode alone"
    );
    // A document with no inode doesn't wipe the inode it was known by.
    table.make(&Doc { path: [7; 16], dev: 0, ino: 0 }, 13, &LIMITS).unwrap();
    assert!(
        table
            .with_key(
                &Doc {
                    path: [3; 16],
                    dev: 1,
                    ino: 51
                },
                |found, _| found == id
            )
            .unwrap()
    );
    // And what was written reads back in order.
    let file = encode(&table, &lasting()).unwrap();
    assert_eq!(*decode(&file, &lasting(), &LIMITS).unwrap().body(), *table.body());
}

/// Failure (review round 2, B1): an entry past its time, not yet swept, reads as a key, is brought back by a use (`touch`) or a build (`make`), so a key that expired lives for ever by being looked at, and the text under it opens. It reads as none, a use changes nothing, and a build gives the document a new key with a new id.
#[test]
fn an_expired_entry_is_no_key_and_nothing_brings_it_back() {
    let mut table = Table::empty();
    let d = doc(4, 1, 4);
    let old = table.make(&d, 100, &LIMITS).unwrap();
    // 190 is past 100 + 90.
    assert!(table.with_live_key(&d, 190, &LIMITS, |_, _, _| ()).is_some(), "a key on its last day is read");
    assert!(table.with_live_key(&d, 191, &LIMITS, |_, _, _| ()).is_none(), "a key past its time was read");
    assert_eq!(table.made_of(&d, 191, &LIMITS), None);
    assert!(!table.touch(&d, 191, &LIMITS), "a use said an expired key changed");
    assert!(
        table.with_live_key(&d, 191, &LIMITS, |_, _, _| ()).is_none(),
        "a use brought an expired key back"
    );
    let new = table.make(&d, 191, &LIMITS).unwrap();
    assert_ne!(new, old, "a build kept the expired key");
    assert_eq!(table.len(), 1, "the expired entry was left beside the new one");
    assert!(table.with_live_key(&d, 191, &LIMITS, |_, _, _| ()).is_some());
}
