//! Hardened DocLang (`.dclg` / `.dclx`) parser and Typst-backed vector PDF compiler.

pub mod archive;
pub mod compile;
pub mod emit;
pub mod formula;
pub mod limits;
pub mod otsl;
pub mod world;
pub mod xml;

pub use compile::{CompileError, CompileResult, compile_bytes};
pub use limits::Limits;
