"""icon.svg -> icon.ico. Needs resvg-py and Pillow: python crates/radar-app/icons/make_ico.py"""
import io
import struct
from pathlib import Path

import resvg_py
from PIL import Image

HERE = Path(__file__).parent
# A sharp taskbar size goes first: some readers take only the first entry.
SIZES = [48, 16, 20, 24, 32, 40, 64, 128, 256]

svg = (HERE / "icon.svg").read_text(encoding="utf8")
pngs = [bytes(resvg_py.svg_to_bytes(svg_string=svg, width=s, height=s)) for s in SIZES]
head, offset = struct.pack("<HHH", 0, 1, len(SIZES)), 6 + 16 * len(SIZES)
for size, png in zip(SIZES, pngs):
    assert Image.open(io.BytesIO(png)).size == (size, size)
    head += struct.pack("<BBBBHHII", size % 256, size % 256, 0, 0, 1, 32, len(png), offset)
    offset += len(png)
(HERE / "icon.ico").write_bytes(head + b"".join(pngs))
