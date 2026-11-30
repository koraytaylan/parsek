//! Appending rows: validation, planning, and the lossless package rewrite.
//!
//! # Text cells: inline strings
//!
//! New text is written as inline strings (`t="inlineStr"`) rather than
//! appended to the shared string table. Every mainstream reader accepts
//! inline strings — Excel, `LibreOffice`, Apple Numbers, Google Sheets
//! import, openpyxl, calamine/pandas, Apache POI — because they are part
//! of the same ECMA-376 cell model and widely written by streaming writers.
//! Choosing them keeps the edit surgical: the shared string table (often
//! the largest part after the sheets) is neither rewritten nor re-counted,
//! so an append touches only the target worksheet (plus, when needed, the
//! style sheet, the table part and `workbook.xml`). Excel converts the
//! strings to shared ones the next time it saves the file.
//!
//! # What is intentionally not updated
//!
//! Conditional formatting, data validations, merged cells, hyperlinks,
//! defined names (print areas, named ranges), sheet protection, drawings,
//! comments, pivot caches and charts keep their ranges. They are untouched
//! byte for byte; ranges that should grow with the data (a conditional
//! format over `C2:C100`) grow only if the user made them large enough in
//! the first place, which is how Excel behaves for rows typed below them
//! too. When an Excel table's totals row moves, `calcChain.xml` (a cache
//! of formula cell positions) is removed so Excel rebuilds it.
//!
//! # Moving a totals row
//!
//! Only the totals row's cells inside the table's columns move, the way
//! Excel grows a table; cells beside the table stay in their row. Because
//! references to the moved cells are not rewritten, the move is refused
//! (`Error::TotalsRowReferenced`) when anything in the workbook refers to
//! them — see the `refscan` module.
//!
//! # Concurrency
//!
//! Each append is one read-modify-replace cycle under a workbook lock (see
//! `fsio::WorkbookLock`). Right before the replacement the file is checked
//! against the version that was read; if another program changed it, the
//! cycle is redone from a fresh read (up to three times).

use std::collections::HashMap;
use std::path::Path;

use crate::cellref::{CellRef, MAX_ROWS, Range};
use crate::create::{column_format, column_width};
use crate::date::Date;
use crate::detect::{Detected, Layout};
use crate::error::Error;
use crate::formula::{Shift, shift};
use crate::fsio::{
    LOCK_WAIT, WorkbookLock, check_not_busy, check_writable, real_path, replace_atomically,
};
use crate::inspect::Snapshot;
use crate::listobject::rewrite_table;
use crate::model::{Appended, Cell, ColumnKind, Table};
use crate::numfmt::FormatClass;
use crate::package::{CONTENT_TYPES, PartEdit, part_key, rels_part_for};
use crate::parts::{FilterName, remove_elements, rewrite_workbook};
use crate::refscan::{Target, find_reference};
use crate::sheet_writer::{
    Body, ColumnStyleEdit, NewCell, NewRow, SheetEdit, TotalsMove, rewrite_sheet,
};
use crate::styles::append_cell_xfs;
use crate::xml::{Ns, is_xml_char};

/// Excel's limit on characters in a cell.
const MAX_CELL_CHARS: usize = 32_767;
/// Built-in number format "m/d/yyyy" (locale short date).
const DATE_FORMAT: u32 = 14;
/// Built-in number format "General".
const GENERAL_FORMAT: u32 = 0;

/// Attempts at a read-modify-replace cycle when another program keeps
/// changing the workbook underneath.
const MAX_ATTEMPTS: usize = 3;

/// Runs one locked read-modify-replace cycle on the workbook at `path`:
/// resolves symbolic links, refuses when a spreadsheet application holds
/// the file, serialises with other appends to the same file (in this
/// process and in others that use this crate), and repeats `attempt` from a
/// fresh read when the file changed before it could be replaced (`attempt`
/// returns `Ok(None)` then).
fn locked<T>(
    path: &Path,
    mut attempt: impl FnMut(&Path) -> Result<Option<T>, Error>,
) -> Result<T, Error> {
    check_not_busy(path)?;
    let real = real_path(path)?;
    if real != path {
        check_not_busy(&real)?;
    }
    let _lock = WorkbookLock::acquire(&real, LOCK_WAIT)?;
    for _ in 0..MAX_ATTEMPTS {
        if let Some(done) = attempt(&real)? {
            return Ok(done);
        }
    }
    Err(Error::Busy { app: None, lock_file: None })
}

