# Packaging

How Parsek is built, packaged and published. Everything here also runs locally: the packaging
scripts take the paths of already-built binaries as inputs and know nothing about CI.

## Layout

| Path                              | Purpose                                                                       |
| --------------------------------- | ----------------------------------------------------------------------------- |
| `build-env.sh`                    | **The one place for compiler knobs** (CPU baseline, CRT, OpenMP, deployment target). |
| `package-macos.sh`                | `Parsek.app` + drag-to-install `.dmg`; ad-hoc or Developer ID signing, notarization. |
| `package-linux.sh`                | `.tar.gz` with `bin/`, desktop entry, icons, AppStream metadata, `install.sh`. |
| `package-windows.sh`              | `.zip` with the executables, licences and a README; optional Authenticode signing. |
| `smoke-test.sh`                   | Unpacks an artifact like a user would and runs `parsek-cli --version`.         |
| `third-party-licenses.py`         | Writes `THIRD-PARTY-LICENSES` from `cargo metadata` (no extra cargo plugin).   |
| `make-zip.py`                     | Deterministic zip writer used for the Windows artifact.                        |
| `lib.sh`                          | Shared shell helpers.                                                          |
| `icon/parsek.svg`, `icon/generate.py` | The app icon and its generator; `icon/png/` holds the generated PNGs.      |
| `macos/`                          | `Info.plist.in`, generated `Parsek.icns`.                                      |
| `linux/`                          | Desktop entry, AppStream metainfo, `install.sh`, `check-libs.sh` and the allowed-library lists. |
| `windows/`                        | Generated `parsek.ico`, the README shipped in the zip.                         |

Workflows live in `.github/workflows/`: `ci.yml` (checks), `build.yml` (reusable: build + package +
checksums + attestations), `nightly.yml` (every push to `develop`) and `release.yml` (`v*` tags).

## Artifacts

Every artifact is named `parsek-<version-label>-<target>.<ext>`, and a `SHA256SUMS` file covers all
of them. The version label is the workspace version for releases (`0.0.0`) and
`<version>-nightly.<UTC yyyymmdd>.<short sha>` for nightly builds.

| Target                        | Runner (GitHub-hosted) | Artifact  |
| ----------------------------- | ---------------------- | --------- |
| `aarch64-apple-darwin`        | `macos-15`             | `.dmg`    |
| `x86_64-apple-darwin`         | `macos-15-intel`       | `.dmg`    |
| `x86_64-unknown-linux-gnu`    | `ubuntu-22.04`         | `.tar.gz` |
| `aarch64-unknown-linux-gnu`   | `ubuntu-22.04-arm`     | `.tar.gz` |
| `x86_64-pc-windows-msvc`      | `windows-2025`         | `.zip`    |

Each target is built on a runner of its own architecture: llama.cpp and GPUI are compiled from
source, so nothing is cross-compiled. The runner labels are listed in the `matrix` of `build.yml`
(and checked against the toolchain host triple at the start of every job).

### Platform notes

- **macOS** needs macOS 15 or later (`LSMinimumSystemVersion`, and `MACOSX_DEPLOYMENT_TARGET=15.0`
  in `build-env.sh`). The disk image holds `Parsek.app`, an `/Applications` shortcut, the headless
  `Command Line Tool/parsek-cli`, the licences and a short README. The app bundle has a single
  executable, bundle identifier `io.github.koraytaylan.parsek`, and registers as an *alternate*
  handler for PDF and XLSX files, so dropping a file on the Dock icon offers Parsek without taking
  over the system default (the application must handle the open-file event for this to do
  anything; see the comment in `macos/Info.plist.in`).
- **Linux** artifacts are built on Ubuntu 22.04 so the binaries need the lowest glibc available on
  a supported image: **glibc 2.35 or newer** (Ubuntu 22.04+, Debian 12+, Fedora 36+, openSUSE
  Leap 15.6+). RHEL/Alma/Rocky 9 (glibc 2.34) are too old. The tarball has `bin/`, `share/`
  (desktop entry, hicolor icons from 16 px to 512 px plus a scalable SVG, AppStream metainfo),
  `install.sh` for a per-user install (`PREFIX=~/.local` by default, `--uninstall` to remove) and
  the licences. Running the GUI needs a Wayland or X11 session with a Vulkan driver.
  GitHub has announced that the Ubuntu 22.04 runner images stop being supported in April 2027;
  when that happens, change the two `ubuntu-22.04*` labels in `build.yml` (the minimum glibc then
  becomes that of the new image, 2.39 for Ubuntu 24.04) and update this section.
- **Windows** artifacts are a portable `.zip` (`parsek.exe`, `parsek-cli.exe`, licences, README).
  An installer (MSI/MSIX or similar) is future work and does not exist yet.
- **Windows on ARM** (`aarch64-pc-windows-msvc`) is not built. GitHub offers a hosted runner
  (`windows-11-arm`), but the C++ toolchain image there (LLVM for bindgen, CMake) and the GPUI
  Windows backend on ARM have not been validated for this project, and a target that nobody has
  built must not be advertised. Adding it is one new `matrix` entry in `build.yml` plus an
  `EXPECTED_ARTIFACTS` bump once a maintainer has built and run it.

