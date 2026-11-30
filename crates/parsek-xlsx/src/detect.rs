//! Table layout detection: header row, columns, data region, column kinds.
//!
//! # Header row, in order of trust
//!
//! 1. **An Excel table** (`ListObject`) on the sheet: its `ref` gives the
//!    header row, the exact columns and the extent of the data. With
//!    several tables the topmost (then leftmost) one is used; tables
//!    without a header row are ignored.
//! 2. **A sheet-level auto-filter**: its top row is the header row and its
//!    columns are the candidate columns.
//! 3. **The heuristic** of [`choose_header`] over the first
//!    [`HEAD_ROWS`] non-empty rows.
//!
//! The auto-filter is stored *after* the cell data in the worksheet XML, so
//! a single streaming pass cannot know it up front: the pass runs with the
//! table or the heuristic, and only when the sheet turns out to have an
//! auto-filter that disagrees with the heuristic is the sheet read a second
//! time with the filter's header.
//!
//! # Records, fill rows and obstructions
//!
//! Whether a cell may be written is decided by one predicate,
//! [`Cell::is_occupied`], shared with the writer: a cell holding a value or a
//! formula is occupied; a styled empty cell is free.
//!
//! A row is a **record** when it has at least one *constant* cell (a value
//! not computed from other cells, see [`Cell::is_constant`]) in the table's
//! column span. Rows that hold only formulas — a total column pre-filled
//! down an empty template, a running balance — are **fill rows**: appends
//! fill them in place and keep their formulas. Rows that only carry
//! formatting are fill rows too; the first one below the header is the
//! *template row* that supplies styles when there are no records.
//!
//! An **obstruction** is anything new rows cannot be written over:
//!
//! * In an **Excel table** the data is bounded by the table's `ref` (minus
//!   its totals row). Occupied cells in the table's columns below it limit
//!   how many rows fit; content directly below the table (or directly below
//!   its totals row) leaves no room at all.
//! * On a **plain sheet** the data ends at the last record; blank rows are
//!   tolerated only if records resume within [`MAX_GAP`] rows. Records after
//!   a longer gap, totals/footer rows ([`is_footer`]), sparse notes after a
//!   blank row ([`sparse_after_gap`]), formula rows in non-computed columns
//!   and merged ranges below the data are *trailing content*: rows cannot be
//!   inserted above them without rewriting references, so appends are
//!   refused.
//!
//! When unsure, detection reports an obstruction rather than risk writing
//! to a questionable place. [`Table::blocked_by`] is the row that leaves no
//! room for even one new row.

use std::collections::VecDeque;

use crate::cellref::{CellRef, MAX_ROWS, Range};
use crate::date::Date;
use crate::error::Error;
use crate::formula::aggregates_above;
use crate::listobject::ListObject;
use crate::model::{Column, ColumnKind, Table};
use crate::numfmt::FormatClass;
use crate::sheet::{Cell, FormulaText, Row, SheetMeta, Value};
use crate::styles::Styles;
use crate::xml::Ns;

/// Non-empty rows examined by the header heuristic.
pub(crate) const HEAD_ROWS: usize = 50;
/// Longest run of blank rows tolerated inside the data.
pub(crate) const MAX_GAP: u32 = 2;
/// Recent records kept for kinds, samples, styles and footer detection.
const TAIL_ROWS: usize = 64;
/// Data cells per column considered for the kind vote.
const KIND_VOTES: usize = 50;
/// Distinct sample values reported per column.
const SAMPLES: usize = 5;
/// Characters a text sample is cut to.
const SAMPLE_CHARS: usize = 80;
/// Blank (unoccupied) rows buffered while the header is undecided.
const MAX_BUFFERED_BLANK_ROWS: usize = 256;
/// Distinct shapes of fill rows remembered; more is treated as an
/// obstruction (refuse when unsure).
const MAX_FILL_SHAPES: usize = 64;
/// Most footer rows recognised under the data.
const MAX_FOOTER_ROWS: usize = 5;

/// Words and phrases that start a totals label, after lower-casing and
/// folding diacritics. A label matches when it begins with one of them as a
/// whole word ("Total EUR", "Summe netto", "Grand total:").
const TOTAL_LABELS: [&str; 29] = [
    "total",
    "totals",
    "subtotal",
    "sub total",
    "sub-total",
    "grand total",
    "sum",
    "sums",
    "summe",
    "zwischensumme",
    "gesamt",
    "gesamtsumme",
    "gesamtbetrag",
    "endsumme",
    "toplam",
    "genel toplam",
    "ara toplam",
    "totaal",
    "totale",
    "somme",
    "suma",
    "totalt",
    "summa",
    "yhteensa",
    "razem",
    "celkem",
    "osszesen",
    "итого",
    "всего",
];

/// A header row fixed in advance (by an Excel table or an auto-filter).
#[derive(Clone, Debug)]
pub(crate) struct FixedHeader {
    pub(crate) row: u32,
    pub(crate) first_col: u32,
    pub(crate) last_col: u32,
    /// Column names from an Excel table, used for empty header cells.
    pub(crate) names: Vec<String>,
}

