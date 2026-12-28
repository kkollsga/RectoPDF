//! **Where a save plan's objects go:** an appended update (`AppendSink`), or a rewrite's changes (`RewriteSink`),
//! both enforcing any caller output byte budget inline before streaming oversized payloads to disk.

use super::*;

/// **Where a plan's objects go:** an appended update, or a rewrite's changes. The plan is the same for both, so what a save copies, renumbers and drops is
/// one piece of code whichever writer takes it.
pub(super) trait Sink<'c> {
    fn allocate(&mut self) -> Result<ObjectId, SaveError>;
    fn put(&mut self, id: ObjectId, object: Object) -> Result<(), SaveError>;
    fn add(&mut self, object: Object) -> Result<ObjectId, SaveError>;
    /// A copied stream: `dict` as it's written, and `length` stored bytes of object `from` in `source`, copied as they are.
    fn put_stream(&mut self, id: ObjectId, dict: Dictionary, length: u64, source: &'c IndexedReader, from: ObjectId) -> Result<(), SaveError>;
    /// What this has taken so far: bytes appended, or about what a rewrite holds until it writes.
    fn taken(&self) -> u64;
    /// An update has to hold something; a rewrite doesn't.
    fn needs_something(&self) -> bool;
    /// Takes an object out of the file, with every reference to it: a file's highlight or its popup (`annotate`). Only a rewrite can.
    fn remove(&mut self, id: ObjectId) -> Result<(), SaveError>;
}

pub(super) struct AppendSink<'w, 'r, W: lopdf::AppendOutput> {
    pub(super) writer: &'w mut AppendWriter<'r, W>,
    pub(super) began: u64,
    pub(super) max_bytes: Option<u64>,
}

impl<W: lopdf::AppendOutput> AppendSink<'_, '_, W> {
    fn check_budget(&self, extra: u64) -> Result<(), SaveError> {
        if self.max_bytes.is_some_and(|limit| self.writer.position().saturating_add(extra) > limit) {
            return Err(SaveError::TooLarge);
        }
        Ok(())
    }
}

impl<'c, W: lopdf::AppendOutput> Sink<'c> for AppendSink<'_, '_, W> {
    fn allocate(&mut self) -> Result<ObjectId, SaveError> {
        self.writer.allocate().map_err(from_append)
    }
    fn put(&mut self, id: ObjectId, object: Object) -> Result<(), SaveError> {
        self.writer.write_object(id, &object).map(|_| ()).map_err(from_append)?;
        self.check_budget(0)
    }
    fn add(&mut self, object: Object) -> Result<ObjectId, SaveError> {
        let id = self.writer.add_object(&object).map(|written| written.id).map_err(from_append)?;
        self.check_budget(0)?;
        Ok(id)
    }
    fn put_stream(&mut self, id: ObjectId, dict: Dictionary, length: u64, source: &'c IndexedReader, from: ObjectId) -> Result<(), SaveError> {
        self.check_budget(length)?;
        let descriptor = source.resolve_stream_descriptor(from).map_err(|_| SaveError::Damaged)?;
        let mut bytes = EncodedRead(descriptor.open_plain_encoded().map_err(|_| SaveError::Damaged)?);
        self.writer.write_stream_from(id, &dict, length, &mut bytes).map(|_| ()).map_err(from_append)?;
        self.check_budget(0)
    }
    fn taken(&self) -> u64 {
        self.writer.position().saturating_sub(self.began)
    }
    fn needs_something(&self) -> bool {
        true
    }
    fn remove(&mut self, _id: ObjectId) -> Result<(), SaveError> {
        Err(SaveError::RewriteNotAllowed)
    }
}

/// A rewrite's changes, which it holds until it writes the file: what's held is counted, and a plan that would hold more than `cap` is refused.
pub(super) struct RewriteSink<'w, 'r, 'c> {
    pub(super) changes: &'w mut RewriteChanges<'r, 'c>,
    pub(super) held: u64,
    pub(super) cap: u64,
    pub(super) stream_bytes: u64,
    pub(super) output_limit: Option<u64>,
}

