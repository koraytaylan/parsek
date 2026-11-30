#!/usr/bin/env python3
"""Regenerate every raster icon asset from ``parsek.svg``.

Standard library only, so it runs unchanged on macOS, Linux and Windows.

    python3 packaging/icon/generate.py

Outputs (all committed, regenerate after editing the SVG):

* ``packaging/icon/png/parsek-<size>.png``  16 ... 1024 px, used by the Linux
  tarball and available to the GUI as a window icon
* ``packaging/macos/Parsek.icns``           written directly (PNG payloads)
* ``packaging/windows/parsek.ico``          PNG-compressed multi-size ICO

The SVG is parsed with a deliberately tiny subset reader: flat-filled
``rect`` (with ``rx``), ``circle`` and ``polygon`` elements in a 1024 x 1024
``viewBox``, painted in document order. That is all the mark needs, and it
keeps the SVG the single source of truth without an external rasteriser.
The master is rendered once at 1024 px (exact horizontal coverage, 4
vertical sub-samples per row) and every smaller size is an area-average
downscale of it in premultiplied space, so edges stay anti-aliased and the
output is byte-for-byte reproducible.
"""

from __future__ import annotations

import itertools
import math
import struct
import sys
import xml.etree.ElementTree as ET
import zlib
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
SVG_PATH = HERE / "parsek.svg"
PNG_DIR = HERE / "png"
ICNS_PATH = ROOT / "packaging" / "macos" / "Parsek.icns"
ICO_PATH = ROOT / "packaging" / "windows" / "parsek.ico"

MASTER = 1024
VSAMPLES = 4
PNG_SIZES = (16, 24, 32, 48, 64, 128, 256, 512, 1024)
ICO_SIZES = (16, 24, 32, 48, 64, 128, 256)
# (icns type code, pixel size). Every entry is a PNG payload, which macOS 10.7+
# reads; ic11..ic14 are the @2x variants of 16, 32, 128 and 256 px.
ICNS_ENTRIES = (
    (b"icp4", 16),
    (b"icp5", 32),
    (b"ic07", 128),
    (b"ic08", 256),
    (b"ic09", 512),
    (b"ic10", 1024),
    (b"ic11", 32),
    (b"ic12", 64),
    (b"ic13", 256),
    (b"ic14", 512),
)


# --------------------------------------------------------------------------
# SVG subset
# --------------------------------------------------------------------------


class Shape:
    """A flat-filled primitive that can report its horizontal extent per scanline."""

    def __init__(self, rgba: tuple[float, float, float, float]) -> None:
        self.rgba = rgba

    def bbox(self) -> tuple[float, float, float, float]:
        raise NotImplementedError

    def spans(self, y: float) -> list[tuple[float, float]]:
        raise NotImplementedError


class Rect(Shape):
    def __init__(self, x, y, w, h, rx, rgba) -> None:
        super().__init__(rgba)
        self.x0, self.y0, self.x1, self.y1 = x, y, x + w, y + h
        self.rx = min(rx, w / 2, h / 2)

    def bbox(self):
        return self.x0, self.y0, self.x1, self.y1

    def spans(self, y):
        if not self.y0 <= y < self.y1:
            return []
        r = self.rx
        inset = 0.0
        if r > 0:
            dy = max(r - (y - self.y0), (y - self.y1) + r, 0.0)
            inset = r - math.sqrt(max(r * r - dy * dy, 0.0))
        return [(self.x0 + inset, self.x1 - inset)]


class Circle(Shape):
    def __init__(self, cx, cy, r, rgba) -> None:
        super().__init__(rgba)
        self.cx, self.cy, self.r = cx, cy, r

    def bbox(self):
        return self.cx - self.r, self.cy - self.r, self.cx + self.r, self.cy + self.r

    def spans(self, y):
        dy = y - self.cy
        if abs(dy) >= self.r:
            return []
        half = math.sqrt(self.r * self.r - dy * dy)
        return [(self.cx - half, self.cx + half)]


