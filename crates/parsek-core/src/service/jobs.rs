//! The document job queue: stages, prerequisites, review and append.
//!
//! Jobs live in arrival order. At most one is with the inference worker
//! (`Reading`/`Extracting`); the first `Queued` job starts when the worker is
//! free and both prerequisites hold — the selected model is installed and the
//! workbook slot holds a usable table. While they do not, every queued job
//! shows the missing one in `waiting_for`; [`Control::schedule`] re-evaluates
//! this after every change to models, workbook or jobs.
//!
//! Jobs follow the workbook slot. While a workbook the user chose is being
//! opened (or created, re-read, given headers) no job starts, so nothing is
//! read or checked for duplicates against a workbook about to be replaced —
//! dropping a workbook together with PDFs works as expected. Whenever the
//! slot changes, every pending job's duplicate flag is recomputed for the new
//! workbook, and a job whose reviewed rows were made for another workbook,
//! sheet or set of columns goes straight back to the queue (with a note) to
//! be extracted for the new target: the review never shows rows that could
//! not be appended as shown. Running extractions for the old target are
//! stopped and queued again; appends already under way finish.
//!
//! The owner ([`Settings::owner`](crate::Settings::owner)) never reaches the
//! model: it reads the issuer's and recipient's names, and counterparty and
//! direction columns are derived from them in code. So changing the owner
//! re-runs nothing: reviewed jobs get exactly those cells (and the owner
//! warning) recomputed, every other cell — including the user's edits — is
//! kept, and a note says so when a value changed; jobs still extracting
//! apply the new owner when they finish; queued jobs start with it; appended
//! rows are never touched.
//!
//! Errors are mapped to what the user can do about them: a workbook open in
//! Excel sends the job back to review (the extraction is kept), a sheet whose
//! layout changed sends it back to the queue for re-extraction, and documents
//! that can never work (scans, password-protected files, …) fail with the
//! reason.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use parsek_xlsx::Table;

use super::control::{Control, normalize_owner};
use super::intake;
use super::worker::{JobRequest, Outcome, Work};
use super::writer::{Append, AppendFailure, Task};
use crate::api::{
    AppendSummary, Blocker, Event, JobId, JobStage, JobView, NoticeLevel, TargetProblem,
    WorkbookState,
};
use crate::pipeline::{self, ExtractOptions, Extracted, Fingerprint};
use crate::service::lock;

/// Shown on a reviewed job whose counterparty or direction changed with the owner.
const OWNER_NOTE: &str =
    "Your company name changed: the counterparty and direction columns were updated.";

/// One document job.
pub(crate) struct Job {
    pub(super) view: JobView,
    /// Raised to stop the worker's run of this job.
    pub(super) cancel: Arc<AtomicBool>,
    pub(super) fingerprint: Option<Fingerprint>,
    /// The workbook and table the reviewed rows were extracted for.
    target: Option<(PathBuf, Table)>,
    /// Notes for the user carried into the next extraction's warnings.
    notes: Vec<String>,
    /// The workbook and sheet the current run extracts for.
    run_target: Option<(PathBuf, String)>,
    /// The options the current run (or the reviewed rows) were extracted with.
    run_options: ExtractOptions,
    /// For a job in review: the extraction behind its rows and the notes
    /// shown above its own warnings, so owner changes can be applied in code.
    review: Option<(Extracted, Vec<String>)>,
}

impl Job {
    fn new(id: JobId, source: PathBuf) -> Self {
        Self {
            view: JobView {
                id,
                source,
                stage: JobStage::Queued,
                waiting_for: None,
                pages: None,
                columns: Vec::new(),
                rows: Vec::new(),
                warnings: Vec::new(),
                issues: Vec::new(),
                duplicate_of: None,
            },
            cancel: Arc::new(AtomicBool::new(false)),
            fingerprint: None,
            target: None,
            notes: Vec::new(),
            run_target: None,
            run_options: ExtractOptions::default(),
            review: None,
        }
    }

