#!/usr/bin/env python3
"""Build the isolated demo library used by the automated release screenshots.

The checked-in `tools/screenshot-demo/` fixture carries only the demo state
template and the pre-rendered artwork PNGs. This script materialises a fresh
`WADLOCK_HOME` at the requested destination and generates tiny valid placeholder
WAD/PK3/mod files on the fly, so CI never needs the author's real 1+ GB mod
library and the screenshots never touch the real WADlock library.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shutil
import stat
import sys
import zipfile
from pathlib import Path

FIXTURE_DIR = Path(__file__).resolve().parent / "screenshot-demo"
PLACEHOLDER_ENGINE = "UZDoom-5.0.4-x86_64.AppImage"


def minimal_iwad(path: Path, family: str) -> None:
    """Write a minimal valid IWAD (header + a couple of lump names)."""
    lumps = ["MAP01"] if family == "doom2" else ["E1M1", "MAP01"]
    # Build a valid directory with zero-length data sections.
    data_start = 12
    directory_offset = data_start
    directory = bytearray()
    for name in lumps:
        encoded = name.encode("ascii")[:8].ljust(8, b"\0")
        directory += data_start.to_bytes(4, "little")
        directory += (0).to_bytes(4, "little")
        directory += encoded
    payload = b"IWAD" + len(lumps).to_bytes(4, "little") + directory_offset.to_bytes(4, "little")
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(payload + bytes(directory))


def synthetic_project_brutality(path: Path) -> None:
    """Write a compact PK3 with 270 discoverable mod options."""
    first = [
        ("SpawnBalance", "int", "666", "How monster and item spawns are determined."),
        ("levelsToPlay", "int", "32", "Number of levels in the mapset you're playing. Only affects Dynamic and Tiered Progression modes."),
        ("pb_NoUpgrades", "bool", "false", "Backpacks spawn weapon upgrades."),
        ("pb_mg_42_chaingun_spawn", "bool", "false", "MG 42 can spawn outside of maps with Wolfenstein SS."),
        ("pb_SSGRandomSpawn", "bool", "false", "Super Shotguns have a chance to replace Shotguns."),
        ("pb_chainsaw_filter", "int", "0", "Chainsaw-tier spawn flags."),
        ("pb_shotgun_filter", "int", "0", "Shotgun-tier spawn flags."),
        ("pb_pistol_filter", "int", "0", "Pistol-tier spawn flags."),
    ]
    total = 269
    filler = total - len(first)
    cvar_lines = []
    tooltip_lines = ["[enu default]"]
    for name, kind, default, desc in first:
        cvar_lines.append(f"server {kind} {name} = {default};")
        tooltip_lines.append(f'tip_{name} = "{desc}";')
    for index in range(filler):
        name = f"pb_demo_option_{index:03d}"
        cvar_lines.append(f"server int {name} = {index % 4};")
        tooltip_lines.append(f'tip_{name} = "Demo Project Brutality option {index + 1}.";')

    menudef = """
AddOptionMenu "OptionsMenu"
{
    Submenu "Project Brutality Settings", "PBSettings"
}

OptionMenu "PBSettings"
{
    Title "$PB_DEMO_SETTINGS"
    Submenu "Spawn Settings", "PB_SpawnOptions"
    Submenu "Weapon Settings", "PB_WeaponSpawns"
}

OptionMenu "PB_SpawnOptions"
{
    Title "$PB_SPAWN_OPTIONS"
    Option "Spawn Rules", "SpawnBalance", "PBSpawnChoices"
    Slider "Levels In Mapset", "levelsToPlay", 4, 512, 4
    StaticText ""
    Submenu "Configure Weapon Spawns", "PB_WeaponSpawns"
    Submenu "Configure Monster Spawns", "PB_MonsterSpawns"
}

OptionMenu "PB_WeaponSpawns"
{
    Title "Configure Weapon Spawns"
    Option "Backpacks Spawn Upgrades", "pb_NoUpgrades", "OffOn"
    Option "MG-42 Outside Of Wolfenstein Maps", "pb_mg_42_chaingun_spawn", "OnOff"
    Option "Super Shotguns in Shotgun Spawner", "pb_SSGRandomSpawn", "OnOff"
    FlagOption "Fire Axe", "pb_chainsaw_filter", "OffOn", 0
    FlagOption "Flame Thrower", "pb_chainsaw_filter", "OffOn", 1
    FlagOption "Combat Shotgun", "pb_shotgun_filter", "OffOn", 0
    FlagOption "Pistol Upgrade", "pb_pistol_filter", "OffOn", 0
}

OptionMenu "PB_MonsterSpawns"
{
    Title "Configure Monster Spawns"
    Option "Demo Monster Option 1", "pb_demo_option_000", "OnOff"
    Option "Demo Monster Option 2", "pb_demo_option_001", "OnOff"
}
"""
    language = """[enu default]
PB_DEMO_SETTINGS = "Project Brutality Settings";
PB_SPAWN_OPTIONS = "Spawn Settings";
"""
    keyconf = """addmenukey "Toggle Automatic Doors" +pb_demo_doors
