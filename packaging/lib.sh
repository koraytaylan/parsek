# shellcheck shell=bash
# Helpers shared by the packaging scripts and scripts/. Source it, do not run it.
#
# The scripts stay compatible with the bash 3.2 that ships with macOS and with
# Git Bash on the Windows runners: no associative arrays, no `mapfile`, no
# `${var,,}`.

pk_die() {
  printf 'error: %s\n' "$*" >&2
  exit 1
}

pk_log() {
  printf '==> %s\n' "$*" >&2
}

# Absolute path of the repository root (the directory above packaging/).
pk_repo_root() {
  (cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
}

# Workspace version, read from [workspace.package] in the root Cargo.toml so the
# packaging never hard-codes (or accidentally bumps) it.
pk_workspace_version() {
  local manifest
  manifest="$(pk_repo_root)/Cargo.toml"
  awk '
    /^\[/ { in_pkg = ($0 == "[workspace.package]"); next }
    in_pkg && /^version[[:space:]]*=/ {
      gsub(/^version[[:space:]]*=[[:space:]]*"/, ""); gsub(/".*$/, ""); print; exit
    }
  ' "$manifest"
}

# A working python3 (Windows runners may only expose `python`).
pk_python() {
  local candidate
  for candidate in python3 python; do
    if command -v "$candidate" >/dev/null 2>&1 && "$candidate" -c 'import sys; sys.exit(0 if sys.version_info[0] == 3 else 1)' >/dev/null 2>&1; then
      printf '%s\n' "$candidate"
      return 0
    fi
  done
  pk_die "python3 is required"
}

# Fail unless $1 is a readable regular file.
pk_require_file() {
  [ -f "$1" ] || pk_die "missing file: $1"
}

# Reject label/target values that would produce odd file names.
pk_check_token() {
  case "$2" in
    '' | *[!A-Za-z0-9._+-]*) pk_die "invalid $1: '$2' (allowed: A-Z a-z 0-9 . _ + -)" ;;
  esac
}

# SOURCE_DATE_EPOCH-aware UTC date, YYYY-MM-DD (BSD and GNU date differ).
pk_utc_date() {
  if [ -n "${SOURCE_DATE_EPOCH:-}" ]; then
    date -u -d "@${SOURCE_DATE_EPOCH}" +%Y-%m-%d 2>/dev/null || date -u -r "${SOURCE_DATE_EPOCH}" +%Y-%m-%d
  else
    date -u +%Y-%m-%d
  fi
}

# Print the SHA-256 of a file (sha256sum on Linux/Windows, shasum on macOS).
pk_sha256() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  else
    shasum -a 256 "$1" | awk '{print $1}'
  fi
}
