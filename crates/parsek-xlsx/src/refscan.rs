//! Finding references to an Excel table's totals row before moving it.
//!
//! Appending to a table with a totals row moves the totals cells down. Any
//! A1 reference to those cells — a formula on another sheet, a defined
//! name, a chart series, a conditional format — would afterwards point at
//! the new data row instead, silently changing what the workbook computes
//! or shows. Excel rewrites such references when it inserts rows; this
//! crate does not, so it refuses instead.
//!
//! The scan is deliberately tolerant and conservative: every XML part that
//! can hold formulas or ranges is read; any formula-bearing element
//! (`<f>`, `<formula>`, `<formula1/2>`, `<definedName>`, table formulas),
//! range attribute (`sqref`, `ref`, pivot `worksheetSource`, form-control
//! links) and `sqref` element is examined; a reference counts when it
//! names a cell of the totals row inside the table's columns, or a range
//! whose top or bottom edge is that row. Ranges merely spanning across the
//! row (`C2:C9`, whole columns) are unaffected by the move and are fine.
//! References without a sheet name count when they live on the table's
//! sheet, and — erring on the safe side — anywhere outside worksheets;
//! 3-D references count whenever they could include the sheet.

use std::io::BufRead;

use quick_xml::events::{BytesStart, Event};

use crate::book::BookInfo;
use crate::cellref::{CellRef, Range};
use crate::error::Error;
use crate::formula::{Qualifier, extents};
use crate::package::{MAX_PART_BYTES, MAX_SHEET_BYTES, Package};
use crate::xml::{XmlReader, attr};

/// What is being moved: the cells of `row` in columns `span` on `sheet`.
pub(crate) struct Target<'a> {
    pub(crate) sheet: &'a str,
    pub(crate) row: u32,
    pub(crate) span: (u32, u32),
}

/// Elements whose text is a formula or a range list.
const FORMULA_ELEMENTS: [&str; 7] = [
    "f",
    "formula",
    "formula1",
    "formula2",
    "definedName",
    "calculatedColumnFormula",
    "totalsRowFormula",
];

/// Attributes holding a formula or a cell link (form controls, text boxes).
const LINK_ATTRIBUTES: [&str; 5] =
    ["textlink", "fmlaLink", "fmlaRange", "linkedCell", "listFillRange"];

/// Returns a description of the first thing found referring to the target,
/// or `None` when nothing does.
pub(crate) fn find_reference(
    package: &mut Package,
    book: &BookInfo,
    target: &Target<'_>,
) -> Result<Option<String>, Error> {
    for part in package.part_names() {
        let lower = part.to_ascii_lowercase();
        let is_xml = std::path::Path::new(&lower).extension().is_some_and(|e| e == "xml");
        if !is_xml
            || lower.contains("_rels/")
            || lower.starts_with("docprops/")
            || lower.starts_with("[content_types]")
            || lower.ends_with("styles.xml")
            || lower.ends_with("sharedstrings.xml")
            || lower.contains("/theme/")
        {
            continue;
        }
        let sheet = book.sheets.iter().find(|s| s.part.eq_ignore_ascii_case(&part));
        let context = Context {
            target,
            part: &part,
            sheet: sheet.map(|s| s.name.as_str()),
            is_workbook: part.eq_ignore_ascii_case(&book.part),
        };
        let limit = if sheet.is_some() { MAX_SHEET_BYTES } else { MAX_PART_BYTES };
        if let Some(found) = package.read_part(&part, limit, |r| context.scan(r))? {
            return Ok(Some(found));
        }
    }
    Ok(None)
}

struct Context<'a> {
    target: &'a Target<'a>,
    part: &'a str,
    /// The worksheet this part is, if it is one.
    sheet: Option<&'a str>,
    is_workbook: bool,
}

