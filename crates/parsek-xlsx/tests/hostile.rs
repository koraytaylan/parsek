//! Files that are not workbooks, damaged workbooks and hostile packages.

#![allow(clippy::unwrap_used, reason = "tests")]

mod common;

use std::io::Write;

use common::{Book, STYLES, TempDir, istr, write_zip, ws};
use parsek_xlsx::{Error, Workbook};
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

fn open_bytes(bytes: &[u8]) -> Result<Workbook, Error> {
    let dir = TempDir::new("hostile");
    let path = dir.file("file.xlsx");
    std::fs::write(&path, bytes).unwrap();
    Workbook::open(&path)
}

fn hint(result: Result<Workbook, Error>) -> String {
    match result {
        Err(Error::NotXlsx { hint }) => hint.to_owned(),
        other => panic!("expected NotXlsx, got {other:?}"),
    }
}

fn ole(stream_names: &[&str]) -> Vec<u8> {
    let mut bytes = vec![0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
    bytes.resize(1024, 0);
    for name in stream_names {
        bytes.extend(name.encode_utf16().flat_map(u16::to_le_bytes));
        bytes.resize(bytes.len() + 64, 0);
    }
    bytes
}

fn zip_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, content) in entries {
        zip.start_file(*name, SimpleFileOptions::default()).unwrap();
        zip.write_all(content).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

#[test]
fn other_formats_are_named() {
    assert!(hint(open_bytes(&ole(&["Workbook", "SummaryInformation"]))).contains("(.xls)"));
    assert!(hint(open_bytes(&ole(&["WordDocument"]))).contains("older Microsoft Office file"));
    assert!(matches!(
        open_bytes(&ole(&["EncryptionInfo", "EncryptedPackage"])),
        Err(Error::Encrypted)
    ));
    assert!(hint(open_bytes(b"")).contains("empty"));
    assert!(hint(open_bytes(b"Date,Vendor,Total\n2026-01-01,ACME,10\n")).contains("CSV"));
    assert!(hint(open_bytes(b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n")).contains("PDF"));
    assert!(
        hint(open_bytes(b"<html><body><table><tr><td>1</td></tr></table></body></html>"))
            .contains("HTML")
    );
    assert!(hint(open_bytes(b"<?xml version=\"1.0\"?>\n<?mso-application progid=\"Excel.Sheet\"?>\n<Workbook xmlns=\"urn:schemas-microsoft-com:office:spreadsheet\">")).contains("2003 XML"));
    assert!(
        hint(open_bytes(&[0x00, 0xFF, 0x13, 0x37, 0x80, 0x81, 0x02, 0x03]))
            .contains("not an Excel workbook")
    );
    let ods = zip_bytes(&[
        ("mimetype", b"application/vnd.oasis.opendocument.spreadsheet"),
        ("content.xml", b"<x/>"),
    ]);
    assert!(hint(open_bytes(&ods)).contains("OpenDocument spreadsheet"));
    let numbers =
        zip_bytes(&[("Index/Document.iwa", b"\x00\x01"), ("Metadata/Properties.plist", b"x")]);
    assert!(hint(open_bytes(&numbers)).contains("Numbers"));
    assert!(hint(open_bytes(&zip_bytes(&[("readme.txt", b"hi")]))).contains("ZIP archive"));

    let content_types = |main: &str| {
        format!(
            r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Override PartName="/main.xml" ContentType="{main}"/></Types>"#
        )
    };
    let rels = br#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="main.xml"/></Relationships>"#;
    let docx = content_types(
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml",
    );
    let package = zip_bytes(&[
        ("[Content_Types].xml", docx.as_bytes()),
        ("_rels/.rels", rels),
        ("main.xml", b"<w/>"),
    ]);
    assert!(hint(open_bytes(&package)).contains("Word or PowerPoint"));
    let xlsb = content_types("application/vnd.ms-excel.sheet.binary.macroEnabled.main");
    let package = zip_bytes(&[
        ("[Content_Types].xml", xlsb.as_bytes()),
        ("_rels/.rels", rels),
        ("main.xml", b"\x00"),
    ]);
    assert!(hint(open_bytes(&package)).contains(".xlsb"));
    let no_main = zip_bytes(&[("[Content_Types].xml", docx.as_bytes())]);
    assert!(hint(open_bytes(&no_main)).contains("no Excel workbook"));

    let dir = TempDir::new("dir");
    assert!(hint(Workbook::open(dir.path())).contains("folder"));
    assert!(matches!(Workbook::open(&dir.file("missing.xlsx")), Err(Error::Io { .. })));
}

fn table_error(book: &Book) -> Error {
    let dir = TempDir::new("damaged");
    let path = dir.file("book.xlsx");
    book.write(&path);
    match Workbook::open(&path).and_then(|b| b.table("Data")) {
        Err(error) => error,
        Ok(table) => panic!("expected an error, got {table:?}"),
    }
}

#[test]
fn damaged_xml_is_reported_not_trusted() {
    let header = istr("A1", "Name");
    let cases = [
        ("billion laughs", r#"<?xml version="1.0"?><!DOCTYPE lolz [<!ENTITY lol "lol"><!ENTITY lol2 "&lol;&lol;&lol;">]><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>&lol2;</t></is></c></row></sheetData></worksheet>"#.to_owned()),
        ("unknown entity", ws(r#"<sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>&nbsp;</t></is></c></row></sheetData>"#)),
        ("deep nesting", ws(&format!("<sheetData><row r=\"1\">{header}</row></sheetData>{}{}", "<x>".repeat(200), "</x>".repeat(200)))),
        ("row out of range", ws(&format!("<sheetData><row r=\"1\">{header}</row><row r=\"2000000\"/></sheetData>"))),
        ("rows out of order", ws(&format!("<sheetData><row r=\"3\">{header}</row><row r=\"2\"/></sheetData>"))),
        ("bad cell reference", ws(r#"<sheetData><row r="1"><c r="1A"><v>1</v></c></row></sheetData>"#)),
        ("bad number", ws(r#"<sheetData><row r="1"><c r="A1"><v>1,5</v></c></row></sheetData>"#)),
        ("shared string out of range", ws(r#"<sheetData><row r="1"><c r="A1" t="s"><v>7</v></c></row></sheetData>"#)),
        ("unclosed", ws("<sheetData><row r=\"1\">").replace("</worksheet>", "")),
        ("not a worksheet", "<chartsheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\"/>".to_owned()),
    ];
    for (name, sheet) in cases {
        let error = table_error(&Book::new(&sheet));
        assert!(matches!(error, Error::Malformed(_)), "{name}: {error:?}");
        assert!(error.to_string().starts_with("The workbook appears to be damaged"), "{name}");
    }
    let dtd_workbook = Book::new(&ws("<sheetData/>")).workbook_extra("");
    let mut entries = dtd_workbook.entries();
    let workbook = entries.iter_mut().find(|(n, _)| n == "xl/workbook.xml").unwrap();
    let text = String::from_utf8(workbook.1.clone()).unwrap();
    workbook.1 = text
        .replacen("<workbook", "<!DOCTYPE workbook [<!ENTITY x \"y\">]><workbook", 1)
        .into_bytes();
    let dir = TempDir::new("dtd");
    let path = dir.file("book.xlsx");
    write_zip(&path, &entries);
    assert!(matches!(Workbook::open(&path), Err(Error::Malformed(_))));
}

#[test]
fn missing_and_duplicate_parts() {
    let book = Book::new(&ws("<sheetData/>"));
    let mut entries = book.entries();
    entries.retain(|(name, _)| name != "xl/worksheets/sheet1.xml");
    let dir = TempDir::new("missing");
    let path = dir.file("book.xlsx");
    write_zip(&path, &entries);
    assert!(matches!(Workbook::open(&path).unwrap().table("Data"), Err(Error::Malformed(_))));

    let mut entries = book.entries();
    entries.push(("XL/Workbook.xml".into(), b"<x/>".to_vec()));
    write_zip(&path, &entries);
    assert!(matches!(Workbook::open(&path), Err(Error::Malformed(_))));
}

#[test]
fn too_many_entries() {
    let mut entries = Book::new(&ws("<sheetData/>")).entries();
    for i in 0..20_000 {
        entries.push((format!("xl/media/pad{i}.bin"), Vec::new()));
    }
    let dir = TempDir::new("entries");
    let path = dir.file("book.xlsx");
    write_zip(&path, &entries);
    assert!(matches!(Workbook::open(&path), Err(Error::TooLarge { .. })));
}

/// A style sheet padded past the 64 MiB part limit; compresses to ~65 KiB.
fn bomb_entries() -> Vec<(String, Vec<u8>)> {
    let mut styles = STYLES.as_bytes().to_vec();
    styles.resize(styles.len() + (65 << 20), b' ');
    let mut entries = Book::new(&ws("<sheetData/>")).entries();
    entries.iter_mut().find(|(n, _)| n == "xl/styles.xml").unwrap().1 = styles;
    entries
}

#[test]
fn decompression_bombs_are_capped() {
    let dir = TempDir::new("bomb");
    let path = dir.file("book.xlsx");
    write_zip(&path, &bomb_entries());
    assert!(std::fs::metadata(&path).unwrap().len() < 1 << 20);
    let book = Workbook::open(&path).unwrap();
    assert!(matches!(book.table("Data"), Err(Error::TooLarge { .. })));

    // The same bomb with headers claiming a tiny size: the streaming cap
    // (or the ZIP reader's own size check) still stops it.
    let mut bytes = std::fs::read(&path).unwrap();
    patch_uncompressed_size(&mut bytes, b"xl/styles.xml", 1000);
    std::fs::write(&path, &bytes).unwrap();
    let error = Workbook::open(&path).and_then(|b| b.table("Data")).unwrap_err();
    assert!(matches!(error, Error::TooLarge { .. } | Error::Malformed(_)), "{error:?}");
}

/// Rewrites the uncompressed size recorded for `name` in both the local
/// header and the central directory.
fn patch_uncompressed_size(bytes: &mut [u8], name: &[u8], size: u32) {
    let mut i = 0;
    while i + 46 < bytes.len() {
        let signature = &bytes[i..i + 4];
        if signature == b"PK\x03\x04" {
            let len = usize::from(u16::from_le_bytes([bytes[i + 26], bytes[i + 27]]));
            if &bytes[i + 30..i + 30 + len] == name {
                bytes[i + 22..i + 26].copy_from_slice(&size.to_le_bytes());
            }
        } else if signature == b"PK\x01\x02" {
            let len = usize::from(u16::from_le_bytes([bytes[i + 28], bytes[i + 29]]));
            if &bytes[i + 46..i + 46 + len] == name {
                bytes[i + 24..i + 28].copy_from_slice(&size.to_le_bytes());
            }
        }
        i += 1;
    }
}

#[test]
fn corrupt_compressed_data() {
    let dir = TempDir::new("corrupt");
    let path = dir.file("book.xlsx");
    let sheet = ws(&format!(
        "<sheetData><row r=\"1\">{}{}</row></sheetData>",
        istr("A1", "Name"),
        istr("B1", "Score")
    )
    .repeat(1));
    Book::new(&sheet).write(&path);
    let mut bytes = std::fs::read(&path).unwrap();
    // Flip bytes inside the worksheet's compressed data.
    let name = b"xl/worksheets/sheet1.xml";
    let at = bytes.windows(name.len()).position(|w| w == name).unwrap() + name.len() + 8;
    for b in &mut bytes[at..at + 16] {
        *b ^= 0x5A;
    }
    std::fs::write(&path, &bytes).unwrap();
    let error = Workbook::open(&path).and_then(|b| b.table("Data")).unwrap_err();
    assert!(matches!(error, Error::Malformed(_)), "{error:?}");
}
