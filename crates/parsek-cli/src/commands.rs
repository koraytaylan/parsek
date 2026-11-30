//! The commands. Each returns `Err(message)` for a runtime failure (exit code 1).

use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use parsek_core::pipeline::{self, Ledger, LlamaGenerator};
use parsek_core::{AppendSummary, ColumnKind, ServiceConfig};
use parsek_models::{Fit, ModelSpec, Phase, State, Store};
use serde_json::{Value, json};

use crate::args::{Extract, ModelChoice};
use crate::format;

fn config() -> Result<ServiceConfig, String> {
    ServiceConfig::from_environment().map_err(|e| format!("cannot locate Parsek's folders: {e}"))
}

fn store() -> Result<Store, String> {
    let dir = config()?.data_dir.join("models");
    Store::open(&dir).map_err(|e| e.to_string())
}

fn find(store: &Store, id: &str) -> Result<ModelSpec, String> {
    store.models().into_iter().find(|m| m.id == id).ok_or_else(|| {
        format!("there is no model '{id}'; run 'parsek-cli models' to list the models")
    })
}

fn fit_label(fit: Fit) -> &'static str {
    match fit {
        Fit::Comfortable => "comfortable",
        Fit::Tight => "tight",
        Fit::TooLarge => "too large",
        Fit::Unknown => "unknown",
    }
}

fn state_label(state: State) -> String {
    match state {
        State::Installed => "installed".to_owned(),
        State::Partial { bytes } => format!("partial ({})", format::bytes(bytes)),
        State::Missing => "not installed".to_owned(),
    }
}

pub(crate) fn models_list(json: bool) -> Result<(), String> {
    let store = store()?;
    let models = store.models();
    let memory = parsek_models::total_memory();
    let recommended = parsek_models::recommended(&models, memory).map(|m| m.id.clone());
    if json {
        let list: Vec<Value> = models
            .iter()
            .map(|m| {
                json!({
                    "id": m.id,
                    "name": m.name,
                    "description": m.description,
                    "parameters": m.parameters,
                    "quantization": m.quantization,
                    "size_bytes": m.size_bytes,
                    "license": m.license,
                    "homepage": m.homepage,
                    "custom": m.custom,
                    "recommended": recommended.as_ref() == Some(&m.id),
                    "fit": fit_label(parsek_models::fit(m, memory)),
                    "state": state_label(store.state(m)),
                    "path": store.path(m),
                })
            })
            .collect();
        println!("{}", Value::Array(list));
        return Ok(());
    }
    let rows: Vec<Vec<String>> = models
        .iter()
        .map(|m| {
            vec![
                if recommended.as_ref() == Some(&m.id) { "*" } else { "" }.to_owned(),
                m.id.clone(),
                m.name.clone(),
                format::bytes(m.size_bytes),
                m.license.clone(),
                fit_label(parsek_models::fit(m, memory)).to_owned(),
                state_label(store.state(m)),
            ]
        })
        .collect();
    print!("{}", format::table(&["", "ID", "NAME", "SIZE", "LICENSE", "FIT", "STATE"], &rows));
    Ok(())
}

pub(crate) fn models_download(id: &str) -> Result<(), String> {
    let store = store()?;
    let spec = find(&store, id)?;
    let cancel = AtomicBool::new(false);
    let mut last: Option<(Instant, Phase)> = None;
    let path = store
        .download(&spec, &cancel, &mut |p| {
            let due = last.is_none_or(|(at, phase)| {
                phase != p.phase || at.elapsed() >= Duration::from_secs(1)
            });
            if !due {
                return;
            }
            last = Some((Instant::now(), p.phase));
            let percent = p.received_bytes.saturating_mul(100) / p.total_bytes.max(1);
            let verb = if p.phase == Phase::Verifying { "verifying" } else { "downloading" };
            eprintln!(
                "{verb} {id}: {percent}% ({} of {})",
                format::bytes(p.received_bytes),
                format::bytes(p.total_bytes)
            );
        })
        .map_err(|e| e.to_string())?;
    println!("{}", path.display());
    Ok(())
}

