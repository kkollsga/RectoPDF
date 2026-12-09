//! OTSL (Open Table Structure Language) parser into a resolved 2D cell grid with spans.
//!
//! OTSL cell tokens in DocLang 0.11:
//! - `<ched/>` column header cell
//! - `<rhed/>` row header cell
//! - `<corn/>` corner header cell
//! - `<srow/>` section row cell
//! - `<fcel/>` filled body cell
//! - `<ecel/>` empty body cell
//! - `<lcel/>` merge with cell to the left (extends colspan)
//! - `<ucel/>` merge with cell above (extends rowspan)
//! - `<xcel/>` 2D merge (extends both left and above)
//! - `<nl/>`   end of row

use crate::limits::Limits;
use crate::xml::Inline;

/// Semantic cell kind from OTSL.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CellKind {
    ColumnHeader,
    RowHeader,
    CornerHeader,
    SectionRow,
    Filled,
    Empty,
}

impl CellKind {
    pub fn is_header(self) -> bool {
        matches!(self, Self::ColumnHeader | Self::RowHeader | Self::CornerHeader | Self::SectionRow)
    }
}

/// Raw OTSL token emitted while parsing a `<table>` element.
#[derive(Clone, Debug)]
pub enum OtslToken {
    Cell { kind: CellKind, content: Vec<Inline> },
    MergeLeft,
    MergeUp,
    MergeBoth,
    NewLine,
}

/// One resolved cell in the 2D table grid.
#[derive(Clone, Debug)]
pub struct GridCell {
    pub row: usize,
    pub col: usize,
    pub rowspan: usize,
    pub colspan: usize,
    pub kind: CellKind,
    pub content: Vec<Inline>,
}

/// Resolved 2D table grid ready for Typst emission.
#[derive(Clone, Debug)]
pub struct TableGrid {
    pub cols: usize,
    pub rows: usize,
    /// Number of leading rows that consist entirely of header cells (for `table.header`).
    pub header_rows: usize,
    pub cells: Vec<GridCell>,
}

#[derive(Clone, Debug)]
enum RawSlot {
    Cell(CellKind, Vec<Inline>),
    MergeLeft,
    MergeUp,
    MergeBoth,
}

/// Resolves an OTSL token stream into a bounded, rectangular 2D `TableGrid`.
pub fn build_grid(tokens: &[OtslToken], limits: &Limits) -> TableGrid {
    let mut raw_rows = collect_raw_rows(tokens, limits);
    let rows = raw_rows.len();
    let cols = raw_rows.iter().map(Vec::len).max().unwrap_or(0);
    if rows == 0 || cols == 0 {
        return TableGrid {
            cols: 0,
            rows: 0,
            header_rows: 0,
            cells: Vec::new(),
        };
    }

    // Pad ragged rows to rectangular `cols` with empty cells.
    for r in &mut raw_rows {
        while r.len() < cols {
            r.push(RawSlot::Cell(CellKind::Empty, Vec::new()));
        }
    }

    let cells = resolve_grid_cells(&raw_rows, rows, cols, limits.max_table_cells);
    let header_rows = count_header_rows(&raw_rows, &cells, rows);

    TableGrid {
        cols,
        rows,
        header_rows,
        cells,
    }
}

fn collect_raw_rows(tokens: &[OtslToken], limits: &Limits) -> Vec<Vec<RawSlot>> {
    let mut raw_rows: Vec<Vec<RawSlot>> = Vec::new();
    let mut cur: Vec<RawSlot> = Vec::new();

    for tok in tokens {
        match tok {
            OtslToken::NewLine => {
                if !cur.is_empty() {
                    if raw_rows.len() < limits.max_table_rows {
                        raw_rows.push(std::mem::take(&mut cur));
                    } else {
                        cur.clear();
                        break;
                    }
                }
            }
            OtslToken::Cell { kind, content } if cur.len() < limits.max_table_cols => {
                cur.push(RawSlot::Cell(*kind, content.clone()));
            }
            OtslToken::MergeLeft if cur.len() < limits.max_table_cols => cur.push(RawSlot::MergeLeft),
            OtslToken::MergeUp if cur.len() < limits.max_table_cols => cur.push(RawSlot::MergeUp),
            OtslToken::MergeBoth if cur.len() < limits.max_table_cols => cur.push(RawSlot::MergeBoth),
            _ => {}
        }
    }
    if !cur.is_empty() && raw_rows.len() < limits.max_table_rows {
        raw_rows.push(cur);
    }
    raw_rows
}