class Polygon(Shape):
    def __init__(self, points, rgba) -> None:
        super().__init__(rgba)
        self.points = points

    def bbox(self):
        xs = [p[0] for p in self.points]
        ys = [p[1] for p in self.points]
        return min(xs), min(ys), max(xs), max(ys)

    def spans(self, y):
        crossings = []
        pts = self.points
        for (ax, ay), (bx, by) in zip(pts, pts[1:] + pts[:1]):
            if (ay <= y < by) or (by <= y < ay):
                crossings.append(ax + (y - ay) * (bx - ax) / (by - ay))
        crossings.sort()
        return list(zip(crossings[0::2], crossings[1::2]))


def parse_color(value: str) -> tuple[float, float, float]:
    if not (value.startswith("#") and len(value) == 7):
        raise ValueError(f"unsupported fill {value!r}; use #rrggbb")
    return tuple(int(value[i : i + 2], 16) / 255 for i in (1, 3, 5))  # type: ignore[return-value]


def load_svg(path: Path) -> list[Shape]:
    root = ET.parse(path).getroot()
    if root.get("viewBox") != f"0 0 {MASTER} {MASTER}":
        raise ValueError(f"{path.name}: viewBox must be '0 0 {MASTER} {MASTER}'")
    shapes: list[Shape] = []
    for el in root:
        tag = el.tag.rpartition("}")[2]
        if tag in ("title", "desc"):
            continue
        a = el.attrib
        r, g, b = parse_color(a["fill"])
        rgba = (r, g, b, float(a.get("opacity", "1")))
        if tag == "rect":
            shapes.append(
                Rect(*(float(a[k]) for k in ("x", "y", "width", "height")), float(a.get("rx", "0")), rgba)
            )
        elif tag == "circle":
            shapes.append(Circle(float(a["cx"]), float(a["cy"]), float(a["r"]), rgba))
        elif tag == "polygon":
            nums = [float(n) for n in a["points"].replace(",", " ").split()]
            shapes.append(Polygon(list(zip(nums[0::2], nums[1::2])), rgba))
        else:
            raise ValueError(f"unsupported SVG element <{tag}>")
    return shapes


# --------------------------------------------------------------------------
# Rasteriser
# --------------------------------------------------------------------------


def render_master(shapes: list[Shape]) -> list[list[float]]:
    """Return rows of premultiplied RGBA floats (flat lists of 4 * MASTER)."""
    rows = [[0.0] * (4 * MASTER) for _ in range(MASTER)]
    for shape in shapes:
        r, g, b, alpha = shape.rgba
        bx0, by0, bx1, by1 = shape.bbox()
        px0 = max(int(math.floor(bx0)), 0)
        px1 = min(int(math.ceil(bx1)), MASTER)
        for y in range(max(int(math.floor(by0)), 0), min(int(math.ceil(by1)), MASTER)):
            width = px1 - px0 + 1
            diff = [0.0] * (width + 1)
            edge = [0.0] * width
            for k in range(VSAMPLES):
                sample_y = y + (k + 0.5) / VSAMPLES
                for s0, s1 in shape.spans(sample_y):
                    s0, s1 = max(s0, px0) - px0, min(s1, px1) - px0
                    if s1 <= s0:
                        continue
                    i0, i1 = int(s0), int(s1)
                    if i0 == i1:
                        edge[i0] += (s1 - s0) / VSAMPLES
                        continue
                    edge[i0] += (i0 + 1 - s0) / VSAMPLES
                    edge[i1] += (s1 - i1) / VSAMPLES
                    diff[i0 + 1] += 1 / VSAMPLES
                    diff[i1] -= 1 / VSAMPLES
            cov = [d + e for d, e in zip(itertools.accumulate(diff), edge)]
            row = rows[y]
            for i, c in enumerate(cov[: px1 - px0]):
                if c <= 1e-9:
                    continue
                a = min(c, 1.0) * alpha
                o = 4 * (px0 + i)
                inv = 1.0 - a
                row[o] = r * a + row[o] * inv
                row[o + 1] = g * a + row[o + 1] * inv
                row[o + 2] = b * a + row[o + 2] * inv
                row[o + 3] = a + row[o + 3] * inv
    return rows


