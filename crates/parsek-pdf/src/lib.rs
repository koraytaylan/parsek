//! Layout-preserving text extraction from PDF documents.
//!
//! Parsek turns invoices and bills into spreadsheet rows with a local
//! language model. The model only sees text, so this crate's job is to
//! render a PDF page as plain text that keeps the page's visual structure:
//! lines in reading order (top to bottom, left to right), one line per table
//! row, and columns separated by runs of spaces proportional to the gaps on
//! the page — in the spirit of `pdftotext -layout`. A row such as
//!
//! ```text
//! Widget A            2       10.00       20.00
//! ```
//!
//! lets the model associate labels with values and line-item cells with
//! each other.
//!
//! # Example
//!
//! ```
//! use std::sync::atomic::AtomicBool;
//!
//! // A tiny one-page PDF (cross-reference table omitted; the parser
//! // rebuilds it).
//! let pdf = b"%PDF-1.4
//! 1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj
//! 2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj
//! 3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200]
//!   /Resources << /Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> >>
//!   /Contents 4 0 R >> endobj
//! 4 0 obj << /Length 98 >> stream
//! BT /F1 10 Tf 20 150 Td (Invoice 2026-001) Tj ET
//! BT /F1 10 Tf 20 130 Td (Total) Tj 200 0 Td (120.00) Tj ET
//! endstream endobj
//! trailer << /Root 1 0 R >>
//! %%EOF";
//!
//! let options = parsek_pdf::Options::default();
//! let document = parsek_pdf::extract_bytes(pdf, &options, &AtomicBool::new(false))?;
//! assert_eq!(document.pages.len(), 1);
//! let text = document.text();
//! assert!(text.starts_with("Invoice 2026-001\nTotal"));
//! assert!(text.ends_with("120.00"));
//! # Ok::<(), parsek_pdf::Error>(())
//! ```
//!
//! # Design
//!
//! * **Parsing** is delegated to [`hayro-syntax`](https://docs.rs/hayro-syntax):
//!   cross-reference tables and streams (with repair of broken ones),
//!   object streams and the standard security handler (RC4, AES-128,
//!   AES-256). Stream filters for the content this crate reads are its own
//!   (`filters`, `decode`), because the parser's decoders have no output
//!   limit.
//! * **Interpretation** (`interpret`) is this crate's own: a content-stream
//!   interpreter that tracks only text placement and records every glyph in
//!   device space, honouring the page rotation, the CTM, the text matrix,
//!   font size, horizontal scaling, character and word spacing, rise and
//!   `TJ` kerning. Form `XObjects` run recursively; filled-in form fields
//!   (widget annotations) contribute their appearance text.
//! * **Fonts** (`font`) map character codes to Unicode (`ToUnicode` `CMaps`,
//!   `/Differences` glyph names with an embedded Adobe Glyph List subset for
//!   Latin, Turkish, Greek and Cyrillic, the standard base encodings) and to
//!   widths (`/Widths`, `/W`, built-in standard-14 metrics).
//! * **Layout** (`layout`) clusters glyphs into lines and columns, keeping
//!   the stream order of each text-showing operation so that condensed or
//!   kerned amounts never lose or reorder digits; rotated text (sidebars,
//!   watermarks) is placed after the main text.
//! * **Hygiene** (`text`) expands ligatures, normalises Unicode spaces and
//!   drops control and replacement characters.
//!
//! ## Why this engine
//!
//! The candidates were compared on correctness on real-world invoices,
//! licence and purity (pure Rust, permissive, no system libraries), and the
//! size of the normal dependency tree (`cargo tree -e normal`, crates other
//! than the candidate's own spike):
//!
//! | Candidate | Tree | Verdict |
//! |---|---|---|
//! | `hayro-syntax` 0.9 (no default features) | 2 | **Chosen.** Lazy, fuzzed parser with xref repair, object streams and decryption; no font or layout code, so this crate supplies the interpreter. |
//! | `lopdf` 0.47 (no default features) | 56 | Solid parser with decompression limits, but loads every object eagerly and pulls in `nom`, `thiserror`/`syn`, `RustCrypto`, `rand`, `encoding_rs`, … for the same interpreter work. |
//! | `pdf-extract` 0.12.1 | 60 | Its `OutputDev` does expose per-character positions, but it is built on `lopdf` 0.42 and panics on malformed input in many places (about 100 `unwrap`/`panic!` sites), with no budget or cancellation hooks. |
//! | `hayro-interpret` 0.9 | 56 | Provides glyphs with Unicode and advances, but is a full renderer (paths, shadings, colour management via `moxcms`, font parsing) with no way to stop early. |
//! | `pdf_oxide` 0.3.78 | 143 | Feature-rich but huge (bundled fonts, ML/OCR, many optional systems); far beyond this crate's needs. |
//!
//! # Robustness
//!
//! Input is hostile. The crate never panics on bad input and bounds all
//! work:
//!
//! * the input size ([`Options::max_bytes`]) and page count
//!   ([`Options::max_pages`]);
//! * every stream this crate decodes goes through its own decoders
//!   (`filters`) with a 64 MiB output cap;
//! * object and cross-reference streams, which the parser decodes
//!   internally and without limit, are bounded *before* parsing by a
//!   raw-file check (`guard`) that tokenises every object in the file and
//!   measures every stream the parser could decode that way, with decoders
//!   that never under-estimate the parser's and constant memory; its
//!   guarantees and the residual exposure of encrypted documents are spelled
//!   out in that module;
//! * per-page and per-document budgets for work (operators, `TJ` elements,
//!   shown bytes), recorded glyphs, decoded content and form invocations,
//!   sized so that a hostile document stops within about 1.5 s of release
//!   build time while a 200-page text-heavy document uses a fraction of
//!   them (see `interpret`); exhausting one is an [`Error::Malformed`]
//!   rather than a silent truncation;
//! * a form-nesting limit with cycle detection and a `q`/`Q` stack limit;
//! * the cancellation flag is polled on the same work counter, every 4096
//!   units, including inside a single huge `TJ` array.
//!
//! The third-party parser is additionally wrapped in
//! [`std::panic::catch_unwind`]: a parser bug triggered by a malformed file
//! must surface as [`Error::Malformed`] instead of taking down the
//! application's worker thread. (The default panic hook still prints the
//! panic message; the build must use `panic = "unwind"`, the default.)
//!
//! # Limitations
//!
//! * No OCR: scanned documents without a text layer yield [`Error::NoText`].
//!   Invisible text (rendering mode 3) is kept, so scans that went through
//!   OCR software still work.
//! * Composite fonts without a `ToUnicode` `CMap` and without a predefined
//!   Unicode `CMap` cannot be mapped to Unicode (embedded font programs are
//!   not parsed); their glyphs are dropped.
//! * Vertical writing mode is laid out as horizontal text.
//! * For RC4/AES-128 documents, [`Options::password`] is checked as the user
//!   password only.

