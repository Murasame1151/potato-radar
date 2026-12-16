"""Writes map-names.json next to this file: every map's name in the three ways 设置 offers, from the game's own
language packs. Run it after a game update that adds maps:

    python maps.py "D:/World_of_Warships/bin/<build>/res/texts"

{"34_oc_islands": ["岛屿", "深渊之锁", "Islands", "群島"]}: the ASIA client's Chinese (zh_sg), the China server's (zh),
English, and Japanese for a Japanese window (docs/i18n.md).
"""
import json, struct, sys
from pathlib import Path


def pack(path):
    """gettext .mo -> {key: text}; by hand, the pack declares no charset."""
    b = Path(path).read_bytes()
    n, keys, texts = struct.unpack_from("<3I", b, 8)
    piece = lambda table, i: (lambda ln, off: b[off:off + ln].decode("utf-8"))(*struct.unpack_from("<2I", b, table + 8 * i))
    return {piece(keys, i): piece(texts, i) for i in range(n)}


packs = [pack(f"{sys.argv[1]}/{lang}/LC_MESSAGES/global.mo") for lang in ("zh_sg", "zh", "en", "ja")]
maps = sorted(k for k in packs[0] if k.startswith("IDS_SPACES/") and not k.endswith("_DESCR"))
names = {k[len("IDS_SPACES/"):].lower(): [p.get(k, packs[0][k]) for p in packs] for k in maps}
assert names["34_oc_islands"][:3] == ["岛屿", "深渊之锁", "Islands"], names["34_oc_islands"]
out = "{\n" + ",\n".join(f"{json.dumps(k)}: {json.dumps(v, ensure_ascii=False)}" for k, v in names.items()) + "\n}\n"
(Path(__file__).parent / "map-names.json").write_text(out, encoding="utf-8", newline="\n")
print(len(names), "maps")
