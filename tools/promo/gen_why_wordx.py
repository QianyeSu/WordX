#!/usr/bin/env python3
"""Generate spacious 2x2 Bento 'Why WordX' Light/Dark SVGs via vectorcraft-cli."""

from __future__ import annotations

import json
import os
import subprocess
import sys

sys.dont_write_bytecode = True

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
ASSETS_DIR = os.path.join(ROOT, "docs", "assets")

THEMES = {
    "light": {
        "svg": os.path.join(ASSETS_DIR, "why-wordx.svg"),
        "png_name": "why-wordx-light.png",
        "card_bg": "#ffffff",
        "card_border": "#d6dbe4",
        "accent_bar": "#1e4e8c",
        "pill_bg": "#eef4fc",
        "pill_text": "#1e4e8c",
        "title": "#111113",
        "body": "#3f434a",
        "bullet_dot": "#2b579a",
        "icon_bg": "#e8effa",
        "icon_fg": "#1e4e8c",
        "divider": "#e6e9ef",
    },
    "dark": {
        "svg": os.path.join(ASSETS_DIR, "why-wordx-dark.svg"),
        "png_name": "why-wordx-dark.png",
        "card_bg": "#151a24",
        "card_border": "#2a3242",
        "accent_bar": "#60a5fa",
        "pill_bg": "#1c283d",
        "pill_text": "#93c5fd",
        "title": "#f2f1ee",
        "body": "#b7c0ce",
        "bullet_dot": "#60a5fa",
        "icon_bg": "#1c283d",
        "icon_fg": "#60a5fa",
        "divider": "#232a38",
    },
}

CARDS = [
    {
        "num": "01",
        "tag": "BYTE-SPAN ENGINE",
        "title": "Surgical by design",
        "lines": [
            "Descending UTF-8 byte-span XML patching",
            "Zero full-DOM re-serialization overhead",
            "Keeps mc:Ignorable & roots byte-identical",
        ],
    },
    {
        "num": "02",
        "tag": "9.9 MiB RSS · 50 MiB DOC",
        "title": "Streaming & lean",
        "lines": [
            "Raw ZIP passthrough for untouched media",
            "Single rolling *.backup_session.docx",
            "Atomic commit under 10 MiB peak RSS",
        ],
    },
    {
        "num": "03",
        "tag": "OMML · ZOTERO · XREF",
        "title": "Academic-grade fidelity",
        "lines": [
            "Native <m:oMath> & right-aligned #(n)",
            "Read-only Zotero SQLite & .bib / .ris",
            "Word-level redlines & bilingual xrefs",
        ],
    },
    {
        "num": "04",
        "tag": "50 TOOLS · SANDBOXED",
        "title": "Agent-ready MCP",
        "lines": [
            "Stdio JSON-RPC 2.0 with zero runtime deps",
            "Root-confined --allow-dir & --toolset",
            "Prompt-fenced --untrusted-fence & SHA-256",
        ],
    },
]


def rect_cmd(x: float, y: float, w: float, h: float, radius: float, fill: str | None, stroke: str | None = None, weight: float = 1.0) -> list[dict]:
    cmds: list[dict] = [
        {"command": "shape.rectangle", "params": {"x": x, "y": y, "width": w, "height": h, "radius": radius}}
    ]
    if fill:
        cmds.append({"command": "paint.setFill", "params": {"color": fill}})
    else:
        cmds.append({"command": "paint.setFill", "params": {"none": True}})
    if stroke:
        cmds.append({"command": "paint.setStroke", "params": {"color": stroke}})
        cmds.append({"command": "stroke.set", "params": {"weight": weight, "align": "inside"}})
    else:
        cmds.append({"command": "paint.setStroke", "params": {"none": True}})
    return cmds


def ellipse_cmd(x: float, y: float, w: float, h: float, fill: str | None, stroke: str | None = None, weight: float = 1.0) -> list[dict]:
    cmds: list[dict] = [
        {"command": "shape.ellipse", "params": {"x": x, "y": y, "width": w, "height": h}}
    ]
    if fill:
        cmds.append({"command": "paint.setFill", "params": {"color": fill}})
    else:
        cmds.append({"command": "paint.setFill", "params": {"none": True}})
    if stroke:
        cmds.append({"command": "paint.setStroke", "params": {"color": stroke}})
        cmds.append({"command": "stroke.set", "params": {"weight": weight}})
    else:
        cmds.append({"command": "paint.setStroke", "params": {"none": True}})
    return cmds


def line_cmd(x1: float, y1: float, x2: float, y2: float, stroke: str, weight: float = 1.2) -> list[dict]:
    return [
        {"command": "shape.line", "params": {"x1": x1, "y1": y1, "x2": x2, "y2": y2}},
        {"command": "paint.setFill", "params": {"none": True}},
        {"command": "paint.setStroke", "params": {"color": stroke}},
        {"command": "stroke.set", "params": {"weight": weight, "cap": "round"}},
    ]


def text_cmd(x: float, y: float, text: str, size: float, font: str, style: str, color: str) -> dict:
    return {
        "command": "text.create",
        "params": {
            "x": x,
            "y": y,
            "text": text,
            "size": size,
            "font": font,
            "style": style,
            "color": color,
        },
    }


