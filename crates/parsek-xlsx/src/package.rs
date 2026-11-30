//! The OPC (ZIP) package: format sniffing, bounded part access, content
//! types and relationships.
//!
//! Every part is read through [`Package::read_part`], which caps the
//! decompressed size regardless of what the ZIP headers claim, so a
//! "zip bomb" fails fast with [`Error::TooLarge`] instead of exhausting
//! memory. Nothing is ever extracted to disk.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;

use quick_xml::events::Event;
use zip::result::ZipError;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::error::{Error, LimitExceeded};
use crate::xml::{Ns, XmlReader, attr};

/// Most entries a package may have.
pub(crate) const MAX_ENTRIES: usize = 20_000;
/// Decompressed size cap for a worksheet part.
pub(crate) const MAX_SHEET_BYTES: u64 = 512 << 20;
/// Decompressed size cap for the shared string table.
pub(crate) const MAX_SHARED_STRINGS_BYTES: u64 = 256 << 20;
/// Decompressed size cap for every other XML part we read.
pub(crate) const MAX_PART_BYTES: u64 = 64 << 20;

/// `[Content_Types].xml` part name.
pub(crate) const CONTENT_TYPES: &str = "[Content_Types].xml";

/// Relationship types, matched by their final path segment so transitional
/// (`http://schemas.openxmlformats.org/officeDocument/2006/relationships/…`)
/// and strict (`http://purl.oclc.org/ooxml/officeDocument/relationships/…`)
/// flavours both match.
pub(crate) mod rel_type {
    pub(crate) const OFFICE_DOCUMENT: &str = "officeDocument";
    pub(crate) const WORKSHEET: &str = "worksheet";
    pub(crate) const STYLES: &str = "styles";
    pub(crate) const SHARED_STRINGS: &str = "sharedStrings";
    pub(crate) const CALC_CHAIN: &str = "calcChain";
    pub(crate) const TABLE: &str = "table";
}

/// One relationship of a part.
#[derive(Clone, Debug)]
pub(crate) struct Relationship {
    pub(crate) id: String,
    /// The final path segment of the relationship type URI.
    pub(crate) kind: String,
    /// The resolved target part name (no leading slash), or the raw target
    /// for external relationships.
    pub(crate) target: String,
    pub(crate) external: bool,
}

/// Parsed `[Content_Types].xml`.
#[derive(Debug, Default)]
pub(crate) struct ContentTypes {
    defaults: HashMap<String, String>,
    overrides: HashMap<String, String>,
}

impl ContentTypes {
    /// The content type of a part (name without leading slash).
    pub(crate) fn of(&self, part: &str) -> Option<&str> {
        if let Some(ct) = self.overrides.get(&part_key(part)) {
            return Some(ct);
        }
        let extension = part.rsplit_once('.')?.1.to_ascii_lowercase();
        self.defaults.get(&extension).map(String::as_str)
    }
}

/// An opened workbook package.
pub(crate) struct Package {
    archive: ZipArchive<BufReader<File>>,
    /// Lower-cased part name → entry index.
    index: HashMap<String, usize>,
    pub(crate) content_types: ContentTypes,
}