/// Appends `rows` below the table; see [`crate::Workbook::append`].
/// `before_commit` runs before each replacement (tests inject failures).
pub(crate) fn append(
    path: &Path,
    table: &Table,
    rows: &[Vec<Cell>],
    mut before_commit: impl FnMut() -> std::io::Result<()>,
) -> Result<Appended, Error> {
    for (index, row) in rows.iter().enumerate() {
        if row.len() != table.columns.len() {
            return Err(Error::ShapeMismatch {
                row: index,
                expected: table.columns.len(),
                found: row.len(),
            });
        }
    }
    locked(path, |real| append_once(real, table, rows, &mut before_commit))
}

/// One attempt: read, check, plan and write. `Ok(None)` when the file
/// changed before it could be replaced.
fn append_once(
    path: &Path,
    table: &Table,
    rows: &[Vec<Cell>],
    before_commit: &mut dyn FnMut() -> std::io::Result<()>,
) -> Result<Option<Appended>, Error> {
    let original = check_writable(path)?;
    let mut snapshot = Snapshot::open(path)?;
    let detected = snapshot.detect(&table.sheet)?;
    if !same_layout(&detected.table, table) {
        return Err(Error::LayoutChanged);
    }
    if snapshot.book.strict || detected.layout.namespace == Ns::Strict {
        return Err(Error::Unsupported("strict Open XML workbooks are read-only"));
    }
    if let Some(row) = detected.table.blocked_by {
        return Err(Error::TrailingContent { row });
    }
    let first_row = detected.table.next_row;
    let count = u32::try_from(rows.len()).map_err(|_| Error::SheetFull)?;
    if count == 0 {
        return Ok(Some(Appended { first_row, rows: 0 }));
    }
    let last_row =
        first_row.checked_add(count - 1).filter(|&r| r <= MAX_ROWS).ok_or(Error::SheetFull)?;
    if let Some((available, row)) = detected.layout.room
        && count > available
    {
        return Err(Error::NotEnoughRoom { row, available });
    }
    let plan = Plan::new(&snapshot, &detected, rows, first_row)?;
    let written =
        write(path, &original, snapshot, &detected, plan, first_row, last_row, before_commit)?;
    Ok(written.then_some(Appended { first_row, rows: count }))
}

/// Writes header cells into row 1 of an empty sheet and gives typed
/// columns a default cell style.
pub(crate) fn write_headers(
    path: &Path,
    sheet: &str,
    columns: &[(&str, ColumnKind)],
) -> Result<(), Error> {
    let formats =
        columns.iter().map(|(_, kind)| column_format(*kind)).collect::<Result<Vec<_>, _>>()?;
    locked(path, |real| write_headers_once(real, sheet, columns, &formats))
}

