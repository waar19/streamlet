#!/usr/bin/env python3
"""Genera el icono de Streamlet (packaging/linux/<APP_ID>.png, 1024 px): tres
ondas blancas, un arroyo («streamlet»), sobre un círculo con degradado de coral a
magenta. Es distinto a propósito del de Midulive (TRADEMARKS.md).

Requiere Pillow.  Uso: ./scripts/make-linux-icon.py [salida.png]
"""
import math
import sys
from pathlib import Path

from PIL import Image, ImageChops, ImageDraw

SIZE = 1024
SS = 4  # supersampling para suavizar bordes
BIG = SIZE * SS

CORAL = (255, 122, 89)
MAGENTA = (214, 51, 132)
WHITE = (255, 255, 255, 255)


def gradient() -> Image.Image:
    """Degradado diagonal, de arriba a la izquierda a abajo a la derecha."""
    small = Image.new("RGB", (256, 256))
    px = small.load()
    for y in range(256):
        for x in range(256):
            t = (x + y) / 510
            px[x, y] = tuple(round(a + (b - a) * t) for a, b in zip(CORAL, MAGENTA))
    return small.resize((BIG, BIG), Image.BICUBIC).convert("RGBA")


def wave(draw: ImageDraw.ImageDraw, y: float, x0: float, x1: float, amplitude: float, width: float, phase: float) -> None:
    """Una onda de trazo grueso con extremos redondeados (círculos muy juntos)."""
    steps = int((x1 - x0) / (width / 8))
    r = width / 2
    for i in range(steps + 1):
        x = x0 + (x1 - x0) * i / steps
        cy = y + amplitude * math.sin(phase + (x - x0) / (x1 - x0) * 2 * math.pi)
        draw.ellipse((x - r, cy - r, x + r, cy + r), fill=WHITE)


def main() -> None:
    out = Path(sys.argv[1]) if len(sys.argv) > 1 else None
    if out is None:
        brand = dict(
            line.split("=", 1) for line in Path("brand.env").read_text().splitlines() if "=" in line and not line.startswith("#")
        )
        out = Path("packaging/linux") / f"{brand['MIDULIVE_APP_ID'].strip()}.png"

    # Círculo con un margen como el de los iconos de GNOME.
    mask = Image.new("L", (BIG, BIG), 0)
    margin = BIG * 0.06
    ImageDraw.Draw(mask).ellipse((margin, margin, BIG - margin, BIG - margin), fill=255)
    icon = Image.new("RGBA", (BIG, BIG), (0, 0, 0, 0))
    icon.paste(gradient(), (0, 0), mask)

    # Tres ondas: la del centro, la más larga; desfasadas para que fluyan.
    ink = Image.new("RGBA", (BIG, BIG), (0, 0, 0, 0))
    draw = ImageDraw.Draw(ink)
    width = BIG * 0.062
    amplitude = BIG * 0.045
    for dy, (x0, x1), phase in ((-0.17, (0.30, 0.70), 0.0), (0.0, (0.22, 0.78), 0.9), (0.17, (0.30, 0.70), 1.8)):
        wave(draw, BIG * (0.5 + dy), BIG * x0, BIG * x1, amplitude, width, phase)
    ink.putalpha(ImageChops.multiply(ink.getchannel("A"), mask))
    icon.alpha_composite(ink)

    out.parent.mkdir(parents=True, exist_ok=True)
    icon.resize((SIZE, SIZE), Image.LANCZOS).save(out, optimize=True)
    print(out)


if __name__ == "__main__":
    main()
