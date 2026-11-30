#!/usr/bin/env python3
"""Zip a directory (with the directory itself as the top-level folder).

    python3 packaging/make-zip.py <source-dir> <output.zip>

Used for the Windows artifact so packaging needs nothing beyond Python (no
`zip` on Windows runners, and Compress-Archive is neither deterministic nor
consistent between PowerShell versions). Entries are sorted, use forward
slashes, and carry the timestamp from SOURCE_DATE_EPOCH when set (else the
current time), so rebuilding the same inputs gives the same archive.
"""

from __future__ import annotations

import os
import sys
import time
import zipfile
from pathlib import Path


def main(argv: list[str]) -> int:
    if len(argv) != 3:
        print(__doc__, file=sys.stderr)
        return 2
    source, output = Path(argv[1]).resolve(), Path(argv[2])
    if not source.is_dir():
        print(f"error: not a directory: {source}", file=sys.stderr)
        return 1
    stamp = time.gmtime(int(os.environ.get("SOURCE_DATE_EPOCH", time.time())))
    date_time = max(stamp[:6], (1980, 1, 1, 0, 0, 0))
    files = sorted(p for p in source.rglob("*") if p.is_file())
    output.parent.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(output, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as archive:
        for path in files:
            name = f"{source.name}/{path.relative_to(source).as_posix()}"
            info = zipfile.ZipInfo(name, date_time)
            info.compress_type = zipfile.ZIP_DEFLATED
            info.external_attr = (0o755 if path.suffix == ".exe" else 0o644) << 16
            archive.writestr(info, path.read_bytes(), compresslevel=9)
    print(f"wrote {output} ({len(files)} files)", file=sys.stderr)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
