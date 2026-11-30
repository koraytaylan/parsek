//! When the service downloads the selected model on its own, with scripted downloads.

#![allow(clippy::unwrap_used, reason = "tests")]

mod common;

use std::sync::Arc;

use common::{
    DownloadPlan, DownloadScript, Harness, INVOICE_JSON, REMOTE_ID, TempDir, always,
    register_remote_model,
};
use parsek_core::{
    Blocker, Command, Event, InstallState, JobStage, ModelId, NoticeLevel, WorkbookState,
};

fn harness(label: &str) -> (Harness, Arc<DownloadScript>) {
    let dir = TempDir::new(label);
    let config = common::config(dir.path());
    register_remote_model(&config);
    let script = Arc::new(DownloadScript::default());
    let h = Harness::start_with(dir, config, always(INVOICE_JSON), Arc::clone(&script));
    (h, script)
}

fn open_workbook(h: &Harness) {
    let book = h.workbook("book.xlsx");
    h.send(Command::OpenWorkbook(book.clone()));
    h.events.workbook_where(
        "the workbook",
        |w| matches!(w, WorkbookState::Open(v) if v.path == book && v.target.is_ok()),
    );
}

fn remote_state(events: &[Event]) -> Option<InstallState> {
    events.iter().rev().find_map(|e| match e {
        Event::Models(models) => {
            models.iter().find(|m| m.id.as_str() == REMOTE_ID).map(|m| m.install.clone())
        }
        _ => None,
    })
}

fn notices(h: &Harness, text: &str) -> usize {
    h.events
        .all()
        .iter()
        .filter(|e| matches!(e, Event::Notice(n) if n.message.contains(text)))
        .count()
}

#[test]
fn selecting_a_missing_model_downloads_it_and_waiting_jobs_then_run() {
    let (h, script) = harness("dl-select");
    open_workbook(&h);
    // Documents first: they wait for a model, with one notice for the batch.
    h.send(Command::AddPaths(vec![h.invoice("a.pdf"), h.invoice("b.pdf")]));
    let a = h.events.job_id("a.pdf");
    h.events.job_where(a, "model blocker", |j| j.waiting_for == Some(Blocker::Model));
    h.events.notice_containing("Choose a model to process the documents.");
    assert_eq!(notices(&h, "Choose a model"), 1);
    assert!(script.started().is_empty(), "nothing is downloaded without a selection");

    script.set(DownloadPlan::Hang);
    h.send(Command::SelectModel(ModelId::new(REMOTE_ID)));
    let notice = h.events.notice_containing("so the documents can be processed");
    assert_eq!(notice.level, NoticeLevel::Info);
    assert_eq!(
        notice.message,
        "Downloading Remote Model (3.0 MiB) so the documents can be processed."
    );
    h.events.wait("downloading", |e| {
        matches!(remote_state(e), Some(InstallState::Downloading { .. })).then_some(())
    });
    // Selecting again while it downloads does not start a second download.
    h.send(Command::SelectModel(ModelId::new(REMOTE_ID)));
    h.send(Command::AddPaths(vec![h.invoice("c.pdf")]));
    h.events.job_id("c.pdf");
    assert_eq!(script.wait_started(1), [REMOTE_ID]);

    // Let it finish: the waiting jobs start on their own.
    script.set(DownloadPlan::Succeed);
    h.send(Command::CancelDownload(ModelId::new(REMOTE_ID)));
    h.events.wait("cancelled", |e| {
        matches!(remote_state(e), Some(InstallState::NotInstalled { .. })).then_some(())
    });
    h.send(Command::DownloadModel(ModelId::new(REMOTE_ID)));
    h.events
        .wait("installed", |e| (remote_state(e) == Some(InstallState::Installed)).then_some(()));
    h.events.notice_containing("is ready");
    h.events.job_where(a, "review", |j| j.stage == JobStage::Review);
    let b = h.events.job_id("b.pdf");
    h.events.job_where(b, "review", |j| j.stage == JobStage::Review);
    assert_eq!(script.started(), [REMOTE_ID, REMOTE_ID]);
}

#[test]
fn selecting_without_work_downloads_and_completion_starts_later_jobs() {
    let (h, script) = harness("dl-plain");
    h.send(Command::SelectModel(ModelId::new(REMOTE_ID)));
    h.events.notice_containing("Downloading Remote Model (3.0 MiB).");
    h.events
        .wait("installed", |e| (remote_state(e) == Some(InstallState::Installed)).then_some(()));
    assert_eq!(script.started(), [REMOTE_ID]);
    open_workbook(&h);
    h.send(Command::AddPaths(vec![h.invoice("a.pdf")]));
    let a = h.events.job_id("a.pdf");
    h.events.job_where(a, "review", |j| j.stage == JobStage::Review);
    assert_eq!(script.started(), [REMOTE_ID], "an installed model is not downloaded again");
    assert_eq!(notices(&h, "Choose a model"), 0);
}

