#!/usr/bin/env python3
"""Render high-definition Style 5 (Orbit Pulse) SVG icons into src-tauri/icons/.

Produces:
- App icons: 32x32.png, 128x128.png, 128x128@2x.png (256), icon.png (512), icon.icns (128/256/512/1024)
- macOS Retina Tray Template icons (88x88 @4x, razor-sharp on Retina 2x/3x displays)
- Windows 11 HiDPI Tray icons (128x128, crisp at 100%-250% DPI scaling)
"""

import struct
import subprocess
import tempfile
from pathlib import Path

ROOT = Path("/home/antigravity/LesMeilleurs/wps-gdrive-sync")
ICONS_DIR = ROOT / "src-tauri" / "icons"
ICONS_DIR.mkdir(parents=True, exist_ok=True)


def make_app_svg(c1: str, c2: str, rx: float = 5.4, inset: float = 1.6) -> str:
    size = 24.0 - inset * 2
    return f"""<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24">
  <defs>
    <linearGradient id="bg" x1="{inset}" y1="{inset}" x2="{24-inset}" y2="{24-inset}" gradientUnits="userSpaceOnUse">
      <stop offset="0%" stop-color="{c1}"/>
      <stop offset="100%" stop-color="{c2}"/>
    </linearGradient>
  </defs>
  <rect x="{inset}" y="{inset}" width="{size}" height="{size}" rx="{rx}" fill="url(#bg)"/>
  <path d="M6.4 10.5A5.8 5.8 0 0 1 16.6 8.2" fill="none" stroke="#FFFFFF" stroke-width="1.85" stroke-linecap="round"/>
  <path d="M17.1 5.6v2.9h-2.9" fill="none" stroke="#FFFFFF" stroke-width="1.85" stroke-linecap="round" stroke-linejoin="round"/>
  <path d="M17.6 13.5A5.8 5.8 0 0 1 7.4 15.8" fill="none" stroke="#FFFFFF" stroke-width="1.85" stroke-linecap="round"/>
  <path d="M6.9 18.4v-2.9h2.9" fill="none" stroke="#FFFFFF" stroke-width="1.85" stroke-linecap="round" stroke-linejoin="round"/>
  <rect x="10.2" y="10.2" width="3.6" height="3.6" rx="0.9" transform="rotate(45 12 12)" fill="#FFFFFF"/>
</svg>"""


# macOS Menu Bar Template SVGs (pure black #000000 with alpha; macOS renders adaptive white/black)
MAC_TEMPLATE_NORMAL = """<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24">
  <path d="M5.1 10.2A7.15 7.15 0 0 1 17.65 7.35" fill="none" stroke="#000000" stroke-width="2.0" stroke-linecap="round"/>
  <path d="M18.15 4.25v3.5h-3.5" fill="none" stroke="#000000" stroke-width="2.0" stroke-linecap="round" stroke-linejoin="round"/>
  <path d="M18.9 13.8A7.15 7.15 0 0 1 6.35 16.65" fill="none" stroke="#000000" stroke-width="2.0" stroke-linecap="round"/>
  <path d="M5.85 19.75v-3.5h3.5" fill="none" stroke="#000000" stroke-width="2.0" stroke-linecap="round" stroke-linejoin="round"/>
  <rect x="9.65" y="9.65" width="4.7" height="4.7" rx="1.15" transform="rotate(45 12 12)" fill="#000000"/>
</svg>"""

MAC_TEMPLATE_PAUSED = """<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24">
  <g opacity="0.45" fill="none" stroke="#000000" stroke-width="1.95" stroke-linecap="round" stroke-linejoin="round">
    <path d="M5.1 10.2A7.15 7.15 0 0 1 17.65 7.35"/>
    <path d="M18.15 4.25v3.5h-3.5"/>
    <path d="M18.9 13.8A7.15 7.15 0 0 1 6.35 16.65"/>
    <path d="M5.85 19.75v-3.5h3.5"/>
  </g>
  <rect x="9.3" y="8.6" width="2.1" height="6.8" rx="0.95" fill="#000000"/>
  <rect x="12.6" y="8.6" width="2.1" height="6.8" rx="0.95" fill="#000000"/>
</svg>"""


