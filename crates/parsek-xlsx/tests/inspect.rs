//! Layout detection over workbooks shaped like those real producers write.

#![allow(clippy::unwrap_used, clippy::too_many_lines, reason = "tests")]

mod common;

use common::{Book, MAIN, REL, TempDir, istr, num, ws};
use parsek_xlsx::{ColumnKind, Error, Table, Workbook};

fn table_of(book: &Book) -> Result<Table, Error> {
    let dir = TempDir::new("inspect");
    let path = dir.file("book.xlsx");
    book.write(&path);
    Workbook::open(&path)?.table("Data")
}

fn letters(table: &Table) -> Vec<String> {
    table.columns.iter().map(parsek_xlsx::Column::letter).collect()
}

fn headers(table: &Table) -> Vec<&str> {
    table.columns.iter().map(|c| c.header.as_str()).collect()
}

fn kinds(table: &Table) -> Vec<ColumnKind> {
    table.columns.iter().map(|c| c.kind).collect()
}

#[test]
fn header_only_template_uses_column_styles() {
    // Excel: shared-string bold header, column-level number formats.
    let sheet = ws(
        r#"<dimension ref="A1:C1"/><sheetViews><sheetView workbookViewId="0"/></sheetViews><sheetFormatPr defaultRowHeight="15" x14ac:dyDescent="0.25"/><cols><col min="1" max="1" width="12" style="1" customWidth="1"/><col min="3" max="3" width="14" style="2" customWidth="1"/></cols><sheetData><row r="1" spans="1:3" x14ac:dyDescent="0.25"><c r="A1" s="3" t="s"><v>0</v></c><c r="B1" s="3" t="s"><v>1</v></c><c r="C1" s="3" t="s"><v>2</v></c></row></sheetData><pageMargins left="0.7" right="0.7" top="0.75" bottom="0.75" header="0.3" footer="0.3"/>"#,
    );
    let table = table_of(&Book::new(&sheet).shared_strings(&["Date", "Vendor", "Total"])).unwrap();
    assert_eq!(table.header_row, 1);
    assert_eq!(table.next_row, 2);
    assert_eq!(table.records, 0);
    assert_eq!(headers(&table), ["Date", "Vendor", "Total"]);
    assert_eq!(kinds(&table), [ColumnKind::Date, ColumnKind::Any, ColumnKind::Number]);
    assert!(table.columns.iter().all(|c| c.samples.is_empty()));
    assert_eq!(table.blocked_by, None);
}

#[test]
fn preformatted_empty_rows_give_kinds() {
    let sheet = ws(&format!(
        r#"<sheetData><row r="1">{}{}{}{}</row><row r="2"><c r="A2" s="4"/><c r="B2" s="5"/><c r="C2" s="10"/><c r="D2" s="7"/></row><row r="3"><c r="A3" s="4"/><c r="B3" s="5"/><c r="C3" s="10"/><c r="D3" s="7"/></row></sheetData>"#,
        istr("A1", "Date"),
        istr("B1", "Reference"),
        istr("C1", "Amount"),
        istr("D1", "Notes")
    ));
    let table = table_of(&Book::new(&sheet)).unwrap();
    assert_eq!(table.next_row, 2);
    assert_eq!(table.records, 0);
    assert_eq!(
        kinds(&table),
        [ColumnKind::Date, ColumnKind::Text, ColumnKind::Number, ColumnKind::Any]
    );
}

