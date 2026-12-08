//! Hard caps on untrusted `.dclg` / `.dclx` inputs and compiled PDF outputs (AGENTS rule 6).

/// Limits enforced on every untrusted DocLang input.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Maximum compressed input file bytes accepted (`.dclg` or `.dclx`).
    pub max_input_bytes: usize,
    /// Maximum XML document bytes (`document.xml` or standalone `.dclg`).
    pub max_xml_bytes: usize,
    /// Maximum ZIP entries in a `.dclx` archive.
    pub max_zip_entries: usize,
    /// Maximum uncompressed bytes for any single ZIP entry.
    pub max_zip_entry_bytes: usize,
    /// Maximum total uncompressed bytes extracted from a `.dclx` archive.
    pub max_zip_total_bytes: usize,
    /// Maximum inflation ratio (uncompressed / compressed) for deflated entries over 64 KiB.
    pub max_zip_ratio: usize,
    /// Maximum XML element nesting depth.
    pub max_xml_depth: usize,
    /// Maximum XML elements visited.
    pub max_xml_elements: usize,
    /// Maximum bytes in a single `<formula>` LaTeX expression.
    pub max_formula_bytes: usize,
    /// Maximum rows in a single OTSL table.
    pub max_table_rows: usize,
    /// Maximum columns in a single OTSL table.
    pub max_table_cols: usize,
    /// Maximum total cells in a single OTSL table.
    pub max_table_cells: usize,
    /// Maximum compiled PDF bytes returned.
    pub max_pdf_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_input_bytes: 128 * 1024 * 1024,
            max_xml_bytes: 32 * 1024 * 1024,
            max_zip_entries: 4_096,
            max_zip_entry_bytes: 32 * 1024 * 1024,
            max_zip_total_bytes: 128 * 1024 * 1024,
            max_zip_ratio: 100,
            max_xml_depth: 128,
            max_xml_elements: 200_000,
            max_formula_bytes: 16 * 1024,
            max_table_rows: 2_000,
            max_table_cols: 128,
            max_table_cells: 32_768,
            max_pdf_bytes: 128 * 1024 * 1024,
        }
    }
}
