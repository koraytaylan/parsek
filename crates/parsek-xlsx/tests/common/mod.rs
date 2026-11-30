//! Test-side XLSX builder and reader.
//!
//! Fixtures are generated in code: XML written as strings (in the shapes
//! Excel, LibreOffice, Google Sheets and the .NET Open XML SDK produce),
//! zipped with the `zip` crate. The reader is deliberately independent of
//! the crate's own parser so round trips check the bytes actually written.

#![allow(dead_code, unreachable_pub, reason = "shared by several test binaries")]
#![allow(clippy::unwrap_used, clippy::missing_panics_doc, reason = "test helpers")]
#![allow(
    clippy::format_push_string,
    clippy::format_collect,
    clippy::too_many_lines,
    clippy::assigning_clones,
    clippy::case_sensitive_file_extension_comparisons,
    clippy::map_unwrap_or,
    clippy::doc_markdown,
    reason = "a fixture builder that favours readable XML templates over efficiency"
)]

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use quick_xml::XmlVersion;
use quick_xml::events::Event;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime, ZipArchive, ZipWriter};

pub const MAIN: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
pub const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";

/// A unique temporary directory, removed on drop.
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(label: &str) -> TempDir {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir()
            .join(format!("parsek-xlsx-test-{}-{label}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        TempDir(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Cell styles every fixture shares (index = `s`):
/// 0 General, 1 `yyyy-mm-dd`, 2 `"$"#,##0.00`, 3 bold, 4 built-in date 14,
/// 5 text `@`, 6 `0.00%`, 7 bordered General, 8 `[$-F800]dddd, mmmm dd, yyyy`,
/// 9 `0.00 "d"` (a number, not a date), 10 bordered `"$"#,##0.00`.
pub const STYLES: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="x14ac" xmlns:x14ac="http://schemas.microsoft.com/office/spreadsheetml/2009/9/ac"><numFmts count="4"><numFmt numFmtId="164" formatCode="yyyy\-mm\-dd"/><numFmt numFmtId="165" formatCode="&quot;$&quot;#,##0.00"/><numFmt numFmtId="166" formatCode="[$-F800]dddd\,\ mmmm\ dd\,\ yyyy"/><numFmt numFmtId="167" formatCode="0.00 &quot;d&quot;"/></numFmts><fonts count="2"><font><sz val="11"/><name val="Calibri"/></font><font><b/><sz val="11"/><name val="Calibri"/></font></fonts><fills count="2"><fill><patternFill patternType="none"/></fill><fill><patternFill patternType="gray125"/></fill></fills><borders count="2"><border><left/><right/><top/><bottom/><diagonal/></border><border><left style="thin"/><right style="thin"/><top style="thin"/><bottom style="thin"/><diagonal/></border></borders><cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs><cellXfs count="11"><xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/><xf numFmtId="164" fontId="0" fillId="0" borderId="0" xfId="0" applyNumberFormat="1"/><xf numFmtId="165" fontId="0" fillId="0" borderId="0" xfId="0" applyNumberFormat="1"/><xf numFmtId="0" fontId="1" fillId="0" borderId="0" xfId="0" applyFont="1"/><xf numFmtId="14" fontId="0" fillId="0" borderId="0" xfId="0" applyNumberFormat="1"/><xf numFmtId="49" fontId="0" fillId="0" borderId="0" xfId="0" applyNumberFormat="1"/><xf numFmtId="10" fontId="0" fillId="0" borderId="0" xfId="0" applyNumberFormat="1"/><xf numFmtId="0" fontId="0" fillId="0" borderId="1" xfId="0" applyBorder="1"/><xf numFmtId="166" fontId="0" fillId="0" borderId="0" xfId="0" applyNumberFormat="1"/><xf numFmtId="167" fontId="0" fillId="0" borderId="0" xfId="0" applyNumberFormat="1"/><xf numFmtId="165" fontId="0" fillId="0" borderId="1" xfId="0" applyNumberFormat="1" applyBorder="1"><alignment horizontal="right"/></xf></cellXfs><cellStyles count="1"><cellStyle name="Normal" xfId="0" builtinId="0"/></cellStyles></styleSheet>"#;

/// Wraps worksheet content in an Excel-style `<worksheet>` element.
pub fn ws(body: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="{MAIN}" xmlns:r="{REL}" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="x14ac" xmlns:x14ac="http://schemas.microsoft.com/office/spreadsheetml/2009/9/ac">{body}</worksheet>"#
    )
}

/// An inline string cell.
pub fn istr(r: &str, text: &str) -> String {
    format!(r#"<c r="{r}" t="inlineStr"><is><t>{text}</t></is></c>"#)
}

/// A styled number cell.
pub fn num(r: &str, s: u32, v: &str) -> String {
    format!(r#"<c r="{r}" s="{s}"><v>{v}</v></c>"#)
}

/// Builds a workbook package.
#[derive(Clone)]
pub struct Book {
    sheets: Vec<SheetSpec>,
    styles: Option<String>,
    shared_strings: Option<String>,
    date1904: bool,
    calc_chain: Option<String>,
    extra: Vec<(String, Vec<u8>)>,
    workbook_extra: String,
}

#[derive(Clone)]
struct SheetSpec {
    name: String,
    xml: String,
    state: Option<&'static str>,
    tables: Vec<String>,
    part: String,
}

impl Book {
    /// One visible sheet named `Data` with the given worksheet XML.
    pub fn new(sheet_xml: &str) -> Book {
        Book {
            sheets: Vec::new(),
            styles: Some(STYLES.to_owned()),
            shared_strings: None,
            date1904: false,
            calc_chain: None,
            extra: Vec::new(),
            workbook_extra: String::new(),
        }
        .sheet("Data", sheet_xml)
    }

    pub fn sheet(mut self, name: &str, xml: &str) -> Book {
        let n = self.sheets.len() + 1;
        self.sheets.push(SheetSpec {
            name: name.to_owned(),
            xml: xml.to_owned(),
            state: None,
            tables: Vec::new(),
            part: format!("xl/worksheets/sheet{n}.xml"),
        });
        self
    }

    /// Marks the most recently added sheet hidden.
    pub fn hidden(mut self) -> Book {
        self.sheets.last_mut().unwrap().state = Some("hidden");
        self
    }

    /// Attaches an Excel table part to the most recently added sheet.
    pub fn table(mut self, xml: &str) -> Book {
        self.sheets.last_mut().unwrap().tables.push(xml.to_owned());
        self
    }

    pub fn shared_strings(mut self, strings: &[&str]) -> Book {
        let items: String = strings.iter().map(|s| format!("<si><t>{s}</t></si>")).collect();
        self.shared_strings = Some(format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<sst xmlns="{MAIN}" count="{0}" uniqueCount="{0}">{items}</sst>"#,
            strings.len()
        ));
        self
    }

    pub fn shared_strings_xml(mut self, xml: &str) -> Book {
        self.shared_strings = Some(xml.to_owned());
        self
    }

    pub fn no_styles(mut self) -> Book {
        self.styles = None;
        self
    }

    pub fn date1904(mut self) -> Book {
        self.date1904 = true;
        self
    }

    pub fn calc_chain(mut self, xml: &str) -> Book {
        self.calc_chain = Some(xml.to_owned());
        self
    }

    /// Adds an unrelated part (e.g. `docProps/core.xml`, a media file).
    pub fn extra(mut self, name: &str, content: &[u8]) -> Book {
        self.extra.push((name.to_owned(), content.to_vec()));
        self
    }

    /// Raw XML inserted into `workbook.xml` after `<sheets>`.
    pub fn workbook_extra(mut self, xml: &str) -> Book {
        self.workbook_extra = xml.to_owned();
        self
    }

    /// The package's entries, in the order Excel writes them.
    pub fn entries(&self) -> Vec<(String, Vec<u8>)> {
        let mut overrides = String::new();
        let mut workbook_rels = String::new();
        let mut sheets = String::new();
        let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
        let mut table_count = 0;
        let mut sheet_entries = Vec::new();
        for (i, sheet) in self.sheets.iter().enumerate() {
            let id = i + 1;
            overrides.push_str(&format!(
                r#"<Override PartName="/{}" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>"#,
                sheet.part
            ));
            workbook_rels.push_str(&format!(
                r#"<Relationship Id="rId{id}" Type="{REL}/worksheet" Target="{}"/>"#,
                sheet.part.trim_start_matches("xl/")
            ));
            let state = sheet.state.map(|s| format!(r#" state="{s}""#)).unwrap_or_default();
            sheets.push_str(&format!(
                r#"<sheet name="{}" sheetId="{id}"{state} r:id="rId{id}"/>"#,
                sheet.name
            ));
            sheet_entries.push((sheet.part.clone(), sheet.xml.clone().into_bytes()));
            if !sheet.tables.is_empty() {
                let mut rels = String::new();
                for (t, table) in sheet.tables.iter().enumerate() {
                    table_count += 1;
                    let part = format!("xl/tables/table{table_count}.xml");
                    overrides.push_str(&format!(
                        r#"<Override PartName="/{part}" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.table+xml"/>"#
                    ));
                    rels.push_str(&format!(
                        r#"<Relationship Id="rId{}" Type="{REL}/table" Target="../tables/table{table_count}.xml"/>"#,
                        t + 1
                    ));
                    sheet_entries.push((part, table.clone().into_bytes()));
                }
                let file = sheet.part.rsplit('/').next().unwrap();
                sheet_entries.push((
                    format!("xl/worksheets/_rels/{file}.rels"),
                    format!(
                        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">{rels}</Relationships>"#
                    )
                    .into_bytes(),
                ));
            }
        }
        let n = self.sheets.len();
        if self.styles.is_some() {
            overrides.push_str(r#"<Override PartName="/xl/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml"/>"#);
            workbook_rels.push_str(&format!(
                r#"<Relationship Id="rId{}" Type="{REL}/styles" Target="styles.xml"/>"#,
                n + 1
            ));
        }
        if self.shared_strings.is_some() {
            overrides.push_str(r#"<Override PartName="/xl/sharedStrings.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sharedStrings+xml"/>"#);
            workbook_rels.push_str(&format!(r#"<Relationship Id="rId{}" Type="{REL}/sharedStrings" Target="sharedStrings.xml"/>"#, n + 2));
        }
        if self.calc_chain.is_some() {
            overrides.push_str(r#"<Override PartName="/xl/calcChain.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.calcChain+xml"/>"#);
            workbook_rels.push_str(&format!(
                r#"<Relationship Id="rId{}" Type="{REL}/calcChain" Target="calcChain.xml"/>"#,
                n + 3
            ));
        }
        overrides.push_str(r#"<Override PartName="/docProps/core.xml" ContentType="application/vnd.openxmlformats-package.core-properties+xml"/>"#);
        entries.push((
            "[Content_Types].xml".into(),
            format!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Default Extension="png" ContentType="image/png"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>{overrides}</Types>"#
            )
            .into_bytes(),
        ));
        entries.push((
            "_rels/.rels".into(),
            format!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties" Target="docProps/core.xml"/><Relationship Id="rId1" Type="{REL}/officeDocument" Target="xl/workbook.xml"/></Relationships>"#
            )
            .into_bytes(),
        ));
        entries.push((
            "docProps/core.xml".into(),
            br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:creator>Test</dc:creator></cp:coreProperties>"#
                .to_vec(),
        ));
        let workbook_pr =
            if self.date1904 { r#"<workbookPr date1904="1"/>"# } else { "<workbookPr/>" };
        let calc = if self.calc_chain.is_some() { r#"<calcPr calcId="191029"/>"# } else { "" };
        entries.push((
            "xl/workbook.xml".into(),
            format!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<workbook xmlns="{MAIN}" xmlns:r="{REL}">{workbook_pr}<bookViews><workbookView xWindow="0" yWindow="0" windowWidth="28800" windowHeight="12300"/></bookViews><sheets>{sheets}</sheets>{}{calc}</workbook>"#,
                self.workbook_extra
            )
            .into_bytes(),
        ));
        entries.push((
            "xl/_rels/workbook.xml.rels".into(),
            format!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">{workbook_rels}</Relationships>"#
            )
            .into_bytes(),
        ));
        entries.extend(sheet_entries);
        if let Some(styles) = &self.styles {
            entries.push(("xl/styles.xml".into(), styles.clone().into_bytes()));
        }
        if let Some(sst) = &self.shared_strings {
            entries.push(("xl/sharedStrings.xml".into(), sst.clone().into_bytes()));
        }
        if let Some(chain) = &self.calc_chain {
            entries.push(("xl/calcChain.xml".into(), chain.clone().into_bytes()));
        }
        entries.extend(self.extra.iter().cloned());
        entries
    }

    pub fn write(&self, path: &Path) {
        write_zip(path, &self.entries());
    }
}

/// Zips entries (Deflate, fixed timestamp, one stored entry for variety).
pub fn write_zip(path: &Path, entries: &[(String, Vec<u8>)]) {
    let file = std::fs::File::create(path).unwrap();
    let mut zip = ZipWriter::new(file);
    let time = DateTime::from_date_and_time(2024, 5, 17, 10, 30, 0).unwrap();
    for (name, content) in entries {
        let method = if name.ends_with(".png") {
            CompressionMethod::Stored
        } else {
            CompressionMethod::Deflated
        };
        let options =
            SimpleFileOptions::default().compression_method(method).last_modified_time(time);
        zip.start_file(name.as_str(), options).unwrap();
        zip.write_all(content).unwrap();
    }
    zip.finish().unwrap();
}

/// One entry as stored: name, method, CRC, timestamp, compressed bytes.
#[derive(Debug, PartialEq)]
pub struct RawEntry {
    pub name: String,
    pub method: CompressionMethod,
    pub crc: u32,
    pub modified: Option<DateTime>,
    pub data: Vec<u8>,
}

pub fn raw_entries(path: &Path) -> Vec<RawEntry> {
    let mut archive = ZipArchive::new(std::fs::File::open(path).unwrap()).unwrap();
    (0..archive.len())
        .map(|i| {
            let mut file = archive.by_index_raw(i).unwrap();
            let mut data = Vec::new();
            file.read_to_end(&mut data).unwrap();
            RawEntry {
                name: file.name().unwrap().into_owned(),
                method: file.compression(),
                crc: file.crc32(),
                modified: file.last_modified(),
                data,
            }
        })
        .collect()
}

/// The decompressed text of one part.
pub fn part_text(path: &Path, name: &str) -> String {
    let mut archive = ZipArchive::new(std::fs::File::open(path).unwrap()).unwrap();
    let mut file = archive.by_name(name).unwrap();
    let mut text = String::new();
    file.read_to_string(&mut text).unwrap();
    text
}

pub fn has_part(path: &Path, name: &str) -> bool {
    let archive = ZipArchive::new(std::fs::File::open(path).unwrap()).unwrap();
    archive.index_for_name(name).is_some()
}

/// Asserts that every entry not named in `changed` is byte-identical
/// (compressed data, CRC, method, timestamp) and that the entry order is
/// unchanged (except for `removed` entries).
pub fn assert_lossless(before: &[RawEntry], after_path: &Path, changed: &[&str], removed: &[&str]) {
    let after = raw_entries(after_path);
    let expected_names: Vec<&str> =
        before.iter().map(|e| e.name.as_str()).filter(|n| !removed.contains(n)).collect();
    let after_names: Vec<&str> = after.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(after_names, expected_names, "entry order changed");
    for entry in &after {
        if changed.contains(&entry.name.as_str()) {
            continue;
        }
        let original = before.iter().find(|e| e.name == entry.name).unwrap();
        assert_eq!(entry, original, "entry {} was not copied raw", entry.name);
    }
}

/// A cell as written in the worksheet XML.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct XmlCell {
    pub t: Option<String>,
    pub s: Option<String>,
    pub v: Option<String>,
    pub f: Option<String>,
    pub f_attrs: Vec<(String, String)>,
    pub text: Option<String>,
}

/// A row as written: attributes and cells by reference.
#[derive(Clone, Debug, Default)]
pub struct XmlRow {
    pub attrs: BTreeMap<String, String>,
    pub cells: BTreeMap<String, XmlCell>,
    pub cell_order: Vec<String>,
}

/// Parses a worksheet part (namespace-agnostic, by local name) into rows
/// keyed by their `r` attribute.
pub fn read_rows(path: &Path, part: &str) -> BTreeMap<u32, XmlRow> {
    let xml = part_text(path, part);
    let mut reader = quick_xml::Reader::from_str(&xml);
    let mut rows = BTreeMap::new();
    let mut row: Option<(u32, XmlRow)> = None;
    let mut cell: Option<(String, XmlCell)> = None;
    let mut field = String::new();
    loop {
        let event = reader.read_event().unwrap();
        match &event {
            Event::Start(e) | Event::Empty(e) => {
                let attrs: BTreeMap<String, String> = e
                    .attributes()
                    .map(|a| {
                        let a = a.unwrap();
                        (
                            a.key.as_ref().to_owned(),
                            a.normalized_value(XmlVersion::Implicit1_0).unwrap().into_owned(),
                        )
                    })
                    .collect();
                let empty = matches!(event, Event::Empty(_));
                match e.local_name().as_ref() {
                    "row" => {
                        let r = attrs["r"].parse().unwrap();
                        let new = XmlRow { attrs, ..XmlRow::default() };
                        if empty {
                            rows.insert(r, new);
                        } else {
                            row = Some((r, new));
                        }
                    }
                    "c" => {
                        let c = XmlCell {
                            t: attrs.get("t").cloned(),
                            s: attrs.get("s").cloned(),
                            ..XmlCell::default()
                        };
                        let r = attrs["r"].clone();
                        if empty {
                            let row = &mut row.as_mut().unwrap().1;
                            row.cell_order.push(r.clone());
                            row.cells.insert(r, c);
                        } else {
                            cell = Some((r, c));
                        }
                    }
                    "f" => {
                        if let Some((_, c)) = cell.as_mut() {
                            c.f_attrs = attrs.into_iter().collect();
                            c.f = Some(String::new());
                        }
                        field = "f".into();
                    }
                    "v" => field = "v".into(),
                    "t" => field = "t".into(),
                    _ => {}
                }
            }
            Event::Text(t) => {
                if let Some((_, c)) = cell.as_mut() {
                    let text = t.xml10_content().into_owned();
                    match field.as_str() {
                        "f" => c.f.get_or_insert_default().push_str(&text),
                        "v" => c.v.get_or_insert_default().push_str(&text),
                        "t" => c.text.get_or_insert_default().push_str(&text),
                        _ => {}
                    }
                }
            }
            Event::GeneralRef(r) => {
                let resolved = match r.as_ref() {
                    "amp" => "&".to_owned(),
                    "lt" => "<".to_owned(),
                    "gt" => ">".to_owned(),
                    "quot" => "\"".to_owned(),
                    "apos" => "'".to_owned(),
                    other => r
                        .resolve_char_ref()
                        .unwrap()
                        .map(String::from)
                        .unwrap_or_else(|| other.to_owned()),
                };
                if let Some((_, c)) = cell.as_mut() {
                    match field.as_str() {
                        "f" => c.f.get_or_insert_default().push_str(&resolved),
                        "v" => c.v.get_or_insert_default().push_str(&resolved),
                        "t" => c.text.get_or_insert_default().push_str(&resolved),
                        _ => {}
                    }
                }
            }
            Event::End(e) => match e.local_name().as_ref() {
                "c" => {
                    let (r, c) = cell.take().unwrap();
                    let row = &mut row.as_mut().unwrap().1;
                    row.cell_order.push(r.clone());
                    row.cells.insert(r, c);
                }
                "row" => {
                    let (r, done) = row.take().unwrap();
                    rows.insert(r, done);
                }
                "f" | "v" | "t" => field.clear(),
                _ => {}
            },
            Event::Eof => break,
            _ => {}
        }
    }
    rows
}
