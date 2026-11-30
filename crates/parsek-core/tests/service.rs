//! End-to-end tests of the service with a scripted model engine.

#![allow(clippy::unwrap_used, clippy::too_many_lines, reason = "tests")]

mod common;

use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, Instant};

use common::{
    Answer, HEADERS, Harness, INVOICE_JSON, INVOICE_LINES, MODEL_ID, Recorder, always, write_pdf,
};
use parsek_core::{
    Blocker, Command, Event, Granularity, InstallState, JobStage, ModelId, NoticeLevel,
    RuntimeState, Service, Settings, TargetProblem, ThemeMode, WorkbookState,
};
use parsek_xlsx::{Cell, Date, Workbook};

fn rows(values: &[&[&str]]) -> Vec<Vec<String>> {
    values.iter().map(|r| r.iter().map(|v| (*v).to_owned()).collect()).collect()
}

/// Re-reads the workbook and returns its table on "Invoices".
fn table(path: &std::path::Path) -> parsek_xlsx::Table {
    Workbook::open(path).unwrap().table("Invoices").unwrap()
}

#[test]
fn initial_snapshots_arrive_before_start_returns() {
    let h = Harness::new("snapshots", always(INVOICE_JSON));
    let events = h.events.all();
    assert!(matches!(events[0], Event::Settings(_)));
    let Event::Models(models) = &events[1] else { panic!("{events:?}") };
    let test = models.iter().find(|m| m.id.as_str() == MODEL_ID).unwrap();
    assert_eq!(test.install, InstallState::Installed);
    assert!(test.custom && !test.selected);
    assert!(models.iter().any(|m| !m.custom), "the catalog is listed");
    assert_eq!(events[2], Event::Runtime(RuntimeState::Idle));
    assert_eq!(events[3], Event::Workbook(WorkbookState::None));
}

#[test]
fn full_flow_review_and_approve() {
    let h = Harness::new("flow", always(INVOICE_JSON));
    let book = h.workbook("book.xlsx");
    h.ready(&book);
    h.send(Command::AddPaths(vec![h.invoice("acme.pdf")]));
    let id = h.events.job_id("acme.pdf");
    let job = h.events.job_where(id, "review", |j| j.stage == JobStage::Review);
    assert_eq!(job.pages, Some(1));
    assert_eq!(job.columns.iter().map(|c| c.header.as_str()).collect::<Vec<_>>(), HEADERS);
    assert_eq!(job.rows, rows(&[&["2026-01-31", "INV-2026-001", "Acme Supplies Ltd", "1234.5"]]));
    assert!(job.warnings.is_empty(), "{:?}", job.warnings);
    assert!(job.duplicate_of.is_none());
    let runtime = h.events.runtime_states();
    assert!(runtime.contains(&RuntimeState::Loading) && runtime.contains(&RuntimeState::Ready));
    let stages: Vec<_> = h
        .events
        .all()
        .into_iter()
        .filter_map(|e| match e {
            Event::Job(j) if j.id == id => Some(j.stage),
            _ => None,
        })
        .collect();
    assert!(stages.contains(&JobStage::Reading));
    assert!(stages.iter().any(|s| matches!(s, JobStage::Extracting { .. })));

    // The user edits a value before approving. (Header-only columns have no
    // kind yet, so values are typed by their canonical form.)
    h.send(Command::ApproveJob {
        id,
        rows: rows(&[&["2026-01-31", "INV-2026-001", "ACME Supplies", "1234.50"]]),
    });
    let done = h.events.job_where(id, "done", |j| matches!(j.stage, JobStage::Done(_)));
    let JobStage::Done(summary) = done.stage else { unreachable!() };
    assert_eq!((summary.first_row, summary.rows, summary.sheet.as_str()), (2, 1, "Invoices"));
    assert_eq!(summary.workbook, book);

    let t = table(&book);
    assert_eq!(t.records, 1);
    assert_eq!(t.columns[0].samples, ["2026-01-31"]);
    assert_eq!(t.columns[2].samples, ["ACME Supplies"]);
    assert_eq!(t.columns[3].samples, ["1234.5"]);
    // The workbook view was refreshed after the append.
    h.events.workbook_where(
        "the refreshed view",
        |w| matches!(w, WorkbookState::Open(v) if v.target.as_ref().is_ok_and(|t| t.records == 1)),
    );
}

#[test]
fn auto_append_skips_review_for_clean_extractions() {
    let h = Harness::new("auto", always(INVOICE_JSON));
    let book = h.workbook("book.xlsx");
    h.send(Command::SetAutoAppend(true));
    h.ready(&book);
    h.send(Command::AddPaths(vec![h.invoice("a.pdf")]));
    let id = h.events.job_id("a.pdf");
    h.events.job_where(id, "done", |j| matches!(j.stage, JobStage::Done(_)));
    assert_eq!(table(&book).records, 1);

    // A value not printed in the document is flagged, so that job waits for review.
    let invented = INVOICE_JSON.replace("1234.5", "999.99");
    let h2 = Harness::new("auto-warn", always(&invented));
    let book = h2.workbook("book.xlsx");
    h2.send(Command::SetAutoAppend(true));
    h2.ready(&book);
    h2.send(Command::AddPaths(vec![h2.invoice("b.pdf")]));
    let id = h2.events.job_id("b.pdf");
    let job = h2.events.job_where(id, "review", |j| j.stage == JobStage::Review);
    assert!(!job.warnings.is_empty());
    assert_eq!(table(&book).records, 0);
}

