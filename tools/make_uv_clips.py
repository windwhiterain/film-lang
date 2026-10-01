"""Turn the UV payloads into 96-frame clips that pan across the canvas at 1:1.

The crop window is 1920x1080 taken from a 3840x2160 payload, moved 20 pixels per
frame. Two consequences the cut list depends on:

  - A cell of the 16x8 lattice is 240px wide on screen, so it crosses the frame
    in 12 frames and the coordinates are readable while it does.
  - On the ramp variant the slice band sits at canvas x=1920, so it lands on
    the centre of the output at exactly `1920 - 20*48 = 960`, i.e. frame 48.
    The cut in the IR can name that frame and mean it.

`crop` reads `n`, the running frame number, so the motion is a pure function of
frame index: no timebase rounding, no drift, identical on every run. The
burn-in states the source frame and the window offset so a viewer can check any
cut against the picture instead of taking the IR's word for it.
"""

from __future__ import annotations

import subprocess
from pathlib import Path

ROOT = Path(r"C:\resource\film-lang")
PAYLOAD = ROOT / "out" / "uv-demo" / "payload"
MEDIA = ROOT / "out" / "uv-demo" / "media"
FONT = r"'C\:/Windows/Fonts/consola.ttf'"

FPS = 24
FRAMES = 96
WIN_W, WIN_H = 1920, 1080
BITEXACT = ["-fflags", "+bitexact", "-flags:v", "+bitexact", "-map_metadata", "-1"]

# (file, label, pan axis, pixels per frame, audio offset seconds)
CLIPS = [
    ("v1-grid.png", "v1 GRID", "x", 20, 0.0),
    ("v2-quad.png", "v2 QUAD", "y", 11, 0.7),
    ("v3-radial.png", "v3 RADIAL", "x", 20, 1.4),
    ("v4-ramp.png", "v4 RAMP", "x", 20, 2.1),
]


def readback(label: str, axis: str, step: int) -> str:
    """The burnt-in state of the window: which source frame, how far it has moved.

    The colons inside `%{eif:...:d}` have to be backslash-escaped: the filter
    parser splits an argument on `:` and would otherwise read `20*n` as the next
    option's value."""
    return f"{label}   src f%{{n}}   win {axis}%{{eif\\:{step}*n\\:d}}"


def build_filter(label: str, axis: str, step: int) -> str:
    if axis == "x":
        crop = f"crop={WIN_W}:{WIN_H}:x='{step}*n':y=0"
    else:
        crop = f"crop={WIN_W}:{WIN_H}:x=0:y='{step}*n'"
    # A readout module inserted into the payload's own instrument bar. Opaque,
    # with a rule around it, so it reads as part of the chart instead of
    # ghosting the repeated header underneath.
    plate = "drawbox=x=1146:y=4:w=762:h=88:color=black:t=fill"
    edge = "drawbox=x=1146:y=4:w=762:h=88:color=0x707070:t=2"
    text = (
        f"drawtext=fontfile={FONT}:text='{readback(label, axis, step)}'"
        f":fontcolor=white:fontsize=38:x=1168:y=24"
    )
    return f"[0:v]{crop},{plate},{edge},{text}[v]"


def make_clip(src: Path, dest: Path, label: str, axis: str, step: int, audio_at: float) -> None:
    vf = build_filter(label, axis, step)
    args = [
        "ffmpeg", "-hide_banner", "-loglevel", "error", "-y",
        "-framerate", str(FPS), "-loop", "1", "-i", str(src),
        "-ss", f"{audio_at:.2f}", "-t", f"{FRAMES / FPS:.3f}", "-i", str(PAYLOAD / "bed.wav"),
        "-filter_complex", vf,
        "-map", "[v]", "-map", "1:a",
        "-frames:v", str(FRAMES), "-r", str(FPS),
        *BITEXACT,
        "-c:v", "libx264", "-crf", "18", "-preset", "medium", "-pix_fmt", "yuv420p",
        "-c:a", "aac", "-b:a", "192k",
        "-shortest", str(dest),
    ]
    r = subprocess.run(args, capture_output=True, text=True)
    if r.returncode != 0:
        raise SystemExit(f"{dest.name} failed:\n{r.stderr[-2000:]}")
    print(f"{dest.name:16} {FRAMES} frames  {dest.stat().st_size / 1024:.0f} KB  {label}  pan {axis} {step}px/f")


def main() -> None:
    MEDIA.mkdir(parents=True, exist_ok=True)
    for name, label, axis, step, audio_at in CLIPS:
        make_clip(PAYLOAD / name, MEDIA / f"{label.split()[0]}.mp4", label, axis, step, audio_at)


if __name__ == "__main__":
    main()