fn write_headers_once(
    path: &Path,
    sheet: &str,
    columns: &[(&str, ColumnKind)],
    formats: &[Option<u32>],
) -> Result<Option<()>, Error> {
    let original = check_writable(path)?;
    let mut snapshot = Snapshot::open(path)?;
    match snapshot.detect(sheet) {
        Err(Error::EmptySheet) => {}
        Ok(_) | Err(Error::NoHeaderRow | Error::TrailingContent { .. }) => {
            return Err(Error::SheetNotEmpty);
        }
        Err(other) => return Err(other),
    }
    if snapshot.book.strict {
        return Err(Error::Unsupported("strict Open XML workbooks are read-only"));
    }
    let meta = snapshot.sheet_meta(sheet)?;
    let cells = columns
        .iter()
        .zip(0u32..)
        .map(|((text, _), col)| NewCell {
            col,
            style: meta.column_style(col),
            body: Body::Text((*text).to_owned()),
        })
        .collect();
    // Cell styles for the typed columns: existing identical ones are
    // reused, others are added as clones of the default style.
    let mut new_xfs: Vec<String> = Vec::new();
    let mut column_styles = Vec::new();
    for (((header, _), format), col) in columns.iter().zip(formats).zip(0u32..) {
        let Some(format) = *format else { continue };
        let xf = snapshot
            .styles
            .clone_xf(None, format)
            .ok_or(Error::Unsupported("the workbook has no cell styles to format columns with"))?;
        let style = if let Some(existing) = snapshot.styles.find_xf(&xf) {
            existing
        } else {
            let index = new_xfs.iter().position(|x| *x == xf).unwrap_or_else(|| {
                new_xfs.push(xf);
                new_xfs.len() - 1
            });
            u32::try_from(snapshot.styles.len() + index)
                .map_err(|_| Error::malformed("too many cell styles"))?
        };
        column_styles.push(ColumnStyleEdit {
            col,
            style,
            width: column_width(header, Some(format)),
        });
    }
    let headers: Vec<&str> = columns.iter().map(|(h, _)| *h).collect();
    let last_col = u32::try_from(headers.len()).unwrap_or(1).saturating_sub(1);
    let written =
        Range { first: CellRef { col: 0, row: 1 }, last: CellRef { col: last_col, row: 1 } };
    let edit = SheetEdit {
        rows: vec![NewRow { r: 1, cells }],
        row_attributes: Vec::new(),
        columns: (0..=last_col).map(|c| (c, false)).collect(),
        dimension: meta.dimension.map(|d| union(d, written)),
        auto_filter: None,
        move_totals: None,
        column_styles,
    };
    let part = part_key(&snapshot.book.sheet(sheet)?.part);
    let strings = snapshot.strings.take();
    let mut edits: HashMap<String, PartEdit<'_>> = HashMap::new();
    edits.insert(
        part,
        PartEdit::Transform(Box::new(move |r, w| rewrite_sheet(r, w, &edit, strings.as_ref()))),
    );
    if !new_xfs.is_empty() {
        let styles_part = snapshot
            .book
            .styles_part
            .clone()
            .ok_or(Error::Unsupported("the workbook has no style sheet"))?;
        let total = snapshot.styles.len() + new_xfs.len();
        edits.insert(
            part_key(&styles_part),
            PartEdit::Transform(Box::new(move |r, w| append_cell_xfs(r, w, &new_xfs, total))),
        );
    }
    let package = snapshot.package;
    let done =
        replace_atomically(path, &original, |out| package.write_copy(out, edits), || Ok(()))?;
    Ok(done.then_some(()))
}

/// Whether the freshly detected table still matches the caller's.
fn same_layout(fresh: &Table, expected: &Table) -> bool {
    fresh.sheet == expected.sheet
        && fresh.header_row == expected.header_row
        && fresh.columns.len() == expected.columns.len()
        && fresh
            .columns
            .iter()
            .zip(&expected.columns)
            .all(|(a, b)| a.index == b.index && a.header == b.header)
}

/// The cells to write and the styles to create.
struct Plan {
    rows: Vec<NewRow>,
    /// New `<xf>` elements to append to `cellXfs`.
    new_xfs: Vec<String>,
    /// Whether any formula is written.
    formulas: bool,
}