#[test]
fn invalid_cells_keep_the_job_in_review() {
    let h = Harness::new("issues", always(INVOICE_JSON));
    let book = h.workbook("book.xlsx");
    // One typed record makes the columns Date / Text / Text / Number.
    let wb = Workbook::open(&book).unwrap();
    let t = wb.table("Invoices").unwrap();
    wb.append(
        &t,
        &[vec![
            Cell::Date(Date::new(2025, 12, 1).unwrap()),
            Cell::Text("INV-0".into()),
            Cell::Text("Old Vendor".into()),
            Cell::Number(10.0),
        ]],
    )
    .unwrap();
    h.ready(&book);
    h.send(Command::AddPaths(vec![h.invoice("a.pdf")]));
    let id = h.events.job_id("a.pdf");
    h.events.job_where(id, "review", |j| j.stage == JobStage::Review);

    let submitted = rows(&[&["01/02/2026", "X", "Y", "abc"], &["2026-02-01", "X", "Y", "5"]]);
    h.send(Command::ApproveJob { id, rows: submitted.clone() });
    let job = h.events.job_where(id, "issues", |j| !j.issues.is_empty());
    assert_eq!(job.stage, JobStage::Review);
    assert_eq!(job.rows, submitted);
    let at: Vec<_> = job.issues.iter().map(|i| (i.row, i.column)).collect();
    assert_eq!(at, [(0, 0), (0, 3)]);
    assert_eq!(table(&book).records, 1, "nothing was appended");

    // A row of the wrong shape is reported too.
    h.send(Command::ApproveJob { id, rows: rows(&[&["2026-02-01"]]) });
    h.events.job_where(id, "shape issue", |j| j.issues.len() == 1 && j.rows.len() == 1);

    h.send(Command::ApproveJob {
        id,
        rows: rows(&[&["2026-02-01", "X", "Y", "5"], &["", "Z", "", "6.25"]]),
    });
    h.events.job_where(id, "done", |j| matches!(j.stage, JobStage::Done(_)));
    let t = table(&book);
    assert_eq!(t.records, 3);
    assert_eq!(t.columns[3].samples[..2], ["6.25".to_owned(), "5".to_owned()]);
}

#[test]
fn duplicates_are_flagged_and_never_auto_appended() {
    let h = Harness::new("dup", always(INVOICE_JSON));
    let book = h.workbook("book.xlsx");
    h.send(Command::SetAutoAppend(true));
    h.ready(&book);
    h.send(Command::AddPaths(vec![h.invoice("first.pdf")]));
    let first = h.events.job_id("first.pdf");
    let done = h.events.job_where(first, "done", |j| matches!(j.stage, JobStage::Done(_)));
    let JobStage::Done(summary) = done.stage else { unreachable!() };

    // Same bytes under another name.
    h.send(Command::AddPaths(vec![h.invoice("copy.pdf")]));
    let copy = h.events.job_id("copy.pdf");
    let job = h.events.job_where(copy, "review", |j| j.stage == JobStage::Review);
    assert_eq!(job.duplicate_of, Some(summary));
    assert_eq!(table(&book).records, 1);

    // The same path is not queued twice while a job for it is pending.
    h.send(Command::AddPaths(vec![h.dir.path().join("copy.pdf")]));
    h.barrier();
    let jobs: std::collections::HashSet<_> = h
        .events
        .all()
        .into_iter()
        .filter_map(|e| match e {
            Event::Job(j) => Some(j.id),
            _ => None,
        })
        .collect();
    assert_eq!(jobs.len(), 2);
}

#[test]
fn ledger_and_settings_survive_a_restart() {
    let h = Harness::new("restart", always(INVOICE_JSON));
    let book = h.workbook("book.xlsx");
    h.ready(&book);
    h.send(Command::SetGranularity(Granularity::PerDocument));
    h.send(Command::SetTheme(ThemeMode::Dark));
    h.send(Command::AddPaths(vec![h.invoice("a.pdf")]));
    let id = h.events.job_id("a.pdf");
    let job = h.events.job_where(id, "review", |j| j.stage == JobStage::Review);
    h.send(Command::ApproveJob { id, rows: job.rows });
    h.events.job_where(id, "done", |j| matches!(j.stage, JobStage::Done(_)));
    let (dir, config) = h.stop();

    let h = Harness::start_in(dir, config, always(INVOICE_JSON));
    let settings = h.events.settings();
    assert_eq!(
        settings,
        Settings {
            model: Some(ModelId::new(MODEL_ID)),
            workbook: Some(book.clone()),
            sheet: None,
            auto_append: false,
            granularity: Granularity::PerDocument,
            theme: ThemeMode::Dark,
            owner: None,
        }
    );
    assert!(
        matches!(&h.events.all()[3], Event::Workbook(WorkbookState::Open(v)) if v.path == book)
    );
    h.send(Command::AddPaths(vec![h.dir.path().join("a.pdf")]));
    let id = h.events.job_id("a.pdf");
    let job = h.events.job_where(id, "review", |j| j.stage == JobStage::Review);
    assert!(job.duplicate_of.is_some());
}

