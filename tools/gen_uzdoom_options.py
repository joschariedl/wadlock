#!/usr/bin/env python3
"""Generate WADlock's bundled UZDoom options catalog.

The catalog is built from a UZDoom release's own metadata so the GUI mirrors
the engine's menus instead of maintaining a hand-written list:

  * menudef.txt   -- option menu layout (labels, cvars, choices, ranges) from
                     `wadscr/static/menudef.txt` or `uzdoom.pk3`
  * language.csv  -- English strings (the `default` column) from `uzdoom.pk3`
  * cvarsearch    -- output of `uzdoom +cvarsearch +quit` using a fresh config;
                     supplies default values and cvar descriptions

Descriptions are completed/overridden from `uzdoom-option-descriptions.json`
next to this script (curated from UZDoom source/cvarsearch, archived ZDoom wiki
pages and manual checks for newer UZDoom options).

Usage:
  python3 tools/gen_uzdoom_options.py \
      --menudef wadsrc/static/menudef.txt \
      --language language.csv \
      --cvarsearch cvarsearch.txt \
      --out crates/wadlock-core/assets/uzdoom-options.json

The generated JSON is checked in, so building WADlock does not need UZDoom's
sources. Re-run this script when bumping the supported UZDoom version.
"""
import argparse
import csv
import json
import math
import re
import sys
from collections import Counter, OrderedDict
from pathlib import Path

# Curated, user-facing descriptions for every engine option. Kept beside this
# script so regenerating the catalog from UZDoom metadata preserves the
# completed descriptions (most UZDoom cvars have no description in cvarsearch).
DESCRIPTIONS_FILE = Path(__file__).with_name("uzdoom-option-descriptions.json")


def load_descriptions():
    if not DESCRIPTIONS_FILE.is_file():
        return {}
    raw = json.loads(DESCRIPTIONS_FILE.read_text(encoding="utf-8"))
    return {
        key.lower(): value.strip()
        for key, value in raw.items()
        if isinstance(value, str) and value.strip()
    }

# ---------- text helpers ----------


def clean_text(text):
    """Drop UZDoom's two-character text colour escapes (\\ca, \\cj, ...)."""
    if not text:
        return text
    return re.sub(r"\\c.", "", text)


def strip_comments(text):
    out = []
    i = 0
    n = len(text)
    in_str = False
    in_line = False
    in_block = False
    while i < n:
        c = text[i]
        nx = text[i + 1] if i + 1 < n else ""
        if in_line:
            if c == "\n":
                in_line = False
                out.append(c)
            i += 1
            continue
        if in_block:
            if c == "*" and nx == "/":
                in_block = False
                i += 2
                continue
            if c == "\n":
                out.append(c)
            i += 1
            continue
        if in_str:
            out.append(c)
            if c == "\\" and i + 1 < n:
                out.append(nx)
                i += 2
                continue
            if c == '"':
                in_str = False
            i += 1
            continue
        if c == '"':
            in_str = True
            out.append(c)
            i += 1
            continue
        if c == "/" and nx == "/":
            in_line = True
            i += 2
            continue
        if c == "/" and nx == "*":
            in_block = True
            i += 2
            continue
        out.append(c)
        i += 1
    return "".join(out)


def load_lang(path):
    rows = list(csv.reader(open(path, newline="", encoding="utf-8", errors="replace")))
    hdr = rows[0]
    di = hdr.index("default")
    ii = hdr.index("Identifier")
    lang = {}
    for r in rows[1:]:
        if len(r) <= max(di, ii):
            continue
        k = r[ii].strip()
        v = r[di].strip()
        if k and v and k not in lang:
            lang[k] = v
    return lang


def load_cvarsearch(path):
    out = {}
    for raw in open(path, encoding="utf-8", errors="replace"):
        line = re.sub(r"\x1b\[[0-9;]*m", "", raw).rstrip("\n").rstrip("\r")
        m = re.match(r"^([AUCS\-L*MX ]{0,7}) ?([A-Za-z0-9_.]+) = (.*)$", line)
        if not m:
            continue
        flags = m.group(1).strip()
        name = m.group(2)
        value = m.group(3)
        desc = None
        if ' // "' in value:
            value, rest = value.split(' // "', 1)
            if rest.endswith('"'):
                rest = rest[:-1]
            desc = rest
        out[name.lower()] = {"flags": flags, "default": value.strip(), "desc": desc}
    return out


