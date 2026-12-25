#!/usr/bin/env python3
"""Generate deterministic synthetic CS2-like HUD/UI crops for OCR validation.

Uses Pillow. No real player names/SteamIDs, demos or screenshots are used.
By default writes the committed baseline fixtures under
scripts/ocr/baselines/fixtures/; pass --out to write elsewhere.
"""
from __future__ import annotations

import argparse
import random
from pathlib import Path

try:
    from PIL import Image, ImageDraw, ImageFont
except ImportError as exc:  # pragma: no cover - setup guidance
    raise SystemExit(
        "Pillow is required to (re)generate fixtures. Install the pinned tooling: "
        "uv venv --python 3.12 .venv && "
        "uv pip install --python .venv/bin/python -r scripts/ocr/requirements.lock "
        "then run with PYTHON_BIN=$PWD/.venv/bin/python"
    ) from exc

FONT_BOLD = "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf"
FONT_REGULAR = "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf"


def font(size: int, bold: bool = True):
    return ImageFont.truetype(FONT_BOLD if bold else FONT_REGULAR, size)


def panel(draw, box, fill=(12, 16, 22), outline=(70, 82, 96), width=2):
    draw.rectangle(box, fill=fill, outline=outline, width=width)


def make_hud(out: Path) -> None:
    w, h = 1280, 720
    img = Image.new("RGB", (w, h), (54, 58, 64))
    d = ImageDraw.Draw(img)
    # Fake scene backdrop: warm/cool blocks plus deterministic low-amplitude noise.
    rng = random.Random(1337)
    for y in range(0, h, 20):
        shade = 46 + (y * 34) // h
        d.rectangle((0, y, w, y + 20), fill=(shade, shade + 4, shade + 8))
    for _ in range(30):
        x0 = rng.randrange(0, w - 100)
        y0 = rng.randrange(0, h - 80)
        bw = rng.randrange(60, 180)
        bh = rng.randrange(40, 120)
        c = rng.randrange(40, 120)
        d.rectangle((x0, y0, x0 + bw, y0 + bh), outline=(c, c - 8, c - 16), width=3)

    # Top center scoreboard/timer.
    panel(d, (500, 18, 780, 108), fill=(15, 18, 24), outline=(90, 100, 112))
    d.text((584, 26), "1:47", font=font(42), fill=(245, 245, 245))
    d.text((540, 76), "13", font=font(26), fill=(120, 180, 255))
    d.text((720, 76), "7", font=font(26), fill=(255, 196, 110))

    # Killfeed top-right.
    panel(d, (860, 20, 1260, 142), fill=(8, 10, 14), outline=(50, 56, 64))
    rows = [
        (("FragLight", (120, 185, 255)), ("  [AK-47]  ", (240, 240, 240)), ("k0valik", (255, 190, 96))),
        (("KomaHawk", (120, 185, 255)), ("  [AWP]  ", (240, 240, 240)), ("Wissler", (255, 190, 96))),
        (("n0scope", (255, 190, 96)), ("  [M4A1-S]  ", (240, 240, 240)), ("Rytis", (120, 185, 255))),
    ]
    y = 30
    for left, mid, right in rows:
        x = 872
        for txt, color in (left, mid, right):
            f = font(22)
            d.text((x, y), txt, font=f, fill=color)
            x += int(d.textlength(txt, font=f))
        y += 36

    # Bottom-left player status.
    panel(d, (28, 584, 404, 690), fill=(10, 12, 16), outline=(70, 80, 92))
    d.text((44, 596), "$4750", font=font(38), fill=(145, 230, 145))
    d.text((250, 596), "100", font=font(38), fill=(245, 245, 245))
    d.text((44, 650), "FragLight", font=font(24), fill=(120, 185, 255))
    d.text((250, 650), "73 armor", font=font(20), fill=(220, 220, 220))

    # Bottom-right weapon/ammo.
    panel(d, (900, 588, 1252, 690), fill=(10, 12, 16), outline=(70, 80, 92))
    d.text((920, 600), "30/90", font=font(42), fill=(245, 245, 245))
    d.text((920, 650), "AK-47", font=font(26), fill=(240, 210, 150))
    d.text((1110, 650), "5 / 2", font=font(22), fill=(210, 210, 210))

    # Center hint text.
    panel(d, (430, 330, 850, 388), fill=(12, 14, 18), outline=(90, 96, 100))
    d.text((468, 342), "B SITE  BUY [B]", font=font(28), fill=(235, 235, 235))

    img.save(out / "cs2_hud_720p.png")


