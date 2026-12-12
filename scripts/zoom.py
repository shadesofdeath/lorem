"""Crop + nearest-neighbour zoom of a PNG region for pixel inspection.

usage: python scripts/zoom.py in.png out.png x y w h [factor]
"""
import sys
from PIL import Image

src, dst, x, y, w, h = sys.argv[1], sys.argv[2], *map(int, sys.argv[3:7])
k = int(sys.argv[7]) if len(sys.argv) > 7 else 4
im = Image.open(src).convert("RGB").crop((x, y, x + w, y + h))
im.resize((w * k, h * k), Image.NEAREST).save(dst)