impl Context<'_> {
    fn scan(&self, source: &mut dyn BufRead) -> Result<Option<String>, Error> {
        let mut reader = XmlReader::new(source);
        // The cell being read (worksheets).
        let mut cell: Option<CellRef> = None;
        loop {
            let (_, level, event) = reader.next()?;
            let (e, empty) = match event {
                Event::Start(e) => (e, false),
                Event::Empty(e) => (e, true),
                Event::End(e) if e.local_name().as_ref() == "c" => {
                    cell = None;
                    continue;
                }
                Event::Eof => return Ok(None),
                _ => continue,
            };
            let local = e.local_name().as_ref().to_owned();
            if local == "c" {
                cell = attr(&e, "r")?.and_then(|r| CellRef::parse(r.as_bytes()));
            }
            if let Some(found) = self.check_attributes(&e, &local, cell)? {
                return Ok(Some(found));
            }
            let spread = shared_spread(&e, &local)?;
            let name = (local == "definedName").then(|| attr(&e, "name")).transpose()?.flatten();
            let is_formula = FORMULA_ELEMENTS.contains(&local.as_str());
            if empty || !(is_formula || local == "sqref") {
                continue;
            }
            drop(e);
            let text = reader.read_text(level, 1 << 20)?;
            if local == "f" && self.is_own_totals_cell(cell) {
                continue;
            }
            let hit = if local == "sqref" {
                self.ranges_hit(&text)
            } else {
                self.formula_hits(&text, spread)
            };
            if hit {
                return Ok(Some(self.describe(&local, cell, name.as_deref())));
            }
        }
    }

    /// Whether `cell` is one of the totals cells being moved (their own
    /// formulas use structured references and are checked separately).
    fn is_own_totals_cell(&self, cell: Option<CellRef>) -> bool {
        self.sheet.is_some_and(|s| s == self.target.sheet)
            && cell.is_some_and(|c| {
                c.row == self.target.row
                    && (self.target.span.0..=self.target.span.1).contains(&c.col)
            })
    }

    fn check_attributes(
        &self,
        e: &BytesStart<'_>,
        local: &str,
        cell: Option<CellRef>,
    ) -> Result<Option<String>, Error> {
        let on_target_sheet = self.sheet.is_some_and(|s| s == self.target.sheet);
        let ranges = match local {
            "conditionalFormatting" | "dataValidation" | "protectedRange" | "selection" => {
                if local == "selection" { None } else { attr(e, "sqref")? }
            }
            "hyperlink" | "mergeCell" => attr(e, "ref")?,
            _ => None,
        };
        if on_target_sheet && ranges.is_some_and(|r| self.ranges_hit(&r)) {
            return Ok(Some(self.describe(local, cell, None)));
        }
        if local == "worksheetSource" {
            let sheet = attr(e, "sheet")?;
            if sheet.is_some_and(|s| s.eq_ignore_ascii_case(self.target.sheet))
                && attr(e, "ref")?.is_some_and(|r| self.ranges_hit(&r))
            {
                return Ok(Some(format!("a pivot table's source ({})", self.part)));
            }
        }
        for name in LINK_ATTRIBUTES {
            if let Some(link) = attr(e, name)?
                && self.formula_hits(&link, 0)
            {
                return Ok(Some(format!("a linked control or text box ({})", self.part)));
            }
        }
        Ok(None)
    }

    /// Whether a space-separated list of ranges on the target sheet touches
    /// the target row with an edge.
    fn ranges_hit(&self, list: &str) -> bool {
        list.split_whitespace().filter_map(Range::parse).any(|range| {
            self.edge_hit(
                Some((range.first.row, range.last.row)),
                Some((range.first.col, range.last.col)),
                0,
            )
        })
    }

    /// Whether a formula refers to the target row. `spread` widens every
    /// reference downwards by that many rows (shared formula masters, whose
    /// followers shift relative references).
    fn formula_hits(&self, formula: &str, spread: u32) -> bool {
        extents(formula).iter().any(|extent| {
            let on_target = match &extent.sheet {
                Qualifier::Local => match self.sheet {
                    Some(sheet) => sheet == self.target.sheet,
                    // Outside worksheets an unqualified reference has no
                    // sheet of its own: assume the worst.
                    None => true,
                },
                Qualifier::Sheet(name) => name.eq_ignore_ascii_case(self.target.sheet),
                Qualifier::Several => true,
                Qualifier::External => false,
            };
            on_target && self.edge_hit(extent.rows, extent.cols, spread)
        })
    }

    fn edge_hit(&self, rows: Option<(u32, u32)>, cols: Option<(u32, u32)>, spread: u32) -> bool {
        let Some((top, bottom)) = rows else { return false };
        let row = self.target.row;
        let touches = |edge: u32| edge <= row && row <= edge.saturating_add(spread);
        let columns = cols
            .is_none_or(|(first, last)| first <= self.target.span.1 && self.target.span.0 <= last);
        columns && (touches(top) || touches(bottom))
    }

    fn describe(&self, local: &str, cell: Option<CellRef>, name: Option<&str>) -> String {
        match (self.sheet, local, cell, name) {
            (Some(sheet), "f", Some(cell), _) => format!("The formula in {sheet}!{cell}"),
            (
                Some(sheet),
                "f"
                | "formula"
                | "formula1"
                | "formula2"
                | "sqref"
                | "conditionalFormatting"
                | "dataValidation",
                ..,
            ) => {
                format!("A conditional format or data validation on sheet \"{sheet}\"")
            }
            (Some(sheet), "mergeCell", ..) => format!("A merged range on sheet \"{sheet}\""),
            (Some(sheet), "hyperlink", ..) => format!("A hyperlink on sheet \"{sheet}\""),
            (Some(sheet), ..) => format!("A range on sheet \"{sheet}\""),
            (None, "definedName", _, Some(name)) if self.is_workbook => {
                format!("The defined name \"{name}\"")
            }
            (None, ..) => format!("Content in {}", self.part),
        }
    }
}

