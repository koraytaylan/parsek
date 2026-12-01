# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project
adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- **Desktop application** (GPUI Kit) for macOS, Windows and Linux: drop PDF invoices or bills (or
  folders, which are searched for PDFs) onto the window and the extracted data is appended as new
  rows to an XLSX workbook of your choice. First-run steps (choose a model, choose a workbook, drop
  documents), files passed on the command line or opened through the operating system (macOS Dock
  icon and "Open With", the Linux desktop entry), single-row documents reviewed as a form, a document queue with per-document stages, an editable review grid with warnings,
  duplicate banner and per-cell error highlighting, a models dialog with one "Download and use"
  action for a model that is not installed, document rows that say why they wait (download
  progress on the first row waiting for the model, a short line on the others, and a Choose a
  model, Download, Resume or Retry download button when the app will not move on by itself), and
  Settings for your company name, automatic appending, rows per document and light/dark/system
  appearance. Notices raised while the window is still being built, for example by files passed
  at launch, are shown once the window exists. Only macOS on Apple silicon has been built and run so far; the Windows, Linux and Intel macOS
  builds and the CI and release workflows have not run yet.
- **Command-line front end** (`parsek-cli`) for the same pipeline, without a window: `models`
  (`list`, `download`, `remove`, `add`, `path`), `text`, `inspect`, `extract` (`--dry-run`,
  `--force`, `--sheet`, `--granularity`, `--owner`, `--json`) and `init`, with documented exit
  codes.
- **Local extraction.** A GGUF language model runs on your machine through llama.cpp (Metal on Apple
  silicon, CPU elsewhere; Vulkan, CUDA and ROCm as opt-in build features). The model's own chat
  template is rendered faithfully, output is constrained by a grammar built from the sheet's columns
  (unless Parsek writes the answer itself, see **Stepwise answers**), the KV cache is reused across documents, and x86-64 processors without the required instruction
  sets get a clear message instead of a crash. Nothing is sent anywhere except model downloads.
- **Model catalog and store.** A curated, commit-pinned catalog of nine GGUF instruct models in
  three memory tiers with sizes, SHA-256 digests and licences read from the host, a memory-fit
  judgement and a recommended model for the machine (the largest comfortable model of at most
  8 GiB), custom models by `https://` address, and
  resumable, retrying, checksum- and header-verified downloads that trust the operating system's
  certificate store (so TLS-inspecting corporate proxies work). The catalog says that IBM Granite
  4.2 3B is best with simple invoices and English column headers. Qwen3.5 2B (1.1 GiB) and 0.8B (507 MiB) are listed for machines short of memory or time; the 0.8B model needs every row reviewed. Sizes are written by one rule in
  the catalog table, the application and the command-line tool: binary units, one decimal below
  100 of a unit, cut off rather than rounded.
- **Automatic model download.** Choosing a model that is not installed starts its download, and
  so do documents that wait for the selected model (one download and one notice, however many
  documents wait). A download the user cancelled or that failed is not restarted by itself until
  an explicit download, resume or retry, choosing the model again or retrying a failed document.
  With no model selected nothing is downloaded, and one notice asks the user to choose one.
- **Dates shown to the model as `YYYY-MM-DD`.** When the sheet has a date column and no date in
  the document could be read either way round, which keeps small models from garbling printed
  dates such as `17.02.2026`.
- **PDF reading.** Layout-preserving text extraction in pure Rust: reading order, table rows kept on
  one line, columns separated in proportion to their gaps, rotated text, filled-in form fields and
  invisible OCR text layers, with glyphs of one text operation never reordered. Input sizes, page
  counts, decompressed sizes (including what the PDF parser decodes internally) and work per page
  and per document are bounded; exceeding a budget is an error, not a silent truncation. Scanned PDFs and password-protected PDFs are reported with a clear message.
- **Column understanding.** A header is recognised as a known concept only when every word of it
  is accounted for. Headers that list alternatives (`A / B`, `|`, "or" in several languages) are
  split and combined by fixed rules. New concepts: counterparty, category, direction, payment
  status, reference and payment method. Category, status, method and description values may be
  written rather than copied; counterparty and direction are computed (see below). None of them is
  checked against the document text. Column names
  may be in another language than the document. For documents in several currencies, amounts and
  the currency column refer to the currency of the amount due, and a currency column that
  contradicts it raises a warning.
- **Optional ledger owner ("Your company").** With a company name (Settings, or `--owner` on the
  command line), counterparty columns get the other party and direction columns say incoming or
  outgoing; without it, documents are assumed received (counterparty is the issuer, direction is
  left empty). The name is optional and is stored in `settings.json`, and it never reaches the
  model: the model reads only the issuer's and the recipient's names, and code decides the two
  columns (owner matches the recipient: incoming, counterparty is the issuer; matches the issuer:
  outgoing, counterparty is the recipient; matches neither or both: counterparty is the issuer,
  direction empty and a warning naming both parties). Names are compared with case, accents,
  punctuation and legal-form words ignored. The direction word is taken from the column's own
  examples when they denote the direction, otherwise from the ledger language (eight languages).
  Changing the name in the app recomputes those two columns for documents in review without
  running the model again and keeps every other cell, including edits; running documents take the
  new name when they finish.
- **Language of written values.** The ledger's language is read from its headers (eight
  languages; at least two characteristic words and a strict majority, otherwise nothing is said),
  and when the sheet has a description, category, payment status or payment method column, the
  prompt asks for summaries and classifications in that language. Classification columns follow
  the wording of their existing examples.