impl Plan {
    fn new(
        snapshot: &Snapshot,
        detected: &Detected,
        rows: &[Vec<Cell>],
        first_row: u32,
    ) -> Result<Plan, Error> {
        let layout = &detected.layout;
        let columns = &detected.table.columns;
        let styles = &snapshot.styles;
        let mut clones: HashMap<(Option<u32>, u32), u32> = HashMap::new();
        let mut new_xfs = Vec::new();
        let mut formulas = false;
        let mut planned = Vec::with_capacity(rows.len());
        for (index, (values, r)) in rows.iter().zip(first_row..).enumerate() {
            let mut cells = Vec::with_capacity(columns.len());
            for (i, (column, value)) in columns.iter().zip(values).enumerate() {
                let style = layout.styles.get(i).copied().flatten();
                let invalid = |reason| Error::InvalidValue { row: index, column: i, reason };
                let body = if column.kind == ColumnKind::Computed {
                    match layout.formulas.get(i).and_then(Option::as_ref) {
                        Some(source) => {
                            formulas = true;
                            let delta =
                                Shift { rows: i64::from(r) - i64::from(source.row), cols: 0 };
                            Some(Body::Formula {
                                text: shift(&source.text, delta),
                                array: source.array,
                                cell_metadata: source.cell_metadata.clone(),
                            })
                        }
                        None => style.map(|_| Body::Empty),
                    }
                } else {
                    match value {
                        Cell::Empty => style.map(|_| Body::Empty),
                        Cell::Text(text) => {
                            // Excel's limit applies to the characters the
                            // cell shows, not to their XML escapes.
                            let shown = text.chars().filter(|&c| is_xml_char(c));
                            if shown.map(char::len_utf16).sum::<usize>() > MAX_CELL_CHARS {
                                return Err(invalid(
                                    "the text is longer than the 32,767 characters a cell can hold",
                                ));
                            }
                            Some(Body::Text(text.clone()))
                        }
                        Cell::Number(n) if !n.is_finite() => {
                            return Err(invalid("the number is not finite"));
                        }
                        Cell::Number(n) => Some(Body::Number(*n)),
                        Cell::Bool(b) => Some(Body::Bool(*b)),
                        Cell::Date(date) => Some(Body::Number(serial(*date, snapshot, invalid)?)),
                    }
                };
                let Some(body) = body else { continue };
                // Dates need a date format; plain numbers must not show as
                // dates. Time and duration formats are left alone: a number
                // written there is meant as a time.
                let wanted = match (value, &body) {
                    (Cell::Date(_), _) if styles.class(style) != FormatClass::Date => {
                        Some(DATE_FORMAT)
                    }
                    (Cell::Number(_), Body::Number(_))
                        if styles.class(style) == FormatClass::Date =>
                    {
                        Some(GENERAL_FORMAT)
                    }
                    _ => None,
                };
                let style = match wanted {
                    None => style,
                    Some(format) => Some(if let Some(&index) = clones.get(&(style, format)) {
                        index
                    } else {
                        let xf = styles.clone_xf(style, format).ok_or(Error::Unsupported(
                            "the workbook has no cell styles, so dates cannot be formatted",
                        ))?;
                        let index = if let Some(existing) = styles.find_xf(&xf) {
                            existing
                        } else {
                            let index = u32::try_from(styles.len() + new_xfs.len())
                                .map_err(|_| Error::malformed("too many cell styles"))?;
                            new_xfs.push(xf);
                            index
                        };
                        clones.insert((style, format), index);
                        index
                    }),
                };
                cells.push(NewCell { col: column.index, style, body });
            }
            planned.push(NewRow { r, cells });
        }
        Ok(Plan { rows: planned, new_xfs, formulas })
    }
}