#[test]
fn corrupt_settings_are_reset_and_kept() {
    let dir = common::TempDir::new("corrupt");
    let config = common::config(dir.path());
    std::fs::create_dir_all(&config.config_dir).unwrap();
    std::fs::write(config.config_dir.join("settings.json"), "{ nope").unwrap();
    let h = Harness::start_in(dir, config.clone(), always(INVOICE_JSON));
    assert_eq!(h.events.settings(), Settings::default());
    let notice = h.events.notice_containing("damaged");
    assert_eq!(notice.level, NoticeLevel::Warning);
    assert!(config.config_dir.join("settings.json.bad").exists());

    // Unknown fields are ignored, missing ones defaulted.
    let (dir, config) = h.stop();
    std::fs::write(
        config.config_dir.join("settings.json"),
        r#"{"auto_append": true, "from_the_future": 1}"#,
    )
    .unwrap();
    let h = Harness::start_in(dir, config, always(INVOICE_JSON));
    assert!(h.events.settings().auto_append);
}

#[test]
fn a_missing_workbook_is_unavailable_at_start() {
    let dir = common::TempDir::new("missing-book");
    let config = common::config(dir.path());
    std::fs::create_dir_all(&config.config_dir).unwrap();
    let gone = dir.path().join("gone.xlsx");
    std::fs::write(
        config.config_dir.join("settings.json"),
        serde_json::to_string(&Settings { workbook: Some(gone.clone()), ..Settings::default() })
            .unwrap(),
    )
    .unwrap();
    let h = Harness::start_in(dir, config, always(INVOICE_JSON));
    assert!(matches!(
        &h.events.all()[3],
        Event::Workbook(WorkbookState::Unavailable { path, .. }) if *path == gone
    ));
}

#[test]
fn blockers_resolve_when_prerequisites_appear() {
    let h = Harness::new("blockers", always(INVOICE_JSON));
    let book = h.workbook("book.xlsx");
    h.send(Command::AddPaths(vec![h.invoice("a.pdf")]));
    let id = h.events.job_id("a.pdf");
    h.events.job_where(id, "model blocker", |j| j.waiting_for == Some(Blocker::Model));
    h.send(Command::SelectModel(ModelId::new(MODEL_ID)));
    h.events.job_where(id, "workbook blocker", |j| j.waiting_for == Some(Blocker::Workbook));
    h.send(Command::OpenWorkbook(book));
    h.events.job_where(id, "review", |j| j.stage == JobStage::Review && j.waiting_for.is_none());
}

#[test]
fn add_paths_classifies_and_scans_folders() {
    let h = Harness::new("classify", always(INVOICE_JSON));
    let folder = h.dir.path().join("inbox");
    std::fs::create_dir_all(folder.join("sub")).unwrap();
    write_pdf(&folder.join("b.pdf"), INVOICE_LINES);
    write_pdf(&folder.join("sub/a.PDF"), INVOICE_LINES);
    std::fs::write(folder.join("readme.txt"), "x").unwrap();
    let book = h.workbook("book.xlsx");
    let other = h.workbook("other.xlsx");
    let legacy = h.dir.path().join("old.xls");
    std::fs::write(&legacy, "x").unwrap();
    let note = h.dir.path().join("note.txt");
    std::fs::write(&note, "x").unwrap();

    h.send(Command::AddPaths(vec![folder, book.clone(), other, legacy, note]));
    let b = h.events.job_id("b.pdf");
    let a = h.events.job_id("a.PDF");
    assert!(b.0 < a.0, "folder contents are sorted");
    h.events.notice_containing("Several workbooks");
    h.events.notice_containing("old.xls");
    h.events.notice_containing("skipped");
    h.events.workbook_where(
        "the dropped workbook",
        |w| matches!(w, WorkbookState::Open(v) if v.path == book),
    );
    assert_eq!(h.events.settings().workbook, Some(book));
}

#[test]
fn cancel_while_queued_reading_extracting_and_in_review() {
    let reply: common::Reply = Arc::new(|request| {
        if request.user.contains("HANG") { Answer::Hang } else { Answer::Text(INVOICE_JSON.into()) }
    });
    let h = Harness::new("cancel", reply);
    let book = h.workbook("book.xlsx");

    // Queued (blocked).
    h.send(Command::AddPaths(vec![h.invoice("queued.pdf")]));
    let queued = h.events.job_id("queued.pdf");
    h.events.job_where(queued, "blocked", |j| j.waiting_for.is_some());
    h.send(Command::CancelJob(queued));
    h.events.job_where(queued, "cancelled", |j| j.stage == JobStage::Cancelled);

    // Reading: the model load is held, so the job stays in `Reading`.
    h.probe.hold();
    h.ready(&book);
    h.send(Command::AddPaths(vec![h.invoice("reading.pdf")]));
    let reading = h.events.job_id("reading.pdf");
    h.events.job_where(reading, "reading", |j| j.stage == JobStage::Reading);
    h.send(Command::CancelJob(reading));
    h.events.job_where(reading, "cancelled", |j| j.stage == JobStage::Cancelled);
    h.probe.release();

    // Extracting: the model hangs until cancelled.
    let hang = h.dir.path().join("hang.pdf");
    let mut lines = INVOICE_LINES.to_vec();
    lines.push("HANG");
    write_pdf(&hang, &lines);
    h.send(Command::AddPaths(vec![hang, h.invoice("after.pdf")]));
    let hanging = h.events.job_id("hang.pdf");
    h.events.job_where(hanging, "extracting", |j| matches!(j.stage, JobStage::Extracting { .. }));
    let started = Instant::now();
    h.send(Command::CancelJob(hanging));
    h.events.job_where(hanging, "cancelled", |j| j.stage == JobStage::Cancelled);
    // The worker is free again: the next job runs to review.
    let after = h.events.job_id("after.pdf");
    let job = h.events.job_where(after, "review", |j| j.stage == JobStage::Review);
    assert!(started.elapsed() < Duration::from_secs(5));

    // Review.
    h.send(Command::CancelJob(after));
    h.events.job_where(after, "cancelled", |j| j.stage == JobStage::Cancelled && j.id == job.id);
    // A cancelled job cannot be approved.
    h.send(Command::ApproveJob { id: after, rows: job.rows });
    h.send(Command::RetryJob(after));
    h.events.job_where(after, "review again", |j| j.stage == JobStage::Review);
    assert_eq!(table(&book).records, 0);

    // Dismiss and clear.
    h.send(Command::DismissJob(after));
    h.send(Command::ClearFinished);
    h.events.wait("removals", |events| {
        let removed = events.iter().filter(|e| matches!(e, Event::JobRemoved(_))).count();
        (removed == 4).then_some(())
    });
}