/// The extent of an Excel table's data, which bounds the data region.
#[derive(Clone, Copy, Debug)]
pub(crate) struct TableBounds {
    /// Last row of the table's data (the table's last row, or the row above
    /// its totals row).
    pub(crate) data_end: u32,
    /// The totals row, if shown.
    pub(crate) totals: Option<u32>,
}

/// What the append writer needs besides the public [`Table`].
#[derive(Clone, Debug)]
pub(crate) struct Layout {
    /// First and last column of the table's header range.
    pub(crate) span: (u32, u32),
    /// Per table column: the style new cells inherit.
    pub(crate) styles: Vec<Option<u32>>,
    /// Row-level style and custom height copied to new rows.
    pub(crate) row_style: Option<u32>,
    pub(crate) row_height: Option<String>,
    /// Per table column: the formula to replicate (computed columns).
    pub(crate) formulas: Vec<Option<SourceFormula>>,
    /// The Excel table the header came from, if any.
    pub(crate) list_object: Option<ListObject>,
    /// Whether the totals row's own formulas allow moving it (no same-sheet
    /// A1 row references, no shared formulas).
    pub(crate) totals_movable: bool,
    /// How many rows fit before an obstruction (`None`: no limit), and the
    /// obstructing row.
    pub(crate) room: Option<(u32, u32)>,
    pub(crate) dimension: Option<Range>,
    pub(crate) auto_filter: Option<Range>,
    pub(crate) has_formulas: bool,
    pub(crate) namespace: Ns,
}

/// A formula to fill into new rows, as written in `row`.
#[derive(Clone, Debug)]
pub(crate) struct SourceFormula {
    pub(crate) text: String,
    pub(crate) row: u32,
    pub(crate) array: bool,
    pub(crate) cell_metadata: Option<String>,
}

/// Detection result.
#[derive(Clone, Debug)]
pub(crate) struct Detected {
    pub(crate) table: Table,
    pub(crate) layout: Layout,
}

/// Inputs shared by every pass.
pub(crate) struct Context<'a> {
    pub(crate) sheet: &'a str,
    pub(crate) styles: &'a Styles,
    pub(crate) date1904: bool,
}

/// The streaming state machine fed with every row of one pass.
pub(crate) struct Detector<'a> {
    ctx: &'a Context<'a>,
    fixed: Option<FixedHeader>,
    bounds: Option<TableBounds>,
    /// Rows buffered while the heuristic header is undecided.
    head: Vec<Row>,
    head_occupied: usize,
    blank_buffered: usize,
    region: Option<Region>,
    /// Header undecidable from the head rows.
    no_header: bool,
    any_occupied: bool,
}

/// The cells of a fill row that matter for obstruction: (column, computed).
type FillShape = Vec<(u32, bool)>;

/// Running state below a known header.
struct Region {
    header_row: u32,
    /// Header cells, captured when the header row streams by.
    header: Option<Row>,
    span: (u32, u32),
    bounds: Option<TableBounds>,
    last_record: Option<u32>,
    records: u32,
    tail: VecDeque<Row>,
    template: Option<Row>,
    /// Occupied fill rows since the last record, by shape: first row seen.
    fills: Vec<(FillShape, u32)>,
    /// A row whose fill shape could not be remembered.
    fill_overflow: Option<u32>,
    /// First obstructing row found while streaming.
    obstruction: Option<u32>,
    totals: Option<Row>,
}

impl<'a> Detector<'a> {
    pub(crate) fn new(
        ctx: &'a Context<'a>,
        fixed: Option<FixedHeader>,
        bounds: Option<TableBounds>,
    ) -> Detector<'a> {
        let region = fixed.as_ref().map(|f| Region::new(f.row, (f.first_col, f.last_col), bounds));
        Detector {
            ctx,
            fixed,
            bounds,
            head: Vec::new(),
            head_occupied: 0,
            blank_buffered: 0,
            region,
            no_header: false,
            any_occupied: false,
        }
    }

    /// Feeds the next row of the sheet.
    pub(crate) fn feed(&mut self, row: Row) {
        let occupied = row.cells.iter().any(Cell::is_occupied);
        self.any_occupied |= occupied;
        if let Some(region) = self.region.as_mut() {
            region.feed(row);
            return;
        }
        if self.no_header {
            return;
        }
        if occupied {
            self.head_occupied += 1;
        } else if self.blank_buffered < MAX_BUFFERED_BLANK_ROWS {
            self.blank_buffered += 1;
        } else {
            return;
        }
        self.head.push(row);
        if self.head_occupied >= HEAD_ROWS {
            self.decide();
        }
    }

    /// Chooses the heuristic header from the buffered rows and replays them.
    fn decide(&mut self) {
        let head = std::mem::take(&mut self.head);
        match choose_header(&head) {
            Some(index) => {
                let header = &head[index];
                let (first, last) = occupied_span(header).unwrap_or((0, 0));
                let mut region = Region::new(header.r, (first, last), self.bounds);
                for row in head {
                    region.feed(row);
                }
                self.region = Some(region);
            }
            None => self.no_header = true,
        }
    }

    /// Completes the pass.
    pub(crate) fn finish(
        mut self,
        meta: &SheetMeta,
        list_object: Option<ListObject>,
    ) -> Result<Detected, Error> {
        if self.region.is_none() && !self.no_header {
            self.decide();
        }
        let Some(region) = self.region.take() else {
            return Err(if self.any_occupied { Error::NoHeaderRow } else { Error::EmptySheet });
        };
        Ok(region.finish(self.ctx, self.fixed.as_ref(), meta, list_object))
    }

    /// The header row this pass settled on, if any.
    pub(crate) fn header_row(&self) -> Option<u32> {
        self.region.as_ref().map(|r| r.header_row)
    }

    pub(crate) fn any_occupied(&self) -> bool {
        self.any_occupied
    }
}

