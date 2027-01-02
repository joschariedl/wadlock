# WADlock

**WADlock** is a native desktop library, mod manager and launcher for [UZDoom](https://github.com/UZDoom/UZDoom) on Linux and Windows. Each **profile** bundles an engine, a game IWAD, load-ordered mods, settings, key bindings, saves and artwork — so you can launch any Doom setup with one click from a library window or a desktop shortcut.

![WADlock Profile Library showing the Album Spotlight for Project Brutality, all eight profile cards, the Quick Launch sidebar and links to the website and GitHub](docs/images/wadlock-library.png)

WADlock is written in Rust with `egui`/`eframe` as a single native app — no Electron, no web view, no account and no telemetry. The repository, Cargo packages, CLI command and support folders stay lowercase `wadlock`; **WADlock** is the application name.

## Features

- **A Doom library that feels like a launcher** — profiles as full-cover cards with an album spotlight hero, search, favourites and tags, a collapsible quick-launch sidebar with direct Play buttons (compact rail or full navigation, remembering your last state; right-click a profile icon in the compact rail to play), and a guided first-run wizard for setting up your engine, choosing your monitor, installing Freedoom and creating your first profile.
- **Monitor selection** — pick which monitor UZDoom opens on during setup or later in **WADlock Settings → Display**. WADlock detects connected displays across Linux desktops (Hyprland, sway/wlroots, GNOME 48+, KDE Plasma and X11/XWayland) and Windows, re-detects when opening the display page (with a **Refresh displays** button for docking/undocking), and stores the choice in Global defaults for the next launch; windowed games can still be dragged between monitors.
- **UZDoom engine management** — install, update and remove UZDoom per-user: Flathub or the official AppImage on Linux, the verified official Windows build on Windows, or use an existing UZDoom install. Downloads are SHA-256 verified. With the Flatpak build, WADlock refreshes only its own sandbox file grants on every launch (and prunes stale grants automatically when profiles or loadouts are removed) while keeping unrelated user overrides. AppImage launches can optionally run inside a Bubblewrap sandbox where only the profile folder is writable and the selected IWAD/mod files are exposed read-only.
- **Game IWADs without the hassle** — install Freedoom (Phase 1, Phase 2 or FreeDM) with verified downloads, import WADs you already own, or add standalone UZDoom games such as Blade of Agony or Hedon as `.ipk3`/`.iwad` IWADs (with an `IWADINFO`), all with automatic 8:5 IWAD artwork. WADlock never downloads commercial games.
- **Mod Library — mods stay where they are** — add WAD, PK3/ZIP and PK7 mods plus DEH/BEX patches without moving or copying files; if a mod, map or game WAD moves or is renamed, relink the missing row by dropping the replacement file onto it, picking a same-name suggestion found in your library folders, or using the file browser (which remembers the last folder per file type). Drag mods to reorder the load order with a clear insertion line, toggle them on or off, inspect shared lump winners, and reuse SHA-256-cached entries across profiles from the shared **Mod Library**. External file changes are detected live while WADlock is open, so changed or missing files are flagged immediately; an optional setting can also auto-refresh them in the background after they stop changing.
- **Map Library and playlists** — gather WAD, PK3, ZIP and PK7 map files, see each pack's map slots, game family and usage, build and drag-reorder named playlists in a chosen order (including adding all maps from a selected map file at once), and relink missing map files without rebuilding the library. Mod Packs and Map Packs have brief section descriptions, and Mod Pack/Map Pack headers and playlist cards have a **⋯** menu for bulk relinking missing files or forgetting a pack/removing a playlist; forgetting an individual mod/map/hybrid or a whole pack clears profile and playlist references (resetting affected map selections to Manual map selection and Default (menu)) while files stay on disk. Each profile has a dedicated **Maps** tab with a start-map picker (detected slots plus a custom fallback), playlist selection, map sources with slot-conflict warnings, per-slot Play buttons and a searchable Map Library file list for adding or toggling maps.
- **Mod options and key bindings** — automatically picks up custom options and key actions declared by mods like Project Brutality or Ashes 2063, including conditional `IfGame`/`IfOption` menu branches and mod menu reset/copy actions. Rebind keyboard, mouse and controller with live conflict notices, undo, and key labels that match your system keyboard layout.
- **Every UZDoom option, explained** — edit all 539 bundled options with plain-language labels, complete descriptions and baselines, layering **Global defaults**, profile overrides and in-game changes, with reset buttons that say exactly what they reset.
- **Compatibility checks before launch** — background checks for missing files, mixed map families, mismatched IWADs and overlapping lumps, plus load-order suggestions. Startup sync, artwork refresh, scanning, image decoding and launch preparation run in independent background job lanes, so downloads and scans never freeze the window or block unrelated actions.
- **Automatic artwork** — generates a clean 8:5 banner, icon, separate 16:9 background artwork and a dedicated wide profile hero from your enabled mods and IWAD: the hero composes the extracted logo on a palette-lit panel with the chosen background panorama, a dominant-colour spectrum drawn from the background and a small palette strip. Banner artwork drives cards and the spotlight artwork frame, while background artwork drives the faded profile header, Profile Library spotlight backdrop and page backgrounds independently; both list extracted one-click options and accept custom images.
- **Saves, snapshots and backups** — browse current save files with timestamps and delete individual saves; ZIP save backups; up to 8 automatic snapshots per profile with snapshot history, per-snapshot restore/delete and single-file restore; portable profile bundles (settings, keymaps, launch options, tags, shortcut preference and the ordered loadout list of game IWAD + mods); a separate backup/restore for Global defaults; and a full-library export/import ZIP with profiles, settings, saves, snapshots and artwork (excluding the actual WAD, mod and engine files).
- **Optional Discord Rich Presence** — off by default. Enable it in **WADlock Settings → Integrations** to show your current WADlock profile and game in the Discord desktop app while WADlock is running, with a **Get WADlock Launcher** link button. Uses Discord's local app connection only — no account link, no web requests, and no background process when WADlock is closed.
- **Verified WADlock updates** — **WADlock Settings → Updates** shows the current version and install type, lets you choose the **Stable** (final releases only) or **Beta** (also beta and release-candidate builds) channel, controls **Check for WADlock updates automatically** (on by default; results are reused for six hours and **Check now** always works), shows a cleaned-up release-notes preview and the sidebar version marker turns cyan when a newer release is available (clicking it jumps straight to the Updates card with a brief highlight). **Install update** downloads the exact package for how WADlock was installed — Linux AppImage, Linux tarball, Windows MSI or Windows zip — verifies it against GitHub's published SHA-256 digest, and updates only the WADlock program files; profiles, mods, saves, artwork, settings, game IWADs and engines are never touched. All four package types replace only WADlock's program files, close WADlock automatically and restart into the new version (Linux AppImage/tarball use a small relaunch helper; Windows zip/MSI finish through a helper, using Windows Installer for the MSI). Source builds and unrecognized installs open the release page instead, and no update is ever installed without confirmation.
- **Optional complete data cleanup** — uninstalling keeps your library by default, but you can opt in to deleting all WADlock data: tick **Also delete all WADlock data on this PC** in the Windows MSI removal step, pass `--delete-data` to `install.sh --uninstall`, pass `-DeleteData` to `install.ps1 -Uninstall`, or use **WADlock Settings → Storage & logs → Delete all WADlock data…** (with its unchecked-by-default confirmation checkbox) for every install type, including AppImages and portable/`WADLOCK_HOME` setups. This permanently deletes WADlock's settings, profiles, save games and snapshots, artwork, logs, caches, downloaded engines and game IWADs, and WADlock profile shortcuts. Mod, map and game files you added from elsewhere are never deleted.
- **Diagnostics for beta testing** — copy or save a sanitized report with app version, platform, engine/path status, library counts, recent profiles and the WADlock log tail (home folder shown as `~`).
- **Shortcuts and launch tools** — Linux `.desktop` entries or Windows Start Menu `.lnk` shortcuts with generated icons (plus an optional Desktop shortcut on Windows), a preview of the exact UZDoom launch command, crash-safe playtime tracking (unfinished sessions are recovered on the next startup) and a responsive UI that fits down to 1060×680. On Windows, release builds run as GUI binaries with no console window, and failed shortcut launches show a native message box instead of failing silently.
- **Keyboard and accessibility** — shortcuts for `Ctrl+F` Profile Library search, `Ctrl+N` New profile, `Ctrl+1…6` main views, `Esc` back and `Ctrl+Enter` launch; full keyboard focus rings, Enter/Space activation, modal focus trapping with safe Cancel/OK initial focus, accessible names on icon-only actions, and readable truncated labels at the minimum window size. Profile title, description and tags save automatically after a short pause.

## How it works

1. **Set up an engine** — let WADlock install UZDoom, or point it at an existing install.
2. **Add game data** — install Freedoom or import IWADs you own. Mods stay in place; WADlock only registers their paths.
3. **Create a profile** — choose an IWAD, add and order mods, adjust options and key bindings, pick artwork, and optionally add a desktop shortcut.
4. **Play** — launch from the Profile Library or a desktop shortcut.

WADlock starts UZDoom directly with an argument vector like this:

```text
<engine> -iwad <game.wad> [-file <mod...>] [-deh <patch...>] -config <profile runtime.ini>
         -savedir <profile>/saves [+cvar value ...] [+map MAP01] [extra args]
```

Options you edit in WADlock are written as launch-time `+cvar value` pairs, and key bindings go into a per-profile layered UZDoom config. Game output and the exact command are saved to WADlock's launch log.

## Install

WADlock is available as **prebuilt release packages** (Linux tarball and AppImage; Windows zip and per-user MSI installer) and as **source builds**. Development happens on `dev`; the protected `main` branch holds released source, and `release` is the staging branch. The maintainer adds the full release changelog in `docs/releases/<tag>.md`, then prepares a release from **Actions → Release** on `dev` with a confirm value and a descriptive title: the workflow validates branches/version/title/changelog, runs formatting, Clippy and tests on Linux and Windows, builds all four packages and website screenshots, fast-forwards `release`, and creates a **draft** GitHub release. The draft is then reviewed, merged to `main` via PR and published. There is no tag-push trigger.

### Download a release (beta)

The latest release is **`0.1.0-beta.10` — an early beta that will have bugs**. There is no final or stable release yet; the GitHub Release is marked as a prerelease with this warning.

Download the release packages (and their `.sha256` checksum files) from the repository's [GitHub Releases page](../../releases):

- `wadlock-0.1.0-beta.10-linux-x86_64.AppImage`
- `wadlock-0.1.0-beta.10-linux-x86_64.tar.gz`
- `wadlock-0.1.0-beta.10-windows-x86_64.msi`
- `wadlock-0.1.0-beta.10-windows-x86_64.zip`

Each package contains the prebuilt binary, icons, branding notice, README and LICENSE (plus the installer script in tarball/zip/MSI packages). The installers work entirely offline — they never download anything.

**Linux (AppImage):**

```bash
chmod +x wadlock-0.1.0-beta.10-linux-x86_64.AppImage
./wadlock-0.1.0-beta.10-linux-x86_64.AppImage
```

**Linux (tarball):**

```bash
tar -xzf wadlock-0.1.0-beta.10-linux-x86_64.tar.gz
cd wadlock-0.1.0-beta.10-linux-x86_64
./install.sh
```

**Windows (MSI):**

Run `wadlock-0.1.0-beta.10-windows-x86_64.msi` — per-user install, no administrator prompt.

**Windows (PowerShell zip):**

```powershell
Expand-Archive .\wadlock-0.1.0-beta.10-windows-x86_64.zip -DestinationPath .
cd .\wadlock-0.1.0-beta.10-windows-x86_64
powershell -ExecutionPolicy Bypass -File .\install.ps1
```

The Linux installer creates a `.desktop` application entry and hicolor icons. The Windows installer copies `wadlock.exe` and assets to `%LOCALAPPDATA%\Programs\WADlock` and creates a Start Menu shortcut using the bundled `.ico`. Double-clicking the **Windows MSI** opens the WADlock Setup wizard (branded dialogs, MIT license, progress, and an optional **Launch WADlock** finish checkbox); an existing install opens the update/repair/remove flow. Settings → Installed apps lists **Joscha Riedl** as the developer. Installers also write `wadlock-install.json` next to the binary (removed by uninstall) recording how WADlock was installed, so the in-app updater knows which package to fetch. The AppImage is a single executable file you can run directly after `chmod +x`, and the per-user Windows MSI installs into `%LOCALAPPDATA%\Programs\WADlock` without an administrator prompt.

WADlock can update installed copies itself from **WADlock Settings → Updates**: AppImage and Linux tarball installs replace the program file in place and restart automatically through the updated app; Windows zip and MSI installs close WADlock, swap the files or run Windows Installer, and restart automatically. Every update is downloaded from the exact GitHub release asset URL, verified against GitHub's published SHA-256 digest, and never touches your library, profiles, saves, artwork or settings. Source-build installs and unrecognized locations show an **Open release page** button instead of self-installing.

### Build and install from source

Requirements:

- **Linux:** Wayland or X11 with working OpenGL, Rust 1.95+ with Cargo, `pkg-config` and the libudev development files for controller/key-binding capture.
  - Debian/Ubuntu: `sudo apt install pkg-config libudev-dev`
  - Fedora: `sudo dnf install pkgconf-pkg-config systemd-devel`
  - Arch: `sudo pacman -S pkgconf systemd-libs`
- **Windows:** Rust 1.95+ with the MSVC toolchain. No extra system packages are needed.
- **Optional on Linux:** Flatpak (for the Flathub engine option), Bubblewrap (`bwrap`, for optional AppImage sandboxing), `desktop-file-validate` and `update-desktop-database` for desktop-entry validation and cache refresh.

**Linux:**

```bash
git clone https://github.com/joschariedl/wadlock.git
cd wadlock
./install.sh
```

**Windows (PowerShell):**

```powershell
git clone https://github.com/joschariedl/wadlock.git
cd wadlock
powershell -ExecutionPolicy Bypass -File .\install.ps1
```

The default per-user installs need no root or administrator rights.

Default install locations:

- **Linux:** `~/.local/bin/wadlock` (plus `wadlock-install.json` next to it), the **WADlock** app launcher in `~/.local/share/applications/wadlock.desktop`, hicolor icons, and the branding notice in `~/.local/share/doc/wadlock/`.
- **Windows:** `wadlock.exe`, `wadlock-install.json`, assets and README/LICENSE in `%LOCALAPPDATA%\Programs\WADlock`, plus a **WADlock** Start Menu shortcut in `%APPDATA%\Microsoft\Windows\Start Menu\Programs\WADlock\WADlock.lnk`. Your library data in `%APPDATA%\wadlock` and `%LOCALAPPDATA%\wadlock` is never touched by the installer or uninstaller unless you explicitly choose to delete all WADlock data during uninstall.

Useful installer options:

```bash
./install.sh --no-build          # reuse target/release/wadlock from this checkout
./install.sh --prefix DIR        # install to DIR/bin and DIR/share
sudo ./install.sh --system       # install under /usr/local
./install.sh --icon image.png    # custom app icon
./install.sh --no-desktop        # CLI only
./install.sh --uninstall         # remove installed files, keep your library
./install.sh --uninstall --delete-data  # also permanently delete all WADlock data
```

```powershell
.\install.ps1 -NoBuild                            # reuse target\release\wadlock.exe from this checkout
.\install.ps1 -Prefix C:\Tools\WADlock           # custom install directory
.\install.ps1 -NoShortcut                         # skip the Start Menu shortcut
.\install.ps1 -Uninstall                          # remove installed files, keep your library
.\install.ps1 -Uninstall -DeleteData              # also permanently delete all WADlock data
```

Run `./install.sh --help` or `.\install.ps1 -Help` for the full list. Neither installer edits shell startup files or registry autostart entries.

## Usage

```text
wadlock                    Open the library GUI
wadlock --profile <ID>     Open focused on a profile
wadlock --launch <ID>      Launch a profile headlessly (used by shortcuts)
wadlock --delete-all-data  Permanently delete all WADlock data on this PC
wadlock --version          Print version
wadlock --help             Show help
```

On first run, the setup wizard can install an engine, choose your monitor, install Freedoom and create your first profile. Afterwards, manage engines and game IWADs under **Engine & IWADs**, register reusable mods in **Mod Library**, and create profiles from **Profile Library → New profile**. Options live in **UZDoom Options** or a profile's **All options** tab; controls live in a profile's **Keymap** tab or **UZDoom Options → Key bindings**. Choose which monitor UZDoom opens on under **WADlock Settings → Display**; **WADlock Settings → Updates** manages WADlock's own update channel and automatic update check; **WADlock Settings → Integrations** has the opt-in **Discord Rich Presence** toggle; on Linux, **WADlock Settings → Compatibility** also offers the Wayland window fix and a **UZDoom SDL video backend** selector (Auto / Wayland / X11 / XWayland).

### Where WADlock keeps files

| Purpose | Default location |
| --- | --- |
| State and global config | `~/.config/wadlock/` |
| Profiles, downloaded IWADs, engines, artwork, logs | `~/.local/share/wadlock/` |
| Download cache | `~/.cache/wadlock/` |
| Profile shortcuts | `~/.local/share/applications/wadlock-*.desktop` (Linux) · `%APPDATA%\Microsoft\Windows\Start Menu\Programs\WADlock\<Profile Title>.lnk` plus an optional Desktop `<Profile Title>.lnk` and a generated `profile-*-shortcut.ico` in WADlock's artwork folder (Windows) |
| Installed app files | Linux: `~/.local/bin/wadlock` + XDG data dirs · Windows: `%LOCALAPPDATA%\Programs\WADlock` + Start Menu `WADlock\WADlock.lnk` |

`state.json` is written atomically with mode `0600` on Unix. A corrupt file is backed up beside it, and a library from a newer WADlock version is refused instead of overwritten.

On Windows the same layout lives under `%APPDATA%\wadlock` (state) and `%LOCALAPPDATA%\wadlock` (profiles, engines, WADs, artwork, logs and cache). Set `WADLOCK_HOME=/path/to/folder` to keep everything under one portable folder (`config/`, `data/`, `cache/`) on any platform; it overrides the default locations and is what the isolated integration tests use. Set `WADLOCK_TIMING=1` when starting WADlock to print opt-in timing lines for startup, profile/archive scans, compatibility checks, artwork refreshes and option-scope switches.

### Freedoom and game IWADs

WADlock recommends **Freedoom 0.13.0** as its free IWAD collection: **Phase 2** for Doom II mods, **Phase 1** for Doom 1/Ultimate Doom episode mods and **FreeDM** for free deathmatch. You can also import `doom.wad`, `doom2.wad`, `TNT.WAD`, `PLUTONIA.WAD`, `heretic.wad`, `hexen.wad`, `strife1.wad`, `chex.wad` and similar files you own, or standalone `.ipk3`/`.iwad` games containing an `IWADINFO` lump (for example `boa.ipk3` from Blade of Agony). WADlock never downloads commercial games; free IWADs such as [Blasphemer](https://github.com/Blasphemer/blasphemer) can be imported after you download them from their projects.

## Build from source

```bash
cargo build --release
cargo test --workspace
./target/release/wadlock
```

Release builds use thin LTO, one codegen unit and stripped symbols. `wadlock-core` contains the GUI-free library (state, options catalog, WAD/PK3 inspection, artwork, compatibility, launch planning, downloads and desktop entries); `wadlock-app` is the eframe/egui front end.

**Branching and release model:** `main` is the protected released branch; `dev` is where development happens (pushing to `dev` runs no CI); `release` is an unprotected staging branch. When the next version is ready, bump `Cargo.toml` on `dev`, add the full release changelog in `docs/releases/<tag>.md`, and manually run **Release** (`.github/workflows/release.yml`) from `dev` with `confirm = publish` and a descriptive `title`. CI validates that `main` and `release` are ancestors of `dev`, that `v<version>` is unused, and that the descriptive title and non-empty `docs/releases/<tag>.md` changelog are present; it runs Linux + Windows checks/tests, builds the Linux tarball and AppImage and the Windows zip and MSI (plus `.sha256` sidecars), captures the 12 website screenshots, fast-forwards `release` to the tested commit, and creates a **draft** GitHub release titled `v<version> – <title>` with the packages and notes (beta disclaimer, required `docs/releases/<tag>.md` changelog, packaging instructions, and generated notes; tags containing `-` are marked prerelease). Review and merge `release` into `main` via a protected PR, then publish the draft release (creating the tag) and fast-forward `dev` and `release` to the new `main` before the next cycle. The `screenshots-folder` job still updates `screenshots/` and `docs/images/wadlock-library.png` on `main` (or opens an `automated/screenshots-<tag>` PR if protection blocks a direct push).

### Windows

The same workspace builds and passes the full test suite on Windows. The Windows installers are `install.ps1` (source checkout or release zip) and the per-user Windows MSI installer. For a source build from a checkout with Rust 1.95+ (MSVC toolchain):

```powershell
cargo build --release --locked
cargo test --workspace --locked
.\install.ps1
```

On Windows:

- **Engine:** **Engine & IWADs** (and the first-run wizard) can download the official UZDoom Windows x86_64 zip from GitHub, verify GitHub's published SHA-256 digest and extract it safely into `%LOCALAPPDATA%\wadlock\engines\UZDoom-<version>-windows-x86_64`. Extraction is bounded and rejects traversal/absolute/drive paths, symlinks, encrypted entries, duplicates and oversized archives; the extracted `uzdoom.exe` becomes the selected engine (`Auto` or **Windows build**) and can be updated or uninstalled from its card. An existing `uzdoom.exe` also works through **System UZDoom**.
- **Rendering:** the Windows build uses `wgpu` on **Direct3D 12** (low-latency swapchain), while Linux keeps the `glow` OpenGL backend.
- **No console window:** release builds are linked as Windows GUI binaries, so opening the app or a profile shortcut shows only the WADlock window — no Command Prompt window appears alongside it.
- **Shortcuts:** the profile **Launch & desktop** tab creates a Start Menu shortcut in **Start Menu → Programs → WADlock** as a Shell `.lnk` named after the profile title 1:1 (for example `Project Brutality.lnk`, preserving capitalization) that runs `wadlock.exe --launch <profile-id>`. The profile icon is converted into a multi-size `.ico` (16–256 px) under WADlock's artwork, and the **Also add a shortcut on my Desktop** toggle additionally places the same `.lnk` on the user's Desktop (including OneDrive-redirected Desktops). Update/Remove work for both locations. Shortcuts are written through the Windows Shell COM API, never through PowerShell or a shell command line.
- **Key bindings:** keycap labels follow the active Windows keyboard layout (Win32 `GetKeyboardLayout`/`MapVirtualKeyExW`/`ToUnicodeEx`) just like XKB on Linux, so German/French/etc. symbol keys display their printed legends while UZDoom key ids and capture stay physical.

`wadlock-core` keeps OS-specific behaviour behind a small platform boundary (`platform::{paths, engine, desktop, launch, util}`): Windows uses `%APPDATA%`/`%LOCALAPPDATA%` for data, the Windows shell (`ShellExecuteW`) for opening folders and links, and `OpenProcess` for stale single-instance lock recovery. Flatpak/AppImage engine strategies, the Wayland window fix and `.desktop` entries are Linux-only and either compile to no-ops or report a clear unsupported error on Windows. `install.sh` is Linux-only; `install.ps1` is Windows-only.

See [`docs/DESIGN.md`](docs/DESIGN.md) for architecture, [`docs/SECURITY.md`](docs/SECURITY.md) for the trust model and [`AGENTS.md`](AGENTS.md) for contributor/agent guidance.

## Contributing

WADlock is open source and contributions are welcome. `main` is the protected released branch, `dev` is where maintainers develop (ordinary pushes run no CI), and `release` is the staging branch fast-forwarded by the release workflow. Contributors fork the repository, make changes on a branch and open a pull request against `main`. See [`CONTRIBUTING.md`](CONTRIBUTING.md) for the workflow and local checks. Release drafts, tags and GitHub Releases are handled by the maintainer.

## Credits and license

- **Creator:** WADlock is created and maintained by **Joscha Riedl**.
- **Branding & UZDoom:** the WADlock icon is an original pixel-built cyan **W** on a deep-teal tile, using a palette inspired by UZDoom's official cyan and deep teal; `assets/wadlock.ico` is generated from the same mark for Windows shortcuts. WADlock is an independent project, not affiliated with, sponsored by or endorsed by the UZDoom Team. See [`assets/BRANDING-NOTICE.md`](assets/BRANDING-NOTICE.md).
- **Fonts:** Barlow and Barlow Condensed are bundled under the SIL Open Font License 1.1 (`crates/wadlock-app/assets/fonts/OFL.txt`).
- **License:** WADlock source code, documentation and icon artwork are MIT-licensed (`LICENSE`), except the bundled Barlow/Barlow Condensed fonts (SIL OFL 1.1).
- **Third-party crates:** Rust dependencies retain their own licenses (for example `sevenz-rust2`, Apache-2.0, for read-only PK7/7z inspection, `gilrs`, Apache-2.0/MIT, for controller input, `windows`, MIT OR Apache-2.0, for Windows Shell shortcut creation, and `windows-sys`, MIT OR Apache-2.0, for Windows shell/process/keyboard integration, `notify`, CC0-1.0, for filesystem change watching).
