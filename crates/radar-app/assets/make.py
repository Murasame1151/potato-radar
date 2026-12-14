"""Writes the files next to this one: Barlow, the interface's font, as TrueType.
Needs fonttools with brotli, and `npm --prefix ui ci`."""
from pathlib import Path

from fontTools.ttLib import TTFont

here = Path(__file__).parent
root = here.parents[2]
for weight, style in ((500, "Medium"), (600, "SemiBold"), (700, "Bold")):
    font = TTFont(root / f"ui/node_modules/@fontsource/barlow/files/barlow-latin-{weight}-normal.woff2")
    font.flavor = None
    # the web files call each weight a family of its own; DirectWrite is to find all three under "Barlow"
    for name_id, text in ((16, "Barlow"), (17, style)):
        font["name"].setName(text, name_id, 3, 1, 0x409)
    font.save(here / f"barlow-{weight}.ttf")