/// First and last column of a row's occupied cells.
fn occupied_span(row: &Row) -> Option<(u32, u32)> {
    let first = row.cells.iter().find(|c| c.is_occupied())?.col;
    let last = row.cells.iter().rev().find(|c| c.is_occupied()).map_or(first, |c| c.col);
    Some((first, last))
}

fn note(slot: &mut Option<u32>, row: u32) {
    *slot = Some(slot.map_or(row, |r| r.min(row)));
}

impl Region {
    fn new(header_row: u32, span: (u32, u32), bounds: Option<TableBounds>) -> Region {
        Region {
            header_row,
            header: None,
            span,
            bounds,
            last_record: None,
            records: 0,
            tail: VecDeque::with_capacity(TAIL_ROWS),
            template: None,
            fills: Vec::new(),
            fill_overflow: None,
            obstruction: None,
            totals: None,
        }
    }

    fn feed(&mut self, mut row: Row) {
        if row.r < self.header_row {
            return;
        }
        let span = self.span;
        row.cells.retain(|c| (span.0..=span.1).contains(&c.col));
        if row.r == self.header_row {
            self.header = Some(row);
            return;
        }
        if let Some(bounds) = self.bounds {
            if bounds.totals == Some(row.r) {
                self.totals = Some(row);
                return;
            }
            if row.r > bounds.totals.unwrap_or(bounds.data_end) {
                // Below the table: anything occupied in its columns limits
                // how far it can grow.
                if row.cells.iter().any(Cell::is_occupied) {
                    note(&mut self.obstruction, row.r);
                }
                return;
            }
        } else if self.obstruction.is_some() {
            return;
        }
        if row.cells.iter().any(Cell::is_constant) {
            let previous = self.last_record.unwrap_or(self.header_row);
            if self.bounds.is_none() && row.r - previous - 1 > MAX_GAP {
                self.obstruction = Some(row.r);
                return;
            }
            self.last_record = Some(row.r);
            self.records += 1;
            self.fills.clear();
            self.fill_overflow = None;
            if self.tail.len() == TAIL_ROWS {
                self.tail.pop_front();
            }
            self.tail.push_back(row);
        } else if !row.cells.is_empty() {
            if row.cells.iter().any(Cell::is_occupied) {
                let shape: FillShape = row
                    .cells
                    .iter()
                    .filter(|c| c.is_occupied())
                    .map(|c| (c.col, c.is_computed()))
                    .collect();
                if !self.fills.iter().any(|(s, _)| *s == shape) {
                    if self.fills.len() < MAX_FILL_SHAPES {
                        self.fills.push((shape, row.r));
                    } else if self.fill_overflow.is_none() {
                        self.fill_overflow = Some(row.r);
                    }
                }
            }
            if self.template.is_none() && self.last_record.is_none() {
                self.template = Some(row);
            }
        }
    }