def _weights(size: int) -> list[list[tuple[int, float]]]:
    """Area-average weights mapping MASTER source pixels onto `size` targets."""
    scale = MASTER / size
    table = []
    for i in range(size):
        lo, hi = i * scale, (i + 1) * scale
        entries = []
        for j in range(int(lo), min(int(math.ceil(hi)), MASTER)):
            overlap = min(hi, j + 1) - max(lo, j)
            if overlap > 1e-12:
                entries.append((j, overlap / scale))
        table.append(entries)
    return table


def downscale(rows: list[list[float]], size: int) -> list[list[float]]:
    if size == MASTER:
        return rows
    weights = _weights(size)
    # Horizontal pass: every master row becomes `size` pixels wide.
    narrow = []
    for row in rows:
        line = [0.0] * (4 * size)
        for x, entries in enumerate(weights):
            for j, w in entries:
                for c in range(4):
                    line[4 * x + c] += row[4 * j + c] * w
        narrow.append(line)
    # Vertical pass.
    out = []
    for entries in weights:
        line = [0.0] * (4 * size)
        for j, w in entries:
            src = narrow[j]
            for k in range(4 * size):
                line[k] += src[k] * w
        out.append(line)
    return out


def encode_png(rows: list[list[float]]) -> bytes:
    """Encode premultiplied float rows as a straight-alpha 8-bit RGBA PNG."""
    height, width = len(rows), len(rows[0]) // 4
    raw = bytearray()
    for row in rows:
        raw.append(0)
        for x in range(width):
            r, g, b, a = row[4 * x : 4 * x + 4]
            if a <= 1e-9:
                raw += b"\x00\x00\x00\x00"
                continue
            raw += bytes(
                min(255, max(0, round(255 * v / a))) for v in (r, g, b)
            ) + bytes((min(255, round(255 * a)),))

    def chunk(kind: bytes, data: bytes) -> bytes:
        body = kind + data
        return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body))

    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0))
        + chunk(b"IDAT", zlib.compress(bytes(raw), 9))
        + chunk(b"IEND", b"")
    )


# --------------------------------------------------------------------------
# Containers
# --------------------------------------------------------------------------


def build_icns(pngs: dict[int, bytes]) -> bytes:
    body = b"".join(
        code + struct.pack(">I", 8 + len(pngs[size])) + pngs[size] for code, size in ICNS_ENTRIES
    )
    return b"icns" + struct.pack(">I", 8 + len(body)) + body


def build_ico(pngs: dict[int, bytes]) -> bytes:
    sizes = ICO_SIZES
    header = struct.pack("<HHH", 0, 1, len(sizes))
    offset = len(header) + 16 * len(sizes)
    directory, payload = b"", b""
    for size in sizes:
        data = pngs[size]
        dim = 0 if size >= 256 else size  # 0 encodes 256
        directory += struct.pack("<BBBBHHII", dim, dim, 0, 0, 1, 32, len(data), offset)
        payload += data
        offset += len(data)
    return header + directory + payload


def main() -> int:
    shapes = load_svg(SVG_PATH)
    master = render_master(shapes)
    needed = set(PNG_SIZES) | {s for _, s in ICNS_ENTRIES} | set(ICO_SIZES)
    pngs = {size: encode_png(downscale(master, size)) for size in sorted(needed)}

    PNG_DIR.mkdir(parents=True, exist_ok=True)
    for size in PNG_SIZES:
        (PNG_DIR / f"parsek-{size}.png").write_bytes(pngs[size])
    ICNS_PATH.parent.mkdir(parents=True, exist_ok=True)
    ICNS_PATH.write_bytes(build_icns(pngs))
    ICO_PATH.parent.mkdir(parents=True, exist_ok=True)
    ICO_PATH.write_bytes(build_ico(pngs))
    for path in sorted(PNG_DIR.glob("*.png")) + [ICNS_PATH, ICO_PATH]:
        print(f"wrote {path.relative_to(ROOT)} ({path.stat().st_size} bytes)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