pub(crate) fn models_remove(id: &str) -> Result<(), String> {
    let store = store()?;
    let spec = find(&store, id)?;
    store.remove(&spec).map_err(|e| e.to_string())?;
    eprintln!("removed {id}");
    Ok(())
}

pub(crate) fn models_add(url: &str) -> Result<(), String> {
    let spec = store()?.add_custom(url).map_err(|e| e.to_string())?;
    println!("{}", spec.id);
    Ok(())
}

pub(crate) fn models_path() -> Result<(), String> {
    println!("{}", store()?.root().display());
    Ok(())
}

pub(crate) fn text(pdf: &Path) -> Result<(), String> {
    let source = pipeline::read(pdf, &AtomicBool::new(false)).map_err(|e| e.to_string())?;
    println!("{}", source.text());
    Ok(())
}

pub(crate) fn inspect(path: &Path, sheet: Option<&str>, json: bool) -> Result<(), String> {
    let workbook = parsek_xlsx::Workbook::open(path).map_err(|e| e.to_string())?;
    let chosen = pipeline::choose_sheet(&workbook, sheet)
        .ok_or_else(|| pipeline::Error::NoWorksheet.to_string())?;
    if let Some(wanted) = sheet
        && wanted != chosen
    {
        return Err(format!("the workbook has no visible sheet named '{wanted}'"));
    }
    let table = pipeline::usable_table(&workbook, &chosen);
    if json {
        let sheets: Vec<Value> = workbook
            .sheets()
            .iter()
            .map(|s| json!({ "name": s.name, "visible": s.visible }))
            .collect();
        let table_json = match &table {
            Ok(t) => json!({
                "header_row": t.header_row,
                "records": t.records,
                "next_row": t.next_row,
                "columns": t.columns.iter().map(|c| json!({
                    "letter": c.letter(),
                    "header": c.header,
                    "kind": kind_label(pipeline::column_kind(c)),
                    "samples": c.samples,
                })).collect::<Vec<_>>(),
            }),
            Err(_) => Value::Null,
        };
        let problem = table.as_ref().err().map(ToString::to_string);
        println!(
            "{}",
            json!({ "sheets": sheets, "sheet": chosen, "table": table_json, "problem": problem })
        );
        return table.map(|_| ()).map_err(|e| e.to_string());
    }
    let names: Vec<String> = workbook
        .sheets()
        .iter()
        .map(|s| if s.visible { s.name.clone() } else { format!("{} (hidden)", s.name) })
        .collect();
    println!("Sheets: {}", names.join(", "));
    println!("Sheet:  {chosen}");
    let table = table.map_err(|e| e.to_string())?;
    println!(
        "Table:  header in row {}, {} records, next row {}",
        table.header_row, table.records, table.next_row
    );
    println!();
    let rows: Vec<Vec<String>> = table
        .columns
        .iter()
        .map(|c| {
            vec![
                c.letter(),
                c.header.clone(),
                kind_label(pipeline::column_kind(c)).to_owned(),
                c.samples.join(" | "),
            ]
        })
        .collect();
    print!("{}", format::table(&["COLUMN", "HEADER", "KIND", "SAMPLES"], &rows));
    Ok(())
}

/// The kind a column is treated as having ([`pipeline::column_kind`]: the
/// sheet's evidence, else the kind its header implies).
fn kind_label(kind: ColumnKind) -> &'static str {
    match kind {
        ColumnKind::Text => "text",
        ColumnKind::Number => "number",
        ColumnKind::Date => "date",
        ColumnKind::Boolean => "boolean",
        ColumnKind::Computed => "computed",
        ColumnKind::Any => "any",
    }
}