def card_icon_motif(idx: int, ix: float, iy: float, fg: str) -> list[dict]:
    """Minimal geometric motif centered inside a 28x28 box at (ix, iy)."""
    cmds: list[dict] = []
    if idx == 0:
        # < /> span brackets
        cmds.extend(line_cmd(ix + 10, iy + 8, ix + 5, iy + 14, fg, 1.8))
        cmds.extend(line_cmd(ix + 5, iy + 14, ix + 10, iy + 20, fg, 1.8))
        cmds.extend(line_cmd(ix + 18, iy + 8, ix + 23, iy + 14, fg, 1.8))
        cmds.extend(line_cmd(ix + 23, iy + 14, ix + 18, iy + 20, fg, 1.8))
        cmds.extend(line_cmd(ix + 15.5, iy + 7, ix + 12.5, iy + 21, fg, 1.6))
    elif idx == 1:
        # Stacked streaming bars
        cmds.extend(line_cmd(ix + 6, iy + 9, ix + 22, iy + 9, fg, 2.0))
        cmds.extend(line_cmd(ix + 6, iy + 14, ix + 18, iy + 14, fg, 2.0))
        cmds.extend(line_cmd(ix + 6, iy + 19, ix + 22, iy + 19, fg, 2.0))
    elif idx == 2:
        # Document / formula frame
        cmds.extend(rect_cmd(ix + 7, iy + 5.5, 14, 17, 2.5, None, fg, 1.6))
        cmds.extend(line_cmd(ix + 10.5, iy + 11, ix + 17.5, iy + 11, fg, 1.5))
        cmds.extend(line_cmd(ix + 10.5, iy + 15.5, ix + 16, iy + 15.5, fg, 1.5))
    else:
        # Shield / MCP hexagon-dot node
        cmds.extend(rect_cmd(ix + 7, iy + 6, 14, 16, 4.0, None, fg, 1.6))
        cmds.extend(ellipse_cmd(ix + 11.5, iy + 11.5, 5, 5, fg, None))
    return cmds


def build_commands(palette: dict) -> list[dict]:
    cmds: list[dict] = [
        {
            "command": "file.new",
            "params": {
                "width": 960,
                "height": 444,
                "units": "Pixels",
                "backgroundContents": "transparent",
                "colorMode": "rgb",
            },
        }
    ]

    # 2x2 grid: 960 = 12 + 458 + 20 + 458 + 12; 444 = 12 + 200 + 20 + 200 + 12
    cols_x = [12, 490]
    rows_y = [12, 232]
    card_w = 458
    card_h = 200

    for i, card in enumerate(CARDS):
        cx = cols_x[i % 2]
        cy = rows_y[i // 2]

        # Outer card rounded rectangle
        cmds.extend(rect_cmd(cx, cy, card_w, card_h, 12, palette["card_bg"], palette["card_border"], 1.2))
        # Crisp left accent stripe inside card
        cmds.extend(rect_cmd(cx + 14, cy + 20, 4, 46, 2, palette["accent_bar"], None))

        # Eyebrow pill (Menlo 10.5pt ~6.32px/char + 20px symmetric horizontal padding)
        tag_label = f"{card['num']} · {card['tag']}"
        pill_w = round(len(tag_label) * 6.32 + 20)
        cmds.extend(rect_cmd(cx + 30, cy + 20, pill_w, 22, 6, palette["pill_bg"], None))
        cmds.append(text_cmd(cx + 40, cy + 34.5, tag_label, 10.5, "Menlo", "Bold", palette["pill_text"]))

        # Subtle vector icon motif top-right
        ix = cx + card_w - 50
        iy = cy + 19
        cmds.extend(rect_cmd(ix, iy, 28, 28, 8, palette["icon_bg"], None))
        cmds.extend(card_icon_motif(i, ix, iy, palette["icon_fg"]))

        # Card Heading
        cmds.append(text_cmd(cx + 30, cy + 68, card["title"], 19.5, "Helvetica Neue", "Bold", palette["title"]))

        # Hairline divider
        cmds.extend(line_cmd(cx + 30, cy + 84, cx + card_w - 28, cy + 84, palette["divider"], 1.0))

        # 3 spacious bullet rows with wide breathing room
        for li, line_text in enumerate(card["lines"]):
            ly = cy + 114 + li * 28
            cmds.extend(ellipse_cmd(cx + 32, ly - 6.5, 5, 5, palette["bullet_dot"], None))
            cmds.append(text_cmd(cx + 46, ly, line_text, 13.5, "Helvetica Neue", "Regular", palette["body"]))

    return cmds


def main() -> None:
    scratch_dir = os.environ.get("WORDX_PROMO_TMP", "/tmp")
    os.makedirs(ASSETS_DIR, exist_ok=True)
    for name, palette in THEMES.items():
        cmds = build_commands(palette)
        preview_png = os.path.join(scratch_dir, palette["png_name"])
        proc = subprocess.run(
            [
                "vectorcraft-cli",
                "--safe-mode",
                "run",
                "--commands",
                "-",
                "--export",
                palette["svg"],
                "--export",
                preview_png,
                "--scale",
                "2",
            ],
            input=json.dumps(cmds),
            text=True,
            capture_output=True,
            check=True,
        )
        print(f"[{name}] exported {palette['svg']} & {preview_png}")
        for line in proc.stdout.strip().splitlines()[-3:]:
            if line.strip():
                print(" ", line[:220])


if __name__ == "__main__":
    main()
