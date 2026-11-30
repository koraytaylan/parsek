//! Every user-facing string of the application.
//!
//! Kept in one place so the interface reads consistently and can be translated
//! later by swapping this module's contents. Strings with values are small
//! functions; everything else is a constant.

use parsek_core::{ColumnKind, Granularity, JobStage, MemoryFit, ThemeMode};

use crate::format;
use crate::state::ModelWait;

// Window and menus.
pub(crate) const ABOUT: &str = "About Parsek";
pub(crate) const QUIT: &str = "Quit Parsek";
pub(crate) const EDIT_MENU: &str = "Edit";
pub(crate) const FILE_MENU: &str = "File";
pub(crate) const UNDO: &str = "Undo";
pub(crate) const REDO: &str = "Redo";
pub(crate) const CUT: &str = "Cut";
pub(crate) const COPY: &str = "Copy";
pub(crate) const PASTE: &str = "Paste";
pub(crate) const SELECT_ALL: &str = "Select All";
pub(crate) const ADD_DOCUMENTS_MENU: &str = "Add Documents…";
pub(crate) const SETTINGS_MENU: &str = "Settings…";
pub(crate) const TAGLINE: &str = "Drop PDF invoices, get spreadsheet rows.";
pub(crate) const CLOSE: &str = "Close";
pub(crate) const SETTINGS_TOOLTIP: &str = "Settings";

pub(crate) fn about_text(version: &str, license: &str) -> String {
    format!("Version {version}\nLicensed under {license}.")
}

// Start-up failure.
pub(crate) const STARTUP_FAILED_TITLE: &str = "Parsek could not start";
pub(crate) const STARTUP_FAILED_HINT: &str =
    "Check that your user folders are writable, then open Parsek again.";

// First-run steps.
pub(crate) const STEP_MODEL: &str = "Choose a model";
pub(crate) const STEP_WORKBOOK: &str = "Choose a workbook";
pub(crate) const STEP_DOCUMENTS: &str = "Drop documents";

// Model card.
pub(crate) const MODEL_TITLE: &str = "Model";
pub(crate) const NO_MODEL: &str = "No model chosen";
pub(crate) const NO_MODEL_HINT: &str = "A model reads your documents on this computer.";
pub(crate) const CHOOSE_MODEL: &str = "Choose model…";
pub(crate) const CHANGE_MODEL: &str = "Change…";
pub(crate) const STATUS_NOT_INSTALLED: &str = "Not installed";
pub(crate) const STATUS_VERIFYING: &str = "Verifying…";
pub(crate) const STATUS_LOADING: &str = "Loading…";
pub(crate) const STATUS_READY: &str = "Ready";
pub(crate) const STATUS_FAILED: &str = "Failed";

pub(crate) fn status_downloading(percent: u8) -> String {
    format!("Downloading {percent} %")
}

// Models dialog.
pub(crate) const MODELS_TITLE: &str = "Models";
pub(crate) const PRIVACY_NOTE: &str =
    "Models run on this computer. Parsek only connects to the internet to download models.";
pub(crate) const RECOMMENDED: &str = "Recommended";
pub(crate) const CUSTOM: &str = "Custom";
pub(crate) const DOWNLOAD: &str = "Download";
pub(crate) const RESUME: &str = "Resume";
pub(crate) const CANCEL: &str = "Cancel";
pub(crate) const RETRY: &str = "Retry";
pub(crate) const USE: &str = "Use";
pub(crate) const DOWNLOAD_AND_USE: &str = "Download and use";
pub(crate) const IN_USE: &str = "In use";
pub(crate) const REMOVE: &str = "Remove";
pub(crate) const REMOVE_MODEL_TOOLTIP: &str = "Remove from this computer";
pub(crate) const VERIFYING: &str = "Verifying download…";
pub(crate) const ADD_CUSTOM_TITLE: &str = "Add a model by URL";
pub(crate) const ADD_CUSTOM_PLACEHOLDER: &str = "https://huggingface.co/…/model.gguf";
pub(crate) const ADD: &str = "Add";
pub(crate) const LICENSE_TOOLTIP: &str = "Open the model's page";
pub(crate) const NO_MODELS: &str = "No models are available.";

pub(crate) fn remove_model_title(name: &str) -> String {
    format!("Remove {name}?")
}

pub(crate) fn remove_model_body(size: u64) -> String {
    format!(
        "This deletes {} from this computer. You can download it again later.",
        format::format_bytes(size)
    )
}

pub(crate) fn partial_download(bytes: u64) -> String {
    format!("{} downloaded", format::format_bytes(bytes))
}