- **Zero is a value, and two new warnings.** The prompt says that a printed 0 or 0.00 is a value.
  A tax amount of 0 with an empty tax-rate column, and a tax rate outside 0 to 50 %, raise
  warnings.
- **Length limits on model-written values.** Descriptions are limited to 120 characters and
  category, payment status and payment method values to 40 (by the grammar and by validation); a
  value typed in review is limited only by Excel's cell limit.
- **Zero-configuration table targeting.** The header row, column kinds, formats and recent values are
  inferred from the workbook itself (an Excel table, a sheet-level auto-filter, or a heuristic; from
  the header where the sheet gives no evidence, for common invoice columns in eight languages), and
  the column headers are the extraction schema. Header-only templates and workbooks that already
  contain records are both supported; one row per document or one per line item is chosen from the
  headers (or in Settings). A new workbook with default invoice columns, pre-formatted for dates, amounts and text, can be
  created.
- **Lossless, atomic workbook updates.** Existing content, styles, formulas and every untouched ZIP
  entry are preserved byte for byte when rows are appended; the file is replaced atomically and left
  untouched on any failure. Formula columns are filled down, pre-filled formula rows are filled in
  place, Excel tables grow, and an Excel table's totals row moves down when nothing refers to it.
  Content below the data, a workbook open in Excel or LibreOffice, read-only files and other
  obstructions are refused with a message that says what to do. Appends are serialised and safe
  against concurrent writers.
- **Validation and review aids.** Strict parsing of the model's answer with salvage of cut-off
  output, per-column value validation, a lenient parser for human formats during review (numbers
  with currency markers and either separator style, many date formats, month names in eight
  languages), date plausibility checks, a grounding check that flags numbers, dates and identifiers
  not printed in the document, consistency checks between related values (net + tax against total,
  quantity × unit price against line amount, due date against document date, ISO currency codes,
  currency against the currency of the amount due, a zero tax amount without a rate, a tax rate
  outside 0 to 50 %), and shortening of over-long documents with a
  warning.
- **Duplicate detection** by document content (SHA-256) and workbook, shared by the application and
  the command-line tool.
- **Persistence and diagnostics.** Settings and the append history are replaced atomically and
  survive damage (a damaged file is kept as `.bad`); per-platform data, settings and log folders
  with `PARSEK_DATA_DIR`, `PARSEK_CONFIG_DIR` and `PARSEK_LOG_DIR` overrides; a size-capped log file
  that records metadata, never document contents, with the level set by `PARSEK_LOG`.
- **Release pipeline:** a rolling `nightly` pre-release for every push to `develop`, and tagged
  releases for macOS (arm64, x86_64), Linux (x86_64, aarch64) and Windows (x86_64), created as
  drafts for a maintainer to publish, with SHA-256 checksums and build-provenance attestations. Signing and notarisation are wired in and
  activate when their secrets are configured.
- **Dependency policy:** a `cargo-deny` audit of advisories, licences, bans and sources in CI and
  weekly, with the rationale for every direct dependency recorded in `docs/DEPENDENCIES.md`.
- **Documentation:** `README.md`, `docs/ARCHITECTURE.md`, `docs/DEPENDENCIES.md` and
  `docs/TROUBLESHOOTING.md`, including model guidance from a small synthetic evaluation (nine
  cases, 137 fields per model, not a benchmark) of three catalog models.
- **Stepwise answers.** Where it can, Parsek writes the answer itself and the model only picks among
  the values read from the document: every date, number and identifier-like token, and the
  currencies, narrowed by three bookkeeping rules (due date not before the issue date, net + tax =
  total, quantity × unit price = line amount). It applies to sheets with one row per document, and
  to sheets with one row per line item when the item-line rule holds and it is clear which column
  takes the line amount; otherwise the model writes the whole answer as before. When the model gives
  all offered values less than 5 % probability together, it may write the value itself; the cell
  then carries the warning "the model wrote this value itself; it is not one of the values read from
  the document. Please check it." `PARSEK_STEPWISE=0` turns stepwise answers off. On the `first` set
  of the evaluation (14 documents, 132 fields), with stepwise answers off and on, Gemma 4 12B stayed
  at 132 fields right, Qwen3.5 4B went from 129 to 130, IBM Granite 4.2 3B from 119 to 126, Qwen3.5
  2B from 125 to 132 and Qwen3.5 0.8B from 114 to 129; the median time per document went from 4.0 s
  to 1.6 s, 2.2 s to 1.1 s, 1.3 s to 0.5 s, 1.1 s to 0.5 s and 0.7 s to 0.3 s. The other two sets
  are in the README under Small models.
- **Ambiguous dates are flagged.** A date printed with a day and a month that could be either way
  round (`03/04/2026`) now gets a warning that names the other reading, whichever way it was read,
  unless the document settles the order itself (a pattern such as `DD/MM/YYYY`, another date whose
  order is certain, or the same date written out).
- **Evaluation script.** `crates/parsek-extract/eval/evaluate.py` now has three synthetic sets:
  `first` (14 documents, 132 fields), `new` (7 documents, 60 fields) and `hard` (6 documents that
  break one of the rules on purpose, 52 fields). `--classic` runs the same sets with
  `PARSEK_STEPWISE=0`, so the model writes every answer in full.