defaultbind T +pb_demo_doors
"""
    path.parent.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(path, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=9) as archive:
        archive.writestr("Project_Brutality-PB_Staging/CVARINFO", "\n".join(cvar_lines) + "\n")
        archive.writestr("Project_Brutality-PB_Staging/MENUDEF.txt", menudef)
        archive.writestr("Project_Brutality-PB_Staging/language.enu", language)
        archive.writestr("Project_Brutality-PB_Staging/LANGUAGE.tooltips", "\n".join(tooltip_lines) + "\n")
        archive.writestr("Project_Brutality-PB_Staging/KEYCONF.txt", keyconf)


def synthetic_pk3(path: Path) -> None:
    """Write a compact PK3 exposing the map slots listed in the state template."""
    name = path.name
    maps: list[str] = []
    extras: list[str] = []
    if name == "Ashes2063Enriched2_23.pk3":
        maps = [f"MAP{i:02d}" for i in range(0, 10)] + [f"MAP{i}" for i in range(50, 55)]
        extras = ["mapinfo.txt"]
    elif name == "AshesAfterglow1_16.pk3":
        maps = [f"MAP{i:02d}" for i in range(10, 30)]
    elif name == "AshesHardReset_105.pk3":
        maps = [f"MAP{i:02d}" for i in range(1, 15)]
    elif name == "lightmodepatch.pk3":
        extras = ["mapinfo.txt"]
    elif name == "Doom2_Reloaded.pk3":
        maps = [f"MAP{i:02d}" for i in range(1, 9)]
        extras = ["readme.txt"]
    elif name == "Plutonia_Redux.pk3":
        maps = [f"MAP{i:02d}" for i in range(1, 10)]
        extras = ["readme.txt"]
    else:
        extras = ["readme.txt"]
    path.parent.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(path, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=9) as archive:
        for map_name in maps:
            archive.writestr(f"maps/{map_name}.wad", b"")
        for extra in extras:
            # Include the filename so placeholder mods have distinct hashes.
            archive.writestr(extra, f"demo: {name}\n".encode())


def update_metadata(state: dict, root: Path) -> None:
    """Point state metadata at the generated placeholder files."""
    stats: dict[str, dict] = {}
    for entry in state.get("mod_library", []):
        path = Path(entry["path"].replace("@ROOT@", str(root)))
        if path.is_file():
            raw = path.read_bytes()
            st = path.stat()
            entry.update(
                size=len(raw),
                sha256=hashlib.sha256(raw).hexdigest(),
                file_mtime=st.st_mtime_ns,
                file_ctime=st.st_ctime_ns,
            )
            stats[entry["path"]] = {
                "size": len(raw),
                "sha256": hashlib.sha256(raw).hexdigest(),
                "file_mtime": st.st_mtime_ns,
                "file_ctime": st.st_ctime_ns,
            }
    for profile in state.get("profiles", []):
        for entry in profile.get("mods", []):
            if entry["path"] in stats:
                entry.update(stats[entry["path"]])


def source_artwork_version() -> int | None:
    """Read ARTWORK_VERSION from the checkout when available so a stale demo
    fixture fails loudly instead of silently regenerating placeholder art."""
    source = Path(__file__).resolve().parent.parent / "crates/wadlock-core/src/artwork.rs"
    if not source.is_file():
        return None
    match = re.search(r"pub const ARTWORK_VERSION: u32 = (\d+);", source.read_text())
    return int(match.group(1)) if match else None


def build(dest: Path) -> None:
    dest = dest.resolve()
    if dest.exists():
        shutil.rmtree(dest)
    config_dir = dest / "config"
    data_dir = dest / "data"
    for folder in (
        config_dir,
        data_dir / "artwork",
        data_dir / "mods",
        data_dir / "wads",
        data_dir / "engines",
        data_dir / "profiles",
        data_dir / "logs",
        dest / "cache",
        dest / "xdg-data",
    ):
        folder.mkdir(parents=True, exist_ok=True)

    # Artwork fixture
    shutil.copytree(FIXTURE_DIR / "artwork", data_dir / "artwork", dirs_exist_ok=True)

    # Engine placeholder (must exist and be executable for resolve_engine)
    engine = data_dir / "engines" / PLACEHOLDER_ENGINE
    engine.write_text("#!/bin/sh\nexit 0\n")
    engine.chmod(engine.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)

    # Placeholder IWADs
    template = json.loads(
        (FIXTURE_DIR / "state.json").read_text().replace("@ROOT@", str(dest))
    )
    expected_version = source_artwork_version()
    if expected_version is not None:
        stale = [
            item.get("title") or item.get("name") or item.get("id")
            for item in template.get("profiles", []) + template.get("iwads", [])
            if item.get("artwork_version") != expected_version
        ]
        if stale:
            raise SystemExit(
                "Screenshot demo artwork fixture is stale for ARTWORK_VERSION "
                f"{expected_version} ({', '.join(map(str, stale))}); refresh "
                "tools/screenshot-demo/artwork and state.json before capturing."
            )
    for iwad in template["iwads"]:
        family = iwad.get("game", "doom2")
        path = Path(iwad["path"])
        minimal_iwad(path, family)

    # Placeholder mods
    for entry in template["mod_library"]:
        path = Path(entry["path"])
        if path.name == "project-brutality.zip":
            synthetic_project_brutality(path)
        else:
            synthetic_pk3(path)

    update_metadata(template, dest)
    (config_dir / "state.json").write_text(json.dumps(template, indent=2) + "\n")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("destination", type=Path, help="Temporary WADLOCK_HOME directory to create")
    args = parser.parse_args()
    build(args.destination)
    print(f"Prepared screenshot demo library at {args.destination.resolve()}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
