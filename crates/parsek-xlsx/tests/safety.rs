//! Regression tests for the cases where a wrong guess would damage the
//! workbook: totals rows that are referenced, concurrent writers, tables
//! with content below them, fill rows, constant formulas, time formats,
//! footers, symbolic links and unusual ZIP shapes.

#![allow(clippy::unwrap_used, clippy::too_many_lines, clippy::format_push_string, reason = "tests")]

mod common;

use std::io::Write;

use common::{Book, TempDir, istr, num, part_text, raw_entries, read_rows, write_zip, ws};
use parsek_xlsx::{Cell, ColumnKind, Date, Error, Workbook};

const SHEET: &str = "xl/worksheets/sheet1.xml";

fn text(s: &str) -> Cell {
    Cell::Text(s.to_owned())
}

fn item(name: &str, qty: f64, amount: f64) -> Vec<Cell> {
    vec![text(name), Cell::Number(qty), Cell::Number(amount)]
}

fn write(dir: &TempDir, book: &Book) -> std::path::PathBuf {
    let path = dir.file("book.xlsx");
    book.write(&path);
    path
}

const TOTALS_TABLE: &str = r#"<table xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" id="1" name="Ledger" displayName="Ledger" ref="A1:C4" totalsRowCount="1"><autoFilter ref="A1:C3"/><tableColumns count="3"><tableColumn id="1" name="Item" totalsRowLabel="Total"/><tableColumn id="2" name="Qty"/><tableColumn id="3" name="Amount" totalsRowFunction="sum"/></tableColumns></table>"#;

/// Item | Qty | Amount with two records and a totals row in row 4, plus
/// `extra` cells appended to row 4 and `below` rows after it.
fn totals_sheet(extra_in_totals_row: &str, below: &str, after: &str) -> String {
    ws(&format!(
        r#"<dimension ref="A1:F9"/><sheetData><row r="1">{}{}{}</row><row r="2">{}{}{}</row><row r="3">{}{}{}</row><row r="4" s="3" customFormat="1">{}<c r="C4" s="2"><f>SUBTOTAL(109,Ledger[Amount])</f><v>30</v></c>{extra_in_totals_row}</row>{below}</sheetData>{after}<tableParts count="1"><tablePart r:id="rId1"/></tableParts>"#,
        istr("A1", "Item"),
        istr("B1", "Qty"),
        istr("C1", "Amount"),
        istr("A2", "Bolt"),
        num("B2", 0, "1"),
        num("C2", 2, "10"),
        istr("A3", "Nut"),
        num("B3", 0, "2"),
        num("C3", 2, "20"),
        istr("A4", "Total"),
    ))
}

