//! Runs the built binary.

#![allow(clippy::unwrap_used, clippy::print_stdout, reason = "tests")]

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU32, Ordering};

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("parsek-cli-it-{label}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Runs the CLI with Parsek's folders inside `dir`.
fn cli(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_parsek-cli"))
        .args(args)
        .env("PARSEK_DATA_DIR", dir.join("data"))
        .env("PARSEK_CONFIG_DIR", dir.join("config"))
        .env("PARSEK_LOG_DIR", dir.join("logs"))
        .env_remove("PARSEK_LOG")
        .output()
        .unwrap()
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).unwrap()
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).unwrap()
}

/// A one-page PDF showing `lines` in Helvetica.
fn write_pdf(path: &Path, lines: &[&str]) {
    let mut content = String::new();
    for (i, line) in lines.iter().enumerate() {
        writeln!(content, "BT /F1 11 Tf 50 {} Td ({line}) Tj ET", 780 - 18 * i).unwrap();
    }
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 4 0 R \
         >> >> /Contents 5 0 R >>"
            .to_owned(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
        format!("<< /Length {} >>\nstream\n{content}endstream", content.len()),
    ];
    let mut out = String::from("%PDF-1.4\n");
    let mut offsets = Vec::new();
    for (i, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        writeln!(out, "{} 0 obj\n{body}\nendobj", i + 1).unwrap();
    }
    let xref = out.len();
    writeln!(out, "xref\n0 6\n0000000000 65535 f ").unwrap();
    for offset in offsets {
        writeln!(out, "{offset:010} 00000 n ").unwrap();
    }
    write!(out, "trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").unwrap();
    std::fs::write(path, out).unwrap();
}

const INVOICE: &[&str] = &[
    "Acme Supplies Ltd",
    "Invoice No: INV-2026-001",
    "Date: 2026-01-31",
    "Office chairs and desks",
    "Net: 1037.39 EUR",
    "VAT 19%: 197.11 EUR",
    "Total: 1234.50 EUR",
    "Due date: 2026-02-28",
];

#[test]
fn version_and_help() {
    let dir = TempDir::new("version");
    let out = cli(&dir.0, &["--version"]);
    assert!(out.status.success());
    assert_eq!(stdout(&out), format!("parsek-cli {}\n", env!("CARGO_PKG_VERSION")));

    let out = cli(&dir.0, &["--help"]);
    assert!(out.status.success());
    let text = stdout(&out);
    for command in ["models", "text", "inspect", "extract", "init", "Exit codes"] {
        assert!(text.contains(command), "{command} in {text}");
    }
    let out = cli(&dir.0, &["help", "extract"]);
    assert!(out.status.success());
    assert!(stdout(&out).contains("--dry-run"));
    assert_eq!(stdout(&cli(&dir.0, &["extract", "--help"])), stdout(&out));
}

