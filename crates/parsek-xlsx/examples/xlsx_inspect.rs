//! Prints what `parsek-xlsx` detects in a workbook.
//!
//! ```text
//! cargo run -p parsek-xlsx --example xlsx_inspect -- path/to/book.xlsx [sheet]
//! ```

#![allow(clippy::print_stdout, clippy::print_stderr, reason = "a command-line example")]

use std::path::PathBuf;
use std::process::ExitCode;

use parsek_xlsx::Workbook;

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let Some(path) = args.next().map(PathBuf::from) else {
        eprintln!("usage: xlsx_inspect <workbook.xlsx> [sheet]");
        return ExitCode::FAILURE;
    };
    let book = match Workbook::open(&path) {
        Ok(book) => book,
        Err(error) => {
            eprintln!("{}: {error}", path.display());
            return ExitCode::FAILURE;
        }
    };
    println!("{}", path.display());
    for sheet in book.sheets() {
        let note = if sheet.visible { "" } else { " (hidden)" };
        println!("  sheet {:?}{note}", sheet.name);
    }
    let sheets: Vec<String> = match args.next() {
        Some(sheet) => vec![sheet.to_string_lossy().into_owned()],
        None => book.sheets().iter().map(|s| s.name.clone()).collect(),
    };
    println!("default sheet: {:?}", book.default_sheet());
    for sheet in sheets {
        println!();
        match book.table(&sheet) {
            Ok(table) => {
                println!(
                    "{sheet:?}: header row {}, {} records, next row {}",
                    table.header_row, table.records, table.next_row
                );
                if let Some(row) = table.blocked_by {
                    println!("  appends blocked by content in row {row}");
                }
                for column in &table.columns {
                    println!(
                        "  {:>3}  {:<32} {:<9} {:?}",
                        column.letter(),
                        column.header,
                        format!("{:?}", column.kind),
                        column.samples
                    );
                }
            }
            Err(error) => println!("{sheet:?}: {error}"),
        }
    }
    ExitCode::SUCCESS
}
