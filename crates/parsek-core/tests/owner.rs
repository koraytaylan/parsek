//! The optional ledger owner: settings, and counterparty/direction derived in code.

#![allow(clippy::unwrap_used, clippy::too_many_lines, reason = "tests")]

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use common::{Answer, Harness, INVOICE_JSON, MODEL_ID, TempDir, always, write_pdf};
use parsek_core::{
    Command, Event, JobId, JobStage, JobView, MAX_OWNER_CHARS, ModelId, WorkbookState,
};
use parsek_xlsx::Workbook;

const HEADERS: &[&str] = &["Date", "Counterparty", "Direction", "Total"];
const ISSUER: &str = "Acme Supplies Ltd";
const RECIPIENT: &str = "Anka Lojistik Ltd";
/// The party keys the grammar asks the model for, checked against the grammar the fake sees.
const ISSUER_KEY: &str = "_issuer";
const RECIPIENT_KEY: &str = "_recipient";
const OWNER_NOTE: &str = "Your company name changed";

/// The model's side of an invoice from `ISSUER` to `RECIPIENT`: the two
/// party names and the columns it is asked for (not counterparty/direction).
fn party_answer() -> String {
    format!(
        r#"{{"rows":[{{"{ISSUER_KEY}":"{ISSUER}","{RECIPIENT_KEY}":"{RECIPIENT}","Date":"2026-01-31","Total":1234.5}}]}}"#
    )
}

struct Scripted {
    reply: common::Reply,
    calls: Arc<AtomicUsize>,
    grammars: Arc<Mutex<Vec<String>>>,
}

/// A reply that counts its calls and keeps the grammars it was given.
fn scripted(answer: String) -> Scripted {
    let calls = Arc::new(AtomicUsize::new(0));
    let grammars = Arc::new(Mutex::new(Vec::new()));
    let (c, g) = (Arc::clone(&calls), Arc::clone(&grammars));
    let reply: common::Reply = Arc::new(move |request| {
        c.fetch_add(1, Ordering::SeqCst);
        g.lock().unwrap().push(request.grammar.to_owned());
        Answer::Text(answer.clone())
    });
    Scripted { reply, calls, grammars }
}

fn ready(h: &Harness, headers: &[&str]) {
    let book = h.dir.path().join("book.xlsx");
    Workbook::create(&book, "Invoices", headers).unwrap();
    h.send(Command::SelectModel(ModelId::new(MODEL_ID)));
    h.send(Command::OpenWorkbook(book.clone()));
    h.events.workbook_where(
        "the workbook",
        |w| matches!(w, WorkbookState::Open(v) if v.path == book && v.target.is_ok()),
    );
}

fn invoice(h: &Harness) -> std::path::PathBuf {
    let path = h.dir.path().join("inv.pdf");
    write_pdf(
        &path,
        &[
            ISSUER,
            "Invoice No: INV-2026-001",
            "Date: 2026-01-31",
            &format!("Bill to: {RECIPIENT}"),
            "Total: 1234.50 EUR",
        ],
    );
    path
}

fn latest(h: &Harness, id: JobId) -> JobView {
    common::latest_job(&h.events.all(), id).unwrap()
}

fn job_events(h: &Harness, id: JobId) -> usize {
    h.events.all().iter().filter(|e| matches!(e, Event::Job(j) if j.id == id)).count()
}

