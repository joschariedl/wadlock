#!/usr/bin/env python3
"""Fail fast when a captured website screenshot is blank or mostly empty.

The capture script runs this over all twelve deterministic scenes so an empty
content panel (for example a stale scroll offset past the page content) or a
blank render can never be merged into main automatically.
"""

from __future__ import annotations

import sys
from pathlib import Path

from PIL import Image, ImageFilter

EXPECTED = [
    "01-library",
    "02-profile-overview",
    "03-profile-load-order",
    "04-profile-artwork",
    "05-profile-keymap",
    "06-mod-library",
    "07-map-library",
    "08-map-library-files",
    "09-options-video",
    "10-mod-options",
    "11-settings",
    "12-engine-iwads",
]
SIZE = (1920, 1200)
# Sidebar is ~310 px wide at 1920; the remaining area must contain readable UI.
CONTENT_LEFT = 330


def check(path: Path) -> list[str]:
    errors: list[str] = []
    if not path.is_file():
        return [f"missing {path.name}"]
    try:
        image = Image.open(path).convert("L")
    except Exception as exc:  # pragma: no cover - corrupt capture
        return [f"{path.name}: cannot decode ({exc})"]
    if image.size != SIZE:
        errors.append(f"{path.name}: unexpected size {image.size}, expected {SIZE}")
        return errors
    content = image.crop((CONTENT_LEFT, 0, image.width, image.height))
    histogram = content.histogram()
    total = max(1, sum(histogram))
    bright_fraction = sum(histogram[60:]) / total
    edges = content.filter(ImageFilter.FIND_EDGES)
    pixels = edges.get_flattened_data() if hasattr(edges, "get_flattened_data") else edges.getdata()
    edge_fraction = sum(1 for value in pixels if value > 40) / total
    if bright_fraction < 0.003 or edge_fraction < 0.0035:
        errors.append(
            f"{path.name}: content appears empty "
            f"(bright={bright_fraction:.4f}, edges={edge_fraction:.4f})"
        )
    return errors


def main() -> int:
    if len(sys.argv) != 2:
        print(f"Usage: {sys.argv[0]} <screenshot-dir>", file=sys.stderr)
        return 2
    root = Path(sys.argv[1])
    errors: list[str] = []
    for scene in EXPECTED:
        errors.extend(check(root / f"{scene}.png"))
    if errors:
        for error in errors:
            print(f"Screenshot check failed: {error}", file=sys.stderr)
        return 1
    print(f"Verified {len(EXPECTED)} rendered screenshots.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