## Third-party notices, checksums, provenance

`third-party-licenses.py` lists the crates that end up in the binaries (normal dependencies of
`parsek` and `parsek-cli` for the target, no proc-macros) with their licence expressions and texts,
and is bundled in every artifact together with `LICENSE-MIT` and `LICENSE-APACHE`.

Verify a download:

```sh
sha256sum --check --ignore-missing SHA256SUMS            # shasum -a 256 -c on macOS
gh attestation verify parsek-<label>-<target>.<ext> --repo koraytaylan/parsek
```

The attestations are SLSA build-provenance statements created by the `checksums` job of
`build.yml` (the only job holding `id-token: write` and `attestations: write`).

## Compiler flags: `build-env.sh`

Release binaries are built with `cargo build --release --locked -p parsek -p parsek-cli`, after
`packaging/build-env.sh <target>` has exported a small, per-target set of variables. Anything that
decides *which CPUs a binary runs on*, and how the C runtime is linked, goes there, and only there.
Today that means:

- **x86_64 (all platforms):** llama.cpp is compiled for the x86-64-v3 level (AVX2, FMA, F16C, BMI2:
  Intel Haswell 2013 or newer, AMD Excavator/Zen or newer) with AVX-512 pinned off, so a binary
  never depends on the build runner's CPU. On an older processor Parsek still starts and explains
  that the model runtime needs AVX2.
- **Windows:** the C runtime is linked statically into both Rust and llama.cpp
  (`-Ctarget-feature=+crt-static` together with `LLAMA_STATIC_CRT=1` and
  `CMAKE_MSVC_RUNTIME_LIBRARY=MultiThreaded`), so no Visual C++ redistributable is required.
- **aarch64 Linux:** llama.cpp targets plain ARMv8-A, the only portable level the build offers.
- **OpenMP** is not used anywhere; there is no `libgomp`/`vcomp` runtime dependency.

The rationale and the exact variable names are in `crates/parsek-llm/BUILD.md`.

Linux binaries are checked after packaging (`linux/check-libs.sh`): every *direct* shared-library
dependency must be listed in `linux/allowed-libs-gui.txt` or `linux/allowed-libs-cli.txt`, so a new
native dependency (an OpenMP runtime, for example) is a
deliberate decision rather than a surprise on a user's machine.

## Signing (all optional)

Without any secret every build succeeds: macOS bundles are ad-hoc signed, Windows executables are
unsigned. Configure the secrets below as repository (or environment) secrets to turn signing on;
nothing else changes.

| Secret                                                      | Used for                                                    |
| ----------------------------------------------------------- | ----------------------------------------------------------- |
| `MACOS_CERTIFICATE`                                         | Base64 of the "Developer ID Application" certificate (`.p12`). |
| `MACOS_CERTIFICATE_PASSWORD`                                | Password of that `.p12`.                                    |
| `MACOS_SIGNING_IDENTITY`                                    | Identity name, e.g. `Developer ID Application: Name (TEAMID)`. |
| `MACOS_NOTARY_KEY`, `MACOS_NOTARY_KEY_ID`, `MACOS_NOTARY_ISSUER` | App Store Connect API key (`.p8`, base64), key id, issuer id. Notarization and stapling run only when all three exist and the certificate secrets do. |
| `WINDOWS_CERTIFICATE`, `WINDOWS_CERTIFICATE_PASSWORD`       | Base64 of an Authenticode `.pfx` and its password; both executables are signed with `signtool` (SHA-256, RFC 3161 timestamp from `WINDOWS_SIGN_TIMESTAMP_URL`, default DigiCert). |

With a Developer ID identity the executables and the app are signed with the hardened runtime and
a secure timestamp, and the `.dmg` is signed too. The signing keychain and key files exist only for
the duration of the job and are removed afterwards.

## Running the scripts locally

```sh
cargo build --release --locked -p parsek -p parsek-cli
python3 packaging/third-party-licenses.py --out dist/meta/THIRD-PARTY-LICENSES

# macOS (on a Mac)
packaging/package-macos.sh --target aarch64-apple-darwin --version-label 0.0.0 \
  --gui target/release/parsek --cli target/release/parsek-cli \
  --licenses dist/meta/THIRD-PARTY-LICENSES --out dist
packaging/smoke-test.sh dist/parsek-0.0.0-aarch64-apple-darwin.dmg
```

`package-linux.sh` and `package-windows.sh` take the same arguments (`--gui` and `--cli` point at
`parsek.exe` and `parsek-cli.exe` on Windows); `package-linux.sh` runs `desktop-file-validate` and
`appstreamcli validate` when they are installed. The help text at the top of each script lists the
environment variables it understands.

## Regenerating the icon

`icon/parsek.svg` is the source of truth. `python3 packaging/icon/generate.py` (standard library
only) renders the PNG sizes, writes `macos/Parsek.icns` and `windows/parsek.ico` (PNG-compressed,
seven sizes), and the results are committed. The generator reads a deliberately small SVG subset
(flat-filled `rect`, `circle`, `polygon` in a 1024 x 1024 `viewBox`), so keep the mark within it.