#[test]
fn failures_and_retry() {
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    let reply: common::Reply = Arc::new(move |_| {
        if counter.fetch_add(1, Ordering::SeqCst) == 0 {
            Answer::Text(
                r#"{"rows":[{"Date":null,"Invoice No":null,"Vendor":null,"Total":null}]}"#.into(),
            )
        } else {
            Answer::Text(INVOICE_JSON.into())
        }
    });
    let h = Harness::new("retry", reply);
    let book = h.workbook("book.xlsx");
    h.ready(&book);
    h.send(Command::AddPaths(vec![h.invoice("a.pdf")]));
    let id = h.events.job_id("a.pdf");
    let job = h.events.job_where(id, "failed", |j| matches!(j.stage, JobStage::Failed(_)));
    let JobStage::Failed(message) = job.stage else { unreachable!() };
    assert!(message.contains("none of the spreadsheet's columns"), "{message}");
    h.send(Command::RetryJob(id));
    h.events.job_where(id, "review", |j| j.stage == JobStage::Review);

    // A scanned (text-less) PDF fails with the reason.
    let scan = h.dir.path().join("scan.pdf");
    write_pdf(&scan, &[]);
    h.send(Command::AddPaths(vec![scan]));
    let id = h.events.job_id("scan.pdf");
    let job = h.events.job_where(id, "failed", |j| matches!(j.stage, JobStage::Failed(_)));
    assert!(matches!(job.stage, JobStage::Failed(m) if m.contains("scan")));

    // Not a PDF at all.
    let fake = h.dir.path().join("fake.pdf");
    std::fs::write(&fake, "hello").unwrap();
    h.send(Command::AddPaths(vec![fake]));
    let id = h.events.job_id("fake.pdf");
    h.events.job_where(
        id,
        "failed",
        |j| matches!(&j.stage, JobStage::Failed(m) if m.contains("not a PDF")),
    );
}

#[test]
fn model_load_failure_and_panics_are_contained() {
    let reply: common::Reply = Arc::new(|request| {
        if request.user.contains("PANIC") {
            Answer::Panic
        } else {
            Answer::Text(INVOICE_JSON.into())
        }
    });
    let h = Harness::new("contained", reply);
    let book = h.workbook("book.xlsx");
    *h.probe.fail_load.lock().unwrap() = Some("The model is broken.".into());
    h.ready(&book);
    h.send(Command::AddPaths(vec![h.invoice("a.pdf")]));
    let id = h.events.job_id("a.pdf");
    h.events.job_where(
        id,
        "failed",
        |j| matches!(&j.stage, JobStage::Failed(m) if m.contains("broken")),
    );
    assert!(
        h.events.runtime_states().contains(&RuntimeState::Failed("The model is broken.".into()))
    );

    *h.probe.fail_load.lock().unwrap() = None;
    let panic = h.dir.path().join("panic.pdf");
    let mut lines = INVOICE_LINES.to_vec();
    lines.push("PANIC");
    write_pdf(&panic, &lines);
    h.send(Command::AddPaths(vec![panic]));
    let id = h.events.job_id("panic.pdf");
    h.events.job_where(
        id,
        "failed",
        |j| matches!(&j.stage, JobStage::Failed(m) if m.contains("internal")),
    );
    // The service keeps working.
    h.send(Command::RetryJob(h.events.job_id("a.pdf")));
    h.events.job_where(h.events.job_id("a.pdf"), "review", |j| j.stage == JobStage::Review);
}