#[test]
fn existing_data_kinds_and_samples() {
    let sheet = ws(&format!(
        r#"<sheetData><row r="1">{h}</row>
<row r="2">{a2}<c r="B2" t="s"><v>0</v></c>{c2}<c r="D2" t="b"><v>1</v></c>{e2}{f2}</row>
<row r="3">{a3}{b3}{c3}<c r="D3" t="b"><v>0</v></c>{e3}{f3}</row>
<row r="4">{a4}{b4}{c4}<c r="D4" t="b"><v>0</v></c>{e4}{f4}</row></sheetData>"#,
        h = ["Date", "Vendor", "Amount", "Paid", "Rate", "Days"]
            .iter()
            .zip(["A1", "B1", "C1", "D1", "E1", "F1"])
            .map(|(t, r)| istr(r, t))
            .collect::<String>(),
        a2 = num("A2", 1, "45306"),
        c2 = num("C2", 2, "1234.5"),
        e2 = num("E2", 6, "0.2"),
        f2 = num("F2", 9, "30"),
        a3 = num("A3", 8, "45323"),
        b3 = istr("B3", "Initech &amp; Sons"),
        c3 = num("C3", 2, "99"),
        e3 = num("E3", 6, "0.07"),
        f3 = num("F3", 9, "14"),
        a4 = num("A4", 1, "45356"),
        b4 = istr("B4", "ACME"),
        c4 = num("C4", 2, "0.1"),
        e4 = num("E4", 6, "0.2"),
        f4 = num("F4", 9, "30"),
    ));
    let table = table_of(&Book::new(&sheet).shared_strings(&["ACME"])).unwrap();
    assert_eq!(table.records, 3);
    assert_eq!(table.next_row, 5);
    assert_eq!(
        kinds(&table),
        [
            ColumnKind::Date,
            ColumnKind::Text,
            ColumnKind::Number,
            ColumnKind::Boolean,
            ColumnKind::Number,
            ColumnKind::Number
        ]
    );
    let samples: Vec<Vec<&str>> =
        table.columns.iter().map(|c| c.samples.iter().map(String::as_str).collect()).collect();
    assert_eq!(samples[0], ["2024-03-05", "2024-02-01", "2024-01-15"]);
    assert_eq!(samples[1], ["ACME", "Initech & Sons"]);
    assert_eq!(samples[2], ["0.1", "99", "1234.5"]);
    assert_eq!(samples[3], ["FALSE", "TRUE"]);
    assert_eq!(samples[4], ["0.2", "0.07"]);
    assert_eq!(samples[5], ["30", "14"]);
}

#[test]
fn rich_text_and_phonetic_headers() {
    let sst = format!(
        r#"<sst xmlns="{MAIN}" count="2" uniqueCount="2"><si><r><rPr><b/></rPr><t>Inv</t></r><r><t xml:space="preserve">oice
   No </t></r></si><si><t>金額</t><rPh sb="0" eb="2"><t>キンガク</t></rPh></si></sst>"#
    );
    let sheet = ws(
        r#"<sheetData><row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1" t="s"><v>1</v></c></row></sheetData>"#,
    );
    let table = table_of(&Book::new(&sheet).shared_strings_xml(&sst)).unwrap();
    assert_eq!(headers(&table), ["Invoice No", "金額"]);
}

#[test]
fn title_rows_above_the_header_are_skipped() {
    let sheet = ws(&format!(
        r#"<sheetData><row r="1">{}</row><row r="2"><c r="A2" s="1"><v>46356</v></c></row><row r="4">{}{}{}{}</row><row r="5">{}{}{}<c r="D5" t="b"><v>1</v></c></row><row r="6">{}{}{}</row></sheetData><mergeCells count="1"><mergeCell ref="A1:D1"/></mergeCells>"#,
        istr("A1", "Invoices 2026"),
        istr("A4", "Date"),
        istr("B4", "Vendor"),
        istr("C4", "Total"),
        istr("D4", "Paid"),
        num("A5", 1, "46000"),
        istr("B5", "ACME"),
        num("C5", 2, "10"),
        num("A6", 1, "46001"),
        istr("B6", "Initech"),
        num("C6", 2, "20"),
    ));
    let table = table_of(&Book::new(&sheet)).unwrap();
    assert_eq!(table.header_row, 4);
    assert_eq!(table.records, 2);
    assert_eq!(table.next_row, 7);
    assert_eq!(headers(&table), ["Date", "Vendor", "Total", "Paid"]);
}

#[test]
fn blank_header_columns_are_skipped_and_text_is_normalised() {
    let sheet = ws(&format!(
        r#"<sheetData><row r="1">{}{}<c r="C1" s="3"/>{}{}</row><row r="2">{}{}{}{}{}</row></sheetData>"#,
        istr("A1", "  Net\n  amount "),
        istr("B1", "Amount"),
        istr("D1", "Amount"),
        istr("E1", "Note"),
        num("A2", 0, "1"),
        num("B2", 0, "2"),
        istr("C2", "stray"),
        num("D2", 0, "3"),
        istr("E2", "x"),
    ));
    let table = table_of(&Book::new(&sheet)).unwrap();
    assert_eq!(letters(&table), ["A", "B", "D", "E"]);
    assert_eq!(headers(&table), ["Net amount", "Amount", "Amount", "Note"]);
}

