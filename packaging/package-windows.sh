#!/usr/bin/env bash
# Assemble the Windows zip from already-built binaries. Runs in Git Bash on the
# Windows runners (and anywhere else, for dry runs: it only copies and zips).
#
#   packaging/package-windows.sh \
#     --target x86_64-pc-windows-msvc --version-label 0.0.0 \
#     --gui target/release/parsek.exe --cli target/release/parsek-cli.exe \
#     --licenses dist/THIRD-PARTY-LICENSES --out dist
#
# Output: <out>/parsek-<version-label>-<target>.zip
#
# Optional Authenticode signing, inactive unless both variables are set:
#   WINDOWS_SIGN_PFX_PATH        path to a .pfx code-signing certificate
#   WINDOWS_SIGN_PFX_PASSWORD    its password
#   WINDOWS_SIGN_TIMESTAMP_URL   RFC 3161 server (default http://timestamp.digicert.com)
set -euo pipefail

. "$(dirname "$0")/lib.sh"

root="$(pk_repo_root)"
target="" label="" gui="" cli="" licenses="" out=""

while [ $# -gt 0 ]; do
  case "$1" in
    --target) target="$2"; shift 2 ;;
    --version-label) label="$2"; shift 2 ;;
    --gui) gui="$2"; shift 2 ;;
    --cli) cli="$2"; shift 2 ;;
    --licenses) licenses="$2"; shift 2 ;;
    --out) out="$2"; shift 2 ;;
    -h | --help) sed -n '2,/^set -euo/p' "$0" | sed '$d; s/^# \{0,1\}//'; exit 0 ;;
    *) pk_die "unknown argument: $1" ;;
  esac
done

version="$(pk_workspace_version)"
[ -n "$version" ] || pk_die "could not read the workspace version"
label="${label:-$version}"
pk_check_token "--target" "$target"
pk_check_token "--version-label" "$label"
[ -n "$out" ] || pk_die "--out is required"
pk_require_file "$gui"
pk_require_file "$cli"
pk_require_file "$licenses"

name="parsek-${label}-${target}"
python="$(pk_python)"
mkdir -p "$out"
out="$(cd "$out" && pwd)"

work="$(mktemp -d "${TMPDIR:-/tmp}/parsek-windows.XXXXXX")"
trap 'rm -rf "$work"' EXIT
stage="$work/$name"

pk_log "staging $name"
mkdir -p "$stage"
install -m 0755 "$gui" "$stage/parsek.exe"
install -m 0755 "$cli" "$stage/parsek-cli.exe"
install -m 0644 "$root/LICENSE-MIT" "$root/LICENSE-APACHE" "$stage/"
install -m 0644 "$licenses" "$stage/THIRD-PARTY-LICENSES"
install -m 0644 "$root/packaging/windows/README.txt" "$stage/README.txt"

if [ -n "${WINDOWS_SIGN_PFX_PATH:-}" ] && [ -n "${WINDOWS_SIGN_PFX_PASSWORD:-}" ]; then
  pk_log "Authenticode signing"
  signtool=""
  for candidate in "/c/Program Files (x86)/Windows Kits/10/bin/"*/x64/signtool.exe; do
    [ -f "$candidate" ] && signtool="$candidate" # the glob sorts ascending: keep the newest
  done
  [ -n "$signtool" ] || pk_die "signtool.exe not found (Windows SDK)"
  for exe in "$stage/parsek.exe" "$stage/parsek-cli.exe"; do
    "$signtool" sign /fd sha256 /f "$WINDOWS_SIGN_PFX_PATH" /p "$WINDOWS_SIGN_PFX_PASSWORD" \
      /tr "${WINDOWS_SIGN_TIMESTAMP_URL:-http://timestamp.digicert.com}" /td sha256 "$exe"
    "$signtool" verify /pa "$exe"
  done
else
  pk_log "signing skipped (WINDOWS_SIGN_PFX_PATH / WINDOWS_SIGN_PFX_PASSWORD not set)"
fi

rm -f "$out/$name.zip"
"$python" "$root/packaging/make-zip.py" "$stage" "$out/$name.zip"
