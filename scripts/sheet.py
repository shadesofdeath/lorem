"""Contact sheet: same crop from several PNGs stacked vertically with labels.

usage: python scripts/sheet.py out.png x y w h zoom img1.png [img2.png ...]
"""
import sys
from PIL import Image, ImageDraw

out, x, y, w, h, k = sys.argv[1], *map(int, sys.argv[2:7])
imgs = sys.argv[7:]
label_h = 14
sheet = Image.new("RGB", (w * k, (h * k + label_h) * len(imgs)), (255, 0, 255))
d = ImageDraw.Draw(sheet)
for i, p in enumerate(imgs):
    im = Image.open(p).convert("RGB").crop((x, y, x + w, y + h))
    im = im.resize((w * k, h * k), Image.NEAREST)
    top = i * (h * k + label_h)
    d.rectangle([0, top, w * k, top + label_h], fill=(40, 40, 40))
    d.text((4, top + 1), p.replace("\\", "/").split("/")[-1], fill=(255, 255, 0))
    sheet.paste(im, (0, top + label_h))
sheet.save(out)