    /// Back to the queue, forgetting any extraction.
    fn requeue(&mut self) {
        self.view.stage = JobStage::Queued;
        self.view.columns.clear();
        self.view.rows.clear();
        self.view.warnings.clear();
        self.view.issues.clear();
        self.target = None;
        self.review = None;
    }

    fn file_name(&self) -> String {
        self.view.source.file_name().map_or_else(
            || self.view.source.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        )
    }

    fn running(&self) -> bool {
        matches!(self.view.stage, JobStage::Reading | JobStage::Extracting { .. })
    }
}

impl Control {
    fn job_index(&self, id: JobId) -> Option<usize> {
        self.jobs.iter().position(|job| job.view.id == id)
    }

    fn emit_job(&self, index: usize) {
        if let Some(job) = self.jobs.get(index) {
            self.emit(Event::Job(job.view.clone()));
        }
    }

    /// The usable target as last inspected: workbook path and sheet.
    fn current_target(&self) -> Option<(PathBuf, String)> {
        match &self.workbook {
            WorkbookState::Open(view) if view.target.is_ok() => {
                Some((view.path.clone(), view.sheet.clone()))
            }
            _ => None,
        }
    }

    /// The target jobs may start against: none while a workbook change the
    /// user asked for is still being inspected, so no job ever runs (or
    /// checks for duplicates) against a workbook that is about to be replaced.
    fn ready_workbook(&self) -> Option<(PathBuf, String)> {
        if self.pending_target > 0 { None } else { self.current_target() }
    }

    /// The options a job started now is extracted with.
    fn extract_options(&self) -> ExtractOptions {
        ExtractOptions {
            granularity: self.settings.granularity,
            owner: self.settings.owner.clone(),
        }
    }

    /// Changes the owner. Reviewed jobs whose columns depend on it get those
    /// columns recomputed in code — no model run — and every other cell,
    /// including the user's edits, is kept. Running jobs apply the new owner
    /// when they finish; queued ones start with it.
    pub(super) fn set_owner(&mut self, owner: Option<&str>) {
        let owner = normalize_owner(owner);
        if owner == self.settings.owner {
            return;
        }
        let new = owner.clone();
        self.update_settings(|s| s.owner = new);
        let mut requeued = false;
        for index in 0..self.jobs.len() {
            let job = &mut self.jobs[index];
            if job.view.stage != JobStage::Review {
                continue;
            }
            match job.review.as_mut() {
                Some((extracted, _)) if !extracted.depends_on_owner() => {}
                Some((extracted, notes)) => {
                    let before = extracted.rows.clone();
                    pipeline::apply_owner(extracted, owner.as_deref());
                    job.run_options.owner.clone_from(&owner);
                    // Copy only the cells the owner decides — the ones whose
                    // derived value changed — into the rows under review.
                    let mut changed = false;
                    for ((shown, old), new) in
                        job.view.rows.iter_mut().zip(&before).zip(&extracted.rows)
                    {
                        for ((cell, old), new) in shown.iter_mut().zip(old).zip(new) {
                            if old != new {
                                cell.clone_from(new);
                                changed = true;
                            }
                        }
                    }
                    let mut warnings = notes.clone();
                    if changed {
                        warnings.push(OWNER_NOTE.to_owned());
                    }
                    warnings.extend(extracted.warnings.iter().cloned());
                    if changed || warnings != job.view.warnings {
                        job.view.warnings = warnings;
                        self.emit_job(index);
                    }
                }
                // Reviewed before parties were kept: extract again.
                None => {
                    job.requeue();
                    job.notes.push(OWNER_NOTE.to_owned());
                    self.emit_job(index);
                    requeued = true;
                }
            }
        }
        if requeued {
            self.schedule();
        }
    }

