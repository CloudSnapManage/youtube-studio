#!/usr/bin/env python3
"""Generate a 1280x720 YouTube thumbnail locally with Pillow."""
from __future__ import annotations

import argparse
import math
import os
from PIL import Image, ImageDraw, ImageFilter, ImageFont

FONT_SERIF_BOLD = [
    "/usr/share/fonts/TTF/DejaVuSerif-Bold.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSerif-Bold.ttf",
    "/usr/share/fonts/truetype/liberation/LiberationSerif-Bold.ttf",
]
FONT_SANS_BOLD = [
    "/usr/share/fonts/TTF/DejaVuSans-Bold.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
    "/usr/share/fonts/truetype/liberation/LiberationSans-Bold.ttf",
]
FONT_SANS = [
    "/usr/share/fonts/TTF/DejaVuSans.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
]

PALETTES = [
    ("#0c1110", "#c8f560", "#f4efe2", "#18211d"),
    ("#101013", "#ff7a59", "#f8f2e7", "#1d1a1c"),
    ("#0a1018", "#7dd3fc", "#f1f5f9", "#131e2b"),
    ("#120f0a", "#f5b942", "#fbf4e4", "#241c12"),
]


def load_font(paths: list[str], size: int) -> ImageFont.FreeTypeFont:
    for p in paths:
        if os.path.isfile(p):
            try:
                return ImageFont.truetype(p, size)
            except Exception:
                pass
    return ImageFont.load_default()


def hex_rgb(h: str) -> tuple[int, int, int]:
    h = h.lstrip("#")
    return tuple(int(h[i : i + 2], 16) for i in (0, 2, 4))  # type: ignore[return-value]


def wrap_text(draw: ImageDraw.ImageDraw, text: str, font, max_width: int, max_lines: int = 3) -> list[str]:
    words = text.split()
    lines: list[str] = []
    cur = ""
    for w in words:
        trial = (cur + " " + w).strip()
        if draw.textlength(trial, font=font) <= max_width:
            cur = trial
        else:
            if cur:
                lines.append(cur)
            cur = w
            if len(lines) >= max_lines:
                break
    if cur and len(lines) < max_lines:
        lines.append(cur)
    if len(lines) == max_lines and words:
        # Add ellipsis if truncated.
        remaining = " ".join(words)
        if len(" ".join(lines).split()) < len(words):
            last = lines[-1]
            while last and draw.textlength(last + "…", font=font) > max_width:
                last = last[:-1]
            lines[-1] = last.rstrip() + "…"
    return lines


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--title", required=True)
    ap.add_argument("--subtitle", default="")
    ap.add_argument("--output", required=True)
    ap.add_argument("--width", type=int, default=1280)
    ap.add_argument("--height", type=int, default=720)
    ap.add_argument("--background", default="")
    ap.add_argument("--accent-index", type=int, default=0)
    args = ap.parse_args()

    W, H = args.width, args.height
    bg_hex, accent_hex, ink_hex, panel_hex = PALETTES[args.accent_index % len(PALETTES)]
    bg, accent, ink, panel = hex_rgb(bg_hex), hex_rgb(accent_hex), hex_rgb(ink_hex), hex_rgb(panel_hex)

    img = Image.new("RGB", (W, H), bg)
    draw = ImageDraw.Draw(img)
    # Diagonal gradient background.
    for y in range(H):
        t = y / max(1, H - 1)
        c = tuple(int(bg[i] * (1 - t) + panel[i] * t) for i in range(3))
        draw.line([(0, y), (W, y)], fill=c)

    if args.background and os.path.isfile(args.background):
        try:
            bgi = Image.open(args.background).convert("RGB")
            scale = max(W / bgi.width, H / bgi.height)
            bgi = bgi.resize((int(bgi.width * scale + 1), int(bgi.height * scale + 1)), Image.LANCZOS)
            left = (bgi.width - W) // 2
            top = (bgi.height - H) // 2
            bgi = bgi.crop((left, top, left + W, top + H))
            img.paste(bgi, (0, 0))
            overlay = Image.new("RGB", (W, H), bg)
            img = Image.blend(img, overlay, 0.52)
            draw = ImageDraw.Draw(img)
        except Exception:
            pass

    # Accent decorations.
    draw.ellipse([W - 330, -180, W + 180, 330], outline=accent, width=3)
    draw.ellipse([W - 260, -110, W + 110, 260], outline=tuple(int(c * 0.55 + bg[i] * 0.45) for i, c in enumerate(accent)), width=2)
    draw.ellipse([W - 170, 320, W + 90, 580], fill=tuple(int(c * 0.22 + bg[i] * 0.78) for i, c in enumerate(accent)))
    draw.rounded_rectangle([0, H - 14, W, H], radius=0, fill=accent)
    draw.rectangle([56, 58, 66, 92], fill=accent)
    kicker_font = load_font(FONT_SANS_BOLD, 22)
    draw.text((82, 60), "YOUTUBE STUDIO", font=kicker_font, fill=accent)

    # Title with auto-fit.
    max_text_w = int(W * 0.72)
    title_font = None
    lines: list[str] = []
    for size in range(92, 40, -6):
        f = load_font(FONT_SERIF_BOLD, size)
        lines = wrap_text(draw, args.title, f, max_text_w, max_lines=3)
        if " ".join(lines) == args.title.strip() or len(lines) <= 2:
            title_font = f
            break
        title_font = f
    assert title_font is not None
    line_h = int(title_font.size * 1.08)
    total_h = line_h * len(lines)
    start_y = int(H * 0.50 - total_h / 2)
    # Soft shadow then text.
    for i, line in enumerate(lines):
        y = start_y + i * line_h
        draw.text((62, y + 5), line, font=title_font, fill=(0, 0, 0))
        draw.text((58, y), line, font=title_font, fill=ink)

    if args.subtitle.strip():
        sub_font = load_font(FONT_SANS, 26)
        sub_y = start_y + total_h + 26
        sub_lines = wrap_text(draw, args.subtitle.strip(), sub_font, max_text_w, max_lines=2)
        for i, line in enumerate(sub_lines):
            if sub_y + i * 34 < H - 46:
                draw.text((60, sub_y + i * 34), line, font=sub_font, fill=(214, 222, 216))

    # Play badge bottom-right.
    bx, by, br = W - 96, H - 104, 46
    draw.ellipse([bx - br, by - br, bx + br, by + br], fill=accent)
    draw.polygon([(bx - 12, by - 20), (bx - 12, by + 20), (bx + 22, by)], fill=bg)

    os.makedirs(os.path.dirname(os.path.abspath(args.output)), exist_ok=True)
    img.save(args.output, "PNG", optimize=True)


if __name__ == "__main__":
    main()