#[test]
fn usage_errors_exit_with_2() {
    let dir = TempDir::new("usage");
    for args in [
        &["frobnicate"][..],
        &["--nope"],
        &["text"],
        &["inspect", "a.xlsx", "--sheet"],
        &["extract", "a.pdf", "--workbook", "w.xlsx"],
        &["models", "download"],
    ] {
        let out = cli(&dir.0, args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(out.stdout.is_empty());
        let err = stderr(&out);
        assert!(err.starts_with("parsek-cli: ") && err.contains("--help"), "{err}");
    }
}

#[test]
fn init_inspect_and_text() {
    let dir = TempDir::new("init");
    let book = dir.0.join("new.xlsx");
    let book_arg = book.to_str().unwrap();
    let out = cli(&dir.0, &["init", book_arg]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(book.exists());
    // Never overwrites.
    let out = cli(&dir.0, &["init", book_arg]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("already exists"));

    let out = cli(&dir.0, &["inspect", book_arg]);
    assert!(out.status.success(), "{}", stderr(&out));
    let text = stdout(&out);
    println!("{text}");
    assert!(text.contains("Sheet:  Invoices"));
    assert!(text.contains("header in row 1, 0 records, next row 2"));
    assert!(text.contains("J       Source File"), "{text}");

    let out = cli(&dir.0, &["inspect", book_arg, "--json"]);
    assert!(out.status.success());
    let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(value["sheet"], "Invoices");
    assert_eq!(value["table"]["columns"].as_array().unwrap().len(), 10);
    // `init` writes a typed template.
    let kinds: Vec<_> =
        value["table"]["columns"].as_array().unwrap().iter().map(|c| c["kind"].clone()).collect();
    assert_eq!(
        kinds,
        ["date", "text", "text", "text", "number", "number", "number", "text", "date", "text"]
    );

    let out = cli(&dir.0, &["inspect", book_arg, "--sheet", "Missing"]);
    assert_eq!(out.status.code(), Some(1));

    let pdf = dir.0.join("invoice.pdf");
    write_pdf(&pdf, INVOICE);
    let out = cli(&dir.0, &["text", pdf.to_str().unwrap()]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stdout(&out).starts_with("Acme Supplies Ltd\nInvoice No: INV-2026-001\n"));

    let out = cli(&dir.0, &["text", book_arg]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("not a PDF"));
}

#[test]
fn models_list_and_path() {
    let dir = TempDir::new("models");
    let out = cli(&dir.0, &["models", "path"]);
    assert!(out.status.success());
    assert_eq!(PathBuf::from(stdout(&out).trim_end()), dir.0.join("data").join("models"));
    let out = cli(&dir.0, &["models", "--json"]);
    assert!(out.status.success());
    let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(!value.as_array().unwrap().is_empty());
    assert!(value.as_array().unwrap().iter().all(|m| m["state"] == "not installed"));
    let out = cli(&dir.0, &["models"]);
    assert!(
        stdout(&out).starts_with("   ID") || stdout(&out).starts_with("ID"),
        "{}",
        stdout(&out)
    );
    let out = cli(&dir.0, &["models", "remove", "no-such-model"]);
    assert_eq!(out.status.code(), Some(1));
}

#[test]
fn extract_with_a_missing_model_file_fails_cleanly() {
    let dir = TempDir::new("extract-missing");
    let book = dir.0.join("w.xlsx");
    cli(&dir.0, &["init", book.to_str().unwrap()]);
    let pdf = dir.0.join("a.pdf");
    write_pdf(&pdf, INVOICE);
    let out = cli(
        &dir.0,
        &[
            "extract",
            pdf.to_str().unwrap(),
            "--workbook",
            book.to_str().unwrap(),
            "--model-file",
            dir.0.join("none.gguf").to_str().unwrap(),
        ],
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("does not exist"), "{}", stderr(&out));
}

/// Real extraction; runs only with `PARSEK_TEST_MODEL=/path/model.gguf`.
#[test]
fn real_model_dry_run_then_append() {
    let Some(model) = std::env::var_os("PARSEK_TEST_MODEL") else {
        println!("PARSEK_TEST_MODEL is not set; skipping");
        return;
    };
    let model = PathBuf::from(model);
    let dir = TempDir::new("real");
    let book = dir.0.join("invoices.xlsx");
    let book_arg = book.to_str().unwrap();
    assert!(cli(&dir.0, &["init", book_arg]).status.success());
    let pdf = dir.0.join("acme-invoice.pdf");
    write_pdf(&pdf, INVOICE);
    let base = [
        "extract",
        pdf.to_str().unwrap(),
        "--workbook",
        book_arg,
        "--model-file",
        model.to_str().unwrap(),
    ];

    let mut args = base.to_vec();
    args.push("--dry-run");
    let out = cli(&dir.0, &args);
    println!("$ parsek-cli {}\n{}{}", args.join(" "), stdout(&out), stderr(&out));
    assert!(out.status.success());
    assert!(stdout(&out).contains("not appended (dry run)"));

    let out = cli(&dir.0, &base);
    println!("$ parsek-cli {}\n{}{}", base.join(" "), stdout(&out), stderr(&out));
    assert!(out.status.success());
    assert!(stdout(&out).contains("appended 1 row(s) at row 2"));

    let mut args = base.to_vec();
    args.push("--json");
    let out = cli(&dir.0, &args);
    println!("$ parsek-cli {}\n{}{}", args.join(" "), stdout(&out), stderr(&out));
    let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(value["status"], "duplicate");

    let out = cli(&dir.0, &["inspect", book_arg]);
    println!("$ parsek-cli inspect {book_arg}\n{}", stdout(&out));
    assert!(stdout(&out).contains("1 records"));
}