    /// Brings every job in line with the workbook slot after it changed.
    ///
    /// * `duplicate_of` of every pending job is recomputed against the
    ///   workbook now in the slot (or cleared without one).
    /// * A job in review keeps its rows only while they can be appended as
    ///   shown: same workbook, same sheet, same columns. Otherwise it goes
    ///   back to the queue at once, with a note, and is extracted again for
    ///   the new target — the user never reviews rows meant for another table.
    /// * A job being read or extracted for another target is stopped and
    ///   queued again.
    ///
    /// Jobs that are appending are left alone: their rows are already on the
    /// way to the workbook they were approved for.
    pub(super) fn retarget_jobs(&mut self) {
        let current = self.current_target();
        let slot_path = match &self.workbook {
            WorkbookState::Open(view) => Some(view.path.clone()),
            WorkbookState::Unavailable { path, .. } => Some(path.clone()),
            WorkbookState::None => None,
        };
        let columns: Option<Vec<(String, String)>> =
            match &self.workbook {
                WorkbookState::Open(view) => view.target.as_ref().ok().map(|t| {
                    t.columns.iter().map(|c| (c.letter.clone(), c.header.clone())).collect()
                }),
                _ => None,
            };
        for index in 0..self.jobs.len() {
            let job = &self.jobs[index];
            if job.view.stage.is_terminal() || job.view.stage == JobStage::Appending {
                continue;
            }
            let duplicate = self.duplicate_of(job.fingerprint.as_ref(), slot_path.as_ref());
            let job = &mut self.jobs[index];
            let mut changed = job.view.duplicate_of != duplicate;
            job.view.duplicate_of = duplicate;
            if job.view.stage == JobStage::Review {
                let still_valid = job.target.as_ref().is_some_and(|(path, table)| {
                    let reviewed: Vec<(String, String)> =
                        table.columns.iter().map(|c| (c.letter(), c.header.clone())).collect();
                    current.as_ref() == Some(&(path.clone(), table.sheet.clone()))
                        && columns.as_ref() == Some(&reviewed)
                });
                if !still_valid {
                    job.requeue();
                    job.notes.push(
                        "The target workbook or sheet changed after extraction, so the                          document was extracted again for its current columns."
                            .to_owned(),
                    );
                    changed = true;
                }
            } else if job.running() && job.run_target != current {
                job.cancel.store(true, Ordering::Relaxed);
                job.requeue();
                changed = true;
            }
            if changed {
                self.emit_job(index);
            }
        }
    }

    fn duplicate_of(
        &self,
        fingerprint: Option<&Fingerprint>,
        workbook: Option<&PathBuf>,
    ) -> Option<AppendSummary> {
        lock(&self.ledger).find(fingerprint?, workbook?)
    }

    /// What queued jobs wait for, if anything.
    fn blocker(&self) -> Option<Blocker> {
        if self.ready_model().is_none() {
            Some(Blocker::Model)
        } else if self.ready_workbook().is_none() {
            Some(Blocker::Workbook)
        } else {
            None
        }
    }

    /// Updates `waiting_for` on queued jobs and starts the next job if possible.
    pub(super) fn schedule(&mut self) {
        let waiting = self.jobs.iter().any(|j| j.view.stage == JobStage::Queued);
        if waiting && self.blocker() == Some(Blocker::Model) {
            // Work needs the selected model: fetch it (see `auto_download`).
            self.auto_download();
        }
        let blocker = self.blocker();
        for index in 0..self.jobs.len() {
            let job = &mut self.jobs[index];
            if job.view.stage == JobStage::Queued && job.view.waiting_for != blocker {
                job.view.waiting_for = blocker;
                self.emit_job(index);
            }
        }
        if self.active.is_some() {
            return;
        }
        let (Some(model), Some((workbook, sheet))) = (self.ready_model(), self.ready_workbook())
        else {
            return;
        };
        let Some(index) = self.jobs.iter().position(|j| j.view.stage == JobStage::Queued) else {
            return;
        };
        let options = self.extract_options();
        let job = &mut self.jobs[index];
        job.cancel = Arc::new(AtomicBool::new(false));
        job.view.stage = JobStage::Reading;
        job.run_target = Some((workbook.clone(), sheet.clone()));
        job.run_options = options.clone();
        job.view.waiting_for = None;
        let request = JobRequest {
            id: job.view.id,
            source: job.view.source.clone(),
            model,
            workbook,
            sheet,
            options: options.clone(),
            cancel: Arc::clone(&job.cancel),
        };
        log::info!("job {} started", job.view.id);
        self.active = Some(job.view.id);
        let _ = self.work.send(Work::Job(request));
        self.emit_job(index);
    }