impl Package {
    /// Opens `path`, identifying non-XLSX files precisely.
    ///
    /// # Errors
    ///
    /// [`Error::NotXlsx`], [`Error::Encrypted`], I/O errors, or
    /// [`Error::Malformed`] for damaged packages.
    pub(crate) fn open(path: &Path) -> Result<Package, Error> {
        // Checked before opening: Windows refuses to open a folder as a file,
        // which would be reported as a permission problem.
        if path.is_dir() {
            return Err(Error::NotXlsx { hint: HINT_DIRECTORY });
        }
        let mut file = File::open(path).map_err(|e| Error::io("opening the workbook", e))?;
        let mut head = [0u8; 512];
        let head_len = read_up_to(&mut file, &mut head)?;
        let head = &head[..head_len];
        if !head.starts_with(b"PK\x03\x04") && !head.starts_with(b"PK\x05\x06") {
            return Err(sniff_non_zip(&mut file, head));
        }
        file.seek(SeekFrom::Start(0)).map_err(|e| Error::io("reading the workbook", e))?;
        let archive = ZipArchive::new(BufReader::new(file)).map_err(|e| match e {
            ZipError::Io(io) => Error::from_read(io),
            other => Error::malformed(format!("invalid ZIP structure ({other})")),
        })?;
        if archive.len() > MAX_ENTRIES {
            return Err(Error::TooLarge { what: "the number of parts", limit: MAX_ENTRIES as u64 });
        }
        if archive.has_duplicate_names() {
            return Err(Error::malformed("the package contains duplicate part names"));
        }
        let mut index = HashMap::with_capacity(archive.len());
        for (i, name) in archive.file_names_raw().enumerate() {
            let name = std::str::from_utf8(name)
                .map_err(|_| Error::malformed("a part name is not valid UTF-8"))?;
            let key = part_key(name);
            if index.insert(key, i).is_some() {
                return Err(Error::malformed("the package contains duplicate part names"));
            }
        }
        let mut package = Package { archive, index, content_types: ContentTypes::default() };
        package.identify()?;
        Ok(package)
    }

    /// Checks that this ZIP is an OOXML package; reads its content types.
    fn identify(&mut self) -> Result<(), Error> {
        if !self.contains(CONTENT_TYPES) {
            if self.contains("mimetype") {
                let mimetype = self.read_part("mimetype", 256, |r| {
                    let mut s = String::new();
                    r.read_to_string(&mut s).map_err(Error::from_read)?;
                    Ok(s)
                })?;
                return Err(Error::NotXlsx {
                    hint: if mimetype.trim() == "application/vnd.oasis.opendocument.spreadsheet" {
                        HINT_ODS
                    } else {
                        HINT_ODF
                    },
                });
            }
            if self.contains("Index/Document.iwa") || self.contains("Index.zip") {
                return Err(Error::NotXlsx { hint: HINT_NUMBERS });
            }
            return Err(Error::NotXlsx { hint: HINT_ZIP });
        }
        self.content_types = self.read_part(CONTENT_TYPES, MAX_PART_BYTES, parse_content_types)?;
        Ok(())
    }

    /// Every part name, in entry order.
    pub(crate) fn part_names(&self) -> Vec<String> {
        self.archive
            .file_names_raw()
            .filter_map(|n| std::str::from_utf8(n).ok())
            .map(|n| n.trim_start_matches('/').to_owned())
            .collect()
    }

    pub(crate) fn contains(&self, part: &str) -> bool {
        self.index.contains_key(&part_key(part))
    }

    /// Entry index of a part.
    pub(crate) fn entry_index(&self, part: &str) -> Option<usize> {
        self.index.get(&part_key(part)).copied()
    }

    /// Streams a part's decompressed bytes to `read`, capped at `limit`.
    ///
    /// # Errors
    ///
    /// [`Error::Malformed`] when the part is missing or corrupt,
    /// [`Error::TooLarge`] past the limit, and whatever `read` returns.
    pub(crate) fn read_part<T>(
        &mut self,
        part: &str,
        limit: u64,
        read: impl FnOnce(&mut dyn BufRead) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let index = self
            .entry_index(part)
            .ok_or_else(|| Error::malformed(format!("the part {part} is missing")))?;
        let file = self.archive.by_index(index).map_err(|e| zip_error(part, e))?;
        if file.encrypted() {
            return Err(Error::Unsupported("the package uses ZIP encryption"));
        }
        if file.size() > limit {
            return Err(Error::TooLarge { what: part_label(part), limit });
        }
        let mut reader = BufReader::with_capacity(
            64 << 10,
            Limited { inner: file, remaining: limit, what: part_label(part), limit },
        );
        read(&mut reader)
    }

