//! **One seal for a document's speed copies** (the simpler removal, S5): generated contents and an idle tab's facts, each sealed under the key of the document it's about. Pure: no I/O, no thread. The files that keep the blobs are `generated.rs`'s and the record store's.
//!
//! ```text
//! "RDBLOB01" (8) | owner id (16) | nonce (12, fresh) | ciphertext | tag (16)
//!   key             = HKDF-SHA256(the document key's bytes, no salt, info = "recto document blob v1\0" | purpose)
//!   associated data = magic | owner id | purpose | bind
//! ```
//!
//! **What `bind` is for.** It fixes a blob to its place: the corpus key's 32 bytes for generated contents, the file's name for a sleep file. A blob copied under another document's or another tab's name doesn't open.
//!
//! **The owner is in the clear** so a sweep can say whose a blob is without a key ([`owner`]); it's a hint, and changing it only gets a blob thrown away. [`open`] compares it with the key's document before it derives anything.
//!
//! **A key with no document, or one bound to a corpus, seals and opens nothing here.** The derived key is overwritten once the cipher is made. The plain bytes are the caller's to overwrite after decoding.

use aes_gcm::aead::{AeadInOut, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce, Tag};
use hkdf::Hkdf;
use recto_platform::find_key::FindKey;
use sha2::Sha256;
use std::io;
use std::ops::Range;
use zeroize::Zeroize;

/// What a blob starts with.
pub const MAGIC: &[u8; 8] = b"RDBLOB01";
const OWNER_BYTES: usize = 16;
const NONCE_BYTES: usize = 12;
const TAG_BYTES: usize = 16;
/// What sealing adds to the plain bytes: the magic, the owner, the nonce and the tag.
pub const OVERHEAD: usize = MAGIC.len() + OWNER_BYTES + NONCE_BYTES + TAG_BYTES;
const BODY_AT: usize = MAGIC.len() + OWNER_BYTES + NONCE_BYTES;
const INFO: &[u8] = b"recto document blob v1\0";
const _: () = assert!(OVERHEAD == 52);

/// What a blob is for. A blob opens only for the purpose it was sealed for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    Contents,
    Sleep,
}

impl Purpose {
    fn bytes(self) -> &'static [u8] {
        match self {
            Self::Contents => b"contents\0",
            Self::Sleep => b"sleep\0",
        }
    }
}

/// It didn't open: another key, owner, purpose or bind, a changed byte, or bytes that aren't a blob.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unopened;

/// The cipher for a document's key and a purpose. `None` for a key with no document or one bound to a corpus.
fn cipher(key: &FindKey, purpose: Purpose) -> Option<Aes256Gcm> {
    key.document()?;
    if key.binding().is_some() {
        return None;
    }
    let mut okm = [0u8; 32];
    let hkdf = Hkdf::<Sha256>::new(None, key.bytes());
    // 32 bytes is far inside HKDF-SHA256's limit of 8,160.
    let _ = hkdf.expand_multi_info(&[INFO, purpose.bytes()], &mut okm);
    let cipher = Aes256Gcm::new(&okm.into());
    okm.zeroize();
    Some(cipher)
}

fn associated(owner: &[u8], purpose: Purpose, bind: &[u8]) -> Vec<u8> {
    let mut data = Vec::with_capacity(MAGIC.len() + owner.len() + purpose.bytes().len() + bind.len());
    data.extend_from_slice(MAGIC);
    data.extend_from_slice(owner);
    data.extend_from_slice(purpose.bytes());
    data.extend_from_slice(bind);
    data
}

/// Seals `plain` under the document's key.
///
/// # Errors
///
/// `InvalidInput` for a key with no document or a bound key; otherwise when the OS gives no randomness.
pub fn seal(key: &FindKey, purpose: Purpose, bind: &[u8], plain: &[u8]) -> io::Result<Vec<u8>> {
    let owner = key
        .document()
        .filter(|_| key.binding().is_none())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no document's key"))?;
    let cipher = cipher(key, purpose).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no document's key"))?;
    let mut out = Vec::with_capacity(plain.len() + OVERHEAD);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(owner);
    out.resize(BODY_AT, 0);
    out.extend_from_slice(plain);
    let (head, body) = out.split_at_mut(BODY_AT);
    let nonce_bytes = &mut head[MAGIC.len() + OWNER_BYTES..];
    let sealed = (|| {
        getrandom::fill(nonce_bytes).map_err(|_| io::Error::other("no randomness"))?;
        let nonce = Nonce::try_from(&*nonce_bytes).map_err(|_| io::Error::other("nonce"))?;
        cipher
            .encrypt_inout_detached(&nonce, &associated(owner, purpose, bind), body.into())
            .map_err(|_| io::Error::other("too large to seal"))
    })();
    match sealed {
        Ok(tag) => {
            out.extend_from_slice(&tag);
            Ok(out)
        }
        Err(error) => {
            out.zeroize();
            Err(error)
        }
    }
}