pub(crate) fn download_progress(received: u64, total: u64, rate: u64) -> String {
    let mut text = format!(
        "{} of {} · {}",
        format::format_bytes(received),
        format::format_bytes(total),
        format::format_rate(rate)
    );
    if let Some(eta) = format::format_eta(received, total, rate) {
        text.push_str(" · ");
        text.push_str(&eta);
        text.push_str(" left");
    }
    text
}

pub(crate) fn model_facts(parameters: &str, quantization: &str, size: u64) -> String {
    format!("{parameters} parameters · {quantization} · {}", format::format_bytes(size))
}

pub(crate) fn memory_fit(fit: MemoryFit) -> Option<&'static str> {
    match fit {
        MemoryFit::Comfortable => Some("Comfortable"),
        MemoryFit::Tight => Some("Tight fit"),
        MemoryFit::TooLarge => Some("Too large"),
        MemoryFit::Unknown => None,
    }
}

pub(crate) fn memory_fit_tooltip(fit: MemoryFit) -> &'static str {
    match fit {
        MemoryFit::Comfortable => "Fits into this computer's memory with room to spare.",
        MemoryFit::Tight => "Fits, but leaves little memory for other apps.",
        MemoryFit::TooLarge => "Needs more memory than this computer has.",
        MemoryFit::Unknown => "This computer's memory could not be determined.",
    }
}

// Workbook card.
pub(crate) const WORKBOOK_TITLE: &str = "Workbook";
pub(crate) const NO_WORKBOOK: &str = "No workbook chosen";
pub(crate) const NO_WORKBOOK_HINT: &str =
    "Rows are appended to an Excel workbook. Drop an .xlsx file here or choose one.";
pub(crate) const CHOOSE_WORKBOOK: &str = "Choose workbook…";
pub(crate) const CREATE_WORKBOOK: &str = "Create new…";
pub(crate) const OPEN_IN_APP_TOOLTIP: &str = "Open in your spreadsheet app";
pub(crate) const SHOW_IN_FOLDER: &str = "Show in folder";
pub(crate) const REFRESH: &str = "Reload from disk";
pub(crate) const CHANGE_WORKBOOK: &str = "Choose another workbook";
pub(crate) const CLOSE_WORKBOOK: &str = "Stop using this workbook";
pub(crate) const CHOOSE_ANOTHER: &str = "Choose another…";
pub(crate) const WRITE_HEADERS: &str = "Write default headers";
pub(crate) const EMPTY_SHEET: &str =
    "This sheet is empty. Parsek can write invoice column headers into it for you.";
pub(crate) const NO_HEADER_ROW: &str =
    "No header row was found. The first row of the table must contain the column names.";
pub(crate) const SHEET: &str = "Sheet";
pub(crate) const NEW_WORKBOOK_NAME: &str = "Invoices.xlsx";
pub(crate) const WORKBOOK_FILTER_PROMPT: &str = "Choose";

pub(crate) fn table_summary(columns: usize, records: u64, next_row: u32) -> String {
    let columns = plural(columns as u64, "column", "columns");
    let rows = plural(records, "row", "rows");
    format!("{columns} · {rows} · next row {next_row}")
}

pub(crate) fn column_kind(kind: ColumnKind) -> &'static str {
    match kind {
        ColumnKind::Text => "Text",
        ColumnKind::Number => "Number",
        ColumnKind::Date => "Date",
        ColumnKind::Boolean => "Yes / no",
        ColumnKind::Any => "Any value",
        ColumnKind::Computed => "Formula — filled by the workbook",
    }
}

pub(crate) fn column_tooltip(letter: &str, kind: ColumnKind) -> String {
    format!("Column {letter} · {}", column_kind(kind))
}

// Documents.
pub(crate) const DOCUMENTS_TITLE: &str = "Documents";
pub(crate) const DROP_TITLE: &str = "Drop PDF invoices here";
pub(crate) const DROP_HINT: &str =
    "Or choose files or a folder. Documents wait in line until a model and a workbook are ready.";
pub(crate) const BROWSE: &str = "Browse…";
pub(crate) const ADD_MORE: &str = "Add documents…";
pub(crate) const CLEAR_FINISHED: &str = "Clear finished";
pub(crate) const DROP_OVERLAY: &str = "Drop to add";
pub(crate) const DROP_OVERLAY_HINT: &str =
    "PDF documents are queued, an .xlsx file becomes the workbook, folders are searched for PDFs.";
