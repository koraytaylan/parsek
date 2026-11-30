# Dependencies

Parsek aims for the fewest dependencies that achieve correctness, reliability and performance. This document is the policy, the rationale for **every direct third-party dependency** of every crate, a description of how dependencies are audited, and the procedure for adding one. The authoritative list is the `[workspace.dependencies]` table in the root [`Cargo.toml`](../Cargo.toml); the authoritative versions are in `Cargo.lock`, which CI builds against with `--locked`.

## Contents

- [Policy](#policy)
- [Overview](#overview)
- [Rationale by crate](#rationale-by-crate)
  - [Shared: serde, serde_json, log](#shared-serde-serde_json-log)
  - [parsek-pdf](#parsek-pdf)
  - [parsek-xlsx](#parsek-xlsx)
  - [parsek-models](#parsek-models)
  - [parsek-llm](#parsek-llm)
  - [parsek-extract](#parsek-extract)
  - [parsek-core](#parsek-core)
  - [parsek-cli](#parsek-cli)
  - [parsek (the application)](#parsek-the-application)
- [What is deliberately not a dependency](#what-is-deliberately-not-a-dependency)
- [How dependencies are audited](#how-dependencies-are-audited)
- [How to add a dependency](#how-to-add-a-dependency)
- [Upgrading notes](#upgrading-notes)

## Policy

1. **A dependency needs a strong reason.** The default answer to "should we add a crate?" is no. A few dozen lines that the project can test and bound are preferred over a crate that does more than is needed (see [the list of hand-written pieces](#what-is-deliberately-not-a-dependency)).
2. **Turn off default features** and enable only what is used. Features are listed with their reason in the tables below. Cargo unifies features across the workspace, so a feature enabled by one crate applies to the whole build; the root `Cargo.toml` is where every dependency is declared once, with an `[owner: …]` comment naming the crate responsible for it.
3. **Prefer pure Rust, permissive licences and one implementation of each thing.** There is one TLS stack (rustls); `openssl`, `openssl-sys` and `native-tls` are banned by `deny.toml`. Licences must be on an allow-list of permissive licences (see [auditing](#how-dependencies-are-audited)).
4. **The untrusted-input boundary is ours.** Third-party parsers (PDF structure, ZIP, XML, GGUF) are wrapped with limits and panic containment where the crate can do so; the limits are recorded in [ARCHITECTURE.md](ARCHITECTURE.md#trust-model).
5. **Everything comes from crates.io**: no git dependencies, no alternate registries (`deny.toml`).
6. **The rationale is recorded** here and in the crate documentation, so that the next person to ask "why this one?" does not have to rediscover it.
7. **`unsafe` is denied in the workspace** (`[workspace.lints.rust] unsafe_code = "deny"`). The only exceptions are the FFI modules `parsek-llm/src/ffi.rs` and `parsek-models/src/sys.rs`, each a handful of calls with a safety comment, which exist to avoid adding dependencies.

## Overview

All direct third-party dependencies (production, build-time). Versions are the requirements in the root manifest; the version actually built is in `Cargo.lock`. There are no `[dev-dependencies]` anywhere: tests use only the standard library and the workspace crates.

| Crate | Requirement | Features (defaults off unless noted) | Direct users | Purpose |
| --- | --- | --- | --- | --- |
| `serde` | 1 | `derive`, `rc` | `parsek-models`, `parsek-core` | Derive (de)serialisation of catalog, custom-model, settings and ledger types |
| `serde_json` | 1 | defaults | `parsek-models`, `parsek-core`, `parsek-cli` | JSON files and the CLI's JSON output |
| `log` | 0.4 | defaults | `parsek-pdf`, `parsek-models`, `parsek-llm`, `parsek-extract`, `parsek-core`, `parsek` | Logging facade; one logger installed by `parsek-core` |
| `hayro-syntax` | 0.9 | `std` (not `images`, not `unsafe`) | `parsek-pdf` | PDF structure parsing: xref, objects, decryption, filters |
| `quick-xml` | 0.42 | defaults (none) | `parsek-xlsx` | Streaming XML pull parser with raw-byte access |
| `zip` | 9 | `deflate-flate2-zlib-rs` only | `parsek-xlsx` | Reading and writing the XLSX ZIP package, raw entry copy |
| `ureq` | 3 | `rustls`, `platform-verifier` | `parsek-models` | Blocking HTTPS client, TLS trust from the operating system |
| `sha2` | 0.11 | none (`alloc` and `oid` off) | `parsek-models`, `parsek-core` | SHA-256 of model downloads and of documents |
| `llama-cpp-2` | 0.1.161 | `common` | `parsek-llm` | Safe bindings to llama.cpp |
| `llama-cpp-sys-2` | 0.1.161 | `common` | `parsek-llm` | Raw bindings and the llama.cpp build |
| `minijinja` | 3.1 | `builtins`, `macros`, `loop_controls`, `adjacent_loop_items`, `json`, `fuel` | `parsek-llm` | Rendering models' Jinja chat templates |
| `minijinja-contrib` | 3.1 | `pycompat` | `parsek-llm` | Python string and dict methods for templates |
| `gpui-kit` | 0.11.0 | defaults (`component`, `assets`, `x11`) | `parsek` | The UI toolkit |
| `winresource` | 0.1.34 | none | `parsek` (build script, Windows hosts only) | Embeds the icon and version information in `parsek.exe` |

Size of the normal dependency tree of each library crate at the time of writing, counted with `cargo tree -p <crate> -e normal --prefix none | sort -u | wc -l` (the crate itself included, so 1 means no third-party crate): `parsek-extract` 2 (only `log`), `parsek-pdf` 5 (`hayro-syntax`, its two dependencies and `log`), `parsek-llm` 20, `parsek-xlsx` 23, `parsek-models` 46. The application's tree is dominated by GPUI.

## Rationale by crate

For each dependency: what it is used for, why these features, and what was rejected. "None recorded" means the repository records no alternative that was evaluated; it is not a claim that none was.

### Shared: serde, serde_json, log

**`serde` (`derive`, `rc`).** Used for the data that is written to or read from disk: the model catalog and `custom.json` (`parsek-models`: `ModelSpec`, the `.part.json` sidecar) and the settings and ledger files and the front-end contract types (`parsek-core`). `derive` generates the implementations. `rc` is required because `ModelId` holds an `Arc<str>` and is serialised transparently. Alternatives: none recorded.

**`serde_json`.** Parses the embedded `catalog.json`, `custom.json`, the download sidecar, `settings.json` and `ledger.json`, and produces the command-line tool's JSON output. `parsek-extract` does not depend on it: its JSON needs (number literals kept as written, objects as ordered member lists) are met by a small strict reader in `parsek-extract/src/json.rs`; see [parsek-extract](#parsek-extract).

**`log`.** The logging facade used by every crate except `parsek-xlsx` and `parsek-cli`. Library crates log through the facade and never install a logger; `parsek-core::logging` installs the only logger (standard error plus a size-capped file) and llama.cpp's own logging is routed into the facade by `parsek-llm`. Because the logger is about a hundred lines of code in `parsek-core`, no logging implementation crate, and no date/time crate (UTC timestamps are computed from `SystemTime`), is needed.

### parsek-pdf

| Dependency | Features | Why |
| --- | --- | --- |
| `hayro-syntax` 0.9 | `std` only | Parser for the PDF file structure. |
| `log` | | Diagnostics. |

**`hayro-syntax`.** It is the one component of the PDF stack that is not worth writing: cross-reference tables and streams with repair of broken ones, object streams, the standard security handler (RC4, AES-128, AES-256) and the stream filters, as a lazy, fuzzed parser. It contains no font or layout code, so `parsek-pdf` supplies the content-stream interpreter, font handling and layout itself. Its `default` features are `std` and `images` (decoders for JPEG, CCITT, JBIG2 and JPEG 2000 images); only `std` is enabled because text extraction never decodes images. Its `unsafe` feature (which would add `flate2`, `memchr` and SIMD paths) is not enabled. The engine comparison recorded in the crate documentation (`parsek-pdf/src/lib.rs`), measured as the size of the normal dependency tree of each candidate:

| Candidate | Tree | Verdict |
| --- | --- | --- |
| `hayro-syntax` 0.9 (no default features) | 2 | **Chosen.** Lazy, fuzzed parser with xref repair, object streams and decryption; no font or layout code. |
| `lopdf` 0.47 (no default features) | 56 | Solid parser with decompression limits, but loads every object eagerly and pulls in `nom`, `thiserror`/`syn`, RustCrypto, `rand`, `encoding_rs` and more for the same interpreter work. |
| `pdf-extract` 0.12.1 | 60 | Exposes per-character positions through its `OutputDev`, but is built on `lopdf` 0.42 and panics on malformed input in many places (about 100 `unwrap`/`panic!` sites), with no budget or cancellation hooks. |
| `hayro-interpret` 0.9 | 56 | Provides glyphs with Unicode and advances, but is a full renderer (paths, shadings, colour management, font parsing) with no way to stop early. |
| `pdf_oxide` 0.3.78 | 143 | Feature-rich but huge (bundled fonts, ML and OCR, many optional systems); far beyond this crate's needs. |

Criteria: correctness on real-world invoices, licence and purity (pure Rust, permissive, no system libraries), and tree size.

**No inflate crate.** `hayro-syntax` decodes streams without an output limit, and a few kilobytes of Flate data can expand to gigabytes. Every stream `parsek-pdf` reads itself (page contents, form XObjects, CMaps) therefore goes through the crate's own capped decoders (`filters.rs`: Flate, ASCIIHex, ASCII85, LZW, run-length; 64 MiB per stream). They are written, not imported, for a reason recorded in their module documentation: a raw-file guard (`guard.rs`) uses the same decoders to *measure* the object streams and cross-reference streams that `hayro-syntax` decodes internally, out of this crate's reach, and for that measurement to be trustworthy the decoders must never produce less output than `hayro-syntax` does for the same input. They therefore implement the same lenient algorithms as `hayro-syntax` 0.9 (whose Flate decoder is a port of pdf.js): a general-purpose strict inflater would stop earlier on damaged data and could under-measure. The consequence is a coupling to the parser's version, noted in [Upgrading notes](#upgrading-notes). Alternatives: none recorded beyond that reasoning.

### parsek-xlsx

| Dependency | Features | Why |
| --- | --- | --- |
| `quick-xml` 0.42 | none | Streaming pull parser; exposes the bytes it consumed. |
| `zip` 9 | `deflate-flate2-zlib-rs` | Package container; raw entry copy. |

The crate is, in its own words, "not a general spreadsheet library but a surgical Office Open XML editor built on `zip` and `quick-xml` only". The goal (byte-for-byte preservation of everything that does not change, see [ARCHITECTURE.md](ARCHITECTURE.md#parsek-xlsx-lossless-append)) is incompatible with the usual approach of loading a workbook into an object model and re-serialising it: such a model drops what it does not understand. No spreadsheet-model crate is a dependency.

**`quick-xml`.** A streaming pull parser. Worksheets are never loaded whole; the rewriter passes every event it does not edit through verbatim by recording the exact bytes the parser consumed (the `Tee` type), which a tree-building parser could not provide. `NsReader` resolves namespaces, so elements are matched by namespace and local name (producers such as the .NET Open XML SDK write `<x:row>`). The crate's `default` is empty; the optional `encoding`, `serialize`, `async-tokio` and other features are not needed. DTDs are rejected outright by the wrapper in `xml.rs` (no entity expansion of any kind), and nesting depth is bounded.

**`zip` with only `deflate-flate2-zlib-rs`.** Reads the package with bounded decompression, writes the result, and copies unchanged entries raw (`raw_copy_file`: the same compressed bytes, CRC, timestamps and order). The crate's default features pull encryption (`aes-crypto`), `bzip2`, `deflate64`, `lzma`, `ppmd`, `xz`, `zstd`, `time` and a Zopfli compressor; the code reads parts that are stored or Deflate-compressed, writes edited parts as Deflate, copies untouched entries raw whatever their method, and reports a part it must read with another compression method as "a part uses an unsupported compression method" (and ZIP-encrypted packages as unsupported). `deflate-flate2-zlib-rs` selects the `flate2` Deflate implementation backed by `zlib-rs`, a Rust implementation of zlib, so no C compression library is built. Even with defaults off, `zip` brings a small tree of its own (observed with `cargo tree`: `crc32fast`, `flate2` and `zlib-rs`, `indexmap`, `memchr`, `typed-path`, `zeroize`, `constant_time_eq`, `getrandom`, `nix`, `libc` and their dependencies). Alternatives: none recorded.

### parsek-models

| Dependency | Features | Why |
| --- | --- | --- |
| `ureq` 3 | `rustls`, `platform-verifier` | Blocking HTTPS client. |
| `sha2` 0.11 | none | SHA-256 while downloading. |
| `serde`, `serde_json`, `log` | | See above. |

**`ureq` with `rustls` and `platform-verifier`.** `ureq` 3 is a small blocking client without an async runtime, which is all a download worker thread needs. The TLS trust store was the deciding question, recorded in `parsek-models/src/http.rs`:

| Option | Trust anchors | Extra build requirements |
| --- | --- | --- |
| `rustls` (the default), bundled roots | Mozilla list, compiled in | C compiler (ring) |
| `rustls` + `platform-verifier` (**chosen**) | the operating system's | C compiler (ring); on Linux the system CA bundle |
| `native-tls` | the operating system's | OpenSSL headers on Linux |

Corporate networks commonly intercept TLS with a proxy whose certificate IT installs in the operating system's trust store. A client that trusts only the bundled Mozilla list rejects every connection there, and the user could never download a model; hence the OS trust store is required. `rustls` with `platform-verifier` provides it (Security.framework on macOS, the Windows certificate store, the system CA bundle on Linux) while keeping a single TLS implementation on all platforms and no OpenSSL development packages for Linux builds. `native-tls` was rejected for its OpenSSL requirement (and is banned in `deny.toml`), bundled roots for the proxy problem. The agent is configured with `RootCerts::PlatformVerifier` explicitly; the `rustls` feature still compiles `webpki-roots` (the Mozilla data, licensed `CDLA-Permissive-2.0`, which is why that licence is on the allow-list). `gzip`, a default feature, is off: model files are served raw and must support byte ranges, and the client sends `Accept-Encoding: identity`. Other features (`json`, `cookies`, `multipart`, `charset`, `socks-proxy`, `brotli`) are not needed. Redirects are followed by hand rather than by the library so that every hop is re-validated and the first response's headers (which carry the file's size and SHA-256 on Hugging Face) stay available.

**`sha2`.** The SHA-256 of a model is computed while it downloads and compared with the catalog (or the host's published digest) before the file gets its final name; `parsek-core` reuses the same crate for the SHA-256 fingerprint of documents (duplicate detection), "already in the graph through `parsek-models`". Default features `alloc` and `oid` are off.

### parsek-llm

| Dependency | Features | Why |
| --- | --- | --- |
| `llama-cpp-2` 0.1.161 | `common` | Safe API over llama.cpp. |
| `llama-cpp-sys-2` 0.1.161 | `common` | The llama.cpp build, and the few FFI calls the safe API does not wrap. |
| `minijinja` 3.1 | `builtins`, `macros`, `loop_controls`, `adjacent_loop_items`, `json`, `fuel` | Chat template rendering. |
| `minijinja-contrib` 3.1 | `pycompat` | Python-style methods in templates. |
| `log` | | llama.cpp's log output is forwarded to the facade. |

**`llama-cpp-2` / `llama-cpp-sys-2`.** llama.cpp is the inference engine; the sys crate's `build.rs` runs CMake on the vendored llama.cpp sources and bindgen on its headers, so llama.cpp is compiled from source and linked statically, with no network access at build time (`LLAMA_CURL` is forced off). Default features are disabled; only `common` is enabled, because it provides the exception-safe grammar wrappers. Consequences recorded in [`crates/parsek-llm/BUILD.md`](../crates/parsek-llm/BUILD.md): the default `openmp` feature is off, so there is no `libgomp`/`vcomp` runtime dependency and no OpenMP toolchain is needed (ggml uses its own thread pool); Metal is enabled automatically on Apple silicon; `GGML_BLAS` is off on Apple. `parsek-llm` depends on `llama-cpp-sys-2` directly because three things cannot be done through the safe API: installing a llama.cpp/ggml log callback that feeds the `log` facade (the binding offers only a `tracing` bridge), owning a model and its context in one movable value (the binding ties the context to a borrow of the model), and calling a few C helpers the binding does not wrap (the model's quantisation name, the CPU features ggml was compiled for, and the Apple Silicon performance-core count). That is why `ffi.rs` is the only `unsafe` code in the crate. The GPU features of `parsek-llm` (`vulkan`, `cuda`, `rocm`, `static-stdcxx`) are forwarded to `llama-cpp-2` and are off by default; the `dynamic-backends` feature (runtime CPU dispatch) implies dynamic linking and is not exposed. **Both crates must be bumped together**, and `BUILD.md` re-checked, because it was derived from this exact version's `build.rs` and CMake files.

**`minijinja` and `minijinja-contrib`.** Models carry their chat template (Jinja source) in the GGUF file, and the prompt format must be exactly the one the model was trained on. Two ways of applying it are available from llama.cpp, and neither was usable: `llama_chat_apply_template`, the only one `llama-cpp-2` exposes, does not run the template, it guesses a family from substrings and uses a hand-written C++ formatter, knows no `enable_thinking` (so Qwen3-style models would start reasoning) and misses details of newer templates; and the Jinja engine in llama.cpp's `common` library, which renders faithfully, is not exposed by the binding. `parsek-llm` therefore renders the embedded template itself with `minijinja`, configured like Hugging Face `transformers` (`trim_blocks`, `lstrip_blocks`, `raise_exception`, `strftime_now`, `enable_thinking = false`), and falls back to the llama.cpp formatter, then to ChatML. Features: `builtins` (the standard filters and tests), `macros`, `loop_controls` (`break`/`continue`), `adjacent_loop_items` (`loop.previtem`/`nextitem`) and `json` (the `tojson` filter) enable constructs that templates written for Python Jinja2 use; `fuel` provides an instruction budget, because the template source comes from a downloaded file and rendering must be bounded (2,000,000 units; real templates need a few thousand). `minijinja-contrib`'s `pycompat` supplies the Python string and dict methods templates call. The defaults `debug`, `multi_template` and `std_collections` are off.

### parsek-extract

`parsek-extract` has exactly one third-party dependency, `log`. It is pure, deterministic logic around the `Generator` trait; it does not depend on `parsek-llm`.

Pieces that other crates would pull in are written in the crate instead, with tests:

- **A strict JSON reader** (`json.rs`). The crate reads JSON only to interpret model output and needs number literals as written and objects as ordered members, which general-purpose parsers do not provide without global feature switches. It follows RFC 8259, bounds nesting depth at 64 and is linear in the input.
- **Unicode folding limited to the diacritics of the eight covered languages**, instead of a Unicode normalisation crate, so behaviour is predictable and testable (`text.rs`).
- **A closed currency table** (`currency.rs`: symbols, ISO 4217 codes, conventional local abbreviations), because stripping arbitrary short words from numbers would silently turn `1.5k` or `12 Mio` into wrong amounts. It also lets the crate replace a copied marker such as `TL` by its ISO code in currency columns.
- **Table-driven recognition of invoice column concepts** (`concept.rs`, `consistency.rs`) in the eight covered languages, instead of any language-detection or NLP crate: header keywords drive kind inference, prompt hints and the cross-field checks (net + tax = total and similar).
- **A GBNF grammar parser used in tests only** (`gbnf.rs`, compiled under `#[cfg(test)]`) to check generated grammars.

### parsek-core

`parsek-core` depends on the five leaf crates, on `serde` and `serde_json` (settings, ledger, contract types), on `log`, and on `sha2`. `sha2` computes the SHA-256 fingerprint of each document's bytes for duplicate detection; it is "already in the graph through `parsek-models`", so it adds no crate. Everything else is written in the crate or taken from `std`: the process-wide logger (levels, size-capped rotation, UTC timestamps by the civil-from-days algorithm), per-platform directory resolution, atomic JSON persistence, and the service's threads (`std::thread`, `std::sync::mpsc`; no async runtime).

### parsek-cli

`parsek-cli` depends on `parsek-core`, `parsek-models`, `parsek-xlsx` and `serde_json` (for `--json` output). Argument parsing is hand-rolled ("the grammar is small and fixed"); there is no argument-parsing crate, so the CLI's dependency tree adds nothing beyond `parsek-core`'s and the two crates it uses directly.

### parsek (the application)

| Dependency | Features | Why |
| --- | --- | --- |
| `gpui-kit` 0.11.0 | defaults (`component`, `assets`, `x11`) | UI toolkit. |
| `log` | | Application logging. |
| `winresource` 0.1.34 | none, Windows hosts only | Icon and version information in `parsek.exe`. |

**`gpui-kit`.** "One dependency for building desktop applications with GPUI, GPUI Base, GPUI Component and default assets" (its manifest). It is the product's UI toolkit (<https://gpui-kit.com>) and brings the GPUI framework, a component library and an icon set; the application's own icons are served alongside through its asset-source interface. The default features are used (`x11` is among them, in line with the "Wayland or X11 session" requirement on Linux). GPUI's tree is large and legitimately carries several versions of some crates, which is why `deny.toml` sets `multiple-versions = "warn"` rather than `deny`, and why a few exceptions exist: `dwrote` (pulled in by `zed-font-kit`) and `option-ext` (by `dirs-sys`) are MPL-2.0, which is file-level copyleft and acceptable for unmodified crates, and `cbindgen` (used by GPUI's Apple crates at build time only, never linked into a binary) is MPL-2.0. Each is listed by name so that any new MPL dependency fails the audit until someone looks at it. GPUI also has its own system requirements on Linux (listed in `scripts/install-linux-deps.sh`). Alternatives: none recorded; the toolkit is a product requirement.

**Why 0.11.0 and Rust 1.98.1.** The toolkit's documentation states that Rust 1.92 is enough; the published crates say otherwise. `gpui-kit` 0.12.0 pins `gpui-pre` 0.3.15, whose macro and Linux platform crates call `str::trim_prefix`, a library feature that is still unstable, so 0.12.0 does not build on any stable compiler (checked up to 1.99.0). `gpui-kit` 0.11.0 (`gpui-pre` 0.3.14) builds on stable, but needs `std::hint::cold_path` and `Option::map_or_default`, which makes 1.98.1 the oldest toolchain that compiles it. That is why `rust-toolchain.toml` pins 1.98.1 and the workspace `rust-version` is 1.98. Move to 0.12 when a release that builds on stable exists; the API differences seen between 0.11 and 0.12 were small.

**`winresource`.** Used only by `crates/parsek/build.rs`, to embed `packaging/windows/parsek.ico` and version information (product name, file description, copyright) into the Windows executable. It is declared as a target-specific build-dependency, `[target.'cfg(windows)'.build-dependencies]`; Cargo evaluates that against the host the build script runs on, so only Windows hosts download and compile it. Cross-compiling to Windows from another host builds an executable without an icon, with a warning.

## What is deliberately not a dependency

These are hand-written, each small and tested, where the project preferred a few dozen lines it can bound over a crate:

| Need | What is used instead | Where |
| --- | --- | --- |
| URL validation for model addresses | A hand-written parser that inspects only what the policy cares about (https only, no credentials, ASCII, single `.gguf`) | `parsek-models/src/url.rs` |
| File locking (model downloads, workbook appends) | `std::fs::File::try_lock` (`flock` / `LockFileEx`) plus in-process registries | `parsek-models/src/store.rs`, `parsek-xlsx/src/fsio.rs` |
| Physical memory size | One FFI call per platform (`/proc/meminfo`, `sysctl`, `GlobalMemoryStatusEx`) | `parsek-models/src/memory.rs`, `sys.rs` |
| Logging implementation and timestamps | A logger over `log` and a civil-from-days UTC conversion | `parsek-core/src/logging.rs` |
| Command-line parsing | Hand-rolled | `parsek-cli/src/args.rs` |
| GBNF validation (so that llama.cpp never writes grammar errors to stderr) | A re-implementation of its acceptance rules | `parsek-llm/src/gbnf.rs` |
| Incremental UTF-8 assembly of token pieces | A small buffer type | `parsek-llm/src/utf8.rs` |
| Stream decoding for PDFs (Flate, ASCIIHex, ASCII85, LZW, run-length) with output caps | The crate's own decoders, mirroring `hayro-syntax`'s lenient algorithms | `parsek-pdf/src/filters.rs` |
| Atomic file replacement | Temporary sibling plus rename, with syncs | `parsek-xlsx/src/fsio.rs`, `parsek-core/src/persist.rs`, `parsek-models` |
| Checking the CPU for required instruction sets | `is_x86_feature_detected!` against what ggml was compiled for | `parsek-llm/src/backend.rs` |
| Temporary directories in tests | A few lines per test crate | `test_support` modules and `tests/common` |

## How dependencies are audited

**`cargo-deny`** with [`deny.toml`](../deny.toml), run in CI (`.github/workflows/ci.yml`, job `deny`: a pinned `cargo-deny` release verified by SHA-256, `cargo-deny --locked check --show-stats`) on every pull request and push, and **weekly on a schedule** because new advisories appear without any change in the repository. Locally, `scripts/check.sh` runs it (pass `--skip-deny` if it is not installed; CI always runs it). What it enforces:

- **Graph.** The audit covers what ships: the five release targets (`aarch64-apple-darwin`, `x86_64-apple-darwin`, `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, `x86_64-pc-windows-msvc`), all features. It does not audit wasm, BSD or other platforms that GPUI's tree also mentions.
- **Advisories** (RustSec database). Yanked releases fail. Vulnerabilities always fail. "Unmaintained" is enforced only for crates the workspace depends on directly (`unmaintained = "workspace"`); transitive ones, mostly inside GPUI, are not ours to replace and are reported as warnings. The `ignore` list is empty; an entry must be `{ id, reason }`, never a bare id.
- **Licences.** An allow-list of permissive licences: MIT, MIT-0, Apache-2.0 (also with the LLVM exception), BSD-2-Clause, BSD-3-Clause, ISC, Zlib, 0BSD, Unlicense, CC0-1.0, BSL-1.0, Unicode-3.0 and CDLA-Permissive-2.0 (the licence of the Mozilla root data bundled by `webpki-roots`). A dual-licensed crate passes when at least one alternative is on the list. File-level copyleft (MPL-2.0) is allowed only for the three crates named in `exceptions` (see above). Confidence threshold 0.93.
- **Bans.** `multiple-versions` warns (GPUI's tree has legitimate duplicates; they are listed, not fatal, so growth is visible); wildcard version requirements are denied (path dependencies are allowed); `openssl`, `openssl-sys` and `native-tls` are denied, so a second TLS stack cannot creep in.
- **Sources.** Only the crates.io index; unknown registries and git sources are denied.

**Reproducibility.** `Cargo.lock` is committed; CI builds and tests with `--locked`; release binaries are built with `cargo build --release --locked`. Dependabot proposes grouped weekly updates (minor and patch) to the `develop` branch for Cargo and for the GitHub Actions the workflows use; actions are pinned to full commit SHAs.

**Notices.** `packaging/third-party-licenses.py` generates `THIRD-PARTY-LICENSES` from `cargo metadata` (the normal dependencies of `parsek` and `parsek-cli` for the target, no proc-macros) and every release archive carries it with `LICENSE-MIT` and `LICENSE-APACHE`.

## How to add a dependency

1. **Justify it.** Write down what it does that the project cannot reasonably do itself, what the alternatives were (including writing it), and what it costs: tree size (`cargo tree -p <crate> -e normal --prefix none | sort -u | wc -l` before and after), build-time requirements (a C compiler, CMake, system libraries), `unsafe` surface, maintenance state, licence. Prefer pure Rust. Check whether `std` already offers it (file locking, for example, does).
2. **Declare it once, in the root `Cargo.toml`** under `[workspace.dependencies]`, with `default-features = false` and only the features you use, in the group of the owning crate with an `[owner: …]` comment; reference it from the crate with `dep.workspace = true`. A crate that needs an extra feature on top of the shared declaration enables it in its own manifest (`dep = { workspace = true, features = [...] }`) with a comment saying why.
3. **Record the rationale in this file**: purpose, features and why, alternatives considered, and anything surprising about the tree. [CONTRIBUTING.md](../CONTRIBUTING.md) requires it.
4. **Pass the audit.** Run `scripts/check.sh` (or at least `cargo-deny --locked check`). A new licence is a decision for a maintainer: it is added to the allow-list in `deny.toml` with a comment, never ignored. A new MPL-2.0 crate needs an entry in `exceptions` with a justification. A new advisory ignore needs an id and a reason.
5. **Build for every platform that matters.** The first build of a native dependency on macOS, Linux and Windows is part of CI; a dependency that adds a system library to a Linux binary will fail `packaging/linux/check-libs.sh` (every direct shared-library dependency of the binaries must be on an allow-list), which is intended: a new native dependency is a deliberate decision.
6. **Commit `Cargo.lock`** with the change, and note user-visible effects in `CHANGELOG.md`.

Do not change versions of existing dependencies in an unrelated change.

## Upgrading notes

- **`llama-cpp-2` and `llama-cpp-sys-2`**: bump together and re-check `crates/parsek-llm/BUILD.md` (CPU instruction-set defaults, OpenMP, Metal, link details were derived from the `build.rs` and CMake files of 0.1.161). Re-run the gated real-model tests (`PARSEK_TEST_MODEL`, see [ARCHITECTURE.md](ARCHITECTURE.md#testing-strategy)); a newer llama.cpp may support more model architectures, and the custom-model path depends on it.
- **`ureq`**: keep `RootCerts::PlatformVerifier`; the proxy behaviour is the reason for the choice.
- **`gpui-kit`**: expect a large lock-file diff and new duplicate versions; check `cargo-deny` output for new licences and advisories, and `scripts/install-linux-deps.sh` against the toolkit's installation guide.
- **`hayro-syntax`**: re-run the PDF tests and re-check that the `images` and `unsafe` features are still off. `parsek-pdf/src/filters.rs` and `guard.rs` are written against `hayro-syntax` 0.9's decoders and stream-selection rules (the guard is sound only if its decoders never produce less output than the parser's); on an upgrade, re-read the parser's decoders and compare.
- **The model catalog** is data, not a dependency: see [`crates/parsek-models/tools/README.md`](../crates/parsek-models/tools/README.md).
