"""Print pixel colours: python scripts/px.py img.png x,y [x,y ...]"""
import sys
from PIL import Image

im = Image.open(sys.argv[1]).convert("RGB")
for p in sys.argv[2:]:
    x, y = map(int, p.split(","))
    r, g, b = im.getpixel((x, y))
    print(f"{x},{y}: #{r:02X}{g:02X}{b:02X}")