fn serial(
    date: Date,
    snapshot: &Snapshot,
    invalid: impl Fn(&'static str) -> Error,
) -> Result<f64, Error> {
    date.to_excel_serial(snapshot.book.date1904).map(f64::from).ok_or_else(|| {
        invalid(if snapshot.book.date1904 {
            "dates before 1904-01-01 cannot be stored in this workbook"
        } else {
            "dates before 1900-01-01 cannot be stored in a workbook"
        })
    })
}

fn union(a: Range, b: Range) -> Range {
    Range {
        first: CellRef { col: a.first.col.min(b.first.col), row: a.first.row.min(b.first.row) },
        last: CellRef { col: a.last.col.max(b.last.col), row: a.last.row.max(b.last.row) },
    }
}

/// When the table is an Excel table, registers the edit that extends its
/// range to the new rows and returns the move of its totals cells, if any.
fn extend_list_object(
    layout: &Layout,
    first_row: u32,
    last_row: u32,
    edits: &mut HashMap<String, PartEdit<'_>>,
) -> Result<Option<TotalsMove>, Error> {
    let Some(list) = &layout.list_object else { return Ok(None) };
    let end = list.range.last.row;
    let mut move_totals = None;
    let mut table_edit = None;
    match list.totals_row() {
        Some(totals) if last_row >= totals => {
            if !layout.totals_movable {
                return Err(Error::TrailingContent { row: totals });
            }
            let to = last_row + 1;
            if to > MAX_ROWS {
                return Err(Error::SheetFull);
            }
            move_totals = Some(TotalsMove { from: totals, to, span: layout.span });
            table_edit = Some((to, last_row));
        }
        None if first_row <= end + 1 && last_row > end => table_edit = Some((last_row, last_row)),
        Some(_) | None => {}
    }
    if let Some((table_end, filter_end)) = table_edit {
        let mut range = list.range;
        range.last.row = table_end;
        let mut filter = list.range;
        filter.last.row = filter_end;
        edits.insert(
            part_key(&list.part),
            PartEdit::Transform(Box::new(move |r, w| rewrite_table(r, w, range, filter))),
        );
    }
    Ok(move_totals)
}

/// Assembles every part edit and rewrites the package.
#[allow(clippy::too_many_arguments, clippy::too_many_lines, reason = "one linear pipeline step")]
fn write(
    path: &Path,
    original: &std::fs::Metadata,
    snapshot: Snapshot,
    detected: &Detected,
    plan: Plan,
    first_row: u32,
    last_row: u32,
    before_commit: &mut dyn FnMut() -> std::io::Result<()>,
) -> Result<bool, Error> {
    let mut snapshot = snapshot;
    let layout: &Layout = &detected.layout;
    let header_row = detected.table.header_row;
    let mut edits: HashMap<String, PartEdit<'_>> = HashMap::new();

    let move_totals = extend_list_object(layout, first_row, last_row, &mut edits)?;
    if let Some(totals) = move_totals {
        let target = Target { sheet: &detected.table.sheet, row: totals.from, span: layout.span };
        if let Some(location) = find_reference(&mut snapshot.package, &snapshot.book, &target)? {
            return Err(Error::TotalsRowReferenced { location });
        }
    }

    let bottom = move_totals.map_or(last_row, |totals| totals.to.max(last_row));
    let written = Range {
        first: CellRef { col: layout.span.0, row: first_row },
        last: CellRef { col: layout.span.1, row: bottom },
    };
    let auto_filter = layout
        .auto_filter
        .filter(|f| f.first.row == header_row && f.last.row < last_row)
        .map(|mut f| {
            f.last.row = last_row;
            f
        });
    let mut row_attributes: Vec<(&'static str, String)> = Vec::new();
    if let Some(style) = layout.row_style {
        row_attributes.push(("s", style.to_string()));
        row_attributes.push(("customFormat", "1".to_owned()));
    }
    if let Some(height) = &layout.row_height {
        row_attributes.push(("ht", height.clone()));
        row_attributes.push(("customHeight", "1".to_owned()));
    }
    let sheet_edit = SheetEdit {
        rows: plan.rows,
        row_attributes,
        columns: detected
            .table
            .columns
            .iter()
            .map(|c| (c.index, c.kind == ColumnKind::Computed))
            .collect(),
        dimension: layout.dimension.map(|d| union(d, written)),
        auto_filter,
        move_totals,
        column_styles: Vec::new(),
    };
    let sheet_entry = snapshot.book.sheet(&detected.table.sheet)?;
    let sheet_part = part_key(&sheet_entry.part);
    let filter =
        auto_filter.map(|range| FilterName { sheet_position: sheet_entry.position, range });
    let strings = snapshot.strings.take();
    edits.insert(
        sheet_part,
        PartEdit::Transform(Box::new(move |r, w| {
            rewrite_sheet(r, w, &sheet_edit, strings.as_ref())
        })),
    );

    if !plan.new_xfs.is_empty() {
        let part = snapshot
            .book
            .styles_part
            .clone()
            .ok_or(Error::Unsupported("the workbook has no style sheet"))?;
        let total = snapshot.styles.len() + plan.new_xfs.len();
        let new_xfs = plan.new_xfs;
        edits.insert(
            part_key(&part),
            PartEdit::Transform(Box::new(move |r, w| append_cell_xfs(r, w, &new_xfs, total))),
        );
    }

    let book_part = snapshot.book.part.clone();
    let calc_chain = snapshot.book.calc_chain_part.clone();
    let calc =
        plan.formulas || move_totals.is_some() || layout.has_formulas || calc_chain.is_some();
    if calc || filter.is_some() {
        edits.insert(
            part_key(&book_part),
            PartEdit::Transform(Box::new(move |r, w| {
                rewrite_workbook(r, w, calc, filter.as_ref())
            })),
        );
    }
    if let (Some(_), Some(chain)) = (move_totals, calc_chain) {
        // The chain lists formula cells by position; a moved totals row
        // would leave stale entries, which Excel reports as corruption.
        edits.insert(part_key(&chain), PartEdit::Remove);
        let rels = part_key(&rels_part_for(&book_part));
        edits.insert(
            rels,
            PartEdit::Transform(Box::new(|r, w| {
                remove_elements(r, w, "Relationship", "Type", &|t| t.ends_with("/calcChain"))
            })),
        );
        let override_name = format!("/{chain}");
        edits.insert(
            part_key(CONTENT_TYPES),
            PartEdit::Transform(Box::new(move |r, w| {
                remove_elements(r, w, "Override", "PartName", &|p| {
                    p.eq_ignore_ascii_case(&override_name)
                })
            })),
        );
    }

    let package = snapshot.package;
    replace_atomically(path, original, |out| package.write_copy(out, edits), before_commit)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests")]

    use super::*;
    use crate::test_support::TempDir;
    use crate::workbook::Workbook;

    #[test]
    fn a_failure_at_any_point_leaves_the_original_intact() {
        let dir = TempDir::new("append-atomic");
        let path = dir.path().join("book.xlsx");
        let book = Workbook::create(&path, "Data", &["Date", "Vendor", "Total"]).unwrap();
        let table = book.table("Data").unwrap();
        let original = std::fs::read(&path).unwrap();
        let rows = [vec![
            Cell::Date(Date::new(2026, 1, 2).unwrap()),
            Cell::Text("x".into()),
            Cell::Number(1.0),
        ]];

        let result =
            append(&path, &table, &rows, || Err(std::io::Error::other("power cut before rename")));
        assert!(matches!(result, Err(Error::Io { .. })));
        assert_eq!(std::fs::read(&path).unwrap(), original);
        let names: Vec<_> =
            std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, ["book.xlsx"]);

        append(&path, &table, &rows, || Ok(())).unwrap();
        assert_ne!(std::fs::read(&path).unwrap(), original);
        assert_eq!(book.table("Data").unwrap().records, 1);
    }

    #[test]
    fn a_concurrent_foreign_write_is_not_overwritten() {
        let dir = TempDir::new("append-foreign");
        let path = dir.path().join("book.xlsx");
        let book = Workbook::create(&path, "Data", &["Vendor", "Total"]).unwrap();
        let table = book.table("Data").unwrap();
        let empty = std::fs::read(&path).unwrap();
        let theirs = [vec![Cell::Text("theirs".into()), Cell::Number(1.0)]];
        append(&path, &table, &theirs, || Ok(())).unwrap();
        let foreign = std::fs::read(&path).unwrap();
        std::fs::write(&path, &empty).unwrap();

        // Another program saves its row while our append is in flight.
        let mut calls = 0;
        let ours = [vec![Cell::Text("ours".into()), Cell::Number(2.0)]];
        let appended = append(&path, &table, &ours, || {
            calls += 1;
            if calls == 1 { std::fs::write(&path, &foreign) } else { Ok(()) }
        })
        .unwrap();
        assert_eq!(calls, 2);
        assert_eq!(appended.first_row, 3);
        let table = book.table("Data").unwrap();
        assert_eq!(table.records, 2);
        assert_eq!(table.columns[0].samples, ["ours", "theirs"]);
    }
}