pub(crate) const REVIEW: &str = "Review";
pub(crate) const DISMISS: &str = "Dismiss";
pub(crate) const OPEN_WORKBOOK: &str = "Open workbook";
pub(crate) const FIX_MODEL: &str = "Choose a model";
pub(crate) const FIX_WORKBOOK: &str = "Choose a workbook";
pub(crate) const DUPLICATE: &str = "Duplicate";
pub(crate) const IN_LINE: &str = "Waiting for its turn";
pub(crate) const PDF_FILTER_PROMPT: &str = "Add";

pub(crate) fn stage(stage: &JobStage) -> String {
    match stage {
        JobStage::Queued => "Queued".to_owned(),
        JobStage::Reading => "Reading".to_owned(),
        JobStage::Extracting { progress } => {
            format!("Extracting {} %", format::fraction_percent(*progress))
        }
        JobStage::Review => "Needs review".to_owned(),
        JobStage::Appending => "Appending".to_owned(),
        JobStage::Done(_) => "Done".to_owned(),
        JobStage::Failed(_) => "Failed".to_owned(),
        JobStage::Cancelled => "Cancelled".to_owned(),
    }
}

pub(crate) const WAITING_FOR_WORKBOOK: &str = "Waiting for a workbook";
pub(crate) const RETRY_DOWNLOAD: &str = "Retry download";

/// What a job row waiting for the model says. The lead row (the first waiting
/// job) carries the details; the others only say what they wait for.
pub(crate) fn model_wait(wait: &ModelWait, lead: bool) -> String {
    if !lead {
        return match wait {
            ModelWait::NoneChosen => "Waiting for a model",
            ModelWait::Downloading { .. } | ModelWait::Verifying => {
                "Waiting for the model download"
            }
            ModelWait::Loading => "Waiting for the model to load",
            ModelWait::DownloadStopped { .. }
            | ModelWait::DownloadFailed { .. }
            | ModelWait::LoadFailed(_)
            | ModelWait::Starting => "Waiting for the model",
        }
        .to_owned();
    }
    match wait {
        ModelWait::NoneChosen => "Choose a model to process this document".to_owned(),
        ModelWait::Downloading { name, received_bytes, total_bytes, bytes_per_second } => {
            let mut text = format!(
                "Downloading {name} — {} %",
                format::percent(*received_bytes, *total_bytes)
            );
            if *bytes_per_second > 0 {
                text.push_str(" · ");
                text.push_str(&format::format_rate(*bytes_per_second));
            }
            if let Some(eta) = format::format_eta(*received_bytes, *total_bytes, *bytes_per_second)
            {
                text.push_str(" · ");
                text.push_str(&eta);
                text.push_str(" left");
            }
            text
        }
        ModelWait::Verifying => "Verifying the model…".to_owned(),
        ModelWait::Loading => "Loading the model…".to_owned(),
        ModelWait::DownloadStopped { partial_bytes: 0, .. } => {
            "The model is not downloaded yet".to_owned()
        }
        ModelWait::DownloadStopped { partial_bytes, .. } => {
            format!("Model download paused · {}", partial_download(*partial_bytes))
        }
        ModelWait::DownloadFailed { message, .. } => format!("Model download failed: {message}"),
        ModelWait::LoadFailed(message) => format!("The model could not be loaded: {message}"),
        ModelWait::Starting => "Starting the model…".to_owned(),
    }
}

pub(crate) fn appended(rows: u32, first_row: u32) -> String {
    let rows = plural(u64::from(rows), "row", "rows");
    format!("Appended {rows} at row {first_row}")
}

pub(crate) fn pages(pages: u32) -> String {
    plural(u64::from(pages), "page", "pages")
}

pub(crate) fn warnings(count: usize) -> String {
    plural(count as u64, "warning", "warnings")
}

pub(crate) fn duplicate_tooltip(first_row: u32) -> String {
    format!("Already appended on row {first_row}")
}

// Review.
pub(crate) const APPEND: &str = "Append";
pub(crate) const REEXTRACT: &str = "Re-extract";
pub(crate) const DISCARD: &str = "Discard";
pub(crate) const WARNINGS_TITLE: &str = "Please check";
pub(crate) const NOTHING_EXTRACTED: &str = "Nothing was extracted from this document.";
pub(crate) const FIX_CELLS: &str = "Correct the highlighted cells, then append again.";

pub(crate) fn review_title(file: &str) -> String {
    format!("Review {file}")
}

pub(crate) fn scroll_for_columns(columns: usize) -> String {
    format!("Scroll sideways to see all {columns} columns.")
}

pub(crate) fn review_summary(rows: usize, sheet_next_row: Option<u32>) -> String {
    let rows_text = plural(rows as u64, "row", "rows");
    match sheet_next_row {
        Some(row) => format!("{rows_text} will be appended at row {row}."),
        None => format!("{rows_text} extracted."),
    }
}