    #[allow(clippy::too_many_lines, reason = "one linear summary of the pass")]
    fn finish(
        mut self,
        ctx: &Context<'_>,
        fixed: Option<&FixedHeader>,
        meta: &SheetMeta,
        list_object: Option<ListObject>,
    ) -> Detected {
        // Columns from the header cells.
        let header = self.header.take().unwrap_or_default();
        let mut columns: Vec<u32> = Vec::new();
        let mut headers: Vec<String> = Vec::new();
        for col in self.span.0..=self.span.1 {
            let cell_text =
                header.cell(col).map(|c| canonical_header(&c.value)).unwrap_or_default();
            let text = if cell_text.is_empty() {
                fixed
                    .and_then(|f| f.names.get((col - f.first_col) as usize))
                    .map(|name| collapse_whitespace(name))
                    .unwrap_or_default()
            } else {
                cell_text
            };
            if !text.is_empty() {
                columns.push(col);
                headers.push(text);
            }
        }

        // Footers and notes at the bottom of the records (a table's own
        // totals row is already set apart).
        let footer_start = if self.totals.is_none() {
            footer_start(&self.tail, meta, &columns, self.bounds.is_none())
        } else {
            None
        };
        let mut trailing = None;
        if let Some(start) = footer_start {
            note(&mut trailing, self.tail[start].r);
            let removed = u32::try_from(self.tail.len() - start).unwrap_or(0);
            self.records -= removed;
            self.tail.truncate(start);
        }
        let data: Vec<&Row> = self.tail.iter().collect();
        let next_row = data.last().map_or(self.header_row + 1, |r| r.r + 1);

        // Kinds, styles and formulas per column.
        let template = self.template.as_ref().filter(|t| t.r > self.header_row);
        let mut kinds = Vec::with_capacity(columns.len());
        let mut styles = Vec::with_capacity(columns.len());
        let mut formulas = Vec::with_capacity(columns.len());
        let mut samples = Vec::with_capacity(columns.len());
        for &col in &columns {
            let recent: Vec<(&Row, &Cell)> = data
                .iter()
                .rev()
                .filter_map(|row| row.cell(col).map(|cell| (*row, cell)))
                .collect();
            let mut kind = vote(ctx, recent.iter().map(|(_, c)| *c))
                .or_else(|| template.and_then(|t| t.cell(col)).and_then(|c| cell_hint(ctx, c)))
                .or_else(|| class_kind(ctx.styles.class(meta.column_style(col))))
                .unwrap_or(ColumnKind::Any);
            samples.push(collect_samples(ctx, recent.iter().map(|(_, c)| *c)));
            let style = match recent.first() {
                Some((_, cell)) => cell.style,
                None => data
                    .last()
                    .and_then(|r| r.style)
                    .or_else(|| template.and_then(|t| t.cell(col)).and_then(|c| c.style))
                    .or_else(|| meta.column_style(col)),
            };
            styles.push(style);
            let source =
                recent.iter().find(|(_, c)| c.is_computed()).map(|(r, c)| (*r, *c)).or_else(|| {
                    template.and_then(|t| t.cell(col).filter(|c| c.is_computed()).map(|c| (t, c)))
                });
            let formula = source.and_then(|(row, cell)| {
                let formula = cell.formula.as_ref()?;
                Some(SourceFormula {
                    text: meta.formula_text(formula, col, row.r)?,
                    row: row.r,
                    array: formula.array,
                    cell_metadata: formula.cell_metadata.clone(),
                })
            });
            let formula = if kind == ColumnKind::Computed {
                formula
            } else if kind == ColumnKind::Any && data.is_empty() {
                // A table's calculated column with no rows yet.
                let calculated = calculated_formula(list_object.as_ref(), col, self.header_row);
                if calculated.is_some() {
                    kind = ColumnKind::Computed;
                }
                calculated
            } else {
                None
            };
            if kind == ColumnKind::Computed && formula.is_none() {
                kind = ColumnKind::Any;
            }
            kinds.push(kind);
            formulas.push(formula);
        }

        // Fill rows after the last record obstruct where they hold anything
        // but formulas in computed columns.
        let mut obstruction = self.obstruction;
        for (shape, row) in &self.fills {
            let obstructs = shape.iter().any(|&(col, computed)| {
                columns
                    .iter()
                    .position(|&c| c == col)
                    .is_none_or(|i| kinds[i] != ColumnKind::Computed || !computed)
            });
            if obstructs {
                note(&mut obstruction, *row);
            }
        }
        if let Some(row) = self.fill_overflow {
            note(&mut obstruction, row);
        }
        // Merged ranges where new rows (or a moved totals row) would go.
        let below = Range {
            first: CellRef { col: self.span.0, row: next_row },
            last: CellRef { col: self.span.1, row: MAX_ROWS },
        };
        for merge in meta.merges.iter().filter(|m| m.intersects(&below)) {
            note(&mut obstruction, merge.first.row.max(next_row));
        }

        // Room: how many rows fit before the first obstruction. A totals row
        // needs one free row below the new rows.
        let totals_row = self.totals.as_ref().map(|t| t.r);
        let room = match (self.bounds, obstruction) {
            (Some(_), Some(row)) => {
                let reserve = u32::from(totals_row.is_some_and(|t| row > t));
                Some((row.saturating_sub(next_row).saturating_sub(reserve), row))
            }
            _ => None,
        };
        if self.bounds.is_none() {
            // Plain sheets: any obstruction below the data is trailing content.
            if let Some(row) = obstruction {
                note(&mut trailing, row);
            }
        } else if let Some((0, row)) = room {
            note(&mut trailing, row);
        }

        let row_style = data.last().and_then(|r| r.style);
        let row_height = data.last().and_then(|r| r.height.clone());
        let totals_movable = self.totals.as_ref().is_none_or(totals_row_movable);
        let table = Table {
            sheet: ctx.sheet.to_owned(),
            header_row: self.header_row,
            columns: columns
                .iter()
                .zip(headers)
                .zip(kinds)
                .zip(samples)
                .map(|(((&index, header), kind), samples)| Column { index, header, kind, samples })
                .collect(),
            records: self.records,
            next_row,
            blocked_by: trailing,
        };
        let layout = Layout {
            span: self.span,
            styles,
            row_style,
            row_height,
            formulas,
            list_object,
            totals_movable,
            room,
            dimension: meta.dimension,
            auto_filter: meta.auto_filter,
            has_formulas: meta.has_formulas,
            namespace: meta.namespace.unwrap_or(Ns::Main),
        };
        Detected { table, layout }
    }
}

/// A table column's `calculatedColumnFormula`, treated as written in the
/// first data row.
fn calculated_formula(
    list: Option<&ListObject>,
    col: u32,
    header_row: u32,
) -> Option<SourceFormula> {
    let list = list?;
    let index = col.checked_sub(list.range.first.col)? as usize;
    let text = list.columns.get(index)?.calculated.clone()?;
    Some(SourceFormula { text, row: header_row + 1, array: false, cell_metadata: None })
}

