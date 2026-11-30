#!/usr/bin/env bash
# Print the CHANGELOG.md section of a released version (Keep a Changelog format).
#
#   scripts/release-notes.sh 0.0.0 [CHANGELOG.md]
#
# Looks for a heading "## [0.0.0]" (optionally followed by " - date") and prints
# everything up to the next "## " heading. Fails when the section is missing or
# empty, so a release cannot go out without notes.
set -euo pipefail

version="${1:?usage: $0 <version> [changelog]}"
changelog="${2:-$(dirname "$0")/../CHANGELOG.md}"
[ -f "$changelog" ] || { echo "error: $changelog not found" >&2; exit 1; }

notes="$(awk -v want="$version" '
  /^## / {
    if (found) exit
    heading = $0
    sub(/^## \[/, "", heading)
    sub(/\].*$/, "", heading)
    if (heading == want && $0 ~ /^## \[/) { found = 1; next }
  }
  found { print }
' "$changelog" | sed -e :a -e '/^[[:space:]]*$/{$d;N;ba' -e '}' | sed '/./,$!d')"

if [ -z "$notes" ]; then
  echo "error: CHANGELOG.md has no non-empty '## [$version]' section." >&2
  echo "       Move the Unreleased entries under a '## [$version] - YYYY-MM-DD' heading before tagging." >&2
  exit 1
fi
printf '%s\n' "$notes"
