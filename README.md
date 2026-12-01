# Parsek

Drop PDF invoices and bills onto a window. Parsek reads them with a language model that runs on your own computer and appends the extracted data as new rows to an Excel (XLSX) workbook. The workbook's own header row defines what is extracted, so there is nothing to configure: rename, add or remove a column in your sheet and the next document follows. Documents, extracted values and workbooks never leave the machine; the only network traffic is the download of model files, and only for a model you have chosen.

![The Parsek window with a model, a workbook and a queue of documents](docs/images/main.png)

> **Status: pre-release.** The version is `0.0.0` and no tagged release exists. The only builds are the **nightly snapshots** that CI publishes from the `develop` branch; they are unstable and replaced on every push.
>
> - **Verified:** every crate has hermetic unit and integration tests. macOS on Apple silicon is the only platform that has been built and run so far: the desktop application was driven end to end there through its window (model download, extraction, review, append, duplicate detection, quit). Workbooks written by Parsek were cross-checked with openpyxl.
> - **Not verified yet:** the CI and release workflows (`.github/workflows/`) have never run, and neither have the Windows, Linux and Intel macOS builds. Workbooks written by Parsek have not been opened in Excel, Numbers or LibreOffice. Drag-and-drop from the file manager and the native file dialogs are implemented against the GPUI sources but were not exercised by automation.
> - **Accuracy and speed.** There is no benchmark. Two small synthetic checks, neither of them a benchmark. The first: on four made-up invoices (English, German, Turkish) in one-row-per-document mode, IBM Granite 4.2 3B (Q4_K_M) extracted all ten fields of the default template correctly for each invoice (26 of 40 before the prompt was improved), at roughly 2 seconds per document on an Apple M3 Max with Metal; a 0.6B test model still made errors on the Turkish invoice, each of which raised a warning. The second, later and larger, compared three catalog models on nine synthetic cases (137 graded fields per model), including column names in another language than the document; its figures, which supersede an earlier 88-field round, are under [Model guidance from a small synthetic evaluation](#model-guidance-from-a-small-synthetic-evaluation). A third, reproducible evaluation of 27 synthetic documents in three sets compares the [small models](#small-models). Small models make mistakes, which is why every extraction can be reviewed before it is written.

## Contents

- [How it works](#how-it-works)
- [Screenshots](#screenshots)
- [Install](#install)
- [Models](#models)
- [Preparing a workbook](#preparing-a-workbook)
- [Reviewing extractions](#reviewing-extractions)
- [Command line](#command-line)
- [Privacy and security](#privacy-and-security)
- [Limitations](#limitations)
- [Building from source](#building-from-source)
- [Project layout](#project-layout)
- [Documentation, contributing, security, licence](#documentation-contributing-security-licence)
- [Acknowledgements](#acknowledgements)

## How it works

1. **Choose a model.** Pick one from the built-in catalog (the app recommends one that fits your memory comfortably, see [Models](#models)) or add any single-file GGUF model by its `https://` address. Choosing a model that is not installed starts its download; the download is resumable and the file is verified before it is used.
2. **Choose a workbook.** Drop an `.xlsx` file onto the window, choose one, or let Parsek create a new one with default invoice columns. If the workbook has several sheets, pick the one to fill.
3. **Drop PDFs.** Drop files or folders (folders are searched for PDFs), or use **Browse…** / **Add documents…**. Files can also be handed to the app at launch (`parsek invoice.pdf workbook.xlsx`, or `file://` URLs, is treated exactly like a drop; the Linux desktop entry passes files and declares the PDF and XLSX types), and on macOS through the Dock icon or "Open With" (the app registers as an alternate handler for PDF and XLSX files, so it does not take over the system default). Documents queue up and are processed one at a time. A document waits until a model and a workbook are ready, and its row says what it waits for: "Waiting for a workbook", or, for the model, the download progress on the first waiting row and a short line ("Waiting for a model", "Waiting for the model download", "Waiting for the model to load") on the others. Documents that wait for the selected model also start its download (see [Models](#models)).
4. **Review.** Each document ends in editable cells (a grid, or a form with one field per column when the document produced a single row), with warnings for anything that looks doubtful.
5. **Append.** The rows are added below the existing data. The workbook file is replaced atomically.

What the pipeline guarantees:

- **Local only.** Inference runs in-process through [llama.cpp](https://github.com/ggml-org/llama.cpp). Parsek's own code opens network connections in one place only: the model downloader and the "add a model by URL" check (see [Privacy and security](#privacy-and-security)).
- **Lossless, atomic workbook edits.** Parsek does not load and re-save your workbook through a spreadsheet library. Every ZIP entry that does not need to change is copied byte for byte, the few XML parts that do change are streamed through with untouched bytes passed along verbatim, and the result replaces the original with a single rename. If anything fails, the original file is left exactly as it was. Appends to the same file are serialised, also across processes that use Parsek.
- **Grammar-constrained output.** The model is not asked politely to produce JSON: a GBNF grammar built from your column headers and column kinds restricts, token by token, what it can emit when the model writes the whole answer; for stepwise answers see the next bullet. The output always has the shape `{"rows":[…]}`, with every column as a key in order, and dates in `YYYY-MM-DD`.
- **Values are picked, not retyped.** Where it can, Parsek writes the answer itself and the model only decides. Parsek reads the document's text and lists every date, every number, every identifier-like token (a word with a digit in it, such as `BW-20418`) and the currencies it names. Three bookkeeping rules narrow these lists: the due date is not before the issue date and is a different printed date; net + tax = total, where the tax is at most the largest percentage printed in the document (plus half a point) of the net amount, or 50 % when no percentage is printed, and the total is the last amount printed in the document (a withholding or deposit after it switches the rule off); and quantity × unit price = line amount, when the line amounts found add up to a number printed after them. A rule that does not apply narrows nothing. The model is asked only where several values are still possible, and for free text such as names and descriptions. When the model gives all the offered values less than 5 % probability together, it may write the value itself; the cell then carries the warning `the model wrote this value itself; it is not one of the values read from the document. Please check it.`, and totals and item lines that a rule decided cannot be written this way. Sheets with one row per document use stepwise answers for every document except one that had to be shortened to fit the context window; sheets with one row per line item use them only when the item-line rule holds and it is clear which column takes the line amount. In every other case the model writes the whole answer under the grammar, as before. The values are checked as before, whichever way they were written. Set `PARSEK_STEPWISE=0` to turn this off.
- <a id="dates-in-the-document"></a>**Dates in the document.** When the sheet has a date column, the model is shown the document's dates as `YYYY-MM-DD`, which small models otherwise often convert wrongly. If any date in the document could be read either way round (`05/06/2026`), all are left as printed. With stepwise answers (see **Values are picked, not retyped**), a date that could be read either way round is offered in both readings. Whichever reading ends up in the cell, the cell gets a warning that names the other one, unless the document settles the order itself. Values are still checked against the text as printed.
- **Review before append.** Nothing is written to the workbook until you approve it, unless you turn on **Append automatically** in Settings; that setting applies only to documents with no warnings and no duplicate.
- **Duplicate detection.** Each appended document is remembered by the SHA-256 of its bytes together with the workbook it went to. Adding the same file again, under any name, shows a "Duplicate" tag and a banner in review; the command-line tool skips it unless `--force` is given.

## Screenshots

| Review before appending | Models |
| --- | --- |
| ![The review dialog: extracted rows as editable cells, with a warning banner](docs/images/review.png) | ![The models dialog: the catalog with size, licence and memory fit](docs/images/models.png) |

The window follows the system light or dark appearance by default (Settings: **Appearance**).

![The Parsek window in dark mode](docs/images/main-dark.png)

## Install

There is no tagged release yet. Download a nightly snapshot from the [Releases page](https://github.com/koraytaylan/parsek/releases): open the pre-release named `nightly` and choose the archive for your system. File names have the form `parsek-<version-label>-<target>.<ext>`; for nightly builds the label looks like `0.0.0-nightly.<UTC date>.<short commit>`.

| System | File to download | What it contains | How to start it |
| --- | --- | --- | --- |
| macOS, Apple silicon | `…-aarch64-apple-darwin.dmg` | `Parsek.app`, an `Applications` shortcut, `Command Line Tool/parsek-cli`, licences, a short README | Drag `Parsek.app` onto `Applications`, then open it. |
| macOS, Intel | `…-x86_64-apple-darwin.dmg` | the same | the same |
| Linux, x86-64 | `…-x86_64-unknown-linux-gnu.tar.gz` | one directory with `bin/parsek`, `bin/parsek-cli`, `share/` (desktop entry, icons, AppStream metadata), `install.sh`, licences, README | Run `bin/parsek` in place, or `./install.sh` for a per-user install into `~/.local` (set `PREFIX` to change it, `--uninstall` to remove). |
| Linux, aarch64 | `…-aarch64-unknown-linux-gnu.tar.gz` | the same | the same |
| Windows, x86-64 | `…-x86_64-pc-windows-msvc.zip` | `parsek.exe`, `parsek-cli.exe`, licences, README | Extract anywhere and run `parsek.exe`. There is no installer; delete the folder to remove the program. |

Windows on ARM is not built. A `SHA256SUMS` file and build-provenance attestations accompany every build; to verify a download:

```sh
sha256sum --check --ignore-missing SHA256SUMS      # shasum -a 256 -c on macOS
gh attestation verify parsek-<label>-<target>.<ext> --repo koraytaylan/parsek
```

### Unsigned builds

Nothing is signed with a developer certificate yet (signing is wired into the release workflow but needs secrets that are not configured; see [`packaging/README.md`](packaging/README.md)).

- **macOS:** the app is only ad-hoc signed, so Gatekeeper may refuse to open it. Control-click `Parsek.app`, choose **Open**, and confirm once. Alternatively remove the quarantine flag: `xattr -dr com.apple.quarantine /Applications/Parsek.app`.
- **Windows:** the executables are unsigned, so SmartScreen shows "Windows protected your PC". Choose **More info**, then **Run anyway**.

### System requirements

| | Requirement |
| --- | --- |
| macOS | macOS 15 or later. Apple silicon runs the model on the GPU through Metal; on Intel Macs the model runs on the CPU. |
| Linux | A glibc-based distribution with **glibc 2.35 or newer** (Ubuntu 22.04+, Debian 12+, Fedora 36+, openSUSE Leap 15.6+; RHEL, Alma and Rocky 9 are too old). The GUI needs a Wayland or X11 session with a working Vulkan driver and the libraries GPUI loads; on Debian or Ubuntu: `sudo apt install libfontconfig1 libxkbcommon-x11-0 libvulkan1 mesa-vulkan-drivers`. The command-line tool needs no display. |
| Windows | x86-64. The C runtime is linked statically, so no Visual C++ redistributable is needed. A minimum Windows version has not been established; the build runs on GitHub's `windows-2025` image. |
| x86-64 CPUs (all systems) | AVX2, FMA, F16C and BMI2: Intel Haswell (2013) or newer, AMD Excavator or Zen or newer. On an older processor Parsek still starts and the model fails to load with a message that says so. |
| Linux aarch64 | Plain ARMv8-A; quantised models run slower than on a build tuned for the machine. |
| GPU | Metal on Apple silicon only. The Linux and Windows release builds run on the CPU: the Vulkan, CUDA and ROCm back ends are opt-in cargo features that the release build does not enable. |
| Memory | Enough for the model you choose; see [Models](#models). |
| Disk | The size of the model files you download (507 MiB to 18.0 GiB for the catalog, sizes as in [Models](#models)), plus the partial file while a download is running. |

## Models

Parsek ships a curated catalog of GGUF instruct models. Sizes, SHA-256 digests and licences were read from the model host (Hugging Face) on 2026-12-01, and every address is pinned to a repository commit, so the bytes behind an entry cannot change. The catalog is data (`crates/parsek-models/src/catalog.json`), refreshed with a script rather than by hand; see [`crates/parsek-models/tools/README.md`](crates/parsek-models/tools/README.md).

| Name | Id (for the CLI) | Parameters | Quantisation | Download | Licence | Comfortable from |
| --- | --- | --- | --- | --- | --- | --- |
| Qwen3.5 4B | `qwen3.5-4b-q4_k_m` | 4B | Q4_K_M | 2.8 GiB | apache-2.0 | 7.6 GiB RAM |
| IBM Granite 4.2 3B | `granite-4.2-3b-q4_k_m` | 3B | Q4_K_M | 2.0 GiB | apache-2.0 | 6.7 GiB RAM |
| Qwen3.5 2B | `qwen3.5-2b-q4_k_m` | 2B | Q4_K_M | 1.1 GiB | apache-2.0 | 5.5 GiB RAM |
| Qwen3.5 0.8B | `qwen3.5-0.8b-q4_k_m` | 0.8B | Q4_K_M | 507 MiB | apache-2.0 | 4.7 GiB RAM |
| Qwen3.5 9B | `qwen3.5-9b-q4_k_m` | 9B | Q4_K_M | 5.2 GiB | apache-2.0 | 10.7 GiB RAM |
| IBM Granite 4.2 8B | `granite-4.2-8b-q4_k_m` | 8B | Q4_K_M | 4.9 GiB | apache-2.0 | 10.3 GiB RAM |
| Gemma 4 12B (QAT) | `gemma-4-12b-it-qat-q4_0` | 12B | Q4_0 | 6.4 GiB | apache-2.0 | 12.2 GiB RAM |
| Qwen3.8 27B | `qwen3.8-27b-q4_k_m` | 27B | Q4_K_M | 18.0 GiB | apache-2.0 | 30.2 GiB RAM |
| Gemma 4 26B A4B (QAT) | `gemma-4-26b-a4b-it-qat-q4_0` | 26B (4B active) | Q4_0 | 13.4 GiB | apache-2.0 | 22.5 GiB RAM |

The table is in the catalog's order, which is the order `parsek-cli models` prints: three memory tiers, for machines with about 8, 16 and 32 GB. Sizes are written as the app and the command-line tool write them: binary units, one decimal below 100 of a unit, cut off rather than rounded (a file of 2.09 GiB is "2.0 GiB"). The licence column is what the host reported; read the model's own page (linked from the models dialog) before relying on it.

**The memory-fit rule.** A model needs its file size plus a cache estimate of 25 % of that size (at the 8192-token window the fit is judged for); it fits **comfortably** if that is at most your installed RAM minus the larger of 4 GiB and a quarter of the RAM, **tight** if at most RAM minus 2 GiB, and **too large** otherwise. The "Comfortable from" column applies this rule to each entry. The app **recommends** the comfortable catalog model with the largest file among those of at most 8 GiB: invoice extraction does not need the biggest model that fits, and an 18 GiB download with slow generation makes a poor first run, even on a large machine. By the formula above that means Qwen3.5 4B on an 8 GiB machine (IBM Granite 4.2 3B between about 6.7 and 7.6 GiB, Qwen3.5 2B between about 5.5 and 6.7 GiB, Qwen3.5 0.8B between about 4.7 and 5.5 GiB) and Gemma 4 12B (QAT) on a machine with 16 GiB or more; larger machines are never recommended more than that, and the larger models stay listed and selectable. If the machine's memory cannot be read, the fit is shown as unknown and nothing is recommended.

Parsek runs models with an 8192-token context window, or 16,384 tokens on machines with at least 16 GiB of RAM when the model still fits comfortably at that size; the model's own trained window is the upper limit.

### Downloading a model

The app downloads on its own only the **selected** model, and only when it is not installed, not already downloading and not being removed:

- **Choosing a model** that is not installed starts its download, also when you choose it again. In the models dialog such a model offers one action, **Download and use**; an installed model offers **Use**.
- **Documents that wait for the selected model** start its download too. However many documents wait, there is one download and one notice ("Downloading <name> (<size>) so the documents can be processed."). When the file is verified, the waiting documents start.
- **Cancelling a download, or a failed download, is respected.** The app does not start that download again by itself, so there is no retry loop and a cancel is not overridden. Automatic starts resume after an explicit **Download**, **Resume** or **Retry download**, after choosing the model again, or after retrying a failed document. A cancelled download keeps its partial file.
- **With no model selected, nothing is downloaded.** One notice per batch of added documents asks you to choose a model ("Choose a model to process the documents.").

Each waiting document row says why it waits. The first row waiting for the model shows the download progress (percentage, transfer rate and time left), or the problem; the other rows carry a short line ("Waiting for the model download", "Waiting for the model to load", "Waiting for the model"). Only the first row has a button, and only when the app will not move on by itself: **Choose a model** (no model is selected, or the installed model could not be loaded), **Download** (the model is not on disk and no download is running), **Resume** (a partial file is on disk) or **Retry download** (the last download failed). The command-line tool never downloads on its own: `extract` with a model that is not installed stops with an error that names `parsek-cli models download <id>`.

### Model guidance from a small synthetic evaluation

This is a small synthetic evaluation, not a benchmark. It used nine synthetic cases: Turkish, German and English ledger headers against invoices in another language, the ledger owner as the recipient, as the issuer and not in the document, an invoice with a zero VAT amount, and same-language baselines. Each model was graded on 137 fields, in one-row-per-document mode. The table counts the fields that were right before and after the latest round of changes (the owner decided in code, the ledger language named in the prompt, a printed zero treated as a value, length limits on summary columns; see [Preparing a workbook](#preparing-a-workbook)); the last column is the time per document that was observed on an Apple M3 Max with Metal, in a debug build of the command-line tool with optimised llama.cpp. This evaluation supersedes an earlier round on 88 fields, whose figures are no longer given.

| Model | Fields right before | Fields right after | Time per document |
| --- | --- | --- | --- |
| IBM Granite 4.2 3B | 97 of 137 | 113 of 137 | about 2.6 s |
| Qwen3.5 4B | 131 of 137 | 137 of 137 | about 3.8 s |
| Gemma 4 12B (QAT) | 134 of 137 | 137 of 137 | about 9.3 s |

The counterparty and direction columns were right for all three models in every owner case, because code decides them from the two party names the model reads (see **Your company** under [Preparing a workbook](#preparing-a-workbook)). IBM Granite 4.2 3B still left category and reference columns empty and misread an amount on the freight invoice; the misread was flagged by a warning each time. The catalog describes it accordingly: the lightest and fastest option, best with simple invoices and English column headers. Nine cases and three models say little about real invoices, and the evaluation's documents and scripts are not part of the repository; the figures come from the maintainers' evaluation notes and cannot be reproduced from this repository. An earlier, separate check, with a different set of documents and the ten default-template fields, is described in the status box at the top.

A separate, smaller check looked only at the language of written values (see **Language of written values** under [Preparing a workbook](#preparing-a-workbook)). With the ledger language named in the prompt, on a Turkish-header ledger, Qwen3.5 4B wrote category and description in Turkish; Gemma 4 12B (QAT) wrote Turkish categories, but its descriptions stayed partly English; IBM Granite 4.2 3B was not affected by it. That is a small synthetic check, not a measurement.

### Small models

Qwen3.5 2B and 0.8B are for machines short of memory or time. This second evaluation can be run again (see [`crates/parsek-extract/eval/`](crates/parsek-extract/eval/)): 27 made-up documents in three sets, on an Apple M3 Max with Metal and a release build of the command-line tool. The `first` set has 14 documents and 132 graded fields, the `new` set 7 documents and 60 fields, and the `hard` set 6 documents and 52 fields; the `hard` set breaks one of the bookkeeping rules on purpose. The `first` set is in English, German, French and Turkish; the other two add Spanish, Italian, Dutch and Portuguese. All documents have clean text layers. The sets are small, synthetic and not a benchmark. The first table compares five catalog models with stepwise answers off (before, `--classic`) and on (after). Median times are for the `first` set.

| Model | Download | first (132) before → after | new (60) before → after | hard (52) before → after | Median time before → after |
| --- | --- | --- | --- | --- | --- |
| Gemma 4 12B (QAT) | 6.4 GiB | 132 → 132 | 60 → 60 | 46 → 46 | 4.0 s → 1.6 s |
| Qwen3.5 4B | 2.8 GiB | 129 → 130 | 57 → 60 | 45 → 45 | 2.2 s → 1.1 s |
| IBM Granite 4.2 3B | 2.0 GiB | 119 → 126 | 45 → 58 | 42 → 44 | 1.3 s → 0.5 s |
| Qwen3.5 2B | 1.1 GiB | 125 → 132 | 59 → 60 | 44 → 47 | 1.1 s → 0.5 s |
| Qwen3.5 0.8B | 507 MiB | 114 → 129 | 53 → 60 | 40 → 46 | 0.7 s → 0.3 s |

Documents with a mistake and no warning, before → after (of 14, 7 and 6 documents):

| Model | first | new | hard |
| --- | --- | --- | --- |
| Gemma 4 12B (QAT) | 0 → 0 | 0 → 0 | 1 → 1 |
| Qwen3.5 4B | 1 → 1 | 1 → 0 | 1 → 1 |
| IBM Granite 4.2 3B | 5 → 4 | 3 → 1 | 1 → 2 |
| Qwen3.5 2B | 2 → 0 | 0 → 0 | 1 → 1 |
| Qwen3.5 0.8B | 3 → 3 | 1 → 0 | 1 → 2 |

The mistakes that remain are the wrong company taken as the vendor (the recipient instead of the issuer), the number of the invoice a credit note refers to taken as the credit note's own number, and, in the `hard` set, a credit note printed without minus signs whose amounts stayed positive. None of these is flagged by a warning. Documents with no mistake at all after stepwise answers (first / new / hard): Gemma 4 12B 14 of 14, 7 of 7 and 3 of 6; Qwen3.5 4B 13, 7 and 4; IBM Granite 4.2 3B 9, 5 and 2; Qwen3.5 2B 14, 7 and 3; Qwen3.5 0.8B 11, 7 and 2.

With Qwen3.5 0.8B, review every row and leave **Append automatically** off. It now gets 129 of 132 fields right in the `first` set, up from 114, but about one document in five in that set still has a mistake, and none of those is flagged. The nine-case figures above were taken before dates were shown to the model as `YYYY-MM-DD` (see [Dates in the document](#dates-in-the-document)).

Not measured: real invoices; CPU-only machines; Windows and Linux; Qwen3.5 9B, IBM Granite 4.2 8B, Qwen3.8 27B and Gemma 4 26B with stepwise answers (only the five models above were run). The documents are made up by the maintainers, and the bookkeeping rules were written against the `first` set; the `new` and `hard` sets were written afterwards.

### Custom models

In the models dialog, **Add a model by URL** (or `parsek-cli models add <url>`) registers any model that is a direct `https://` link to **one** `.gguf` file. Hugging Face file-page addresses (`…/blob/<revision>/<file>.gguf`) are rewritten to the raw-file form, and a floating revision such as `main` is pinned to the commit the server reports. Parsek asks the server for the file's size (and, on Hugging Face, its SHA-256) and checks the first four bytes for the GGUF header before storing anything; nothing is downloaded when a model is added (choosing it afterwards starts the download like any other model). Not accepted: `http://` links, links with a user name or password, links to anything but a `.gguf` file, and split models (`…-00001-of-0000N.gguf`). A custom model whose host publishes no digest is verified by size and GGUF header only, and its licence is shown as "unknown". Whether a given model runs depends on the llama.cpp version bundled in the build (`llama-cpp-sys-2` 0.1.161): an architecture it does not know fails to load with an error.

Models are stored in `<data folder>/models` (see [Privacy and security](#privacy-and-security)); `parsek-cli models path` prints the folder.

## Preparing a workbook

Any `.xlsx` workbook can be a target if one sheet has a header row. Nothing needs to be marked up.

- **One header row of text.** The column names sit in a single row above the data. Parsek looks for the header in this order: the header of an **Excel table** on the sheet (the topmost, leftmost one if there are several), then the top row of a sheet-level **auto-filter**, then a heuristic over the first 50 non-empty rows (a row of at least two text cells, mostly distinct, above the first row that holds numbers, dates or other non-text values). Single-cell title rows above the header are skipped.
- **Existing rows are optional.** A header-only sheet works; so does a sheet with thousands of records. The next row is written below the last record.
- **Column kinds are inferred** from the existing cells and their number formats: text, number, date, yes/no, any value (nothing to infer, or a time-of-day or duration format), or computed (a formula). Where the sheet gives no evidence (a header-only sheet, an empty column), the kind comes from the header: Parsek recognises common invoice columns by name in English, German, French, Spanish, Italian, Dutch, Portuguese and Turkish (`Due Date`, `Fälligkeitsdatum` and `Vade Tarihi` are dates; `Net`, `VAT`, `Total`, `Nettobetrag`, `Toplam` are numbers; `Invoice No` and `Vendor` are text, so invoice numbers keep their separators and leading zeros). Unrecognised headers stay "any value" and the model decides per value. Recognised columns also get a short description in the prompt (for example that `Net` is the document subtotal before tax, not a line amount). Up to three recent values per text, number or any-value column are shown to the model as formatting examples, so a sheet that writes `1.234,50` or `31.01.2026` in a particular style tends to get values in that style. Time-of-day and duration columns are treated as "any value" and filled with whatever was extracted, as given, with the column's format kept; they are not converted to Excel time values.
- **A header is understood as a whole.** Parsek recognises a column only when every word of its header is accounted for: `Invoice direction` is not the invoice number, and `Phone no` is not recognised as a number at all. A header that lists alternatives is split at `/` (not between two single letters, as in `B/L`), at `|` and at the words `or`, `oder`, `ou`, `oppure` and `veya`, and the parts are combined. The same concept in every part gives that concept. Vendor, customer and company parts together (`Partner / Vendor / Client`) mean the counterparty. An order or contract number next to another identifier means a reference. One recognised part among free wording (`Description / Internal remark`) gives the recognised concept, and the prompt names the other parts. Unrelated concepts together give no concept. Column names may be in any language, also another than the document's: the model is told to translate them.
- **Columns that classify.** Besides the amounts, dates and identifiers above, Parsek recognises these columns by name: counterparty (the other party of the document), category (a short classification of what was billed), direction (incoming or outgoing, or the document's type), payment status, reference (an order, contract, booking, position, agreement or bill-of-lading number) and payment method. Description, category, payment status and payment method values may be written by the model rather than copied. For category, payment status and payment method it is told to pick the fitting value among the column's examples when the column has any, and otherwise to write a short word. Counterparty and direction are not written by the model at all (see **Your company** below). The values of all these columns are not checked against the document text (see the grounding check below). Status, method and reference are left empty unless the document states them. The model's own values are limited in length: 120 characters for a description, 40 for a category, payment status or payment method (see [Limitations](#limitations)).
- **Language of written values.** Parsek reads the language of the ledger from its headers. English, German, French, Spanish, Italian, Dutch, Portuguese and Turkish each have a list of characteristic header words (words that several of these languages share, such as `data` or `fatura`, are left out). A language is chosen when at least two of the sheet's header words are on its list and strictly more than on any other language's list; otherwise no language is chosen and nothing about language is said. When a language is chosen and the sheet has a description, category, payment status or payment method column, the prompt asks for summaries and classifications in that language, whatever the language of the document. A classification column with examples is still asked to pick among them, so its wording follows the examples. The same language decides the standard word for the direction column. In a small synthetic check, labelled as such under [Model guidance from a small synthetic evaluation](#model-guidance-from-a-small-synthetic-evaluation), naming the language made Qwen3.5 4B write category and description in Turkish for a Turkish-header ledger; Gemma 4 12B (QAT) wrote Turkish categories but descriptions that stayed partly English, and IBM Granite 4.2 3B was not affected.
- **Documents in several currencies.** When a document converts between currencies, the amounts and the currency column refer to the currency of the amount due. If the document labels its amount due (or, failing that, a total) with exactly one currency and the currency column holds a different ISO code, review shows a warning.
- **Your company (optional).** Two kinds of text column depend on whose ledger the workbook is: the counterparty (headers such as `Counterparty`, `Partner` or `Company`) and the direction (`Direction`, `Document type`). The model is not asked for either. For a sheet with such a column it reads only the issuer's name and the recipient's (bill-to) name from each document, and Parsek computes the two columns from them in code, because asking a small model to apply "the party that is not my company" is not reliable. **The name of your company is never given to the model.** The rules:
  - **No name:** the counterparty is the issuer and the direction stays empty (documents are assumed to be received, and a guess is worse than nothing).
  - **The name matches the recipient only:** the document is incoming (a purchase) and the counterparty is the issuer.
  - **The name matches the issuer only:** the document is outgoing (a sale) and the counterparty is the recipient.
  - **The name matches neither party, or both:** the counterparty is the issuer, the direction stays empty, and a warning names the two parties as the model read them and asks you to check the setting.

  Two names match when, after case, accents and punctuation are ignored and the words of each are split apart, the words of one are all contained in the other and they share at least one distinctive word. Legal-form words (`GmbH`, `Ltd`, `Inc.`, `A.Ş.`, `S.A.`, `B.V.` and similar) and single letters are dropped, and a distinctive word has at least three characters and is not a generic business word such as `trading`, `logistics`, `services`, `holding` or `ticaret`. So `Acme` matches `ACME Trading Ltd.`, while `Nordic Logistics` and `Baltic Logistics` do not match each other. The direction is written with the column's own wording when an existing row has a value that denotes the same direction (recognised by words in the eight covered languages); otherwise with the standard word of the ledger's language (see above), or in English when no language was chosen:

  | Language | Incoming | Outgoing |
  | --- | --- | --- |
  | English | `Incoming` | `Outgoing` |
  | German | `Eingang` | `Ausgang` |
  | French | `Achat` | `Vente` |
  | Spanish | `Recibida` | `Emitida` |
  | Italian | `Passiva` | `Attiva` |
  | Dutch | `Inkoop` | `Verkoop` |
  | Portuguese | `Entrada` | `Saída` |
  | Turkish | `Gelen` | `Giden` |

  Set the name in Settings (**Your company**, at most 200 characters; it is stored when you press Enter or leave the field) or per run with `--owner` on the command line. It is optional, is kept in `settings.json` on this computer and is compared with the party names in code; it is not part of the prompt. Columns named `Vendor` or `Customer` are not affected: they are always the issuer and the recipient. Changing the name **recomputes** the counterparty and direction cells of documents in review without running the model again: a cell whose computed value changes is overwritten (a note says that the columns were updated), and every other cell, including your edits, is kept. A document that is being read or extracted takes the new name when it finishes, queued documents start with it, and rows that were already appended are never changed.
- **Computed columns are replicated.** A column that holds formulas is not extracted. Its formula is filled down into each new row with relative references shifted, as Excel would. Rows that already hold only formulas (a pre-filled template) are filled in place. Parsek stores no cached result for the new formulas and asks the spreadsheet application to recalculate when the file is opened.
- **Formatting is inherited.** New cells take the formatting of the last data row. A date is stored as a date serial number with a date format; a plain number is never shown as a date.
- **Excel tables are supported.** The table's range grows to include the new rows. If the table shows a totals row, that row is moved down below the new rows, but only when no formula, defined name, chart, conditional format or similar anywhere in the workbook refers to it; otherwise the append is refused with a message that says what refers to it.
- **Which sheet.** The first visible sheet that has a usable table, unless you choose another one in the workbook card.
- **Rows per document.** By default (Settings: **Rows per document**, "Automatic") a sheet whose headers include a quantity column and a unit-price or item/description column gets **one row per line item**, with document-level values repeated on each row; every other sheet gets one row per document. The header keywords cover English, German, French, Spanish, Italian, Dutch, Portuguese and Turkish. You can force either mode in Settings, or per run with `--granularity` on the command line.

**What blocks appending.** Parsek refuses, with a message and without touching the file, when:

- content sits **below the data** and is not an Excel table: a totals or footer row (recognised by a totals label in several languages, or by a formula that aggregates the rows above), notes after a blank row, merged cells below the data, or more data after a gap of more than two blank rows. Parsek cannot insert rows above existing content without rewriting references. Move the content elsewhere, or turn the range into an Excel table with a totals row.
- the workbook is **open in Excel or LibreOffice** (detected through their lock files next to the workbook), or the file or its folder is read-only;
- the file is password-protected, is a legacy format (`.xls`, `.xlsb`, `.ods`, Numbers, CSV), or is a "strict" Open XML workbook, which Parsek reads but does not write. Save such files as a regular Excel Workbook (`.xlsx`) first. Macro-enabled workbooks (`.xlsm`) are accepted as targets; no test in the repository covers them.

**What is deliberately left alone.** Conditional formatting, data validation, merged cells, hyperlinks, defined names (print areas, named ranges), sheet protection, drawings, comments, pivot caches and charts keep their ranges, byte for byte. A conditional format over `C2:C100` covers the new rows only if it was already large enough, exactly as if you had typed the rows yourself. New text is stored as inline strings rather than shared strings, which every mainstream reader accepts; Excel converts them the next time it saves the file. Text that begins with `=` is stored as text, never as a formula.

### Creating a workbook

`parsek-cli init invoices.xlsx` and **Create new…** in the app write a workbook with one sheet, `Invoices`, whose bold, frozen header row holds the default columns, each pre-formatted for its kind (short dates, `#,##0.00` amounts, text):

`Date`, `Invoice No`, `Vendor`, `Description`, `Net`, `VAT`, `Total`, `Currency`, `Due Date`, `Source File`

Rename, remove or add columns freely; the headers are what the model extracts. The prompt tells the model to put the document's file name into a file-name column such as `Source File`. If you choose a workbook whose sheet is completely empty, the app offers **Write default headers**.

## Reviewing extractions

When a document has been read, its job shows **Needs review**; **Review** opens a grid with one row per extracted record and one editable cell per column (a document that produced a single row is shown as a form with one field per column instead). The summary line says where the rows will land ("2 rows will be appended at row 350"). **Append** writes them, **Re-extract** runs the document again, **Discard** removes the job.

**Warnings** appear in a "Please check" banner above the grid. They report that:

- part of the document was left out because it did not fit the model's context window (middle pages go first, then middle lines; the beginning of the first page and the end of the last page are kept);
- the model's answer was cut off by the output limit, so trailing rows may be missing;
- a value had the wrong form for its column and the cell was left empty;
- a text value was longer than its limit and was shortened (2000 characters; 120 for a description and 40 for a category, payment status or payment method written by the model);
- a date lies before 1990 or more than two years after the latest year printed in the document;
- a value **could not be found in the document text**;
- related values **contradict each other**: net plus tax does not equal the total, quantity times unit price does not equal the line amount, or the due date is before the document date (amounts are compared with a tolerance of 0.05 or 0.01 %, whichever is greater), or the tax amount is 0 while the tax rate column is empty ("VAT is 0 but the rate is empty; if the document prints a 0 % rate, enter 0.");
- a tax rate is outside 0 to 50 % ("a tax rate of 352.5 % is unlikely (an amount in the rate column?); please check it."), which is typically an amount written into the rate column;
- your company name (see **Your company** above) matches neither or both of the document's parties, so the counterparty was set to the issuer and the direction left empty ("The owner “…” matches neither of this document's parties (issuer “…”, recipient “…”), so the counterparty was set to the issuer and the direction left empty. Check the owner setting.");
- a currency column holds something that is not an ISO 4217 code (a `TL` or `€` that the model copied is converted to `TRY` or `EUR` automatically when it denotes exactly one currency), or holds a code that differs from the one currency in which the document labels its amount due or total ("the amount due is printed in EUR, but this column says USD");
- a record without any value was dropped, or more records than allowed were returned (at most 200 per document).

**The grounding check** is the source of the "could not be found" warning. After extraction, each value is looked up in the document text. Numbers match under any common formatting (`1234.5` matches `1.234,50`, `1,234.50`, `1 234,50`, `1'234.50`), ignoring sign. Dates match when day, month (number or month name in the covered languages) and year appear close together. Text is checked only when it looks like an identifier (at most 64 characters, containing a digit or a single word); a currency code is supported by its symbol. The check is evidence of presence, not of correct assignment: a total that equals a VAT amount, or a date whose day and month were swapped while both are 12 or less, will pass. Free text such as names is not checked, and neither are columns recognised as a description, category, payment status or payment method (the model is asked to summarise or classify those) or as a counterparty or direction (computed in code from the party names). The model is also told never to calculate: a value that is not printed in the document should be empty.

**Editing cells.** Cells accept the canonical form and, where unambiguous, human formats; an invalid cell is outlined and nothing is appended until it is fixed.

- Numbers: a currency symbol, an ISO 4217 code or a conventional local abbreviation (`TL`, `kr`, `Fr.`, `zł`, `euro`, …) before or after the number (any other word, such as `1.5k` or `12 Mio`, makes the input invalid, so amounts are never silently scaled); a leading `+`, `-` or `−`, a trailing `-`, or parentheses for negatives; grouping with spaces or apostrophes; `.` and `,` as decimal or grouping separator (`1.234,50` and `1,234.50` both mean 1234.5; a lone `1,234` is rejected as ambiguous). At most 13 integer digits, 6 fraction digits and 15 significant digits in total; exponents are rejected.
- Dates: `2026-01-31`, `31.01.2026` (dots are always day first), `31/01/2026`, `01/31/2026`, and month names such as `31 January 2026`, `Jan 31, 2026`, `31. Januar 2026`, `31 de enero de 2026`, `31 Ocak 2026`. `01/02/2026` is rejected as ambiguous; two-digit years are rejected.
- Yes/no: `true`/`false`, `yes`/`no`, `1`/`0`, `x`, and the equivalents in the covered languages.
- An empty cell is an empty cell. Placeholders such as `null`, `N/A` or `-` coming from the model are treated as empty.

**Duplicates.** A document whose bytes were appended to this workbook before is marked "Duplicate", and review shows "This document was already appended on row N. Append it again?". The history (`ledger.json`) keeps the last append per document and workbook, at most 10,000 entries.

**When the workbook changes underneath.** If the workbook is open in Excel when you press **Append**, the job returns to review with the extraction intact and a notice asks you to close it and approve again. If you switched workbook or sheet after extraction, or the sheet's columns changed, the document is extracted again for the new columns.

## Command line

`parsek-cli` runs the same pipeline without a window, one document after another, for scripts and servers. Results go to standard output, progress and diagnostics to standard error. It does not read the app's settings and has no review step: `extract` appends right away (use `--dry-run` to look first). Warnings are printed but do not prevent appending.

```text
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
```

`PARSEK_STEPWISE=0` turns stepwise answers off, so the model writes every answer in full, as before.

A typical session:

```sh
# 1. A workbook with the default columns (an existing file is never overwritten).
parsek-cli init invoices.xlsx

# 2. See which models fit this machine (* marks the recommended one), then fetch one.
parsek-cli models
parsek-cli models download qwen3.5-4b-q4_k_m        # resumable; Ctrl-C keeps the partial file

# 3. Check what the model will see, and what Parsek understood of the workbook.
parsek-cli text invoice.pdf
parsek-cli inspect invoices.xlsx

# 4. Extract without writing, then for real.
parsek-cli extract invoice.pdf --workbook invoices.xlsx --model qwen3.5-4b-q4_k_m --dry-run
parsek-cli extract invoice.pdf --workbook invoices.xlsx --model qwen3.5-4b-q4_k_m

# 5. A whole folder, one JSON object per document (JSON Lines) for a script.
parsek-cli extract march/*.pdf --workbook invoices.xlsx --model qwen3.5-4b-q4_k_m --json

# 6. A ledger with counterparty and direction columns: say whose ledger it is.
parsek-cli extract march/*.pdf --workbook invoices.xlsx --model qwen3.5-4b-q4_k_m --owner "Acme GmbH"
```

`extract` in full:

```text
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
```

A document already appended to this workbook (same content, any file name) is skipped unless `--force` is given. `--owner NAME` is the command-line counterpart of the app's **Your company** setting (the command-line tool does not read the app's settings; see [Preparing a workbook](#preparing-a-workbook)): the name is trimmed, a blank name means none, and it is compared with the party names in code for that run; it is not given to the model. A summary line is printed at the end (on standard error with `--json`). `models list` and `inspect` also accept `--json`. `parsek-cli models add <url>` takes a direct link to a `.gguf` file, for example `https://huggingface.co/<owner>/<repo>/resolve/main/<file>.gguf`, and prints the new model's id. Run `parsek-cli help <command>` for the other commands' options. The command line shares the model folder and the append history with the app.

## Privacy and security

**What touches the network.** Only `parsek-models`, the model store, makes network connections:

- downloading the model you chose, from the address in the catalog (Hugging Face, pinned to a commit). Choosing a model that is not installed starts its download, and so do documents that wait for it; while no model is selected, nothing is downloaded;
- adding a custom model, which sends a `HEAD` request and a four-byte ranged `GET` to the address you gave.

Connections are HTTPS only, certificates are checked against the operating system's trust store (so a company proxy whose certificate IT installed works), and proxy settings come from the `ALL_PROXY`, `HTTPS_PROXY`, `HTTP_PROXY` and `NO_PROXY` environment variables. The only identifying header is `User-Agent: parsek/<version>`. Nothing about your documents, workbook or machine is sent; there is no telemetry and no update check in Parsek's own code. The UI toolkit (GPUI) is a third-party dependency whose dependency tree contains an HTTP client abstraction (`gpui-pre-http-client`); Parsek does not call it, but the network behaviour of third-party UI code was not audited for this document.

**Where files live.**

| | Data (models, `ledger.json`) | Settings (`settings.json`) | Logs (`parsek.log`) |
| --- | --- | --- | --- |
| macOS | `~/Library/Application Support/Parsek` | the same folder | `~/Library/Logs/Parsek` |
| Linux | `$XDG_DATA_HOME/parsek` (default `~/.local/share/parsek`) | `$XDG_CONFIG_HOME/parsek` (`~/.config/parsek`) | `$XDG_STATE_HOME/parsek` (`~/.local/state/parsek`) |
| Windows | `%LOCALAPPDATA%\Parsek` | `%APPDATA%\Parsek` | `%LOCALAPPDATA%\Parsek\logs` |

Models are in the `models` folder inside the data folder. `settings.json` holds your choices (selected model, workbook and sheet, automatic appending, rows per document, appearance) and, if you entered one, the name of your company. That name is compared with the party names in code, is never given to the model and is not sent anywhere; no log line carries it. `PARSEK_DATA_DIR`, `PARSEK_CONFIG_DIR` and `PARSEK_LOG_DIR` override the three locations (portable installs, tests); an empty or relative value is ignored. While Parsek writes to a workbook it briefly creates `.<workbook name>.parsek-lock` and a temporary file next to it; both are removed afterwards. Removing Parsek completely means deleting the application and these three folders.

**Logs.** `parsek.log` is rotated at 2 MiB to a single `parsek.log.old`. Logs record metadata such as file names, counts, sizes and timings, plus error messages. By policy, document text, extracted values and cell contents are not logged, so a log file can be attached to a bug report; read it first if your file names are sensitive. `PARSEK_LOG` (`error`, `warn`, `info`, `debug`, `trace`; default `info`) sets the level.

**Hostile input.** PDFs, workbooks, model files, model output and network data are all treated as untrusted. The crates that read untrusted data bound sizes, counts, recursion depth and decompressed sizes and are written not to panic on bad input; panics from third-party parsers are contained, so one bad file fails one job, not the application. Text from a PDF is shown to the model as delimited data it is told not to obey, text that imitates a prompt marker is defused, document text can never produce a control or other added token of the model's vocabulary (`<|im_end|>`, `<think>`), and the grammar (or, in a stepwise answer, Parsek's own code) fixes the shape of the answer, so an injected instruction cannot add columns or change the format. It can still influence values within that shape, which is why review, the grounding check and the consistency checks exist. One documented residual exposure: for a crafted password-protected PDF the raw-file check cannot measure the compressed streams and bounds them only by their worst-case expansion, so the PDF parser may allocate up to about 512 MiB before such a file is rejected. The per-crate details are in [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md#trust-model). Report vulnerabilities privately as described in [`SECURITY.md`](SECURITY.md).

## Limitations

- **No OCR.** A PDF that is only images (a scan) fails with a message saying so. Scans that went through OCR software and carry an invisible text layer work.
- **Password-protected PDFs are not supported.** There is no password prompt: the app asks you to save a copy without the password. Documents with an empty user password (common for bank and utility bills) open normally. Password-protected workbooks are not supported either.
- **Text layout.** Vertical writing is laid out as horizontal text; lines are always assembled left to right, with no special handling of right-to-left scripts; composite fonts without a Unicode mapping lose those glyphs. Rotated sidebars and watermarks are appended after the main text.
- **Languages.** The header heuristics, number and date parsers, month names, the grounding check, the detection of the ledger's language and the direction words cover English, German, French, Spanish, Italian, Dutch, Portuguese and Turkish. Other languages depend on the model alone and the parsers may flag or reject their formats. If the ledger's language cannot be read from the headers (fewer than two matching words, or a tie), nothing is said about the language of written values.
- **Quotation marks and backslashes in text.** Neither the output grammar nor a stepwise answer allows `"` or `\` inside text values (allowing an escaped quote let small models run on into the next field), so a straight double quote in a name or description cannot be extracted; it is dropped. Add it in review if you need it.
- **Limits per document.** At most 256 MiB and 200 pages per PDF; at most 200 records per document; text values up to 2000 characters (and, for values the model writes, 120 characters in a description column and 40 in a category, payment status or payment method column); numbers up to 13 integer and 6 fraction digits (15 significant digits in total). Documents too long for the model's context window are shortened with a warning, and may fail if not even the shortest usable excerpt fits. PDFs that would need more processing than is safe (per page and per document budgets for operators, glyphs, decoded bytes and forms) are rejected with a message rather than silently truncated.
- **One currency per document.** For a document in several currencies, the amounts and the currency column refer to the currency of the amount due. The warning for a contradicting currency appears only when the document labels its amount due or a total with exactly one currency.
- **Long summaries are cut at their limit.** The grammar and the validation limit a description written by the model to 120 characters and a category, payment status or payment method to 40, so a long summary can end at the limit instead of at the end of the sentence. The limits apply to the model's output only; a value you type in review is limited only by Excel's cell limit of 32,767 characters.
- **No calculation.** The model is told not to derive values. A "Total" that the document does not print stays empty; use a computed column for derived values.
- **One document at a time.** There is a single inference worker; documents are queued, not processed in parallel.
- **Small models make mistakes.** Misread amounts, swapped dates and wrongly split line items happen. Review exists for that. There is no benchmark; the only figures are the small synthetic checks described in the status box, under [Small models](#small-models) and under [Models](#model-guidance-from-a-small-synthetic-evaluation). In the second, the smallest catalog model (IBM Granite 4.2 3B) still left category and reference columns empty and misread an amount on one invoice, flagged by a warning.
- **Bookkeeping rules.** The three rules behind stepwise answers were written against a set of made-up documents, so an unusual document can break one of them. A rule that does not apply narrows nothing. When a total is followed by a withholding or a deposit, the model chooses among all the amounts printed. When item lines do not multiply out (a discount column, a delivery line without a quantity), or it is not clear which column of the sheet takes the line amount, the model writes the whole answer, as before. One case is known to go wrong silently: a credit note printed without minus signs. If the document calls itself a credit note in one of the covered languages, the negative amounts are offered, but a small model may still pick the positive ones, and no warning is raised.
- **Time-of-day columns** are filled with the extracted value as given and are not converted to Excel time values.
- **Workbook formats.** Only `.xlsx` (and, untested, `.xlsm`). Rows are appended only below the data, never inserted above content such as free-form footers.
- **Platforms.** Only macOS on Apple silicon has been built and run. The Windows, Linux and Intel macOS builds and the CI and release workflows have never run. Workbooks have not been opened in Excel, Numbers or LibreOffice. Drag-and-drop from the file manager and native file dialogs were not exercised by automation. Linux and Windows release builds run the model on the CPU. Windows on ARM is not built.
- **Speed is not characterised.** It depends on the model, the document length and the hardware; there are no benchmarks, only the per-document times observed in the synthetic evaluations (about 0.3 to 9.3 seconds on one Apple M3 Max).

## Building from source

You need the Rust toolchain pinned in [`rust-toolchain.toml`](rust-toolchain.toml) (currently 1.98.1; [rustup](https://rustup.rs) installs it, with `rustfmt` and `clippy`, on first use) and a native toolchain, because llama.cpp is compiled from source by `llama-cpp-sys-2` and GPUI has its own system requirements. The first build takes several minutes; later builds reuse the work.

| OS | Prerequisites |
| --- | --- |
| macOS 15 or later | `xcode-select --install`; `brew install cmake` (CMake 3.14 or newer) |
| Linux | Ubuntu 24.04 is verified: `scripts/install-linux-deps.sh` installs the compiler, CMake, libclang and the GPUI libraries. Other distributions need the equivalent packages. Running the GUI needs a Wayland or X11 session with a Vulkan driver. |
| Windows | Visual Studio 2022 Build Tools with the C++ workload (MSVC toolchain, not GNU), CMake, and LLVM for `libclang.dll` (set `LIBCLANG_PATH` if it is not found) |

```sh
cargo build                          # everything
cargo run -p parsek                  # the desktop app
cargo run -p parsek-cli -- --help    # the command-line tool
scripts/check.sh                     # what CI runs: fmt, clippy, tests, rustdoc, cargo-deny, packaging checks
```

On Windows hosts the application's build script embeds the icon and version information in `parsek.exe` (`winresource`, a build-dependency that only Windows hosts compile). Third-party crates are compiled with optimisation even in the dev profile, because an unoptimised llama.cpp is unusable for real testing. Release binaries come from `cargo build --release --locked -p parsek -p parsek-cli`.

**Where build flags live.** Anything that decides which CPUs a binary runs on and how the C runtime is linked is set in one place, [`packaging/build-env.sh`](packaging/build-env.sh) (x86-64 builds target the x86-64-v3 level with AVX-512 off; Windows links the C runtime statically; OpenMP is not used anywhere). It prints `KEY=VALUE` lines to export before the release build: `set -a; eval "$(packaging/build-env.sh <target-triple>)"; set +a`. A plain `cargo build --release` on an x86-64 machine already produces a binary that requires AVX2-class CPUs; never use `-C target-cpu=native` for binaries you distribute. The analysis behind these choices is in [`crates/parsek-llm/BUILD.md`](crates/parsek-llm/BUILD.md), and packaging and signing are in [`packaging/README.md`](packaging/README.md).

**GPU back ends.** They are opt-in cargo features of the `parsek-llm` crate, forwarded to llama.cpp: `vulkan` (needs the Vulkan SDK and `glslc`; `VULKAN_SDK` is mandatory on Windows), `cuda` (CUDA toolkit and `nvcc`), `rocm` (ROCm), and `static-stdcxx` (link `libstdc++` statically on Linux). Metal is always on for Apple silicon. No other crate re-exports these features and the release workflow does not enable them; building with one is not covered by CI and was not exercised for this document. See `BUILD.md` for the requirements.

## Project layout

Rust workspace, edition 2024, licence `MIT OR Apache-2.0`.

| Path | Role |
| --- | --- |
| [`crates/parsek`](crates/parsek) | The desktop application (GPUI Kit): a thin view over `parsek-core`'s `Service`. |
| [`crates/parsek-cli`](crates/parsek-cli) | The headless command-line front end. |
| [`crates/parsek-core`](crates/parsek-core) | Integration: the `Command`/`Event` contract, the service (threads, job queue), the per-document pipeline, settings, ledger, logging. |
| [`crates/parsek-pdf`](crates/parsek-pdf) | Layout-preserving text extraction from PDFs. |
| [`crates/parsek-xlsx`](crates/parsek-xlsx) | Lossless inspection of, and row appends to, XLSX workbooks. |
| [`crates/parsek-models`](crates/parsek-models) | Model catalog, on-disk store, memory-fit judgement, resumable verified downloads. |
| [`crates/parsek-llm`](crates/parsek-llm) | Local inference on llama.cpp: model loading, chat templates, grammar-constrained generation. |
| [`crates/parsek-extract`](crates/parsek-extract) | Schema-guided extraction: prompt, grammar, budgeting, validation, grounding check. |
| [`packaging/`](packaging) | Packaging scripts, icon, per-OS files; see [`packaging/README.md`](packaging/README.md). |
| [`scripts/`](scripts) | `check.sh` and the release and CI helper scripts. |
| [`.github/workflows/`](.github/workflows) | `ci.yml`, `build.yml`, `nightly.yml`, `release.yml`. |
| [`deny.toml`](deny.toml) | The dependency audit policy. |

## Documentation, contributing, security, licence

- [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md): goals, crate graph, data flow, threads, per-crate design, trust model, testing.
- [`docs/DEPENDENCIES.md`](docs/DEPENDENCIES.md): the dependency policy and the rationale for every direct third-party dependency.
- [`docs/TROUBLESHOOTING.md`](docs/TROUBLESHOOTING.md): error messages, their causes and fixes.
- [`CONTRIBUTING.md`](CONTRIBUTING.md), [`CODE_OF_CONDUCT.md`](CODE_OF_CONDUCT.md), [`SECURITY.md`](SECURITY.md), [`CHANGELOG.md`](CHANGELOG.md).

Parsek is dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option. Release archives include the notices of the third-party code they contain (`THIRD-PARTY-LICENSES`). The models you download have their own licences.

## Acknowledgements

- [GPUI Kit](https://gpui-kit.com) and the GPUI framework beneath it, which provide the interface.
- [llama.cpp](https://github.com/ggml-org/llama.cpp) and the `llama-cpp-2` Rust bindings, which run the models.
- [hayro](https://docs.rs/hayro-syntax) (`hayro-syntax`), the PDF parser this project builds its text extraction on, [`quick-xml`](https://crates.io/crates/quick-xml) and [`zip`](https://crates.io/crates/zip) for workbooks, [`ureq`](https://crates.io/crates/ureq) and rustls for downloads, and [`minijinja`](https://crates.io/crates/minijinja) for chat templates. The full list is in [`docs/DEPENDENCIES.md`](docs/DEPENDENCIES.md).
- The publishers of the catalog models (the Qwen series, IBM Granite and Google Gemma) and the hosts of their GGUF builds (`ggml-org`, `ibm-granite`, `google` and `unsloth` on Hugging Face).
