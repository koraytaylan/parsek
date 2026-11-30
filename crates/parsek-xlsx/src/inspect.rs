//! Opening a workbook for detection: the package plus the parts every
//! inspection needs (workbook, styles, shared strings).

use std::path::Path;

use crate::book::{BookInfo, SheetEntry};
use crate::detect::{Context, Detected, Detector, FixedHeader, TableBounds};
use crate::error::Error;
use crate::listobject::read_list_objects;
use crate::package::{MAX_PART_BYTES, MAX_SHARED_STRINGS_BYTES, MAX_SHEET_BYTES, Package};
use crate::sheet::{SheetMeta, scan};
use crate::sst::SharedStrings;
use crate::styles::Styles;

/// An opened package with its workbook-level parts parsed.
pub(crate) struct Snapshot {
    pub(crate) package: Package,
    pub(crate) book: BookInfo,
    pub(crate) styles: Styles,
    pub(crate) strings: Option<SharedStrings>,
}

impl Snapshot {
    pub(crate) fn open(path: &Path) -> Result<Snapshot, Error> {
        let mut package = Package::open(path)?;
        let book = BookInfo::read(&mut package)?;
        let styles = match &book.styles_part {
            Some(part) => package.read_part(part, MAX_PART_BYTES, Styles::parse)?,
            None => Styles::default(),
        };
        let strings = match &book.shared_strings_part {
            Some(part) => {
                Some(package.read_part(part, MAX_SHARED_STRINGS_BYTES, SharedStrings::parse)?)
            }
            None => None,
        };
        Ok(Snapshot { package, book, styles, strings })
    }

    /// Detects the table on a sheet.
    pub(crate) fn detect(&mut self, sheet: &str) -> Result<Detected, Error> {
        let entry = self.book.sheet(sheet)?.clone();
        let list = read_list_objects(&mut self.package, &entry.part)?
            .into_iter()
            .find(|t| t.header_rows > 0);
        let ctx =
            Context { sheet: &entry.name, styles: &self.styles, date1904: self.book.date1904 };
        let fixed = list.as_ref().map(|t| FixedHeader {
            row: t.range.first.row,
            first_col: t.range.first.col,
            last_col: t.range.last.col,
            names: t.columns.iter().map(|c| c.name.clone()).collect(),
        });
        let bounds = list.as_ref().map(|t| TableBounds {
            data_end: t.range.last.row - t.totals_rows.min(t.range.last.row - t.range.first.row),
            totals: t.totals_row(),
        });
        let strings = self.strings.as_ref();
        let (detector, meta) = pass(&mut self.package, strings, &entry, &ctx, fixed, bounds)?;
        if list.is_none()
            && let Some(filter) = meta.auto_filter
            && detector.header_row() != Some(filter.first.row)
            && detector.any_occupied()
        {
            let fixed = FixedHeader {
                row: filter.first.row,
                first_col: filter.first.col,
                last_col: filter.last.col,
                names: Vec::new(),
            };
            let (detector, meta) =
                pass(&mut self.package, strings, &entry, &ctx, Some(fixed), None)?;
            return detector.finish(&meta, None);
        }
        detector.finish(&meta, list)
    }

    /// Scans a sheet for its sheet-level facts only.
    pub(crate) fn sheet_meta(&mut self, sheet: &str) -> Result<SheetMeta, Error> {
        let part = self.book.sheet(sheet)?.part.clone();
        let strings = self.strings.as_ref();
        self.package.read_part(&part, MAX_SHEET_BYTES, |source| scan(source, strings, |_| Ok(())))
    }
}

/// One streaming pass of the detector over a sheet.
fn pass<'c>(
    package: &mut Package,
    strings: Option<&SharedStrings>,
    entry: &SheetEntry,
    ctx: &'c Context<'c>,
    fixed: Option<FixedHeader>,
    bounds: Option<TableBounds>,
) -> Result<(Detector<'c>, SheetMeta), Error> {
    let mut detector = Detector::new(ctx, fixed, bounds);
    let meta = package.read_part(&entry.part, MAX_SHEET_BYTES, |source| {
        scan(source, strings, |row| {
            detector.feed(row);
            Ok(())
        })
    })?;
    Ok((detector, meta))
}