mod decode;
mod error;
mod filters;
mod font;
mod guard;
mod interpret;
mod layout;
mod text;

use std::fs::File;
use std::io::Read as _;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use hayro_syntax::{DecryptionError, LoadPdfError, Pdf};

pub use error::Error;
use interpret::{DocumentState, Stop};

/// Documents with fewer non-whitespace characters than this are treated as
/// image-only ([`Error::NoText`]).
const MIN_TEXT_CHARS: usize = 16;
/// The [`Error::Malformed`] detail when a processing budget runs out.
const TOO_COMPLEX: &str = "it needs more processing than is safe for one document";
/// How far into the file the `%PDF-` header may appear.
const HEADER_SEARCH_WINDOW: usize = 1024;

/// Extraction settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Options {
    /// Password for encrypted documents. Documents with an empty user
    /// password open without one.
    pub password: Option<String>,
    /// Documents with more pages are rejected with [`Error::TooManyPages`].
    pub max_pages: usize,
    /// Inputs larger than this many bytes are rejected with
    /// [`Error::TooLarge`] before they are read.
    pub max_bytes: u64,
}

impl Default for Options {
    /// No password, at most 200 pages and 256 MiB.
    fn default() -> Self {
        Self { password: None, max_pages: 200, max_bytes: 256 * 1024 * 1024 }
    }
}

/// The text of a PDF document.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Document {
    /// All pages in document order (pages without text have empty text).
    pub pages: Vec<Page>,
}

/// The text of one page.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Page {
    /// 1-based page number.
    pub number: u32,
    /// Layout text: lines separated by `'\n'`, no trailing spaces, no
    /// leading or trailing blank lines, at most one blank line in a row.
    pub text: String,
}

impl Document {
    /// The text of all pages, separated by a line holding a single form feed
    /// (`'\u{000C}'`).
    pub fn text(&self) -> String {
        let mut out = String::with_capacity(self.pages.iter().map(|p| p.text.len() + 3).sum());
        for (index, page) in self.pages.iter().enumerate() {
            if index > 0 {
                out.push_str("\n\u{000C}\n");
            }
            out.push_str(&page.text);
        }
        out
    }

    /// Number of non-whitespace characters on all pages.
    pub fn char_count(&self) -> usize {
        self.pages.iter().map(|p| p.text.chars().filter(|c| !c.is_whitespace()).count()).sum()
    }
}

/// Extracts the layout text of the PDF file at `path`.
///
/// # Errors
///
/// [`Error::Io`] if the file cannot be read, [`Error::TooLarge`] if it is
/// larger than `options.max_bytes`, and every error of [`extract_bytes`].
pub fn extract(path: &Path, options: &Options, cancel: &AtomicBool) -> Result<Document, Error> {
    let io = |source| Error::Io { path: path.to_path_buf(), source };
    let file = File::open(path).map_err(io)?;
    let size = file.metadata().map_err(io)?.len();
    if size > options.max_bytes {
        return Err(Error::TooLarge { size, limit: options.max_bytes });
    }
    // The file may grow between `metadata` and `read`; never read past the limit.
    let mut data = Vec::with_capacity(usize::try_from(size).unwrap_or(0));
    file.take(options.max_bytes.saturating_add(1)).read_to_end(&mut data).map_err(io)?;
    let read = u64::try_from(data.len()).unwrap_or(u64::MAX);
    if read > options.max_bytes {
        return Err(Error::TooLarge { size: read, limit: options.max_bytes });
    }
    extract_owned(data, options, cancel)
}

