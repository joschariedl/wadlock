# WADlock

**WADlock** is a native, local-first Doom library and launcher for [UZDoom](https://github.com/UZDoom/UZDoom) on Linux. It gathers the engine, game WADs (IWADs), mods, configuration, saves, settings and artwork for each way you play into a tidy, self-contained **profile**, then launches that profile with one click — from a Steam-like library window or from a desktop shortcut.

WADlock is written in Rust with `egui`/`eframe`: a single native binary, no web view, no Electron, no account and no telemetry. The repository, Cargo packages, CLI command and support folders keep the lowercase name `wadlock`; **WADlock** is the application name.

> Status: **0.1.0** — Linux first. The core crate is GUI-free so a Windows front end can be added later without changing the launch logic.

---

## What WADlock does

WADlock is a front end for playing Doom mods with UZDoom without hand-writing launch commands, juggling load orders or editing config files. You keep every setup as a profile and press Play.

- **Sets up an engine** — installs UZDoom per-user from Flathub or the official GitHub AppImage after SHA-256 verification, or uses an existing `uzdoom` binary.
- **Organizes game data** — imports IWADs you own, helps install Freedoom, and manages enabled mods and their load order for each profile.
- **Builds reusable profiles** — combines an IWAD, mods and patches, a shared or isolated UZDoom config, saves folder, launch options, settings, artwork and an optional desktop shortcut.
- **Checks before launch** — runs background compatibility checks for missing or invalid files, load-order conflicts, mixed game families and overlapping content without freezing the window.
- **Makes settings easy** — exposes quick controls, all **538 UZDoom 5.0.4 options**, saved WAD/game/mod config entries, arbitrary custom cvars and automatically discovered options declared by loaded mods. Changes travel as `+cvar value` launch arguments, so WADlock never rewrites your UZDoom ini.
- **Launches directly and integrates with the desktop** — spawns UZDoom without a shell, keeps a launch log, and can create validated `.desktop` shortcuts for one-click play from your application launcher.
- **Accessible and keyboard-friendly** — AA-contrast muted text, legible disabled controls, 2 px pale-cyan keyboard focus rings, 24 px minimum icon targets, accent scrollbars, and search fields with a clear button (Esc also clears while focused).
- **Stays local and source-built** — no accounts, telemetry or web view, and no precompiled WADlock binaries: Linux users build the app from source, while only UZDoom engines and Freedoom WADs are downloaded and verified.

---

## Features

- **Engine management for UZDoom**
  - Clean two-column masonry layout for engine controls: active engine, strategy and system binary on one side, Flatpak and official AppImage on the other, stacking automatically on narrower windows.
  - Install UZDoom per-user from Flathub (`org.zdoom.UZDoom`) with one click; a **user** Flathub remote is added if missing (a system-wide Flathub remote alone is not enough for a per-user install).
  - Download the official Linux x86_64 **AppImage** from the latest `UZDoom/UZDoom` GitHub release and verify it against GitHub's published SHA-256 digest before it is used.
  - Use an existing `uzdoom` binary on `PATH` or point WADlock at your own executable.
  - Explicit strategy: **Auto** (System → AppImage → Flatpak), or pin Flatpak, AppImage or System.
- **Game WADs (IWADs)**
  - Install **Freedoom** (Phase 2, Phase 1 and FreeDM) with SHA-256 verification of the extracted WAD.
  - Import IWADs you already own: `doom.wad`, `doom2.wad`, `TNT.WAD`, `PLUTONIA.WAD`, `heretic.wad`, `hexen.wad`, `strife1.wad`, `chex.wad`, and so on. WADlock only registers files that are already on your computer.
  - Refresh the live Freedoom catalogue from `freedoom.github.io`; bundled known-good entries are used offline.
- **Profiles and load orders**
  - Each profile has a game WAD, an ordered list of mods (WAD, PK3/IPK3/PKE/ZIP, PK7, DEH/BEX), its own saves folder, a shared or isolated UZDoom config, launch options, settings, artwork and optional desktop shortcut.
  - Load-order tools: enable/disable, move earlier/later, remove, and a heuristic **Suggest order** (maps → resources → gameplay/conversions → DeHackEd).
  - **Compatibility checks** before you launch: missing/unreadable files, IWADs in the mod list, duplicate paths/content, mixed map families (Doom 1 vs Doom 2), GAMEINFO IWAD mismatches, multiple total-conversion candidates, overlapping actor/class names, heavy resource overlap and detected maps. Every finding is explained; errors come from facts (missing files, invalid WADs, no IWAD) while guesses stay warnings. Checks run on a background worker with a lightweight “Checking the loadout…” state, so opening a profile with large PK3/ZIP archives stays instant and responsive.
- **Global and per-profile settings**
  - Quick controls for display, audio, controls and gameplay (fullscreen, resolution, vsync, FPS cap, texture filtering, volumes, mouse sensitivity, always run, crosshair and dynamic lights).
  - **Global defaults** (edited in the UZDoom Options browser) with a per-profile tri-state: **Inherit / On / Off** (or Override/Reset for numbers and choices). A profile can ignore globals entirely.
  - **Full UZDoom Options browser** — a searchable, category-based editor for all **538 UZDoom 5.0.4 engine options** generated from UZDoom's own menus, language table and cvar metadata, plus **WAD & custom** entries discovered in the chosen config's saved sections (`[Doom.Player]`, `[Doom.Player.Mod]`, `[Doom.ConsoleVariables]`, …), arbitrary **custom cvars** and a dedicated **Mod options** category for each profile. Boolean controls keep UZDoom's own Off/On or No/Yes labels and the correct default/polarity, even for inverted cvars.
  - **Mod options (automatic mod option discovery)** — WADlock reads `CVARINFO`, `MENUDEF` and `LANGUAGE` files inside the profile's enabled PK3/ZIP/WAD mods in the background, so settings declared by mods such as **Project Brutality** are available straight away instead of waiting for UZDoom to save them to its ini. Options are grouped by mod and menu page (Spawn Settings, Gameplay Settings, Visual Settings, HUD Settings, …), with friendly labels, descriptions/tooltips, choices, sliders, text/colour fields and individual toggles for bitmask `FlagOption`s. Numeric rows keep the slider snapping to its declared step, while the adjacent numeric field accepts finer custom values (up to six decimals for non-integer options — for example `0.16` for a mouse-sensitivity slider with `0.1` steps). The category appears in the profile's **All options** tab (and top-level UZDoom Options when a profile is selected), supports search and **Changed only**, and refreshes automatically when the enabled mods or load order change.
  - Open it from **UZDoom Options** in the sidebar (global defaults or any profile via the scope picker) or from a profile's **All options** tab. It has a category rail (wrapping chips on narrow windows), breadcrumbs, search across every category, a **Changed only** filter, per-option **Default / Inherit** reset with the baseline value shown, and curated **Quick** fields shared with the Quick settings controls.
  - Settings and options are passed as `+cvar value` arguments at launch — WADlock never rewrites your UZDoom ini. Legacy `extra_cvars` from older builds are migrated automatically into generic overrides.
- **App settings**
  - **Compatibility:** the **Wayland / fractional-scaling window fix** toggle (on by default). It supplies UZDoom's `win_w` / `win_h` and fullscreen origin pinning so SDL windows are not clipped with black bars on scaled Wayland/XWayland desktops. The card shows the detected single display and can be switched off if you prefer UZDoom to choose its own window size and position. App settings also shows storage/logs locations and About; all UZDoom engine options are in the UZDoom Options browser.
  - The sidebar footer shows the running WADlock version (`v0.1.0`) and a clickable **GitHub Repo** link with a painted link icon.
- **Automatic artwork, Steam-like library**
  - Reads `TITLEPIC` / `TITLE` / `INTERPIC` and `M_DOOM` / `M_HTIC` / `M_HEXEN` / `M_STRIFE` / `M_CHEX` from enabled mods (last one wins), then the IWAD, using the game palette.
  - Composes a **1280×720 banner** and a **512×512 icon** automatically; falls back to a generated UZDoom-cyan lock emblem when no art is found.
  - Custom banner/icon images can be chosen (centre-cropped to fit). Artwork refreshes automatically whenever the loadout changes unless custom art is active.
  - Library home with a "Continue playing" spotlight (frosted status chip, balanced action row), responsive profile cards, sorting (recently played / A–Z / recently added) and search. Icons and artwork are rendered with smooth mipmapped filtering so small quick-launch and card thumbnails stay crisp without harsh edges.
- **Desktop shortcuts**
  - Creates a validated `.desktop` entry (in `~/.local/share/applications`) that runs `wadlock --launch <profile-id>`, so no shell command line is stored in the file.
  - Uses the profile's generated/selected icon, refreshes the desktop database, and includes a **Configure in WADlock** action that opens the profile page.
  - `wadlock --launch <id>` is a headless mode that starts UZDoom directly and reports failures through the log and desktop notifications.
- **First-run onboarding**
  - A four-step wizard (Welcome → Engine → Game WAD → Profile) that can install UZDoom and Freedoom, import owned WADs and create a first profile with generated artwork. Skippable at any point.

---

## A note on Freedoom and alternatives

WADlock recommends **Freedoom 0.13.0** as its free IWAD catalogue:

| Package | Best for |
| --- | --- |
| **Freedoom: Phase 2** (`freedoom2.wad`) | The usual choice: Doom II-compatible, two episodes plus deathmatch maps, works with most Doom 2 mods. |
| **Freedoom: Phase 1** (`freedoom1.wad`) | Doom 1 / Ultimate Doom-compatible, four episodes; use it for episode-style mods and `E#M#` maps. |
| **FreeDM** (`freedm.wad`) | A free Doom II-compatible deathmatch-only IWAD (no monsters, arena maps). |

Why Freedoom is the primary recommendation: it is complete, actively maintained, freely licensed, and its release assets publish SHA-256 hashes that WADlock verifies before installing. WADlock's **Refresh catalogue** fetches `https://freedoom.github.io/download.json`, so when the Freedoom project publishes a newer release it appears without shipping a new WADlock version.

Other legitimate ways to get a game WAD:

- **Own the originals?** Import `doom.wad`, `doom2.wad`, `TNT.WAD`, `PLUTONIA.WAD`, `heretic.wad`, `hexen.wad`, `strife1.wad` or `chex.wad` from GOG, Steam, a re-release or an old CD. WADlock never downloads commercial games from third-party sites.
- **Want a free Heretic-style game?** [Blasphemer](https://github.com/Blasphemer/blasphemer) is a free, Heretic-compatible IWAD developed by its own community. Download it from that project and import it through **Engine & WADs → Import IWADs** like any other game WAD.
- **Newer/other Doom-engine games:** Ultimate Doom, Doom II, Final Doom, Heretic, Hexen, Strife and Chex Quest are supported as imported IWADs; a profile simply selects the matching game for the right starting resources.

---

## Requirements

- Linux with Wayland or X11 and working OpenGL (eframe's `glow` backend; software rendering works in headless tests).
- **A Rust toolchain 1.92 or newer with Cargo** (edition 2024). Linux builds are source-only, so building locally is always required.
- Optional: Flatpak if you want to install UZDoom from Flathub.
- Optional: `desktop-file-validate` and `update-desktop-database` (from `desktop-file-utils`) for the strongest desktop-entry validation and immediate launcher database refresh. Without them WADlock still writes spec-compliant entries; the validation step is skipped when the tool is absent.
- File pickers and all downloads/installs run off the UI thread, so the window stays responsive (and free of the compositor's "not responding" prompt) while dialogs or long tasks are open.
- On Wayland with fractional scaling, the **Wayland / fractional-scaling window fix** in App settings → Compatibility is on by default and supplies `win_w`/`win_h` (plus fullscreen `win_x`/`win_y` origin pinning). Setting **Resolution** in UZDoom Options / a profile's Quick settings tab to your monitor's native pixel size (for example 3840×2160) is still recommended; WADlock forwards it as UZDoom's `vid_defwidth`/`vid_defheight` and the window fix sizes the window to match. Turn the toggle off to let UZDoom choose its own window size and position.
- A running `xdg-desktop-portal` backend (or fallback) is normally used for file pickers on Linux.

## Install (build from source)

**WADlock does not distribute precompiled Linux binaries.** There are no binary release artifacts to download: Linux users always build WADlock themselves from source with Cargo. (This applies only to WADlock itself — the app can still download and manage upstream UZDoom engines and Freedoom WADs as described below.)

The installer works per-user by default — **no root required**. From a clone of this repository:

```bash
git clone https://github.com/joschariedl/wadlock.git
cd wadlock
./install.sh
```

`./install.sh` runs `cargo build --release --locked` and installs:

- `wadlock` into `~/.local/bin`
- a **WADlock** entry in your application menu (`$XDG_DATA_HOME/applications/wadlock.desktop`, default `~/.local/share/applications/`)
- 512 px PNG and scalable SVG icons in the hicolor icon theme, so the launcher, docks and menus show the WADlock emblem
- the branding attribution notice under `$XDG_DATA_HOME/doc/wadlock/`

To skip only the Cargo rebuild and reuse an existing `target/release/wadlock` (still built from the same checkout, handy during development):

```bash
./install.sh --no-build
```

The script prints a hint if `~/.local/bin` is not on your `PATH`. The application-menu launcher works regardless. Other options:

```bash
./install.sh --prefix "$HOME/.local"   # custom prefix (DIR/bin + DIR/share)
sudo ./install.sh --system             # /usr/local/bin + /usr/local/share
./install.sh --icon ./wadlock.svg      # custom .svg or .png application icon
./install.sh --no-desktop              # CLI only, no launcher/icons/notice
./install.sh --uninstall               # remove binary, launcher, icons and notice
```

`--uninstall` never touches your WADlock library — profiles, saves, configs, downloads and artwork stay exactly where they are.

## Build and run

```bash
# from the repository root
cargo build --release
./target/release/wadlock
```

The binary is named `wadlock`. For a smaller, stripped release build the workspace already enables thin LTO, one codegen unit and symbol stripping.

Run the tests:

```bash
cargo test --workspace
```

`wadlock-core` is GUI-free and has unit tests for WAD/PK3 inspection, picture/palette decoding, artwork layout, the bundled UZDoom options catalog and ini-section parsing, settings translation, launch plans (including override order and the Wayland toggle), desktop-entry quoting/validation, state recovery/migration, downloads and compatibility checks. `wadlock-app` also has unit tests for the options browser's shared-field, override and reset logic.

## Command line

```text
wadlock                    Open the library
wadlock --profile <ID>     Open the library focused on one profile
wadlock --launch <ID>      Launch a profile without opening a window
wadlock --version          Print the version
wadlock --help             Show help
```

Desktop shortcuts created by WADlock call `wadlock --launch <profile-id>`. The "Configure" action of a shortcut calls `wadlock --profile <profile-id>`.

## Where WADlock keeps files

Following the XDG base directories on Linux (respecting `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_CACHE_HOME`):

| Purpose | Default location |
| --- | --- |
| Library state, global config | `~/.config/wadlock/state.json`, `~/.config/wadlock/uzdoom/global.ini` |
| Profiles (isolated configs and saves) | `~/.local/share/wadlock/profiles/<profile-id>/` |
| Downloaded IWADs (Freedoom) | `~/.local/share/wadlock/wads/` |
| Verified engine downloads | `~/.local/share/wadlock/engines/` |
| Generated and custom artwork | `~/.local/share/wadlock/artwork/` |
| Launch log | `~/.local/share/wadlock/logs/wadlock.log` |
| Temporary downloads | `~/.cache/wadlock/downloads/` |
| Desktop entries | `~/.local/share/applications/wadlock-<slug>-<id>.desktop` |

`state.json` is written atomically and created with mode `0600` on Unix. If it is corrupted on startup it is moved aside to a `.1` backup and a fresh library is started with a visible warning. A library created by a newer WADlock version is refused rather than overwritten.

Deleted profiles keep their saves folder and artwork on disk. Deleting a profile removes its desktop entry only.

## How launching works

For each launch WADlock builds an argument vector (never a shell string):

```text
<engine> -iwad <game.wad> [-file <mod1> <mod2> ...] [-deh <patch.deh> ...]
         -config <global-or-profile ini> -savedir <profile>/saves
         [-skill N] [+cvar value ...] [-map MAP01] [extra arguments...]
```

- Disabled mods are skipped; DeHackEd patches use `-deh`; everything else uses `-file` in load order.
- The config file is the shared global ini for **Global config** profiles, or a private copy created once from the global ini on first launch for **Isolated config** profiles.
- Every profile gets its own `saves` directory.
- Merged settings become `+cvar value` pairs: quick-setting fields first, then generic options-browser overrides in key order. Profile overrides replace global entries with the same key when layered; legacy `extra_cvars` are migrated into `overrides` on load. `Mute music` / `Mute sound effects` force the corresponding volume to `0`.
- **Wayland fractional-scaling fix:** UZDoom's SDL window otherwise defaults to 80% of the detected display (`win_w`/`win_h` = 80%), which on scaled Wayland/XWayland displays can leave the game clipped with black areas on the bottom and right. This is controlled by the **Wayland / fractional-scaling window fix** toggle in App settings (on by default). While enabled, WADlock passes `win_w`/`win_h` from the Resolution setting — or from a single detected display for fullscreen without a resolution — plus `win_x 0`/`win_y 0` in fullscreen on a single display. With fullscreen on and no explicit resolution, a fresh config also gets the native resolution instead of UZDoom's 640×480 fallback. Disable the toggle to remove all of these window cvars.
- Extra arguments are split shell-style with `shell-words` (quotes supported), but are passed directly to the process — no shell is ever involved.
- When the Flatpak engine is used, WADlock applies `flatpak override --user` for the exact paths needed: the IWAD and mod files read-only, and the profile's config folder and saves folder read-write. Existing unrelated overrides are left alone.
- stdout/stderr go to `~/.local/share/wadlock/logs/wadlock.log`, with the exact command recorded above them. The launched game never blocks the GUI on an open pipe, and headless failures are surfaced with `notify-send` when available.

See [`docs/DESIGN.md`](docs/DESIGN.md) for the crate layout and data flow and [`docs/SECURITY.md`](docs/SECURITY.md) for the security model.

## Development notes

- Start with [`AGENTS.md`](AGENTS.md) for a working guide aimed at future agents/contributors (invariants, egui 0.38 quirks, verification playbook, known limitations). Deeper architecture and the security model live in [`docs/DESIGN.md`](docs/DESIGN.md) and [`docs/SECURITY.md`](docs/SECURITY.md).
- Workspace layout:
  - `crates/wadlock-core` — paths, persistent model, settings translation, the bundled UZDoom options catalog (`src/catalog.rs`, `assets/uzdoom-options.json`) and ini-section parsing, WAD/PK3/picture/palette readers, artwork pipeline, compatibility checks, launch planning, engine discovery/installation, downloads, desktop entries, library mutations and state persistence.
  - `crates/wadlock-app` — the eframe/egui binary: theme, painted widgets, image cache, background jobs, views (including the full options browser in `views/options.rs`), onboarding, overlays and CLI entry points.
  - `install.sh` — per-user/system installer that always builds from the local source checkout with Cargo (there are no precompiled Linux binaries to download), creates the application-menu `.desktop` entry, installs the hicolor icons and branding notice; `--uninstall` cleans up.
  - `assets/wadlock.svg` / `assets/wadlock.png` — the 512 px brand icon used by the installer, app menu and window icon. Its padlock contains an adapted UZDoom emblem (details in `assets/BRANDING-NOTICE.md`).
  - `tools/gen_uzdoom_options.py` — regenerates `crates/wadlock-core/assets/uzdoom-options.json` from a UZDoom source checkout's `menudef.txt`, `uzdoom.pk3`'s `language.csv` and a headless `uzdoom +cvarsearch +quit` dump. The JSON is checked in, so building and running WADlock never needs UZDoom's sources.
- Fonts: **Barlow** and **Barlow Condensed** are bundled under the SIL Open Font License 1.1 (`crates/wadlock-app/assets/fonts/OFL.txt`). Other icons and fallback artwork are painted or generated locally.
- Network endpoints used: `https://api.github.com/repos/UZDoom/UZDoom/releases/latest` (release metadata and asset digest), GitHub release asset URLs for the AppImage, `https://freedoom.github.io/download.json` and the Freedoom release zip URLs it lists, plus `https://flathub.org/repo/flathub.flatpakrepo` through Flatpak. A `GITHUB_TOKEN` environment variable, if set, is sent only to `api.github.com` to avoid API rate limits.
- Logging: `env_logger`; default filter is `warn`. Set `RUST_LOG=info` or `RUST_LOG=debug` for more output.

## Credits and attribution

- **Creator:** WADlock is created and maintained by **Joscha Riedl**.
- **UZDoom emblem:** the WADlock padlock icon includes an adapted version of the UZDoom logo (source: [UZDoom branding](https://github.com/UZDoom/UZDoom/tree/trunk/branding), "UZDoom Logo - Flat"/"App Icon"). Copyright © 2025 The UZDoom Team; designed by Carlos "Cardboard Marty" Sanchez. Licensed under [CC BY-SA 4.0](https://creativecommons.org/licenses/by-sa/4.0/). Changes: recoloured with UZDoom's official palette (`#2EEDFC` cyan tile and emblem cutout, `#033F53` deep-teal padlock), scaled and placed inside the WADlock padlock body in place of the play triangle, and adapted for the UI. The adapted icon artwork (`assets/wadlock.svg`, `assets/wadlock.png`, the embedded window icon and the emblem geometry in the UI) is CC BY-SA 4.0; full notice in [`assets/BRANDING-NOTICE.md`](assets/BRANDING-NOTICE.md).
- WADlock is an independent project and is not affiliated with, sponsored by or endorsed by the UZDoom Team. The UZDoom name and emblem identify the engine WADlock launches and the design lineage.
- **Fonts:** Barlow and Barlow Condensed, SIL Open Font License 1.1 (`crates/wadlock-app/assets/fonts/OFL.txt`).

## License

WADlock's source code and documentation are released under the [MIT License](LICENSE), except the adapted icon artwork and UZDoom emblem noted above. Bundled Barlow fonts are licensed under the SIL Open Font License 1.1 (see `crates/wadlock-app/assets/fonts/OFL.txt`).
