"""Regenerate the native Mine Code Next icons from the SVG identity source.

Run with: python packages/identity/generate-mine-code-next-icons.py (requires Pillow).
"""

from io import BytesIO
from pathlib import Path
import struct

from PIL import Image, ImageDraw

ROOT = Path(__file__).resolve().parents[2]
DESKTOP = ROOT / "packages/desktop/apps/desktop/assets"
SIZE = 1024
image = Image.new("RGBA", (SIZE, SIZE), (0, 0, 0, 0))
draw = ImageDraw.Draw(image)
draw.rounded_rectangle((32, 32, 992, 992), radius=224, fill="#090e1b")
draw.rounded_rectangle((48, 48, 976, 976), radius=208, outline="#1c2940", width=12)

# Keep the icon's M silhouette and mint-to-violet signal gradient aligned with
# packages/identity/mine-code-next-icon.svg.
gradient = Image.new("RGBA", (SIZE, SIZE), (0, 0, 0, 0))
gradient_draw = ImageDraw.Draw(gradient)
stops = ((0.0, (80, 245, 208)), (0.52, (66, 216, 255)), (1.0, (158, 139, 255)))
for x in range(256, 769):
    p = (x - 256) / 512
    left, right = next((stops[i][1], stops[i + 1][1]) for i in range(len(stops) - 1) if stops[i][0] <= p <= stops[i + 1][0])
    start = next(stops[i][0] for i in range(len(stops) - 1) if stops[i][0] <= p <= stops[i + 1][0])
    end = next(stops[i + 1][0] for i in range(len(stops) - 1) if stops[i][0] <= p <= stops[i + 1][0])
    t = (p - start) / (end - start)
    color = tuple(round(a + (b - a) * t) for a, b in zip(left, right)) + (255,)
    gradient_draw.line((x, 280, x, 770), fill=color)
mask = Image.new("L", (SIZE, SIZE))
ImageDraw.Draw(mask).polygon(((256, 752), (256, 304), (392, 304), (512, 438), (632, 304), (768, 304), (768, 752), (640, 752), (640, 512), (512, 648), (384, 512), (384, 752)), fill=255)
image.alpha_composite(Image.composite(gradient, Image.new("RGBA", (SIZE, SIZE)), mask))
draw = ImageDraw.Draw(image)
draw.rounded_rectangle((416, 807, 608, 825), radius=9, fill="#42d8ff")
draw.ellipse((663, 807, 681, 825), fill="#9e8bff")


def icns_chunk(kind: bytes, content: bytes) -> bytes:
    return kind + struct.pack(">I", len(content) + 8) + content


for name in ("icon", "icon-prod", "icon-dev"):
    directory = DESKTOP / name
    directory.mkdir(parents=True, exist_ok=True)
    if name != "icon-prod":
        image.save(directory / "icon-1024.png")
    if name == "icon-prod":
        image.save(directory / "icon.icon/Assets/icon.png")
    image.resize((512, 512), Image.Resampling.LANCZOS).save(directory / "art-512.png")
    image.resize((512, 512), Image.Resampling.LANCZOS).save(directory / "icon.png")

    for size, filename in ((32, "32x32.png"), (64, "64x64.png"), (128, "128x128.png"), (256, "128x128@2x.png")):
        image.resize((size, size), Image.Resampling.LANCZOS).save(directory / filename)

    linux = directory / "linux"
    linux.mkdir(exist_ok=True)
    for size in (16, 22, 24, 32, 48, 64, 128, 256):
        image.resize((size, size), Image.Resampling.LANCZOS).save(linux / f"{size}.png", optimize=True)

    image.save(directory / "icon.ico", sizes=[(16, 16), (20, 20), (24, 24), (32, 32), (40, 40), (48, 48), (64, 64), (96, 96), (128, 128), (256, 256)])

    chunks = []
    for kind, size in ((b"icp4", 16), (b"icp5", 32), (b"icp6", 64), (b"ic07", 128), (b"ic08", 256), (b"ic09", 512), (b"ic10", 1024)):
        content = BytesIO()
        image.resize((size, size), Image.Resampling.LANCZOS).save(content, format="PNG")
        chunks.append(icns_chunk(kind, content.getvalue()))
    body = b"".join(chunks)
    (directory / "icon.icns").write_bytes(b"icns" + struct.pack(">I", len(body) + 8) + body)

    if name == "icon-prod":
        for size in (32, 64, 128):
            image.resize((size, size), Image.Resampling.LANCZOS).save(directory / f"{size}x{size}.png")