/// The totals row of an Excel table can move down only if its formulas
/// cannot depend on its position: no same-sheet A1 references with a row,
/// no shared formulas.
fn totals_row_movable(row: &Row) -> bool {
    row.cells.iter().filter_map(|c| c.formula.as_ref()).all(|f| match &f.text {
        FormulaText::Own(text) => {
            crate::formula::references(text).iter().all(|r| r.qualified || !r.has_row)
        }
        FormulaText::Shared(_) => false,
    })
}

/// Picks the header row among the first rows of a sheet; returns its index
/// in `rows`.
///
/// A row is a *candidate* when every occupied cell holds non-empty text, it
/// has at least two such cells, and more than half of its texts are
/// distinct. Rows are examined top-down; the first row holding a non-text
/// value (a number, date, boolean, …) *after* a candidate has been seen is
/// where the data starts (non-text rows before any candidate, such as a
/// "Generated on" date in a title block, are skipped).
///
/// The header is the candidate nearest above the first data row whose
/// columns cover that row's columns — so a wide all-text title block
/// ("Client | ACME | Project | Alpha") above the real header loses to it.
/// When no candidate covers the data, or the sheet has no data-looking row
/// yet, the widest candidate wins (the topmost on a tie, so all-text tables
/// pick their header and not a data row). Single-cell title rows are never
/// candidates.
///
/// Fallback for one-column sheets: if no row qualifies, the first occupied
/// row is the header when it is a single text cell and every other occupied
/// cell is in the same column.
pub(crate) fn choose_header(rows: &[Row]) -> Option<usize> {
    // (index, width, first column, last column)
    let mut candidates: Vec<(usize, usize, u32, u32)> = Vec::new();
    let mut first_data: Option<(u32, u32)> = None;
    for (index, row) in rows.iter().enumerate() {
        let Some((first, last)) = occupied_span(row) else { continue };
        let texts: Option<Vec<String>> = row
            .cells
            .iter()
            .filter(|c| c.is_occupied())
            .map(|c| match &c.value {
                Value::Text(t) if !t.trim().is_empty() => Some(collapse_whitespace(t)),
                _ => None,
            })
            .collect();
        let Some(texts) = texts else {
            if !candidates.is_empty() {
                first_data = Some((first, last));
                break;
            }
            continue;
        };
        let mut distinct = texts.clone();
        distinct.sort_unstable();
        distinct.dedup();
        let n = texts.len();
        if n >= 2 && distinct.len() * 2 > n {
            candidates.push((index, n, first, last));
        }
    }
    let covering = first_data.and_then(|(first, last)| {
        candidates.iter().rev().find(|c| c.2 <= first && c.3 >= last).map(|c| c.0)
    });
    let widest = candidates
        .iter()
        .fold(None::<(usize, usize)>, |best, c| match best {
            Some((_, width)) if width >= c.1 => best,
            _ => Some((c.0, c.1)),
        })
        .map(|(index, _)| index);
    covering.or(widest).or_else(|| single_column_header(rows))
}

fn single_column_header(rows: &[Row]) -> Option<usize> {
    let (index, first) =
        rows.iter().enumerate().find(|(_, r)| r.cells.iter().any(Cell::is_occupied))?;
    let mut occupied = first.cells.iter().filter(|c| c.is_occupied());
    let cell = occupied.next()?;
    if occupied.next().is_some() || !matches!(&cell.value, Value::Text(t) if !t.trim().is_empty()) {
        return None;
    }
    let same_column = rows[index + 1..]
        .iter()
        .flat_map(|r| r.cells.iter().filter(|c| c.is_occupied()))
        .all(|c| c.col == cell.col);
    same_column.then_some(index)
}

/// Index in `tail` where trailing footers and notes start, if any: totals
/// rows at the bottom ([`is_footer`]) and, on plain sheets, a sparse row
/// after a blank row ([`sparse_after_gap`]).
fn footer_start(
    tail: &VecDeque<Row>,
    meta: &SheetMeta,
    columns: &[u32],
    plain_sheet: bool,
) -> Option<usize> {
    let mut start = None;
    let mut index = tail.len();
    while index > 0 && tail.len() - index < MAX_FOOTER_ROWS {
        let previous = index.checked_sub(2).and_then(|i| tail.get(i));
        if !is_footer(&tail[index - 1], previous, meta, columns) {
            break;
        }
        index -= 1;
        start = Some(index);
    }
    if plain_sheet {
        let lowest = tail.len().saturating_sub(MAX_FOOTER_ROWS).max(1);
        for i in lowest..tail.len() {
            if start.is_some_and(|s| s <= i) {
                break;
            }
            if sparse_after_gap(tail, i) {
                start = Some(i);
                break;
            }
        }
    }
    start
}

/// Number of occupied cells in a row (within the span it was cut to).
fn filled(row: &Row) -> usize {
    row.cells.iter().filter(|c| c.is_occupied()).count()
}

/// Whether `tail[index]` follows a blank row and is much sparser than the
/// records above it: at most 2 filled cells where records typically (by the
/// median) fill at least 3. Such a row is a note or a footnote, not a record.
fn sparse_after_gap(tail: &VecDeque<Row>, index: usize) -> bool {
    let (Some(row), Some(previous)) =
        (tail.get(index), index.checked_sub(1).and_then(|i| tail.get(i)))
    else {
        return false;
    };
    if row.r - previous.r < 2 {
        return false;
    }
    let mut counts: Vec<usize> = tail.iter().take(index).map(filled).collect();
    counts.sort_unstable();
    let typical = counts.get(counts.len() / 2).copied().unwrap_or(0);
    typical >= 3 && filled(row) <= 2
}

