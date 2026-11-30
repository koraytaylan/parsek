//! A minimal PDF writer for tests: just enough structure to place text at
//! exact coordinates with chosen fonts, encodings and stream filters.

#![allow(dead_code, reason = "each test binary uses a different subset of the helpers")]

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// Builds a PDF document object by object.
///
/// Object 1 is the catalog and object 2 the page tree; both are written by
/// [`PdfBuilder::finish`].
pub(crate) struct PdfBuilder {
    /// Object bodies, indexed by object number - 1; `None` = reserved.
    objects: Vec<Option<Vec<u8>>>,
    pages: Vec<usize>,
}

impl Default for PdfBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl PdfBuilder {
    pub(crate) fn new() -> Self {
        Self { objects: vec![None, None], pages: Vec::new() }
    }

    /// Adds an object and returns its number.
    pub(crate) fn add(&mut self, body: impl AsRef<[u8]>) -> usize {
        self.objects.push(Some(body.as_ref().to_vec()));
        self.objects.len()
    }

    /// Reserves an object number to be filled with [`PdfBuilder::set`].
    pub(crate) fn reserve(&mut self) -> usize {
        self.objects.push(None);
        self.objects.len()
    }

    pub(crate) fn set(&mut self, id: usize, body: impl AsRef<[u8]>) {
        self.objects[id - 1] = Some(body.as_ref().to_vec());
    }

    /// Adds a stream object; `dict` holds extra entries without `<< >>`.
    /// With `compress`, the data is wrapped in zlib stored blocks and marked
    /// `/FlateDecode`.
    pub(crate) fn stream(&mut self, dict: &str, data: &[u8], compress: bool) -> usize {
        let (data, filter) = if compress {
            (zlib_stored(data), " /Filter /FlateDecode")
        } else {
            (data.to_vec(), "")
        };
        let mut body =
            format!("<< {dict}{filter} /Length {} >>\nstream\n", data.len()).into_bytes();
        body.extend_from_slice(&data);
        body.extend_from_slice(b"\nendstream");
        self.add(body)
    }

    /// Adds a page with a compressed content stream; `resources` and `extra`
    /// are dictionary entries without `<< >>`.
    pub(crate) fn page(&mut self, resources: &str, content: &[u8], extra: &str) -> usize {
        let content = self.stream("", content, true);
        let page = self.add(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << {resources} >> \
             /Contents {content} 0 R {extra} >>"
        ));
        self.pages.push(page);
        page
    }

    /// Adds an existing page object to the page tree.
    pub(crate) fn push_page(&mut self, page: usize) {
        self.pages.push(page);
    }

    fn catalog_and_tree(&mut self) {
        let kids: String = self.pages.iter().map(|p| format!("{p} 0 R ")).collect();
        self.set(1, "<< /Type /Catalog /Pages 2 0 R >>");
        self.set(2, format!("<< /Type /Pages /Kids [{kids}] /Count {} >>", self.pages.len()));
    }

    /// Writes the document with a classic cross-reference table.
    pub(crate) fn finish(mut self) -> Vec<u8> {
        self.catalog_and_tree();
        let mut out = b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n".to_vec();
        let mut offsets = Vec::new();
        for (index, body) in self.objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n", index + 1).as_bytes());
            out.extend_from_slice(body.as_deref().unwrap_or(b"null"));
            out.extend_from_slice(b"\nendobj\n");
        }
        let xref = out.len();
        let mut table = format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len() + 1);
        for offset in offsets {
            let _ = writeln!(table, "{offset:010} 00000 n ");
        }
        let _ = write!(
            table,
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            self.objects.len() + 1
        );
        out.extend_from_slice(table.as_bytes());
        out
    }

    /// Writes the document PDF 1.5 style: every non-stream object goes into
    /// one compressed object stream, indexed by a cross-reference stream.
    pub(crate) fn finish_with_object_streams(mut self) -> Vec<u8> {
        self.catalog_and_tree();
        let count = self.objects.len();
        let object_stream = count + 1;
        let xref_stream = count + 2;
        let mut out = b"%PDF-1.5\n".to_vec();
        // Entries: (type, field2, field3) per object number 0..=xref_stream.
        let mut entries = vec![(0u8, 0u32, 0xFFFFu16); xref_stream + 1];
        let mut header = String::new();
        let mut packed = Vec::new();
        let mut index = 0u16;
        for (i, body) in self.objects.iter().enumerate() {
            let body = body.as_deref().unwrap_or(b"null");
            let number = i + 1;
            if body.windows(6).any(|w| w == b"stream") {
                entries[number] = (1, out.len() as u32, 0);
                out.extend_from_slice(format!("{number} 0 obj\n").as_bytes());
                out.extend_from_slice(body);
                out.extend_from_slice(b"\nendobj\n");
            } else {
                entries[number] = (2, object_stream as u32, index);
                index += 1;
                let _ = write!(header, "{number} {} ", packed.len());
                packed.extend_from_slice(body);
                packed.push(b'\n');
            }
        }
        let mut data = header.clone().into_bytes();
        data.extend_from_slice(&packed);
        let data = zlib_stored(&data);
        entries[object_stream] = (1, out.len() as u32, 0);
        out.extend_from_slice(
            format!(
                "{object_stream} 0 obj\n<< /Type /ObjStm /N {index} /First {} /Filter /FlateDecode /Length {} >>\nstream\n",
                header.len(),
                data.len()
            )
            .as_bytes(),
        );
        out.extend_from_slice(&data);
        out.extend_from_slice(b"\nendstream\nendobj\n");
        entries[xref_stream] = (1, out.len() as u32, 0);
        let mut table = Vec::new();
        for (kind, field2, field3) in &entries {
            table.push(*kind);
            table.extend_from_slice(&field2.to_be_bytes());
            table.extend_from_slice(&field3.to_be_bytes());
        }
        let start = out.len();
        out.extend_from_slice(
            format!(
                "{xref_stream} 0 obj\n<< /Type /XRef /Size {} /W [1 4 2] /Root 1 0 R /Length {} >>\nstream\n",
                entries.len(),
                table.len()
            )
            .as_bytes(),
        );
        out.extend_from_slice(&table);
        out.extend_from_slice(
            format!("\nendstream\nendobj\nstartxref\n{start}\n%%EOF\n").as_bytes(),
        );
        out
    }
}

