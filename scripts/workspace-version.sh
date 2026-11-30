#!/usr/bin/env bash
# Print the workspace version from the root Cargo.toml (e.g. 0.0.0).
# Single source of truth for CI: nothing else hard-codes a version.
set -euo pipefail
. "$(dirname "$0")/../packaging/lib.sh"
version="$(pk_workspace_version)"
[ -n "$version" ] || pk_die "no version in [workspace.package] of Cargo.toml"
printf '%s\n' "$version"