/// Whether `row` is a totals/footer row rather than data: its first
/// occupied cell starts with a totals label ([`is_total_label`]), or it has
/// a formula aggregating a block of rows above it that is not simply the
/// previous row's formula filled down.
pub(crate) fn is_footer(
    row: &Row,
    previous: Option<&Row>,
    meta: &SheetMeta,
    columns: &[u32],
) -> bool {
    let first = row.cells.iter().find(|c| c.is_occupied());
    if let Some(Cell { value: Value::Text(label), formula: None, .. }) = first
        && is_total_label(label)
    {
        return true;
    }
    row.cells.iter().filter(|c| columns.contains(&c.col)).any(|cell| {
        let Some(formula) = &cell.formula else { return false };
        let Some(text) = meta.formula_text(formula, cell.col, row.r) else { return false };
        if !aggregates_above(&text, row.r) {
            return false;
        }
        // The same formula filled down from the previous row is a computed
        // column (a moving sum), not a footer.
        let filled_down = previous
            .and_then(|p| p.cell(cell.col).map(|c| (p.r, c)))
            .and_then(|(r, c)| Some((r, meta.formula_text(c.formula.as_ref()?, cell.col, r)?)))
            .is_some_and(|(r, previous_text)| {
                let shift =
                    crate::formula::Shift { rows: i64::from(row.r) - i64::from(r), cols: 0 };
                crate::formula::shift(&previous_text, shift) == text
            });
        !filled_down
    })
}

/// Whether a text starts with a totals word or phrase as a whole word,
/// ignoring case, diacritics and surrounding whitespace: "Total EUR",
/// "Grand total:", "Summe netto", "TOPLAM" — but not "Totally" or "Summer".
pub(crate) fn is_total_label(text: &str) -> bool {
    let folded: String =
        collapse_whitespace(text).to_lowercase().chars().map(fold_diacritic).collect();
    TOTAL_LABELS.iter().any(|label| {
        folded.strip_prefix(label).is_some_and(|rest| !rest.starts_with(char::is_alphanumeric))
    })
}

fn fold_diacritic(c: char) -> char {
    match c {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ą' => 'a',
        'ç' | 'ć' | 'č' => 'c',
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ę' | 'ě' => 'e',
        'ì' | 'í' | 'î' | 'ï' | 'ı' | 'ī' => 'i',
        'ñ' | 'ń' | 'ň' => 'n',
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ő' | 'ō' => 'o',
        'ù' | 'ú' | 'û' | 'ü' | 'ů' | 'ű' | 'ū' => 'u',
        'ý' | 'ÿ' => 'y',
        'ğ' => 'g',
        'ş' | 'ś' | 'š' => 's',
        'ž' | 'ź' | 'ż' => 'z',
        'ł' => 'l',
        'ř' => 'r',
        _ => c,
    }
}

/// The kind a column's recent cells vote for: the most frequent, ties
/// going to the kind of the most recent cell among the tied ones.
fn vote<'c>(ctx: &Context<'_>, cells: impl Iterator<Item = &'c Cell>) -> Option<ColumnKind> {
    let mut tally: Vec<(ColumnKind, usize, usize)> = Vec::new();
    for (age, cell) in cells.filter(|c| c.is_occupied()).take(KIND_VOTES).enumerate() {
        let Some(kind) = cell_kind(ctx, cell) else { continue };
        match tally.iter_mut().find(|(k, ..)| *k == kind) {
            Some(entry) => entry.1 += 1,
            None => tally.push((kind, 1, age)),
        }
    }
    tally.into_iter().max_by(|a, b| a.1.cmp(&b.1).then(b.2.cmp(&a.2))).map(|(kind, ..)| kind)
}

/// The kind one cell votes for. Constant-expression formulas vote by their
/// cached value. Numbers shown as a time of day or a duration vote `Any`:
/// there is no time column kind, and such values are written as given.
fn cell_kind(ctx: &Context<'_>, cell: &Cell) -> Option<ColumnKind> {
    if cell.is_computed() {
        return Some(ColumnKind::Computed);
    }
    Some(match &cell.value {
        Value::Empty | Value::Error(_) => return None,
        Value::Text(_) => ColumnKind::Text,
        Value::Bool(_) => ColumnKind::Boolean,
        Value::Date(_) => ColumnKind::Date,
        Value::Number(_) => match ctx.styles.class(cell.style) {
            FormatClass::Date => ColumnKind::Date,
            FormatClass::Time => ColumnKind::Any,
            _ => ColumnKind::Number,
        },
    })
}

/// What a pre-formatted empty (or formula-only) cell says about its column.
fn cell_hint(ctx: &Context<'_>, cell: &Cell) -> Option<ColumnKind> {
    if cell.is_computed() {
        return Some(ColumnKind::Computed);
    }
    class_kind(ctx.styles.class(cell.style))
}

