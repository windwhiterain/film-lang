"""Generate UV coordinate payloads: still images that display real image coordinates.

The point of these is that every number on the picture is true. A cell labelled
`u0.0625 px240` really does start at texture coordinate 0.0625 and at pixel 240
of the canvas. A generated image cannot promise that, and a demo about
frame-exact editing has no business standing on an approximation of its own
geometry.

Four variants, deliberately distinct so a cut between them is unmistakable:

  grid    linear UV lattice, slice lines every u0.250
  quad    texture-atlas quadrants A/B/C/D, the layout a lightmap actually uses
  radial  polar coordinates, for material that is not cartesian
  ramp    continuous ramp with one bright slice band at u0.500, to cut on

Layout rule that the video depends on: the payload fills a 3840x2160 canvas,
but the video shows a 1920x1080 window panning across it at 1:1. So the chrome
is a full-width instrument bar with its text repeated every 960px — any window
anywhere in the pan contains a complete, readable copy — and the coordinate
band between the bars is never occluded. Coordinates are canvas coordinates,
so the numbers stay true to the pixel they name.
"""

from __future__ import annotations

import colorsys
import math
import os
import struct
import wave
from pathlib import Path

from PIL import Image, ImageChops, ImageDraw, ImageFont

CANVAS_W, CANVAS_H = 3840, 2160
TOP_BAR = 96
BOT_BAR = 2010
BAND_TOP, BAND_BOT = TOP_BAR, BOT_BAR
BAND_H = BAND_BOT - BAND_TOP
REPEAT = 960

FONT_DIR = Path(r"C:\Windows\Fonts")
MONO = FONT_DIR / "consola.ttf"
MONO_BOLD = FONT_DIR / "consolab.ttf"


def font(size: int, bold: bool = False) -> ImageFont.FreeTypeFont:
    return ImageFont.truetype(str(MONO_BOLD if bold else MONO), size)


def rgb(h: str) -> tuple[int, int, int]:
    h = h.lstrip("#")
    return tuple(int(h[i : i + 2], 16) for i in (0, 2, 4))  # type: ignore[return-value]


# ---------------------------------------------------------------- chrome


def chrome(img: Image.Image, variant: str, subtitle: str, accent: str, base: str) -> None:
    """Full-width instrument bars, drawn last and opaque so they occlude rather
    than blend. Text repeats across the canvas: the pan never runs out of it."""
    d = ImageDraw.Draw(img)
    a = rgb(accent)
    d.rectangle([0, 0, CANVAS_W, TOP_BAR], fill=rgb(base))
    d.rectangle([0, BAND_BOT, CANVAS_W, CANVAS_H], fill=rgb(base))
    d.line([(0, TOP_BAR), (CANVAS_W, TOP_BAR)], fill=a, width=3)
    d.line([(0, BAND_BOT), (CANVAS_W, BAND_BOT)], fill=a, width=3)

    for x in range(0, CANVAS_W, REPEAT):
        d.text((x + 30, 16), "UV PAYLOAD", font=font(52, True), fill=a)
        d.text((x + 400, 26), f"variant {variant}", font=font(40), fill=(232, 233, 244))
        d.text((x + 30, BAND_BOT + 24), subtitle, font=font(38), fill=(176, 178, 200))
        d.text(
            (x + 30, BAND_BOT + 86),
            "v down, origin top-left, u right   |   canvas 3840x2160",
            font=font(32),
            fill=(120, 122, 150),
        )
    d.rectangle([0, 0, CANVAS_W - 1, CANVAS_H - 1], outline=a, width=5)


def slice_lines(d: ImageDraw.ImageDraw, accent: str, every: int, cols: int) -> None:
    """Vertical lines at regular U intervals: the 'slicing' the demo is about."""
    dim, bright = rgb(accent), (255, 255, 255)
    for i in range(cols + 1):
        x = round(CANVAS_W * i / cols)
        major = i % every == 0
        d.line([(x, BAND_TOP), (x, BAND_BOT)], fill=bright if major else dim, width=4 if major else 1)
        if major:
            d.text((x + 12, BAND_TOP + 14), f"u{i / cols:.4f}", font=font(48, True), fill=bright)


# ---------------------------------------------------------------- variant: grid


