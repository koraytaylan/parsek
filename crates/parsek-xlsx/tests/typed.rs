//! Typed headers: columns created with a kind are reported with that kind
//! and format the values appended to them.

#![allow(clippy::unwrap_used, reason = "tests")]

mod common;

use common::{Book, TempDir, part_text, read_rows, ws};
use parsek_xlsx::{Cell, ColumnKind, Date, Error, Workbook};

const SHEET: &str = "xl/worksheets/sheet1.xml";

fn kinds(book: &Workbook, sheet: &str) -> Vec<ColumnKind> {
    book.table(sheet).unwrap().columns.iter().map(|c| c.kind).collect()
}

#[test]
fn created_columns_have_their_kinds_and_formats() {
    let dir = TempDir::new("typed-create");
    let path = dir.file("book.xlsx");
    let columns = [
        ("Date", ColumnKind::Date),
        ("Invoice no.", ColumnKind::Text),
        ("Total", ColumnKind::Number),
        ("Paid", ColumnKind::Boolean),
        ("Notes", ColumnKind::Any),
    ];
    let book = Workbook::create_typed(&path, "Invoices", &columns).unwrap();
    // A boolean column has no format of its own: Any until it has values.
    let expected =
        [ColumnKind::Date, ColumnKind::Text, ColumnKind::Number, ColumnKind::Any, ColumnKind::Any];
    assert_eq!(kinds(&book, "Invoices"), expected);
    let sheet = part_text(&path, SHEET);
    assert!(
        sheet.contains(r#"<col min="1" max="1" width="16" style="2" customWidth="1"/>"#),
        "{sheet}"
    );
    assert!(sheet.contains(r#"<col min="4" max="4" width="12" customWidth="1"/>"#));
    assert!(sheet.contains(r#"state="frozen""#));
    assert!(read_rows(&path, SHEET)[&1].cells.values().all(|c| c.s.as_deref() == Some("1")));

    let styles = part_text(&path, "xl/styles.xml");
    let table = book.table("Invoices").unwrap();
    let row = vec![
        Cell::Date(Date::new(2026, 3, 14).unwrap()),
        Cell::Text("007".into()),
        Cell::Number(1234.5),
        Cell::Bool(true),
        Cell::Text("x".into()),
    ];
    book.append(&table, &[row]).unwrap();
    assert_eq!(part_text(&path, "xl/styles.xml"), styles, "no style was added");
    let r2 = &read_rows(&path, SHEET)[&2];
    assert_eq!(r2.cells["A2"].s.as_deref(), Some("2"));
    assert_eq!(r2.cells["A2"].v.as_deref(), Some("46095"));
    assert_eq!(r2.cells["B2"].s.as_deref(), Some("4"));
    assert_eq!(r2.cells["B2"].text.as_deref(), Some("007"));
    assert_eq!(r2.cells["C2"].s.as_deref(), Some("3"));
    assert_eq!(r2.cells["D2"].t.as_deref(), Some("b"));
    assert_eq!(
        kinds(&book, "Invoices"),
        [
            ColumnKind::Date,
            ColumnKind::Text,
            ColumnKind::Number,
            ColumnKind::Boolean,
            ColumnKind::Text
        ]
    );
    assert_eq!(book.table("Invoices").unwrap().columns[0].samples, ["2026-03-14"]);
}

#[test]
fn untyped_wrappers_stay_untyped() {
    let dir = TempDir::new("typed-wrappers");
    let path = dir.file("book.xlsx");
    let book = Workbook::create(&path, "S", &["A", "B"]).unwrap();
    assert_eq!(kinds(&book, "S"), [ColumnKind::Any, ColumnKind::Any]);
    assert!(!part_text(&path, SHEET).contains("style="));

    let path = dir.file("empty.xlsx");
    Book::new(&ws("<sheetData/>")).write(&path);
    let book = Workbook::open(&path).unwrap();
    let styles = part_text(&path, "xl/styles.xml");
    book.write_headers("Data", &["A", "B"]).unwrap();
    assert_eq!(kinds(&book, "Data"), [ColumnKind::Any, ColumnKind::Any]);
    assert!(!part_text(&path, SHEET).contains("<cols>"));
    assert_eq!(part_text(&path, "xl/styles.xml"), styles);
}

#[test]
fn computed_columns_cannot_be_created() {
    let dir = TempDir::new("typed-computed");
    let path = dir.file("book.xlsx");
    let columns = [("A", ColumnKind::Text), ("B", ColumnKind::Computed)];
    assert!(matches!(
        Workbook::create_typed(&path, "S", &columns),
        Err(Error::InvalidHeaders { .. })
    ));
    assert!(!path.exists());
    Book::new(&ws("<sheetData/>")).write(&path);
    let book = Workbook::open(&path).unwrap();
    let original = std::fs::read(&path).unwrap();
    assert!(matches!(
        book.write_typed_headers("Data", &columns),
        Err(Error::InvalidHeaders { .. })
    ));
    assert_eq!(std::fs::read(&path).unwrap(), original);
}

#[test]
fn typed_headers_on_an_existing_empty_sheet() {
    // Existing column widths are kept, split where a typed column needs
    // its own entry; matching cell styles are reused.
    let sheet = ws(
        r#"<sheetFormatPr defaultRowHeight="15"/><cols><col min="1" max="4" width="20" customWidth="1"/></cols><sheetData/>"#,
    );
    let dir = TempDir::new("typed-headers");
    let path = dir.file("book.xlsx");
    Book::new(&sheet).write(&path);
    let book = Workbook::open(&path).unwrap();
    let columns = [
        ("Date", ColumnKind::Date),
        ("Ref", ColumnKind::Any),
        ("Amount", ColumnKind::Number),
        ("Code", ColumnKind::Text),
        ("Comment", ColumnKind::Text),
    ];
    let table = book.write_typed_headers("Data", &columns).unwrap();
    let kinds: Vec<ColumnKind> = table.columns.iter().map(|c| c.kind).collect();
    assert_eq!(
        kinds,
        [ColumnKind::Date, ColumnKind::Any, ColumnKind::Number, ColumnKind::Text, ColumnKind::Text]
    );
    let xml = part_text(&path, SHEET);
    assert!(
        xml.contains(r#"<cols><col min="1" max="1" width="20" customWidth="1" style="4"/><col min="2" max="2" width="20" customWidth="1"/><col min="3" max="3" width="20" customWidth="1" style="11"/><col min="4" max="4" width="20" customWidth="1" style="5"/><col min="5" max="5" width="16" style="5" customWidth="1"/></cols><sheetData><row r="1">"#),
        "{xml}"
    );
    // Style 4 (short date) and 5 (text) existed already; `#,##0.00` was added.
    let styles = part_text(&path, "xl/styles.xml");
    assert!(styles.contains(r#"<cellXfs count="12">"#));
    assert!(styles.contains(r#"<xf numFmtId="4" fontId="0" fillId="0" borderId="0" xfId="0" applyNumberFormat="1"/></cellXfs>"#));
    let row = vec![
        Cell::Date(Date::new(2026, 1, 2).unwrap()),
        Cell::Text("r".into()),
        Cell::Number(5.0),
        Cell::Text("0042".into()),
        Cell::Empty,
    ];
    book.append(&table, &[row]).unwrap();
    let r2 = &read_rows(&path, SHEET)[&2];
    assert_eq!(r2.cells["A2"].s.as_deref(), Some("4"));
    assert_eq!(r2.cells["C2"].s.as_deref(), Some("11"));
    assert_eq!(r2.cells["D2"].s.as_deref(), Some("5"));
    assert_eq!(r2.cells["E2"].s.as_deref(), Some("5"));
    assert!(part_text(&path, "xl/styles.xml").contains(r#"<cellXfs count="12">"#));
}