/// The standard Helvetica font with `WinAnsi` encoding (no widths: the
/// extractor must use its built-in metrics).
pub(crate) fn helvetica(builder: &mut PdfBuilder) -> usize {
    builder.add("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>")
}

/// Wraps `data` in a zlib stream made of stored (uncompressed) DEFLATE
/// blocks, with a correct header and Adler-32 checksum.
pub(crate) fn zlib_stored(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01];
    let mut chunks = data.chunks(0xFFFF).peekable();
    if chunks.peek().is_none() {
        out.extend_from_slice(&[1, 0, 0, 0xFF, 0xFF]);
    }
    while let Some(chunk) = chunks.next() {
        out.push(u8::from(chunks.peek().is_none()));
        let len = chunk.len() as u16;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(chunk);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in data {
        a = (a + u32::from(byte)) % 65521;
        b = (b + a) % 65521;
    }
    out.extend_from_slice(&(b << 16 | a).to_be_bytes());
    out
}

/// Text-showing content: `BT /F1 size Tf x y Td (text) Tj ET` per entry.
pub(crate) fn text_ops(font: &str, entries: &[(f32, f32, f32, &str)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (size, x, y, text) in entries {
        out.extend_from_slice(format!("BT /{font} {size} Tf {x} {y} Td (").as_bytes());
        out.extend_from_slice(&pdf_string_bytes(text));
        out.extend_from_slice(b") Tj ET\n");
    }
    out
}

/// Encodes `text` as `WinAnsi` bytes for a literal string, escaping delimiters.
pub(crate) fn pdf_string_bytes(text: &str) -> Vec<u8> {
    let mut out = Vec::new();
    for c in text.chars() {
        let byte = match c {
            '\u{20AC}' => 0x80,
            c if (c as u32) < 256 => c as u8,
            _ => b'?',
        };
        if matches!(byte, b'(' | b')' | b'\\') {
            out.push(b'\\');
        }
        out.push(byte);
    }
    out
}

/// Path of a checked-in fixture.
pub(crate) fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join(name)
}

/// A temporary directory removed on drop.
pub(crate) struct TempDir(PathBuf);

impl TempDir {
    pub(crate) fn new(tag: &str) -> Self {
        let unique = format!(
            "parsek-pdf-{tag}-{}-{:?}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        );
        let path = std::env::temp_dir().join(unique);
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A small deterministic PRNG (xorshift64*).
pub(crate) struct Rng(u64);

impl Rng {
    pub(crate) fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    pub(crate) fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    pub(crate) fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

/// A zlib stream of `data` whose trailing run of equal bytes is encoded as
/// fixed-Huffman 258-byte matches at distance 1 (13 bits each), so 64 MiB
/// of padding compress to about 420 KiB. The bytes before the run must be
/// below 144 (fixed literal codes of 8 bits).
pub(crate) fn zero_bomb_after(data: &[u8]) -> Vec<u8> {
    let last = *data.last().unwrap_or(&0);
    let prefix = data.len() - data.iter().rev().take_while(|&&b| b == last).count();
    let len = data.len() - prefix;
    let mut bytes = vec![0x78, 0x01];
    let mut bit = 16usize;
    let mut put = |value: u32, count: usize, msb_first: bool| {
        for i in 0..count {
            let shift = if msb_first { count - 1 - i } else { i };
            if bit.is_multiple_of(8) {
                bytes.push(0);
            }
            let last = bytes.len() - 1;
            bytes[last] |= u8::from(value >> shift & 1 == 1) << (bit % 8);
            bit += 1;
        }
    };
    put(1, 1, false);
    put(1, 2, false);
    for &byte in &data[..=prefix.min(data.len() - 1)] {
        assert!(byte < 144, "literal outside the 8-bit fixed codes");
        put(0x30 + u32::from(byte), 8, true);
    }
    let mut written = 1;
    while written + 258 <= len {
        put(0xC5, 8, true);
        put(0, 5, true);
        written += 258;
    }
    while written < len {
        put(0x30 + u32::from(last), 8, true);
        written += 1;
    }
    put(0, 7, true);
    bytes
}
