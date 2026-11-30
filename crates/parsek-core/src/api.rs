//! The message contract between a front end and the [`Service`](crate::Service).
//!
//! A front end (the desktop application, the command-line tool, a test) never
//! touches models, workbooks or documents directly. It sends [`Command`]s and
//! renders whatever the service reports back through [`Event`]s. Every event
//! carries a complete, self-contained snapshot of one slice of state, so a
//! front end needs no bookkeeping beyond "replace what I had with this".
//!
//! All types here are plain data: cheap to clone, `Send + Sync`, and free of
//! references to service internals.

use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Identifiers
// ---------------------------------------------------------------------------

/// Stable identifier of a model in the catalog (for example
/// `"qwen3.5-4b-q4_k_m"`) or of a user-added custom model.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ModelId(pub Arc<str>);

impl ModelId {
    /// Creates an identifier from any string-like value.
    pub fn new(id: impl Into<Arc<str>>) -> Self {
        Self(id.into())
    }

    /// The identifier as a string slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ModelId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Identifier of a document job, unique for the lifetime of a service.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct JobId(pub u64);

impl fmt::Display for JobId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "#{}", self.0)
    }
}

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

/// How many spreadsheet rows one document produces.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Granularity {
    /// Decide from the column headers: sheets with line-item columns
    /// (quantity, unit price, item description, …) get one row per line
    /// item, every other sheet gets one row per document.
    #[default]
    Auto,
    /// Always exactly one row per document.
    PerDocument,
    /// One row per line item, repeating the document-level fields.
    PerLineItem,
}

/// Colour scheme of the user interface.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    /// Follow the operating system.
    #[default]
    System,
    /// Always light.
    Light,
    /// Always dark.
    Dark,
}

/// User preferences, persisted by the service between runs.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// The model used for extraction, if one has been chosen.
    pub model: Option<ModelId>,
    /// The workbook rows are appended to, if one has been chosen.
    pub workbook: Option<PathBuf>,
    /// The worksheet inside [`Settings::workbook`]; `None` selects the best
    /// candidate automatically.
    pub sheet: Option<String>,
    /// Append extracted rows without waiting for review when the extraction
    /// produced no warnings.
    pub auto_append: bool,
    /// Row granularity policy.
    pub granularity: Granularity,
    /// Colour scheme.
    pub theme: ThemeMode,
    /// The name of the person or company the workbook's ledger belongs to,
    /// if the user gave one. Optional. It is compared with the issuer and
    /// recipient names read from each document: when it matches the
    /// recipient, a "counterparty" column gets the issuer and a "direction"
    /// column says incoming (a purchase); when it matches the issuer, the
    /// counterparty is the recipient and the direction outgoing (a sale).
    /// Without it, documents are assumed to be received from their issuer and
    /// the direction is left empty. The comparison happens in code — the name
    /// is not given to the model — and it never leaves the machine.
    /// Set with [`Command::SetOwner`]; stored trimmed, at most
    /// [`MAX_OWNER_CHARS`] characters, never empty.
    pub owner: Option<String>,
}

/// Longest [`Settings::owner`] kept, in characters; longer names are cut.
pub const MAX_OWNER_CHARS: usize = 200;

// ---------------------------------------------------------------------------
// Models
// ---------------------------------------------------------------------------

/// How well a model fits into this machine's memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryFit {
    /// Fits with headroom to spare.
    Comfortable,
    /// Fits, but leaves little memory for anything else.
    Tight,
    /// Larger than the memory this machine can offer.
    TooLarge,
    /// Installed memory could not be determined.
    Unknown,
}

/// Where a model's file is in its journey to disk.
#[derive(Clone, Debug, PartialEq)]
pub enum InstallState {
    /// Not on disk. `partial_bytes` is non-zero when an interrupted download
    /// can be resumed.
    NotInstalled {
        /// Bytes already on disk from an earlier, interrupted download.
        partial_bytes: u64,
    },
    /// Download in flight.
    Downloading {
        /// Bytes on disk so far.
        received_bytes: u64,
        /// Size of the complete file.
        total_bytes: u64,
        /// Smoothed transfer rate.
        bytes_per_second: u64,
    },
    /// Download complete; the checksum is being verified.
    Verifying,
    /// On disk and verified.
    Installed,
    /// The last download attempt failed; the message is user-presentable.
    Failed(String),
}

/// One model as a front end should present it.
#[derive(Clone, Debug, PartialEq)]
pub struct ModelView {
    /// Stable identifier.
    pub id: ModelId,
    /// Display name, e.g. `"Qwen3.5 4B"`.
    pub name: String,
    /// One-sentence description of what the model is good at.
    pub description: String,
    /// Parameter count label, e.g. `"4B"`.
    pub parameters: String,
    /// Quantization label, e.g. `"Q4_K_M"`.
    pub quantization: String,
    /// Size of the file on disk, in bytes.
    pub size_bytes: u64,
    /// SPDX identifier or short licence name.
    pub license: String,
    /// Page describing the model and its licence.
    pub homepage: String,
    /// `true` for models the user added by URL.
    pub custom: bool,
    /// `true` for the catalog model that best suits this machine.
    pub recommended: bool,
    /// Memory fit on this machine.
    pub fit: MemoryFit,
    /// Installation state.
    pub install: InstallState,
    /// `true` when this is the model selected for extraction.
    pub selected: bool,
}