/// How many rows below its own a shared formula master's followers reach.
fn shared_spread(e: &BytesStart<'_>, local: &str) -> Result<u32, Error> {
    if local != "f" || attr(e, "t")?.as_deref() != Some("shared") {
        return Ok(0);
    }
    Ok(attr(e, "ref")?.as_deref().and_then(Range::parse).map_or(0, |r| r.last.row - r.first.row))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context<'a>(target: &'a Target<'a>, sheet: Option<&'a str>) -> Context<'a> {
        Context { target, part: "x.xml", sheet, is_workbook: false }
    }

    #[test]
    fn edges_and_qualifiers() {
        let target = Target { sheet: "Data", row: 4, span: (0, 2) };
        let on_data = context(&target, Some("Data"));
        let elsewhere = context(&target, Some("Summary"));
        let workbook = context(&target, None);
        for (formula, data, summary, other) in [
            ("C4*0.2", true, false, true),
            ("$C$4", true, false, true),
            ("SUM(C2:C4)", true, false, true),
            ("SUM(C4:C9)", true, false, true),
            ("SUM(C2:C9)", false, false, false),
            ("SUM(C:C)", false, false, false),
            ("E4", false, false, false),
            ("Data!C4", true, true, true),
            ("'Data'!$A$4:$B$4", true, true, true),
            ("Other!C4", false, false, false),
            ("Jan:Dec!C4", true, true, true),
            ("[1]Data!C4", false, false, false),
            ("4:4", true, false, true),
            ("Ledger[[#Totals],[Amount]]", false, false, false),
        ] {
            assert_eq!(on_data.formula_hits(formula, 0), data, "{formula} on Data");
            assert_eq!(elsewhere.formula_hits(formula, 0), summary, "{formula} on Summary");
            assert_eq!(workbook.formula_hits(formula, 0), other, "{formula} outside sheets");
        }
        // A shared master in row 2 whose followers reach row 4.
        assert!(on_data.formula_hits("C2", 2));
        assert!(!on_data.formula_hits("C2", 1));
        assert!(on_data.ranges_hit("A1:A2 B3:C4"));
        assert!(!on_data.ranges_hit("A1:C9 E4"));
    }
}
