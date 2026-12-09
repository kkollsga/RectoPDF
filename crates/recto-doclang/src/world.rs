//! Zero-filesystem in-memory `typst::World` exposing only bundled Apache-2.0 fonts and `.dclx` assets.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::OnceLock;
use typst::diag::{FileError, FileResult};
use typst::foundations::{Bytes, Datetime, Duration};
use typst::syntax::{FileId, RootedPath, Source, VirtualPath, VirtualRoot};
use typst::text::{Font, FontBook};
use typst::utils::LazyHash;
use typst::{Library, LibraryExt, World};

struct SharedFonts {
    book: LazyHash<FontBook>,
    fonts: Vec<Font>,
    has_sans_headings: bool,
}

static SHARED_FONTS: OnceLock<SharedFonts> = OnceLock::new();
static SHARED_LIBRARY: OnceLock<LazyHash<Library>> = OnceLock::new();

fn shared_fonts() -> &'static SharedFonts {
    SHARED_FONTS.get_or_init(|| {
        let mut book = FontBook::new();
        let mut fonts = Vec::new();
        for data in typst_assets::fonts() {
            let bytes = Bytes::new(data);
            for font in Font::iter(bytes) {
                book.push(font.info().clone());
                fonts.push(font);
            }
        }
        // Optional read-only macOS sans-serif heading font (world-readable inside App Sandbox).
        let mut has_sans_headings = false;
        #[cfg(target_os = "macos")]
        {
            if let Ok(data) = std::fs::read("/System/Library/Fonts/HelveticaNeue.ttc") {
                let bytes = Bytes::new(data);
                let before = fonts.len();
                for font in Font::iter(bytes) {
                    book.push(font.info().clone());
                    fonts.push(font);
                }
                if fonts.len() > before {
                    has_sans_headings = true;
                }
            }
        }
        SharedFonts {
            book: LazyHash::new(book),
            fonts,
            has_sans_headings,
        }
    })
}

/// Returns whether a dedicated sans-serif heading font is available in the shared font book.
pub fn has_sans_headings() -> bool {
    shared_fonts().has_sans_headings
}

/// In-memory Typst `World` with zero filesystem access for documents or assets.
pub struct MemoryWorld<'a> {
    main_id: FileId,
    source: Source,
    assets: &'a BTreeMap<String, Vec<u8>>,
}

impl<'a> MemoryWorld<'a> {
    pub fn new(typst_source: String, assets: &'a BTreeMap<String, Vec<u8>>) -> Self {
        let vpath = VirtualPath::new("main.typ").expect("valid virtual path");
        let main_id = FileId::new(RootedPath::new(VirtualRoot::Project, vpath));
        let source = Source::new(main_id, typst_source);
        Self { main_id, source, assets }
    }
}

impl World for MemoryWorld<'_> {
    fn library(&self) -> &LazyHash<Library> {
        SHARED_LIBRARY.get_or_init(|| LazyHash::new(Library::default()))
    }

    fn book(&self) -> &LazyHash<FontBook> {
        &shared_fonts().book
    }

    fn main(&self) -> FileId {
        self.main_id
    }

    fn source(&self, id: FileId) -> FileResult<Source> {
        if id == self.main_id {
            Ok(self.source.clone())
        } else {
            Err(FileError::NotFound(PathBuf::from(id.vpath().get_without_slash())))
        }
    }

    fn file(&self, id: FileId) -> FileResult<Bytes> {
        if id == self.main_id {
            return Ok(Bytes::from_string(self.source.text().to_owned()));
        }
        let key = id.vpath().get_without_slash();
        if let Some(bytes) = self.assets.get(key) {
            Ok(Bytes::new(bytes.clone()))
        } else {
            Err(FileError::NotFound(PathBuf::from(key)))
        }
    }

    fn font(&self, index: usize) -> Option<Font> {
        shared_fonts().fonts.get(index).cloned()
    }

    fn today(&self, _offset: Option<Duration>) -> Option<Datetime> {
        // Deterministic compilation: no wall-clock dependency needed for DocLang rendering.
        None
    }
}