#[test]
fn the_owner_is_normalised_and_persisted() {
    let h = Harness::new("owner-settings", always(INVOICE_JSON));
    h.send(Command::SetOwner(Some("  Anka Lojistik A.Ş. \n".into())));
    h.barrier();
    assert_eq!(h.events.settings().owner.as_deref(), Some("Anka Lojistik A.Ş."));
    let (dir, config) = h.stop();

    let h = Harness::start_in(dir, config, always(INVOICE_JSON));
    assert_eq!(h.events.settings().owner.as_deref(), Some("Anka Lojistik A.Ş."));
    h.send(Command::SetOwner(Some(" \t ".into())));
    h.barrier();
    assert_eq!(h.events.settings().owner, None, "blank clears");
    h.send(Command::SetOwner(Some("x".repeat(MAX_OWNER_CHARS + 50))));
    h.barrier();
    let s = h.events.settings();
    assert_eq!(s.owner.as_ref().map(|o| o.chars().count()), Some(MAX_OWNER_CHARS));
    let (dir, config) = h.stop();

    // A hand-edited file is normalised on load.
    std::fs::write(config.config_dir.join("settings.json"), r#"{"owner": "  Acme  "}"#).unwrap();
    let h = Harness::start_in(dir, config.clone(), always(INVOICE_JSON));
    assert_eq!(h.events.settings().owner.as_deref(), Some("Acme"));
    let (_dir, config) = h.stop();
    std::fs::write(config.config_dir.join("settings.json"), r#"{"owner": "   "}"#).unwrap();
    let h = Harness::start_in(TempDir::new("owner-unused"), config, always(INVOICE_JSON));
    assert_eq!(h.events.settings().owner, None);
}

#[test]
fn owner_changes_recompute_counterparty_and_direction_without_the_model() {
    let script = scripted(party_answer());
    let h = Harness::new("owner-derive", Arc::clone(&script.reply));
    ready(&h, HEADERS);
    h.send(Command::AddPaths(vec![invoice(&h)]));
    let id = h.events.job_id("inv.pdf");
    let job = h.events.job_where(id, "review", |j| j.stage == JobStage::Review);
    // The grammar really asks for the party keys this fake answers with.
    let grammar = script.grammars.lock().unwrap()[0].clone();
    assert!(grammar.contains(ISSUER_KEY) && grammar.contains(RECIPIENT_KEY), "{grammar}");
    let headers: Vec<_> = job.columns.iter().map(|c| c.header.as_str()).collect();
    assert_eq!(headers, HEADERS);
    // No owner: received from the issuer, direction unknown.
    assert_eq!(job.rows, [["2026-01-31", ISSUER, "", "1234.5"]]);

    // The user edits other cells; the approval is rejected, the edits stay.
    let edited =
        vec![vec!["01/02/2026".to_owned(), ISSUER.to_owned(), String::new(), "999".to_owned()]];
    h.send(Command::ApproveJob { id, rows: edited.clone() });
    let job = h.events.job_where(id, "issues", |j| !j.issues.is_empty());
    assert_eq!(job.rows, edited);

    // The owner is the recipient: incoming from the issuer.
    h.send(Command::SetOwner(Some("Anka Lojistik".into())));
    let job = h.events.job_where(id, "incoming", |j| j.rows[0][2] == "Incoming");
    assert_eq!(job.rows, [["01/02/2026", ISSUER, "Incoming", "999"]], "only owner cells change");
    assert_eq!(job.stage, JobStage::Review);
    assert!(!job.issues.is_empty(), "the user's open issues stay");
    assert!(job.warnings.iter().any(|w| w.contains(OWNER_NOTE)), "{:?}", job.warnings);

    // The owner is the issuer: outgoing to the recipient.
    h.send(Command::SetOwner(Some("ACME".into())));
    let job = h.events.job_where(id, "outgoing", |j| j.rows[0][2] == "Outgoing");
    assert_eq!(job.rows, [["01/02/2026", RECIPIENT, "Outgoing", "999"]]);

    // Neither party: issuer, no direction, and a warning to check the owner.
    h.send(Command::SetOwner(Some("Nordic Freight".into())));
    let job = h.events.job_where(id, "owner not found", |j| {
        j.warnings.iter().any(|w| w.contains("Nordic Freight") && w.contains("neither"))
    });
    assert_eq!(job.rows, [["01/02/2026", ISSUER, "", "999"]]);

    // Cleared: back to the defaults, the warning goes.
    h.send(Command::SetOwner(None));
    h.barrier();
    let job = latest(&h, id);
    assert_eq!(job.rows, [["01/02/2026", ISSUER, "", "999"]]);
    assert!(!job.warnings.iter().any(|w| w.contains("Nordic Freight")), "{:?}", job.warnings);
    assert_eq!(job.stage, JobStage::Review);
    assert_eq!(script.calls.load(Ordering::SeqCst), 1, "the model ran exactly once");
}

#[test]
fn an_owner_found_in_neither_party_blocks_auto_append() {
    let script = scripted(party_answer());
    let h = Harness::new("owner-auto", Arc::clone(&script.reply));
    h.send(Command::SetAutoAppend(true));
    h.send(Command::SetOwner(Some("Nordic Freight".into())));
    ready(&h, HEADERS);
    h.send(Command::AddPaths(vec![invoice(&h)]));
    let id = h.events.job_id("inv.pdf");
    let job = h.events.job_where(id, "review", |j| j.stage == JobStage::Review);
    assert!(job.warnings.iter().any(|w| w.contains("neither")), "{:?}", job.warnings);
    // With a matching owner the same document is clean and appended on its own.
    h.send(Command::SetOwner(Some("Anka Lojistik".into())));
    h.send(Command::AddPaths(vec![h.invoice("other.pdf")]));
    h.barrier();
    assert_eq!(latest(&h, id).stage, JobStage::Review, "no automatic append after the fact");
}

#[test]
fn a_running_extraction_takes_the_owner_set_meanwhile() {
    let script = scripted(party_answer());
    let h = Harness::new("owner-running", Arc::clone(&script.reply));
    ready(&h, HEADERS);
    // Hold the model load so the job is still running when the owner changes.
    h.probe.hold();
    h.send(Command::AddPaths(vec![invoice(&h)]));
    let id = h.events.job_id("inv.pdf");
    h.events.job_where(id, "reading", |j| j.stage == JobStage::Reading);
    h.send(Command::SetOwner(Some("Anka Lojistik".into())));
    h.barrier();
    h.probe.release();
    let job = h.events.job_where(id, "review", |j| j.stage == JobStage::Review);
    assert_eq!(job.rows, [["2026-01-31", ISSUER, "Incoming", "1234.5"]]);
    assert_eq!(script.calls.load(Ordering::SeqCst), 1);
}

#[test]
fn the_owner_changes_nothing_on_a_sheet_without_party_columns() {
    let script = scripted(INVOICE_JSON.to_owned());
    let h = Harness::new("owner-irrelevant", Arc::clone(&script.reply));
    ready(&h, common::HEADERS);
    h.send(Command::AddPaths(vec![h.invoice("a.pdf")]));
    let id = h.events.job_id("a.pdf");
    let before = h.events.job_where(id, "review", |j| j.stage == JobStage::Review);
    let events_before = job_events(&h, id);
    h.send(Command::SetOwner(Some("Anka Lojistik".into())));
    h.barrier();
    assert_eq!(latest(&h, id), before);
    assert_eq!(job_events(&h, id), events_before, "no job event at all");
    assert_eq!(script.calls.load(Ordering::SeqCst), 1);
    assert!(!script.grammars.lock().unwrap()[0].contains(ISSUER_KEY));
}