/// Opens in place, and says where the plain bytes are in `blob`. A blob that doesn't open is left as it was.
///
/// # Errors
///
/// [`Unopened`] for anything else: another key, owner, purpose or bind, a changed byte, a length under [`OVERHEAD`].
pub fn open(key: &FindKey, purpose: Purpose, bind: &[u8], blob: &mut [u8]) -> Result<Range<usize>, Unopened> {
    let owner = owner(blob).ok_or(Unopened)?;
    if key.document() != Some(&owner) {
        return Err(Unopened);
    }
    let cipher = cipher(key, purpose).ok_or(Unopened)?;
    let end = blob.len() - TAG_BYTES;
    let (head, tag) = blob.split_at_mut(end);
    let tag = Tag::try_from(&*tag).map_err(|_| Unopened)?;
    let (front, body) = head.split_at_mut(BODY_AT);
    let nonce = Nonce::try_from(&front[MAGIC.len() + OWNER_BYTES..]).map_err(|_| Unopened)?;
    cipher
        .decrypt_inout_detached(&nonce, &associated(&owner, purpose, bind), body.into(), &tag)
        .map_err(|_| Unopened)?;
    Ok(BODY_AT..end)
}

/// Whose a blob says it is, read without a key: a hint, as [`crate::seal::CorpusSeal::owner`] is. `None` for bytes that don't start with [`MAGIC`] or are under [`OVERHEAD`] long.
#[must_use]
pub fn owner(blob: &[u8]) -> Option<[u8; OWNER_BYTES]> {
    if blob.len() < OVERHEAD || !blob.starts_with(MAGIC) {
        return None;
    }
    blob[MAGIC.len()..MAGIC.len() + OWNER_BYTES].try_into().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc_key(session: u8, id: u8) -> FindKey {
        FindKey::for_document(&FindKey::for_tests(session), [id; 16], &[id.wrapping_add(7); 32]).unwrap()
    }

    /// Failure: a blob opens for another document's key, the other purpose, another bind, a session's key with no document, or after a byte was changed, so one document's copy is read as another's, or a changed file is believed. Seed: `bind` left out of the associated data.
    #[test]
    fn a_blob_opens_only_for_its_key_owner_purpose_and_bind() {
        let key = doc_key(1, 3);
        let blob = seal(&key, Purpose::Contents, b"bind-a", b"the plain line").unwrap();
        assert_eq!(blob.len(), b"the plain line".len() + OVERHEAD);
        assert_eq!(owner(&blob), Some([3; 16]));
        let mut ok = blob.clone();
        let at = open(&key, Purpose::Contents, b"bind-a", &mut ok).unwrap();
        assert_eq!(&ok[at], b"the plain line");
        for (what, other_key, purpose, bind) in [
            ("another document", doc_key(1, 4), Purpose::Contents, &b"bind-a"[..]),
            (
                "the same id, another key",
                FindKey::for_document(&FindKey::for_tests(1), [3; 16], &[99; 32]).unwrap(),
                Purpose::Contents,
                &b"bind-a"[..],
            ),
            ("another purpose", doc_key(1, 3), Purpose::Sleep, &b"bind-a"[..]),
            ("another bind", doc_key(1, 3), Purpose::Contents, &b"bind-b"[..]),
            ("no bind", doc_key(1, 3), Purpose::Contents, &b""[..]),
            ("a session's key", FindKey::for_tests(1), Purpose::Contents, &b"bind-a"[..]),
        ] {
            assert_eq!(open(&other_key, purpose, bind, &mut blob.clone()), Err(Unopened), "{what}");
        }
        for at in 0..blob.len() {
            let mut changed = blob.clone();
            changed[at] ^= 1;
            assert_eq!(open(&key, Purpose::Contents, b"bind-a", &mut changed), Err(Unopened), "byte {at} changed");
        }
        for len in 0..OVERHEAD {
            assert_eq!(
                open(&key, Purpose::Contents, b"bind-a", &mut blob.clone()[..len]),
                Err(Unopened),
                "length {len}"
            );
        }
        assert_eq!(owner(&blob[..OVERHEAD - 1]), None);
        assert_eq!(owner(b"RDBLOB00................................................"), None);
        let mut empty = seal(&key, Purpose::Sleep, b"", b"").unwrap();
        assert_eq!(open(&key, Purpose::Sleep, b"", &mut empty), Ok(BODY_AT..BODY_AT));
    }

    /// Failure: a key that belongs to no document, or is bound to one corpus (the helper's), seals a speed copy that nothing can later be said to own. Seed: the document check removed.
    #[test]
    fn a_key_with_no_document_or_bound_seals_nothing() {
        let session = FindKey::for_tests(1);
        let refused = seal(&session, Purpose::Contents, b"", b"x").unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::InvalidInput);
        let bound = FindKey::bound(&[5; 32], recto_platform::find_key::Source::Memory, [6; 32], Some([3; 16]));
        assert_eq!(seal(&bound, Purpose::Sleep, b"", b"x").unwrap_err().kind(), io::ErrorKind::InvalidInput);
        let blob = seal(&doc_key(1, 3), Purpose::Sleep, b"", b"x").unwrap();
        assert_eq!(open(&bound, Purpose::Sleep, b"", &mut blob.clone()), Err(Unopened));
    }
}