    pub(super) fn add_paths(&mut self, paths: Vec<std::path::PathBuf>) {
        let intake = intake::classify(paths);
        if let Some(first) = intake.workbooks.first() {
            if intake.workbooks.len() > 1 {
                self.notice(
                    NoticeLevel::Info,
                    format!(
                        "Several workbooks were added; rows go to \u{201c}{}\u{201d}.",
                        file_name(first)
                    ),
                );
            }
            self.open_workbook(first.clone());
        }
        for path in &intake.foreign_spreadsheets {
            self.notice(
                NoticeLevel::Warning,
                format!(
                    "\u{201c}{}\u{201d} is not an Excel workbook (.xlsx). Open it in your \
                     spreadsheet application, save it as an Excel workbook, and choose that file.",
                    file_name(path)
                ),
            );
        }
        for folder in &intake.empty_folders {
            self.notice(
                NoticeLevel::Info,
                format!("No PDF documents were found in \u{201c}{}\u{201d}.", file_name(folder)),
            );
        }
        for folder in &intake.truncated_folders {
            self.notice(
                NoticeLevel::Warning,
                format!(
                    "\u{201c}{}\u{201d} contains too many files; only the first documents found \
                     were added.",
                    file_name(folder)
                ),
            );
        }
        if intake.ignored > 0 {
            let what = match intake.ignored {
                1 => "1 item was".to_owned(),
                n => format!("{n} items were"),
            };
            self.notice(
                NoticeLevel::Info,
                format!(
                    "{what} skipped: only PDF documents, folders and .xlsx workbooks can \
                     be added."
                ),
            );
        }
        let blocker = self.blocker();
        let mut added = 0usize;
        for source in intake.documents {
            let present =
                self.jobs.iter().any(|j| j.view.source == source && !j.view.stage.is_terminal());
            if present {
                continue;
            }
            let mut job = Job::new(JobId(self.next_job), source);
            self.next_job += 1;
            job.view.waiting_for = blocker;
            self.emit(Event::Job(job.view.clone()));
            self.jobs.push(job);
            added += 1;
        }
        log::info!("{added} job(s) added");
        let selected = self.settings.model.as_ref().is_some_and(|id| self.has_model(id));
        if added > 0 && !selected {
            self.notice(NoticeLevel::Info, "Choose a model to process the documents.");
        }
        self.schedule();
    }

    pub(super) fn job_read(&mut self, id: JobId, pages: u32, fingerprint: Fingerprint) {
        let Some(index) = self.job_index(id) else { return };
        if !self.jobs[index].running() {
            return;
        }
        let workbook = self.jobs[index].run_target.clone().map(|(path, _)| path);
        let duplicate = self.duplicate_of(Some(&fingerprint), workbook.as_ref());
        let job = &mut self.jobs[index];
        job.view.pages = Some(pages);
        job.fingerprint = Some(fingerprint);
        job.view.duplicate_of = duplicate;
        self.emit_job(index);
    }

    pub(super) fn job_progress(&mut self, id: JobId, progress: f32) {
        let Some(index) = self.job_index(id) else { return };
        if !self.jobs[index].running() {
            return;
        }
        self.jobs[index].view.stage = JobStage::Extracting { progress };
        self.emit_job(index);
    }