#[test]
fn busy_workbook_returns_the_job_to_review() {
    let h = Harness::new("busy", always(INVOICE_JSON));
    let book = h.workbook("book.xlsx");
    h.ready(&book);
    h.send(Command::AddPaths(vec![h.invoice("a.pdf")]));
    let id = h.events.job_id("a.pdf");
    let job = h.events.job_where(id, "review", |j| j.stage == JobStage::Review);

    let lock = h.dir.path().join("~$book.xlsx");
    std::fs::write(&lock, b"owner").unwrap();
    h.send(Command::ApproveJob { id, rows: job.rows.clone() });
    let notice = h.events.notice_containing("approve");
    assert_eq!(notice.level, NoticeLevel::Warning);
    assert!(notice.message.contains("Excel"), "{}", notice.message);
    let back = h.events.wait("back in review after appending", |events| {
        let appending = events.iter().position(
            |e| matches!(e, Event::Job(v) if v.id == id && v.stage == JobStage::Appending),
        )?;
        events[appending..].iter().find_map(|e| match e {
            Event::Job(v) if v.id == id && v.stage == JobStage::Review => Some(v.clone()),
            _ => None,
        })
    });
    assert_eq!(back.rows, job.rows, "the extraction is kept");

    std::fs::remove_file(&lock).unwrap();
    h.send(Command::ApproveJob { id, rows: job.rows });
    h.events.job_where(id, "done", |j| matches!(j.stage, JobStage::Done(_)));
    assert_eq!(table(&book).records, 1);
}

