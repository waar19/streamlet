#!/usr/bin/env python3
"""Genera el icono de Streamlet (packaging/linux/<APP_ID>.png, 1024 px): una
«S» blanca en negrita con un punto de «en directo» arriba a la derecha, sobre un
cuadrado redondeado con degradado de coral a magenta. La forma es la de los
iconos de macOS: un «squircle» (superelipse, esquinas de curvatura continua) de
824 px en un lienzo de 1024, con una sombra suave debajo. Es distinto a
propósito del de Midulive (TRADEMARKS.md).

La letra es Noto Sans Bold (licencia OFL), del paquete fonts-noto-core.
Requiere Pillow.  Uso: ./scripts/make-linux-icon.py [salida.png]
"""
import math
import subprocess
import sys
from pathlib import Path

from PIL import Image, ImageChops, ImageDraw, ImageFilter, ImageFont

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


def squircle(size: int, inset: float, exponent: float = 5.0) -> Image.Image:
    """Máscara de una superelipse |x|^n + |y|^n = 1 centrada, a `inset` px del
    borde. Con n = 5 se parece a las esquinas continuas de los iconos de macOS."""
    half = size / 2 - inset
    points = []
    for i in range(2048):
        t = 2 * math.pi * i / 2048
        c, s = math.cos(t), math.sin(t)
        x = half * math.copysign(abs(c) ** (2 / exponent), c)
        y = half * math.copysign(abs(s) ** (2 / exponent), s)
        points.append((size / 2 + x, size / 2 + y))
    mask = Image.new("L", (size, size), 0)
    ImageDraw.Draw(mask).polygon(points, fill=255)
    return mask


def bold_font(size: int) -> ImageFont.FreeTypeFont:
    """Noto Sans Bold, por su ruta en Ubuntu o la que dé fontconfig."""
    path = Path("/usr/share/fonts/truetype/noto/NotoSans-Bold.ttf")
    if not path.exists():
        found = subprocess.run(["fc-match", "-f", "%{file}", "Noto Sans:bold"], capture_output=True, text=True).stdout
        if "NotoSans" not in found:
            sys.exit("Falta Noto Sans Bold: sudo apt install fonts-noto-core")
        path = Path(found)
    return ImageFont.truetype(str(path), size)


def main() -> None:
    out = Path(sys.argv[1]) if len(sys.argv) > 1 else None
    if out is None:
        brand = dict(
            line.split("=", 1) for line in Path("brand.env").read_text().splitlines() if "=" in line and not line.startswith("#")
        )
        out = Path("packaging/linux") / f"{brand['MIDULIVE_APP_ID'].strip()}.png"

    # Cuadrado redondeado de 824 px (100 de margen), como en la plantilla de
    # iconos de macOS, con una sombra suave y algo desplazada hacia abajo.
    mask = squircle(BIG, BIG * 100 / 1024)
    shadow = Image.new("RGBA", (BIG, BIG), (0, 0, 0, 0))
    shadow.putalpha(mask.point(lambda a: a * 0.35))
    shadow = ImageChops.offset(shadow, 0, round(BIG * 0.012)).filter(ImageFilter.GaussianBlur(BIG * 0.018))
    icon = Image.new("RGBA", (BIG, BIG), (0, 0, 0, 0))
    icon.alpha_composite(shadow)
    body = Image.new("RGBA", (BIG, BIG), (0, 0, 0, 0))
    body.paste(gradient(), (0, 0), mask)
    icon.alpha_composite(body)

    ink = Image.new("RGBA", (BIG, BIG), (0, 0, 0, 0))
    draw = ImageDraw.Draw(ink)
    # La «S», centrada por su caja real (no por la línea base).
    font = bold_font(round(BIG * 0.56))
    left, top, right, bottom = draw.textbbox((0, 0), "S", font=font)
    draw.text((BIG / 2 - (left + right) / 2, BIG / 2 - (top + bottom) / 2), "S", font=font, fill=WHITE)
    # Punto de «en directo» con un halo, arriba a la derecha de la letra.
    x, y, r = BIG * 0.70, BIG * 0.27, BIG * 0.055
    draw.ellipse((x - r * 1.6, y - r * 1.6, x + r * 1.6, y + r * 1.6), fill=(255, 255, 255, 90))
    draw.ellipse((x - r, y - r, x + r, y + r), fill=WHITE)
    ink.putalpha(ImageChops.multiply(ink.getchannel("A"), mask))
    icon.alpha_composite(ink)

    out.parent.mkdir(parents=True, exist_ok=True)
    icon.resize((SIZE, SIZE), Image.LANCZOS).save(out, optimize=True)
    print(out)


if __name__ == "__main__":
    main()
