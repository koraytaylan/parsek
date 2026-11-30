#!/bin/sh
# Per-user installer for the Parsek tarball. No root needed.
#
#   ./install.sh              install into ~/.local (or $PREFIX)
#   ./install.sh --uninstall  remove what a previous run installed
#
# Installs bin/parsek, bin/parsek-cli, the desktop entry, the icons and the
# AppStream metadata under $PREFIX. Make sure $PREFIX/bin is on your PATH to run
# `parsek-cli` from a terminal; the desktop entry uses the absolute path.
set -eu

here="$(cd "$(dirname "$0")" && pwd)"
prefix="${PREFIX:-$HOME/.local}"
app_id="io.github.koraytaylan.parsek"

uninstall() {
  rm -f "$prefix/bin/parsek" "$prefix/bin/parsek-cli"
  rm -f "$prefix/share/applications/$app_id.desktop"
  rm -f "$prefix/share/metainfo/$app_id.metainfo.xml"
  rm -f "$prefix"/share/icons/hicolor/*/apps/"$app_id".png
  rm -f "$prefix/share/icons/hicolor/scalable/apps/$app_id.svg"
  refresh_caches
  echo "Parsek removed from $prefix"
}

refresh_caches() {
  if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$prefix/share/applications" >/dev/null 2>&1 || true
  fi
  if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -q -t -f "$prefix/share/icons/hicolor" >/dev/null 2>&1 || true
  fi
}

case "${1:-}" in
  --uninstall)
    uninstall
    exit 0
    ;;
  '') ;;
  *)
    echo "usage: $0 [--uninstall]" >&2
    exit 2
    ;;
esac

[ -x "$here/bin/parsek" ] || { echo "error: run this script from the extracted tarball" >&2; exit 1; }

mkdir -p "$prefix/bin" "$prefix/share"
install -m 0755 "$here/bin/parsek" "$here/bin/parsek-cli" "$prefix/bin/"
(cd "$here/share" && find . -type f) | while IFS= read -r file; do
  mkdir -p "$prefix/share/$(dirname "$file")"
  install -m 0644 "$here/share/$file" "$prefix/share/$file"
done

# Point the menu entry at the installed binary so it works even when
# $prefix/bin is not on the desktop session's PATH.
desktop="$prefix/share/applications/$app_id.desktop"
tmp="$desktop.tmp"
sed "s|^Exec=parsek|Exec=$prefix/bin/parsek|" "$desktop" >"$tmp"
mv "$tmp" "$desktop"

refresh_caches
echo "Parsek installed into $prefix"
case ":${PATH:-}:" in
  *":$prefix/bin:"*) ;;
  *) echo "Note: $prefix/bin is not on your PATH; add it to run parsek-cli from a terminal." ;;
esac