fn push_cell(cells: &mut Vec<GridCell>, row: usize, col: usize, kind: CellKind, content: Vec<Inline>) -> usize {
    let idx = cells.len();
    cells.push(GridCell {
        row,
        col,
        rowspan: 1,
        colspan: 1,
        kind,
        content,
    });
    idx
}

fn resolve_grid_cells(raw_rows: &[Vec<RawSlot>], rows: usize, cols: usize, max_cells: usize) -> Vec<GridCell> {
    let mut owner: Vec<Vec<Option<usize>>> = vec![vec![None; cols]; rows];
    let mut cells: Vec<GridCell> = Vec::new();

    for r in 0..rows {
        for c in 0..cols {
            if cells.len() >= max_cells {
                break;
            }
            let idx = match &raw_rows[r][c] {
                RawSlot::Cell(kind, content) => push_cell(&mut cells, r, c, *kind, content.clone()),
                RawSlot::MergeLeft => {
                    if c > 0
                        && let Some(left_idx) = owner[r][c - 1]
                        && cells[left_idx].row == r
                    {
                        cells[left_idx].colspan = (c - cells[left_idx].col + 1).max(cells[left_idx].colspan);
                        left_idx
                    } else {
                        push_cell(&mut cells, r, c, CellKind::Empty, Vec::new())
                    }
                }
                RawSlot::MergeUp => {
                    if r > 0
                        && let Some(up_idx) = owner[r - 1][c]
                        && cells[up_idx].col == c
                    {
                        cells[up_idx].rowspan = (r - cells[up_idx].row + 1).max(cells[up_idx].rowspan);
                        up_idx
                    } else {
                        push_cell(&mut cells, r, c, CellKind::Empty, Vec::new())
                    }
                }
                RawSlot::MergeBoth => {
                    let resolved = (r > 0 && c > 0)
                        .then(|| match (owner[r - 1][c], owner[r][c - 1]) {
                            (Some(u), Some(l)) if u == l => Some(u),
                            (Some(u), _) => Some(u),
                            (_, Some(l)) => Some(l),
                            _ => None,
                        })
                        .flatten();
                    if let Some(id) = resolved {
                        let cell = &mut cells[id];
                        cell.rowspan = (r - cell.row + 1).max(cell.rowspan);
                        cell.colspan = (c - cell.col + 1).max(cell.colspan);
                        id
                    } else {
                        push_cell(&mut cells, r, c, CellKind::Empty, Vec::new())
                    }
                }
            };
            owner[r][c] = Some(idx);
        }
    }
    cells
}

fn count_header_rows(raw_rows: &[Vec<RawSlot>], cells: &[GridCell], rows: usize) -> usize {
    let mut header_rows = 0;
    for row in raw_rows.iter().take(rows) {
        let row_all_header = row.iter().all(|slot| match slot {
            RawSlot::Cell(k, _) => matches!(k, CellKind::ColumnHeader | CellKind::CornerHeader),
            RawSlot::MergeLeft | RawSlot::MergeUp | RawSlot::MergeBoth => true,
        });
        if row_all_header {
            header_rows += 1;
        } else {
            break;
        }
    }
    for cell in cells {
        if cell.row < header_rows && cell.row + cell.rowspan > header_rows {
            return 0;
        }
    }
    if header_rows >= rows { 0 } else { header_rows }
}