def make_killfeed(out: Path) -> None:
    img = Image.new("RGB", (480, 96), (6, 8, 10))
    d = ImageDraw.Draw(img)
    lines = [
        [("FragLight", (110, 180, 255)), (" [AK-47] ", (240, 240, 240)), ("k0valik", (255, 185, 90))],
        [("n0scope", (255, 185, 90)), (" [AWP] ", (240, 240, 240)), ("Wissler", (110, 180, 255))],
    ]
    y = 12
    for parts in lines:
        x = 16
        for txt, color in parts:
            f = font(26)
            d.text((x, y), txt, font=f, fill=color)
            x += int(d.textlength(txt, font=f))
        y += 40
    img.save(out / "killfeed_crop.png")


def make_scoreboard(out: Path) -> None:
    img = Image.new("RGB", (600, 290), (10, 12, 16))
    d = ImageDraw.Draw(img)
    d.text((20, 12), "NAME", font=font(22), fill=(200, 205, 210))
    d.text((260, 12), "K", font=font(22), fill=(200, 205, 210))
    d.text((330, 12), "D", font=font(22), fill=(200, 205, 210))
    d.text((410, 12), "MONEY", font=font(22), fill=(200, 205, 210))
    d.line((16, 44, 584, 44), fill=(100, 110, 120), width=2)
    rows = [
        ("FragLight", "14", "9", "$4750", (110, 180, 255)),
        ("k0valik", "11", "10", "$2300", (255, 185, 90)),
        ("KomaHawk", "8", "12", "$800", (110, 180, 255)),
        ("Wissler", "16", "7", "$6150", (255, 185, 90)),
        ("n0scope", "9", "9", "$3400", (110, 180, 255)),
    ]
    y = 54
    for name, k, de, money, color in rows:
        d.rectangle((16, y + 2, 26, y + 30), fill=color)
        d.text((40, y), name, font=font(24), fill=color)
        d.text((266, y), k, font=font(24), fill=(240, 240, 240))
        d.text((336, y), de, font=font(24), fill=(240, 240, 240))
        d.text((410, y), money, font=font(24), fill=(145, 230, 145))
        y += 44
    img.save(out / "scoreboard_crop.png")


def make_labels(out: Path) -> None:
    img = Image.new("RGB", (660, 130), (14, 16, 20))
    d = ImageDraw.Draw(img)
    d.text((18, 10), "$1,250  100%  30/90  AK-47  HP 73", font=font(30), fill=(240, 240, 240))
    d.text((18, 62), "de_dust2  ROUND 21  1:47", font=font(30), fill=(120, 185, 255))
    img.save(out / "cs2_labels_crop.png")


def make_edges(out: Path) -> None:
    Image.new("RGB", (400, 100), (18, 20, 24)).save(out / "blank_400x100.png")
    rgba = Image.open(out / "killfeed_crop.png").convert("RGBA")
    rgba.putalpha(rgba.getchannel("A").point(lambda v: 220))
    rgba.save(out / "killfeed_rgba.png")
    labels = Image.open(out / "cs2_labels_crop.png").crop((8, 0, 612, 52))
    labels.save(out / "tight_line_604x52.png")


def main() -> None:
    default_out = Path(__file__).resolve().parent / "baselines" / "fixtures"
    ap = argparse.ArgumentParser()
    ap.add_argument("--out", default=str(default_out))
    args = ap.parse_args()
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    make_hud(out)
    make_killfeed(out)
    make_scoreboard(out)
    make_labels(out)
    make_edges(out)
    for p in sorted(out.glob("*.png")):
        print(p)


if __name__ == "__main__":
    main()