#[test]
fn documents_for_a_selected_missing_model_start_one_download() {
    let dir = TempDir::new("dl-docs");
    let config = common::config(dir.path());
    register_remote_model(&config);
    // The selection was made in an earlier session; the model never arrived.
    std::fs::create_dir_all(&config.config_dir).unwrap();
    std::fs::write(
        config.config_dir.join("settings.json"),
        format!(r#"{{"model":"{REMOTE_ID}"}}"#),
    )
    .unwrap();
    let script = Arc::new(DownloadScript::default());
    script.set(DownloadPlan::Hang);
    let h = Harness::start_with(dir, config, always(INVOICE_JSON), Arc::clone(&script));
    assert!(script.started().is_empty(), "start-up alone downloads nothing");
    open_workbook(&h);
    h.send(Command::AddPaths(vec![h.invoice("a.pdf"), h.invoice("b.pdf"), h.invoice("c.pdf")]));
    h.send(Command::AddPaths(vec![h.invoice("d.pdf")]));
    let d = h.events.job_id("d.pdf");
    h.events.job_where(d, "model blocker", |j| j.waiting_for == Some(Blocker::Model));
    h.events.wait("downloading", |e| {
        matches!(remote_state(e), Some(InstallState::Downloading { .. })).then_some(())
    });
    assert_eq!(script.wait_started(1), [REMOTE_ID]);
    assert_eq!(notices(&h, "so the documents can be processed"), 1);
    assert_eq!(notices(&h, "Choose a model"), 0);
}

#[test]
fn a_cancelled_download_is_not_restarted_on_its_own() {
    let (h, script) = harness("dl-cancel");
    open_workbook(&h);
    script.set(DownloadPlan::Hang);
    h.send(Command::SelectModel(ModelId::new(REMOTE_ID)));
    h.events.wait("downloading", |e| {
        matches!(remote_state(e), Some(InstallState::Downloading { .. })).then_some(())
    });
    h.send(Command::CancelDownload(ModelId::new(REMOTE_ID)));
    h.events.wait("cancelled", |e| {
        matches!(remote_state(e), Some(InstallState::NotInstalled { .. })).then_some(())
    });
    // New documents wait instead of restarting what the user stopped.
    h.send(Command::AddPaths(vec![h.invoice("a.pdf")]));
    let a = h.events.job_id("a.pdf");
    h.events.job_where(a, "model blocker", |j| j.waiting_for == Some(Blocker::Model));
    h.send(Command::AddPaths(vec![h.invoice("b.pdf")]));
    h.events.job_id("b.pdf");
    h.barrier();
    assert_eq!(script.started(), [REMOTE_ID]);

    // An explicit download works, and the waiting jobs then run.
    script.set(DownloadPlan::Succeed);
    h.send(Command::DownloadModel(ModelId::new(REMOTE_ID)));
    h.events.job_where(a, "review", |j| j.stage == JobStage::Review);
    assert_eq!(script.started(), [REMOTE_ID, REMOTE_ID]);
}

#[test]
fn a_failed_download_does_not_loop_and_retry_restarts_it() {
    let (h, script) = harness("dl-fail");
    open_workbook(&h);
    script.set(DownloadPlan::Fail("The server said no.".into()));
    h.send(Command::AddPaths(vec![h.invoice("a.pdf")]));
    let a = h.events.job_id("a.pdf");
    h.send(Command::SelectModel(ModelId::new(REMOTE_ID)));
    h.events.wait("failed", |e| {
        matches!(remote_state(e), Some(InstallState::Failed(m)) if m.contains("said no"))
            .then_some(())
    });
    assert_eq!(h.events.notice_containing("failed").level, NoticeLevel::Error);
    // More work does not hammer the failing download.
    h.send(Command::AddPaths(vec![h.invoice("b.pdf")]));
    let b = h.events.job_id("b.pdf");
    h.events.job_where(b, "model blocker", |j| j.waiting_for == Some(Blocker::Model));
    assert_eq!(script.started(), [REMOTE_ID]);

    // Cancelling and retrying a job is a request to try again.
    script.set(DownloadPlan::Succeed);
    h.send(Command::CancelJob(a));
    h.events.job_where(a, "cancelled", |j| j.stage == JobStage::Cancelled);
    h.send(Command::RetryJob(a));
    h.events.job_where(a, "review", |j| j.stage == JobStage::Review);
    h.events.job_where(b, "review", |j| j.stage == JobStage::Review);
    assert_eq!(script.started(), [REMOTE_ID, REMOTE_ID]);
}

#[test]
fn without_a_selection_nothing_is_downloaded() {
    let (h, script) = harness("dl-none");
    open_workbook(&h);
    h.send(Command::AddPaths(vec![h.invoice("a.pdf"), h.invoice("b.pdf"), h.invoice("c.pdf")]));
    let c = h.events.job_id("c.pdf");
    h.events.job_where(c, "model blocker", |j| j.waiting_for == Some(Blocker::Model));
    h.barrier();
    assert_eq!(notices(&h, "Choose a model to process the documents."), 1);
    assert!(script.started().is_empty());
}
