//! Native open and save dialogs.
//!
//! The platform dialogs answer asynchronously; each prompt awaits its answer
//! in a window task and turns it into a command, so the UI thread never waits.
//! The dialogs cannot filter by file type on every platform, so whatever the
//! user picks is handed to the service, which classifies it.

use std::path::{Path, PathBuf};

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::notification::Notification;
use gpui_kit::{App, PathPromptOptions, Window};
use parsek_core::Command;

use super::send;
use crate::strings;

/// Asks for PDF documents (or folders of them) and queues them.
pub(crate) fn add_documents(window: &mut Window, cx: &mut App) {
    let answer = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: true,
        multiple: true,
        prompt: Some(strings::PDF_FILTER_PROMPT.into()),
    });
    window
        .spawn(cx, async move |cx| match answer.await {
            Ok(Ok(Some(paths))) if !paths.is_empty() => {
                cx.update(|_, cx| send(Command::AddPaths(paths), cx)).ok();
            }
            Ok(Err(error)) => report(&error, cx),
            _ => {}
        })
        .detach();
}

/// Asks for an existing workbook and makes it the target.
pub(crate) fn choose_workbook(window: &mut Window, cx: &mut App) {
    let answer = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: Some(strings::WORKBOOK_FILTER_PROMPT.into()),
    });
    window
        .spawn(cx, async move |cx| match answer.await {
            Ok(Ok(Some(paths))) => {
                if let Some(path) = paths.into_iter().next() {
                    cx.update(|_, cx| send(Command::OpenWorkbook(path), cx)).ok();
                }
            }
            Ok(Err(error)) => report(&error, cx),
            _ => {}
        })
        .detach();
}

/// Asks where to create a new workbook (starting next to `near`, else in the
/// home folder) and creates it there.
pub(crate) fn create_workbook(near: Option<&Path>, window: &mut Window, cx: &mut App) {
    let directory = near
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .or_else(std::env::home_dir)
        .unwrap_or_default();
    let answer = cx.prompt_for_new_path(&directory, Some(strings::NEW_WORKBOOK_NAME));
    window
        .spawn(cx, async move |cx| match answer.await {
            Ok(Ok(Some(path))) => {
                let path = with_xlsx_extension(path);
                cx.update(|_, cx| send(Command::CreateWorkbook(path), cx)).ok();
            }
            Ok(Err(error)) => report(&error, cx),
            _ => {}
        })
        .detach();
}

/// Appends `.xlsx` when the user typed a name without it.
fn with_xlsx_extension(path: PathBuf) -> PathBuf {
    let has_extension =
        path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("xlsx"));
    if has_extension { path } else { path.with_extension("xlsx") }
}

/// Shows why a platform dialog could not be opened (e.g. no file chooser portal on Linux).
fn report(error: &impl std::fmt::Display, cx: &mut gpui_kit::AsyncWindowContext) {
    log::error!("file dialog failed: {error}");
    let message = error.to_string();
    cx.update(|window, cx| window.push_notification(Notification::error(message), cx)).ok();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xlsx_extension_is_added_once() {
        assert_eq!(with_xlsx_extension("a/b".into()), PathBuf::from("a/b.xlsx"));
        assert_eq!(with_xlsx_extension("a/b.XLSX".into()), PathBuf::from("a/b.XLSX"));
        assert_eq!(with_xlsx_extension("a/b.csv".into()), PathBuf::from("a/b.xlsx"));
    }
}