impl RewriteSink<'_, '_, '_> {
    fn hold(&mut self, object: &Object) -> Result<(), SaveError> {
        self.held = self.held.saturating_add(held_size(object, 0));
        if self.held > self.cap {
            return Err(SaveError::TooLarge);
        }
        if self.output_limit.is_some_and(|limit| self.held.saturating_add(self.stream_bytes) > limit) {
            return Err(SaveError::TooLarge);
        }
        Ok(())
    }
}

impl<'c> Sink<'c> for RewriteSink<'_, '_, 'c> {
    fn allocate(&mut self) -> Result<ObjectId, SaveError> {
        self.changes.allocate().map_err(from_rewrite)
    }
    fn put(&mut self, id: ObjectId, object: Object) -> Result<(), SaveError> {
        self.hold(&object)?;
        self.changes.write_object(id, object).map_err(from_rewrite)
    }
    fn add(&mut self, object: Object) -> Result<ObjectId, SaveError> {
        self.hold(&object)?;
        self.changes.add_object(object).map_err(from_rewrite)
    }
    fn put_stream(&mut self, id: ObjectId, dict: Dictionary, length: u64, source: &'c IndexedReader, from: ObjectId) -> Result<(), SaveError> {
        self.stream_bytes = self.stream_bytes.saturating_add(length);
        if self.output_limit.is_some_and(|limit| self.stream_bytes > limit) {
            return Err(SaveError::TooLarge);
        }
        self.hold(&Object::Dictionary(dict.clone()))?;
        // Opened only when the rewrite reaches it, and let go at its end, so a million copied streams hold no reader each until then.
        self.changes
            .write_stream_from(id, dict, length, LazyStream { source, id: from, open: None })
            .map_err(from_rewrite)
    }
    fn taken(&self) -> u64 {
        self.held
    }
    fn needs_something(&self) -> bool {
        false
    }
    // `clippy.toml` refuses `remove_object` because nothing reports a kept page still using what it removes. What's removed here is only ever an
    // annotation (`annotate::removable`: a highlight or its popup, never a page or the catalog), which no page's content can draw or name: only lists
    // and keys reach it, and the fork drops every one of those (second review of R4.3, S1).
    #[expect(clippy::disallowed_methods, reason = "a highlight or its popup, which no page's content uses: see above")]
    fn remove(&mut self, id: ObjectId) -> Result<(), SaveError> {
        self.changes.remove_object(id);
        Ok(())
    }
}

pub(super) fn finish_append_error(error: AppendError, copy_failed: Option<SaveError>) -> SaveError {
    match error {
        AppendError::OutputTooLarge { .. } => SaveError::TooLarge,
        other => copy_failed.unwrap_or_else(|| from_append(other)),
    }
}

pub(super) fn finish_rewrite_error(error: RewriteError, copy_failed: Option<SaveError>) -> SaveError {
    match error {
        RewriteError::OutputTooLarge { .. } => SaveError::TooLarge,
        other => copy_failed.unwrap_or_else(|| from_rewrite(other)),
    }
}

/// About what an object costs held in memory: a few dozen bytes for each value and its bytes. Only for a bound, so close is enough.
pub(super) fn held_size(object: &Object, depth: usize) -> u64 {
    const EACH: u64 = 32;
    if depth > 128 {
        return EACH;
    }
    match object {
        Object::String(bytes, _) | Object::Name(bytes) => EACH + bytes.len() as u64,
        Object::Array(items) => EACH + items.iter().map(|item| held_size(item, depth + 1)).sum::<u64>(),
        Object::Dictionary(dict) => {
            EACH + dict
                .iter()
                .map(|(key, value)| EACH + key.len() as u64 + held_size(value, depth + 1))
                .sum::<u64>()
        }
        Object::Stream(stream) => EACH + held_size(&Object::Dictionary(stream.dict.clone()), depth + 1) + stream.content.len() as u64,
        _ => EACH,
    }
}