fn class_kind(class: FormatClass) -> Option<ColumnKind> {
    match class {
        FormatClass::Date => Some(ColumnKind::Date),
        FormatClass::Number => Some(ColumnKind::Number),
        FormatClass::Text => Some(ColumnKind::Text),
        FormatClass::Time => Some(ColumnKind::Any),
        FormatClass::General => None,
    }
}

fn collect_samples<'c>(ctx: &Context<'_>, cells: impl Iterator<Item = &'c Cell>) -> Vec<String> {
    let mut samples: Vec<String> = Vec::new();
    for cell in cells {
        if samples.len() == SAMPLES {
            break;
        }
        if let Some(text) = canonical_value(ctx, cell)
            && !samples.contains(&text)
        {
            samples.push(text);
        }
    }
    samples
}

/// A cell value in canonical text form; `None` for empty and error cells.
/// Dates (and date-times, whose time is dropped) are ISO-8601; times of day
/// and durations are `h:mm` or `h:mm:ss`.
pub(crate) fn canonical_value(ctx: &Context<'_>, cell: &Cell) -> Option<String> {
    Some(match &cell.value {
        Value::Empty | Value::Error(_) => return None,
        Value::Text(t) if t.trim().is_empty() => return None,
        Value::Text(t) => t.chars().take(SAMPLE_CHARS).collect(),
        Value::Bool(b) => if *b { "TRUE" } else { "FALSE" }.to_owned(),
        Value::Date(d) => d.to_string(),
        Value::Number(n) => match ctx.styles.class(cell.style) {
            FormatClass::Date => match Date::from_excel_serial(*n, ctx.date1904) {
                Some(date) => date.to_string(),
                None => format!("{n}"),
            },
            FormatClass::Time => clock(*n).unwrap_or_else(|| format!("{n}")),
            _ => format!("{n}"),
        },
    })
}

/// A day fraction (or a duration in days) as `h:mm`, or `h:mm:ss` when
/// seconds are present; hours are not wrapped at 24.
fn clock(days: f64) -> Option<String> {
    if !days.is_finite() || days < 0.0 || days > 1e7 {
        return None;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "range checked")]
    let seconds = (days * 86_400.0).round() as u64;
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    Some(if seconds == 0 {
        format!("{hours}:{minutes:02}")
    } else {
        format!("{hours}:{minutes:02}:{seconds:02}")
    })
}

fn canonical_header(value: &Value) -> String {
    match value {
        Value::Text(t) => collapse_whitespace(t),
        Value::Number(n) => format!("{n}"),
        Value::Bool(b) => if *b { "TRUE" } else { "FALSE" }.to_owned(),
        Value::Date(d) => d.to_string(),
        Value::Empty | Value::Error(_) => String::new(),
    }
}