def rasterize(svg_str: str, size: int, out_path: Path) -> bytes:
    with tempfile.NamedTemporaryFile("w", suffix=".svg", delete=False, encoding="utf-8") as f:
        f.write(svg_str)
        svg_file = Path(f.name)
    try:
        subprocess.run(
            ["rsvg-convert", "-w", str(size), "-h", str(size), str(svg_file), "-o", str(out_path)],
            check=True,
        )
        return out_path.read_bytes()
    finally:
        svg_file.unlink(missing_ok=True)


def write_icns(chunks: list[tuple[bytes, bytes]], out_path: Path) -> None:
    body = b"".join(tag + struct.pack(">I", 8 + len(data)) + data for tag, data in chunks)
    header = b"icns" + struct.pack(">I", 8 + len(body))
    out_path.write_bytes(header + body)


def main() -> None:
    app_svg = make_app_svg("#2563EB", "#10B981", rx=5.2, inset=1.5)

    # App icons (standard + Retina)
    rasterize(app_svg, 32, ICONS_DIR / "32x32.png")
    p128 = rasterize(app_svg, 128, ICONS_DIR / "128x128.png")
    p256 = rasterize(app_svg, 256, ICONS_DIR / "128x128@2x.png")
    p512 = rasterize(app_svg, 512, ICONS_DIR / "icon.png")
    p1024_tmp = ICONS_DIR / "_tmp_1024.png"
    p1024 = rasterize(app_svg, 1024, p1024_tmp)
    p1024_tmp.unlink(missing_ok=True)

    write_icns(
        [(b"ic07", p128), (b"ic08", p256), (b"ic09", p512), (b"ic10", p1024)],
        ICONS_DIR / "icon.icns",
    )

    # Multi-size Windows ICO via png-to-ico (already in node_modules)
    p48_tmp = ICONS_DIR / "_tmp_48.png"
    rasterize(app_svg, 48, p48_tmp)
    subprocess.run(
        [
            "node",
            "-e",
            (
                "import('png-to-ico').then(async ({default: pngToIco}) => {"
                "const fs = await import('fs');"
                "const buf = await pngToIco(['src-tauri/icons/128x128@2x.png']);"
                "fs.writeFileSync('src-tauri/icons/icon.ico', buf);"
                "});"
            ),
        ],
        cwd=ROOT,
        check=True,
    )
    p48_tmp.unlink(missing_ok=True)

    # macOS Retina Tray Template icons (88x88 @4x for razor-sharp menu bar rendering)
    rasterize(MAC_TEMPLATE_NORMAL, 44, ICONS_DIR / "trayTemplate.png")
    rasterize(MAC_TEMPLATE_NORMAL, 88, ICONS_DIR / "trayTemplate@2x.png")
    rasterize(MAC_TEMPLATE_PAUSED, 88, ICONS_DIR / "trayTemplate-paused.png")

    # Windows 11 HiDPI Tray icons (128x128)
    rasterize(make_app_svg("#2563EB", "#10B981", rx=5.5, inset=1.0), 128, ICONS_DIR / "tray-win.png")
    rasterize(make_app_svg("#2563EB", "#06B6D4", rx=5.5, inset=1.0), 128, ICONS_DIR / "tray-syncing.png")
    rasterize(make_app_svg("#F59E0B", "#D97706", rx=5.5, inset=1.0), 128, ICONS_DIR / "tray-paused.png")
    rasterize(make_app_svg("#EF4444", "#B91C1C", rx=5.5, inset=1.0), 128, ICONS_DIR / "tray-error.png")

    print("Rendered all HD Style 5 (Orbit Pulse) icons into src-tauri/icons/!")


if __name__ == "__main__":
    main()
