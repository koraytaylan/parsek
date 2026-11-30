//! The pipeline steps on their own, as the command-line tool uses them.

#![allow(clippy::unwrap_used, reason = "tests")]

mod common;

use std::sync::atomic::AtomicBool;

use common::{HEADERS, INVOICE_JSON, INVOICE_LINES, TempDir, write_pdf};
use parsek_core::Granularity;
use parsek_core::pipeline::{self, Ledger};
use parsek_extract::{GenerateRequest, Generated, Generator, GeneratorError};

struct Fixed(&'static str);

impl Generator for Fixed {
    fn context_tokens(&self) -> usize {
        8192
    }
    fn prompt_tokens(&mut self, system: &str, user: &str) -> Result<usize, GeneratorError> {
        Ok((system.len() + user.len()) / 4)
    }
    fn generate(
        &mut self,
        _request: &GenerateRequest<'_>,
        _cancel: &AtomicBool,
        on_text: &mut dyn FnMut(&str),
    ) -> Result<Generated, GeneratorError> {
        on_text(self.0);
        Ok(Generated { text: self.0.to_owned(), truncated: false })
    }
}

#[test]
fn read_extract_append_record() {
    let dir = TempDir::new("pipeline");
    let pdf = dir.path().join("acme.pdf");
    write_pdf(&pdf, INVOICE_LINES);
    let book = dir.path().join("book.xlsx");
    parsek_xlsx::Workbook::create(&book, "Invoices", HEADERS).unwrap();
    let cancel = AtomicBool::new(false);

    let source = pipeline::read(&pdf, &cancel).unwrap();
    assert_eq!(source.name, "acme.pdf");
    assert_eq!(source.pages.len(), 1);
    assert!(source.text().contains("Invoice No: INV-2026-001"));
    assert_eq!(source.fingerprint, pipeline::Fingerprint::of(&std::fs::read(&pdf).unwrap()));

    let target = pipeline::open_target(&book, None).unwrap();
    assert_eq!(target.sheet, "Invoices");
    let mut progress = Vec::new();
    let extracted = pipeline::extract(
        &source,
        &target.table,
        Granularity::Auto,
        &mut Fixed(INVOICE_JSON),
        &cancel,
        &mut |p| progress.push(p),
    )
    .unwrap();
    assert_eq!(extracted.rows[0], ["2026-01-31", "INV-2026-001", "Acme Supplies Ltd", "1234.5"]);
    assert_eq!(extracted.granularity, parsek_extract::Granularity::PerDocument);
    assert_eq!(progress.last(), Some(&1.0));

    let cells = pipeline::to_cells(&target.table, &extracted.rows).unwrap();
    let summary = pipeline::append(&book, &target.table, &cells).unwrap();
    assert_eq!((summary.first_row, summary.rows), (2, 1));

    let ledger_path = dir.path().join("ledger.json");
    let mut ledger = Ledger::open(&ledger_path);
    ledger.record(&source.fingerprint, &summary).unwrap();
    assert_eq!(Ledger::open(&ledger_path).find(&source.fingerprint, &book), Some(summary));

    // A second append with the stale table still works: only the layout is checked.
    let summary = pipeline::append(&book, &target.table, &cells).unwrap();
    assert_eq!(summary.first_row, 3);
}

#[test]
fn targets_report_blocking_content() {
    let dir = TempDir::new("pipeline-target");
    let book = dir.path().join("book.xlsx");
    pipeline::create_workbook(&book).unwrap();
    let target = pipeline::open_target(&book, Some("No such sheet")).unwrap();
    assert_eq!(target.sheet, pipeline::DEFAULT_SHEET, "falls back to the default sheet");
    assert_eq!(target.table.columns.len(), pipeline::DEFAULT_HEADERS.len());
    assert!(matches!(
        pipeline::create_workbook(&book),
        Err(pipeline::Error::Workbook(parsek_xlsx::Error::AlreadyExists))
    ));
    let missing = pipeline::read(&dir.path().join("missing.pdf"), &AtomicBool::new(false));
    assert!(matches!(missing, Err(pipeline::Error::Pdf(_))));
    assert!(matches!(
        pipeline::read(&book, &AtomicBool::new(true)),
        Err(pipeline::Error::Pdf(parsek_pdf::Error::NotPdf))
    ));
}