    /// Reads and parses a relationships part; a missing part means no
    /// relationships.
    pub(crate) fn relationships(&mut self, source_part: &str) -> Result<Vec<Relationship>, Error> {
        let rels_part = rels_part_for(source_part);
        if !self.contains(&rels_part) {
            return Ok(Vec::new());
        }
        let base = source_part.rsplit_once('/').map_or("", |(dir, _)| dir).to_owned();
        self.read_part(&rels_part, MAX_PART_BYTES, |r| parse_relationships(r, &base))
    }
}

/// A streaming transformation of one part: reads the original content,
/// writes the replacement.
pub(crate) type Transform<'a> =
    Box<dyn FnMut(&mut dyn BufRead, &mut dyn Write) -> Result<(), Error> + 'a>;

/// What happens to a part when the package is rewritten.
pub(crate) enum PartEdit<'a> {
    /// Replace the content (written Deflate-compressed).
    Transform(Transform<'a>),
    /// Leave the part out.
    Remove,
}

impl Package {
    /// Writes a copy of the package to `out`, consuming the package so the
    /// source file is closed before it is replaced. Parts without an edit are
    /// copied raw — compressed bytes, CRC, timestamps, attributes and extra
    /// fields as they are, without decompressing — and every part keeps its
    /// position in the entry order. Edited parts keep their name, timestamp
    /// and attributes and are written with Deflate.
    ///
    /// # Errors
    ///
    /// Read, transform and write errors; an edit naming a missing part.
    pub(crate) fn write_copy<W: Write + Seek>(
        mut self,
        out: W,
        mut edits: HashMap<String, PartEdit<'_>>,
    ) -> Result<W, Error> {
        let names = self
            .archive
            .file_names_raw()
            .map(|n| String::from_utf8(n.to_vec()))
            .collect::<Result<Vec<String>, _>>()
            .map_err(|_| Error::malformed("a part name is not valid UTF-8"))?;
        let mut writer = ZipWriter::new(out);
        for (index, name) in names.into_iter().enumerate() {
            let key = part_key(&name);
            match edits.remove(&key) {
                Some(PartEdit::Remove) => {}
                Some(PartEdit::Transform(mut transform)) => {
                    let file = self.archive.by_index(index).map_err(|e| zip_error(&name, e))?;
                    let options: SimpleFileOptions = file
                        .options()
                        .compression_method(CompressionMethod::Deflated)
                        .large_file(false);
                    let limit =
                        if key.contains("worksheets/") { MAX_SHEET_BYTES } else { MAX_PART_BYTES };
                    writer.start_file(name.as_str(), options).map_err(write_error)?;
                    let mut source = BufReader::with_capacity(
                        64 << 10,
                        Limited { inner: file, remaining: limit, what: part_label(&name), limit },
                    );
                    let mut sink = BufWriter::with_capacity(256 << 10, &mut writer);
                    transform(&mut source, &mut sink)?;
                    sink.flush().map_err(|e| Error::io("writing the workbook", e))?;
                }
                None => {
                    let file = self.archive.by_index_raw(index).map_err(|e| zip_error(&name, e))?;
                    writer.raw_copy_file(file).map_err(write_error)?;
                }
            }
        }
        if let Some(missing) = edits.into_keys().next() {
            return Err(Error::malformed(format!("the part {missing} is missing")));
        }
        writer.set_raw_comment(self.archive.comment().into()).map_err(write_error)?;
        writer.finish().map_err(write_error)
    }
}

fn write_error(error: ZipError) -> Error {
    match error {
        ZipError::Io(io) => Error::io("writing the workbook", io),
        other => Error::malformed(format!("cannot write the package ({other})")),
    }
}

/// The lookup key of a part name: OPC part names compare
/// case-insensitively and percent-encoded (`sheet%201.xml` is the part
/// `sheet 1.xml`), so keys are decoded and lower-cased.
pub(crate) fn part_key(name: &str) -> String {
    percent_decode(name.trim_start_matches('/')).to_ascii_lowercase()
}