pub(crate) fn init(path: &Path) -> Result<(), String> {
    pipeline::create_workbook(path).map_err(|e| e.to_string())?;
    println!("{}", path.display());
    Ok(())
}

/// What happened to one document.
enum Outcome {
    Appended(AppendSummary),
    Extracted,
    Duplicate(AppendSummary),
    Failed(String),
}

/// Running totals for the summary line.
#[derive(Default)]
struct Totals {
    documents: usize,
    appended_documents: usize,
    appended_rows: u64,
    extracted: usize,
    duplicates: usize,
    failed: usize,
    warnings: usize,
}

/// Runs `extract`; `Ok(false)` when a document failed.
pub(crate) fn extract(args: &Extract) -> Result<bool, String> {
    let workbook = std::path::absolute(&args.workbook).unwrap_or_else(|_| args.workbook.clone());
    // Fail fast on an unusable workbook, before loading a model.
    pipeline::open_target(&workbook, args.sheet.as_deref()).map_err(|e| e.to_string())?;
    let model_path = match &args.model {
        ModelChoice::File(path) => path.clone(),
        ModelChoice::Id(id) => {
            let store = store()?;
            let spec = find(&store, id)?;
            if store.state(&spec) != State::Installed {
                return Err(format!(
                    "the model '{id}' is not installed; run 'parsek-cli models download {id}'"
                ));
            }
            store.path(&spec)
        }
    };
    let mut ledger = Ledger::open(config()?.data_dir.join("ledger.json"));
    let mut generator: Option<LlamaGenerator> = None;
    let mut totals = Totals::default();
    for pdf in &args.pdfs {
        totals.documents += 1;
        let (outcome, report) =
            match process(pdf, &workbook, &model_path, args, &mut ledger, &mut generator) {
                Ok(done) => done,
                Err(Fatal(message)) => return Err(message),
            };
        totals.warnings += report.warnings;
        match &outcome {
            Outcome::Appended(summary) => {
                totals.appended_documents += 1;
                totals.appended_rows += u64::from(summary.rows);
            }
            Outcome::Extracted => totals.extracted += 1,
            Outcome::Duplicate(_) => totals.duplicates += 1,
            Outcome::Failed(_) => totals.failed += 1,
        }
        print_document(pdf, &outcome, &report, args.json);
    }
    // The model is dropped here, before the process exits.
    drop(generator);
    let summary = format!(
        "{} document(s): {} appended ({} rows), {} extracted without appending, {} skipped as \
         duplicates, {} failed; {} warning(s)",
        totals.documents,
        totals.appended_documents,
        totals.appended_rows,
        totals.extracted,
        totals.duplicates,
        totals.failed,
        totals.warnings
    );
    if args.json {
        eprintln!("{summary}");
    } else {
        println!("{summary}");
    }
    Ok(totals.failed == 0)
}

/// A failure that stops the whole run (the model cannot be loaded).
struct Fatal(String);

/// Extraction details for printing.
#[derive(Default)]
struct Report {
    headers: Vec<String>,
    rows: Vec<Vec<String>>,
    warning_texts: Vec<String>,
    warnings: usize,
}

