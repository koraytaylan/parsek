//! The workbook thread: every workbook read and write, in order.
//!
//! Running all workbook I/O on one thread serialises appends (two approvals
//! can never race on the same file) and keeps potentially slow work — a large
//! workbook is re-read on every operation — off the control thread. Each task
//! carries the workbook *generation* it was issued for; the control thread
//! drops reports for a workbook the user has since replaced.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};

use parsek_xlsx::{Cell, Table, Workbook};

use super::{INTERNAL_ERROR, Msg, lock};
use crate::api::{AppendSummary, JobId, TargetProblem, WorkbookState, WorkbookView};
use crate::pipeline::{self, Fingerprint, Ledger};

/// Work for the workbook thread.
pub(crate) enum Task {
    /// Inspect the workbook and report its state.
    Inspect { generation: u64, path: PathBuf, sheet: Option<String> },
    /// Create a workbook with the default headers.
    Create { path: PathBuf },
    /// Write the default headers into an empty sheet.
    WriteHeaders { generation: u64, path: PathBuf, sheet: String },
    /// Append a job's rows, record them in the ledger, then re-inspect.
    Append(Append),
    /// Exit.
    Shutdown,
}

/// An approved job's rows.
pub(crate) struct Append {
    pub(crate) id: JobId,
    pub(crate) generation: u64,
    pub(crate) path: PathBuf,
    pub(crate) table: Table,
    pub(crate) cells: Vec<Vec<Cell>>,
    pub(crate) fingerprint: Option<Fingerprint>,
}

/// Why an append did not happen.
pub(crate) enum AppendFailure {
    /// The workbook refused; the file is unchanged.
    Workbook(parsek_xlsx::Error),
    /// A contained panic.
    Internal,
}

/// What the workbook thread tells the control thread.
pub(crate) enum Report {
    /// The workbook's current state (after any task that changes or reads it).
    /// `requested` is set for inspections the control thread asked for (and
    /// counts as pending until this report), clear for the refresh after an append.
    State { generation: u64, path: PathBuf, state: WorkbookState, requested: bool },
    /// A workbook was created (or could not be).
    Created { path: PathBuf, result: Result<WorkbookState, String> },
    /// Writing headers failed (a fresh [`Report::State`] follows either way).
    HeadersFailed(String),
    /// An append finished.
    Appended { id: JobId, result: Result<AppendSummary, AppendFailure> },
}

/// Runs tasks until told to stop or the channel closes.
pub(crate) fn run(tasks: &Receiver<Task>, ledger: &Arc<Mutex<Ledger>>, reports: &Sender<Msg>) {
    let send = |report| {
        let _ = reports.send(Msg::Writer(report));
    };
    while let Ok(task) = tasks.recv() {
        match task {
            Task::Inspect { generation, path, sheet } => {
                let state = contained(|| inspect(&path, sheet.as_deref()), &path);
                send(Report::State { generation, path, state, requested: true });
            }
            Task::Create { path } => {
                let result = catch_unwind(AssertUnwindSafe(|| {
                    pipeline::create_workbook(&path)
                        .map(|_| inspect(&path, None))
                        .map_err(|e| e.to_string())
                }))
                .unwrap_or_else(|_| Err(INTERNAL_ERROR.to_owned()));
                send(Report::Created { path, result });
            }
            Task::WriteHeaders { generation, path, sheet } => {
                let written = catch_unwind(AssertUnwindSafe(|| {
                    Workbook::open(&path)
                        .map_err(pipeline::Error::from)
                        .and_then(|book| pipeline::write_default_headers(&book, &sheet))
                        .map(|_| ())
                        .map_err(|e| e.to_string())
                }))
                .unwrap_or_else(|_| Err(INTERNAL_ERROR.to_owned()));
                if let Err(message) = written {
                    send(Report::HeadersFailed(message));
                }
                let state = contained(|| inspect(&path, Some(&sheet)), &path);
                send(Report::State { generation, path, state, requested: true });
            }
            Task::Append(append) => {
                let result = catch_unwind(AssertUnwindSafe(|| run_append(&append, ledger)))
                    .unwrap_or(Err(AppendFailure::Internal));
                send(Report::Appended { id: append.id, result });
                let state =
                    contained(|| inspect(&append.path, Some(&append.table.sheet)), &append.path);
                send(Report::State {
                    generation: append.generation,
                    path: append.path,
                    state,
                    requested: false,
                });
            }
            Task::Shutdown => break,
        }
    }
}

fn run_append(append: &Append, ledger: &Mutex<Ledger>) -> Result<AppendSummary, AppendFailure> {
    let summary = match pipeline::append(&append.path, &append.table, &append.cells) {
        Ok(summary) => summary,
        Err(pipeline::Error::Workbook(error)) => return Err(AppendFailure::Workbook(error)),
        Err(_) => return Err(AppendFailure::Internal),
    };
    log::info!(
        "job {}: appended {} rows at row {} of sheet {:?}",
        append.id,
        summary.rows,
        summary.first_row,
        summary.sheet
    );
    if let Some(fingerprint) = &append.fingerprint
        && let Err(error) = lock(ledger).record(fingerprint, &summary)
    {
        log::warn!("could not save the append history: {error}");
    }
    Ok(summary)
}

/// Runs an inspection, turning a panic into an `Unavailable` state.
fn contained(inspect: impl FnOnce() -> WorkbookState, path: &Path) -> WorkbookState {
    catch_unwind(AssertUnwindSafe(inspect)).unwrap_or_else(|_| WorkbookState::Unavailable {
        path: path.to_path_buf(),
        message: INTERNAL_ERROR.to_owned(),
    })
}

/// The workbook slot for the workbook at `path`, using sheet `preferred` if
/// it still exists (else the workbook's default sheet).
pub(crate) fn inspect(path: &Path, preferred: Option<&str>) -> WorkbookState {
    let unavailable =
        |message: String| WorkbookState::Unavailable { path: path.to_path_buf(), message };
    if !path.exists() {
        return unavailable(format!(
            "The workbook \u{201c}{}\u{201d} no longer exists. Choose it again or pick another \
             workbook.",
            path.display()
        ));
    }
    let workbook = match Workbook::open(path) {
        Ok(workbook) => workbook,
        Err(error) => return unavailable(error.to_string()),
    };
    let Some(sheet) = pipeline::choose_sheet(&workbook, preferred) else {
        return unavailable(pipeline::Error::NoWorksheet.to_string());
    };
    let target = match pipeline::usable_table(&workbook, &sheet) {
        Ok(table) => Ok(pipeline::table_view(&table)),
        Err(parsek_xlsx::Error::EmptySheet) => Err(TargetProblem::EmptySheet),
        Err(parsek_xlsx::Error::NoHeaderRow) => Err(TargetProblem::NoHeaderRow),
        Err(error) => Err(TargetProblem::Other(error.to_string())),
    };
    WorkbookState::Open(WorkbookView {
        path: path.to_path_buf(),
        sheets: workbook.sheets().iter().filter(|s| s.visible).map(|s| s.name.clone()).collect(),
        sheet,
        target,
    })
}