/// `xl/workbook.xml` → `xl/_rels/workbook.xml.rels`; `""` → `_rels/.rels`.
pub(crate) fn rels_part_for(part: &str) -> String {
    match part.rsplit_once('/') {
        Some((dir, file)) => format!("{dir}/_rels/{file}.rels"),
        None => format!("_rels/{part}.rels"),
    }
}

fn part_label(part: &str) -> &'static str {
    let lower = part.to_ascii_lowercase();
    if lower.contains("worksheets/") {
        "a worksheet"
    } else if lower.ends_with("sharedstrings.xml") {
        "the shared string table"
    } else {
        "a workbook part"
    }
}

fn zip_error(part: &str, error: ZipError) -> Error {
    match error {
        ZipError::Io(io) => Error::from_read(io),
        ZipError::UnsupportedArchive(what) => {
            Error::malformed(format!("unsupported ZIP feature in {part} ({what})"))
        }
        ZipError::CompressionMethodNotSupported(_) => {
            Error::Unsupported("a part uses an unsupported compression method")
        }
        other => Error::malformed(format!("cannot read {part} ({other})")),
    }
}

/// A reader that fails once more than `limit` bytes come out of it.
struct Limited<R> {
    inner: R,
    remaining: u64,
    what: &'static str,
    limit: u64,
}

impl<R: Read> Read for Limited<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        let n64 = n as u64;
        if n64 > self.remaining {
            return Err(io::Error::other(LimitExceeded { what: self.what, limit: self.limit }));
        }
        self.remaining -= n64;
        Ok(n)
    }
}

fn read_up_to(file: &mut File, buf: &mut [u8]) -> Result<usize, Error> {
    let mut filled = 0;
    while filled < buf.len() {
        match file.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(Error::io("reading the workbook", e)),
        }
    }
    Ok(filled)
}

const HINT_DIRECTORY: &str = "This is a folder, not an Excel workbook. If it is an Apple Numbers \
    document, open it in Numbers and export it as an Excel (.xlsx) file.";
const HINT_EMPTY: &str = "The file is empty. Choose an Excel workbook (.xlsx) or let the app \
    create a new one.";
const HINT_XLS: &str = "This is a legacy Excel 97–2003 workbook (.xls). Open it in your \
    spreadsheet application and save it as an Excel Workbook (.xlsx).";
const HINT_OLE: &str = "This is an older Microsoft Office file, not an Excel workbook (.xlsx). \
    Open it in your spreadsheet application and save it as an Excel Workbook (.xlsx).";
const HINT_ODS: &str = "This is an OpenDocument spreadsheet (.ods). Open it in LibreOffice or \
    your spreadsheet application and save it as an Excel Workbook (.xlsx).";
const HINT_ODF: &str = "This is an OpenDocument file, not a spreadsheet. Choose an Excel \
    workbook (.xlsx).";
const HINT_NUMBERS: &str = "This is an Apple Numbers document. Open it in Numbers and export it \
    as an Excel (.xlsx) file.";
const HINT_ZIP: &str = "This is a ZIP archive, not an Excel workbook. Choose an .xlsx file.";
const HINT_XLSB: &str = "This is an Excel binary workbook (.xlsb). Open it in Excel and save it \
    as an Excel Workbook (.xlsx).";
const HINT_OFFICE_OTHER: &str = "This is a Word or PowerPoint document, not an Excel workbook. \
    Choose an .xlsx file.";
const HINT_NO_WORKBOOK: &str = "This Office package contains no Excel workbook. Choose an .xlsx \
    file.";
const HINT_XML_2003: &str = "This is an Excel 2003 XML spreadsheet. Open it in your \
    spreadsheet application and save it as an Excel Workbook (.xlsx).";
const HINT_HTML: &str = "This is a web page (HTML), even if its name ends in .xls. Open it in \
    your spreadsheet application and save it as an Excel Workbook (.xlsx).";
const HINT_PDF: &str = "This is a PDF document, not a workbook. Choose an Excel workbook (.xlsx) \
    as the target.";
