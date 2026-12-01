//! Usage text.

use crate::args::Topic;

const OVERVIEW: &str = "\
parsek-cli — turn PDF invoices into spreadsheet rows with a local model

Usage:
  parsek-cli <command> [arguments] [options]

Commands:
  models [list]             List the available models (* marks the recommended one)
  models download <id>      Download (or resume downloading) a model
  models remove <id>        Delete a model's files (custom models are forgotten)
  models add <url>          Register a custom GGUF model by its https:// address
  models path               Print the folder models are stored in
  text <file.pdf>           Print the text read from a PDF
  inspect <workbook.xlsx>   Show a workbook's sheets and the detected table
  extract <file.pdf>...     Extract rows from PDFs and append them to a workbook
  init <new-workbook.xlsx>  Create a workbook with the default invoice columns
  help [command]            Show help for a command

Options:
  -h, --help                Show help
  -V, --version             Show the version

Exit codes: 0 success, 1 failure (for extract: any document failed), 2 usage error.
Results are printed on standard output, progress and diagnostics on standard error.
Set PARSEK_LOG=error|warn|info|debug|trace for log output. PARSEK_DATA_DIR overrides
where models and the append history are kept.
PARSEK_STEPWISE=0 makes the model write every answer in full instead of picking
values read from the document.
";

const MODELS: &str = "\
Usage:
  parsek-cli models [list] [--json]
  parsek-cli models download <id>
  parsek-cli models remove <id>
  parsek-cli models add <url>
  parsek-cli models path

list      Prints every catalog and custom model: identifier, name, size, licence,
          memory fit on this machine and installation state. '*' marks the model
          recommended for this machine. With --json, prints a JSON array.
download  Downloads the model, resuming an interrupted download, and verifies it.
          Progress is printed on standard error; the installed file's path on
          standard output. Interrupting (Ctrl-C) keeps the partial file.
remove    Deletes the model's files; a custom model is also forgotten.
add       Registers a custom model from a direct https:// link to a .gguf file
          (Hugging Face file pages are accepted) and prints its identifier.
          Nothing is downloaded yet.
path      Prints the folder models are stored in.
";

const TEXT: &str = "\
Usage:
  parsek-cli text <file.pdf>

Prints the layout text of the PDF: lines in reading order, columns separated by
spaces, pages separated by a line holding a form feed. This is what the model
reads, except that extraction may show it the dates as YYYY-MM-DD.
";

const INSPECT: &str = "\
Usage:
  parsek-cli inspect <workbook.xlsx> [--sheet NAME] [--json]

Shows the workbook's worksheets and, for the chosen sheet (default: the first
visible sheet with a usable table), the detected table: header row, number of
records, the row the next record goes to, and each column with its letter, kind
(text, number, date, boolean, any, computed) and recent sample values. A column
whose cells give no evidence takes the kind its header implies ('Due Date' is a
date, 'Total' a number); 'any' means neither tells.

Options:
  --sheet NAME   Inspect this worksheet
  --json         Print a JSON object
";

const EXTRACT: &str = "\
Usage:
  parsek-cli extract <file.pdf>... --workbook <file.xlsx> (--model <id> | --model-file <path.gguf>)
                     [--sheet NAME] [--granularity auto|document|line-items]
                     [--owner NAME] [--dry-run] [--force] [--json]

For each PDF, in order: reads it, extracts one row per document (or per line item)
for the columns of the workbook's table, prints the rows and any warnings, and
appends them to the workbook. Warnings are printed but do not prevent appending;
review them (or use --dry-run first). A document that was already appended to this
workbook (same content, any file name) is skipped unless --force is given.

Options:
  --workbook FILE        The workbook rows are appended to (required)
  --sheet NAME           The worksheet (default: the first one with a usable table)
  --model ID             An installed model (see 'parsek-cli models')
  --model-file PATH      A GGUF model file anywhere on disk
  --granularity MODE     auto (default: decided from the column headers),
                         document (one row per document) or
                         line-items (one row per line item)
  --owner NAME           Your company (or your own) name. It is matched against the
                         issuer and recipient names read from each document: a
                         counterparty column gets the other party and a direction
                         column says incoming (you are the recipient) or outgoing
                         (you are the issuer). Without it, documents are assumed
                         received: the counterparty is the issuer and the direction
                         stays empty. If it matches neither party or both, a warning says so.
                         The name is not given to the model.
  --dry-run              Extract and print, but do not append
  --force                Also process documents appended before
  --json                 Print one JSON object per document (JSON Lines)

A summary line is printed at the end (on standard error with --json). Exit code 1
if any document failed.
";

const INIT: &str = "\
Usage:
  parsek-cli init <new-workbook.xlsx>

Creates a workbook with one sheet, \"Invoices\", whose header row holds the default
invoice columns: Date, Invoice No, Vendor, Description, Net, VAT, Total, Currency,
Due Date, Source File. Each column is formatted for its kind (dates, amounts with
two decimals, text), as inferred from its header. Rename, remove or add columns as
you like: the headers are what the model extracts. An existing file is never
overwritten.
";

/// The help text for `topic` (or the overview).
pub(crate) fn text(topic: Option<Topic>) -> &'static str {
    match topic {
        None => OVERVIEW,
        Some(Topic::Models) => MODELS,
        Some(Topic::Text) => TEXT,
        Some(Topic::Inspect) => INSPECT,
        Some(Topic::Extract) => EXTRACT,
        Some(Topic::Init) => INIT,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn init_help_lists_the_real_default_headers() {
        let listed = parsek_core::pipeline::DEFAULT_HEADERS.join(", ");
        assert!(INIT.replace('\n', " ").contains(&listed), "{listed}");
    }
}