def variant_grid() -> Image.Image:
    img = Image.new("RGB", (CANVAS_W, CANVAS_H), rgb("#0a0b16"))
    d = ImageDraw.Draw(img)
    # 16 x 8 across the coordinate band. The video shows this at 1:1, so a cell
    # is 240x239 on screen and the type is sized for that, not for the atlas.
    cols, rows = 16, 8
    cw = CANVAS_W / cols
    ch = BAND_H / rows
    for c in range(cols):
        for r in range(rows):
            x0, y0 = c * cw, BAND_TOP + r * ch
            if (c + r) % 2 == 0:
                d.rectangle([x0, y0, x0 + cw, y0 + ch], fill=rgb("#141634"))
            d.rectangle([x0, y0, x0 + cw, y0 + ch], outline=rgb("#2c3060"), width=2)
            d.text((x0 + 14, y0 + 10), f"u{c / cols:.4f}", font=font(46, True), fill=rgb("#9aa0e0"))
            d.text((x0 + 14, y0 + 70), f"v{round((y0 - 0) / CANVAS_H, 4):.4f}", font=font(40), fill=rgb("#5a5f9c"))
            # The number a reader actually checks: the cell's first texel.
            d.text(
                (x0 + 14, y0 + ch - 56),
                f"px{round(x0)} py{round(y0)}",
                font=font(40, True),
                fill=rgb("#c8ccff"),
            )
    slice_lines(d, "#3b4bd6", every=4, cols=cols)
    chrome(img, "1 GRID", "linear uv lattice  16 x 8  slice lines every u0.250", "#5a6bff", "#0a0b16")
    return img


# ---------------------------------------------------------------- variant: quad


def variant_quad() -> Image.Image:
    img = Image.new("RGB", (CANVAS_W, CANVAS_H), rgb("#04121a"))
    d = ImageDraw.Draw(img)
    hw, hh = CANVAS_W / 2, BAND_H / 2
    zones = {
        "A": (0, 0, "#0a2a3a", "#19d3c5"),
        "B": (1, 0, "#2a0a2e", "#e05fd0"),
        "C": (0, 1, "#0a2a14", "#3ddc84"),
        "D": (1, 1, "#2e2406", "#f2c14e"),
    }
    for name, (zx, zy, base, accent) in zones.items():
        x0, y0 = zx * hw, BAND_TOP + zy * hh
        d.rectangle([x0, y0, x0 + hw, y0 + hh], fill=rgb(base))
        sub = 4
        for i in range(sub):
            for j in range(sub):
                cx0, cy0 = x0 + hw * i / sub, y0 + hh * j / sub
                cw, ch = hw / sub, hh / sub
                d.rectangle([cx0, cy0, cx0 + cw, cy0 + ch], outline=rgb(accent), width=3)
                d.text(
                    (cx0 + 16, cy0 + 10),
                    f"u{(zx * sub + i) / (sub * 2):.4f}",
                    font=font(46, True),
                    fill=rgb(accent),
                )
                d.text(
                    (cx0 + 16, cy0 + 68),
                    f"v{(zy * sub + j) / (sub * 2):.4f}",
                    font=font(40),
                    fill=rgb(accent),
                )
        d.rectangle([x0, y0, x0 + hw, y0 + hh], outline=rgb(accent), width=6)
        d.text((x0 + 30, y0 + hh - 150), f"ZONE {name}", font=font(110, True), fill=rgb(accent))
        d.text(
            (x0 + 34, y0 + hh - 60),
            f"px{round(x0)} py{round(y0)}   cell {round(hw / sub)}x{round(hh / sub)}",
            font=font(36),
            fill=rgb(accent),
        )
    chrome(img, "2 QUAD", "texture-atlas quadrants  2 x 2 zones, 4 x 4 cells each", "#19d3c5", "#04121a")
    return img


# ---------------------------------------------------------------- variant: radial