#[test]
fn hidden_sheets_and_default_sheet() {
    let dir = TempDir::new("hidden");
    let path = dir.file("book.xlsx");
    let header = ws(&format!(
        "<sheetData><row r=\"1\">{}{}</row></sheetData>",
        istr("A1", "A"),
        istr("B1", "B")
    ));
    let empty = ws("<sheetData/>");
    Book::new(&header).hidden().sheet("Empty", &empty).sheet("Ledger", &header).write(&path);
    let book = Workbook::open(&path).unwrap();
    let sheets: Vec<(&str, bool)> =
        book.sheets().iter().map(|s| (s.name.as_str(), s.visible)).collect();
    assert_eq!(sheets, [("Data", false), ("Empty", true), ("Ledger", true)]);
    assert_eq!(book.default_sheet(), Some("Ledger"));
    assert!(book.table("Data").is_ok());
    assert!(matches!(book.table("Empty"), Err(Error::EmptySheet)));
    assert!(matches!(book.table("Nope"), Err(Error::SheetNotFound(name)) if name == "Nope"));

    let path = dir.file("all-empty.xlsx");
    Book::new(&empty).sheet("Second", &empty).write(&path);
    assert_eq!(Workbook::open(&path).unwrap().default_sheet(), Some("Data"));
}

#[test]
fn date1904_samples() {
    let sheet = ws(&format!(
        "<sheetData><row r=\"1\">{}</row><row r=\"2\">{}</row><row r=\"3\">{}</row></sheetData>",
        istr("A1", "Date"),
        num("A2", 1, "0"),
        num("A3", 4, "44000.75"),
    ));
    let table = table_of(&Book::new(&sheet).date1904()).unwrap();
    assert_eq!(table.columns[0].kind, ColumnKind::Date);
    assert_eq!(table.columns[0].samples, ["2024-06-19", "1904-01-01"]);
}

const TABLE_B2_D5: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<table xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" id="1" name="Invoices" displayName="Invoices" ref="B2:D5"><autoFilter ref="B2:D5"/><tableColumns count="3"><tableColumn id="1" name="Date"/><tableColumn id="2" name="Vendor name"/><tableColumn id="3" name="Total"/></tableColumns><tableStyleInfo name="TableStyleMedium2" showFirstColumn="0" showLastColumn="0" showRowStripes="1" showColumnStripes="0"/></table>"#;

