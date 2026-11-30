#!/usr/bin/env bash
# Assemble the Linux tarball from already-built binaries.
#
#   packaging/package-linux.sh \
#     --target x86_64-unknown-linux-gnu --version-label 0.0.0 \
#     --gui target/release/parsek --cli target/release/parsek-cli \
#     --licenses dist/THIRD-PARTY-LICENSES --out dist
#
# Output: <out>/parsek-<version-label>-<target>.tar.gz containing one top-level
# directory with bin/, share/ (desktop entry, icons, AppStream metadata),
# licences, README.txt and a per-user install.sh.
#
# desktop-file-validate and appstreamcli are run when installed. Set
# PARSEK_REQUIRE_VALIDATORS=1 (CI does) to fail when they are missing.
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

app_id="io.github.koraytaylan.parsek"
lin="$root/packaging/linux"
png="$root/packaging/icon/png"
name="parsek-${label}-${target}"
mkdir -p "$out"
out="$(cd "$out" && pwd)"

work="$(mktemp -d "${TMPDIR:-/tmp}/parsek-linux.XXXXXX")"
trap 'rm -rf "$work"' EXIT
stage="$work/$name"

pk_log "staging $name"
mkdir -p "$stage/bin" "$stage/share/applications" "$stage/share/metainfo" "$stage/share/icons/hicolor/scalable/apps"
install -m 0755 "$gui" "$stage/bin/parsek"
install -m 0755 "$cli" "$stage/bin/parsek-cli"
install -m 0644 "$lin/$app_id.desktop" "$stage/share/applications/$app_id.desktop"
# The release date and version are the only moving parts of the metadata.
sed -e "s/@VERSION@/$version/g" -e "s/@DATE@/$(pk_utc_date)/g" \
  "$lin/$app_id.metainfo.xml" >"$stage/share/metainfo/$app_id.metainfo.xml"
for size in 16 24 32 48 64 128 256 512; do
  mkdir -p "$stage/share/icons/hicolor/${size}x${size}/apps"
  install -m 0644 "$png/parsek-$size.png" "$stage/share/icons/hicolor/${size}x${size}/apps/$app_id.png"
done
install -m 0644 "$root/packaging/icon/parsek.svg" "$stage/share/icons/hicolor/scalable/apps/$app_id.svg"
install -m 0755 "$lin/install.sh" "$stage/install.sh"
install -m 0644 "$lin/README.txt" "$stage/README.txt"
install -m 0644 "$root/LICENSE-MIT" "$root/LICENSE-APACHE" "$stage/"
install -m 0644 "$licenses" "$stage/THIRD-PARTY-LICENSES"

pk_log "validating metadata"
validate() {
  # validate <tool> <args...>: run when available, otherwise warn or fail.
  if command -v "$1" >/dev/null 2>&1; then
    "$@"
  elif [ "${PARSEK_REQUIRE_VALIDATORS:-0}" = 1 ]; then
    pk_die "$1 is required (PARSEK_REQUIRE_VALIDATORS=1) but not installed"
  else
    pk_log "skipping $1 (not installed)"
  fi
}
if command -v xmllint >/dev/null 2>&1; then
  xmllint --noout "$stage/share/metainfo/$app_id.metainfo.xml"
fi
validate desktop-file-validate "$stage/share/applications/$app_id.desktop"
validate appstreamcli validate --no-net "$stage/share/metainfo/$app_id.metainfo.xml"

pk_log "creating $out/$name.tar.gz"
rm -f "$out/$name.tar.gz"
(
  cd "$work"
  if tar --version 2>/dev/null | grep -q 'GNU tar'; then
    # Reproducible: sorted entries, fixed owner, mtime from SOURCE_DATE_EPOCH.
    tar --sort=name --owner=0 --group=0 --numeric-owner \
      --mtime="@${SOURCE_DATE_EPOCH:-$(date +%s)}" -cf - "$name"
  else
    tar --uid 0 --gid 0 --numeric-owner -cf - "$name"
  fi
) | gzip -9n >"$out/$name.tar.gz"
pk_log "wrote $out/$name.tar.gz"
