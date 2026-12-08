#!/usr/bin/env python3
"""Render the README images from docs/screenshots/ (needs Pillow and rsvg-convert or ImageMagick).

Run from the repository root in a local terminal:  python3 docs/readme/render.py
Regenerate the screenshots first (see README.md) if the UI changed.
"""
import pathlib
import subprocess

from PIL import Image, ImageDraw, ImageFilter

ROOT = pathlib.Path(__file__).resolve().parents[2]
SHOTS = ROOT / "docs" / "screenshots"
OUT = ROOT / "docs" / "readme"
RADIUS = 14  # libadwaita window corner radius


def rounded(img, radius=RADIUS):
    mask = Image.new("L", img.size, 0)
    ImageDraw.Draw(mask).rounded_rectangle((0, 0, img.width - 1, img.height - 1), radius, fill=255)
    out = img.convert("RGBA")
    out.putalpha(mask)
    return out


def with_shadow(win, pad=48, offset=18, blur=26, opacity=110):
    w, h = win.size
    canvas = Image.new("RGBA", (w + 2 * pad, h + 2 * pad), (0, 0, 0, 0))
    shadow = Image.new("RGBA", canvas.size, (0, 0, 0, 0))
    alpha = Image.new("L", canvas.size, 0)
    alpha.paste(win.getchannel("A").point(lambda a: a * opacity // 255), (pad, pad + offset))
    shadow.putalpha(alpha.filter(ImageFilter.GaussianBlur(blur)))
    canvas.alpha_composite(shadow)
    canvas.alpha_composite(win, (pad, pad))
    return canvas


def gradient(size, top, bottom):
    w, h = size
    g = Image.new("RGBA", size)
    px = ImageDraw.Draw(g)
    for y in range(h):
        t = y / (h - 1)
        px.line([(0, y), (w, y)], fill=tuple(int(a + (b - a) * t) for a, b in zip(top, bottom)) + (255,))
    return g


def hero():
    light = Image.open(SHOTS / "main-light.png").convert("RGBA")
    dark = Image.open(SHOTS / "main-dark.png").convert("RGBA")
    w, h = light.size
    # Diagonal split: light on the upper left, dark on the lower right.
    mask = Image.new("L", (w, h), 0)
    ImageDraw.Draw(mask).polygon([(int(w * 0.62), 0), (w, 0), (w, h), (int(w * 0.38), h)], fill=255)
    split = light.copy()
    split.paste(dark, (0, 0), mask)
    framed = with_shadow(rounded(split), pad=70, offset=26, blur=34, opacity=140)
    bg = gradient(framed.size, (246, 133, 62), (178, 58, 22))
    bg.alpha_composite(framed)
    bg = bg.resize((bg.width * 3 // 4, bg.height * 3 // 4), Image.LANCZOS)
    bg.convert("RGB").save(OUT / "hero.png", optimize=True)


def cards():
    for name in ["search", "compose", "undo", "prefs", "setup-email"]:
        for scheme in ["light", "dark"]:
            img = Image.open(SHOTS / f"{name}-{scheme}.png")
            card = with_shadow(rounded(img))
            card = card.resize((card.width * 2 // 3, card.height * 2 // 3), Image.LANCZOS)
            card.save(OUT / f"{name}-{scheme}.png", optimize=True)


def icon():
    svg = ROOT / "data" / "icons" / "hicolor" / "scalable" / "apps" / "pl.foxfactory.Tailbox.svg"
    png = OUT / "icon.png"
    try:
        subprocess.run(["rsvg-convert", "-w", "256", "-h", "256", str(svg), "-o", str(png)], check=True)
    except FileNotFoundError:
        subprocess.run(["magick", "-background", "none", "-density", "384", str(svg), "-resize", "256x256", str(png)], check=True)


if __name__ == "__main__":
    OUT.mkdir(parents=True, exist_ok=True)
    hero()
    cards()
    icon()