/// State of the inference runtime for the selected model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RuntimeState {
    /// No model is loaded.
    Idle,
    /// The selected model is being loaded into memory.
    Loading,
    /// The selected model is loaded and ready.
    Ready,
    /// Loading failed; the message is user-presentable.
    Failed(String),
}

// ---------------------------------------------------------------------------
// Workbook
// ---------------------------------------------------------------------------

/// The kind of data a spreadsheet column holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColumnKind {
    /// Free text.
    Text,
    /// A number (amount, quantity, rate, …).
    Number,
    /// A calendar date.
    Date,
    /// A true/false flag.
    Boolean,
    /// Not determinable from the sheet; decided per value.
    Any,
    /// Filled by a spreadsheet formula; never extracted, replicated on append.
    Computed,
}

/// One column of the target table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColumnView {
    /// Header text.
    pub header: String,
    /// Column letter(s), e.g. `"C"`.
    pub letter: String,
    /// Inferred kind of the column's data.
    pub kind: ColumnKind,
}

/// The table rows will be appended to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableView {
    /// Columns in sheet order.
    pub columns: Vec<ColumnView>,
    /// 1-based row number of the header row.
    pub header_row: u32,
    /// Number of existing data rows.
    pub records: u64,
    /// 1-based row number the next appended row will occupy.
    pub next_row: u32,
}

/// What prevents a worksheet from being used as a target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TargetProblem {
    /// The sheet is completely empty; default headers can be written with
    /// [`Command::WriteDefaultHeaders`].
    EmptySheet,
    /// The sheet has content but no recognisable header row.
    NoHeaderRow,
    /// Anything else; the message is user-presentable.
    Other(String),
}

/// The selected workbook as a front end should present it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkbookView {
    /// Location on disk.
    pub path: PathBuf,
    /// Names of the visible worksheets, in workbook order.
    pub sheets: Vec<String>,
    /// The worksheet rows are appended to.
    pub sheet: String,
    /// The detected table, or why the sheet cannot be used.
    pub target: Result<TableView, TargetProblem>,
}

/// State of the workbook slot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkbookState {
    /// No workbook has been chosen.
    None,
    /// A workbook is open.
    Open(WorkbookView),
    /// The chosen workbook could not be opened (missing, locked, corrupt, …).
    Unavailable {
        /// Location that was tried.
        path: PathBuf,
        /// User-presentable reason.
        message: String,
    },
}

// ---------------------------------------------------------------------------
// Jobs
// ---------------------------------------------------------------------------

/// Where a document is in the pipeline.
#[derive(Clone, Debug, PartialEq)]
pub enum JobStage {
    /// Waiting for its turn (or for a model / workbook to become available;
    /// see [`JobView::waiting_for`]).
    Queued,
    /// The PDF is being read.
    Reading,
    /// The model is extracting records.
    Extracting {
        /// Estimated completion in `0.0..=1.0`.
        progress: f32,
    },
    /// Extraction finished; rows await approval.
    Review,
    /// Rows are being written to the workbook.
    Appending,
    /// Rows were appended.
    Done(AppendSummary),
    /// The job failed; the message is user-presentable.
    Failed(String),
    /// The user cancelled the job.
    Cancelled,
}

impl JobStage {
    /// `true` once the job will make no further progress on its own.
    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Done(_) | Self::Failed(_) | Self::Cancelled)
    }
}

/// What a queued job is waiting for besides its turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Blocker {
    /// No model is selected and installed.
    Model,
    /// No usable target workbook is open.
    Workbook,
}

/// Where appended rows ended up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppendSummary {
    /// Workbook the rows were written to.
    pub workbook: PathBuf,
    /// Worksheet name.
    pub sheet: String,
    /// 1-based number of the first appended row.
    pub first_row: u32,
    /// Number of appended rows.
    pub rows: u32,
}

/// A problem with one cell of the rows under review.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CellIssue {
    /// 0-based row index into [`JobView::rows`].
    pub row: usize,
    /// 0-based column index into [`JobView::columns`].
    pub column: usize,
    /// User-presentable explanation.
    pub message: String,
}

