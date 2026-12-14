#!/usr/bin/env python3
"""Render the Linux hicolor icons from the official stable artwork.

The 1024 icon reference (assets/icon-dev/icon-1024.png) places the 824/1024 body centred on a
transparent canvas with a soft drop shadow, matching Apple's icon grid. Linux hicolor icons use
the same bleed margin so the glyph sits at the same visual size as other desktop icons.
"""
import os
import sys

from PIL import Image, ImageFilter

SIZES = (16, 22, 24, 32, 48, 64, 128, 256, 512)
BODY = 824 / 1024


def render(art, size):
    body = round(size * BODY)
    art = art.resize((body, body), Image.LANCZOS)
    off = (size - body) // 2
    shift = 12 * size / 1024
    blur = 12 * size / 1024
    mask = Image.new("L", (size, size), 0)
    mask.paste(art.getchannel("A"), (off, off + round(shift)))
    if blur > 0:
        mask = mask.filter(ImageFilter.GaussianBlur(radius=blur))
    mask = mask.point(lambda v: int(v * 0.35 + 0.5))
    out = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    shadow = Image.new("RGBA", (size, size), (0, 0, 0, 255))
    shadow.putalpha(mask)
    out.alpha_composite(shadow)
    out.alpha_composite(art, (off, off))
    return out


def main():
    if len(sys.argv) != 3:
        raise SystemExit("usage: render-icons.py ART_PNG OUT_DIR")
    art = Image.open(sys.argv[1]).convert("RGBA")
    os.makedirs(sys.argv[2], exist_ok=True)
    for size in SIZES:
        render(art, size).save(os.path.join(sys.argv[2], f"{size}.png"), optimize=True)


if __name__ == "__main__":
    main()