fn process(
    pdf: &Path,
    workbook: &Path,
    model_path: &Path,
    args: &Extract,
    ledger: &mut Ledger,
    generator: &mut Option<LlamaGenerator>,
) -> Result<(Outcome, Report), Fatal> {
    let cancel = AtomicBool::new(false);
    let failed = |e: pipeline::Error| Ok((Outcome::Failed(e.to_string()), Report::default()));
    let source = match pipeline::read(pdf, &cancel) {
        Ok(source) => source,
        Err(error) => return failed(error),
    };
    if !args.force
        && let Some(previous) = ledger.find(&source.fingerprint, workbook)
    {
        return Ok((Outcome::Duplicate(previous), Report::default()));
    }
    // Re-detected for every document: earlier appends may have refined the column kinds.
    let target = match pipeline::open_target(workbook, args.sheet.as_deref()) {
        Ok(target) => target,
        Err(error) => return failed(error),
    };
    if generator.is_none() {
        eprintln!("loading {}", model_path.display());
        let loaded = LlamaGenerator::load(model_path).map_err(|e| Fatal(e.to_string()))?;
        *generator = Some(loaded);
    }
    let Some(model) = generator.as_mut() else { return Err(Fatal("no model".into())) };
    eprintln!("extracting {}", source.name);
    let options =
        pipeline::ExtractOptions { granularity: args.granularity, owner: args.owner.clone() };
    let extracted =
        match pipeline::extract_with(&source, &target.table, &options, model, &cancel, &mut |_| {})
        {
            Ok(extracted) => extracted,
            Err(error) => return failed(error),
        };
    let report = Report {
        headers: extracted.columns.iter().map(|c| c.header.clone()).collect(),
        rows: extracted.rows.clone(),
        warnings: extracted.warnings.len(),
        warning_texts: extracted.warnings,
    };
    if args.dry_run {
        return Ok((Outcome::Extracted, report));
    }
    let cells = match pipeline::to_cells(&target.table, &extracted.rows) {
        Ok(cells) => cells,
        Err(issues) => {
            let text: Vec<String> = issues
                .iter()
                .map(|i| format!("row {}, column {}: {}", i.row + 1, i.column + 1, i.message))
                .collect();
            return Ok((Outcome::Failed(text.join("; ")), report));
        }
    };
    match pipeline::append(workbook, &target.table, &cells) {
        Ok(summary) => {
            if let Err(error) = ledger.record(&source.fingerprint, &summary) {
                eprintln!("parsek-cli: warning: the append history could not be saved: {error}");
            }
            Ok((Outcome::Appended(summary), report))
        }
        Err(error) => Ok((Outcome::Failed(error.to_string()), report)),
    }
}

fn print_document(pdf: &Path, outcome: &Outcome, report: &Report, json: bool) {
    let file = pdf.display().to_string();
    if json {
        let rows: Vec<Value> = report
            .rows
            .iter()
            .map(|r| {
                Value::Object(
                    report
                        .headers
                        .iter()
                        .cloned()
                        .zip(r.iter().cloned().map(Value::String))
                        .collect(),
                )
            })
            .collect();
        let (status, detail) = match outcome {
            Outcome::Appended(s) => ("appended", summary_json(s)),
            Outcome::Extracted => ("extracted", Value::Null),
            Outcome::Duplicate(s) => ("duplicate", summary_json(s)),
            Outcome::Failed(message) => ("failed", Value::String(message.clone())),
        };
        let key = match outcome {
            Outcome::Failed(_) => "error",
            Outcome::Duplicate(_) => "duplicate_of",
            _ => "appended",
        };
        println!(
            "{}",
            json!({ "file": file, "status": status, "rows": rows, "warnings": report.warning_texts, key: detail })
        );
        return;
    }
    println!("== {file}");
    if !report.rows.is_empty() {
        let headers: Vec<&str> = report.headers.iter().map(String::as_str).collect();
        print!("{}", format::table(&headers, &report.rows));
    }
    for warning in &report.warning_texts {
        println!("warning: {warning}");
    }
    match outcome {
        Outcome::Appended(s) => {
            println!("appended {} row(s) at row {} of sheet '{}'", s.rows, s.first_row, s.sheet);
        }
        Outcome::Extracted => println!("not appended (dry run)"),
        Outcome::Duplicate(s) => println!(
            "skipped: already appended to sheet '{}' at row {} (use --force to process it again)",
            s.sheet, s.first_row
        ),
        Outcome::Failed(message) => println!("failed: {message}"),
    }
    println!();
}

fn summary_json(summary: &AppendSummary) -> Value {
    json!({
        "workbook": summary.workbook,
        "sheet": summary.sheet,
        "first_row": summary.first_row,
        "rows": summary.rows,
    })
}