    pub(super) fn job_finished(&mut self, id: JobId, outcome: Outcome) {
        if self.active == Some(id) {
            self.active = None;
        }
        if let Some(index) = self.job_index(id)
            && self.jobs[index].running()
        {
            let mut auto_append = None;
            let current = self.current_target();
            let owner = self.settings.owner.clone();
            let job = &mut self.jobs[index];
            match outcome {
                // Extracted for a target that has been replaced since: run again.
                Outcome::Extracted { workbook, table, .. }
                    if current
                        .as_ref()
                        .is_none_or(|(p, s)| *p != workbook || *s != table.sheet) =>
                {
                    job.requeue();
                }
                Outcome::Extracted { workbook, table, mut extracted } => {
                    // The owner may have changed while the model worked; the
                    // model's part does not depend on it, the columns are derived.
                    if job.run_options.owner != owner {
                        pipeline::apply_owner(&mut extracted, owner.as_deref());
                        job.run_options.owner.clone_from(&owner);
                    }
                    let notes = std::mem::take(&mut job.notes);
                    job.view.columns =
                        extracted.columns.iter().map(pipeline::column_view).collect();
                    job.view.rows.clone_from(&extracted.rows);
                    job.view.warnings.clone_from(&notes);
                    job.view.warnings.extend(extracted.warnings.iter().cloned());
                    job.review = Some((*extracted, notes));
                    job.view.issues.clear();
                    job.view.stage = JobStage::Review;
                    job.target = Some((workbook, table));
                    let clean = job.view.warnings.is_empty() && job.view.duplicate_of.is_none();
                    if self.settings.auto_append && clean {
                        auto_append = Some(job.view.rows.clone());
                    }
                }
                Outcome::TargetUnavailable(message) => {
                    log::info!("job {id}: the target sheet is unusable; waiting for the workbook");
                    job.requeue();
                    // Mark the shown target unusable at once, so `schedule` does not
                    // start the job again before the refresh below reports back.
                    if let WorkbookState::Open(view) = &mut self.workbook {
                        view.target = Err(TargetProblem::Other(message));
                        self.emit(Event::Workbook(self.workbook.clone()));
                    }
                    self.refresh_workbook();
                }
                Outcome::Cancelled => job.view.stage = JobStage::Cancelled,
                Outcome::Failed(message) => {
                    log::info!("job {id} failed: {message}");
                    job.view.stage = JobStage::Failed(message);
                }
            }
            match auto_append {
                Some(rows) => self.approve_job(id, rows),
                None => self.emit_job(index),
            }
        }
        self.schedule();
    }

    pub(super) fn cancel_job(&mut self, id: JobId) {
        let Some(index) = self.job_index(id) else { return };
        let job = &mut self.jobs[index];
        match job.view.stage {
            JobStage::Queued
            | JobStage::Reading
            | JobStage::Extracting { .. }
            | JobStage::Review => {
                job.cancel.store(true, Ordering::Relaxed);
                job.view.stage = JobStage::Cancelled;
                job.view.waiting_for = None;
                job.target = None;
                self.emit_job(index);
                self.schedule();
            }
            JobStage::Appending => self.notice(
                NoticeLevel::Info,
                "The rows are already being written and can no longer be stopped.",
            ),
            JobStage::Done(_) | JobStage::Failed(_) | JobStage::Cancelled => {}
        }
    }

    pub(super) fn retry_job(&mut self, id: JobId) {
        let Some(index) = self.job_index(id) else { return };
        let job = &mut self.jobs[index];
        if !matches!(job.view.stage, JobStage::Failed(_) | JobStage::Cancelled | JobStage::Review) {
            return;
        }
        job.requeue();
        job.view.duplicate_of = None;
        self.emit_job(index);
        // Retrying is a request to try again, including a cancelled or failed download.
        if let Some(model) = &self.settings.model {
            self.no_auto_download.remove(model.as_str());
        }
        self.schedule();
    }

    pub(super) fn dismiss_job(&mut self, id: JobId) {
        let Some(index) = self.job_index(id) else { return };
        let job = self.jobs.remove(index);
        job.cancel.store(true, Ordering::Relaxed);
        self.emit(Event::JobRemoved(id));
        self.schedule();
    }

    pub(super) fn clear_finished(&mut self) {
        let (finished, kept): (Vec<Job>, Vec<Job>) =
            std::mem::take(&mut self.jobs).into_iter().partition(|j| j.view.stage.is_terminal());
        self.jobs = kept;
        for job in finished {
            self.emit(Event::JobRemoved(job.view.id));
        }
    }

