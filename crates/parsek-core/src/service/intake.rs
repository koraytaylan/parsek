//! Sorting dropped paths into documents, workbooks and everything else.
//!
//! Folders are scanned for PDFs with bounds on depth, entries visited and
//! documents found, so dropping a home directory by accident costs a moment,
//! not minutes. The scan never follows symbolic links to directories (which
//! makes loops impossible), skips hidden entries (`.`-prefixed: macOS `._*`
//! resource forks look like PDFs) and returns paths sorted, so the job order
//! is deterministic.

use std::fs;
use std::path::{Path, PathBuf};

/// Levels of subfolders scanned below a dropped folder.
const MAX_DEPTH: usize = 3;
/// Directory entries examined per dropped folder.
const MAX_ENTRIES: usize = 20_000;
/// Documents taken from one dropped folder.
const MAX_DOCUMENTS: usize = 500;

/// Dropped paths, classified.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Intake {
    /// PDF documents, in drop order (folder contents sorted).
    pub(crate) documents: Vec<PathBuf>,
    /// `.xlsx`/`.xlsm` workbooks, in drop order.
    pub(crate) workbooks: Vec<PathBuf>,
    /// Spreadsheets in formats that must be saved as `.xlsx` first.
    pub(crate) foreign_spreadsheets: Vec<PathBuf>,
    /// Folders that contained no PDF.
    pub(crate) empty_folders: Vec<PathBuf>,
    /// Folders whose scan stopped at a limit.
    pub(crate) truncated_folders: Vec<PathBuf>,
    /// Number of other files (and unreadable paths).
    pub(crate) ignored: usize,
}

/// Classifies `paths` (made absolute) by type.
pub(crate) fn classify(paths: Vec<PathBuf>) -> Intake {
    let mut intake = Intake::default();
    for path in paths {
        let path = std::path::absolute(&path).unwrap_or(path);
        if path.is_dir() {
            let (found, truncated) = scan(&path);
            if truncated {
                intake.truncated_folders.push(path.clone());
            }
            if found.is_empty() {
                intake.empty_folders.push(path);
            } else {
                intake.documents.extend(found);
            }
            continue;
        }
        match extension(&path).as_deref() {
            Some("pdf") if path.is_file() => intake.documents.push(path),
            Some("xlsx" | "xlsm") if path.is_file() => intake.workbooks.push(path),
            Some("xls" | "csv" | "ods" | "numbers" | "xlsb" | "tsv") => {
                intake.foreign_spreadsheets.push(path);
            }
            _ => intake.ignored += 1,
        }
    }
    intake
}

fn extension(path: &Path) -> Option<String> {
    path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase())
}

/// The PDFs below `root`, sorted, and whether a limit cut the scan short.
fn scan(root: &Path) -> (Vec<PathBuf>, bool) {
    let mut found = Vec::new();
    let mut visited = 0usize;
    let mut truncated = false;
    let mut pending = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = pending.pop() {
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            visited += 1;
            if visited > MAX_ENTRIES || found.len() >= MAX_DOCUMENTS {
                truncated = true;
                break;
            }
            if entry.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            // `DirEntry::file_type` does not follow symbolic links.
            let Ok(kind) = entry.file_type() else { continue };
            let path = entry.path();
            if kind.is_dir() {
                if depth < MAX_DEPTH {
                    pending.push((path, depth + 1));
                }
            } else if extension(&path).as_deref() == Some("pdf")
                && fs::metadata(&path).is_ok_and(|m| m.is_file())
            {
                found.push(path);
            }
        }
        if truncated {
            break;
        }
    }
    found.sort();
    (found, truncated)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "tests")]
mod tests {
    use super::*;
    use crate::test_support::TempDir;

    #[test]
    fn classifies_by_extension_and_scans_folders() {
        let dir = TempDir::new("intake");
        let root = dir.path();
        let touch = |rel: &str| {
            let path = root.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, b"x").unwrap();
            path
        };
        let a = touch("A.PDF");
        let book = touch("book.xlsx");
        let legacy = touch("old.xls");
        let other = touch("notes.txt");
        touch("folder/b.pdf");
        touch("folder/sub/a.pdf");
        touch("folder/.hidden.pdf");
        touch("folder/1/2/3/deep.pdf");
        touch("folder/1/2/3/4/too-deep.pdf");
        fs::create_dir_all(root.join("empty")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join("folder"), root.join("folder/sub/loop")).unwrap();

        let intake = classify(vec![
            a.clone(),
            root.join("folder"),
            book.clone(),
            legacy.clone(),
            other,
            root.join("empty"),
            root.join("missing.pdf"),
        ]);
        assert_eq!(
            intake.documents,
            [
                a,
                root.join("folder/1/2/3/deep.pdf"),
                root.join("folder/b.pdf"),
                root.join("folder/sub/a.pdf"),
            ]
        );
        assert_eq!(intake.workbooks, [book]);
        assert_eq!(intake.foreign_spreadsheets, [legacy]);
        assert_eq!(intake.empty_folders, [root.join("empty")]);
        assert!(intake.truncated_folders.is_empty());
        assert_eq!(intake.ignored, 2);
    }
}