#[test]
fn layout_change_between_extraction_and_approval_re_extracts() {
    let reply: common::Reply = Arc::new(|request| {
        if request.system.contains("Amount") {
            Answer::Text(r#"{"rows":[{"Vendor":"Acme Supplies Ltd","Amount":1234.5}]}"#.into())
        } else {
            Answer::Text(INVOICE_JSON.into())
        }
    });
    let h = Harness::new("layout", reply);
    let book = h.workbook("book.xlsx");
    h.ready(&book);
    h.send(Command::AddPaths(vec![h.invoice("a.pdf")]));
    let id = h.events.job_id("a.pdf");
    let job = h.events.job_where(id, "review", |j| j.stage == JobStage::Review);

    // The user rebuilds the sheet with other columns while the job waits.
    std::fs::remove_file(&book).unwrap();
    Workbook::create(&book, "Invoices", &["Vendor", "Amount"]).unwrap();
    h.send(Command::ApproveJob { id, rows: job.rows });
    let job = h
        .events
        .job_where(id, "re-extracted", |j| j.stage == JobStage::Review && j.columns.len() == 2);
    assert_eq!(job.rows, rows(&[&["Acme Supplies Ltd", "1234.5"]]));
    assert!(job.warnings.iter().any(|w| w.contains("extracted again")), "{:?}", job.warnings);
    h.send(Command::ApproveJob { id, rows: job.rows });
    h.events.job_where(id, "done", |j| matches!(j.stage, JobStage::Done(_)));
    assert_eq!(table(&book).records, 1);
}

#[test]
fn workbook_commands() {
    let h = Harness::new("workbook", always(INVOICE_JSON));
    let created = h.dir.path().join("new.xlsx");
    h.send(Command::CreateWorkbook(created.clone()));
    let state = h.events.workbook_where("created", |w| matches!(w, WorkbookState::Open(_)));
    let WorkbookState::Open(view) = state else { unreachable!() };
    assert_eq!(view.path, created);
    let columns = view.target.unwrap().columns;
    let headers: Vec<_> = columns.iter().map(|c| c.header.as_str()).collect();
    assert_eq!(headers, parsek_core::pipeline::DEFAULT_HEADERS);
    // The template is typed from the start, by the sheet itself.
    let kinds: Vec<_> = columns.iter().map(|c| format!("{:?}", c.kind)).collect();
    assert_eq!(
        kinds,
        ["Date", "Text", "Text", "Text", "Number", "Number", "Number", "Text", "Date", "Text"]
    );
    let sheet = Workbook::open(&created).unwrap().table("Invoices").unwrap();
    assert!(sheet.columns.iter().all(|c| c.kind != parsek_xlsx::ColumnKind::Any));

    // Creating over an existing file is refused with a notice.
    h.send(Command::CreateWorkbook(created.clone()));
    assert_eq!(h.events.notice_containing("could not be created").level, NoticeLevel::Error);

    h.send(Command::SelectSheet("Nope".into()));
    h.events.notice_containing("no sheet named");

    h.send(Command::CloseWorkbook);
    h.events.workbook_where("closed", |w| *w == WorkbookState::None);
    assert_eq!(h.events.settings().workbook, None);

    // An unusable target is reported with the problem.
    let not_xlsx = h.dir.path().join("fake.xlsx");
    std::fs::write(&not_xlsx, "not a zip").unwrap();
    h.send(Command::OpenWorkbook(not_xlsx));
    h.events.workbook_where("unavailable", |w| matches!(w, WorkbookState::Unavailable { .. }));
}

#[test]
fn removing_the_selected_model_falls_back_to_no_selection() {
    let h = Harness::new("remove", always(INVOICE_JSON));
    let book = h.workbook("book.xlsx");
    h.ready(&book);
    h.send(Command::AddPaths(vec![h.invoice("a.pdf")]));
    let id = h.events.job_id("a.pdf");
    h.events.job_where(id, "review", |j| j.stage == JobStage::Review);
    h.send(Command::RemoveModel(ModelId::new(MODEL_ID)));
    h.events.wait("the custom model to disappear", |events| {
        events
            .iter()
            .rev()
            .find_map(|e| match e {
                Event::Models(m) => Some(m.iter().all(|m| m.id.as_str() != MODEL_ID)),
                _ => None,
            })
            .filter(|gone| *gone)
    });
    assert_eq!(h.events.settings().model, None);
    // The loaded model was unloaded (on the worker thread) before its file was deleted.
    assert!(h.events.runtime_states().ends_with(&[RuntimeState::Idle]));
    assert_eq!(h.probe.drops.load(Ordering::SeqCst), 1);
    assert!(!h.probe.dropped_elsewhere.load(Ordering::SeqCst));
    assert!(!h.config.data_dir.join("models/test-model.gguf").exists());

    h.send(Command::AddPaths(vec![h.invoice("b.pdf")]));
    let b = h.events.job_id("b.pdf");
    h.events.job_where(b, "model blocker", |j| j.waiting_for == Some(Blocker::Model));
}

#[test]
fn idle_model_is_unloaded() {
    let dir = common::TempDir::new("idle");
    let config = common::config(dir.path());
    common::install_fake_model(&config);
    let events = Arc::new(Recorder::default());
    let probe = Arc::new(common::EngineProbe::default());
    let sink = Arc::clone(&events);
    let service = Service::start_with_engine(
        config,
        move |e| sink.push(e),
        common::engine(always(INVOICE_JSON), Arc::clone(&probe)),
        Duration::from_millis(100),
    )
    .unwrap();
    let book = dir.path().join("book.xlsx");
    Workbook::create(&book, "Invoices", HEADERS).unwrap();
    let pdf = dir.path().join("a.pdf");
    write_pdf(&pdf, INVOICE_LINES);
    service.send(Command::SelectModel(ModelId::new(MODEL_ID)));
    service.send(Command::OpenWorkbook(book));
    service.send(Command::AddPaths(vec![pdf]));
    let id = events.job_id("a.pdf");
    events.job_where(id, "review", |j| j.stage == JobStage::Review);
    events.wait("idle after ready", |all| {
        let states: Vec<_> = all.iter().filter(|e| matches!(e, Event::Runtime(_))).collect();
        matches!(
            states.as_slice(),
            [.., Event::Runtime(RuntimeState::Ready), Event::Runtime(RuntimeState::Idle)]
        )
        .then_some(())
    });
    assert_eq!(probe.drops.load(Ordering::SeqCst), 1);
    drop(service);
}

#[test]
fn a_sink_may_send_commands_reentrantly() {
    let dir = common::TempDir::new("reentrant");
    let config = common::config(dir.path());
    common::install_fake_model(&config);
    let events = Arc::new(Recorder::default());
    let handle: Arc<OnceLock<Weak<Service>>> = Arc::new(OnceLock::new());
    let sink_handle = Arc::clone(&handle);
    let sink_events = Arc::clone(&events);
    let service = Arc::new(
        Service::start_with_engine(
            config,
            move |event| {
                // Approve every job as soon as it reaches review, from inside the sink.
                if let Event::Job(job) = &event
                    && job.stage == JobStage::Review
                    && let Some(service) = sink_handle.get().and_then(Weak::upgrade)
                {
                    service.send(Command::ApproveJob { id: job.id, rows: job.rows.clone() });
                }
                sink_events.push(event);
            },
            common::engine(always(INVOICE_JSON), Arc::default()),
            Duration::from_secs(600),
        )
        .unwrap(),
    );
    handle.set(Arc::downgrade(&service)).unwrap();
    let book = dir.path().join("book.xlsx");
    Workbook::create(&book, "Invoices", HEADERS).unwrap();
    let pdf = dir.path().join("a.pdf");
    write_pdf(&pdf, INVOICE_LINES);
    service.send(Command::SelectModel(ModelId::new(MODEL_ID)));
    service.send(Command::OpenWorkbook(book.clone()));
    service.send(Command::AddPaths(vec![pdf]));
    let id = events.job_id("a.pdf");
    events.job_where(id, "done", |j| matches!(j.stage, JobStage::Done(_)));
    assert_eq!(table(&book).records, 1);
    drop(service);
}

#[test]
fn shutdown_with_work_in_flight_is_prompt_and_drops_the_model_on_its_thread() {
    let h = Harness::new("shutdown", Arc::new(|_| Answer::Hang));
    let book = h.workbook("book.xlsx");
    h.ready(&book);
    h.send(Command::AddPaths(vec![h.invoice("a.pdf"), h.invoice("b.pdf")]));
    let id = h.events.job_id("a.pdf");
    h.events.job_where(id, "extracting", |j| matches!(j.stage, JobStage::Extracting { .. }));
    let probe = Arc::clone(&h.probe);
    let started = Instant::now();
    drop(h);
    assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
    assert_eq!(probe.drops.load(Ordering::SeqCst), 1);
    assert!(!probe.dropped_elsewhere.load(Ordering::SeqCst));
}

#[test]
fn default_headers_are_written_into_an_empty_sheet() {
    let h = Harness::new("empty-sheet", always(INVOICE_JSON));
    let book = h.dir.path().join("empty.xlsx");
    common::write_empty_sheet_workbook(&book);
    h.send(Command::OpenWorkbook(book.clone()));
    h.events.workbook_where(
        "the empty sheet",
        |w| matches!(w, WorkbookState::Open(v) if v.target == Err(TargetProblem::EmptySheet)),
    );
    h.send(Command::WriteDefaultHeaders);
    let state = h
        .events
        .workbook_where("headers", |w| matches!(w, WorkbookState::Open(v) if v.target.is_ok()));
    let WorkbookState::Open(view) = state else { unreachable!() };
    let table = view.target.unwrap();
    assert_eq!(table.columns.len(), parsek_core::pipeline::DEFAULT_HEADERS.len());
    assert_eq!((table.header_row, table.next_row), (1, 2));
    assert_eq!(table.columns[0].kind, parsek_core::ColumnKind::Date);
    // A second attempt is refused: the sheet is no longer empty.
    h.send(Command::WriteDefaultHeaders);
    h.events.notice_containing("empty sheet");
}

#[test]
fn a_target_broken_behind_the_services_back_makes_jobs_wait() {
    let full = r#"{"rows":[{"Date":"2026-01-31","Invoice No":"INV-2026-001","Vendor":"Acme Supplies Ltd","Description":"Office chairs and desks","Net":null,"VAT":null,"Total":1234.5,"Currency":"EUR","Due Date":null,"Source File":"a.pdf"}]}"#;
    let h = Harness::new("stale-target", always(full));
    let book = h.workbook("book.xlsx");
    h.send(Command::OpenWorkbook(book.clone()));
    h.events.workbook_where(
        "the workbook",
        |w| matches!(w, WorkbookState::Open(v) if v.target.is_ok()),
    );
    h.send(Command::AddPaths(vec![h.invoice("a.pdf")]));
    let id = h.events.job_id("a.pdf");
    h.events.job_where(id, "model blocker", |j| j.waiting_for == Some(Blocker::Model));
    // The sheet is emptied while the service still shows the old table.
    std::fs::remove_file(&book).unwrap();
    common::write_empty_sheet_workbook(&book);
    h.send(Command::SelectModel(ModelId::new(MODEL_ID)));
    h.events.job_where(id, "workbook blocker", |j| {
        j.stage == JobStage::Queued && j.waiting_for == Some(Blocker::Workbook)
    });
    h.events.workbook_where(
        "the empty sheet",
        |w| matches!(w, WorkbookState::Open(v) if v.target == Err(TargetProblem::EmptySheet)),
    );
    h.send(Command::WriteDefaultHeaders);
    let job = h.events.job_where(id, "review", |j| j.stage == JobStage::Review);
    assert_eq!(job.columns.len(), parsek_core::pipeline::DEFAULT_HEADERS.len());
    // Count the starts: transitions from `Queued` to `Reading`.
    let stages: Vec<JobStage> = h
        .events
        .all()
        .into_iter()
        .filter_map(|e| match e {
            Event::Job(j) if j.id == id => Some(j.stage),
            _ => None,
        })
        .collect();
    let started =
        stages.windows(2).filter(|w| w[0] == JobStage::Queued && w[1] == JobStage::Reading).count();
    assert_eq!(started, 2, "one failed start against the stale view, one real run");
}

/// Events of job `id` from position `from` on.
fn job_events(h: &Harness, id: parsek_core::JobId) -> Vec<(usize, parsek_core::JobView)> {
    h.events
        .all()
        .into_iter()
        .enumerate()
        .filter_map(|(i, e)| match e {
            Event::Job(j) if j.id == id => Some((i, j)),
            _ => None,
        })
        .collect()
}

#[test]
fn a_workbook_and_pdfs_in_one_add_paths_use_the_new_workbook() {
    let h = Harness::new("add-together", always(INVOICE_JSON));
    let old = h.workbook("old.xlsx");
    h.ready(&old);
    let pdf = h.invoice("a.pdf");
    h.send(Command::AddPaths(vec![pdf.clone()]));
    let first = h.events.job_id("a.pdf");
    let job = h.events.job_where(first, "review", |j| j.stage == JobStage::Review);
    h.send(Command::ApproveJob { id: first, rows: job.rows });
    h.events.job_where(first, "done", |j| matches!(j.stage, JobStage::Done(_)));

    // A brand-new workbook and the same document, dropped together.
    let new = h.workbook("new.xlsx");
    h.send(Command::AddPaths(vec![new.clone(), pdf]));
    let second = h.events.wait("the second job", |events| {
        events.iter().find_map(|e| match e {
            Event::Job(j) if j.id != first && j.source.ends_with("a.pdf") => Some(j.id),
            _ => None,
        })
    });
    let job = h.events.job_where(second, "review", |j| j.stage == JobStage::Review);
    assert_eq!(job.duplicate_of, None, "not a duplicate in the new workbook");
    // The job only started once the new workbook was known.
    let opened = h
        .events
        .all()
        .iter()
        .position(|e| matches!(e, Event::Workbook(WorkbookState::Open(v)) if v.path == new))
        .unwrap();
    let started = job_events(&h, second)
        .into_iter()
        .find(|(_, j)| j.stage == JobStage::Reading)
        .map(|(i, _)| i)
        .unwrap();
    assert!(started > opened, "the job started before the new workbook was open");
    // Every view of the job agreed: never flagged as a duplicate.
    assert!(job_events(&h, second).iter().all(|(_, j)| j.duplicate_of.is_none()));

    h.send(Command::ApproveJob { id: second, rows: job.rows });
    let done = h.events.job_where(second, "done", |j| matches!(j.stage, JobStage::Done(_)));
    let JobStage::Done(summary) = done.stage else { unreachable!() };
    assert_eq!(summary.workbook, new);
    assert_eq!(table(&new).records, 1);
    assert_eq!(table(&old).records, 1);
}

#[test]
fn switching_workbooks_retargets_jobs_in_review() {
    let reply: common::Reply = Arc::new(|request| {
        if request.system.contains("Amount") {
            Answer::Text(r#"{"rows":[{"Vendor":"Acme Supplies Ltd","Amount":1234.5}]}"#.into())
        } else {
            Answer::Text(INVOICE_JSON.into())
        }
    });
    let h = Harness::new("switch", reply);
    let a = h.workbook("a.xlsx");
    let b = h.dir.path().join("b.xlsx");
    Workbook::create(&b, "Invoices", &["Vendor", "Amount"]).unwrap();
    let pdf = h.invoice("doc.pdf");

    // The document is already in workbook B.
    h.ready(&b);
    h.send(Command::AddPaths(vec![pdf.clone()]));
    let first = h.events.job_id("doc.pdf");
    let job = h.events.job_where(first, "review", |j| j.stage == JobStage::Review);
    h.send(Command::ApproveJob { id: first, rows: job.rows });
    let done = h.events.job_where(first, "done", |j| matches!(j.stage, JobStage::Done(_)));
    let JobStage::Done(in_b) = done.stage else { unreachable!() };

    // Reviewed for A: not a duplicate there, four columns.
    h.send(Command::OpenWorkbook(a.clone()));
    h.send(Command::AddPaths(vec![pdf]));
    let id = h.events.wait("the second job", |events| {
        events.iter().find_map(|e| match e {
            Event::Job(j) if j.id != first => Some(j.id),
            _ => None,
        })
    });
    let job = h.events.job_where(id, "review for A", |j| j.stage == JobStage::Review);
    assert_eq!((job.columns.len(), job.duplicate_of.clone()), (4, None));

    // Switching to B: the review is redone for B's columns and flagged as a duplicate.
    h.send(Command::OpenWorkbook(b.clone()));
    let job = h
        .events
        .job_where(id, "review for B", |j| j.stage == JobStage::Review && j.columns.len() == 2);
    assert_eq!(job.duplicate_of, Some(in_b));
    assert_eq!(job.rows, rows(&[&["Acme Supplies Ltd", "1234.5"]]));
    assert!(job.warnings.iter().any(|w| w.contains("extracted again")), "{:?}", job.warnings);
    // No view ever showed A's four columns while B was the target.
    let opened_b = h
        .events
        .all()
        .iter()
        .rposition(|e| matches!(e, Event::Workbook(WorkbookState::Open(v)) if v.path == b))
        .unwrap();
    assert!(
        job_events(&h, id)
            .iter()
            .filter(|(i, _)| *i > opened_b)
            .all(|(_, j)| j.stage != JobStage::Review || j.columns.len() == 2)
    );

    // And back to A: not a duplicate there.
    h.send(Command::OpenWorkbook(a));
    let job = h.events.job_where(id, "review for A again", |j| {
        j.stage == JobStage::Review && j.columns.len() == 4
    });
    assert_eq!(job.duplicate_of, None);
}

#[test]
fn closing_the_workbook_requeues_reviewed_and_running_jobs() {
    let reply: common::Reply = Arc::new(|request| {
        if request.user.contains("HANG") { Answer::Hang } else { Answer::Text(INVOICE_JSON.into()) }
    });
    let h = Harness::new("close", reply);
    let book = h.workbook("book.xlsx");
    h.ready(&book);
    h.send(Command::AddPaths(vec![h.invoice("a.pdf")]));
    let first = h.events.job_id("a.pdf");
    let job = h.events.job_where(first, "review", |j| j.stage == JobStage::Review);
    h.send(Command::ApproveJob { id: first, rows: job.rows });
    h.events.job_where(first, "done", |j| matches!(j.stage, JobStage::Done(_)));

    // A duplicate in review, a job extracting and one queued behind it.
    h.send(Command::AddPaths(vec![h.invoice("copy.pdf")]));
    let copy = h.events.job_id("copy.pdf");
    h.events.job_where(copy, "duplicate review", |j| {
        j.stage == JobStage::Review && j.duplicate_of.is_some()
    });
    let hang = h.dir.path().join("hang.pdf");
    let mut lines = INVOICE_LINES.to_vec();
    lines.push("HANG");
    write_pdf(&hang, &lines);
    h.send(Command::AddPaths(vec![hang, h.invoice("queued.pdf")]));
    let running = h.events.job_id("hang.pdf");
    let queued = h.events.job_id("queued.pdf");
    h.events.job_where(running, "extracting", |j| matches!(j.stage, JobStage::Extracting { .. }));

    h.send(Command::CloseWorkbook);
    for (id, what) in [(copy, "copy"), (running, "running"), (queued, "queued")] {
        let job = h.events.job_where(id, what, |j| {
            j.stage == JobStage::Queued && j.waiting_for == Some(Blocker::Workbook)
        });
        assert!(job.rows.is_empty() && job.columns.is_empty(), "{what}: {job:?}");
        assert_eq!(job.duplicate_of, None, "{what}: no workbook, no duplicate");
    }

    // Reopening runs them again against the workbook, duplicate flag restored.
    h.send(Command::OpenWorkbook(book));
    let job = h.events.job_where(copy, "review again", |j| j.stage == JobStage::Review);
    assert!(job.duplicate_of.is_some());
    assert!(job.warnings.iter().any(|w| w.contains("extracted again")));
}