pub(crate) fn duplicate_banner(first_row: u32) -> String {
    format!("This document was already appended on row {first_row}. Append it again?")
}

// Settings.
pub(crate) const SETTINGS_TITLE: &str = "Settings";
pub(crate) const AUTO_APPEND: &str = "Append automatically";
pub(crate) const AUTO_APPEND_HINT: &str =
    "Append rows without review when a document was read without warnings.";
pub(crate) const GRANULARITY: &str = "Rows per document";
pub(crate) const THEME: &str = "Appearance";
pub(crate) const OWNER: &str = "Your company";
pub(crate) const OWNER_PLACEHOLDER: &str = "Optional";
pub(crate) const OWNER_HINT: &str = "Lets Parsek tell incoming from outgoing invoices and fill counterparty \
     columns with the other party. It is matched against the names on each document and stays \
     on this computer.";

pub(crate) fn granularity(value: Granularity) -> (&'static str, &'static str) {
    match value {
        Granularity::Auto => {
            ("Automatic", "One row per line item when the sheet has line-item columns.")
        }
        Granularity::PerDocument => ("One row per document", "Line items are summarised."),
        Granularity::PerLineItem => {
            ("One row per line item", "Document fields are repeated on every row.")
        }
    }
}

pub(crate) fn theme(value: ThemeMode) -> &'static str {
    match value {
        ThemeMode::System => "System",
        ThemeMode::Light => "Light",
        ThemeMode::Dark => "Dark",
    }
}

/// `"1 row"`, `"2 rows"`.
fn plural(count: u64, one: &str, many: &str) -> String {
    if count == 1 { format!("1 {one}") } else { format!("{count} {many}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summaries_pluralise() {
        assert_eq!(table_summary(12, 348, 350), "12 columns · 348 rows · next row 350");
        assert_eq!(table_summary(1, 1, 3), "1 column · 1 row · next row 3");
        assert_eq!(appended(3, 350), "Appended 3 rows at row 350");
        assert_eq!(appended(1, 7), "Appended 1 row at row 7");
        assert_eq!(pages(1), "1 page");
        assert_eq!(warnings(0), "0 warnings");
    }

    #[test]
    fn progress_text_includes_eta_when_known() {
        assert_eq!(download_progress(0, 2048, 0), "0 B of 2.0 KiB · 0 B/s");
        assert_eq!(
            download_progress(1 << 20, 3 << 20, 1 << 20),
            "1.0 MiB of 3.0 MiB · 1.0 MiB/s · 2 s left"
        );
    }

    #[test]
    fn model_wait_lead_row_carries_the_details() {
        let id = parsek_core::ModelId::new("m");
        let downloading = |rate| ModelWait::Downloading {
            name: "IBM Granite 4.2 3B".to_owned(),
            received_bytes: 42 << 20,
            total_bytes: 100 << 20,
            bytes_per_second: rate,
        };
        let cases = [
            (
                ModelWait::NoneChosen,
                "Choose a model to process this document",
                "Waiting for a model",
            ),
            (
                downloading(12 << 20),
                "Downloading IBM Granite 4.2 3B — 42 % · 12.0 MiB/s · 5 s left",
                "Waiting for the model download",
            ),
            (
                downloading(0),
                "Downloading IBM Granite 4.2 3B — 42 %",
                "Waiting for the model download",
            ),
            (ModelWait::Verifying, "Verifying the model…", "Waiting for the model download"),
            (ModelWait::Loading, "Loading the model…", "Waiting for the model to load"),
            (
                ModelWait::DownloadStopped { id: id.clone(), partial_bytes: 0 },
                "The model is not downloaded yet",
                "Waiting for the model",
            ),
            (
                ModelWait::DownloadStopped { id: id.clone(), partial_bytes: 3 << 20 },
                "Model download paused · 3.0 MiB downloaded",
                "Waiting for the model",
            ),
            (
                ModelWait::DownloadFailed { id, message: "No space left".to_owned() },
                "Model download failed: No space left",
                "Waiting for the model",
            ),
            (
                ModelWait::LoadFailed("bad file".to_owned()),
                "The model could not be loaded: bad file",
                "Waiting for the model",
            ),
            (ModelWait::Starting, "Starting the model…", "Waiting for the model"),
        ];
        for (wait, lead, other) in cases {
            assert_eq!(model_wait(&wait, true), lead);
            assert_eq!(model_wait(&wait, false), other);
        }
    }

    #[test]
    fn stage_labels() {
        assert_eq!(stage(&JobStage::Extracting { progress: 0.42 }), "Extracting 42 %");
        assert_eq!(stage(&JobStage::Review), "Needs review");
    }
}