/// One document job as a front end should present it.
#[derive(Clone, Debug, PartialEq)]
pub struct JobView {
    /// Identifier.
    pub id: JobId,
    /// The source document.
    pub source: PathBuf,
    /// Current stage.
    pub stage: JobStage,
    /// Set while the job is queued behind a missing prerequisite.
    pub waiting_for: Option<Blocker>,
    /// Number of pages in the document, once known.
    pub pages: Option<u32>,
    /// Headers of the extractable columns, in sheet order. Computed columns
    /// are not listed. Empty until extraction finishes.
    pub columns: Vec<ColumnView>,
    /// Extracted rows, one string per entry of [`JobView::columns`], in
    /// canonical form: ISO-8601 dates (`2026-01-31`), plain decimal numbers
    /// (`1234.5`), `true`/`false`, and the empty string for "no value".
    pub rows: Vec<Vec<String>>,
    /// Non-fatal findings the user should look at before approving.
    pub warnings: Vec<String>,
    /// Cells rejected by the last [`Command::ApproveJob`].
    pub issues: Vec<CellIssue>,
    /// Set when the same document content was appended before.
    pub duplicate_of: Option<AppendSummary>,
}

// ---------------------------------------------------------------------------
// Notices
// ---------------------------------------------------------------------------

/// Severity of a [`Notice`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeLevel {
    /// Informational.
    Info,
    /// Something succeeded.
    Success,
    /// Something needs attention.
    Warning,
    /// Something failed.
    Error,
}

/// A transient, user-presentable message not tied to a state slice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    /// Severity.
    pub level: NoticeLevel,
    /// The message.
    pub message: String,
}

// ---------------------------------------------------------------------------
// Commands and events
// ---------------------------------------------------------------------------

/// A request from a front end to the service.
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    /// Start (or resume) downloading a model.
    DownloadModel(ModelId),
    /// Cancel an in-flight download, keeping the partial file for resumption.
    CancelDownload(ModelId),
    /// Delete a model's files from disk. Custom models are also forgotten.
    RemoveModel(ModelId),
    /// Use this model for extraction. The model does not have to be installed
    /// yet: jobs then wait with [`Blocker::Model`] until it is.
    SelectModel(ModelId),
    /// Register a custom GGUF model by its download URL.
    AddCustomModel {
        /// Direct `https://` URL of a `.gguf` file.
        url: String,
    },

    /// Use this workbook as the append target.
    OpenWorkbook(PathBuf),
    /// Create a new workbook with the default invoice columns and open it.
    CreateWorkbook(PathBuf),
    /// Forget the current workbook.
    CloseWorkbook,
    /// Re-read the current workbook from disk.
    RefreshWorkbook,
    /// Append to this worksheet of the current workbook.
    SelectSheet(String),
    /// Write the default invoice column headers into the (empty) current
    /// sheet.
    WriteDefaultHeaders,

    /// Hand files or folders to the service. PDFs become jobs, an `.xlsx`
    /// file becomes the target workbook, folders are scanned for PDFs, and
    /// anything else is reported through a [`Notice`].
    AddPaths(Vec<PathBuf>),
    /// Stop a queued or running job.
    CancelJob(JobId),
    /// Run a failed or cancelled job again, or re-extract a job in review.
    RetryJob(JobId),
    /// Append a reviewed job's rows. `rows` replaces the extracted rows
    /// (same shape as [`JobView::rows`]; cells may use any human format the
    /// service can read unambiguously, such as `31.01.2026` or `1.234,50`).
    /// When any cell is invalid nothing is appended: the job stays in review,
    /// [`JobView::rows`] becomes the submitted rows exactly as given, and the
    /// offending cells are listed in [`JobView::issues`].
    ApproveJob {
        /// The job to append.
        id: JobId,
        /// The rows as edited by the user.
        rows: Vec<Vec<String>>,
    },
    /// Remove a job from the list (cancelling it first if necessary).
    DismissJob(JobId),
    /// Remove every job in a terminal stage.
    ClearFinished,

    /// Change the auto-append preference.
    SetAutoAppend(bool),
    /// Change the row granularity policy.
    SetGranularity(Granularity),
    /// Change the colour scheme preference.
    SetTheme(ThemeMode),
    /// Set or clear [`Settings::owner`]. The name is trimmed and cut to
    /// [`MAX_OWNER_CHARS`]; an empty or blank name clears it. Jobs in review
    /// get their counterparty and direction cells recomputed (no new model
    /// run; other cells, including edits, are kept).
    SetOwner(Option<String>),
}

/// A state change reported by the service.
///
/// On start the service emits one of each snapshot event
/// ([`Event::Settings`], [`Event::Models`], [`Event::Runtime`],
/// [`Event::Workbook`]) so a front end can render immediately.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// The settings changed.
    Settings(Settings),
    /// The model list changed (including download progress).
    Models(Vec<ModelView>),
    /// The inference runtime changed state.
    Runtime(RuntimeState),
    /// The workbook slot changed.
    Workbook(WorkbookState),
    /// A job was added or changed.
    Job(JobView),
    /// A job was removed from the list.
    JobRemoved(JobId),
    /// A transient message for the user.
    Notice(Notice),
}