def split_args(s):
    args = []
    cur = []
    in_str = False
    i = 0
    while i < len(s):
        c = s[i]
        if in_str:
            cur.append(c)
            if c == "\\" and i + 1 < len(s):
                cur.append(s[i + 1])
                i += 2
                continue
            if c == '"':
                in_str = False
            i += 1
            continue
        if c == '"':
            in_str = True
            cur.append(c)
            i += 1
            continue
        if c == ",":
            args.append("".join(cur).strip())
            cur = []
            i += 1
            continue
        cur.append(c)
        i += 1
    rest = "".join(cur).strip()
    if rest or args:
        args.append(rest)
    return args


def unquote(s):
    s = s.strip()
    if len(s) >= 2 and s[0] == '"' and s[-1] == '"':
        return s[1:-1]
    return s


def norm_value(v):
    v = unquote(v)
    try:
        f = float(v)
        if math.isfinite(f):
            if abs(f - round(f)) < 1e-9:
                return str(int(round(f)))
            return ("%.6f" % f).rstrip("0").rstrip(".")
    except ValueError:
        pass
    lv = v.lower()
    if lv in ("true", "false"):
        return lv
    return v


def infer_decimals_from_step(step):
    s = norm_value(step)
    if "." in s:
        return len(s.split(".")[1])
    return 0


def pretty_key(key):
    s = key
    for pre in (
        "OPTVAL_",
        "DSPLYMNU_",
        "VIDMNU_",
        "SNDMNU_",
        "MISCMNU_",
        "GMPLYMNU_",
        "CMPTMNU_",
        "HUDMNU_",
        "GLTEXMNU_",
        "GLLIGHTMNU_",
    ):
        if s.startswith(pre):
            s = s[len(pre) :]
    s = re.sub(r"[_\s]+", " ", s).strip().lower()
    return s[:1].upper() + s[1:] if s else key


# Strings that are missing from some UZDoom language.csv snapshots (localization
# in progress upstream). Kept short and only for user-visible labels we use.
LANG_FIXES = {
    "OPTVAL_NUKEDOPL3174": "Nuked OPL3 1.7.4",
    "GLMNU_TEXOPT": "Texture Options",
    "GLTEXMNU_TITLE": "Texture Options",
    "DSPLYMNU_TITLE": "Display Options",
    "MOUSEMNU_TITLE": "Mouse Options",
    "SNDMNU_TITLE": "Sound Options",
    "OPENALMNU_TITLE": "OpenAL Options",
    "MISCMNU_TITLE": "Miscellaneous Options",
    "AUTOMAPMNU_TITLE": "Automap Options",
    "MNU_PLAYERSETUP": "Player Setup",
    "MODMNU_TITLE": "Module Replayer Options",
}


class Resolver:
    def __init__(self, lang):
        self.lang = lang

    def __call__(self, tok):
        tok = unquote(tok)
        if tok.startswith("$"):
            k = tok[1:]
            return self.lang.get(k) or LANG_FIXES.get(k) or pretty_key(k)
        return tok


# Category order, ids, display names and one-line descriptions. Targets are
# lower-cased OptionMenu names from the root "OptionsMenu" submenu list.
CATEGORY_META = [
    (
        "videomodemenu",
        "video",
        "Video mode",
        "Fullscreen, resolution, vsync, frame rate and aspect ratio. On a Wayland desktop with fractional scaling, set Resolution to your monitor's native pixel size so the game is not cut off.",
    ),
    (
        "videooptions",
        "display",
        "Display & rendering",
        "Renderer backends, texture filtering, lighting, post-processing and screen display options.",
    ),
    (
        "gameplayoptions",
        "gameplay",
        "Gameplay",
        "Single-player, deathmatch and co-op rules.",
    ),
    (
        "newplayermenu",
        "player",
        "Player",
        "Autoaim, weapon behaviour and player preferences saved per game.",
    ),
    (
        "hudoptions",
        "hud",
        "HUD & messages",
        "Crosshair, HUD layout, messages, scoreboard, fonts and screen flashes.",
    ),
    (
        "automapoptions",
        "automap",
        "Automap",
        "Automap behaviour and colours.",
    ),
    (
        "soundoptions",
        "sound",
        "Sound & MIDI",
        "Volume, mixer, MIDI players, reverb and audio backends.",
    ),
    (
        "mouseoptions",
        "mouse",
        "Mouse",
        "Mouse look, sensitivity and button behaviour.",
    ),
    (
        "joystickoptions",
        "controller",
        "Controller",
        "Gamepads, joysticks and analog movement settings.",
    ),
    (
        "hapticsoptions",
        "haptics",
        "Haptics",
        "Rumble and haptic feedback strength.",
    ),
    (
        "accessibilityoptions",
        "accessibility",
        "Accessibility",
        "Tooltips, extra lighting and input assistance.",
    ),
    (
        "networkoptions",
        "network",
        "Network",
        "Multiplayer networking, prediction and latency tuning.",
    ),
    (
        "compatibilityoptions",
        "compatibility",
        "Compatibility",
        "Doom engine compatibility flags for actors, maps, physics, rendering and sound.",
    ),
    (
        "miscoptions",
        "misc",
        "Miscellaneous",
        "Miscellaneous engine, console and file browser behaviour.",
    ),
    (
        "customizecontrols",
        "controls",
        "Controls",
        "Keyboard layout preference. Key bindings themselves are edited in UZDoom's own Customize Controls menu.",
    ),
]