#[test]
fn totals_cells_move_alone_and_side_content_stays() {
    // A note beside the totals row, formatting and notes below it: only
    // the table's totals cells move; everything else stays in place.
    let side = istr("F4", "checked");
    let below = format!(
        r#"<row r="5"><c r="A5" s="3"/><c r="F5" t="inlineStr"><is><t>note 5</t></is></c></row><row r="6"><c r="B6"><v/></c>{}</row>"#,
        istr("F6", "note 6")
    );
    let dir = TempDir::new("totals-side");
    let path = write(&dir, &Book::new(&totals_sheet(&side, &below, "")).table(TOTALS_TABLE));
    let book = Workbook::open(&path).unwrap();
    let table = book.table("Data").unwrap();
    assert_eq!((table.next_row, table.blocked_by), (4, None));
    book.append(&table, &[item("Gear", 3.0, 30.0), item("Cog", 4.0, 40.0)]).unwrap();
    let rows = read_rows(&path, SHEET);
    let r4 = &rows[&4];
    assert_eq!(r4.cell_order, ["A4", "B4", "C4", "F4"]);
    assert_eq!(r4.cells["A4"].text.as_deref(), Some("Gear"));
    assert_eq!(r4.cells["F4"].text.as_deref(), Some("checked"));
    assert_eq!(r4.attrs.get("s"), None, "the data row does not keep the totals formatting");
    assert_eq!(rows[&5].cells["A5"].text.as_deref(), Some("Cog"));
    assert_eq!(rows[&5].cells["F5"].text.as_deref(), Some("note 5"));
    let r6 = &rows[&6];
    assert_eq!(r6.cells["A6"].text.as_deref(), Some("Total"));
    assert_eq!(r6.cells["C6"].f.as_deref(), Some("SUBTOTAL(109,Ledger[Amount])"));
    assert_eq!(r6.cells["F6"].text.as_deref(), Some("note 6"));
    assert_eq!(r6.cells["B6"].v.as_deref(), None, "the free cell stays as it was");
    let table_xml = part_text(&path, "xl/tables/table1.xml");
    assert!(
        table_xml.contains(r#"ref="A1:C6""#) && table_xml.contains(r#"<autoFilter ref="A1:C5"/>"#)
    );
    let table = book.table("Data").unwrap();
    assert_eq!((table.records, table.next_row, table.blocked_by), (4, 6, None));
}

#[test]
fn references_to_the_totals_row_are_refused() {
    let summary = ws(
        r#"<sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>Grand</t></is></c><c r="B1"><f>Data!C4</f><v>30</v></c></row></sheetData>"#,
    );
    let cases: Vec<(&str, Book, &str)> = vec![
        (
            "same-sheet formula outside the table",
            Book::new(&totals_sheet(r#"<c r="E4"><f>C4*0.2</f><v>6</v></c>"#, "", "")).table(TOTALS_TABLE),
            "Data!E4",
        ),
        (
            "formula on another sheet",
            Book::new(&totals_sheet("", "", "")).table(TOTALS_TABLE).sheet("Summary", &summary),
            "Summary!B1",
        ),
        (
            "quoted qualified range edge",
            Book::new(&totals_sheet("", "", ""))
                .table(TOTALS_TABLE)
                .sheet("Summary", &summary.replace("Data!C4", "SUM('Data'!$A$4:$C$9)")),
            "Summary!B1",
        ),
        (
            "defined name",
            Book::new(&totals_sheet("", "", ""))
                .table(TOTALS_TABLE)
                .workbook_extra(r#"<definedNames><definedName name="GrandTotal">Data!$C$4</definedName></definedNames>"#),
            "GrandTotal",
        ),
        (
            "conditional format",
            Book::new(&totals_sheet(
                "",
                "",
                r#"<conditionalFormatting sqref="A4:C4"><cfRule type="expression" dxfId="0" priority="1"><formula>TRUE</formula></cfRule></conditionalFormatting>"#,
            ))
            .table(TOTALS_TABLE),
            "conditional format",
        ),
        (
            "data row formula sharing the total",
            Book::new(&totals_sheet("", "", "").replace(
                &num("B3", 0, "2"),
                r#"<c r="B3"><f>C3/$C$4</f><v>0.6</v></c>"#,
            ))
            .table(TOTALS_TABLE),
            "Data!B3",
        ),
    ];
    for (name, book, location) in cases {
        let dir = TempDir::new("totals-ref");
        let path = write(&dir, &book);
        let original = std::fs::read(&path).unwrap();
        let workbook = Workbook::open(&path).unwrap();
        let table = workbook.table("Data").unwrap();
        let error = workbook.append(&table, &[item("Gear", 3.0, 30.0)]).unwrap_err();
        match &error {
            Error::TotalsRowReferenced { location: found } => {
                assert!(found.contains(location), "{name}: {found}");
            }
            other => panic!("{name}: {other:?}"),
        }
        assert!(error.to_string().contains("totals row"), "{name}");
        assert_eq!(std::fs::read(&path).unwrap(), original, "{name}");
    }

    // Ranges across the totals row, whole columns and structured
    // references are unaffected by the move.
    let fine = ws(
        r#"<sheetData><row r="1"><c r="A1"><f>SUM(Data!C2:C9)+SUM(Data!C:C)+Ledger[[#Totals],[Amount]]</f><v>1</v></c></row></sheetData>"#,
    );
    let dir = TempDir::new("totals-fine");
    let path = write(
        &dir,
        &Book::new(&totals_sheet("", "", "")).table(TOTALS_TABLE).sheet("Summary", &fine),
    );
    let workbook = Workbook::open(&path).unwrap();
    let table = workbook.table("Data").unwrap();
    workbook.append(&table, &[item("Gear", 3.0, 30.0)]).unwrap();
}

#[test]
fn concurrent_appends_lose_nothing() {
    let dir = TempDir::new("concurrent");
    let path = dir.file("book.xlsx");
    Workbook::create(&path, "S", &["Name", "Amount"]).unwrap();
    let (threads, appends) = (4, 8);
    let handles: Vec<_> = (0..threads)
        .map(|t| {
            let path = path.clone();
            std::thread::spawn(move || {
                for i in 0..appends {
                    let book = Workbook::open(&path).unwrap();
                    let table = book.table("S").unwrap();
                    book.append(&table, &[vec![text(&format!("t{t}-{i}")), Cell::Number(1.0)]])
                        .unwrap();
                }
            })
        })
        .collect();
    for handle in handles {
        handle.join().unwrap();
    }
    let rows = read_rows(&path, SHEET);
    let mut names: Vec<String> = rows
        .iter()
        .filter(|(r, _)| **r > 1)
        .filter_map(|(r, row)| row.cells.get(&format!("A{r}")).and_then(|c| c.text.clone()))
        .collect();
    names.sort();
    let mut expected: Vec<String> =
        (0..threads).flat_map(|t| (0..appends).map(move |i| format!("t{t}-{i}"))).collect();
    expected.sort();
    assert_eq!(names, expected);
    assert_eq!(Workbook::open(&path).unwrap().table("S").unwrap().records, threads * appends);
    let leftovers: Vec<_> =
        std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(leftovers, ["book.xlsx"]);
}

const INCOME: &str = r#"<table xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" id="1" name="Income" displayName="Income" ref="A1:C3"><autoFilter ref="A1:C3"/><tableColumns count="3"><tableColumn id="1" name="Date"/><tableColumn id="2" name="Income"/><tableColumn id="3" name="Amount"/></tableColumns></table>"#;
const EXPENSES: &str = r#"<table xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" id="2" name="Expenses" displayName="Expenses" ref="A5:C6"><autoFilter ref="A5:C6"/><tableColumns count="3"><tableColumn id="1" name="Date"/><tableColumn id="2" name="Expense"/><tableColumn id="3" name="Amount"/></tableColumns></table>"#;

fn stacked(gap_rows: u32) -> String {
    let expenses_header = 4 + gap_rows;
    ws(&format!(
        r#"<sheetData><row r="1">{}{}{}</row><row r="2">{}{}{}</row><row r="3">{}{}{}</row><row r="{e}">{}{}{}</row><row r="{d}">{}{}{}</row></sheetData><tableParts count="2"><tablePart r:id="rId1"/><tablePart r:id="rId2"/></tableParts>"#,
        istr("A1", "Date"),
        istr("B1", "Income"),
        istr("C1", "Amount"),
        istr("A2", "a"),
        istr("B2", "x"),
        num("C2", 0, "1"),
        istr("A3", "b"),
        istr("B3", "y"),
        num("C3", 0, "2"),
        istr(&format!("A{expenses_header}"), "Date"),
        istr(&format!("B{expenses_header}"), "Expense"),
        istr(&format!("C{expenses_header}"), "Amount"),
        istr(&format!("A{}", expenses_header + 1), "c"),
        istr(&format!("B{}", expenses_header + 1), "z"),
        num(&format!("C{}", expenses_header + 1), 0, "3"),
        e = expenses_header,
        d = expenses_header + 1,
    ))
}

#[test]
fn several_tables_bound_each_other() {
    let dir = TempDir::new("stacked");
    let path = write(&dir, &Book::new(&stacked(1)).table(INCOME).table(EXPENSES));
    let book = Workbook::open(&path).unwrap();
    let table = book.table("Data").unwrap();
    assert_eq!((table.records, table.next_row, table.blocked_by), (2, 4, None));
    let row = || vec![text("d"), text("w"), Cell::Number(9.0)];
    // Only one row fits above the second table.
    let original = std::fs::read(&path).unwrap();
    assert!(matches!(
        book.append(&table, &[row(), row()]),
        Err(Error::NotEnoughRoom { row: 5, available: 1 })
    ));
    assert_eq!(std::fs::read(&path).unwrap(), original);
    assert_eq!(book.append(&table, &[row()]).unwrap().first_row, 4);
    assert!(part_text(&path, "xl/tables/table1.xml").contains(r#"ref="A1:C4""#));
    assert!(part_text(&path, "xl/tables/table2.xml").contains(r#"ref="A5:C6""#));
    // Now the next table starts right below: no room at all.
    let table = book.table("Data").unwrap();
    assert_eq!((table.records, table.next_row, table.blocked_by), (3, 5, Some(5)));
    assert!(matches!(book.append(&table, &[row()]), Err(Error::TrailingContent { row: 5 })));
}

#[test]
fn content_right_below_a_table_blocks_it() {
    let sheet = stacked(1).replace(
        r#"<row r="5">"#,
        r#"<row r="4"><c r="B4" t="inlineStr"><is><t>note</t></is></c></row><row r="5">"#,
    );
    let dir = TempDir::new("below");
    let path = write(&dir, &Book::new(&sheet).table(INCOME));
    let table = Workbook::open(&path).unwrap().table("Data").unwrap();
    assert_eq!((table.records, table.next_row, table.blocked_by), (2, 4, Some(4)));
}

#[test]
fn formula_only_rows_are_fill_rows() {
    // A template with the total pre-filled down (cached 0, as Excel
    // writes) and a running balance with numeric cached values.
    let mut rows = format!(
        r#"<row r="1">{}{}{}{}{}</row><row r="2">{}{}{}<c r="D2"><f>B2*C2</f><v>2</v></c><c r="E2"><f>D2</f><v>2</v></c></row>"#,
        istr("A1", "Item"),
        istr("B1", "Qty"),
        istr("C1", "Price"),
        istr("D1", "Total"),
        istr("E1", "Balance"),
        istr("A2", "a"),
        num("B2", 0, "1"),
        num("C2", 0, "2"),
    );
    for r in 3..20 {
        rows.push_str(&format!(r#"<row r="{r}"><c r="D{r}"><f>B{r}*C{r}</f><v>0</v></c><c r="E{r}"><f>E{}+D{r}</f><v>2</v></c></row>"#, r - 1));
    }
    let dir = TempDir::new("prefill");
    let path = write(&dir, &Book::new(&ws(&format!("<sheetData>{rows}</sheetData>"))));
    let book = Workbook::open(&path).unwrap();
    let table = book.table("Data").unwrap();
    assert_eq!((table.records, table.next_row, table.blocked_by), (1, 3, None));
    assert_eq!(table.columns[3].kind, ColumnKind::Computed);
    assert_eq!(table.columns[4].kind, ColumnKind::Computed);
    book.append(
        &table,
        &[vec![text("b"), Cell::Number(3.0), Cell::Number(4.0), Cell::Empty, Cell::Empty]],
    )
    .unwrap();
    let written = read_rows(&path, SHEET);
    assert_eq!(written[&3].cells["A3"].text.as_deref(), Some("b"));
    assert_eq!(written[&3].cells["D3"].f.as_deref(), Some("B3*C3"));
    assert_eq!(written[&3].cells["E3"].f.as_deref(), Some("E2+D3"));
    assert_eq!(written.len(), 19);
    let table = book.table("Data").unwrap();
    assert_eq!((table.records, table.next_row), (2, 4));
}

#[test]
fn constant_formulas_are_values() {
    let sheet = ws(&format!(
        r#"<sheetData><row r="1">{}{}</row><row r="2">{}<c r="B2" s="2"><f>100+20</f><v>120</v></c></row><row r="3">{}<c r="B3" s="2"><f>12.5*3</f><v>37.5</v></c></row></sheetData>"#,
        istr("A1", "Vendor"),
        istr("B1", "Amount"),
        istr("A2", "a"),
        istr("A3", "b"),
    ));
    let dir = TempDir::new("constant");
    let path = write(&dir, &Book::new(&sheet));
    let book = Workbook::open(&path).unwrap();
    let table = book.table("Data").unwrap();
    assert_eq!(table.columns[1].kind, ColumnKind::Number);
    assert_eq!(table.columns[1].samples, ["37.5", "120"]);
    book.append(&table, &[vec![text("c"), Cell::Number(999.0)]]).unwrap();
    let cell = &read_rows(&path, SHEET)[&4].cells["B4"];
    assert_eq!(
        (cell.v.as_deref(), cell.f.as_deref(), cell.s.as_deref()),
        (Some("999"), None, Some("2"))
    );
}

#[test]
fn time_columns_keep_their_format() {
    let styles = common::STYLES
        .replace(r#"<numFmts count="4">"#, r#"<numFmts count="6"><numFmt numFmtId="168" formatCode="hh:mm"/><numFmt numFmtId="169" formatCode="[h]:mm"/>"#)
        .replace(r#"<cellXfs count="11">"#, r#"<cellXfs count="13">"#)
        .replace("</cellXfs>", r#"<xf numFmtId="168" fontId="0" fillId="0" borderId="0" xfId="0" applyNumberFormat="1"/><xf numFmtId="169" fontId="0" fillId="0" borderId="0" xfId="0" applyNumberFormat="1"/></cellXfs>"#);
    let sheet = ws(&format!(
        "<sheetData><row r=\"1\">{}{}{}</row><row r=\"2\">{}{}{}</row></sheetData>",
        istr("A1", "Day"),
        istr("B1", "Start"),
        istr("C1", "Hours"),
        istr("A2", "d0"),
        num("B2", 11, "0.395833333333333"),
        num("C2", 12, "1.5"),
    ));
    let mut entries = Book::new(&sheet).entries();
    entries.iter_mut().find(|(n, _)| n == "xl/styles.xml").unwrap().1 = styles.into_bytes();
    let dir = TempDir::new("times");
    let path = dir.file("book.xlsx");
    write_zip(&path, &entries);
    let book = Workbook::open(&path).unwrap();
    let table = book.table("Data").unwrap();
    assert_eq!(table.columns[1].kind, ColumnKind::Any);
    assert_eq!(table.columns[1].samples, ["9:30"]);
    assert_eq!(table.columns[2].samples, ["36:00"]);
    let before = part_text(&path, "xl/styles.xml");
    book.append(&table, &[vec![text("d1"), Cell::Number(0.375), Cell::Number(2.25)]]).unwrap();
    let row = &read_rows(&path, SHEET)[&3];
    assert_eq!(row.cells["B3"].s.as_deref(), Some("11"));
    assert_eq!(row.cells["C3"].s.as_deref(), Some("12"));
    assert_eq!(part_text(&path, "xl/styles.xml"), before, "no style was cloned");
}

#[test]
fn footers_and_notes_block_appends() {
    let base = |extra: &str| {
        ws(&format!(
            r#"<sheetData><row r="1">{}{}{}</row><row r="2">{}{}{}</row><row r="3">{}{}{}</row><row r="4">{}{}{}</row>{extra}</sheetData>"#,
            istr("A1", "Date"),
            istr("B1", "Vendor"),
            istr("C1", "Amount"),
            num("A2", 1, "46023"),
            istr("B2", "v0"),
            num("C2", 0, "10"),
            num("A3", 1, "46024"),
            istr("B3", "v1"),
            num("C3", 0, "20"),
            num("A4", 1, "46025"),
            istr("B4", "v2"),
            num("C4", 0, "30"),
        ))
    };
    let cases = [
        (
            "typed total",
            format!(r#"<row r="5">{}{}</row>"#, istr("B5", "Total EUR"), num("C5", 0, "60")),
            Some(5),
        ),
        (
            "grand total with a sum of cells",
            format!(
                r#"<row r="5">{}<c r="C5"><f>C2+C3+C4</f><v>60</v></c></row>"#,
                istr("A5", "Grand Total:")
            ),
            Some(5),
        ),
        (
            "German net sum",
            format!(r#"<row r="5">{}{}</row>"#, istr("A5", "Summe netto"), num("C5", 0, "60")),
            Some(5),
        ),
        (
            "note after a blank row",
            format!(r#"<row r="6">{}</row>"#, istr("A6", "Note: all amounts in EUR, VAT included")),
            Some(6),
        ),
        (
            "full record after a blank row",
            format!(
                r#"<row r="6">{}{}{}</row>"#,
                num("A6", 1, "46026"),
                istr("B6", "v3"),
                num("C6", 0, "40")
            ),
            None,
        ),
        (
            "vendor named like a total word",
            format!(
                r#"<row r="5">{}{}{}</row>"#,
                num("A5", 1, "46026"),
                istr("B5", "Totally Fresh Ltd"),
                num("C5", 0, "40")
            ),
            None,
        ),
    ];
    for (name, extra, blocked) in cases {
        let dir = TempDir::new("footers");
        let path = write(&dir, &Book::new(&base(&extra)));
        let book = Workbook::open(&path).unwrap();
        let table = book.table("Data").unwrap();
        assert_eq!(table.blocked_by, blocked, "{name}");
        let result = book.append(
            &table,
            &[vec![Cell::Date(Date::new(2026, 2, 1).unwrap()), text("n"), Cell::Number(1.0)]],
        );
        assert_eq!(result.is_ok(), blocked.is_none(), "{name}: {result:?}");
    }
}

#[test]
fn inspection_and_append_agree_on_free_cells() {
    // `<v/>` is an empty value: free for both the reader and the writer.
    let sheet = ws(&format!(
        r#"<sheetData><row r="1">{}{}</row><row r="2">{}{}</row><row r="3"><c r="A3" s="7"/><c r="B3"><v/></c></row></sheetData>"#,
        istr("A1", "Vendor"),
        istr("B1", "Amount"),
        istr("A2", "a"),
        num("B2", 0, "1"),
    ));
    let dir = TempDir::new("agree");
    let path = write(&dir, &Book::new(&sheet));
    let book = Workbook::open(&path).unwrap();
    let table = book.table("Data").unwrap();
    assert_eq!((table.next_row, table.blocked_by), (3, None));
    book.append(&table, &[vec![text("b"), Cell::Number(2.0)]]).unwrap();
    let row = &read_rows(&path, SHEET)[&3];
    assert_eq!(row.cells["A3"].text.as_deref(), Some("b"));
    assert_eq!(row.cells["B3"].v.as_deref(), Some("2"));
}

#[cfg(unix)]
#[test]
fn symbolic_links_update_their_target() {
    let dir = TempDir::new("symlink");
    std::fs::create_dir(dir.file("real")).unwrap();
    let target = dir.file("real").join("book.xlsx");
    Workbook::create(&target, "S", &["Name", "Amount"]).unwrap();
    let link = dir.file("link.xlsx");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let book = Workbook::open(&link).unwrap();
    let table = book.table("S").unwrap();
    book.append(&table, &[vec![text("x"), Cell::Number(1.0)]]).unwrap();
    assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
    assert_eq!(Workbook::open(&target).unwrap().table("S").unwrap().records, 1);
    // An Excel lock file next to the real file is honoured too.
    std::fs::write(dir.file("real").join("~$book.xlsx"), [0u8; 165]).unwrap();
    assert!(matches!(
        book.append(&table, &[vec![text("y"), Cell::Number(2.0)]]),
        Err(Error::Busy { .. })
    ));
}

#[test]
fn unusual_zip_shapes_round_trip() {
    let sheet = ws(&format!(
        "<sheetData><row r=\"1\">{}{}</row></sheetData>",
        istr("A1", "Name"),
        istr("B1", "Amount")
    ));
    let entries = Book::new(&sheet).entries();
    let dir = TempDir::new("zips");
    // ZIP64 records for every entry, and a streamed archive with data
    // descriptors.
    for (name, streamed) in [("zip64.xlsx", false), ("descriptors.xlsx", true)] {
        let path = dir.file(name);
        let file = std::fs::File::create(&path).unwrap();
        let options = zip::write::SimpleFileOptions::default().large_file(!streamed);
        if streamed {
            let mut zip = zip::ZipWriter::new_stream(file);
            for (part, content) in &entries {
                zip.start_file(part.as_str(), options).unwrap();
                zip.write_all(content).unwrap();
            }
            zip.finish().unwrap();
        } else {
            let mut zip = zip::ZipWriter::new(file);
            for (part, content) in &entries {
                zip.start_file(part.as_str(), options).unwrap();
                zip.write_all(content).unwrap();
            }
            zip.finish().unwrap();
        }
        let before = raw_entries(&path);
        let book = Workbook::open(&path).unwrap();
        let table = book.table("Data").unwrap();
        book.append(&table, &[vec![text("x"), Cell::Number(1.0)]]).unwrap();
        common::assert_lossless(&before, &path, &[SHEET], &[]);
        assert_eq!(book.table("Data").unwrap().records, 1, "{name}");
    }
}

#[test]
fn percent_encoded_part_names() {
    let sheet = ws(&format!(
        "<sheetData><row r=\"1\">{}{}</row></sheetData>",
        istr("A1", "Name"),
        istr("B1", "Amount")
    ));
    let mut entries = Book::new(&sheet).entries();
    for (name, content) in &mut entries {
        if name == SHEET {
            *name = "xl/worksheets/sheet%201.xml".into();
        } else if name == "xl/_rels/workbook.xml.rels" || name == "[Content_Types].xml" {
            *content = String::from_utf8(content.clone())
                .unwrap()
                .replace("sheet1.xml", "sheet%201.xml")
                .into_bytes();
        }
    }
    let dir = TempDir::new("percent");
    let path = dir.file("book.xlsx");
    write_zip(&path, &entries);
    let book = Workbook::open(&path).unwrap();
    let table = book.table("Data").unwrap();
    book.append(&table, &[vec![text("x"), Cell::Number(1.0)]]).unwrap();
    assert_eq!(book.table("Data").unwrap().records, 1);
    assert!(part_text(&path, "xl/worksheets/sheet%201.xml").contains("<t>x</t>"));
}

#[test]
fn text_limit_counts_characters_not_escapes() {
    let dir = TempDir::new("limit");
    let path = dir.file("book.xlsx");
    let book = Workbook::create(&path, "S", &["Note"]).unwrap();
    let table = book.table("S").unwrap();
    // 30,000 characters whose carriage returns become 7-byte escapes.
    book.append(&table, &[vec![text(&"line\r\n".repeat(5000))]]).unwrap();
    let table = book.table("S").unwrap();
    assert!(matches!(
        book.append(&table, &[vec![text(&"x".repeat(32_768))]]),
        Err(Error::InvalidValue { .. })
    ));
    assert!(matches!(
        Workbook::create(&dir.file("h.xlsx"), "S", &["\u{1}"]),
        Err(Error::InvalidHeaders { .. })
    ));
}

#[test]
fn filter_database_name_follows_the_auto_filter() {
    let sheet = ws(&format!(
        r#"<sheetData><row r="1">{}{}</row><row r="2">{}{}</row></sheetData><autoFilter ref="A1:B2"/>"#,
        istr("A1", "Name"),
        istr("B1", "Amount"),
        istr("A2", "a"),
        num("B2", 0, "1"),
    ));
    let book = Book::new(&sheet).workbook_extra(
        r#"<definedNames><definedName name="_xlnm._FilterDatabase" localSheetId="0" hidden="1">Data!$A$1:$B$2</definedName></definedNames>"#,
    );
    let dir = TempDir::new("filterdb");
    let path = write(&dir, &book);
    let workbook = Workbook::open(&path).unwrap();
    let table = workbook.table("Data").unwrap();
    workbook.append(&table, &[vec![text("b"), Cell::Number(2.0)]]).unwrap();
    assert!(part_text(&path, SHEET).contains(r#"<autoFilter ref="A1:B3"/>"#));
    let workbook_xml = part_text(&path, "xl/workbook.xml");
    assert!(workbook_xml.contains(r#"hidden="1">Data!$A$1:$B$3</definedName>"#), "{workbook_xml}");
}
