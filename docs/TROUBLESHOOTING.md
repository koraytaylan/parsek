# Troubleshooting

Symptom, cause, fix. The quoted messages are the ones Parsek shows (copied from the source, where each crate's error type writes complete sentences for the user); text in `<angle brackets>` is filled in at run time. If your problem is not listed, the [log file](#where-is-the-log-file-and-how-do-i-make-it-more-detailed) is the next place to look, and [Reporting a problem](#reporting-a-problem) says what to attach.

## Contents

- [Workbook](#workbook)
- [PDF documents](#pdf-documents)
- [Model download and installation](#model-download-and-installation)
- [Model loading and memory](#model-loading-and-memory)
- [Extraction results](#extraction-results)
- [Speed](#speed)
- [Application start-up, logs and settings](#application-start-up-logs-and-settings)
- [Command line](#command-line)
- [Reporting a problem](#reporting-a-problem)

## Workbook

Parsek checks the workbook when you choose it, again when a document is processed, and again when you append. Whenever an append fails, **the workbook file is unchanged**.

### "The workbook is open in Microsoft Excel. Close it there and try again."

Also: "…open in LibreOffice…" and "…open in another application…".

- **Cause.** Parsek found the lock ("owner") file a spreadsheet application keeps next to an open workbook: `~$<name>` (Excel; Office also writes shortened variants of long names) or `.~lock.<name>#` (LibreOffice). On Windows, a sharing or lock violation is reported the same way, as is waiting more than 15 seconds for another Parsek append to the same file to finish.
- **Fix.** Close the workbook in the other application and press **Append** again. The extraction is kept: the job returns to **Needs review**. If it is not open anywhere (the application crashed), delete the leftover lock file named in the message ("If it is not open anywhere, delete the leftover lock file "~$<name>" next to it.").

### "The workbook cannot be modified: the file or its folder is read-only. Check its permissions or choose a copy in a writable folder."

- **Cause.** The file is marked read-only, or the operating system refused write access to it or to its folder. The folder matters because the new file is written next to the original and then renamed over it.
- **Fix.** Make the file and its folder writable, or copy the workbook to a writable location and choose the copy. Workbooks synced by a cloud client or opened from a read-only share are common cases.

### "No header row was found on the sheet. Put the column names in a single row above the data."

In the app: "No header row was found. The first row of the table must contain the column names."

- **Cause.** No row looks like a header. A header is a row of at least two text cells, mostly distinct, above the first row that holds numbers, dates or other non-text values; an Excel table or a sheet-level auto-filter overrides this guess.
- **Fix.** Put the column names in one row above the data, or turn the range into an Excel table (**Insert > Table**) so that its header is unambiguous. Single-cell title rows above the header are fine.

### "The sheet is empty: it has no column headers yet."

In the app: "This sheet is empty. Parsek can write invoice column headers into it for you."

- **Cause.** The chosen sheet has no content at all.
- **Fix.** Press **Write default headers** to get `Date`, `Invoice No`, `Vendor`, `Description`, `Net`, `VAT`, `Total`, `Currency`, `Due Date`, `Source File`, or type your own headers.

### "Row <n> below the data (for example a totals row or a note) is in the way: rows cannot yet be inserted above existing content. Move that content elsewhere or into an Excel table's totals row, then try again."

- **Cause.** Something that is not part of an Excel table sits below your data: a totals row (recognised by a label such as "Total", "Summe", "Toplam" and similar, or by a formula that aggregates the rows above), a note after a blank row, merged cells, or more data after a gap of more than two blank rows. Parsek only appends below the data and never inserts rows above existing content, because that would require rewriting references.
- **Fix.** Move the content to the side, above the table, or to another sheet. Or convert the data to an Excel table and use the table's totals row, which Parsek moves down for you.

### "<location> refers to the totals row of the table, so rows cannot be inserted above it. Point that reference elsewhere (for example to the table's totals with a structured reference such as Table1[[#Totals],[Amount]]) and try again."

- **Cause.** An Excel table shows a totals row, and something (a formula on another sheet, a defined name, a chart series, a conditional format, a pivot source) points at a cell of that row by an A1 reference such as `Summary!B1`. Appending moves the totals row down, which would silently change what that reference means.
- **Fix.** Change the reference to a structured reference as in the message, or to a range that spans the row instead of ending on it, then append again. A range that merely spans across the totals row is fine.

### "Only <n> more row(s) fit below the table before the content in row <r>. Append fewer rows, or move that content further down."

- **Cause.** Another table or content sits close below the table, and this document has more rows than fit.
- **Fix.** Move the content below further down, or discard line items from the review grid. Content directly below a table leaves no room at all and is reported as "Row <n> below the data…" above.

### "The sheet's layout changed since it was inspected (header row or columns differ). Review the columns and try again."

- **Cause.** Someone (you, in Excel) changed the header row or columns between extraction and append.
- **Fix.** In the app nothing is needed: the document is extracted again for the current columns, with a notice ("The sheet changed; “<file>” is extracted again for its current columns."). The same happens when you switch workbook or sheet while a document waits for review.

### "This is a legacy Excel 97–2003 workbook (.xls)…", "This is an OpenDocument spreadsheet (.ods)…", "This is a plain text or CSV file…", "This is an Apple Numbers document…", and similar

- **Cause.** The file is not an `.xlsx` workbook. The messages say what it looks like: `.xls`, other old Office formats, `.xlsb`, OpenDocument (`.ods`), Numbers, CSV or text, HTML saved with an `.xls` name, Word or PowerPoint files, a ZIP archive, a folder, an empty file, a PDF. When you drop several kinds of files, a notice says: ""<file>" is not an Excel workbook (.xlsx). Open it in your spreadsheet application, save it as an Excel workbook, and choose that file."
- **Fix.** Open the file in a spreadsheet application and save it as an Excel Workbook (`.xlsx`).

### "The workbook is password-protected. Remove the password in your spreadsheet application (or save an unprotected copy) and choose that file."

- **Cause.** The workbook is encrypted (Office stores encrypted workbooks in a container that is not a ZIP package).
- **Fix.** Remove the password, or save an unprotected copy.

### "The workbook cannot be modified safely: strict Open XML workbooks are read-only."

- **Cause.** The file was saved as "Strict Open XML Spreadsheet". Parsek can read it but never writes it.
- **Fix.** In Excel, **Save As** and choose **Excel Workbook (.xlsx)**.

### "The workbook cannot be modified safely: …" (other reasons), "The workbook appears to be damaged: …", "The workbook is too large to process safely: … exceeds …"

- **Cause.** The package uses ZIP encryption, an unsupported compression method, has no style sheet, is corrupt, or exceeds a safety limit (20,000 ZIP entries; decompressed worksheet 512 MiB, shared strings 256 MiB, other parts 64 MiB; and similar bounds). These limits exist because workbooks are treated as untrusted input.
- **Fix.** Open the file in a spreadsheet application and save it again as a regular `.xlsx`. If a legitimate workbook trips a limit, please report it.

### "The workbook has no sheet named "<name>"." / "The workbook has no visible worksheet." / "The workbook "<path>" no longer exists. Choose it again or pick another workbook."

- **Cause.** The sheet was renamed or deleted, all sheets are hidden, or the file was moved or deleted since you chose it.
- **Fix.** Choose the sheet or workbook again. **Reload from disk** in the workbook card re-reads the file.

### "The sheet is full: Excel sheets hold at most 1,048,576 rows."

- **Cause.** The new rows would pass Excel's last row.
- **Fix.** Start a new sheet or workbook.

### A cell in the review grid is outlined, "Correct the highlighted cells, then append again."

- **Cause.** The text in that cell is not a valid value for its column (the tooltip says why and what to write), or a value cannot be stored: more than 32,767 characters of text, a date before 1900-01-01 (1904-01-01 in workbooks that use the 1904 date system), a number that is not finite.
- **Fix.** Edit the cell. Accepted number, date and yes/no formats are listed in the [README](../README.md#reviewing-extractions); ambiguous input such as `01/02/2026` or `1,234` is rejected on purpose, so write an unambiguous form (`2026-02-01`, `1234` or `1.234`).

### Rows were appended but the numbers in a formula column look empty in a viewer

- **Cause.** Parsek writes the formula of a computed column into each new row without a cached result and asks the spreadsheet application to recalculate when it opens the file. A viewer that does not calculate formulas may show nothing.
- **Fix.** Open the workbook in Excel, Numbers or LibreOffice (not verified for Parsek's output; see the README's status box) and save it.

## PDF documents

### "This PDF contains only images (a scan). Text recognition (OCR) is not supported yet."

- **Cause.** The pages carry (almost) no text: fewer than 16 non-whitespace characters in the whole document.
- **Fix.** Run OCR first with another tool and add the OCR'd PDF; text from OCR software (an invisible text layer) is used. Parsek has no OCR of its own.

### "This PDF is protected by a password. Save a copy without the password and add that file instead."

- **Cause.** The PDF needs a password. There is no password prompt. (PDFs encrypted with an empty user password, common for bank and utility bills, open without one.)
- **Fix.** Open it in a PDF viewer with the password and save or print a copy to a new PDF without protection.

### "This file is not a PDF document."

- **Cause.** There is no `%PDF-` header near the start of the file: it is a ZIP or XLSX file, an image, an empty file, or a damaged download.
- **Fix.** Check the file; download it again.

### "This PDF is damaged or uses an unsupported structure (<detail>)."

- **Cause.** Details include "its file structure could not be read", "it uses an unsupported encryption method", "its encryption data is damaged", "no pages were found", "a compressed object stream exceeds the safety limit", "its structure is too convoluted to check safely", "it needs more processing than is safe for one document" and "the PDF parser failed on this file". The "safety" and "convoluted" details come from a check of the raw file that rejects documents whose internal streams would expand beyond fixed limits or that are built to defeat that check, and "needs more processing than is safe" means that a per-page or per-document budget (operators, glyphs, decoded bytes, forms) ran out, which is an error rather than a silent truncation; none of them is a sign of a normal invoice. The last detail means the parser hit a bug on this file; it was contained and only this job failed.
- **Fix.** Re-save the PDF with a PDF viewer (print to PDF), and add the new file. If a valid PDF fails, please report it.

### "This PDF is too large (<n> MiB; the limit is 256.0 MiB)." / "This PDF has <n> pages; at most 200 pages can be read."

- **Cause.** The input limits of the PDF reader.
- **Fix.** Split the document.

### "Could not read “<path>”: <reason>."

- **Cause.** The operating system refused: the file was moved, deleted, is on a disconnected drive, or is not readable by your user.
- **Fix.** Check the path and permissions.

### The values are wrong because the text is garbled, missing or in the wrong order

- **Cause.** Parsek reads the PDF's text layer and reconstructs lines and columns from glyph positions. A font without a Unicode mapping (a composite font with no `ToUnicode` table) loses those glyphs; vertical writing is laid out as horizontal text; right-to-left scripts are not specially handled; rotated sidebars and watermarks are appended after the main text.
- **Fix.** See what was read from the PDF with `parsek-cli text invoice.pdf` (the model gets this text, except that dates may be shown to it as `YYYY-MM-DD`). If the text there is already wrong, the problem is in reading the PDF, not in the model: try printing the PDF to a new PDF from a viewer, which often gives a clean text layer.

## Model download and installation

A download keeps its partial file (`<id>.gguf.part` in the model folder), and **Resume** or running the same command again continues from there. A finished file is renamed into place only after its size, GGUF header and SHA-256 all check out.

The app starts a download on its own in two cases only: you choose a model that is not installed, or documents are waiting for the selected model. It then shows a notice ("Downloading <name> (<size>) so the documents can be processed."). A download you cancelled and a download that failed are never restarted by themselves; the entries below say what restarts them.

### A document says "Waiting for a model" (or "Waiting for the model…")

A queued document waits until a model is ready, and its row says why. The first waiting row carries the details and, when only you can move things on, one button; the other rows show a short line.

| First waiting row says | Meaning | What to do |
| --- | --- | --- |
| "Choose a model to process this document" (button **Choose a model**) | No model is selected. Nothing is downloaded until you choose one; a notice says "Choose a model to process the documents." | Open the models dialog and choose a model. A model that is not installed offers **Download and use**, which selects it and starts the download. |
| "Downloading <name> — <n> %", with the transfer rate and the time left | The selected model is downloading, started by you or by the app because documents wait for it. | Wait. The documents start when the file is verified. |
| "Verifying the model…", "Loading the model…", "Starting the model…" | The download is being checked, or the installed model is being loaded or started. | Wait. See [Model loading and memory](#model-loading-and-memory) if loading takes very long. |
| "The model is not downloaded yet" (button **Download**) | The selected model is not on disk and no download is running. The app does not restart a download you cancelled. | Press **Download**. |
| "Model download paused · <size> downloaded" (button **Resume**) | A partial file is on disk and the download was cancelled. | Press **Resume**; it continues from the bytes on disk. |
| "Model download failed: <reason>" (button **Retry download**) | The last download failed; the reason is one of the messages in this section. The app does not retry a failed download by itself. | Fix the cause, then press **Retry download**. |
| "The model could not be loaded: <reason>" (button **Choose a model**) | The file is installed but cannot be loaded. | See [Model loading and memory](#model-loading-and-memory), or choose another model. |

The other waiting rows say "Waiting for a model", "Waiting for the model download", "Waiting for the model to load" or "Waiting for the model", matching the first row. A row that says "Waiting for a workbook" (button **Choose a workbook**) waits for a usable workbook instead; see [Workbook](#workbook).

An explicit **Download**, **Resume** or **Retry download**, choosing the model again, or **Retry** on a failed document starts the download and lifts the suppression for later automatic starts. Removing the selected model clears the selection, and the waiting documents then ask you to choose a model.

### "Could not find the download server. Check your internet connection and try again." / "Could not connect to the download server. Check your internet connection (and any firewall or proxy) and try again." / "The connection to the download server timed out…" / "…was interrupted…" / "…closed before the download finished…"

- **Cause.** You are offline, DNS or a firewall blocks the host, or the connection broke. Parsek retries transient failures by itself (up to five stalled attempts in a row, with waits from 1 to 30 seconds; an attempt that downloads at least 1 MiB resets the count) before showing the error. Connecting is given 15 seconds; a silent connection is dropped after 30 seconds.
- **Fix.** Check the connection and press **Retry download** (**Retry** in the models dialog); the download resumes. For the model host see `crates/parsek-models/src/catalog.json` (Hugging Face).

### "A secure connection to the download server could not be established because its certificate is not trusted. On a company network, the proxy's certificate may need to be installed on this computer."

- **Cause.** Something between you and the server (typically a TLS-inspecting corporate proxy) presents a certificate your operating system does not trust. Parsek trusts the **operating system's** certificate store, not a bundled list.
- **Fix.** Ask IT to install the proxy's root certificate in the system store (Keychain Access on macOS, the Windows certificate store, the system CA bundle on Linux). A browser that works on the same machine may use its own store; it does not prove the system store is complete. A plain "A secure connection to the download server could not be established." (without "certificate") is a TLS failure of another kind; retry later.

### "The proxy server configured for this computer could not be used."

- **Cause.** The proxy settings are unusable. Parsek reads the proxy from the environment variables `ALL_PROXY`, `HTTPS_PROXY`, `HTTP_PROXY` and `NO_PROXY` of its own process.
- **Fix.** Correct or unset them. A program started from the desktop does not necessarily see the variables you set in a terminal profile; start Parsek from a terminal with them set to test.

### "The downloaded file is damaged: its SHA-256 checksum does not match the expected value. The partial download was deleted; please try again."

- **Cause.** The bytes received do not hash to the catalog's digest: corruption in transit, an intercepting device rewriting the file, or a disk problem. The partial is deleted so the next attempt starts clean.
- **Fix.** Try again. If it repeats, download on another network and check the disk.

### "The model file has an unexpected size (<actual> bytes instead of <expected>). The partial download was deleted; please try again."

- **Cause.** The server sent a different number of bytes than the catalog records, or the file on the server keeps changing ("The file on the server keeps changing while it is downloaded. Please try again later.").
- **Fix.** Try again later. If it persists for a catalog model, the catalog may be out of date; please report it.

### "There is not enough free disk space to store this model."

- **Cause.** The disk (or quota) that holds the model folder is full. A model needs its full size, plus the partial file while downloading.
- **Fix.** Free space, or move the data folder with `PARSEK_DATA_DIR` (see [Application start-up, logs and settings](#application-start-up-logs-and-settings)). `parsek-cli models path` prints the model folder.

### "The model file was not found on the server (HTTP 404)…", "The server refused to provide the model file (HTTP 401/403). It may require signing in or accepting a licence first.", "The server is receiving too many requests (HTTP 429)…", "The download server is having problems (HTTP 5xx)…"

- **Cause.** The file was moved or removed, the host wants a login or licence acceptance, or the server is overloaded. 429 and 5xx are retried automatically (a `Retry-After` of up to 60 seconds is honoured; a longer one is reported instead).
- **Fix.** For 403 on a custom model, open the model's page in a browser (the models dialog links to it) and accept its licence; Parsek cannot sign in. For 404 on a catalog model, please report it.

### Adding a model by URL fails: "The web address must start with https://." / "…must use https://, not http://…" / "…must not contain a user name or password." / "…must point directly to a .gguf model file." / "This is one part of a model split into several files…" / "The file is not a GGUF model…" / "The server did not say how large this file is, so it cannot be downloaded safely."

- **Cause.** The address breaks one of the rules for custom models: HTTPS only, no credentials, a single file ending in `.gguf` (not a `-00001-of-0000N` split, not an HTML page), and the server must report the file's size. "The file is not a GGUF model" means the first four bytes are not the GGUF header, typically because the link points at a web page.
- **Fix.** Copy the file's direct download link (Hugging Face "resolve" address, or the file's page address, which Parsek rewrites), and for split models choose a single-file version. The notice is prefixed "The model could not be added."

### "This model is already being downloaded."

- **Cause.** Another download or removal of the same model is running, possibly in another Parsek or `parsek-cli` process sharing the folder.
- **Fix.** Wait for it to finish, or cancel it.

### "The model could not be removed. Could not access <path>: <reason>."

- **Cause.** A file in the model folder cannot be deleted, typically on Windows when another program has it open.
- **Fix.** Close the program that has the file open, and remove the model again.

## Model loading and memory

### "The model could not be loaded. Not enough memory to run the model (<reason>). Try a smaller model, a smaller context window or fewer GPU layers."

- **Cause.** The weights or the inference context (the KV cache and compute buffers) do not fit in memory or GPU memory. The models dialog shows a fit label: **Comfortable**, **Tight fit** (works but leaves little for other applications) or **Too large**. Parsek runs models with an 8192-token context, or 16,384 on machines with at least 16 GiB of RAM when the model still fits comfortably at that size.
- **Fix.** Choose a smaller model, or close other applications. The app has no setting for the context window or GPU layers; the hint in the message applies to library users.

### "The model could not be loaded. The inference engine failed: this build requires a processor with AVX2, … which this computer does not have; a build for older processors is needed."

- **Cause.** On x86-64, the release builds of llama.cpp require AVX2, FMA, F16C and BMI2 (Intel Haswell, 2013, or newer; AMD Excavator or Zen or newer). The list in the message names the missing extensions. Parsek checks before loading, so it reports this instead of crashing.
- **Fix.** Use a newer machine. A "compatibility" build for older processors is described in [`crates/parsek-llm/BUILD.md`](../crates/parsek-llm/BUILD.md) but is not shipped.

### "The model could not be loaded. The file <path> is not a usable GGUF model: <reason>."

- **Cause.** The file is not GGUF, is corrupt or truncated, or uses an architecture the bundled llama.cpp does not support (relevant for custom models).
- **Fix.** Remove the model and download it again; for a custom model, pick a model whose architecture the bundled llama.cpp (`llama-cpp-sys-2` 0.1.161) supports.

### "The model could not be loaded. The model file <path> does not exist." / "…could not be read: <reason>."

- **Cause.** The file was deleted or is unreadable after the app marked it installed.
- **Fix.** Remove the model in the models dialog and download it again.

### The model stays at "Loading…" for a long time, or the first document is slow

- **Cause.** The weights are memory-mapped and read from disk on the first use; a large model on a slow disk takes a while. After 10 minutes without work the model is unloaded, so the next document loads it again.
- **Fix.** Wait; later documents in the same session reuse the loaded model. Smaller models load faster.

### "The model failed: The prompt needs <n> tokens but the model's context window holds only <m>."

- **Cause.** The prompt leaves no room for output. Prompts are never truncated by the runtime; normally the extraction step shortens the document first, so this indicates a very large column list.
- **Fix.** Reduce the number of columns, or choose a model with a larger context.

## Extraction results

### Warning banner "Please check"

Each warning names the row (for line-item extractions) and column and says what happened. They are not errors: the rows can still be appended after you check them.

| Warning text starts with | Meaning |
| --- | --- |
| "<value> does not appear in the document; please check it." | The grounding check could not find the value in the text. It may be misread, invented or derived. Check it against the PDF. |
| "the model returned “<x>”, which is not a number / date / yes/no value; the cell was left empty." | The model's value could not be parsed for that column. |
| "…which is ambiguous as a date / number…" | For example `01/02/2026` or `1,234`; the order or separator cannot be known. Type the value yourself. |
| "…which is not a valid calendar date…" | For example 2026-02-30. |
| "<field> <a> + <field> <b> does not equal <field> <c>; please check these amounts." | Net plus tax is not the total. Typically one of the three was taken from the wrong place (a line amount for the net amount, say). Amounts are compared with a tolerance of 0.05 or 0.01 %, whichever is greater. |
| "<field> <q> × <field> <p> does not equal <field> <a>; please check these amounts." | Quantity times unit price is not the line amount (line-item extractions). |
| "<due date> is before the <date field> <date>; please check the dates." | The due date precedes the document date. |
| "<tax column> is 0 but the rate is empty; if the document prints a 0 % rate, enter 0." | The tax amount is 0 and the tax rate column is empty; the warning is attached to the rate column. A printed 0 is a value, so the model is told not to leave it empty. If the document prints a 0 % rate, type 0; if it prints no rate, the empty cell is right. |
| "a tax rate of <r> % is unlikely (an amount in the rate column?); please check it." | The tax rate is below 0 or above 50 %, typically an amount written into the rate column. |
| "The owner “<name>” matches neither of this document's parties (issuer “<A>”, recipient “<B>”), so the counterparty was set to the issuer and the direction left empty. Check the owner setting." | Your company name (Settings, or `--owner`) matched neither party as the model read them, or (the message then says "both") matched both. A party the model did not read is shown as "—". See [the counterparty column](#the-counterparty-column-shows-my-own-company). This warning is not prefixed with a column name. |
| "“<code>” is not an ISO 4217 currency code; please check it." | A currency column holds something else than a three-letter code. A `TL` or `€` copied by the model is converted automatically; other values are not guessed. |
| "the amount due is printed in <X>, but this column says <Y>; amounts and currency should refer to the amount due." | The document labels its amount due (or, failing that, a total) with exactly one currency, and the currency column holds a different code. In a document that converts between currencies the amounts and the currency column should refer to the currency of the amount due; check both against the PDF. The warning does not appear when the document does not label such a line with a single currency. |
| "“<text>” has too many digits: at most 13 before and 6 after the decimal point (15 in total) are supported." | A number outside the limits, typically an identifier mistaken for an amount. |
| "<date> is an unlikely date for this document; please check it." | Before 1990, or more than two years after the latest year printed in the document. |
| "the text was longer than <n> characters and was shortened." | Text values are limited to 2000 characters; a description written by the model to 120, and a category, payment status or payment method to 40. |
| "Page <n> of <total> was left out because the document is too long…", "Pages <a>–<b> of <total> were left out…", "The document is too long for the model's context window: only its first … lines were used…" | The document did not fit the context window. Values that appear only in the omitted part are missing. Use a model with a larger context, or split the document. |
| "The model's answer was cut off by the output limit; only the first <n> complete row(s) were kept and further rows may be missing." | A long line-item list ran out of output budget. Try a model with a larger context or switch to one row per document in Settings. |
| "The model returned <n> rows for a one-row-per-document sheet; only the first was kept." / "Only the first <n> rows were kept; <k> more were left out." | More rows than allowed (at most 200 per document). |
| "<n> row(s) without any value were left out." / "<n> entries of the model's answer were not rows and were ignored." | Empty or malformed rows were dropped. |
| "“<column>”: the model wrote this value itself; it is not one of the values read from the document. Please check it." (on a line-item sheet: "Row <n>, “<column>”: …") | Only with stepwise answers. The model wrote a date, number, identifier, reference or currency itself, because none of the values the document prints fitted what it meant. The warning does not say the value is wrong. Compare the cell with the document; if the value is right, keep it, otherwise edit the cell before appending. A common cause is a value the candidate finder does not read as one piece, such as a document number with a space in it (`FT 2026/881` offers `2026/881`, not the whole number), so the printed form was not on offer. `PARSEK_STEPWISE=0` turns stepwise answers off. |
| "“<column>”: the document prints this date with a day and a month that could be either way round; it could also be <other date>. Please check it." | The document prints the date as two numbers of at most 12 with `/` or `-` between them (`03/04/2026`), and nothing else settles the order: no pattern such as `DD/MM/YYYY`, no other date with the same separator whose order is certain, and the same date is not also written out. The warning appears whichever reading was taken, because the document does not say which is right. Compare with what you know of the sender (US documents put the month first) and correct the cell if needed. |

### "The model found none of the spreadsheet's columns in the document."

- **Cause.** Every value came back empty: the document may not be an invoice or bill, the text is unreadable (see [garbled text](#the-values-are-wrong-because-the-text-is-garbled-missing-or-in-the-wrong-order)), or the column headers are too unusual for the model to map to the document's concepts.
- **Fix.** Check `parsek-cli text` for the document; use clearer header names (headers may be in any language, also another than the document's, but a header is recognised only when every word of it is accounted for); try a larger model. **Re-extract** runs the document again (decoding is deterministic, so re-running the same document with the same columns and model normally gives the same result; change the model or the headers first).

### "The model produced an unusable answer: …"

- **Cause.** Either "it is not valid JSON (<detail>)." or "the answer was cut off before the first row was complete. Choose a model with a larger context or reduce the number of columns." The grammar normally prevents malformed output, so this indicates that the output budget was too small for even one row.
- **Fix.** Reduce the number of columns or use a model with a larger context.

### "The document does not fit into the model's context window (<n> tokens needed, <m> available). Choose a model with a larger context or reduce the number of columns."

- **Cause.** Not even the instructions plus the first lines of the document fit. The instructions grow with the number of columns.
- **Fix.** Remove unneeded columns, or choose a model with a larger trained context.

### "The spreadsheet has no columns to fill. Add column headers to the sheet first." / "The document contains no readable text. Scanned documents without a text layer are not supported." / "The model failed: <reason>."

- **Cause and fix.** The first: every column of the sheet is a computed (formula) column, or the header row is empty; add data columns. The second: see [scanned PDF](#this-pdf-contains-only-images-a-scan-text-recognition-ocr-is-not-supported-yet). The third: the inference engine failed during generation; the reason is the engine's message. Try again; if it repeats, attach the log to a report.

### Dates or amounts are in the wrong format, or the wrong column is filled

- **Cause.** Small models make mistakes. The prompt asks for dates as `YYYY-MM-DD` read according to the document's language and country, and amounts as plain decimals, and the grammar enforces the shapes, but it cannot make the content right. A swapped day and month passes the grounding check when both numbers are 12 or less. Related-value warnings (net + tax against total, quantity × unit price against the line amount, due date against document date) catch some wrong-column mistakes; they appear only when the columns are recognisable by their headers and every value involved is present. Description, category, payment status and payment method columns are written rather than copied, and counterparty and direction columns are computed from the party names; none of them is grounding-checked.
- **Fix.** Review exists for this: edit the cells before appending. A larger model from the catalog usually helps. Existing values in your sheet are shown to the model as formatting examples (up to three per column), so keep a few correct rows near the bottom.

### Amounts or rows changed after an update, or I want the model to write the whole answer

- **Cause.** Stepwise answers. Parsek writes the answer itself where the document settles it, and the model only picks among the dates, amounts and identifiers the document prints (and writes free text such as names and descriptions). The same document can therefore come out with different values than in an earlier version; a value the model wrote itself is flagged with the warning in the table above.
- **Fix.** Start Parsek with `PARSEK_STEPWISE=0` (the application or `parsek-cli`) to have the model write every answer in full, as before. If you ask for help with the difference, send the document's layout (the output of `parsek-cli text <file.pdf>`) rather than the document, and never the document itself if it is confidential; see [Reporting a problem](#reporting-a-problem).

### The counterparty column shows my own company

- **Cause.** Without a company name, Parsek assumes every document was received, so the counterparty is the issuer; on a sales invoice that is you. With a name, the model only reads the issuer's and the recipient's name and Parsek compares your name with them in code (the name is never given to the model): if it matches the recipient, the counterparty is the issuer; if it matches the issuer, the counterparty is the recipient. If it matches neither party, or both, the counterparty is the issuer and a warning says so. Two names match when their words (case, accents and punctuation ignored, legal forms such as `GmbH`, `Ltd` or `A.Ş.` dropped) are all contained in one another and share a distinctive word; `Acme` matches `ACME Trading Ltd.`, but a name made only of generic words such as `Logistics` matches nothing. The name only affects columns recognised as a counterparty (`Counterparty`, `Partner`, `Company` and similar); a column named `Vendor` always means the issuer and `Customer` the recipient, with or without a name.
- **Fix.** Enter the name in Settings (**Your company**; it is stored when you press Enter or leave the field), or pass `--owner "<name>"` to `parsek-cli extract`. Use the name as printed on the documents, or at least its distinctive part. Changing it in the app recomputes the counterparty and direction cells of documents in review without running the model again (a note says the columns were updated); your edits to other cells are kept, and rows already appended are not changed. If the issuer or recipient was misread, the model's reading is the cause: edit the cell in review, or try a larger model.

### The direction column is empty

- **Cause.** The direction is never written by the model. Without a company name it is always left empty. With a name it is "incoming" when the name matches the recipient and "outgoing" when it matches the issuer; if the name matches neither party or both, it stays empty and a warning says so (see the table above). The column also has to be recognised as a direction column by its header (`Direction`, `Document type`, `Invoice type` and their translations); under another name it is not recognised, and the model is asked for it like any other column.
- **Fix.** Set **Your company** (or `--owner`) as described above, and name the column `Direction` or `Document type`. The value uses the wording of an existing row of the column that denotes the same direction (for example `Purchase` or `Sale`), otherwise the standard word of the ledger's language (English `Incoming` / `Outgoing`, German `Eingang` / `Ausgang`, Turkish `Gelen` / `Giden` and so on; the full list is in the [README](../README.md#preparing-a-workbook)), or English when no language is recognised, so one or two example rows make the wording consistent.

### Descriptions and categories are in the wrong language, or cut short

- **Cause.** The ledger's language is read from the column headers: a language is chosen only when at least two header words are characteristic of it and more than of any other language (English, German, French, Spanish, Italian, Dutch, Portuguese, Turkish). If the headers are mixed or too few words match, nothing is said about the language. When a language is chosen, the prompt asks for summaries and classifications in it, but small models follow that unevenly: in a small synthetic check (not a benchmark) with a Turkish-header ledger, Qwen3.5 4B wrote category and description in Turkish, Gemma 4 12B (QAT) wrote Turkish categories but descriptions that stayed partly English, and IBM Granite 4.2 3B was not affected by the instruction. A category with examples in the sheet is picked from those examples. Summaries are also limited in length: 120 characters for a description, 40 for a category, payment status or payment method, so a long summary can end at the limit.
- **Fix.** Use headers in one language, keep a few correct example rows (the model is told to pick among a column's examples), try a larger model, or edit the cells in review. A value you type in review is not limited to 120 or 40 characters; only Excel's cell limit of 32,767 characters applies.

### A category or reference column is empty

- **Cause.** The model is told to leave status, method and reference columns empty unless the document states them, so a reference column stays empty when the document has no such number, which is correct. Beyond that, in the small synthetic evaluation described in the [README](../README.md#model-guidance-from-a-small-synthetic-evaluation), IBM Granite 4.2 3B still left category and reference columns empty. In the same evaluation (nine synthetic cases, 137 fields per model) Qwen3.5 4B and Gemma 4 12B (QAT) got all 137 right after the latest changes, against 113 for Granite (97 before them).
- **Fix.** Choose a larger model, or fill the cells in review. The catalog describes IBM Granite 4.2 3B as best with simple invoices and English column headers.

### A name or description printed with straight double quotes comes out without them

- **Cause.** The output grammar does not allow `"` or `\` inside text values (allowing an escaped quote let small models run on into the next field), so they cannot be produced.
- **Fix.** Add the quotation marks in the review grid or form before appending.

### "An unexpected internal error occurred. Please try again; if it keeps happening, report it with the log file attached."

- **Cause.** A bug was contained (a worker caught a panic). The job fails, and if it happened in the model worker the model is dropped and reloaded on the next job.
- **Fix.** Retry the document. If it repeats, report it with the log file and, if you can share it, the document that triggers it.

## Speed

Parsek does not publish speed figures: they depend on the model, the hardware and the document, and none have been measured systematically. The data points are two small synthetic checks (not benchmarks), both on an Apple M3 Max using Metal and in one-row-per-document mode. The first: four made-up one-page invoices took roughly 2 seconds each with IBM Granite 4.2 3B (Q4_K_M). The second, a later [synthetic evaluation](../README.md#model-guidance-from-a-small-synthetic-evaluation) of nine cases (137 fields per model), observed about 2.6 seconds per document with IBM Granite 4.2 3B, about 3.8 seconds with Qwen3.5 4B and about 9.3 seconds with Gemma 4 12B (QAT), in a debug build of the command-line tool with optimised llama.cpp.

- **Where does the model run?** The log (at the default level) has a line like `loaded <file> (<architecture>, <n> context tokens, <k> of <m> layers on <backend>)`. `Metal` means the GPU on Apple silicon. `CPU` is what you get on Intel Macs, and on Linux and Windows: the release builds do not include the opt-in Vulkan, CUDA or ROCm back ends. The CPU path is the slow one.
- **Choose a smaller model.** Time grows with the parameter count. The catalog's smallest entries (Qwen3.5 0.8B and 2B) are the fastest, at the price of more mistakes (see [Small models](../README.md#small-models)). The mixture-of-experts model (Gemma 4 26B A4B) activates about 4B parameters per token, so it is much faster than a dense model of its size, but all its weights must fit in memory.
- **Fewer rows, fewer columns, shorter documents.** Output is generated token by token; one row per line item on a document with many items takes proportionally longer than one row per document (Settings: **Rows per document**).
- **The first document of a session is slower.** It includes loading the model; and, for every model except the Qwen3.5 models, the instruction block is processed once and reused for later documents with the same columns (KV prefix reuse). The Qwen3.5 models cannot reuse it: they process the instructions again for every document. Changing the sheet's columns changes the instructions.
- **Stepwise answers.** Parsek writes the keys, the punctuation and every value that the document leaves only one choice for, and the model only picks among the dates, amounts and identifiers the document prints or writes free text such as names and descriptions. It is on by default; set `PARSEK_STEPWISE=0` before starting Parsek (the application or `parsek-cli`) to have the model write every answer in full. Parsek uses the classic answer anyway when a document had to be shortened to fit the context window, and for a line-item sheet unless the item lines are found and it is clear which column takes the line amount (a sheet whose only amount column is `Total` is not clear).
- **The model unloads after 10 minutes idle** and loads again for the next job.
- **Memory pressure.** A model that is only a **Tight fit** can make the machine swap, which is much slower than running a smaller model. Close other applications.
- **Debug level shows timings.** With `PARSEK_LOG=debug` the log has, per document, one of two kinds of lines. A classic answer logs `generated <n> tokens (<p> prompt, <c> cached) in <t> s`: the generated and prompt token counts, how many prompt tokens came from the cache, and the time taken. A stepwise answer logs `stepwise answer with ":" after a key and "," between entries` (the layout the model used), a line `row <r>: the model wrote "<key>" itself: "<value>"` for each value the model wrote itself, and, when the answer ends, `stepwise answer: <p> prompt tokens, <k> model calls`.

## Application start-up, logs and settings

### "Parsek could not start" / "Parsek could not find its data folders: the user's home directory could not be determined." / "Parsek could not prepare its data folders: the folder <path> could not be created: <reason>."

- **Cause.** The service could not determine or create its folders. "Check that your user folders are writable, then open Parsek again."
- **Fix.** Check the permissions of the folders in the table below, or point Parsek elsewhere with `PARSEK_DATA_DIR`, `PARSEK_CONFIG_DIR` and `PARSEK_LOG_DIR` (absolute paths; an empty or relative value is ignored).

### Where is the log file, and how do I make it more detailed?

| | Log folder |
| --- | --- |
| macOS | `~/Library/Logs/Parsek` |
| Linux | `$XDG_STATE_HOME/parsek` (default `~/.local/state/parsek`) |
| Windows | `%LOCALAPPDATA%\Parsek\logs` |

The file is `parsek.log`; at 2 MiB it is moved to `parsek.log.old` (one generation), so the logs never take more than about 4 MiB. Lines look like `2026-03-14T09:26:53.589Z INFO  parsek_core::service: …`. The logs record metadata (file names, counts, sizes, timings, error messages); by policy, document text, extracted values and cell contents are not logged.

Set the environment variable **`PARSEK_LOG`** to `error`, `warn`, `info` (the default), `debug` or `trace` **before starting** the application. Start the GUI from a terminal so it inherits the variable:

```sh
PARSEK_LOG=debug /Applications/Parsek.app/Contents/MacOS/parsek     # macOS
PARSEK_LOG=debug ./bin/parsek                                       # Linux, from the unpacked archive
```

On Windows set it in the environment of the process that starts `parsek.exe` (PowerShell: `$env:PARSEK_LOG = "debug"; .\parsek.exe`); the GUI build has no console, so read `parsek.log`. The command-line tool logs only when `PARSEK_LOG` is set, to standard error and to the same file. The level applies to Parsek's own messages; other libraries are held one level quieter. llama.cpp's own messages (logged at `debug` and `trace` under the target `llama.cpp`) therefore appear only at `PARSEK_LOG=trace`, which is very verbose.

### "Your settings could not be saved (<reason>); they apply until Parsek quits."

- **Cause.** The settings file cannot be written (permissions, full disk).
- **Fix.** Fix the folder permissions or free space.

### "The settings file was damaged and has been reset. The damaged file was kept as <path>."

- **Cause.** `settings.json` could not be parsed (or exceeds 16 MiB and is treated as damaged). Parsek moved it aside as `settings.json.bad` and started with defaults.
- **Fix.** Nothing is required. You can inspect or delete the `.bad` file.

### How do I reset settings, the append history or models?

Quit Parsek first. The folders are in [the README](../README.md#privacy-and-security).

- **Settings** (selected model, workbook and sheet, auto-append, rows per document, appearance, your company name): delete `settings.json` in the settings folder (the same folder as the data on macOS).
- **Append history** (duplicate detection): delete `ledger.json` in the data folder. A damaged file is moved to `ledger.json.bad` and the history starts empty. The history is shared by the app and `parsek-cli`.
- **Models**: remove them in the models dialog, or `parsek-cli models remove <id>`, or delete the `models` folder in the data folder. A partial download is `<id>.gguf.part` there.
- **Everything**: delete the settings, data and log folders. Nothing is stored anywhere else (apart from the short-lived `.<workbook>.parsek-lock` file next to a workbook during an append).

### A "Duplicate" tag appears on a document I want to add again

- **Cause.** The same file contents (SHA-256) were already appended to this workbook, under any file name.
- **Fix.** In review the banner asks "Append it again?"; press **Append** to add it anyway. In the command line use `--force`. To forget the history, delete `ledger.json`.

### Dropping files does nothing, or only some of them are added

- **Cause.** Only PDF documents, folders and `.xlsx`/`.xlsm` workbooks are accepted ("<n> items were skipped: only PDF documents, folders and .xlsx workbooks can be added."). Folders are searched three levels deep, at most 20,000 entries and 500 documents; hidden entries and symbolic links to folders are skipped ("… contains too many files; only the first documents found were added."). A document already queued and not yet finished is not added twice.
- **Fix.** Add the files directly, or from a smaller folder.

## Command line

| Symptom | Cause and fix |
| --- | --- |
| `parsek-cli: unknown command '<x>'` / `unknown option` / `missing argument <…>` and "Run 'parsek-cli --help' for usage." (exit code 2) | A usage error. `parsek-cli help <command>` shows the options. `--model` and `--model-file` are mutually exclusive, and one of them is required. |
| `parsek-cli: the model '<id>' is not installed; run 'parsek-cli models download <id>'` | Download it first. `parsek-cli models` lists identifiers and states. |
| `parsek-cli: there is no model '<id>'; run 'parsek-cli models' to list the models` | The id is wrong (catalog ids are lowercase, such as `qwen3.5-4b-q4_k_m`), or a custom model was not added with `parsek-cli models add`. |
| `skipped: already appended to sheet '<s>' at row <n> (use --force to process it again)` | Duplicate detection; use `--force`. |
| `failed: …` for one document and exit code 1 | The reason follows (any message above). Other documents of the run are still processed. A model that cannot be loaded stops the whole run. |
| Ctrl-C during `models download` | The partial file is kept; run the command again to resume. |

## Reporting a problem

Open an issue using the bug-report template. Include:

- the version (`parsek-cli --version`, or **About Parsek**), the operating system and the CPU architecture;
- whether you use the app or the command line, and the model;
- the exact message;
- the relevant lines of `parsek.log`, ideally from a run with `PARSEK_LOG=debug` (read them first: they contain file names);
- for a PDF or workbook problem, a minimal sample you made up. Please **do not attach real invoices, bank details or other personal data**.

Security problems go through private reporting, not through issues: see [`SECURITY.md`](../SECURITY.md).
