#!/usr/bin/env bash
# Check that a release tag names the workspace version: tag == v<version>.
#
#   scripts/verify-release-tag.sh v0.0.0
#
# Prints the version on success. Today the only valid tag is therefore v0.0.0;
# bump [workspace.package] version in Cargo.toml first, then tag.
set -euo pipefail

tag="${1:?usage: $0 <tag>}"
version="$("$(dirname "$0")/workspace-version.sh")"

if [ "$tag" != "v$version" ]; then
  echo "error: tag '$tag' does not match the workspace version: expected 'v$version'." >&2
  echo "       Change [workspace.package] version in Cargo.toml (and CHANGELOG.md) first, or fix the tag." >&2
  exit 1
fi
printf '%s\n' "$version"
