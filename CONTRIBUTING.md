# Contributing to Parsek

Thank you for helping. Parsek aims to be a reference-quality codebase: correctness, reliability and
performance first, the fewest dependencies that achieve them, and documentation and tests a
reviewer would admire. This page covers everything you need to build, check and submit a change.

By participating you agree to the [Code of Conduct](CODE_OF_CONDUCT.md). Security problems go
through [private reporting](SECURITY.md), never through public issues.

## Development setup

You need the Rust toolchain pinned in [`rust-toolchain.toml`](rust-toolchain.toml) (install
[rustup](https://rustup.rs); it fetches the pinned version, with `rustfmt` and `clippy`, on first
use), plus a native toolchain. llama.cpp is compiled from source by `llama-cpp-sys-2`, and GPUI
(through gpui-kit) has its own system requirements. The first build is slow (llama.cpp and GPUI are
compiled from source); later builds reuse the work.

### macOS (15 or later)

```sh
xcode-select --install     # Xcode Command Line Tools
brew install cmake         # or any cmake >= 3.14 on PATH
```

### Linux (Ubuntu 24.04 verified; other distributions need the equivalent packages)

```sh
scripts/install-linux-deps.sh
```

That installs `gcc g++ clang libfontconfig-dev libwayland-dev libwebkit2gtk-4.1-dev
libxkbcommon-x11-dev libx11-xcb-dev libssl-dev libzstd-dev libasound2-dev vulkan-validationlayers
libvulkan1` (the list from the [gpui-kit installation guide](https://gpui-kit.com/docs/installation))
plus `cmake`, `pkg-config` and `libclang-dev` for llama.cpp and its bindgen step. To open the GUI you
also need a Wayland or X11 session with a working Vulkan driver.

### Windows 10 or later

- Visual Studio 2022 Build Tools (or Community) with the **Desktop development with C++** workload,
  including MSVC and a Windows SDK. Use the MSVC Rust toolchain (not GNU).
- [CMake](https://cmake.org/download/) on `PATH`.
- LLVM (for `libclang.dll`, needed by bindgen). If it is not found automatically, set
  `LIBCLANG_PATH` to the directory containing `libclang.dll`, typically `C:\Program Files\LLVM\bin`.

### Build and run

```sh
cargo build                      # everything
cargo run -p parsek              # the desktop app
cargo run -p parsek-cli -- --help
```

Third-party crates are compiled with optimisations even in the dev profile (see the root
`Cargo.toml`): an unoptimised llama.cpp makes the application unusable for real testing.

## Branches and releases

| Branch / ref  | Purpose                                                                 |
| ------------- | ----------------------------------------------------------------------- |
| `main`        | Stable. Only receives merges from `develop`.                            |
| `develop`     | Integration branch. **Open your pull requests against it.**             |
| `nightly` tag | Moving pre-release, rebuilt from `develop` on every push (unstable).    |
| `v<version>`  | A release, tagged on `main`, e.g. `v0.0.0`.                             |

- Every push to `develop` builds all platforms and refreshes the rolling `nightly` pre-release
  (`.github/workflows/nightly.yml`).
- A release is cut by tagging `main` with `v` followed by the workspace version in the root
  `Cargo.toml`. The release workflow refuses any other tag, builds all platforms and creates a
  **draft** release with the notes from `CHANGELOG.md`; a maintainer reviews and publishes it.
- The version stays `0.0.0` until the maintainers decide otherwise. Do not bump it in a pull
  request.

Packaging, signing secrets and artifact layout are documented in [`packaging/README.md`](packaging/README.md).

## Making a change

1. Branch from `develop` and keep the change focused: one concern per pull request.
2. Write the code and its tests. Bug fixes start with a test that fails.
3. Run `scripts/check.sh` (see below) until it passes.
4. Update `CHANGELOG.md` under `Unreleased` for anything a user would notice.
5. Open a pull request against `develop`; the template lists what reviewers look for.

### Commit messages

[Conventional Commits](https://www.conventionalcommits.org/): `type(scope): summary`, with the
type one of `feat`, `fix`, `perf`, `refactor`, `docs`, `test`, `build`, `ci`, `chore`, and the
scope usually a crate (`xlsx`, `pdf`, `llm`, `models`, `extract`, `core`, `cli`, `app`). Use the
imperative mood, explain the *why* in the body, and mark breaking changes with `!` or a
`BREAKING CHANGE:` footer.

### Coding standards

The workspace lints in the root [`Cargo.toml`](Cargo.toml) are the baseline: `unsafe` is denied,
`clippy::all` and `clippy::pedantic` are enabled, and missing docs warn. CI builds with
`-D warnings`, so a warning is a failure. Formatting is `rustfmt` with the repository's
[`rustfmt.toml`](rustfmt.toml). In addition:

- Every public item is documented (what it does, invariants, `# Errors`, `# Panics`). Each crate's
  `lib.rs` opens with a crate-level overview and a short example.
- Errors are a hand-written, `#[non_exhaustive]` enum per crate with user-presentable messages.
  No panics on bad input: PDFs, workbooks, model output and network data are hostile, so bound
  allocations, lengths, recursion and decompression sizes.
- A local `#[allow(...)]` needs a `reason = "..."`. No dead code, no commented-out code.
- Add a dependency only with a strong reason, disable default features you do not need, and record
  the rationale in `docs/DEPENDENCIES.md`. The dependency audit (`deny.toml`) must keep passing.
- Tests that run by default are hermetic and fast: no network, no dependence on the contributor's
  files. Fixtures are generated by code or are tiny files you created yourself. Anything that needs
  the network is marked `#[ignore]`, and tests that need a real model run only when
  `PARSEK_TEST_MODEL` points at a GGUF file (see `docs/ARCHITECTURE.md`).
- The code must work on macOS, Windows and Linux: use `std::path`, do not shell out, and put
  platform-specific code behind `cfg`.

### Running the checks locally

```sh
scripts/check.sh              # what CI runs
scripts/check.sh --skip-deny  # without the dependency audit
```

It runs, with exactly the commands and flags of CI (`.github/workflows/ci.yml`): `cargo fmt --all
--check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, `cargo test --workspace
--locked`, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked`, the
[cargo-deny](https://github.com/EmbarkStudios/cargo-deny) audit, and static checks of the packaging
files and workflows. Install `cargo-deny` from its releases page (without it the script stops,
unless you pass `--skip-deny`), and `shellcheck`, `desktop-file-utils` and `appstream` if you want
every packaging check to run locally; missing packaging tools are skipped with a notice, and CI
always runs them.

## Specific tasks

- **Refreshing the model catalog:** see [`crates/parsek-models/tools/`](crates/parsek-models/tools/).
- **Changing the app icon:** edit `packaging/icon/parsek.svg` and run
  `python3 packaging/icon/generate.py`; commit the regenerated PNG, `.icns` and `.ico` files.
- **Packaging locally:** the scripts in `packaging/` take binary paths as inputs; the usage is at
  the top of each script and summarised in `packaging/README.md`.
- **Changing a workflow:** every action is pinned to a full commit SHA with its version in a
  trailing comment, and workflows must pass `actionlint`. Dependabot proposes the updates.

## Licence

Parsek is dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
Unless you state otherwise, any contribution you intentionally submit for inclusion in the project
is licensed the same way, without additional terms or conditions.