/// Extracts the layout text of a PDF held in memory.
///
/// # Errors
///
/// * [`Error::TooLarge`] — `bytes` is longer than `options.max_bytes`;
/// * [`Error::NotPdf`] — there is no `%PDF-` header near the start;
/// * [`Error::Encrypted`] — a password is needed or the given one is wrong;
/// * [`Error::Malformed`] — the file structure cannot be read;
/// * [`Error::TooManyPages`] — more than `options.max_pages` pages;
/// * [`Error::NoText`] — the pages hold (almost) no text, e.g. a scan;
/// * [`Error::Cancelled`] — `cancel` was set.
pub fn extract_bytes(
    bytes: &[u8],
    options: &Options,
    cancel: &AtomicBool,
) -> Result<Document, Error> {
    let size = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    if size > options.max_bytes {
        return Err(Error::TooLarge { size, limit: options.max_bytes });
    }
    extract_owned(bytes.to_vec(), options, cancel)
}

/// Shared implementation; `data` is already within the size limit.
fn extract_owned(data: Vec<u8>, options: &Options, cancel: &AtomicBool) -> Result<Document, Error> {
    let header = data.get(..data.len().min(HEADER_SEARCH_WINDOW)).unwrap_or_default();
    if decode::find(header, b"%PDF-").is_none() {
        return Err(Error::NotPdf);
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::Cancelled);
    }
    guard::check(&data).map_err(|reason| Error::Malformed(reason.into()))?;
    catch_unwind(AssertUnwindSafe(|| extract_pages(data, options, cancel)))
        .unwrap_or_else(|_| Err(Error::Malformed("the PDF parser failed on this file".into())))
}

/// Opens the document and extracts every page.
fn extract_pages(data: Vec<u8>, options: &Options, cancel: &AtomicBool) -> Result<Document, Error> {
    let pdf = Pdf::new_with_password(data, options.password.as_deref().unwrap_or(""))
        .map_err(load_error)?;
    let pages = pdf.pages();
    if pages.is_empty() {
        return Err(Error::Malformed("no pages were found".into()));
    }
    if pages.len() > options.max_pages {
        return Err(Error::TooManyPages { pages: pages.len(), limit: options.max_pages });
    }
    let mut state = DocumentState::default();
    let mut document = Document { pages: Vec::with_capacity(pages.len()) };
    for (page, number) in pages.iter().zip(1u32..) {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let glyphs =
            interpret::page_glyphs(page, &mut state, cancel).map_err(|stop| match stop {
                Stop::Cancelled => Error::Cancelled,
                Stop::Exhausted(budget) => {
                    log::warn!("processing budget exhausted: {budget}");
                    Error::Malformed(TOO_COMPLEX.into())
                }
            })?;
        let text = text::tidy_lines(&layout::layout(&glyphs.glyphs, &glyphs.text));
        document.pages.push(Page { number, text });
    }
    if document.char_count() < MIN_TEXT_CHARS {
        return Err(Error::NoText { pages: u32::try_from(pages.len()).unwrap_or(u32::MAX) });
    }
    Ok(document)
}

/// Maps the parser's load error to this crate's error.
fn load_error(error: LoadPdfError) -> Error {
    match error {
        LoadPdfError::Decryption(DecryptionError::PasswordProtected) => Error::Encrypted,
        LoadPdfError::Decryption(DecryptionError::UnsupportedAlgorithm) => {
            Error::Malformed("it uses an unsupported encryption method".into())
        }
        LoadPdfError::Decryption(_) => Error::Malformed("its encryption data is damaged".into()),
        LoadPdfError::Invalid => Error::Malformed("its file structure could not be read".into()),
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::float_cmp,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    reason = "tests"
)]
mod tests {
    use super::*;

    #[test]
    fn maps_load_errors() {
        assert!(matches!(
            load_error(LoadPdfError::Decryption(DecryptionError::PasswordProtected)),
            Error::Encrypted
        ));
        assert!(matches!(
            load_error(LoadPdfError::Decryption(DecryptionError::UnsupportedAlgorithm)),
            Error::Malformed(_)
        ));
        assert!(matches!(
            load_error(LoadPdfError::Decryption(DecryptionError::MissingIDEntry)),
            Error::Malformed(_)
        ));
        assert!(matches!(load_error(LoadPdfError::Invalid), Error::Malformed(_)));
    }

    #[test]
    fn joins_pages_with_form_feed_lines() {
        let document = Document {
            pages: vec![
                Page { number: 1, text: "a b".into() },
                Page { number: 2, text: String::new() },
                Page { number: 3, text: "c".into() },
            ],
        };
        assert_eq!(document.text(), "a b\n\u{000C}\n\n\u{000C}\nc");
        assert_eq!(document.char_count(), 3);
        assert_eq!(Document::default().text(), "");
    }
}