/// Trims and collapses runs of whitespace (including line breaks) to one
/// space.
pub(crate) fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sheet::Formula;
    use crate::sheet::FormulaText;

    /// Builds rows from a compact notation: one string per row, cells
    /// separated by `|`; `#12.5` is a number, `?` a boolean, `=…` a formula
    /// without cached value, an empty cell is skipped, anything else is
    /// text.
    fn rows(layout: &[&str]) -> Vec<Row> {
        layout
            .iter()
            .zip(1u32..)
            .map(|(line, r)| Row {
                r,
                cells: line
                    .split('|')
                    .zip(0u32..)
                    .filter(|(token, _)| !token.is_empty())
                    .map(|(token, col)| {
                        let (value, formula) = if let Some(n) = token.strip_prefix('#') {
                            (Value::Number(n.parse().unwrap_or(0.0)), None)
                        } else if token == "?" {
                            (Value::Bool(true), None)
                        } else if let Some(f) = token.strip_prefix('=') {
                            let formula = Formula {
                                text: FormulaText::Own(f.to_owned()),
                                array: false,
                                data_table: false,
                                cell_metadata: None,
                                references: crate::formula::has_references(f),
                            };
                            (Value::Empty, Some(formula))
                        } else {
                            (Value::Text((*token).to_owned()), None)
                        };
                        Cell { col, style: None, value, formula }
                    })
                    .collect(),
                ..Row::default()
            })
            .collect()
    }

    #[test]
    fn header_scoring_over_layouts() {
        let cases: &[(&str, &[&str], Option<u32>)] = &[
            (
                "plain header and data",
                &["Date|Vendor|Total", "#45000|ACME|#12.5", "#45001|Initech|#99"],
                Some(1),
            ),
            ("header only", &["Date|Vendor|Total"], Some(1)),
            (
                "title, blank, header",
                &["Invoices 2026", "", "Date|Vendor|Total", "#45000|ACME|#12.5"],
                Some(3),
            ),
            (
                "title and dated subtitle",
                &[
                    "ACME Ltd — Ledger",
                    "Generated|#45000",
                    "",
                    "No|Date|Amount|Note",
                    "#1|#45000|#3|x",
                ],
                Some(4),
            ),
            (
                "key/value block above table",
                &["Customer:|ACME", "Period:|Q1", "", "Item|Qty|Price|Total", "Bolt|#3|#1.5|#4.5"],
                Some(4),
            ),
            (
                "all-text table picks the topmost of equal widths",
                &["Name|Email|City", "Ann|ann@x|Oslo", "Bob|bob@x|Rome"],
                Some(1),
            ),
            (
                "group header row above column headers",
                &["Customer||Amounts", "Name|Email|Net|VAT", "Ann|a@x|#10|#2"],
                Some(2),
            ),
            (
                "widest text row before the data",
                &["Report|Q1", "Region|Product|Units|Revenue", "North|Bolt|#3|#4.5"],
                Some(2),
            ),
            (
                "mostly duplicate texts are data, not headers",
                &["Yes|Yes|Yes|No", "#1|#2|#3|#4"],
                None,
            ),
            ("duplicate header names are allowed", &["Amount|Amount|Note", "#1|#2|x"], Some(1)),
            ("numbers only", &["#1|#2", "#3|#4"], None),
            ("single column list", &["Names", "Ann", "Bob"], Some(1)),
            ("single title row only", &["Invoices 2026"], Some(1)),
            ("single cells in different columns", &["Title", "|Other"], None),
            ("formula cells are not header text", &["=A1|=B1", "#1|#2"], None),
            (
                "header after leading numeric junk",
                &["#2026", "Date|Vendor|Total", "#45000|ACME|#12.5"],
                Some(2),
            ),
            ("boolean data ends the search", &["Paid|Name", "?|Ann", "Note|Other|Third"], Some(1)),
            ("empty sheet", &[], None),
            (
                "wide all-text title block above a narrower header",
                &[
                    "Client|ACME Ltd|Project|Alpha",
                    "",
                    "Date|Vendor|Amount",
                    "#46023|v0|#0",
                    "#46024|v1|#10",
                ],
                Some(3),
            ),
            (
                "all-text row between header and numeric data does not cover it",
                &["Name|Email|Amount", "Ann|a@x", "Bob|b@x|#5"],
                Some(1),
            ),
        ];
        for (name, layout, expected) in cases {
            let rows = rows(layout);
            let found = choose_header(&rows).map(|i| rows[i].r);
            assert_eq!(found, *expected, "{name}");
        }
    }

    #[test]
    fn total_labels() {
        for label in [
            "Total",
            "TOTAL:",
            "Total EUR",
            "total (net)",
            "Totals",
            "Grand Total:",
            "Sub-total",
            "Subtotal 2026",
            "Summe netto",
            "Gesamtsumme",
            "Toplam",
            "TOPLAM ₺",
            "Genel toplam",
            "Somme",
            "Totale €",
            "Итого",
            "  total  ",
            "Total\nEUR",
        ] {
            assert!(is_total_label(label), "{label}");
        }
        for label in [
            "Totally different",
            "Summer sale",
            "Sumatra coffee",
            "Gross",
            "Net total",
            "Totem",
            "Summary",
            "",
        ] {
            assert!(!is_total_label(label), "{label}");
        }
    }

    #[test]
    fn sparse_rows_after_a_gap_are_notes() {
        let tail: VecDeque<Row> =
            rows(&["", "a|b|#1", "a|b|#2", "a|b|#3", "", "Note: amounts in EUR"])
                .into_iter()
                .filter(|r| !r.cells.is_empty())
                .collect();
        assert!(sparse_after_gap(&tail, 3));
        assert!(!sparse_after_gap(&tail, 2));
        let adjacent: VecDeque<Row> = rows(&["a|b|#1", "a|b|#2", "a|#3"]).into_iter().collect();
        assert!(!sparse_after_gap(&adjacent, 2), "no blank row before it");
        let narrow: VecDeque<Row> =
            rows(&["a|#1", "a|#2", "", "b"]).into_iter().filter(|r| !r.cells.is_empty()).collect();
        assert!(!sparse_after_gap(&narrow, 2), "records are narrow themselves");
    }

    #[test]
    fn clock_samples() {
        assert_eq!(clock(0.395_833_333_333_333_3).as_deref(), Some("9:30"));
        assert_eq!(clock(1.5).as_deref(), Some("36:00"));
        assert_eq!(clock(0.000_011_574_074).as_deref(), Some("0:00:01"));
        assert_eq!(clock(-1.0), None);
    }

    #[test]
    fn collapses_whitespace() {
        assert_eq!(collapse_whitespace("  Net\n  amount\t(EUR) "), "Net amount (EUR)");
        assert_eq!(collapse_whitespace(" \n "), "");
    }

    #[test]
    fn footer_labels_and_aggregates() {
        let meta = SheetMeta::default();
        let data = rows(&["Item|#1|#2", "Total|#3|=SUM(C1:C1)", "x|#1|=SUM(B1:B2)"]);
        assert!(is_footer(&data[1], Some(&data[0]), &meta, &[0, 1, 2]));
        assert!(is_footer(&data[2], Some(&data[1]), &meta, &[0, 1, 2]));
        // A moving sum filled down is a computed column, not a footer.
        let filled = rows(&["a|#1", "b|#2", "c|#3|=SUM(B1:B2)", "d|#4|=SUM(B2:B3)"]);
        assert!(!is_footer(&filled[3], Some(&filled[2]), &meta, &[0, 1, 2]));
        assert!(is_footer(&filled[3], None, &meta, &[0, 1, 2]));
        let plain = rows(&["a|#1", "Totally different|#2"]);
        assert!(!is_footer(&plain[1], Some(&plain[0]), &meta, &[0, 1]));
    }
}
