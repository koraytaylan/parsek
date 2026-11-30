#!/usr/bin/env bash
# Build Parsek.app and a drag-to-install .dmg from already-built binaries.
#
#   packaging/package-macos.sh \
#     --target aarch64-apple-darwin --version-label 0.0.0 \
#     --gui target/release/parsek --cli target/release/parsek-cli \
#     --licenses dist/THIRD-PARTY-LICENSES --out dist
#
# Output: <out>/parsek-<version-label>-<target>.dmg
#
# Signing (all optional; the script never fails because secrets are absent):
#   default                         ad-hoc signature (`codesign -s -`), which is
#                                   enough for the app to launch on Apple silicon
#   MACOS_SIGNING_IDENTITY          a "Developer ID Application" identity available
#                                   in the keychain search list. Enables hardened
#                                   runtime + secure timestamp signing.
#   MACOS_KEYCHAIN                  optional keychain path to pass to codesign
#   MACOS_NOTARY_KEY_PATH,          App Store Connect API key (.p8 file path), key id
#   MACOS_NOTARY_KEY_ID,            and issuer id. With MACOS_SIGNING_IDENTITY also
#   MACOS_NOTARY_ISSUER             set, the dmg is notarized and stapled.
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

[ "$(uname -s)" = Darwin ] || pk_die "package-macos.sh must run on macOS"
version="$(pk_workspace_version)"
[ -n "$version" ] || pk_die "could not read the workspace version"
label="${label:-$version}"
pk_check_token "--target" "$target"
pk_check_token "--version-label" "$label"
[ -n "$out" ] || pk_die "--out is required"
pk_require_file "$gui"
pk_require_file "$cli"
pk_require_file "$licenses"
pk_require_file "$root/LICENSE-MIT"
pk_require_file "$root/LICENSE-APACHE"

# CFBundleShortVersionString must be dotted numbers: drop any pre-release part.
plist_version="${version%%[-+]*}"
name="parsek-${label}-${target}"
mkdir -p "$out"
out="$(cd "$out" && pwd)"
dmg="$out/$name.dmg"

work="$(mktemp -d "${TMPDIR:-/tmp}/parsek-macos.XXXXXX")"
trap 'rm -rf "$work"' EXIT
stage="$work/stage"
app="$stage/Parsek.app"

pk_log "assembling Parsek.app ($plist_version)"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources/Licenses" "$stage/Licenses" "$stage/Command Line Tool"
install -m 0755 "$gui" "$app/Contents/MacOS/parsek"
install -m 0644 "$root/packaging/macos/Parsek.icns" "$app/Contents/Resources/Parsek.icns"
sed "s/@VERSION@/$plist_version/g" "$root/packaging/macos/Info.plist.in" >"$app/Contents/Info.plist"
printf 'APPL????' >"$app/Contents/PkgInfo"
plutil -lint "$app/Contents/Info.plist" >/dev/null
for dest in "$app/Contents/Resources/Licenses" "$stage/Licenses"; do
  install -m 0644 "$root/LICENSE-MIT" "$root/LICENSE-APACHE" "$dest/"
  install -m 0644 "$licenses" "$dest/THIRD-PARTY-LICENSES"
done

# The CLI lives next to the app, not inside it: it is a separate tool that users
# put on their PATH, and a bundle should contain a single signed executable.
install -m 0755 "$cli" "$stage/Command Line Tool/parsek-cli"
cat >"$stage/README.txt" <<README
Parsek ${label} (${target})

Install:  drag Parsek.app onto the Applications shortcut in this window.
CLI:      "Command Line Tool/parsek-cli" is the headless front end. Copy it to a
          directory on your PATH, for example /usr/local/bin.
Licences: see the Licenses folder (MIT OR Apache-2.0, plus third-party notices).

Builds without a Developer ID signature are only ad-hoc signed. If macOS refuses
to open the app, Control-click it, choose Open, and confirm once; or run
    xattr -dr com.apple.quarantine /Applications/Parsek.app
Project: https://github.com/koraytaylan/parsek
README
ln -s /Applications "$stage/Applications"

keychain_args=()
if [ -n "${MACOS_KEYCHAIN:-}" ]; then
  keychain_args=(--keychain "$MACOS_KEYCHAIN")
fi

if [ -n "${MACOS_SIGNING_IDENTITY:-}" ]; then
  pk_log "signing with Developer ID identity (hardened runtime)"
  signer=(codesign --force --options runtime --timestamp --sign "$MACOS_SIGNING_IDENTITY" ${keychain_args[@]+"${keychain_args[@]}"})
  "${signer[@]}" "$stage/Command Line Tool/parsek-cli"
  "${signer[@]}" "$app/Contents/MacOS/parsek"
  "${signer[@]}" "$app"
  developer_id=1
else
  pk_log "signing ad-hoc (set MACOS_SIGNING_IDENTITY for Developer ID)"
  codesign --force --deep --sign - "$app"
  codesign --force --sign - "$stage/Command Line Tool/parsek-cli"
  developer_id=0
fi
codesign --verify --deep --strict --verbose=2 "$app"
codesign --verify --strict --verbose=2 "$stage/Command Line Tool/parsek-cli"

pk_log "creating $dmg"
rm -f "$dmg"
attempt=1
until hdiutil create -quiet -volname "Parsek" -srcfolder "$stage" -fs HFS+ -format UDZO -ov "$dmg"; do
  # hdiutil occasionally reports "Resource busy" on CI runners.
  [ "$attempt" -lt 3 ] || pk_die "hdiutil failed three times"
  attempt=$((attempt + 1))
  sleep 5
done

if [ "$developer_id" = 1 ]; then
  codesign --force --timestamp --sign "$MACOS_SIGNING_IDENTITY" ${keychain_args[@]+"${keychain_args[@]}"} "$dmg"
  if [ -n "${MACOS_NOTARY_KEY_PATH:-}" ] && [ -n "${MACOS_NOTARY_KEY_ID:-}" ] && [ -n "${MACOS_NOTARY_ISSUER:-}" ]; then
    pk_log "notarizing (this waits for Apple)"
    xcrun notarytool submit "$dmg" \
      --key "$MACOS_NOTARY_KEY_PATH" --key-id "$MACOS_NOTARY_KEY_ID" \
      --issuer "$MACOS_NOTARY_ISSUER" --wait --timeout 45m
    xcrun stapler staple "$dmg"
    xcrun stapler validate "$dmg"
  else
    pk_log "notarization skipped: MACOS_NOTARY_* not set"
  fi
fi

hdiutil verify -quiet "$dmg"
pk_log "wrote $dmg"
