#!/usr/bin/env bash
# Run the checks CI runs, with the same commands and flags. Run it before every push.
#
#   scripts/check.sh              everything below
#   scripts/check.sh --skip-deny  without the dependency audit (cargo-deny not installed)
#
# 1. cargo fmt --all --check
# 2. cargo clippy --workspace --all-targets --locked -- -D warnings
# 3. cargo test --workspace --locked
# 4. RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked
# 5. cargo-deny check (advisories, licences, bans, sources; see deny.toml)
# 6. scripts/check-packaging.sh (metadata, plist, shell lint; tools that are
#    not installed are skipped, CI installs them all)
#
# Keep this file and .github/workflows/ci.yml in step: a change to one is a
# change to the other.
set -euo pipefail

cd "$(dirname "$0")/.."

skip_deny=0
case "${1:-}" in
  '') ;;
  --skip-deny) skip_deny=1 ;;
  *)
    echo "usage: $0 [--skip-deny]" >&2
    exit 2
    ;;
esac

export CARGO_TERM_COLOR="${CARGO_TERM_COLOR:-always}"

step() { printf '\n==> %s\n' "$*"; }

step "cargo fmt --all --check"
cargo fmt --all --check

step "cargo clippy"
cargo clippy --workspace --all-targets --locked -- -D warnings

step "cargo test"
cargo test --workspace --locked

step "cargo doc"
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked

if [ "$skip_deny" = 1 ]; then
  step "cargo-deny: skipped (--skip-deny)"
elif command -v cargo-deny >/dev/null 2>&1; then
  step "cargo-deny check"
  cargo-deny --locked check --show-stats
else
  echo "error: cargo-deny is not installed (CI runs it). Install it, or pass --skip-deny:" >&2
  echo "       https://github.com/EmbarkStudios/cargo-deny/releases" >&2
  exit 1
fi

step "packaging and workflow files"
scripts/check-packaging.sh

printf '\nAll checks passed.\n'
