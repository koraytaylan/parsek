#!/usr/bin/env bash
# Post-package smoke test: unpack a release artifact exactly as a user would and
# run the CLI from it.
#
#   packaging/smoke-test.sh <artifact.dmg|artifact.tar.gz|artifact.zip>
#
# * `parsek-cli --version` must exit 0 and print the workspace version.
# * macOS: the app bundle must pass `codesign --verify` and its Info.plist
#   must carry the expected identifier and minimum system version.
# * Linux: both binaries must pass packaging/linux/check-libs.sh, so a stray
#   native dependency is caught here and not by a user.
# * The GUI is never started: CI runners have no display.
set -euo pipefail

. "$(dirname "$0")/lib.sh"

[ $# -eq 1 ] || pk_die "usage: $0 <artifact>"
artifact="$1"
pk_require_file "$artifact"
root="$(pk_repo_root)"
version="$(pk_workspace_version)"

work="$(mktemp -d "${TMPDIR:-/tmp}/parsek-smoke.XXXXXX")"
mountpoint=""
cleanup() {
  if [ -n "$mountpoint" ]; then
    hdiutil detach -quiet "$mountpoint" 2>/dev/null || hdiutil detach -quiet -force "$mountpoint" 2>/dev/null || true
  fi
  rm -rf "$work"
}
trap cleanup EXIT

run_cli() {
  local output
  output="$("$1" --version)" || pk_die "$1 --version failed"
  printf '%s\n' "$output"
  case "$output" in
    *"$version"*) ;;
    *) pk_die "'$1 --version' did not print the workspace version $version" ;;
  esac
}

case "$artifact" in
  *.dmg)
    mountpoint="$work/mnt"
    mkdir -p "$mountpoint"
    hdiutil attach -quiet -nobrowse -readonly -mountpoint "$mountpoint" "$artifact"
    app="$mountpoint/Parsek.app"
    [ -d "$app" ] || pk_die "Parsek.app missing from the dmg"
    [ -L "$mountpoint/Applications" ] || pk_die "Applications symlink missing from the dmg"
    [ -x "$app/Contents/MacOS/parsek" ] || pk_die "app executable missing"
    codesign --verify --deep --strict "$app"
    plist="$app/Contents/Info.plist"
    [ "$(plutil -extract CFBundleIdentifier raw "$plist")" = io.github.koraytaylan.parsek ] || pk_die "wrong bundle identifier"
    [ "$(plutil -extract LSMinimumSystemVersion raw "$plist")" = 15.0 ] || pk_die "wrong LSMinimumSystemVersion"
    for f in LICENSE-MIT LICENSE-APACHE THIRD-PARTY-LICENSES; do
      [ -s "$mountpoint/Licenses/$f" ] || pk_die "Licenses/$f missing from the dmg"
    done
    run_cli "$mountpoint/Command Line Tool/parsek-cli"
    ;;
  *.tar.gz)
    tar -xzf "$artifact" -C "$work"
    dir="$(find "$work" -mindepth 1 -maxdepth 1 -type d | head -n 1)"
    for f in parsek parsek-cli; do
      [ -x "$dir/bin/$f" ] || pk_die "bin/$f missing from the tarball"
    done
    for f in LICENSE-MIT LICENSE-APACHE THIRD-PARTY-LICENSES install.sh README.txt; do
      [ -s "$dir/$f" ] || pk_die "$f missing from the tarball"
    done
    run_cli "$dir/bin/parsek-cli"
    "$root/packaging/linux/check-libs.sh" "$dir/bin/parsek-cli" "$root/packaging/linux/allowed-libs-cli.txt"
    "$root/packaging/linux/check-libs.sh" "$dir/bin/parsek" "$root/packaging/linux/allowed-libs-gui.txt"
    ;;
  *.zip)
    "$(pk_python)" -I -c 'import sys, zipfile; zipfile.ZipFile(sys.argv[1]).extractall(sys.argv[2])' "$artifact" "$work"
    dir="$(find "$work" -mindepth 1 -maxdepth 1 -type d | head -n 1)"
    [ -f "$dir/parsek.exe" ] || pk_die "parsek.exe missing from the zip"
    # zipfile does not restore mode bits; a no-op on Windows, needed for dry runs elsewhere.
    chmod +x "$dir"/*.exe 2>/dev/null || true
    for f in LICENSE-MIT LICENSE-APACHE THIRD-PARTY-LICENSES README.txt; do
      [ -s "$dir/$f" ] || pk_die "$f missing from the zip"
    done
    run_cli "$dir/parsek-cli.exe"
    ;;
  *) pk_die "unsupported artifact type: $artifact" ;;
esac

pk_log "smoke test passed: $(basename "$artifact")"