def variant_radial() -> Image.Image:
    # A radial ramp built small and scaled: per-pixel Python over 8.3 megapixels
    # would take minutes, and the gradient is smooth enough not to care.
    grad = Image.radial_gradient("L").resize((CANVAS_W, CANVAS_H))
    img = Image.merge(
        "RGB",
        (grad.point(lambda v: 60 + v * 2), grad.point(lambda v: 30 + v), grad.point(lambda v: 90 - v // 2)),
    )
    d = ImageDraw.Draw(img)
    cx, cy = CANVAS_W / 2, (BAND_TOP + BAND_BOT) / 2
    rmax = 880
    amber, hot = rgb("#f2a03e"), (255, 244, 214)
    for i in range(1, 11):
        r = rmax * i / 10
        d.ellipse([cx - r, cy - r, cx + r, cy + r], outline=amber, width=3)
        d.text((cx + 16, cy - r - 50), f"r{i / 10:.1f}", font=font(48, True), fill=hot)
    for deg in range(0, 360, 15):
        a = math.radians(deg)
        d.line(
            [(cx, cy), (cx + rmax * math.cos(a), cy + rmax * math.sin(a))],
            fill=amber if deg % 45 == 0 else rgb("#7a5324"),
            width=4 if deg % 45 == 0 else 1,
        )
        d.text(
            (cx + (rmax + 34) * math.cos(a), cy + (rmax + 34) * math.sin(a)),
            f"{deg:03d}d",
            font=font(42),
            fill=hot if deg % 45 == 0 else amber,
        )
    d.line([(0, cy), (CANVAS_W, cy)], fill=(255, 255, 255), width=3)
    d.line([(cx, BAND_TOP), (cx, BAND_BOT)], fill=(255, 255, 255), width=3)
    d.rectangle([cx - 12, cy - 12, cx + 12, cy + 12], fill=(255, 255, 255))
    d.text((cx + 34, cy - 62), "u0.5000 v0.5000", font=font(60, True), fill=(255, 255, 255))
    d.text((cx + 34, cy + 22), f"px{round(cx)} py{round(cy)}", font=font(48), fill=hot)
    chrome(img, "3 RADIAL", "polar coordinates  rings r0.1-r1.0, spokes every 15 deg", "#f2a03e", "#1a0f04")
    return img


# ---------------------------------------------------------------- variant: ramp


def variant_ramp() -> Image.Image:
    # Hue sweeps with U, value falls with V. Built as two 1-D strips and
    # multiplied, so the 8.3 megapixels are filled by C code.
    strip = Image.new("RGB", (CANVAS_W, 1))
    px = strip.load()
    for x in range(CANVAS_W):
        r, g, b = colorsys.hsv_to_rgb(x / CANVAS_W, 0.88, 1.0)
        px[x, 0] = (int(r * 255), int(g * 255), int(b * 255))
    base = strip.resize((CANVAS_W, CANVAS_H))
    shade = Image.linear_gradient("L").rotate(180).resize((CANVAS_W, CANVAS_H))
    img = ImageChops.multiply(base, shade.convert("RGB"))
    d = ImageDraw.Draw(img)
    for i in range(21):
        x = round(CANVAS_W * i / 20)
        d.line([(x, BAND_TOP), (x, BAND_BOT)], fill=(255, 255, 255), width=1)
        d.text((x - 50, BAND_BOT - 78), f"u{i / 20:.3f}", font=font(40), fill=(255, 255, 255))

    # The cut-on-this band: half the canvas, dead centre, unmissable.
    bx = CANVAS_W // 2
    d.rectangle([bx - 18, BAND_TOP, bx + 18, BAND_BOT], fill=(255, 255, 255))
    d.rectangle([bx - 56, BAND_TOP, bx - 18, BAND_BOT], fill=(0, 0, 0))
    d.rectangle([bx + 18, BAND_TOP, bx + 56, BAND_BOT], fill=(0, 0, 0))
    d.text((bx + 84, BAND_TOP + 20), "SLICE", font=font(76, True), fill=(255, 255, 255))
    d.text((bx + 84, BAND_TOP + 110), "u0.5000", font=font(64, True), fill=(255, 255, 255))
    d.text((bx + 84, BAND_TOP + 190), "px1920", font=font(64, True), fill=(255, 255, 255))
    chrome(img, "4 RAMP", "continuous uv ramp, one slice band at u0.5000 for the cut to land on", "#3ddc84", "#04120a")
    return img


# ---------------------------------------------------------------- audio bed


def write_bed(path: Path, seconds: float, rate: int = 48000) -> None:
    """A soft two-note pad, so the loudness gate and the audio crossfade have
    something real to work on. Faded at both ends: a click at a file boundary
    would be a cut_pop finding, and a demo must not ship a fault it did not mean."""
    n = int(seconds * rate)
    a2, e3, a3 = 110.0, 164.81, 220.0
    fade = int(0.05 * rate)
    frames = bytearray()
    for i in range(n):
        t = i / rate
        env = 0.30 + 0.10 * math.sin(2 * math.pi * 0.13 * t)
        g = env * math.exp(-((t % 2.0) ** 2) / 1.2)
        v = 0.55 * math.sin(2 * math.pi * a2 * t) + 0.35 * math.sin(2 * math.pi * e3 * t)
        v += 0.18 * math.sin(2 * math.pi * a3 * t + 0.4 * math.sin(2 * math.pi * 0.7 * t))
        s = v * g * 0.22
        if i < fade:
            s *= i / fade
        if i > n - fade:
            s *= (n - i) / fade
        s = max(-1.0, min(1.0, s))
        frames += struct.pack("<hh", int(s * 32767), int(s * 32767))
    with wave.open(str(path), "wb") as w:
        w.setnchannels(2)
        w.setsampwidth(2)
        w.setframerate(rate)
        w.writeframes(bytes(frames))


# ---------------------------------------------------------------- main


def main() -> None:
    out = Path(r"C:\resource\film-lang\out\uv-demo\payload")
    out.mkdir(parents=True, exist_ok=True)
    for name, builder in [
        ("v1-grid.png", variant_grid),
        ("v2-quad.png", variant_quad),
        ("v3-radial.png", variant_radial),
        ("v4-ramp.png", variant_ramp),
    ]:
        img = builder()
        img.save(out / name)
        print(f"{name}  {img.size[0]}x{img.size[1]}  {(out / name).stat().st_size / 1024:.0f} KB")
    # 8s, not 6s: each clip takes a 4s slice starting at a different offset, and
    # the last one starts at 2.1s. A 6s bed would leave it 0.1s short, and
    # `-shortest` would then silently trim that clip's video to 94 frames.
    write_bed(out / "bed.wav", 8.0)
    print(f"bed.wav  {(out / 'bed.wav').stat().st_size / 1024:.0f} KB")


if __name__ == "__main__":
    main()
