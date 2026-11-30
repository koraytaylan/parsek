//! Appending rows: placement, formatting, formulas, tables, losslessness
//! and the refusals that protect the user's workbook.

#![allow(clippy::unwrap_used, clippy::too_many_lines, clippy::format_push_string, reason = "tests")]

mod common;

use std::path::Path;

use common::{
    Book, MAIN, REL, TempDir, assert_lossless, has_part, istr, num, part_text, raw_entries,
    read_rows, ws,
};
use parsek_xlsx::{Appended, Cell, ColumnKind, Date, Error, Workbook};

const SHEET: &str = "xl/worksheets/sheet1.xml";

fn date(y: i32, m: u32, d: u32) -> Cell {
    Cell::Date(Date::new(y, m, d).unwrap())
}

fn text(s: &str) -> Cell {
    Cell::Text(s.to_owned())
}

fn write(dir: &TempDir, book: &Book) -> std::path::PathBuf {
    let path = dir.file("book.xlsx");
    book.write(&path);
    path
}

/// Header + data in the Excel shape used by most tests: Date (s=1),
/// Vendor (text), Amount (s=2), Paid (bool); data in rows 2–3.
fn invoices() -> String {
    ws(&format!(
        r#"<dimension ref="A1:D3"/><sheetData><row r="1" spans="1:4">{}{}{}{}</row><row r="2" spans="1:4">{}{}{}<c r="D2" t="b"><v>1</v></c></row><row r="3" spans="1:4" s="7" customFormat="1" ht="18" customHeight="1">{}{}{}<c r="D3" t="b"><v>0</v></c></row></sheetData><conditionalFormatting sqref="C2:C100"><cfRule type="cellIs" dxfId="0" priority="1" operator="greaterThan"><formula>1000</formula></cfRule></conditionalFormatting><dataValidations count="1"><dataValidation type="list" sqref="D2:D100"><formula1>"TRUE,FALSE"</formula1></dataValidation></dataValidations><pageMargins left="0.7" right="0.7" top="0.75" bottom="0.75" header="0.3" footer="0.3"/>"#,
        istr("A1", "Date"),
        istr("B1", "Vendor"),
        istr("C1", "Amount"),
        istr("D1", "Paid"),
        num("A2", 1, "45306"),
        istr("B2", "ACME"),
        num("C2", 2, "10"),
        num("A3", 1, "45307"),
        istr("B3", "Initech"),
        num("C3", 10, "20"),
    ))
}