const HINT_TEXT: &str = "This is a plain text or CSV file. Open it in your spreadsheet \
    application and save it as an Excel Workbook (.xlsx).";
const HINT_UNKNOWN: &str = "This file is not an Excel workbook (.xlsx). If it is a spreadsheet \
    in another format, save it as an Excel Workbook (.xlsx).";

/// Hints for packages that are OOXML but not a spreadsheet.
pub(crate) fn hint_for_main_content_type(content_type: &str) -> Option<&'static str> {
    if content_type.contains("spreadsheetml")
        || content_type.contains("ms-excel.sheet.macroEnabled")
        || content_type.contains("ms-excel.template.macroEnabled")
    {
        None
    } else if content_type.contains("ms-excel.sheet.binary") {
        Some(HINT_XLSB)
    } else if content_type.contains("wordprocessingml")
        || content_type.contains("presentationml")
        || content_type.contains("ms-word")
        || content_type.contains("ms-powerpoint")
    {
        Some(HINT_OFFICE_OTHER)
    } else {
        Some(HINT_NO_WORKBOOK)
    }
}

pub(crate) const HINT_MISSING_WORKBOOK: &str = HINT_NO_WORKBOOK;

/// Explains a file that is not a ZIP package.
fn sniff_non_zip(file: &mut File, head: &[u8]) -> Error {
    const OLE: &[u8] = &[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
    if head.is_empty() {
        return Error::NotXlsx { hint: HINT_EMPTY };
    }
    if head.starts_with(OLE) {
        return match ole_kind(file) {
            OleKind::Encrypted => Error::Encrypted,
            OleKind::Excel => Error::NotXlsx { hint: HINT_XLS },
            OleKind::Other => Error::NotXlsx { hint: HINT_OLE },
        };
    }
    if head.starts_with(b"%PDF") {
        return Error::NotXlsx { hint: HINT_PDF };
    }
    let text = String::from_utf8_lossy(head.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(head));
    let lower = text.trim_start().to_ascii_lowercase();
    if lower.starts_with('<') {
        if lower.contains("urn:schemas-microsoft-com:office:spreadsheet")
            || lower.contains("<?mso-application progid=\"excel.sheet\"?>")
        {
            return Error::NotXlsx { hint: HINT_XML_2003 };
        }
        if lower.contains("<html") || lower.contains("<table") || lower.contains("<!doctype html") {
            return Error::NotXlsx { hint: HINT_HTML };
        }
    }
    let printable = head
        .iter()
        .filter(|&&b| b.is_ascii_graphic() || b.is_ascii_whitespace() || b >= 0x80)
        .count();
    if std::str::from_utf8(head).is_ok() && printable * 100 >= head.len() * 95 {
        return Error::NotXlsx { hint: HINT_TEXT };
    }
    Error::NotXlsx { hint: HINT_UNKNOWN }
}

enum OleKind {
    Encrypted,
    Excel,
    Other,
}

/// Classifies an OLE compound file by the stream names in its directory,
/// stored as UTF-16LE. Rather than parse the FAT, scan a bounded prefix of
/// the file for the names: password-protected OOXML has `EncryptionInfo`
/// and `EncryptedPackage` streams, legacy Excel a `Workbook` or `Book`
/// stream.
fn ole_kind(file: &mut File) -> OleKind {
    const SCAN_LIMIT: u64 = 64 << 20;
    let utf16 = |s: &str| s.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>();
    let encrypted = utf16("EncryptedPackage");
    let workbook = utf16("Workbook");
    let book = utf16("Book\0");
    let mut data = Vec::new();
    if file.seek(SeekFrom::Start(0)).is_err()
        || file.take(SCAN_LIMIT).read_to_end(&mut data).is_err()
    {
        return OleKind::Other;
    }
    let contains = |needle: &[u8]| data.windows(needle.len()).any(|w| w == needle);
    if contains(&encrypted) {
        OleKind::Encrypted
    } else if contains(&workbook) || contains(&book) {
        OleKind::Excel
    } else {
        OleKind::Other
    }
}

fn parse_content_types(r: &mut dyn BufRead) -> Result<ContentTypes, Error> {
    let mut types = ContentTypes::default();
    let mut reader = XmlReader::new(r);
    loop {
        match reader.next()? {
            (Ns::Package | Ns::None, _, Event::Start(e) | Event::Empty(e)) => {
                match e.local_name().as_ref() {
                    "Default" => {
                        if let (Some(ext), Some(ct)) =
                            (attr(&e, "Extension")?, attr(&e, "ContentType")?)
                        {
                            types.defaults.insert(ext.to_ascii_lowercase(), ct);
                        }
                    }
                    "Override" => {
                        if let (Some(part), Some(ct)) =
                            (attr(&e, "PartName")?, attr(&e, "ContentType")?)
                        {
                            types.overrides.insert(part_key(&part), ct);
                        }
                    }
                    _ => {}
                }
            }
            (_, _, Event::Eof) => return Ok(types),
            _ => {}
        }
    }
}

fn parse_relationships(r: &mut dyn BufRead, base: &str) -> Result<Vec<Relationship>, Error> {
    let mut rels = Vec::new();
    let mut reader = XmlReader::new(r);
    loop {
        match reader.next()? {
            (Ns::Package | Ns::None, _, Event::Start(e) | Event::Empty(e))
                if e.local_name().as_ref() == "Relationship" =>
            {
                let (Some(id), Some(kind), Some(target)) =
                    (attr(&e, "Id")?, attr(&e, "Type")?, attr(&e, "Target")?)
                else {
                    continue;
                };
                let external = attr(&e, "TargetMode")?.as_deref() == Some("External");
                let kind = kind.rsplit('/').next().unwrap_or_default().to_owned();
                let target = if external { target } else { resolve_target(base, &target) };
                rels.push(Relationship { id, kind, target, external });
                if rels.len() > MAX_ENTRIES {
                    return Err(Error::TooLarge {
                        what: "the number of relationships",
                        limit: MAX_ENTRIES as u64,
                    });
                }
            }
            (_, _, Event::Eof) => return Ok(rels),
            _ => {}
        }
    }
}

/// Resolves a relationship target against the source part's directory:
/// absolute targets start at the package root, `.` and `..` segments are
/// applied, percent-escapes decoded. The result has no leading slash.
pub(crate) fn resolve_target(base: &str, target: &str) -> String {
    let target = percent_decode(target);
    let target = target.split(['#', '?']).next().unwrap_or_default();
    let mut segments: Vec<&str> = Vec::new();
    let joined;
    let path = if let Some(absolute) = target.strip_prefix('/') {
        absolute
    } else {
        joined = if base.is_empty() { target.to_owned() } else { format!("{base}/{target}") };
        &joined
    };
    for segment in path.split(['/', '\\']) {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            s => segments.push(s),
        }
    }
    segments.join("/")
}

fn percent_decode(text: &str) -> String {
    if !text.contains('%') {
        return text.to_owned();
    }
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = bytes.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok());
            if let Some(value) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(value);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_resolve() {
        assert_eq!(resolve_target("xl", "worksheets/sheet1.xml"), "xl/worksheets/sheet1.xml");
        assert_eq!(resolve_target("xl", "/xl/worksheets/s.xml"), "xl/worksheets/s.xml");
        assert_eq!(resolve_target("xl/worksheets", "../tables/table1.xml"), "xl/tables/table1.xml");
        assert_eq!(resolve_target("xl", "./a/../b%20c.xml"), "xl/b c.xml");
        assert_eq!(resolve_target("", "xl/workbook.xml"), "xl/workbook.xml");
        assert_eq!(resolve_target("xl", "../../../x.xml"), "x.xml");
        assert_eq!(rels_part_for("xl/workbook.xml"), "xl/_rels/workbook.xml.rels");
        assert_eq!(rels_part_for(""), "_rels/.rels");
    }
}
