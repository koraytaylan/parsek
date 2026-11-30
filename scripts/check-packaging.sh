#!/usr/bin/env bash
# Static checks for packaging/ and scripts/: metadata validity and shell lint.
# Runs in CI (job "Packaging files") and is safe to run locally; tools that are
# not installed are skipped with a notice unless PARSEK_REQUIRE_VALIDATORS=1.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
. packaging/lib.sh

app_id="io.github.koraytaylan.parsek"
work="$(mktemp -d "${TMPDIR:-/tmp}/parsek-check.XXXXXX")"
trap 'rm -rf "$work"' EXIT

have() { command -v "$1" >/dev/null 2>&1; }
need() {
  if have "$1"; then
    return 0
  elif [ "${PARSEK_REQUIRE_VALIDATORS:-0}" = 1 ]; then
    pk_die "$1 is required (PARSEK_REQUIRE_VALIDATORS=1) but not installed"
  fi
  pk_log "skipping checks that need $1 (not installed)"
  return 1
}

version="$(pk_workspace_version)"
sed -e "s/@VERSION@/$version/g" -e "s/@DATE@/$(pk_utc_date)/g" \
  "packaging/linux/$app_id.metainfo.xml" >"$work/$app_id.metainfo.xml"

pk_log "AppStream metadata and desktop entry"
if need xmllint; then
  xmllint --noout "$work/$app_id.metainfo.xml"
fi
if need desktop-file-validate; then
  desktop-file-validate "packaging/linux/$app_id.desktop"
fi
if need appstreamcli; then
  appstreamcli validate --no-net "$work/$app_id.metainfo.xml"
fi

pk_log "Info.plist template"
if have plutil; then
  sed "s/@VERSION@/${version%%[-+]*}/g" packaging/macos/Info.plist.in >"$work/Info.plist"
  plutil -lint "$work/Info.plist"
elif have xmllint; then
  xmllint --noout packaging/macos/Info.plist.in
fi

pk_log "python scripts parse"
python3 -I -c 'import ast, sys
for path in sys.argv[1:]:
    ast.parse(open(path, encoding="utf-8").read(), path)' packaging/icon/generate.py packaging/third-party-licenses.py packaging/make-zip.py

pk_log "shell scripts"
scripts=()
while IFS= read -r file; do
  bash -n "$file"
  scripts+=("$file")
done < <(find scripts packaging .github/actions -name '*.sh' -type f | sort)
if need shellcheck; then
  shellcheck -x --source-path=SCRIPTDIR --shell=bash "${scripts[@]}"
fi
sh -n packaging/linux/install.sh
if need shellcheck; then
  shellcheck -x --shell=sh packaging/linux/install.sh
fi

pk_log "all packaging checks passed"