#[test]
fn appends_with_inherited_formatting_losslessly() {
    let dir = TempDir::new("basic");
    let path = write(
        &dir,
        &Book::new(&invoices()).extra("xl/media/image1.png", &[0x89, b'P', b'N', b'G', 1, 2, 3]),
    );
    let before = raw_entries(&path);
    let book = Workbook::open(&path).unwrap();
    let table = book.table("Data").unwrap();
    assert_eq!(table.next_row, 4);
    let rows = vec![
        vec![
            date(2026, 3, 14),
            text("Umbrella <Corp> & \"Co\""),
            Cell::Number(1234.5),
            Cell::Bool(true),
        ],
        vec![date(2026, 3, 15), text("  spaced\nline "), Cell::Number(-0.000_1), Cell::Empty],
    ];
    assert_eq!(book.append(&table, &rows).unwrap(), Appended { first_row: 4, rows: 2 });

    assert_lossless(&before, &path, &[SHEET], &[]);
    let rows = read_rows(&path, SHEET);
    let r4 = &rows[&4];
    assert_eq!(r4.attrs.get("s").map(String::as_str), Some("7"));
    assert_eq!(r4.attrs.get("ht").map(String::as_str), Some("18"));
    assert!(!r4.attrs.contains_key("spans"));
    assert_eq!(r4.cell_order, ["A4", "B4", "C4", "D4"]);
    let a4 = &r4.cells["A4"];
    assert_eq!(
        (a4.s.as_deref(), a4.v.as_deref(), a4.t.as_deref()),
        (Some("1"), Some("46095"), None)
    );
    let b4 = &r4.cells["B4"];
    assert_eq!(b4.t.as_deref(), Some("inlineStr"));
    assert_eq!(b4.text.as_deref(), Some("Umbrella <Corp> & \"Co\""));
    assert_eq!(b4.s, None);
    let c4 = &r4.cells["C4"];
    assert_eq!((c4.s.as_deref(), c4.v.as_deref()), (Some("10"), Some("1234.5")));
    let d4 = &r4.cells["D4"];
    assert_eq!((d4.t.as_deref(), d4.v.as_deref()), (Some("b"), Some("1")));
    let r5 = &rows[&5];
    assert_eq!(r5.cells["B5"].text.as_deref(), Some("  spaced\nline "));
    assert_eq!(r5.cells["C5"].v.as_deref(), Some("-0.0001"));
    // An empty value in an unstyled column writes no cell at all.
    assert!(!r5.cells.contains_key("D5"));

    let xml = part_text(&path, SHEET);
    assert!(xml.contains(r#"<dimension ref="A1:D5"/>"#));
    assert!(xml.contains(r#"xml:space="preserve""#));
    assert!(xml.contains(r#"<conditionalFormatting sqref="C2:C100"><cfRule type="cellIs" dxfId="0" priority="1" operator="greaterThan"><formula>1000</formula></cfRule></conditionalFormatting>"#));
    assert!(xml.contains(r#"<pageMargins left="0.7" right="0.7" top="0.75" bottom="0.75" header="0.3" footer="0.3"/>"#));

    // Round trip through the crate's own reader.
    let table = book.table("Data").unwrap();
    assert_eq!(table.records, 4);
    assert_eq!(table.next_row, 6);
    assert_eq!(table.columns[0].samples, ["2026-03-15", "2026-03-14", "2024-01-16", "2024-01-15"]);
    assert_eq!(table.columns[1].samples[1], "Umbrella <Corp> & \"Co\"");
    assert_eq!(table.columns[2].samples[..2], ["-0.0001", "1234.5"]);
}

#[test]
fn every_part_but_the_sheet_is_byte_identical_and_xml_is_unchanged_elsewhere() {
    let dir = TempDir::new("bytes");
    let path = write(&dir, &Book::new(&invoices()));
    let original = part_text(&path, SHEET);
    let book = Workbook::open(&path).unwrap();
    let table = book.table("Data").unwrap();
    book.append(&table, &[vec![date(2026, 1, 1), text("x"), Cell::Number(1.0), Cell::Bool(false)]])
        .unwrap();
    let after = part_text(&path, SHEET);
    // Everything before the dimension and after the inserted row is the
    // same text.
    let row4 = after.find("<row r=\"4\"").unwrap();
    let end = after[row4..].find("</row>").unwrap() + row4 + "</row>".len();
    let rebuilt = format!("{}{}", &after[..row4], &after[end..]).replace("A1:D4", "A1:D3");
    assert_eq!(rebuilt, original);
}

#[test]
fn header_only_template_and_column_styles() {
    let sheet = ws(&format!(
        r#"<dimension ref="A1:C1"/><cols><col min="1" max="1" width="12" style="4" customWidth="1"/><col min="3" max="3" width="14" style="2" customWidth="1"/></cols><sheetData><row r="1">{}{}{}</row></sheetData>"#,
        istr("A1", "Date"),
        istr("B1", "Vendor"),
        istr("C1", "Total")
    ));
    let dir = TempDir::new("template");
    let path = write(&dir, &Book::new(&sheet));
    let book = Workbook::open(&path).unwrap();
    let table = book.table("Data").unwrap();
    assert_eq!(table.next_row, 2);
    book.append(&table, &[vec![date(2026, 3, 14), text("ACME"), Cell::Number(9.99)]]).unwrap();
    let rows = read_rows(&path, SHEET);
    let r2 = &rows[&2];
    assert_eq!(r2.cells["A2"].s.as_deref(), Some("4"));
    assert_eq!(r2.cells["B2"].s, None);
    assert_eq!(r2.cells["C2"].s.as_deref(), Some("2"));
    assert!(part_text(&path, SHEET).contains(r#"<dimension ref="A1:C2"/>"#));
    let table = book.table("Data").unwrap();
    assert_eq!(table.records, 1);
    assert_eq!(table.columns[0].kind, ColumnKind::Date);
}

#[test]
fn preformatted_rows_are_filled_in_place() {
    let sheet = ws(&format!(
        r#"<sheetData><row r="1">{}{}{}</row><row r="2" spans="1:5" s="7" customFormat="1"><c r="A2" s="4"/><c r="B2" s="5"/><c r="C2" s="10"/><c r="E2" t="inlineStr"><is><t>keep me</t></is></c></row><row r="3"><c r="A3" s="4"/><c r="B3" s="5"/><c r="C3" s="10"/></row></sheetData>"#,
        istr("A1", "Date"),
        istr("B1", "Ref"),
        istr("C1", "Amount"),
    ));
    let dir = TempDir::new("preformatted");
    let path = write(&dir, &Book::new(&sheet));
    let book = Workbook::open(&path).unwrap();
    let table = book.table("Data").unwrap();
    assert_eq!(table.next_row, 2);
    book.append(&table, &[vec![date(2026, 3, 14), text("INV-1"), Cell::Number(5.0)]]).unwrap();
    let rows = read_rows(&path, SHEET);
    let r2 = &rows[&2];
    assert_eq!(r2.attrs.get("s").map(String::as_str), Some("7"));
    assert!(!r2.attrs.contains_key("spans"));
    assert_eq!(r2.cell_order, ["A2", "B2", "C2", "E2"]);
    assert_eq!(r2.cells["A2"].s.as_deref(), Some("4"));
    assert_eq!(r2.cells["A2"].v.as_deref(), Some("46095"));
    assert_eq!(r2.cells["B2"].text.as_deref(), Some("INV-1"));
    assert_eq!(r2.cells["C2"].s.as_deref(), Some("10"));
    assert_eq!(r2.cells["E2"].text.as_deref(), Some("keep me"));
    // Row 3 is untouched and still a template row.
    assert_eq!(rows[&3].cells["A3"].v, None);
    let table = book.table("Data").unwrap();
    assert_eq!((table.records, table.next_row), (1, 3));
    book.append(&table, &[vec![date(2026, 3, 15), text("INV-2"), Cell::Number(6.0)]]).unwrap();
    let rows = read_rows(&path, SHEET);
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[&3].cells["B3"].text.as_deref(), Some("INV-2"));
}

#[test]
fn dates_get_a_date_style_and_numbers_lose_it() {
    // Last data row: A2 bordered General (a date typed as text by the
    // user), B2 a date.
    let sheet = ws(&format!(
        r#"<sheetData><row r="1">{}{}</row><row r="2"><c r="A2" s="7" t="inlineStr"><is><t>soon</t></is></c>{}</row></sheetData>"#,
        istr("A1", "When"),
        istr("B1", "Due"),
        num("B2", 1, "45306"),
    ));
    let dir = TempDir::new("datestyle");
    let path = write(&dir, &Book::new(&sheet));
    let before = raw_entries(&path);
    let book = Workbook::open(&path).unwrap();
    let table = book.table("Data").unwrap();
    book.append(&table, &[vec![date(2026, 3, 14), Cell::Number(7.0)]]).unwrap();
    assert_lossless(&before, &path, &[SHEET, "xl/styles.xml"], &[]);
    let styles = part_text(&path, "xl/styles.xml");
    assert!(styles.contains(r#"<cellXfs count="13">"#));
    assert!(styles.contains(r#"<xf numFmtId="14" fontId="0" fillId="0" borderId="1" xfId="0" applyBorder="1" applyNumberFormat="1"/><xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0" applyNumberFormat="1"/></cellXfs>"#));
    let rows = read_rows(&path, SHEET);
    assert_eq!(rows[&3].cells["A3"].s.as_deref(), Some("11"));
    assert_eq!(rows[&3].cells["B3"].s.as_deref(), Some("12"));
    // Appending again reuses the clones instead of growing the style sheet.
    let table = book.table("Data").unwrap();
    book.append(&table, &[vec![date(2026, 3, 15), Cell::Number(8.0)]]).unwrap();
    let rows = read_rows(&path, SHEET);
    assert_eq!(rows[&4].cells["A4"].s.as_deref(), Some("11"));
    assert!(part_text(&path, "xl/styles.xml").contains(r#"<cellXfs count="13">"#));
}

#[test]
fn computed_columns_replicate_formulas() {
    let sheet = ws(&format!(
        r#"<sheetData><row r="1">{}{}{}{}{}</row><row r="2">{}{}<c r="C2"><f t="shared" ref="C2:C3" si="0">A2*B2*'Tax Rates'!$B$1</f><v>2</v></c><c r="D2"><f>SUM($C$2:C2)</f><v>2</v></c><c r="E2" t="str"><f>IF(A2&gt;1,"big ""A1""",Lookup[[#This Row],[Key]])</f><v>x</v></c></row><row r="3">{}{}<c r="C3"><f t="shared" si="0"/><v>6</v></c><c r="D3"><f>SUM($C$2:C3)</f><v>8</v></c><c r="E3" t="str"><f>IF(A3&gt;1,"big ""A1""",Lookup[[#This Row],[Key]])</f><v>x</v></c></row></sheetData>"#,
        istr("A1", "Qty"),
        istr("B1", "Price"),
        istr("C1", "Total"),
        istr("D1", "Running"),
        istr("E1", "Label"),
        num("A2", 0, "1"),
        num("B2", 0, "2"),
        num("A3", 0, "2"),
        num("B3", 0, "3"),
    ));
    let dir = TempDir::new("formulas");
    let path = write(&dir, &Book::new(&sheet));
    let book = Workbook::open(&path).unwrap();
    let table = book.table("Data").unwrap();
    assert_eq!(table.columns[2].kind, ColumnKind::Computed);
    let row =
        vec![Cell::Number(3.0), Cell::Number(4.0), text("ignored"), Cell::Empty, Cell::Bool(true)];
    book.append(&table, &[row.clone(), row]).unwrap();
    let rows = read_rows(&path, SHEET);
    let c = |r: u32, col: &str| rows[&r].cells[&format!("{col}{r}")].clone();
    assert_eq!(c(4, "C").f.as_deref(), Some("A4*B4*'Tax Rates'!$B$1"));
    assert_eq!(c(5, "C").f.as_deref(), Some("A5*B5*'Tax Rates'!$B$1"));
    assert_eq!(c(4, "C").v, None);
    assert_eq!(c(5, "D").f.as_deref(), Some("SUM($C$2:C5)"));
    assert_eq!(c(4, "E").f.as_deref(), Some(r#"IF(A4>1,"big ""A1""",Lookup[[#This Row],[Key]])"#));
    assert_eq!(c(4, "E").t, None);
    let workbook = part_text(&path, "xl/workbook.xml");
    assert!(workbook.contains(r#"<calcPr fullCalcOnLoad="1"/></workbook>"#), "{workbook}");
}

const TABLE: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<table xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" id="1" name="Ledger" displayName="Ledger" ref="A1:C3"><autoFilter ref="A1:C3"/><tableColumns count="3"><tableColumn id="1" name="Item"/><tableColumn id="2" name="Net"/><tableColumn id="3" name="Gross"><calculatedColumnFormula>Ledger[[#This Row],[Net]]*1.2</calculatedColumnFormula></tableColumn></tableColumns><tableStyleInfo name="TableStyleMedium2" showFirstColumn="0" showLastColumn="0" showRowStripes="1" showColumnStripes="0"/></table>"#;

fn ledger_sheet(extra_rows: &str) -> String {
    ws(&format!(
        r#"<dimension ref="A1:C3"/><sheetData><row r="1">{}{}{}</row><row r="2">{}{}<c r="C2" s="2"><f>Ledger[[#This Row],[Net]]*1.2</f><v>12</v></c></row><row r="3">{}{}<c r="C3" s="2"><f>Ledger[[#This Row],[Net]]*1.2</f><v>24</v></c></row>{extra_rows}</sheetData><tableParts count="1"><tablePart r:id="rId1"/></tableParts>"#,
        istr("A1", "Item"),
        istr("B1", "Net"),
        istr("C1", "Gross"),
        istr("A2", "Bolt"),
        num("B2", 2, "10"),
        istr("A3", "Nut"),
        num("B3", 2, "20"),
    ))
}

#[test]
fn excel_tables_grow() {
    let dir = TempDir::new("table");
    let path = write(&dir, &Book::new(&ledger_sheet("")).table(TABLE));
    let before = raw_entries(&path);
    let book = Workbook::open(&path).unwrap();
    let table = book.table("Data").unwrap();
    book.append(&table, &[vec![text("Gear"), Cell::Number(30.0), Cell::Empty]]).unwrap();
    assert_lossless(&before, &path, &[SHEET, "xl/tables/table1.xml", "xl/workbook.xml"], &[]);
    let table_xml = part_text(&path, "xl/tables/table1.xml");
    assert_eq!(table_xml, TABLE.replace("A1:C3", "A1:C4"));
    let rows = read_rows(&path, SHEET);
    assert_eq!(rows[&4].cells["C4"].f.as_deref(), Some("Ledger[[#This Row],[Net]]*1.2"));
    assert_eq!(rows[&4].cells["C4"].s.as_deref(), Some("2"));
    assert_eq!(book.table("Data").unwrap().next_row, 5);
}

#[test]
fn table_totals_rows_move_down() {
    let totals_table = TABLE
        .replace(
            r#"ref="A1:C3"><autoFilter ref="A1:C3"/>"#,
            r#"ref="A1:C4" totalsRowCount="1"><autoFilter ref="A1:C3"/>"#,
        )
        .replace(
            r#"<tableColumn id="1" name="Item"/>"#,
            r#"<tableColumn id="1" name="Item" totalsRowLabel="Total"/>"#,
        );
    let totals_row = format!(
        r#"<row r="4" s="3" customFormat="1">{}<c r="C4" s="2"><f>SUBTOTAL(109,Ledger[Gross])</f><v>36</v></c></row>"#,
        istr("A4", "Total")
    );
    let chain =
        format!(r#"<calcChain xmlns="{MAIN}"><c r="C2" i="1"/><c r="C3"/><c r="C4"/></calcChain>"#);
    let book = Book::new(&ledger_sheet(&totals_row)).table(&totals_table).calc_chain(&chain);
    let dir = TempDir::new("totals");
    let path = write(&dir, &book);
    let before = raw_entries(&path);
    let workbook = Workbook::open(&path).unwrap();
    let table = workbook.table("Data").unwrap();
    assert_eq!((table.next_row, table.blocked_by), (4, None));
    workbook
        .append(
            &table,
            &[
                vec![text("Gear"), Cell::Number(30.0), Cell::Empty],
                vec![text("Cog"), Cell::Number(1.0), Cell::Empty],
            ],
        )
        .unwrap();
    assert_lossless(
        &before,
        &path,
        &[
            SHEET,
            "xl/tables/table1.xml",
            "xl/workbook.xml",
            "xl/_rels/workbook.xml.rels",
            "[Content_Types].xml",
        ],
        &["xl/calcChain.xml"],
    );
    assert!(!has_part(&path, "xl/calcChain.xml"));
    assert!(!part_text(&path, "xl/_rels/workbook.xml.rels").contains("calcChain"));
    assert!(!part_text(&path, "[Content_Types].xml").contains("calcChain"));
    let table_xml = part_text(&path, "xl/tables/table1.xml");
    assert!(
        table_xml.contains(r#"ref="A1:C6" totalsRowCount="1"><autoFilter ref="A1:C5"/>"#),
        "{table_xml}"
    );
    let rows = read_rows(&path, SHEET);
    assert_eq!(rows.keys().copied().collect::<Vec<_>>(), [1, 2, 3, 4, 5, 6]);
    assert_eq!(rows[&4].cells["A4"].text.as_deref(), Some("Gear"));
    assert_eq!(rows[&5].cells["A5"].text.as_deref(), Some("Cog"));
    assert_eq!(rows[&6].attrs.get("s").map(String::as_str), Some("3"));
    assert_eq!(rows[&6].cells["A6"].text.as_deref(), Some("Total"));
    assert_eq!(rows[&6].cells["C6"].f.as_deref(), Some("SUBTOTAL(109,Ledger[Gross])"));
    assert!(part_text(&path, SHEET).contains(r#"<dimension ref="A1:C6"/>"#));
    let table = workbook.table("Data").unwrap();
    assert_eq!((table.records, table.next_row), (4, 6));

    // A totals row whose formula points at rows cannot move.
    let fragile = totals_row.replace("SUBTOTAL(109,Ledger[Gross])", "SUM(C2:C3)");
    let dir = TempDir::new("totals-fragile");
    let path = write(&dir, &Book::new(&ledger_sheet(&fragile)).table(&totals_table));
    let original = std::fs::read(&path).unwrap();
    let workbook = Workbook::open(&path).unwrap();
    let table = workbook.table("Data").unwrap();
    let result = workbook.append(&table, &[vec![text("Gear"), Cell::Number(30.0), Cell::Empty]]);
    assert!(matches!(result, Err(Error::TrailingContent { row: 4 })), "{result:?}");
    assert_eq!(std::fs::read(&path).unwrap(), original);
}

#[test]
fn trailing_content_is_refused_and_the_file_untouched() {
    let footer = format!(
        r#"<row r="5">{}<c r="C5" s="2"><f>SUM(C2:C3)</f><v>30</v></c></row>"#,
        istr("A5", "Total")
    );
    let sheet = invoices().replace("</sheetData>", &format!("{footer}</sheetData>"));
    let dir = TempDir::new("trailing");
    let path = write(&dir, &Book::new(&sheet));
    let original = std::fs::read(&path).unwrap();
    let book = Workbook::open(&path).unwrap();
    let table = book.table("Data").unwrap();
    assert_eq!(table.blocked_by, Some(5));
    let error =
        book.append(&table, &[vec![Cell::Empty, text("x"), Cell::Empty, Cell::Empty]]).unwrap_err();
    assert!(matches!(error, Error::TrailingContent { row: 5 }));
    assert!(error.to_string().contains("Row 5"));
    assert_eq!(std::fs::read(&path).unwrap(), original);
}

#[test]
fn layout_changes_and_fresh_next_row() {
    let dir = TempDir::new("layout");
    let path = write(&dir, &Book::new(&invoices()));
    let book = Workbook::open(&path).unwrap();
    let stale = book.table("Data").unwrap();
    // Someone else appends meanwhile: the stale table still matches the
    // layout, and the rows land after the new data.
    book.append(&stale, &[vec![date(2026, 1, 1), text("a"), Cell::Number(1.0), Cell::Bool(true)]])
        .unwrap();
    let appended = book
        .append(&stale, &[vec![date(2026, 1, 2), text("b"), Cell::Number(2.0), Cell::Bool(true)]])
        .unwrap();
    assert_eq!(appended.first_row, 5);

    // The header is edited: refuse.
    let changed = Book::new(&invoices().replace("<t>Vendor</t>", "<t>Supplier</t>"));
    changed.write(&path);
    let result = book
        .append(&stale, &[vec![date(2026, 1, 3), text("c"), Cell::Number(3.0), Cell::Bool(true)]]);
    assert!(matches!(result, Err(Error::LayoutChanged)));
}

#[test]
fn refuses_bad_values_and_shapes() {
    let dir = TempDir::new("values");
    let path = write(&dir, &Book::new(&invoices()));
    let original = std::fs::read(&path).unwrap();
    let book = Workbook::open(&path).unwrap();
    let table = book.table("Data").unwrap();
    let ok = || vec![date(2026, 1, 1), text("a"), Cell::Number(1.0), Cell::Bool(true)];
    let mut short = ok();
    short.pop();
    assert!(matches!(
        book.append(&table, &[ok(), short]),
        Err(Error::ShapeMismatch { row: 1, expected: 4, found: 3 })
    ));
    let mut nan = ok();
    nan[2] = Cell::Number(f64::NAN);
    assert!(matches!(
        book.append(&table, &[nan]),
        Err(Error::InvalidValue { row: 0, column: 2, .. })
    ));
    let mut long = ok();
    long[1] = Cell::Text("x".repeat(32_768));
    assert!(matches!(book.append(&table, &[long]), Err(Error::InvalidValue { column: 1, .. })));
    let mut old = ok();
    old[0] = date(1899, 12, 31);
    assert!(matches!(book.append(&table, &[old]), Err(Error::InvalidValue { column: 0, .. })));
    assert_eq!(std::fs::read(&path).unwrap(), original);
    assert_eq!(book.append(&table, &[]).unwrap(), Appended { first_row: 4, rows: 0 });
    assert_eq!(std::fs::read(&path).unwrap(), original);
}

#[test]
fn text_is_sanitised_and_limited() {
    let dir = TempDir::new("text");
    let path = write(&dir, &Book::new(&invoices()));
    let book = Workbook::open(&path).unwrap();
    let table = book.table("Data").unwrap();
    let tricky = "a\u{0}b\u{1b}c\r\nd _x0041_ é 𝄞 ]]> &amp;";
    let max = "y".repeat(32_767);
    book.append(
        &table,
        &[
            vec![Cell::Empty, text(tricky), Cell::Empty, Cell::Empty],
            vec![Cell::Empty, text(&max), Cell::Empty, Cell::Empty],
        ],
    )
    .unwrap();
    let rows = read_rows(&path, SHEET);
    assert_eq!(
        rows[&4].cells["B4"].text.as_deref(),
        Some("abc_x000D_\nd _x005F_x0041_ é 𝄞 ]]> &amp;")
    );
    // Styled empty cells keep the column formatting.
    assert_eq!(rows[&4].cells["A4"].v, None);
    assert_eq!(rows[&4].cells["A4"].s.as_deref(), Some("1"));
    let table = book.table("Data").unwrap();
    assert_eq!(table.columns[1].samples[1], "abc\r\nd _x0041_ é 𝄞 ]]> &amp;");
    assert_eq!(table.columns[1].samples[0].chars().count(), 80);
}

#[test]
fn busy_and_read_only_workbooks_are_left_alone() {
    let dir = TempDir::new("busy");
    let path = write(&dir, &Book::new(&invoices()));
    let book = Workbook::open(&path).unwrap();
    let table = book.table("Data").unwrap();
    let row = vec![vec![date(2026, 1, 1), text("a"), Cell::Number(1.0), Cell::Bool(true)]];

    let lock = dir.file("~$book.xlsx");
    std::fs::write(&lock, [0u8; 165]).unwrap();
    let error = book.append(&table, &row).unwrap_err();
    assert!(matches!(error, Error::Busy { app: Some("Microsoft Excel"), .. }));
    assert!(error.to_string().contains("Close it"), "{error}");
    std::fs::remove_file(&lock).unwrap();
    let lock = dir.file(".~lock.book.xlsx#");
    std::fs::write(&lock, b"Me,host,user,01.01.2026 10:00,file:///x;").unwrap();
    assert!(matches!(book.append(&table, &row), Err(Error::Busy { app: Some("LibreOffice"), .. })));
    std::fs::remove_file(&lock).unwrap();

    let mut permissions = std::fs::metadata(&path).unwrap().permissions();
    permissions.set_readonly(true);
    std::fs::set_permissions(&path, permissions.clone()).unwrap();
    assert!(matches!(book.append(&table, &row), Err(Error::ReadOnly)));
    #[allow(clippy::permissions_set_readonly_false, reason = "restoring the fixture")]
    permissions.set_readonly(false);
    std::fs::set_permissions(&path, permissions).unwrap();
    book.append(&table, &row).unwrap();
    let leftovers: Vec<_> =
        std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(leftovers, ["book.xlsx"]);
}

#[test]
fn sheet_full() {
    let sheet = ws(&format!(
        r#"<sheetData><row r="1048574">{}{}</row><row r="1048575">{}{}</row></sheetData>"#,
        istr("A1048574", "Key"),
        istr("B1048574", "Value"),
        istr("A1048575", "k"),
        num("B1048575", 0, "1"),
    ));
    let dir = TempDir::new("full");
    let path = write(&dir, &Book::new(&sheet));
    let book = Workbook::open(&path).unwrap();
    let table = book.table("Data").unwrap();
    assert_eq!(table.next_row, 1_048_576);
    let row = || vec![text("k"), Cell::Number(2.0)];
    assert!(matches!(book.append(&table, &[row(), row()]), Err(Error::SheetFull)));
    book.append(&table, &[row()]).unwrap();
    let table = book.table("Data").unwrap();
    assert!(matches!(book.append(&table, &[row()]), Err(Error::SheetFull)));
}

#[test]
fn empty_sheets_get_headers() {
    let dir = TempDir::new("headers");
    let path = write(
        &dir,
        &Book::new(&ws(
            r#"<dimension ref="A1"/><sheetData/><pageMargins left="0.7" right="0.7" top="0.75" bottom="0.75" header="0.3" footer="0.3"/>"#,
        )),
    );
    let book = Workbook::open(&path).unwrap();
    assert!(matches!(book.table("Data"), Err(Error::EmptySheet)));
    let table = book.write_headers("Data", &["Date", "Vendor", "Total"]).unwrap();
    assert_eq!(table.header_row, 1);
    assert_eq!(table.columns.len(), 3);
    assert!(part_text(&path, SHEET).contains(r#"<dimension ref="A1:C1"/><sheetData><row r="1">"#));
    assert!(matches!(book.write_headers("Data", &["Again"]), Err(Error::SheetNotEmpty)));
    book.append(&table, &[vec![date(2026, 1, 1), text("ACME"), Cell::Number(1.0)]]).unwrap();
    assert_eq!(book.table("Data").unwrap().records, 1);
}

#[test]
fn rows_without_positions_and_without_dimension() {
    let sheet = ws(
        r#"<sheetData><row><c t="inlineStr"><is><t>Name</t></is></c><c t="inlineStr"><is><t>Score</t></is></c></row><row><c t="inlineStr"><is><t>Ann</t></is></c><c><v>3</v></c></row></sheetData>"#,
    );
    let dir = TempDir::new("implicit");
    let path = write(&dir, &Book::new(&sheet));
    let book = Workbook::open(&path).unwrap();
    let table = book.table("Data").unwrap();
    book.append(&table, &[vec![text("Bob"), Cell::Number(4.0)]]).unwrap();
    let xml = part_text(&path, SHEET);
    assert!(xml.contains(r#"<row r="3"><c r="A3" t="inlineStr"><is><t>Bob</t></is></c><c r="B3"><v>4</v></c></row></sheetData>"#), "{xml}");
    assert!(!xml.contains("<dimension"));
    let table = book.table("Data").unwrap();
    assert_eq!((table.records, table.next_row), (2, 4));
}

#[test]
fn prefixed_parts_get_prefixed_rows() {
    let sheet = format!(
        r#"<?xml version="1.0" encoding="utf-8"?><x:worksheet xmlns:x="{MAIN}" xmlns:r="{REL}"><x:sheetData><x:row r="1"><x:c r="A1" t="inlineStr"><x:is><x:t>When</x:t></x:is></x:c><x:c r="B1" t="inlineStr"><x:is><x:t>What</x:t></x:is></x:c></x:row></x:sheetData></x:worksheet>"#
    );
    let dir = TempDir::new("prefixed");
    let path = write(&dir, &Book::new(&sheet));
    let book = Workbook::open(&path).unwrap();
    let table = book.table("Data").unwrap();
    book.append(&table, &[vec![date(2026, 1, 1), text("Lunch")]]).unwrap();
    let xml = part_text(&path, SHEET);
    // The date style needed already exists (style 4 is built-in format 14
    // with nothing else set), so it is reused rather than duplicated.
    assert!(xml.contains(r#"<x:row r="2"><x:c r="A2" s="4"><x:v>46023</x:v></x:c><x:c r="B2" t="inlineStr"><x:is><x:t>Lunch</x:t></x:is></x:c></x:row></x:sheetData>"#), "{xml}");
    assert_eq!(book.table("Data").unwrap().columns[0].samples, ["2026-01-01"]);
}

#[test]
fn date1904_workbooks_store_1904_serials() {
    let sheet = ws(&format!(
        "<sheetData><row r=\"1\">{}</row><row r=\"2\">{}</row></sheetData>",
        istr("A1", "Date"),
        num("A2", 1, "0")
    ));
    let dir = TempDir::new("1904");
    let path = write(&dir, &Book::new(&sheet).date1904());
    let book = Workbook::open(&path).unwrap();
    let table = book.table("Data").unwrap();
    book.append(&table, &[vec![date(2026, 3, 14)]]).unwrap();
    assert_eq!(read_rows(&path, SHEET)[&3].cells["A3"].v.as_deref(), Some("44633"));
    assert_eq!(book.table("Data").unwrap().columns[0].samples[0], "2026-03-14");
}

#[test]
fn strict_workbooks_are_not_written() {
    let strict = "http://purl.oclc.org/ooxml/spreadsheetml/main";
    let sheet = format!(
        r#"<worksheet xmlns="{strict}"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>A</t></is></c><c r="B1" t="inlineStr"><is><t>B</t></is></c></row></sheetData></worksheet>"#
    );
    let dir = TempDir::new("strict");
    let path = write(&dir, &Book::new(&sheet));
    let original = std::fs::read(&path).unwrap();
    let book = Workbook::open(&path).unwrap();
    let table = book.table("Data").unwrap();
    assert!(matches!(
        book.append(&table, &[vec![text("a"), text("b")]]),
        Err(Error::Unsupported(_))
    ));
    assert_eq!(std::fs::read(&path).unwrap(), original);
}

#[test]
fn created_workbooks_round_trip() {
    let dir = TempDir::new("create");
    let path = dir.file("new.xlsx");
    let book = Workbook::create(&path, "Faturalar & Co", &["Tarih", "Firma", "Tutar"]).unwrap();
    assert!(matches!(Workbook::create(&path, "X", &["A"]), Err(Error::AlreadyExists)));
    assert!(matches!(
        Workbook::create(&dir.file("bad.xlsx"), "a/b", &["A"]),
        Err(Error::InvalidSheetName { .. })
    ));
    assert!(!dir.file("bad.xlsx").exists());
    assert_eq!(book.sheets()[0].name, "Faturalar & Co");
    assert_eq!(book.default_sheet(), Some("Faturalar & Co"));
    let table = book.table("Faturalar & Co").unwrap();
    assert_eq!(
        table.columns.iter().map(|c| c.header.as_str()).collect::<Vec<_>>(),
        ["Tarih", "Firma", "Tutar"]
    );
    let rows = read_rows(&path, SHEET);
    assert!(rows[&1].cells.values().all(|c| c.s.as_deref() == Some("1")));
    assert!(part_text(&path, SHEET).contains(r#"state="frozen""#));
    book.append(&table, &[vec![date(2026, 3, 14), text("ACME"), Cell::Number(10.0)]]).unwrap();
    let table = book.table("Faturalar & Co").unwrap();
    assert_eq!(table.columns[0].kind, ColumnKind::Date);
    assert_eq!(table.records, 1);
}

#[test]
fn large_sheets_stream() {
    let mut body = String::with_capacity(8 << 20);
    body.push_str(&format!(
        "<sheetData><row r=\"1\">{}{}{}{}</row>",
        istr("A1", "Date"),
        istr("B1", "Vendor"),
        istr("C1", "Amount"),
        istr("D1", "Total")
    ));
    for r in 2..=60_001 {
        body.push_str(&format!(
            r#"<row r="{r}"><c r="A{r}" s="1"><v>{}</v></c><c r="B{r}" t="s"><v>{}</v></c><c r="C{r}" s="2"><v>{}.5</v></c><c r="D{r}" s="2"><f>C{r}*1.2</f><v>1</v></c></row>"#,
            45000 + r % 300,
            r % 3,
            r % 1000
        ));
    }
    body.push_str("</sheetData>");
    let dir = TempDir::new("large");
    let path = write(&dir, &Book::new(&ws(&body)).shared_strings(&["ACME", "Initech", "Umbrella"]));
    let before = raw_entries(&path);
    let started = std::time::Instant::now();
    let book = Workbook::open(&path).unwrap();
    let table = book.table("Data").unwrap();
    assert_eq!((table.records, table.next_row), (60_000, 60_002));
    book.append(&table, &[vec![date(2026, 1, 1), text("x"), Cell::Number(1.0), Cell::Empty]])
        .unwrap();
    // Generous bound: this runs unoptimised in CI; release is far faster.
    assert!(started.elapsed().as_secs() < 30, "{:?}", started.elapsed());
    assert_lossless(&before, &path, &[SHEET, "xl/workbook.xml"], &[]);
    let rows = read_rows(&path, SHEET);
    assert_eq!(rows[&60_002].cells["D60002"].f.as_deref(), Some("C60002*1.2"));
    assert_eq!(rows.len(), 60_002);
}

#[test]
fn appended_files_reopen_after_many_appends() {
    let dir = TempDir::new("many");
    let path = write(&dir, &Book::new(&invoices()));
    let book = Workbook::open(&path).unwrap();
    for i in 0..20 {
        let table = book.table("Data").unwrap();
        book.append(
            &table,
            &[vec![
                date(2026, 1, 1 + i),
                text(&format!("v{i}")),
                Cell::Number(f64::from(i)),
                Cell::Bool(i % 2 == 0),
            ]],
        )
        .unwrap();
    }
    let table = book.table("Data").unwrap();
    assert_eq!((table.records, table.next_row), (22, 24));
    assert!(Path::new(&path).exists());
}
