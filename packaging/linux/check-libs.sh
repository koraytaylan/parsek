#!/usr/bin/env bash
# Fail if a Linux binary depends on a shared library that is not on its allow-list.
#
#   packaging/linux/check-libs.sh <binary> <allow-list-file>
#
# Two checks, both printed so the CI log shows what the binary really links:
#  1. `ldd` must not report any "not found" (the build machine can resolve
#     everything, so a missing library is a packaging bug);
#  2. every DIRECT dependency (the ELF NEEDED entries) must match a glob in the
#     allow-list. Transitive libraries are the distribution's business; direct
#     ones are decisions this project makes.
set -euo pipefail

[ $# -eq 2 ] || { echo "usage: $0 <binary> <allow-list>" >&2; exit 2; }
binary="$1"
allow="$2"
[ -f "$binary" ] || { echo "error: no such binary: $binary" >&2; exit 1; }
[ -f "$allow" ] || { echo "error: no such allow-list: $allow" >&2; exit 1; }

echo "--- ldd $binary"
ldd_out="$(ldd "$binary" 2>&1 || true)"
printf '%s\n' "$ldd_out"
if printf '%s\n' "$ldd_out" | grep -q 'not found'; then
  echo "error: $binary has unresolved shared libraries (see 'not found' above)" >&2
  exit 1
fi

if command -v readelf >/dev/null 2>&1; then
  needed="$(readelf -d "$binary" | sed -n 's/.*(NEEDED).*\[\(.*\)\]/\1/p')"
else
  needed="$(objdump -p "$binary" | awk '$1 == "NEEDED" {print $2}')"
fi

echo "--- direct dependencies of $binary"
printf '%s\n' "$needed"

status=0
for lib in $needed; do
  ok=0
  while IFS= read -r pattern; do
    case "$pattern" in '' | '#'*) continue ;; esac
    # Intentional glob match of the soname against the pattern.
    # shellcheck disable=SC2254
    case "$lib" in $pattern) ok=1; break ;; esac
  done <"$allow"
  if [ "$ok" = 0 ]; then
    echo "error: unexpected shared library dependency: $lib (not in $allow)" >&2
    status=1
  fi
done
exit "$status"