# Extra menus the engine opens via code rather than a Submenu entry.
EXTRA_GROUPS = {
    "videooptions": [("Vulkan options", "vkoptions")],
    "soundoptions": [
        ("MIDI synth · FluidSynth", "fluidsynthoptions"),
        ("MIDI synth · TiMidity", "timidityoptions"),
        ("MIDI synth · GUS", "gusoptions"),
        ("MIDI synth · WildMIDI", "wildmidioptions"),
        ("MIDI synth · OPL", "oploptions"),
        ("MIDI synth · ADL", "adloptions"),
        ("MIDI synth · OPN", "opnoptions"),
    ],
}

# Menus whose items are runtime-only editors rather than saved cvars.
DROP_TARGETS = {"reverbselect", "reverbnew", "reverbsave", "reverbsettings"}

GROUP_RENAMES = {
    "reverb environment editor": "Reverb editor",
}

BOOL_CHOICE_SETS = {"yesno", "noyes", "onoff", "offon"}

# Internal helper cvars shown in menus that are not persistent options.
SKIP_CVARS = {"menu_resolution_custom_width", "menu_resolution_custom_height"}

# Dynamic choices that UZDoom fills in at runtime (no static OptionValue).
NUMERIC_FALLBACKS = {
    "crosshair": {"min": 0, "max": 100, "step": 1, "decimals": 0},
}


