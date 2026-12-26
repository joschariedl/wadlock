# WADlock

**WADlock** is a native desktop **Doom library, mod manager and launcher for [UZDoom](https://github.com/UZDoom/UZDoom)**, built for Linux and Windows from the same Rust codebase and available as prebuilt release zips or source builds. It groups an engine, a game IWAD, load-ordered mods, configuration, saves, settings and artwork into reusable **profiles**, then launches each profile with one click from a Steam-like library window or a desktop shortcut.

![WADlock library showing profile cards, favourite/tag filters, quick launch and the sidebar with Library, Engine & IWADs, Mods library, UZDoom Options and WADlock settings](docs/images/wadlock-library.png)

WADlock is written in Rust with `egui`/`eframe` as a single native binary — no Electron, web view, account or telemetry. The repository, Cargo packages, CLI command and support folders stay lowercase `wadlock`; **WADlock** is the application name.

## Features

- **UZDoom engine management** — install UZDoom per-user from Flathub or download the official AppImage after SHA-256 verification on Linux; also detects and uses an existing `uzdoom` binary. On Windows, download the official UZDoom Windows x86_64 zip after SHA-256 verification and extract it safely into WADlock's engines folder. The AppImage card shows the latest GitHub release (automatic checks are cached for six hours and can be turned off in WADlock settings; Check now/Retry still work manually), and the Flatpak card can reset accumulated sandbox filesystem overrides in one confirmed action. Both the per-user Flatpak and WADlock's downloaded AppImage can also be uninstalled from their cards after confirmation — freeing disk space while keeping profiles, game IWADs, mods, saves and settings. System-wide Flatpaks are left for your system package manager, and removing the selected engine switches strategy to Auto.
- **Game IWADs and mods** — install Freedoom (Phase 2, Phase 1, FreeDM) with hash verification, import game IWADs you own, and manage WAD, PK3/ZIP, PK7 and DeHackEd mods per profile. PK7 archives are read-only inspected for custom mod options and key actions too (maps, actors and artwork inspection still skips PK7).
- **Mods library** — the sidebar **Mods library** lists reusable metadata and SHA-256 hashes for known mod files, how large each one is and which profiles use it. Add or drop mod files/folders there to register them without a profile, rehash changed files in the background (updating every profile that shares the path and queueing artwork refresh when content changed), open a mod's folder, or forget unused entries after confirmation — forgetting never deletes the file.
- **Profiles and load order** — enable, disable, reorder and suggest a load order (maps → resources → gameplay/conversions → DeHackEd), with layered per-profile UZDoom configs and per-profile saves.
- **Launch tracking, playtime and Now Playing** — launches from the Library, profile page and desktop shortcuts update Last played; running games are tracked and reaped, show **NOW PLAYING** badges, and their duration is added to each profile’s total playtime when they exit. Headless `--launch` waits for the game process so desktop-shortcut sessions are recorded too. Heavy work such as mod/IWAD inspection, artwork regeneration, custom-image cropping and launch preparation runs on background workers.
- **Compatibility checks** — background checks for missing or invalid files, mixed map families, IWAD/GAMEINFO mismatches, overlapping actors/resources and detected maps. Results (plus discovered mod options and mod key actions) are cached per profile on disk and only rescanned when the loadout or files change, so reopening large mod packs stays instant. If you modify a registered mod file outside WADlock (size or mtime/ctime changes), the background rescan rehashes that file, updates the stored SHA-256/size in `state.json`, refreshes duplicate-content checks and background artwork, and reports the refresh with a toast.
- **Layered UZDoom configs** — WADlock keeps an immutable vanilla UZDoom 5.0.4 baseline and layers **Global defaults** then **profile settings** on top, writing a fresh per-profile runtime config before each launch. In-game changes saved by UZDoom are diffed against what was launched and synced back into that profile as **In-game** values, so edit → play → edit works in both directions and profiles never pollute each other's config. **Reset to Global** removes the profile layer again.
- **Full options browser** — edit all 538 bundled UZDoom 5.0.4 options, saved game/mod config entries, unlimited custom cvars and auto-discovered **mod options** such as Project Brutality's settings. Every row has a clear baseline: **Global** (your UZDoom Options default), **UZDoom default** (stock engine value) or **Mod default** (CVARINFO default). Vague UZDoom choices are spelled out in plain words: for example **Allow jump** shows **Map default (On)** (allowed unless the map turns it off), **Force Off** and **Force On**; **Sprite shadows** uses **Actor flag only**; **Chat Type** uses **Everyone**; color **Default** becomes **Original colors**; **Compatibility mode** shows **Off (no compat fixes)** — each with a short explanation below the option.
- **Key bindings** — customize keyboard, mouse and gamepad bindings for **Global defaults** and each profile with the same vanilla → Global → profile/in-game hierarchy. A dedicated **Keymap** tab and the options browser's **Key bindings** category support press-to-capture rebinding for keyboard, mouse and connected controllers (buttons, D-pad, shoulders/triggers and stick directions), unbinding, resetting, custom console commands and auto-discovered mod key actions from `KEYCONF` lumps (Project Brutality, Ashes 2063, …), including mods packaged as PK7. The menu scanner also understands `ScaleSlider`, `SubMenuColor`/`LabeledSubmenu` and built-in `YesNo`/`OnOff` choice sets. The “Press a key or mouse button…” capture prompt also appears in UZDoom Options and profile **All options** search results under **Key bindings**. Key labels and capture follow the current system keyboard layout on both Linux (XKB) and Windows (the active Win32 keyboard layout), so for example a German `ü`/`#` keycap is shown and bound correctly instead of a US-position symbol. Key conflicts are live and actionable: an overwrite notice names the replaced action and offers **Undo** (restoring both sides) or clears itself as soon as the binding changes, while mod-default conflicts can be resolved in place with **Apply mod default** or **Free key**.
- **Global defaults settings backup** — in **WADlock settings → Backup & restore Global defaults**, save or restore **Global defaults only** as a portable JSON file: global UZDoom options, cvar/mod-option overrides and global keymaps inherited by profiles. Backups are format-checked and validated before use; restore asks for confirmation and replaces only Global defaults. Individual profiles keep their own overrides, IWADs, mods, saves, artwork, launch options, tags and shortcuts. Each profile’s own backups live on its **Backup/Restore** tab.
- **Save-game backups** — the profile **Backup/Restore** tab → **Save-game backup** card shows save file count, total size and the latest save. **Back up saves…** writes only this profile’s saves folder to a portable ZIP (not settings, keymaps, IWADs, mods or artwork); **Restore saves…** restores a chosen archive or **Restore latest snapshot** uses the newest automatic snapshot after confirmation. Up to 8 automatic snapshots are kept per profile before loadout changes and restore replacements. Archives are validated against path traversal, symlinks, encryption and oversized payloads; WADs, mods, settings and artwork are never touched. Toggle automatic snapshots in **WADlock settings → Storage & logs**.
- **Profile bundle & duplication** — the profile **Backup/Restore** tab → **Profile bundle & duplicate** card handles configuration transfer. **Export bundle…** writes this profile’s configuration as JSON: UZDoom options, cvar/mod-option overrides and keymaps (gameplay, automap, double-tap), launch options, tags and desktop-shortcut preference. **Import bundle…** applies it to an existing profile after confirmation; bindings for commands not provided by the target’s enabled mods still restore and are flagged as custom bindings. Bundles never contain saves, game IWADs, mod files or artwork and do not include Global defaults. To start a new profile from a bundle, use **Load bundle…** on the **New profile** screen: it prefills the configuration, then you pick a game IWAD and optional mods before creating the profile. **Duplicate profile** copies the profile inside WADlock with fresh saves and copied artwork. The profile hero also has a **Profile actions** menu for Duplicate, Export bundle, Import bundle and Delete.
- **Shared mod library & drag-and-drop** — unchanged mod files already in the shared metadata library are reused without rehashing when added to another profile, and are selectable from **Reuse from mod library**. Drag mod files or folders onto a profile to add them, drag the row grip (or use arrows) to reorder the load order — a cyan drop line and floating **Move …** chip show exactly where the dropped mod will land — and see **Changed on disk** when an external edit is waiting for its background rehash. In **Mods library**, use the pencil action to edit a mod’s display title and note; changes update the library and every profile loadout using that path without touching the file.
- **Launch & loadout polish** — preview the exact UZDoom launch command with a Copy button; inspect a **Lump winners** table showing shared lump names and which later-loaded mod overrides the others (with filtering); edit profile tags and filter the Library by **Favourites** or tag; key-binding rows warn about overwriting an occupied key and flag mod-default keys that conflict with current bindings. A single-instance lock prevents two GUI copies, while headless shortcut launches still merge playtime/last-played safely.
- **Automatic artwork & banner choices** — generates a clean **1280×800 (8:5)** banner and 512×512 icon from enabled mods, then the IWAD. Pale/bright banners are fainted behind the profile hero and Library Spotlight text with dark scrims so titles and metadata stay readable. Classic 320×200 `TITLEPIC` screens are scaled edge-to-edge with crisp nearest-neighbour pixels and no blurred padding; other assets are centre-cropped to 8:5, and logo-only mods get a radial teal glow (including nested mod assets such as Project Brutality's logo). The Artwork tab also lists every banner-like asset found in the enabled mods and IWAD — title/intermission/credit/help/boss backdrops, startup/loading/menu screens and logos — as rendered 1280×800 previews you can switch between with one click; your choice is remembered across loadout changes while that asset remains available. Custom images are centre-cropped to 8:5 and can be selected manually. The same banner artwork also fills the entire content background of every view as a faint monochrome, softly blurred (5 px) centre-cropped cover backdrop (CSS `background-size: cover`): the profile page uses its own banner, while the Library and other top-level views use the hero profile's banner.
- **Clean desktop integration** — Start from the Library spotlight/profile cards, the quick-launch sidebar, CLI or a validated shortcut: a `.desktop` entry on Linux or a Start Menu `.lnk` (with a generated multi-size `.ico` icon) on Windows, plus an optional Desktop-folder `.lnk` toggle per profile on Windows. No shell is used when launching or creating shortcuts.
- **Accessible, polished UI** — UZDoom cyan theme, keyboard focus rings, clear disabled states, accent scrollbars, responsive layouts that fit the 1060×680 minimum window, an album-style Library spotlight with blurred artwork backdrop, resizable full-bleed profile cards (with a persisted card-size slider) and clear search/filter controls. Confirmation modals accept Enter/Escape; `Ctrl+Enter` saves profile details and creates profiles; Esc clears searches and cancels inline edits.

## How it works

1. **Set up an engine** — WADlock resolves System → AppImage → Flatpak under Auto on Linux (or System → official Windows build on Windows), and you can pin one source.
2. **Add game data** — Install Freedoom or import IWADs you already own. Mods stay in place; WADlock only registers their paths.
3. **Create a profile** — Pick an IWAD, add and order mods, set profile/global options and artwork, and optionally create a desktop shortcut.
4. **Launch** — WADlock builds an argument vector directly and starts UZDoom:

```text
<engine> -iwad <game.wad> [-file <mod...>] [-deh <patch...>] -config <profile runtime.ini>
         -savedir <profile>/saves [+cvar value ...] [+map MAP01] [extra args]
```

Options set in the browser become launch-time `+cvar value` pairs, while key bindings are written into the per-profile layered UZDoom config; profile overrides layer over global defaults in both cases. Game output and the exact command are written to WADlock's launch log. Compatibility checks run in the background so opening large mod archives stays responsive.

## Install

WADlock is available as **prebuilt zipped releases** and remains fully **buildable from source** with Cargo. Release zips are built by the `Release packages` GitHub workflow and attached to GitHub Releases (and downloadable as workflow artifacts); no MSI is produced or needed. Both installers work from an extracted release zip or from a source checkout.

### Download a release zip

The first release is **`0.1.0-beta.1` — a beta release that will have bugs**. There is no final/stable version; the GitHub Release is marked as a prerelease with this warning.

Download from the repository's GitHub Releases page (or the workflow artifacts):

- `wadlock-<version>-linux-x86_64.zip` (plus `.sha256`)
- `wadlock-<version>-windows-x86_64.zip` (plus `.sha256`)

Each zip contains the prebuilt binary, the installer script, icons/branding notice, README and LICENSE. The release page attaches both zips together with their `.sha256` sidecars.

Linux:

```bash
unzip wadlock-0.1.0-beta.1-linux-x86_64.zip
cd wadlock-0.1.0-beta.1-linux-x86_64
./install.sh
```

Windows PowerShell:

```powershell
Expand-Archive .\wadlock-0.1.0-beta.1-windows-x86_64.zip -DestinationPath .
cd .\wadlock-0.1.0-beta.1-windows-x86_64
powershell -ExecutionPolicy Bypass -File .\install.ps1
```

The prebuilt installers need no Rust toolchain. The Windows installer creates a Start Menu shortcut for WADlock using the installed `.ico`; the Linux installer creates a `.desktop` application entry and hicolor icons.

### Build and install from source

Requirements for building from source:

- Linux: Wayland or X11 with working OpenGL, Rust 1.95+ with Cargo, `pkg-config` and the libudev development files (controller/key-binding capture): Debian/Ubuntu `sudo apt install pkg-config libudev-dev`, Fedora `sudo dnf install pkgconf-pkg-config systemd-devel`, Arch `sudo pacman -S pkgconf systemd-libs`.
- Windows: Rust 1.95+ with the MSVC toolchain; no extra Linux packages or system libraries are needed.
- Optional on Linux: Flatpak (for the Flathub engine option), `desktop-file-validate` and `update-desktop-database` for desktop-entry validation/refresh.

Linux:

```bash
git clone https://github.com/joschariedl/wadlock.git
cd wadlock
./install.sh
```

Windows PowerShell:

```powershell
git clone https://github.com/joschariedl/wadlock.git
cd wadlock
powershell -ExecutionPolicy Bypass -File .\install.ps1
```

The default per-user installs need no root/administrator rights.

Linux install locations:

- `wadlock` in `~/.local/bin`
- the **WADlock** app launcher in `~/.local/share/applications/wadlock.desktop`
- scalable/PNG icons in the hicolor icon theme
- the branding notice in `~/.local/share/doc/wadlock/`

Windows install locations (default per-user):

- `wadlock.exe`, assets and README/LICENSE in `%LOCALAPPDATA%\Programs\WADlock`
- the **WADlock** Start Menu shortcut in `%APPDATA%\Microsoft\Windows\Start Menu\Programs\WADlock\WADlock.lnk`
- your library data stays in `%LOCALAPPDATA%\wadlock` and is never touched by the installer/uninstaller

Useful installer options:

```bash
./install.sh --no-build          # reuse target/release/wadlock from this checkout
./install.sh --prefix DIR        # install to DIR/bin and DIR/share
sudo ./install.sh --system       # install under /usr/local
./install.sh --icon image.png    # custom app icon
./install.sh --no-desktop        # CLI only
./install.sh --uninstall         # remove installed files, keep your library
```

```powershell
.\install.ps1 -NoBuild                            # reuse target\release\wadlock.exe from this checkout
.\install.ps1 -Prefix C:\Tools\WADlock           # custom install directory
.\install.ps1 -NoShortcut                         # skip the Start Menu shortcut
.\install.ps1 -Uninstall                          # remove installed files, keep your library
```

`./install.sh --help` / `.\install.ps1 -Help` list every option. The installers never edit shell startup files or registry autostart entries.

## Usage

```text
wadlock                    Open the library GUI
wadlock --profile <ID>     Open focused on a profile
wadlock --launch <ID>      Launch a profile headlessly (used by shortcuts)
wadlock --version          Print version
wadlock --help             Show help
```

On first run, the setup wizard can install an engine, install Freedoom and create a first profile. After that, manage engines and game IWADs in **Engine & IWADs**, register reusable mods in **Mods library**, build profiles from **Library → New profile**, and edit options in **UZDoom Options** or a profile's **All options** tab, and edit controls in a profile's **Keymap** tab or **UZDoom Options → Key bindings**.

### Where WADlock keeps files

| Purpose | Default location |
| --- | --- |
| State and global config | `~/.config/wadlock/` |
| Profiles, downloaded IWADs, engines, artwork, logs | `~/.local/share/wadlock/` |
| Download cache | `~/.cache/wadlock/` |
| Profile shortcuts | `~/.local/share/applications/wadlock-*.desktop` (Linux) · `%APPDATA%\Microsoft\Windows\Start Menu\Programs\WADlock\wadlock-*.lnk` plus an optional Desktop `wadlock-*.lnk` and a generated `profile-*-shortcut.ico` in WADlock's artwork folder (Windows) |
| Installed app files | Linux: `~/.local/bin/wadlock` + XDG data dirs · Windows: `%LOCALAPPDATA%\Programs\WADlock` + Start Menu `WADlock\WADlock.lnk` |

`state.json` is written atomically with mode `0600` on Unix. A corrupt file is backed up beside it; a library from a newer WADlock version is refused instead of overwritten.

On Windows the same layout lives under `%APPDATA%\wadlock` (state) and `%LOCALAPPDATA%\wadlock` (profiles, engines, WADs, artwork, logs and cache); profile shortcuts use `%APPDATA%\Microsoft\Windows\Start Menu\Programs\WADlock` and, when the per-profile option is enabled, the user's Desktop. Set `WADLOCK_HOME=/path/to/folder` to keep everything under one portable folder (`config/`, `data/`, `cache/`) on any platform; it overrides the default locations and is what the isolated integration tests use.

### Freedoom and game IWADs

WADlock recommends **Freedoom 0.13.0** as its free IWAD collection: **Phase 2** for Doom II mods, **Phase 1** for Doom 1/Ultimate Doom episode mods and **FreeDM** for free deathmatch. You can also import `doom.wad`, `doom2.wad`, `TNT.WAD`, `PLUTONIA.WAD`, `heretic.wad`, `hexen.wad`, `strife1.wad`, `chex.wad` and similar files you own. WADlock never downloads commercial games; [Blasphemer](https://github.com/Blasphemer/blasphemer) and other free IWADs can be imported after downloading them from their projects.

## Build from source

```bash
cargo build --release
cargo test --workspace
./target/release/wadlock
```

Release builds use thin LTO, one codegen unit and stripped symbols. `wadlock-core` contains the GUI-free library (state, options catalog, WAD/PK3 inspection, artwork, compatibility, launch planning, downloads and desktop entries); `wadlock-app` is the eframe/egui front end.

### Windows

The same workspace builds, lints, tests and release-builds on `windows-latest` in CI. The Windows installer is `install.ps1` (source checkout or release zip; no MSI). For a source build from a checkout with Rust 1.95+ (MSVC toolchain):

```powershell
cargo build --release --locked
cargo test --workspace --locked
.\install.ps1
```

On Windows:

- **Engine:** **Engine & IWADs** (and the first-run wizard) can download the official UZDoom Windows x86_64 zip from GitHub, verify GitHub's published SHA-256 digest and extract it safely into `%LOCALAPPDATA%\wadlock\engines\UZDoom-<version>-windows-x86_64`. Extraction is bounded and rejects traversal/absolute/drive paths, symlinks, encrypted entries, duplicates and oversized archives; the extracted `uzdoom.exe` becomes the selected engine (`Auto` or **Windows build**) and can be updated or uninstalled from its card. A located `uzdoom.exe` also works through **System UZDoom**.
- **Shortcuts:** the profile **Launch & desktop** tab creates a Start Menu shortcut in **Start Menu → Programs → WADlock** as a Shell `.lnk` (`wadlock-<slug>-<id8>.lnk`) that runs `wadlock.exe --launch <profile-id>`. The profile icon is converted into a multi-size `.ico` (16–256 px) under WADlock's artwork, and the **Also add a shortcut on my Desktop** toggle additionally places the same `.lnk` on the user's Desktop (including OneDrive-redirected Desktops). Update/Remove work for both locations. Shortcuts are written through the Windows Shell COM API (`IShellLinkW`/`IPersistFile`), never through PowerShell or a shell command line.
- **Key bindings:** keycap labels follow the active Windows keyboard layout (Win32 `GetKeyboardLayout`/`MapVirtualKeyExW`/`ToUnicodeEx`) just like XKB on Linux, so German/French/etc. symbol keys display their printed legends while UZDoom key ids and capture stay physical.

`wadlock-core` keeps OS-specific behaviour behind a small platform boundary (`platform::{paths, engine, desktop, launch, util}`): Windows uses `%APPDATA%`/`%LOCALAPPDATA%` for data, the Windows shell (`ShellExecuteW`) for opening folders and links, and `OpenProcess` for stale single-instance lock recovery. Flatpak/AppImage engine strategies, the Wayland window fix and `.desktop` entries are Linux-only and either compile to no-ops or report a clear unsupported error on Windows. `install.sh` remains Linux-only; `install.ps1` is Windows-only.

See [`docs/DESIGN.md`](docs/DESIGN.md) for architecture, [`docs/SECURITY.md`](docs/SECURITY.md) for the trust model and [`AGENTS.md`](AGENTS.md) for contributor/agent guidance.

## Credits and license

- **Creator:** WADlock is created and maintained by **Joscha Riedl**.
- **Branding & UZDoom:** the WADlock icon is an original pixel-built cyan **W** on a deep-teal tile, using a palette inspired by UZDoom's official cyan and deep teal; `assets/wadlock.ico` is generated from the same mark for Windows shortcuts. WADlock is an independent project, not affiliated with, sponsored by or endorsed by the UZDoom Team. See [`assets/BRANDING-NOTICE.md`](assets/BRANDING-NOTICE.md).
- **Fonts:** Barlow and Barlow Condensed are bundled under the SIL Open Font License 1.1 (`crates/wadlock-app/assets/fonts/OFL.txt`).
- **License:** WADlock source code, documentation and icon artwork are MIT-licensed (`LICENSE`), except the bundled Barlow/Barlow Condensed fonts (SIL OFL 1.1).
- **Third-party crates:** Rust dependencies retain their own licenses (for example `sevenz-rust2`, Apache-2.0, for read-only PK7/7z inspection, `gilrs`, Apache-2.0/MIT, for controller input, `windows`, MIT OR Apache-2.0, for Windows Shell shortcut creation, and `windows-sys`, MIT OR Apache-2.0, for Windows shell/process/keyboard integration).
