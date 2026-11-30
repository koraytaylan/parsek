#!/usr/bin/env bash
# THE one place that decides how release binaries are compiled.
#
#   packaging/build-env.sh <target-triple> >> "$GITHUB_ENV"     # CI (build.yml)
#   set -a; eval "$(packaging/build-env.sh <target-triple>)"; set +a   # local
#
# It prints KEY=VALUE lines, one per variable, to be exported before
# `cargo build --release --locked`. With nothing added below the build is a
# plain `cargo build --release --locked`.
#
# What is decided here, and why (crates/parsek-llm/BUILD.md has the analysis):
#   * x86_64: llama.cpp is compiled for the x86-64-v3 level (AVX2, FMA, F16C,
#     BMI2; Intel Haswell 2013+, AMD Excavator/Zen+). The options are pinned
#     explicitly because ggml's defaults silently change with the build
#     environment (cross-compilation, SOURCE_DATE_EPOCH), and AVX-512 is pinned
#     off so a binary never depends on the runner's CPU. Rust code stays at the
#     baseline. On older processors Parsek starts and reports that the model
#     runtime needs AVX2 instead of crashing.
#   * Windows: the C runtime is linked statically into both Rust and llama.cpp
#     so the artifacts run without the Visual C++ redistributable. The three
#     settings must always change together.
#   * OpenMP is not used on any platform (parsek-llm disables it), so there is
#     no libgomp/vcomp runtime dependency.
set -euo pipefail

target="${1:-}"
[ -n "$target" ] || { echo "usage: $0 <target-triple>" >&2; exit 2; }

emit() { printf '%s=%s\n' "$1" "$2"; }

# Fixed requirements ----------------------------------------------------------
case "$target" in
  *-apple-darwin)
    # Matches LSMinimumSystemVersion in packaging/macos/Info.plist.in. cc and
    # cmake both honour it, so llama.cpp and GPUI target the same floor.
    emit MACOSX_DEPLOYMENT_TARGET 15.0
    ;;
esac

# Portability knobs -----------------------------------------------------------
x86_64_baseline() {
  local option
  for option in SSE42 AVX AVX2 FMA F16C BMI2; do emit "GGML_$option" ON; done
  for option in AVX512 AVX512_VBMI AVX512_VNNI AVX512_BF16 AVX_VNNI; do emit "GGML_$option" OFF; done
}

case "$target" in
  x86_64-unknown-linux-gnu | x86_64-apple-darwin)
    x86_64_baseline
    ;;
  x86_64-pc-windows-msvc)
    x86_64_baseline
    emit RUSTFLAGS -Ctarget-feature=+crt-static
    emit LLAMA_STATIC_CRT 1
    # LLAMA_STATIC_CRT alone leaves CMake on /MD (policy CMP0091 selects the
    # runtime from this variable, which the sys crate forwards to CMake).
    emit CMAKE_MSVC_RUNTIME_LIBRARY MultiThreaded
    ;;
  aarch64-unknown-linux-gnu | aarch64-apple-darwin) ;;
  *) echo "error: unsupported target: $target" >&2; exit 1 ;;
esac