    pub(super) fn approve_job(&mut self, id: JobId, rows: Vec<Vec<String>>) {
        let Some(index) = self.job_index(id) else { return };
        if self.jobs[index].view.stage != JobStage::Review {
            return;
        }
        let current = self.current_target();
        let chosen = self.settings.workbook.clone();
        let job = &mut self.jobs[index];
        let Some((path, table)) = job.target.clone() else { return };
        // The user switched workbook or sheet since the extraction (possibly
        // still being opened): start over for the new target.
        if chosen.as_ref() != Some(&path)
            || current.as_ref().is_none_or(|(p, s)| *p != path || *s != table.sheet)
        {
            job.requeue();
            job.notes.push(
                "The target workbook or sheet changed after extraction, so the document was \
                 extracted again for the new columns."
                    .to_owned(),
            );
            self.emit_job(index);
            self.schedule();
            return;
        }
        if rows.is_empty() {
            job.view.rows = rows;
            job.view.issues.clear();
            self.emit_job(index);
            self.notice(NoticeLevel::Warning, "There are no rows to append.");
            return;
        }
        match pipeline::to_cells(&table, &rows) {
            Err(issues) => {
                job.view.rows = rows;
                job.view.issues = issues;
                self.emit_job(index);
            }
            Ok(cells) => {
                job.view.rows = rows;
                job.view.issues.clear();
                job.view.stage = JobStage::Appending;
                let append = Append {
                    id,
                    generation: self.generation,
                    path,
                    table,
                    cells,
                    fingerprint: job.fingerprint,
                };
                self.send_task(Task::Append(append));
                self.emit_job(index);
            }
        }
    }

    pub(super) fn job_appended(&mut self, id: JobId, result: Result<AppendSummary, AppendFailure>) {
        let Some(index) = self.job_index(id) else { return };
        if self.jobs[index].view.stage != JobStage::Appending {
            return;
        }
        let job = &mut self.jobs[index];
        let name = job.file_name();
        match result {
            Ok(summary) => {
                log::info!("job {id} done");
                job.view.stage = JobStage::Done(summary.clone());
                job.target = None;
                let fingerprint = job.fingerprint;
                self.emit_job(index);
                // Other pending copies of this document are now duplicates.
                for other in 0..self.jobs.len() {
                    let job = &mut self.jobs[other];
                    if other != index
                        && !job.view.stage.is_terminal()
                        && fingerprint.is_some()
                        && job.fingerprint == fingerprint
                        && job.run_target.as_ref().is_some_and(|(p, _)| *p == summary.workbook)
                    {
                        job.view.duplicate_of = Some(summary.clone());
                        self.emit_job(other);
                    }
                }
            }
            Err(AppendFailure::Workbook(error)) => {
                use parsek_xlsx::Error as X;
                match &error {
                    X::Busy { .. } => {
                        job.view.stage = JobStage::Review;
                        self.emit_job(index);
                        self.notice(
                            NoticeLevel::Warning,
                            format!("{error} Then approve \u{201c}{name}\u{201d} again."),
                        );
                    }
                    X::LayoutChanged | X::SheetNotFound(_) | X::EmptySheet | X::NoHeaderRow => {
                        job.requeue();
                        job.notes.push(
                            "The sheet's columns changed after extraction, so the document was \
                             extracted again."
                                .to_owned(),
                        );
                        self.emit_job(index);
                        self.notice(
                            NoticeLevel::Info,
                            format!(
                                "The sheet changed; \u{201c}{name}\u{201d} is extracted again for \
                                 its current columns."
                            ),
                        );
                    }
                    _ => {
                        let issue =
                            job.target.as_ref().and_then(|(_, t)| pipeline::issue_for(&error, t));
                        job.view.stage = JobStage::Review;
                        job.view.issues = issue.into_iter().collect();
                        self.emit_job(index);
                        self.notice(
                            NoticeLevel::Error,
                            format!(
                                "The rows of \u{201c}{name}\u{201d} were not appended. {error}"
                            ),
                        );
                    }
                }
            }
            Err(AppendFailure::Internal) => {
                job.view.stage = JobStage::Review;
                self.emit_job(index);
                self.notice(NoticeLevel::Error, super::INTERNAL_ERROR);
            }
        }
        self.schedule();
    }
}

fn file_name(path: &std::path::Path) -> String {
    path.file_name()
        .map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned())
}
