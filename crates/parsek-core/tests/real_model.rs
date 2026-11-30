//! The whole service with a real llama.cpp model.
//!
//! Skipped unless `PARSEK_TEST_MODEL` names a `.gguf` file:
//!
//! ```text
//! PARSEK_TEST_MODEL=/path/to/model.gguf cargo test -p parsek-core --test real_model -- --nocapture
//! ```
//!
//! Small models make mistakes, so the test asserts a structurally valid
//! append (rows of the right shape land in the workbook), not exact values.

#![allow(clippy::unwrap_used, clippy::print_stdout, reason = "tests")]

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::{INVOICE_LINES, Recorder, TempDir, write_pdf};
use parsek_core::{Command, Event, JobStage, ModelId, Service};

#[test]
fn real_model_extracts_and_appends() {
    let Some(model) = std::env::var_os("PARSEK_TEST_MODEL") else {
        println!("PARSEK_TEST_MODEL is not set; skipping");
        return;
    };
    let dir = TempDir::new("real");
    let config = common::config(dir.path());
    common::install_model_file(&config, "real-model", b"", Some(std::path::Path::new(&model)));

    let book = dir.path().join("invoices.xlsx");
    parsek_core::pipeline::create_workbook(&book).unwrap();
    let pdf = dir.path().join("acme-invoice.pdf");
    let mut lines = INVOICE_LINES.to_vec();
    lines.extend(["Net: 1037.39 EUR", "VAT 19%: 197.11 EUR", "Due date: 2026-02-28"]);
    write_pdf(&pdf, &lines);

    let events = Arc::new(Recorder::default());
    let sink = Arc::clone(&events);
    let service = Service::start(config, move |event| sink.push(event)).unwrap();
    service.send(Command::SelectModel(ModelId::new("real-model")));
    service.send(Command::OpenWorkbook(book.clone()));
    service.send(Command::AddPaths(vec![pdf]));
    let id = events.job_id("acme-invoice.pdf");
    let job = events.wait_within(Duration::from_secs(600), "review", |all| {
        common::latest_job(all, id).filter(|j| j.stage == JobStage::Review || j.stage.is_terminal())
    });
    assert_eq!(job.stage, JobStage::Review, "{job:#?}");
    println!("columns:  {:?}", job.columns.iter().map(|c| &c.header).collect::<Vec<_>>());
    for row in &job.rows {
        println!("row:      {row:?}");
    }
    println!("warnings: {:#?}", job.warnings);
    assert!(!job.rows.is_empty());
    assert!(job.rows.iter().all(|r| r.len() == job.columns.len()));

    service.send(Command::ApproveJob { id, rows: job.rows.clone() });
    let done = events.wait_within(Duration::from_secs(60), "done", |all| {
        common::latest_job(all, id)
            .filter(|j| matches!(j.stage, JobStage::Done(_)) || !j.issues.is_empty())
    });
    let JobStage::Done(summary) = done.stage else { panic!("{done:#?}") };
    println!("appended: {summary:?}");
    drop(service);

    let table = parsek_xlsx::Workbook::open(&book).unwrap().table("Invoices").unwrap();
    assert_eq!(u64::from(table.records), u64::from(summary.rows));
    assert_eq!(usize::try_from(summary.rows).unwrap(), job.rows.len());
    let runtime: Vec<_> = events
        .all()
        .into_iter()
        .filter_map(|e| match e {
            Event::Runtime(state) => Some(state),
            _ => None,
        })
        .collect();
    println!("runtime:  {runtime:?}");
}