#[test]
fn excel_table_defines_the_layout() {
    // A wide title row and a note beside the table would fool a heuristic;
    // the table's ref settles it. Row 5 is an empty table row.
    let sheet = ws(&format!(
        r#"<sheetData><row r="1">{}{}{}{}{}</row><row r="2">{}<c r="C2" t="s"><v>0</v></c>{}</row><row r="3">{}{}{}</row><row r="4">{}{}{}</row><row r="5"><c r="B5" s="1"/><c r="C5"/><c r="D5" s="2"/></row></sheetData><tableParts count="1"><tablePart r:id="rId1"/></tableParts>"#,
        istr("A1", "Quarterly"),
        istr("B1", "report"),
        istr("C1", "of"),
        istr("D1", "all"),
        istr("F1", "invoices"),
        istr("B2", "Date"),
        istr("D2", "Total"),
        num("B3", 1, "46000"),
        istr("C3", "ACME"),
        num("D3", 2, "10"),
        num("B4", 1, "46001"),
        istr("C4", "Initech"),
        num("D4", 2, "20"),
    ));
    let sst = format!(r#"<sst xmlns="{MAIN}" count="1" uniqueCount="1"><si><t/></si></sst>"#);
    let table = table_of(&Book::new(&sheet).table(TABLE_B2_D5).shared_strings_xml(&sst)).unwrap();
    assert_eq!(table.header_row, 2);
    assert_eq!(letters(&table), ["B", "C", "D"]);
    // The empty header cell takes the table column's name.
    assert_eq!(headers(&table), ["Date", "Vendor name", "Total"]);
    assert_eq!(table.records, 2);
    assert_eq!(table.next_row, 5);
}

#[test]
fn totals_row_of_a_table_is_not_data() {
    let table_xml = r#"<table xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" id="1" name="T" displayName="T" ref="A1:B4" totalsRowCount="1"><autoFilter ref="A1:B3"/><tableColumns count="2"><tableColumn id="1" name="Item" totalsRowLabel="Total"/><tableColumn id="2" name="Amount" totalsRowFunction="sum"/></tableColumns></table>"#;
    let sheet = ws(&format!(
        r#"<sheetData><row r="1">{}{}</row><row r="2">{}{}</row><row r="3">{}{}</row><row r="4">{}<c r="B4" s="2"><f>SUBTOTAL(109,T[Amount])</f><v>3</v></c></row></sheetData><tableParts count="1"><tablePart r:id="rId1"/></tableParts>"#,
        istr("A1", "Item"),
        istr("B1", "Amount"),
        istr("A2", "Bolt"),
        num("B2", 2, "1"),
        istr("A3", "Nut"),
        num("B3", 2, "2"),
        istr("A4", "Total"),
    ));
    let table = table_of(&Book::new(&sheet).table(table_xml)).unwrap();
    assert_eq!(table.records, 2);
    assert_eq!(table.next_row, 4);
    assert_eq!(table.blocked_by, None);
    assert_eq!(kinds(&table), [ColumnKind::Text, ColumnKind::Number]);
}

fn ledger(extra_rows: &str) -> String {
    ws(&format!(
        r#"<sheetData><row r="1">{}{}{}</row><row r="2">{}{}{}</row><row r="3">{}{}{}</row><row r="4">{}{}{}</row>{extra_rows}</sheetData>"#,
        istr("A1", "Item"),
        istr("B1", "Qty"),
        istr("C1", "Amount"),
        istr("A2", "Bolt"),
        num("B2", 0, "1"),
        num("C2", 2, "1.5"),
        istr("A3", "Nut"),
        num("B3", 0, "2"),
        num("C3", 2, "2.5"),
        istr("A4", "Gear"),
        num("B4", 0, "3"),
        num("C4", 2, "3.5"),
    ))
}

#[test]
fn trailing_footers_block_appends() {
    let cases = [
        (
            "label",
            format!(r#"<row r="5">{}<c r="C5" s="2"><v>7.5</v></c></row>"#, istr("A5", "Total:")),
            5,
        ),
        (
            "aggregate",
            r#"<row r="5"><c r="C5" s="2"><f>SUM(C2:C4)</f><v>7.5</v></c></row>"#.to_owned(),
            5,
        ),
        (
            "aggregate after a blank row",
            r#"<row r="6"><c r="C6" s="2"><f>SUM(C2:C4)</f></c></row>"#.to_owned(),
            6,
        ),
        (
            "note after a gap",
            format!(r#"<row r="9">{}</row>"#, istr("A9", "Prices include VAT")),
            9,
        ),
        ("merged signature block", r#"<row r="12"><c r="A12" s="7"/></row>"#.to_owned(), 12),
    ];
    for (name, extra, row) in cases {
        let mut sheet = ledger(&extra);
        if name.starts_with("merged") {
            sheet = sheet.replace(
                "</sheetData>",
                "</sheetData><mergeCells count=\"1\"><mergeCell ref=\"A12:C14\"/></mergeCells>",
            );
        }
        let table = table_of(&Book::new(&sheet)).unwrap();
        assert_eq!(table.blocked_by, Some(row), "{name}");
        assert_eq!(table.records, 3, "{name}");
        assert_eq!(table.next_row, 5, "{name}");
    }
}

#[test]
fn blank_rows_inside_data_are_tolerated() {
    let extra = format!(
        r#"<row r="7">{}{}{}</row>"#,
        istr("A7", "Washer"),
        num("B7", 0, "4"),
        num("C7", 2, "0.5")
    );
    let table = table_of(&Book::new(&ledger(&extra))).unwrap();
    assert_eq!(table.records, 4);
    assert_eq!(table.next_row, 8);
    assert_eq!(table.blocked_by, None);
}

#[test]
fn computed_columns() {
    let sheet = ws(&format!(
        r#"<sheetData><row r="1">{}{}{}{}</row><row r="2">{}{}<c r="C2"><f t="shared" ref="C2:C4" si="0">A2*B2</f><v>2</v></c><c r="D2"><f>SUM($C$2:C2)</f><v>2</v></c></row><row r="3">{}{}<c r="C3"><f t="shared" si="0"/><v>6</v></c><c r="D3"><f>SUM($C$2:C3)</f><v>8</v></c></row><row r="4">{}{}<c r="C4"><f t="shared" si="0"/><v>12</v></c><c r="D4"><f>SUM($C$2:C4)</f><v>20</v></c></row></sheetData>"#,
        istr("A1", "Qty"),
        istr("B1", "Price"),
        istr("C1", "Total"),
        istr("D1", "Running"),
        num("A2", 0, "1"),
        num("B2", 0, "2"),
        num("A3", 0, "2"),
        num("B3", 0, "3"),
        num("A4", 0, "3"),
        num("B4", 0, "4"),
    ));
    let table = table_of(&Book::new(&sheet)).unwrap();
    assert_eq!(
        kinds(&table),
        [ColumnKind::Number, ColumnKind::Number, ColumnKind::Computed, ColumnKind::Computed]
    );
    assert_eq!(table.blocked_by, None);
    assert_eq!(table.columns[2].samples, ["12", "6", "2"]);
}

#[test]
fn empty_sheets() {
    for body in [
        "<sheetData/>",
        r#"<dimension ref="A1"/><sheetData></sheetData>"#,
        r#"<sheetData><row r="3" s="7" customFormat="1"><c r="B3" s="7"/></row></sheetData>"#,
    ] {
        assert!(matches!(table_of(&Book::new(&ws(body))), Err(Error::EmptySheet)), "{body}");
    }
}

#[test]
fn no_header_row() {
    let sheet = ws(&format!(
        "<sheetData><row r=\"1\">{}{}</row></sheetData>",
        num("A1", 0, "1"),
        num("B1", 0, "2")
    ));
    assert!(matches!(table_of(&Book::new(&sheet)), Err(Error::NoHeaderRow)));
}

#[test]
fn implicit_row_and_cell_positions_without_dimension() {
    let sheet = ws(
        r#"<sheetData><row><c t="inlineStr"><is><t>Name</t></is></c><c t="inlineStr"><is><t>Score</t></is></c></row><row><c t="inlineStr"><is><t>Ann</t></is></c><c><v>3</v></c></row><row/><row><c t="inlineStr"><is><t>Bob</t></is></c><c><v>4</v></c></row></sheetData>"#,
    );
    let table = table_of(&Book::new(&sheet)).unwrap();
    assert_eq!(table.header_row, 1);
    assert_eq!(table.records, 2);
    assert_eq!(table.next_row, 5);
    assert_eq!(table.columns[1].samples, ["4", "3"]);
}

#[test]
fn prefixed_open_xml_sdk_parts() {
    // The .NET Open XML SDK writes prefixed elements throughout.
    let sheet = format!(
        r#"<?xml version="1.0" encoding="utf-8"?><x:worksheet xmlns:x="{MAIN}" xmlns:r="{REL}"><x:sheetData><x:row r="1"><x:c r="A1" t="inlineStr"><x:is><x:t>When</x:t></x:is></x:c><x:c r="B1" t="inlineStr"><x:is><x:t>What</x:t></x:is></x:c></x:row><x:row r="2"><x:c r="A2" s="1"><x:v>46000</x:v></x:c><x:c r="B2" t="inlineStr"><x:is><x:t>Lunch</x:t></x:is></x:c></x:row></x:sheetData></x:worksheet>"#
    );
    let table = table_of(&Book::new(&sheet)).unwrap();
    assert_eq!(headers(&table), ["When", "What"]);
    assert_eq!(kinds(&table), [ColumnKind::Date, ColumnKind::Text]);
    assert_eq!(table.next_row, 3);
}

#[test]
fn libreoffice_and_google_sheets_shapes() {
    // LibreOffice: explicit "false" attributes, shared strings, `t="str"`
    // formula results, `t="d"` never; Google Sheets: outline properties,
    // custom default heights, no dimension.
    let libre = ws(
        r##"<sheetPr filterMode="false"><pageSetUpPr fitToPage="false"/></sheetPr><dimension ref="A1:C3"/><sheetViews><sheetView showFormulas="false" showGridLines="true" workbookViewId="0"><selection pane="topLeft" activeCell="A1" activeCellId="0" sqref="A1"/></sheetView></sheetViews><sheetFormatPr defaultColWidth="11.53515625" defaultRowHeight="12.8" zeroHeight="false" outlineLevelRow="0" outlineLevelCol="0"/><sheetData><row r="1" customFormat="false" ht="12.8" hidden="false" customHeight="false" outlineLevel="0" collapsed="false"><c r="A1" s="0" t="s"><v>0</v></c><c r="B1" s="0" t="s"><v>1</v></c><c r="C1" s="0" t="s"><v>2</v></c></row><row r="2" customFormat="false" ht="12.8" hidden="false" customHeight="false" outlineLevel="0" collapsed="false"><c r="A2" s="1" t="n"><v>46000</v></c><c r="B2" s="0" t="str"><f aca="false">"#"&amp;A2</f><v>#46000</v></c><c r="C2" s="0" t="b"><v>0</v></c></row></sheetData>"##,
    );
    let table = table_of(&Book::new(&libre).shared_strings(&["Date", "Ref", "Done"])).unwrap();
    assert_eq!(headers(&table), ["Date", "Ref", "Done"]);
    assert_eq!(kinds(&table), [ColumnKind::Date, ColumnKind::Computed, ColumnKind::Boolean]);
    assert_eq!(table.columns[1].samples, ["#46000"]);

    let google = ws(
        r#"<sheetPr><outlinePr summaryBelow="0" summaryRight="0"/></sheetPr><sheetViews><sheetView workbookViewId="0"/></sheetViews><sheetFormatPr customHeight="1" defaultColWidth="12.63" defaultRowHeight="15.75"/><sheetData><row r="1"><c r="A1" s="3" t="s"><v>0</v></c><c r="B1" s="3" t="s"><v>1</v></c></row><row r="2"><c r="A2" s="2"><v>12.5</v></c><c r="B2" s="5" t="s"><v>2</v></c></row></sheetData><drawing r:id="rId1"/>"#,
    );
    let table =
        table_of(&Book::new(&google).shared_strings(&["Amount", "Memo", "Coffee"])).unwrap();
    assert_eq!(kinds(&table), [ColumnKind::Number, ColumnKind::Text]);
    assert_eq!(table.columns[1].samples, ["Coffee"]);
}

#[test]
fn auto_filter_outranks_the_heuristic() {
    // Row 1 is as wide as the real header; only the filter tells them apart.
    let sheet = ws(&format!(
        r#"<sheetData><row r="1">{}{}{}</row><row r="3">{}{}{}</row><row r="4">{}{}{}</row></sheetData><autoFilter ref="A3:C4"/>"#,
        istr("A1", "Report"),
        istr("B1", "Q1"),
        istr("C1", "Draft"),
        istr("A3", "Item"),
        istr("B3", "Qty"),
        istr("C3", "Note"),
        istr("A4", "Bolt"),
        istr("B4", "three"),
        istr("C4", "-"),
    ));
    let table = table_of(&Book::new(&sheet)).unwrap();
    assert_eq!(table.header_row, 3);
    assert_eq!(headers(&table), ["Item", "Qty", "Note"]);
    assert_eq!(table.next_row, 5);
}

#[test]
fn strict_open_xml_is_readable() {
    let strict = "http://purl.oclc.org/ooxml/spreadsheetml/main";
    let sheet = format!(
        r#"<worksheet xmlns="{strict}"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>Day</t></is></c><c r="B1" t="inlineStr"><is><t>Amount</t></is></c></row><row r="2"><c r="A2" t="d"><v>2026-03-14T00:00:00</v></c><c r="B2"><v>5</v></c></row></sheetData></worksheet>"#
    );
    let table = table_of(&Book::new(&sheet)).unwrap();
    assert_eq!(kinds(&table), [ColumnKind::Date, ColumnKind::Number]);
    assert_eq!(table.columns[0].samples, ["2026-03-14"]);
}