def generate(menudef_path, lang_path, cvarsearch_path, version):
    lang = load_lang(lang_path)
    resolve = Resolver(lang)
    cvinfo = load_cvarsearch(cvarsearch_path)
    descriptions = load_descriptions()
    src = open(menudef_path, encoding="utf-8", errors="replace").read()
    lines = strip_comments(src).splitlines()

    def find_open_and_end(i):
        j = i
        while j < len(lines):
            if "{" in re.sub(r'"[^"]*"', '""', lines[j]):
                break
            j += 1
        if j >= len(lines):
            raise ValueError("no { after line %d" % i)
        depth = 0
        k = j
        seen = False
        while k < len(lines):
            s = re.sub(r'"[^"]*"', '""', lines[k])
            depth += s.count("{")
            seen = seen or "{" in s
            depth -= s.count("}")
            if seen and depth == 0:
                return j, k
            k += 1
        raise ValueError("unbalanced block from line %d" % i)

    # OptionValue blocks -> list of (value, label)
    option_values = {}
    # OptionString blocks -> list of (string value, label) for static string choices
    option_strings = {}
    for idx, l in enumerate(lines):
        s = l.strip()
        m = re.match(r"^OptionValue\s+(\"?)([A-Za-z0-9_]+)\1", s)
        if m:
            name = m.group(2)
            j, k = find_open_and_end(idx)
            entries = []
            for bl in lines[j + 1 : k]:
                bl = bl.strip()
                if not bl or "," not in bl:
                    continue
                val, label = bl.split(",", 1)
                entries.append((norm_value(val), resolve(label)))
            option_values[name.lower()] = entries
            continue
        m = re.match(r"^OptionString\s+(\"?)([A-Za-z0-9_]+)\1", s)
        if m:
            name = m.group(2)
            j, k = find_open_and_end(idx)
            entries = []
            for bl in lines[j + 1 : k]:
                bl = bl.strip()
                if not bl or "," not in bl:
                    continue
                val, label = bl.split(",", 1)
                entries.append((unquote(val), resolve(label)))
            option_strings[name.lower()] = entries

    # OptionMenu blocks
    menus = {}
    for idx, l in enumerate(lines):
        s = l.strip()
        m = re.match(r'^OptionMenu\s+("?)([A-Za-z0-9_]+)\1(.*)$', s)
        if not m:
            continue
        name = m.group(2)
        j, k = find_open_and_end(idx)
        menus[name.lower()] = {"name": name, "body": lines[j + 1 : k]}

    def parse_menu(key):
        body = menus[key]["body"]
        items = []
        stack = []
        pending = None
        last_item = None

        def cur_games():
            return stack[-1]["games"] if stack else None

        i = 0
        while i < len(body):
            s = body[i].strip()
            i += 1
            if not s:
                continue
            if s == "}":
                if stack:
                    stack.pop()
                continue
            if s.startswith("}") and "else" in s.lower():
                old = stack.pop() if stack else {"games": None}
                if re.match(r"^\}\s*else\s*\{", s, re.I):
                    stack.append({"games": old["games"]})
                else:
                    pending = {"games": old["games"]}
                continue
            mc = re.match(r"^(if\w*)\s*\((.*?)\)\s*(\{)?\s*$", s, re.I)
            if mc and mc.group(1).lower().startswith("if"):
                kind = mc.group(1).lower()
                args = [a.strip() for a in mc.group(2).split(",") if a.strip()]
                games = cur_games()
                if kind == "ifgame":
                    games = tuple(args)
                frame = {"games": games}
                if mc.group(3) == "{" or (i < len(body) and body[i].strip() == "{"):
                    if mc.group(3) != "{":
                        i += 1
                    stack.append(frame)
                else:
                    pending = frame
                continue
            if s == "{":
                stack.append(pending if pending else {"games": cur_games()})
                pending = None
                continue
            if s.startswith("} "):
                continue
            if pending:
                stack.append(pending)
                pending = None
            m = re.match(r"^([A-Za-z_]+)\s*(.*)$", s)
            if not m:
                continue
            kw = m.group(1).lower()
            rest = m.group(2)
            args = split_args(rest) if rest else []
            if kw == "tooltip":
                if last_item is not None and args and last_item.get("kw") != "submenu":
                    last_item["tooltip"] = resolve(args[0])
                continue
            item = None
            if kw == "option":
                if len(args) < 2:
                    continue
                label = resolve(args[0])
                cvar = unquote(args[1])
                choice = unquote(args[2]) if len(args) > 2 else None
                if not re.match(r"^[A-Za-z_][A-Za-z0-9_.]*$", cvar):
                    continue
                item = {
                    "kw": "option",
                    "label": label,
                    "cvar": cvar,
                    "choice": choice,
                    "games": cur_games(),
                }
            elif kw == "slider":
                if len(args) < 5:
                    continue
                try:
                    mn = float(unquote(args[2]))
                    mx = float(unquote(args[3]))
                    st = float(unquote(args[4]))
                    # The 6th argument is the engine's display precision; the stored
                    # value precision follows the step (e.g. 0.01 for volume sliders).
                    dec = infer_decimals_from_step(unquote(args[4]))
                except ValueError:
                    continue
                cvar = unquote(args[1])
                if not re.match(r"^[A-Za-z_][A-Za-z0-9_.]*$", cvar):
                    continue
                item = {
                    "kw": "slider",
                    "label": resolve(args[0]),
                    "cvar": cvar,
                    "min": mn,
                    "max": mx,
                    "step": st,
                    "decimals": dec,
                    "games": cur_games(),
                }
            elif kw == "scaleslider":
                if len(args) < 5:
                    continue
                try:
                    mn = float(unquote(args[2]))
                    mx = float(unquote(args[3]))
                    st = float(unquote(args[4]))
                except ValueError:
                    continue
                cvar = unquote(args[1])
                if not re.match(r"^[A-Za-z_][A-Za-z0-9_.]*$", cvar):
                    continue
                item = {
                    "kw": "slider",
                    "label": resolve(args[0]),
                    "cvar": cvar,
                    "min": mn,
                    "max": mx,
                    "step": st,
                    "decimals": infer_decimals_from_step(unquote(args[4])),
                    "games": cur_games(),
                }
            elif kw == "numberfield":
                if len(args) < 2:
                    continue
                cvar = unquote(args[1])
                try:
                    mn = float(unquote(args[2]))
                    mx = float(unquote(args[3]))
                except (ValueError, IndexError):
                    mn, mx = 0.0, 255.0
                item = {
                    "kw": "slider",
                    "label": resolve(args[0]),
                    "cvar": cvar,
                    "min": mn,
                    "max": mx,
                    "step": 1.0,
                    "decimals": 0,
                    "games": cur_games(),
                }
            elif kw == "autoaimslider":
                item = {
                    "kw": "slider",
                    "label": resolve(args[0]) if args else "Autoaim",
                    "cvar": "autoaim",
                    "min": 0.0,
                    "max": 100.0,
                    "step": 1.0,
                    "decimals": 0,
                    "games": cur_games(),
                }
            elif kw == "textfield":
                if len(args) < 2:
                    continue
                item = {
                    "kw": "text",
                    "label": resolve(args[0]),
                    "cvar": unquote(args[1]),
                    "games": cur_games(),
                }
            elif kw == "colorpicker":
                if len(args) < 2:
                    continue
                item = {
                    "kw": "color",
                    "label": resolve(args[0]),
                    "cvar": unquote(args[1]),
                    "games": cur_games(),
                }
            elif kw == "labeledsubmenu":
                if len(args) >= 3:
                    # "LabeledSubmenu label, cvar, picker-menu" is a file/path option
                    item = {
                        "kw": "text",
                        "label": resolve(args[0]),
                        "cvar": unquote(args[1]),
                        "games": cur_games(),
                    }
                elif len(args) >= 2:
                    item = {
                        "kw": "submenu",
                        "label": resolve(args[0]),
                        "target": unquote(args[1]).lower(),
                        "games": cur_games(),
                    }
            elif kw == "submenu":
                if len(args) < 2:
                    continue
                item = {
                    "kw": "submenu",
                    "label": resolve(args[0]),
                    "target": unquote(args[1]).lower(),
                    "games": cur_games(),
                }
            else:
                # Items with no persistent cvar: bindings, commands, player
                # setup widgets, runtime reverb editors, static text.
                last_item = None
                continue
            if item:
                if item["kw"] == "submenu":
                    last_item = None
                else:
                    last_item = item
                items.append(item)
        return items

    parsed = {k: parse_menu(k) for k in menus}

    def collect_menu(key, visited):
        direct = []
        groups = []
        if key in visited or key not in parsed:
            return direct, groups
        visited.add(key)
        for it in parsed[key]:
            if it["kw"] == "submenu":
                t = it["target"]
                if t == "joystickoptions":
                    # JoystickOptions is filled by code; its defaults menu has the real options.
                    t = "joystickoptionsdefaults"
                if t in DROP_TARGETS or t not in parsed or t in visited:
                    continue
                sub_direct, sub_groups = collect_menu(t, visited)
                label = GROUP_RENAMES.get(it["label"].lower(), it["label"])
                if sub_direct:
                    groups.append((label, sub_direct, t))
                for gl, go, gt in sub_groups:
                    groups.append((label + " · " + gl, go, gt))
            else:
                direct.append(it)
        return direct, groups

    # Traverse categories in CATEGORY_META order, using the OptionsMenu submenu
    # list for the top-level target -> label relationship.
    submenu_targets = [
        it["target"] for it in parsed.get("optionsmenu", []) if it["kw"] == "submenu"
    ]
    categories = []
    options_out = []
    seen_cvars = set()

    def add_option(opt, cat_id, group, tooltip):
        cvar = opt["cvar"]
        key = cvar.lower()
        if key in seen_cvars or key in SKIP_CVARS:
            return
        seen_cvars.add(key)
        info = cvinfo.get(key, {})
        raw_default = info.get("default")
        kw = opt["kw"]
        entry = {
            "cvar": cvar,
            "label": clean_text(opt["label"]),
            "cat": cat_id,
        }
        if group:
            entry["group"] = group
        desc = tooltip or ""
        cdesc = info.get("desc") or ""
        if cdesc and cdesc.strip().lower() != opt["label"].strip().lower() and len(cdesc.strip()) > 0:
            desc = cdesc.strip()
        desc = clean_text(desc)
        curated = descriptions.get(key)
        if curated:
            desc = curated
        if desc:
            entry["desc"] = desc

        if kw == "option":
            choice = opt.get("choice")
            ck = choice.lower() if choice else None
            choices = []
            bool_like = ck in BOOL_CHOICE_SETS if ck else False
            if ck and ck in option_values and option_values[ck]:
                for val, label in option_values[ck]:
                    if bool_like:
                        val = {"0": "false", "1": "true"}.get(val, val)
                    choices.append([val, clean_text(label)])
            elif ck and ck in option_strings and option_strings[ck]:
                for val, label in option_strings[ck]:
                    choices.append([val, clean_text(label)])
            elif key in NUMERIC_FALLBACKS:
                nb = NUMERIC_FALLBACKS[key]
                entry.update(
                    kind="number",
                    min=nb["min"],
                    max=nb["max"],
                    step=nb["step"],
                    decimals=nb["decimals"],
                )
                if raw_default is not None:
                    entry["default"] = norm_value(raw_default)
                elif bool_like:
                    entry["default"] = "false"
                options_out.append(entry)
                return
            if choices:
                entry["kind"] = "enum"
                entry["choices"] = choices
                values = {c[0] for c in choices}
                if raw_default is not None:
                    nd = norm_value(raw_default)
                    if nd in values:
                        entry["default"] = nd
                    else:
                        # numeric equality fallback (e.g. "1" vs "1.0")
                        matched = None
                        try:
                            rf = float(nd)
                            for c in choices:
                                try:
                                    if abs(float(c[0]) - rf) < 1e-9:
                                        matched = c[0]
                                        break
                                except ValueError:
                                    pass
                        except ValueError:
                            pass
                        if matched is not None:
                            entry["default"] = matched
                        else:
                            entry["default"] = nd
                elif bool_like:
                    entry["default"] = "false"
                else:
                    entry["default"] = choices[0][0]
                options_out.append(entry)
                return
            # Unknown/dynamic choices (device lists, languages without entries, ...):
            # expose as a plain text value.
            entry["kind"] = "text"
            if raw_default is not None:
                entry["default"] = raw_default
            options_out.append(entry)
            return
        if kw == "slider":
            entry["kind"] = "number"
            entry["min"] = opt["min"]
            entry["max"] = opt["max"]
            entry["step"] = opt["step"]
            entry["decimals"] = opt["decimals"]
            if raw_default is not None:
                try:
                    float(raw_default)
                    entry["default"] = norm_value(raw_default)
                except ValueError:
                    pass
            options_out.append(entry)
            return
        if kw == "color":
            entry["kind"] = "color"
            if raw_default is not None:
                entry["default"] = raw_default
            options_out.append(entry)
            return
        # text
        entry["kind"] = "text"
        if raw_default is not None:
            entry["default"] = raw_default
        options_out.append(entry)

    for target, cat_id, name, desc in CATEGORY_META:
        # JoystickOptions is filled by engine code; its defaults menu has the options.
        collect_target = "joystickoptionsdefaults" if target == "joystickoptions" else target
        visited = {"optionsmenu"}
        direct, groups = collect_menu(collect_target, visited)
        if cat_id == "video":
            # vid_defwidth / vid_defheight are driven by the resolution picker rather
            # than MenuDef rows, but they are real archived cvars and belong here so the
            # browser can edit them (mapped to WADlock's Resolution setting).
            direct = [
                {
                    "kw": "slider",
                    "label": "Resolution width",
                    "cvar": "vid_defwidth",
                    "min": 320.0,
                    "max": 16384.0,
                    "step": 1.0,
                    "decimals": 0,
                    "tooltip": "Native display width in pixels (vid_defwidth). WADlock's Resolution setting writes both width and height. On a Wayland desktop with fractional scaling, use your monitor's native resolution to avoid a clipped fullscreen window.",
                },
                {
                    "kw": "slider",
                    "label": "Resolution height",
                    "cvar": "vid_defheight",
                    "min": 240.0,
                    "max": 16384.0,
                    "step": 1.0,
                    "decimals": 0,
                    "tooltip": "Native display height in pixels (vid_defheight). WADlock's Resolution setting writes both width and height. On a Wayland desktop with fractional scaling, use your monitor's native resolution to avoid a clipped fullscreen window.",
                },
                {
                    "kw": "slider",
                    "label": "Monitor",
                    "cvar": "vid_adapter",
                    "min": 0.0,
                    "max": 32.0,
                    "step": 1.0,
                    "decimals": 0,
                    "tooltip": "Selects which display UZDoom opens on. 0 uses UZDoom's default/first monitor; other values select a monitor from UZDoom's display list. WADlock's monitor picker in setup and WADlock Settings updates this automatically.",
                },
            ] + direct
        for gname, gtarget in EXTRA_GROUPS.get(target, []):
            if gtarget in parsed and gtarget not in visited:
                sub_direct, sub_groups = collect_menu(gtarget, visited)
                if sub_direct:
                    groups.append((gname, sub_direct, gtarget))
                for gl, go, gt in sub_groups:
                    groups.append((gname + " · " + gl, go, gt))
        cat_options = []
        for opt in direct:
            add_option(opt, cat_id, "", opt.get("tooltip"))
        for gname, opts, _gt in groups:
            for opt in opts:
                add_option(opt, cat_id, gname, opt.get("tooltip"))
        categories.append({"id": cat_id, "name": name, "desc": desc})

    # Anything left from OptionsMenu targets not covered by CATEGORY_META
    # (future UZDoom additions): append under "Other".
    known = {t for t, _, _, _ in CATEGORY_META}
    leftover = []
    for t in submenu_targets:
        if t in known or t == "os_menu" or t in DROP_TARGETS:
            continue
        visited = {"optionsmenu"}
        direct, groups = collect_menu(t, visited)
        if direct or groups:
            leftover.append((t, direct, groups))
    if leftover:
        cat_id = "other"
        category_opts = []
        for t, direct, groups in leftover:
            for opt in direct:
                add_option(opt, cat_id, t, opt.get("tooltip"))
            for gname, opts, _gt in groups:
                for opt in opts:
                    add_option(opt, cat_id, gname, opt.get("tooltip"))
        # Only add the category if at least one option survived de-duplication.
        if any(o["cat"] == cat_id for o in options_out):
            categories.append(
                {
                    "id": cat_id,
                    "name": "Other",
                    "desc": "Additional UZDoom options.",
                }
            )

    # Order options by category order (already true) and group first-appearance.
    cat_order = {c["id"]: i for i, c in enumerate(categories)}
    group_order = {}
    for idx, o in enumerate(options_out):
        group_order.setdefault((o["cat"], o.get("group", "")), idx)
    options_out.sort(key=lambda o: (cat_order.get(o["cat"], 999), group_order[(o["cat"], o.get("group", ""))]))
    for option in options_out:
        if option["cvar"] == "gl_menu_blur":
            # -1 is UZDoom's map/game-info default sentinel, outside the 0..5
            # menu slider range; keep it inside the editable WADlock range.
            option["min"] = -1.0

    catalog = {
        "source": f"UZDoom {version}",
        "generated_by": "tools/gen_uzdoom_options.py",
        "categories": categories,
        "options": options_out,
    }
    return catalog


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--menudef", required=True)
    ap.add_argument("--language", required=True)
    ap.add_argument("--cvarsearch", required=True)
    ap.add_argument("--version", default="5.0.4")
    ap.add_argument("--out", required=True)
    args = ap.parse_args()

    catalog = generate(args.menudef, args.language, args.cvarsearch, args.version)
    text = json.dumps(catalog, ensure_ascii=False, separators=(",", ":"))
    with open(args.out, "w", encoding="utf-8") as f:
        f.write(text)
        f.write("\n")

    opts = catalog["options"]
    kinds = Counter(o["kind"] for o in opts)
    print(f"categories: {len(catalog['categories'])}  options: {len(opts)}  bytes: {len(text.encode('utf-8'))}")
    print("kinds:", dict(kinds))
    for c in catalog["categories"]:
        n = sum(1 for o in opts if o["cat"] == c["id"])
        groups = OrderedDict()
        for o in opts:
            if o["cat"] == c["id"] and o.get("group"):
                groups.setdefault(o["group"], 0)
                groups[o["group"]] += 1
        print(f"  {c['id']:14s} {c['name']:20s} {n:3d} options, {len(groups)} groups")
    no_default = [o["cvar"] for o in opts if "default" not in o]
    if no_default:
        print("without default:", no_default[:20], f"({len(no_default)})")
    no_desc = [o["cvar"] for o in opts if not o.get("desc", "").strip()]
    if no_desc:
        print("without description:", no_desc[:20], f"({len(no_desc)})")


if __name__ == "__main__":
    main()
