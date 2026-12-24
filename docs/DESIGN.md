# WADlock — Design

This document explains how WADlock is put together: the crates, persisted data model, the main pipelines (library, artwork, compatibility, engine, launch, desktop, downloads) and the UI layer. For the security stance see [`SECURITY.md`](SECURITY.md); for the agent quick-start see [`../AGENTS.md`](../AGENTS.md).

## Goals and non-goals

**Goals**

- Native, fast, slim, visually polished Linux launcher for UZDoom; Windows front end later.
- Local-first: no account, telemetry or web view. A single binary with a GUI-free core library that can be tested headlessly and reused.
- Make modded Doom approachable: profiles own the whole launch (game WAD, ordered mods, settings, saves, config, artwork, desktop shortcut).
- Honest, explainable compatibility advice and verified, cancellable downloads from trusted sources only.
- Steam-like library presentation with automatic artwork extracted from the user's own WAD files.

**Non-goals (for now)**

- Managing GZDoom/Zandronum or other source ports (UZDoom is the target).
- Downloading commercial game WADs from third-party sites.
- Executing or fully parsing every mod scripting language; checks are conservative and advisory.
- Auto-updating itself or the engine without the user pressing a button.
- Distributing precompiled Linux WADlock binaries: Linux installs are **source-only**; users always build locally with Cargo. There are no binary release artifacts or installer download modes.

## Workspace layout

| Crate | Kind | Responsibility |
| --- | --- | --- |
| `wadlock-core` | library | Paths, persistent model and state, settings validation/translation, the bundled UZDoom options catalog and ini-section parsing (`catalog.rs` + `assets/uzdoom-options.json`), WAD/PK3/picture/palette inspection, artwork generation, compatibility heuristics, engine discovery/install, downloads, launch planning/spawning, desktop entry generation, library mutations. No GUI dependencies. |
| `wadlock-app` | binary `wadlock` | CLI parsing, eframe/egui UI, theme and painted widgets, image texture cache, background job runner, views (including the full UZDoom options browser in `views/options.rs`), onboarding, overlays. |

The checked-in catalog JSON is generated from UZDoom's own metadata by `tools/gen_uzdoom_options.py` (menu layout from `wadscr/static/menudef.txt`, English strings from `uzdoom.pk3`'s `language.csv`, defaults and cvar descriptions from a headless `uzdoom +cvarsearch +quit` dump). It currently mirrors **UZDoom 5.0.4**: 15 categories, 538 options (374 enum, 101 number, 53 color, 10 text; the two number rows for `vid_defwidth`/`vid_defheight` are synthesized because UZDoom drives them from a custom picker). The JSON is compiled into `wadlock-core` with `include_str!`, so builds and runtime never need UZDoom sources.

`wadlock-app` depends on `wadlock-core` by path. Shared dependency versions and the release profile live in the root `Cargo.toml`. Key dependencies: `eframe 0.38.1` (`glow`, `wayland`, `x11`, `system_fonts`, `default_fonts`, `clipboard`, `links`), `rfd 0.18` (native file dialogs), `image 0.25` (PNG/JPEG/WebP), `ureq 3.6` with rustls, `zip 9.10` (deflate via zlib-rs), `sha2`, `serde`/`serde_json`, `shell-words`, `uuid`, `directories`, `env_logger`, `anyhow`.

Fonts (Barlow Regular/Medium/SemiBold and Barlow Condensed SemiBold/Bold, SIL OFL 1.1) are bundled into the binary through `include_bytes!` in `theme.rs`; `assets/fonts/OFL.txt` carries the license.

Distribution files live at the repository root: `assets/wadlock.svg` (source brand tile: UZDoom-cyan rounded square `#2EEDFC` with a deep-teal `#033F53` padlock whose body holds the UZDoom emblem as a cyan cutout), its rendered `assets/wadlock.png` (512×512 RGBA, also compiled into the binary as the window icon), `assets/BRANDING-NOTICE.md` (attribution/CC BY-SA 4.0 notice for the adapted UZDoom emblem) and `install.sh` (source-only builder/installer/uninstaller). There is no release packaging script: precompiled Linux binaries are never distributed. The app sidebar subtitle reads “UZDOOM LIBRARY & LAUNCHER”.

## Persisted data model (`model.rs`)

The single state file is `state.json` (`STATE_VERSION = 1`). Every optional/new field has a serde default so older files load cleanly.

```text
AppState
├─ version, created_at, updated_at
├─ engine: EngineConfig
│    kind (auto | flatpak | app_image | system), flatpak_id,
│    appimage_path, appimage_version, system_path,
│    last_update_check, auto_update_check
├─ iwads: Vec<Iwad>
│    id, name, path, game (GameFamily), source (freedoom | imported | steam | scanned),
│    version, size, sha256, banner, icon, added_at
├─ profiles: Vec<Profile>
│    id (UUID), title, description, iwad_id,
│    mods: Vec<ModEntry { path, enabled, kind, title, sha256, size, note }>,
│    banner, icon, artwork_auto, config_mode (legacy persisted field),
│    inherit_global_settings, settings: GameSettings, launch: LaunchOptions,
│    desktop: DesktopIntegration { enabled, desktop_file, icon_file },
│    favorite, tags, source, created_at, updated_at, last_played, playtime_secs,
│    ingame_cvars: BTreeSet<String> (In-game source markers)
├─ global_settings: GameSettings
├─ library_roots: Vec<PathBuf>        (reserved for future scanning)
├─ first_run_complete: bool
├─ layered_configs_migrated: bool      (one-time legacy global.ini migration marker)
├─ wayland_window_fix: bool            (default true; App settings toggle)
└─ ui: UiPrefs { sort, selected_profile }
```

`GameSettings` stores curated quick-setting fields (`fullscreen`, `width`, `height`, `vsync`, `max_fps`, `music_volume`, `sfx_volume`, `mouse_sensitivity`, `always_run`, `crosshair`, `dynamic_lights`, `texture_filter`) plus `overrides: BTreeMap<String, String>` for generic options-browser values keyed by lower-case cvar name. `None` means "inherit global" for profile overrides layered on globals, or "default" for global values. `GameSettings::overlay` merges profile `Some` fields over global settings and replaces global `overrides` with profile keys. `state::sync::prepare_runtime_config` applies Global defaults (when `inherit_global_settings`) then profile settings on top of the immutable vanilla baseline to materialize each profile's runtime ini. The legacy `extra_cvars: Vec<CvarSetting>` field is still deserializable (`skip_serializing`) and is migrated into `overrides` by `state::load_state` for global and every profile's settings. `wayland_window_fix` defaults to `true` when absent from older state files; `layered_configs_migrated` defaults to `false` and triggers the one-time legacy `global.ini` migration.

`ModKind` is derived from the extension: `.wad` → `Wad`; `.pk3/.ipk3/.pke/.zip` → `Archive`; `.pk7` → `Pk7`; `.deh/.bex` → `Dehacked`; everything else → `Other`.

## Filesystem layout (`paths.rs`)

`AppPaths::discover()` builds XDG paths, and `AppPaths::with_root(root)` gives deterministic test paths.

| Field | Default |
| --- | --- |
| `config_dir` | `$XDG_CONFIG_HOME/wadlock` (`~/.config/wadlock`) |
| `state_file` | `<config>/state.json` |
| `global_config` | `<config>/uzdoom/global.ini` (legacy shared config, kept as one-time migration source/backup; never used as the launch baseline) |
| `profile_runtime_config(id)` | `<data>/profiles/<id>/uzdoom.runtime.ini` (per-profile layered config materialized before launch) |
| `profile_snapshot(id)` | `<data>/profiles/<id>/uzdoom.runtime.snapshot.json` (expected/baseline maps + mtime for extracting in-game changes) |
| `data_dir` | `$XDG_DATA_HOME/wadlock` (`~/.local/share/wadlock`) |
| `profiles_dir`, `profile_dir(id)` | `<data>/profiles/<id>` |
| `profile_config(id)` | `<data>/profiles/<id>/uzdoom.ini` (legacy isolated config path; unused by layered launches) |
| `profile_saves(id)` | `<data>/profiles/<id>/saves` |
| `wads_dir` | `<data>/wads` (downloaded Freedoom IWADs) |
| `engines_dir` | `<data>/engines` (verified AppImage) |
| `artwork_dir` | `<data>/artwork` |
| `logs_dir`, `log_file` | `<data>/logs`, `<data>/logs/wadlock.log` |
| `downloads_dir` | `$XDG_CACHE_HOME/wadlock/downloads` |
| `desktop_dir` | `$XDG_DATA_HOME/applications` |
| `cache_dir` | `$XDG_CACHE_HOME/wadlock` |

`ensure()` creates the directories needed by the app. `state::save_state` writes atomically and sets mode `0600` on Unix. `util::atomic_write` writes a unique sibling temp file, fsyncs, then renames.

## Core pipelines

### 1. Library mutations (`library.rs`)

`add_iwad` canonicalizes the path, rejects duplicates, calls `wad::inspect_iwad` (must be an `IWAD` header), hashes the file, derives a friendly name from the filename (e.g. `freedoom2.wad` → `Freedoom: Phase 2`, `doom2.wad` → `DOOM II`), generates artwork via `auto_art_for_iwad`, and appends the `Iwad`.

`build_mod_entry` canonicalizes a mod file, checks the extension, rejects WADs whose header is `IWAD`, computes size and SHA-256. `create_profile` resolves the IWAD, builds mod entries (deduping canonical paths), derives a title/description when omitted (e.g. "<IWAD> + <last mod title>" / "N mods on <IWAD>."), and generates initial artwork. `add_mod`, `remove_mod`, `set_mod_enabled`, `move_mod`, `apply_suggested_order`, `set_profile_iwad` and `regenerate_art` all mark the profile as updated and refresh automatic artwork when `artwork_auto` is true. `apply_custom_art` re-encodes custom banner/icon images and sets `artwork_auto = false`. `delete_profile` only removes the state entry; the UI removes any desktop entry first and deliberately leaves saves/artwork on disk.

### 2. WAD / PK3 inspection (`wad.rs`)

Readers are **bounded and read-only**:

- WAD header must be `IWAD` or `PWAD`; lump count ≤ 1,000,000; file ≤ 4 GiB; directory must lie inside the file. Lump names are upper-cased and trimmed at NUL. `read_lump_limited` validates offset/size and the caller's byte limit.
- Map markers: `E#M#` (4 chars) and `MAP##` (5 chars) at top level (WAD lumps) or as path components in zip entry names (e.g. `maps/map01/things`). `family_from_maps` maps only-episode → Doom 1, only-numeric → Doom 2.
- `GAMEINFO` (text lump / root `gameinfo` entry) yields `IWAD=` and `GAMENAME=`.
- `DECORATE`, `ZSCRIPT` and zip `.zs/.zc/.dec/decorate` scripts are read up to an 8 MiB budget and scanned line by line for `actor <name>` / `class <name>` declarations (comments stripped, 5,000-name cap).
- PK3 archives are opened as read-only zips; entry count ≤ 200,000; art entries are read on demand and size-limited. **PK7 is not inspected.**
- `decode_picture` decodes Doom patch columns into RGBA with a 256-colour `PLAYPAL` (first 768 bytes of the lump). `read_wad_palette`/`read_zip_palette` feed this. Images are never written to disk by the inspector.

### 3. Automatic artwork (`artwork.rs`)

`auto_art_for_iwad(paths, id, iwad_path)` and `auto_art_for_profile(paths, id, iwad_path, mod_paths)` produce PNG files under `artwork_dir`:

1. Search enabled mod files from **last to first** for the first available title picture (`TITLEPIC`, `TITLE`, `INTERPIC`) and logo (`M_DOOM`, `M_HTIC`, `M_HEXEN`, `M_STRIFE`, `M_CHEX`). A WAD source is read by lump name; a zip source uses `wad::read_zip_entry_matching` to score entries by **basename anywhere in the archive** (nested staging folders and `graphics/`/`patches/`/`HIRES/` paths work), preferring image extensions, and accepts mod-suffixed logo variants such as Project Brutality's `HIRES/M_DOOMPB.png` via the `m_doom*` prefix. Raw images are decoded by magic bytes; otherwise the bytes are decoded as a Doom picture using that source's palette (falling back to the supplied IWAD palette).
2. If any mod provides title or logo art, that mod art set wins over the IWAD (logo-only mods get a logo-derived banner); otherwise fall back to the IWAD's art, then deterministic UZDoom-palette placeholders (dark blue-teal gradient, cyan/pale-cyan/teal accents, hazard stripes/rings for banners; cyan padlock emblem for icons seeded by profile id/path via FNV-1a).
3. `render_banner` (1280×720): a blurred darkened cover background from the source image (tiny resize + smooth upscale), the foreground fitted into 1120×640 (nearest-neighbour when upscaling small pixel art, capped at 4×), a gradient darkening the lower part for text readability, and a 3 px UZDoom-cyan accent line along the bottom. `render_logo_banner` composes a banner from a logo-only mod: dark radial teal glow, faint concentric rings, the fitted logo centred, and the cyan accent line.
4. `render_icon` (512×512): if the source has alpha, it is composited on a glowing circular cyan/blue-teal background with faint rings; otherwise a square centre-crop with a vignette. The generated placeholders use the same background, rings and a lock + play-triangle glyph.
5. Custom banner/icon images are decoded (≤ 64 MB, ≤ 16,384 px per side), resized/cropped by the same renderers and written as PNG. The original filename is not retained beyond the resulting PNG in `artwork_dir`.

Artwork refresh is triggered on loadout mutation; the UI image cache detects changed files by mtime + size. The generated banner is what the library card/spotlight/hero show; icons are used in cards, the sidebar, the hero tile, the artwork tab and as the `.desktop` `Icon` path.

### 4. Compatibility checks (`compat.rs`)

`inspect_profile(profile)` returns `CheckedMod` for every entry (including disabled ones): display name, enabled, missing flag, `Option<ModInfo>`, sha256. `check_profile(profile, iwad, iwad_info, checked)` creates a `CompatibilityReport { issues, checked, enabled_count, maps }`:

| Code | Severity | Meaning |
| --- | --- | --- |
| `missing-iwad`, `iwad-file-missing`, `iwad-invalid`, `iwad-not-iwad` | Error | A profile cannot start without a readable IWAD whose header is `IWAD`. |
| `mod-missing`, `mod-invalid` | Error | Enabled mod is gone or unreadable (PK7 is exempt from `mod-invalid`). |
| `iwad-in-mods` | Error | A PWAD list contains a file with an `IWAD` header. |
| `pk7-uninspected` | Info | PK7 contents can't be inspected yet but UZDoom can load it. |
| `unknown-file-type` | Warning | Unsupported extension; UZDoom may ignore it. |
| `duplicate-path`, `duplicate-content` | Warning | Same path twice or same SHA-256 as another enabled entry. |
| `map-family-doom2-on-doom1` / `map-family-doom1-on-doom2` | Warning | The mod defines `MAP##` maps on a Doom 1-style IWAD (or `E#M#` on Doom 2), which may miss resources or actors. |
| `gameinfo-iwad-mismatch` | Warning | `GAMEINFO IWAD=` names a different game family than the profile IWAD. |
| `multiple-total-conversions` | Warning | Two or more enabled files declare a `GAMENAME`; loading two standalone games together is usually broken. |
| `actor-collision` | Warning | Two or more enabled files define the same actor/class name (normal for patches; a red flag between gameplay mods). |
| `resource-overlap` | Warning | Two enabled files share ≥ 8 non-ignored lumps and ≥ 15% of the smaller file's lumps; the later file wins those lumps. |
| `maps-found` | Info | Lists up to eight detected maps and reminds you about the start-map field. |

The report's `status()` is `Blocked` if any Error exists, `Warnings` if any Warning exists, else `Ready`. Checks are advisory: they never claim a loadout is guaranteed to run. `CompatibilityReport`, `Issue` (with owned string code), `CheckedMod`/`ModInfo`, `Severity` and `ModOptionSource` are serde-serializable for `compat::CachedReport` (versioned by `REPORT_CACHE_VERSION`). The UI (`WadlockApp::report_for`) hashes IWAD path/game/metadata and each mod path/enabled/title/sha256/mtime/len; the resulting key + report + mod options are persisted to `$XDG_CACHE_HOME/wadlock/compat/<profile-id>.json` via `atomic_write_json`. Memory cache is checked first, then the disk cache only when profile id + key + version match, so reopening a profile or restarting WADlock does not rescan large archives until a mod/IWAD/file/order/enabled state changes or Recheck invalidates it. On a cache miss it returns `ReportState::Pending` immediately and runs `inspect_profile` + `check_profile` on a `wadlock-compat` worker thread; `logic()` drains the result via `poll_report()`, writes the disk cache and requests a repaint. The detail page renders at once using `instant_report` (mod names/enabled/missing state only): the tab badge says “Checking…”, mod summaries say “Inspecting file in the background…”, Suggest order is disabled, and the Readiness card shows an indeterminate progress bar until the report arrives. This prevents large archives (e.g. a 600 MB mod PKZIP) from freezing the UI when a profile is opened. `invalidate_report()` (Recheck/create/delete) clears memory cache, pending scan and disk cache; deleting a profile removes its cache file.
- The same background worker also calls `mod_options::discover_mod_options` for the enabled mods and stores the `Vec<ModOptionSource>` next to the compatibility report. `views/options.rs` reads it through `mod_options_for(profile)`; the top-level Options view triggers the scan when a profile is in its scope picker. While pending, the profile's **Mod options** category shows a progress card instead of rows.

`suggested_order` scores files into buckets: 0 maps pack, 1 other resources, 2 texture/flat/sprite/sound/music packs, 3 actors or total conversions, 4 DeHackEd patches; stable within each bucket. Because DeHackEd patches are emitted with `-deh` separately, the bucket only affects display order for them.

### 5. Settings and cvars (`settings.rs`)

`validate_settings` checks resolution pairs (both or neither, 320..=16,384 px), `max_fps ≤ 1000`, volumes in 0..=1, mouse sensitivity 0.1..=20.0, texture filter in `{0..=6}` (UZDoom's seven `FilterModes` values, default 6) and all cvar overrides and legacy entries (name ASCII letter first, then alphanumeric/`_`/`.`, ≤ 64 chars; value non-empty, ≤ 256 chars, single line, no control characters, not starting with `+`). `to_cvar_args` produces ordered `+name value` pairs: `vid_fullscreen`, `vid_defwidth`, `vid_defheight`, `vid_vsync`, `vid_maxfps`, `snd_musicvolume`, `snd_sfxvolume`, `m_sensitivity_x`, `m_sensitivity_y` (both from the quick `mouse_sensitivity` field), `cl_run`, `crosshair`, `r_dynlights`, `gl_texture_filter`; then generic `overrides` in `BTreeMap` key order; then legacy `extra_cvars` if a caller bypassed state loading. Booleans are `1`/`0`; floats are formatted with up to 3 decimals, trailing zeros stripped. `TEXTURE_FILTER_OPTIONS` mirrors UZDoom's menu labels and order for values `0,1,5,6,2,3,4`.

Layered config rule: WADlock composes **vanilla baseline < Global defaults < profile settings** per profile. `sync::prepare_runtime_config` writes `uzdoom.runtime.ini` from the immutable `assets/vanilla-uzdoom.ini` + Global defaults (when `inherit_global_settings`) + `profile.settings`, preserving runtime-only mod cvars/non-cvar sections, and stores the expected/baseline effective maps in the snapshot. `launch::build_plan` passes that file with `-config` and records dynamic `+cvar` launch args (window fix, mute, extra args) in the snapshot expected map. After UZDoom saves, `sync::extract_profile_changes` compares the final effective cvar map against expected: changed values become profile values (marked **In-game**) or are removed when they match the baseline map; `win_w/h/x/y` are ignored and resolution/mouse axes route into managed fields. `WadlockApp::logic` polls extraction every ~800 ms and `play_profile` extracts before launch. `to_cvar_args` still emits curated managed fields and overrides as launch args; `vid_defwidth`/`vid_defheight` and `win_w`/`win_h` aliases follow invariant 10.

#### Options catalog and config sections (`catalog.rs`)

- `catalog::catalog()` parses the bundled JSON once (`OnceLock<Catalog>`): categories in menu order, `OptionDef`s with `cvar`, `label`, `desc`, `cat`, `group`, `kind` (`Enum`/`Number`/`Text`/`Color`), `choices` (`[value, label]` pairs), numeric `min`/`max`/`step`/`decimals`, and engine `default`. Lookup helpers: `option(cvar)`, `category(id)`, `options_in_category(id)`, `has_cvar(cvar)`.
- `managed_field(cvar)` maps curated quick-setting cvars to `ManagedField` (`vid_fullscreen`, `vid_defwidth`, `vid_defheight`, `vid_vsync`, `vid_maxfps`, `gl_texture_filter`, `snd_musicvolume`, `snd_sfxvolume`, `cl_run`, `r_dynlights`, `crosshair`). Curated controls and the options browser therefore read/write the same `GameSettings` fields. `m_sensitivity_x`/`m_sensitivity_y` are not managed fields but show the quick `mouse_sensitivity` value as their baseline until overridden per axis. `crosshair` 0/1 maps to the quick bool; other crosshair styles (2..=100) are stored as an override.
- `IniValues::parse` is a tolerant, lower-casing reader for UZDoom ini files. `ini_baseline(ini, prefix, cvar)` implements UZDoom's precedence (`[GlobalSettings]` first, then game sections in order, later entries winning); `ini_global_value`/`ini_game_value` expose those layers separately and `values_equivalent` normalizes boolean/numeric spellings. `remove_game_cvar_from_ini(text, prefix, cvar)` removes one cvar only from that game prefix's sections while preserving comments/formatting and other games; it backs Reset-to-Global for profile options. `config_section_prefix(GameFamily)` maps Doom/Freedoom/unknown → `doom`, Heretic → `heretic`, Hexen → `hexen`, Strife → `strife`, Chex → `chex`.
- `wad_section_cvars(ini, prefix)` / `all_wad_section_cvars(ini)` collect cvars saved under `<prefix>.ConsoleVariables`, `.Player`, `.Player.Mod`, `.LocalServerInfo`, `.LocalServerInfo.Mod`, `.ConfigOnlyVariables`, `.ConfigOnlyVariables.Mod` and `.UnknownConsoleVariables` (deduplicated in UZDoom's effective precedence, highest-priority mod/config-only sections first, preserving labels such as "Player · mod"). The options browser parses the profile runtime config for WAD/game/mod discovery; `OptionsScope` stores `ini`, `game_prefix`, `config_path`, `snapshot_path` and `ingame_cvars`. Baselines are always inherited Global (WADlock global override/managed field) or the stock vanilla engine/mod default — runtime game values are never baselines on profiles. Captured in-game values are stored in `profile.settings` with `Profile::ingame_cvars` markers and shown as **In-game**; explicit WADlock edits clear the marker and show **Profile override**. Baseline labels are **Global**, **Default** and **Config** (fallback saved value for unknown custom cvars only). Changing Global defaults never changes profile values. Each changed profile row has a labelled **Reset to Global**/**Reset to Default** button; Reset removes the profile value and calls `sync::clear_runtime_cvar` (removes the cvar from the runtime file game sections/GlobalSettings and snapshot) so Global/vanilla applies again. The bundled vanilla asset is never edited.
- **Layered config manager (`sync.rs`):** `VANILLA_CONFIG` embeds `assets/vanilla-uzdoom.ini`. `RuntimeSnapshot` (`runtime_mtime`, `prefix`, `expected`, `baseline`) lives in `uzdoom.runtime.snapshot.json`. `prepare_runtime_config` composes the runtime ini from vanilla + Global (`inherit_global_settings`) + profile layers: baseline sections come from vanilla merged with runtime-only extras (mod cvars), `.mod` sections preserve existing entries, and non-cvar sections (bindings/autoloads/aliases/etc.) are preserved from the existing runtime file; first launch seeds from vanilla. `add_snapshot_overrides` updates expected with dynamic launch args (`window_fix_args`, mute, extra args). `extract_profile_changes` computes final effective values for the profile prefix and compares against expected; changed cvars become profile values (or are removed when equal to baseline), `win_w/h/x/y` are ignored, mouse axes/resolution pairs route into managed fields, and unchanged/touched configs update the snapshot mtime/expected. `clear_runtime_cvar` removes a cvar from the runtime file and snapshot. `migrate_legacy_layered` (once per state via `AppState::layered_configs_migrated`) imports non-default legacy `[GlobalSettings]` into Global defaults without overwriting explicit Global state, and legacy game-section diffs into the last-played profile per game family (skipping `win_*` and unknown mod cvars), then saves. Tests in `sync.rs` cover layering, extraction/revert, mouse-axis routing and legacy migration.
- The bundled catalog uses `OptionDef.kind == Number` for crosshair (0..=100), volumes with `step 0.01`/decimals 2, FPS cap range 35..=500 (the browser widens the managed `vid_maxfps` control to 0..=1000 to match the quick setting), and hex-byte colour strings like `"ff 00 1a"` rendered through egui's sRGB colour picker. Manual entries supply `vid_defwidth`/`vid_defheight` because UZDoom drives them from a custom resolution picker rather than plain MenuDef rows.

### 6. Engine discovery and installs (`engine.rs`)

- `find_system_engine(hint)` uses the hint if executable; otherwise searches `PATH` for `uzdoom`, `UZDoom`, `uzdoom.AppImage` (Windows names are prepared with `cfg`).
- `flatpak_version(id)` tries `flatpak info --user <id>` and then `flatpak info <id>`, parsing the `Version:` line; a missing installation returns `None`.
- `resolve_engine(cfg)` returns `ResolvedEngine { kind, flatpak_id (if any), program, prefix_args, description }`:
  - `Flatpak` → `program = "flatpak"`, `prefix_args = ["run", id]` (errors if not installed),
  - `AppImage` → the configured AppImage file, checked executable,
  - `System` → detected/hinted binary,
  - `Auto` → first available of System, AppImage, Flatpak, else a descriptive error.
- `ensure_flathub_user_remote` checks `flatpak remotes --user --columns=name` (the user installation only — a system-wide Flathub remote cannot be used by `flatpak install --user`) and adds `flathub` with `flatpak remote-add --user --if-not-exists flathub https://flathub.org/repo/flathub.flatpakrepo` when missing. `install_flatpak` requires the `flatpak` binary, calls it, runs `flatpak install --user --noninteractive -y flathub <id>` and confirms the app is visible afterwards. `update_flatpak` uses `flatpak update --noninteractive -y [--user] <id>`.
- `flatpak_apply_overrides` invokes one `flatpak override --user --filesystem=<path>:ro|rw <id>` with the exact paths needed for a launch: existing IWAD/mod files are treated as paths themselves with `:ro` (so only that file is exposed, not its directory), and config/save folders (created if missing) get `:rw`. Paths containing `:` or newlines are rejected because Flatpak’s filesystem syntax cannot express them. Existing unrelated overrides are not reset.
- The UI caches probe results in `EngineStatus` (resolved engine, Flatpak binary/version, system hit, AppImage presence, short summary) and refreshes them when entering Engine & WADs, after jobs, after locate/clear actions, and on the Re-detect button.

### 7. Downloads (`download.rs`)

- **UZDoom release:** `GET https://api.github.com/repos/UZDoom/UZDoom/releases/latest` with `Accept: application/vnd.github+json` and a WADlock user agent. `GITHUB_TOKEN`, if set, is attached only to this host. `UzdoomRelease.version()` strips a leading `v`. `ReleaseAsset::sha256()` parses GitHub's `digest` field (`sha256:<64 hex>`). `linux_appimage_asset` selects the asset named `Linux-UZDoom-Release-x86_64.AppImage` (or a Linux `.AppImage` fallback); `windows_zip_asset` selects the Windows zip excluding `.pdb.zip` for future use.
- `install_uzdoom_appimage` refuses assets without a digest or with a download URL outside `https://github.com/UZDoom/`, streams the asset to `downloads/UZDoom-<version>.AppImage.part` (size cap from the asset size if known, else 512 MiB) while hashing and reporting progress, verifies SHA-256, moves the verified file to `engines/UZDoom-<version>-x86_64.AppImage`, and sets mode `0755`.
- **Freedoom:** `fetch_freedoom_catalog()` parses `https://freedoom.github.io/download.json` (map of filename → entry), keeps only safe `.wad` filenames, `https` URLs on `github.com/freedoom/` or `freedoom.github.io`, non-empty versions and valid 64-hex SHA-256s, then sorts Phase 2, Phase 1, FreeDM first. `bundled_freedoom_catalog()` holds the currently verified 0.13.0 entries so the UI works offline and when the live request fails.
- `install_freedoom` downloads the listing's zip to `downloads/<filename>.zip.part` (≤ 256 MiB), opens it as a zip, finds the requested `.wad` entry by base filename case-insensitively, reads just that entry into memory (≤ 256 MiB), checks the `IWAD`/`PWAD` signature, verifies SHA-256 against the catalog, and atomically writes `wads/<filename>`. No zip entry name is ever used as a filesystem path.
- Metadata requests use a dedicated `ureq` agent with a 30 s global timeout and 12 s connect timeout; streaming downloads use a 30 min global timeout and 20 s connect timeout. A cancelled or failed download deletes its `.part` file and never moves unverified data into its final location.

### 8. Launch planning (`launch.rs`)

`build_plan(state, profile, paths)` performs all validation before anything is created or spawned:

1. Profile id must satisfy `valid_id`; IWAD must exist in state, exist on disk and pass `inspect_iwad`.
2. Walk the mods in order, skipping disabled ones; each enabled file must exist. WADs are re-checked for a PWAD header (an `IWAD` header is rejected); `Archive`/`Pk7` go to `-file`; `Dehacked` goes to `-deh`; `Other` is rejected.
3. Resolve the profile runtime config (`profile_runtime_config(id)`): `sync::prepare_runtime_config` composes it from vanilla + Global defaults + profile settings and writes the snapshot. Reject if the config path is a directory. (Legacy `ConfigMode` remains only as a persisted field; all profiles use layered runtime configs.)
4. Ensure the profile dir and saves dir exist, resolve the engine, and build args: `-iwad <game>`, `-file <files...>` (if any), `-deh <patches...>` (if any), `-config <ini>`, `-savedir <dir>`, optional `-skill <1..=5>`, merged settings as `+cvar value` (curated fields, then `overrides` in key order), mute overrides (`+snd_musicvolume 0` / `+snd_sfxvolume 0`), optional `+map <UPPERCASE>` (validated with `valid_map_name`), and extra arguments parsed shell-style (≤ 64 args, each ≤ 4096 bytes, no NUL; quoting errors fail the launch with a clear message). `+cvar value` is applied after WAD init, so overrides also work for mod cvars defined by loaded PK3s (verified manually with a CVARINFO test mod).
5. For an AppImage whose path lacks `/dev/fuse`, set `APPIMAGE_EXTRACT_AND_RUN=1` in the child env. For the Flatpak engine, apply the scoped filesystem overrides described above.
6. **Window-size fix for Wayland fractional scaling** (`window_fix_args`), controlled by the global `AppState::wayland_window_fix` toggle (default `true`, editable in App settings → Compatibility): UZDoom's SDL backend initialises `win_w`/`win_h` to `bounds * 8 / 10` when they are unset (`-1`), and on scaled Wayland/XWayland displays that can leave the game window clipped with black areas at the bottom and right. The user's manual fix in `~/.config/uzdoom/uzdoom.ini` was `win_w=3840`, `win_h=2160`, `win_x=0`, `win_y=0` alongside native `vid_defwidth`/`vid_defheight`. WADlock mirrors it at launch:
   - `window_fix_args(merged, fix_enabled, fullscreen, ini_has_resolution, display)` returns an empty vector immediately when `fix_enabled` is false, so disabling the toggle removes every `win_w`/`win_h`/`win_x`/`win_y` and automatic-resolution argument while still keeping an explicit `vid_defwidth`/`vid_defheight` from `to_cvar_args`.
   - While enabled, an explicit Resolution emits `win_w`/`win_h` (windowed or fullscreen). `build_plan` reads `vid_fullscreen`, `vid_defwidth` and `vid_defheight` from the selected ini (`ini_value`; default fullscreen is true). When fullscreen is effective and a single display is detected, it pins `win_x=0`, `win_y=0`; if no explicit resolution is configured it also sizes the window to that display (`win_w`/`win_h`, plus `vid_defwidth`/`vid_defheight` when the ini has no resolution keys yet, i.e. a fresh config, avoiding UZDoom's 640×480 default).
   - `detect_single_display_size()` is public (the App settings card shows the detected display) and caches its result for the process lifetime behind `OnceLock`. It runs `hyprctl monitors -j` (Hyprland, only when the monitor list has exactly one entry) and falls back to `xrandr --current` (only when exactly one output is `connected`). Multi-monitor or undetectable setups return `None`, so no position or automatic size is forced there; an explicit Resolution setting still applies `win_w`/`win_h` and lets UZDoom centre the window on its adapter.
7. The returned `LaunchPlan` includes the full argv (engine + args), env, cwd (profile dir), config path, saves dir and log path. `display_command()` renders a shell-quoted string for logs/UI only — it is never executed through a shell.

`spawn_plan` opens the log in append mode, writes a timestamped header and the command, duplicates the handle for stdout/stderr, and spawns the program with stdin null in the profile directory. `validate_extra_args` exposes the parser for live UI validation. Both AppImage engine kinds and AppImages picked through Locate executable (System kind) get `APPIMAGE_EXTRACT_AND_RUN=1` when `/dev/fuse` is absent, since the check looks at the program's `.appimage` suffix.

### 9. Desktop entries (`desktop.rs`)

`desktop_file_name(profile)` produces `wadlock-<slug(title)>-<first 8 alphanumerics of id>.desktop` (slug fallback `profile`). `render_desktop_entry` builds a `[Desktop Entry]` with `Type=Application`, `Version=1.0`, `Name`, first line of description as `Comment`, `Exec=<quoted exe> --launch <quoted id>`, `Icon=<absolute icon path>`, `Terminal=false`, `Categories=Game;`, `Keywords=Doom;UZDoom;WAD;Mod;Freedoom;`, `StartupNotify=false`, `StartupWMClass=uzdoom`, `Actions=Configure;`, `X-WADlock-Managed=true`, `X-WADlock-Profile=<id>`, and a `[Desktop Action Configure]` section running `<exe> --profile <id>`. `quote_exec_arg` escapes `"`, `` ` ``, `$`, `\`, doubles `%`, and replaces newlines/control characters per the Desktop Entry spec. `desktop_string` escapes backslashes and strips control characters for free-text values.

`install_desktop` canonicalizes the exe and icon paths, writes the entry atomically into `desktop_dir`, validates it with `desktop-file-validate` if that tool is on `PATH` (removing the file and returning the validator's error if it fails), and refreshes the database with `update-desktop-database` if available. The UI's `create_or_update_desktop` calls `library::ensure_profile_icon` (regenerating art if needed), uses `std::env::current_exe()` as the executable, and stores `desktop.enabled`, `desktop_file` and `icon_file` in the profile. `remove_desktop` only deletes `wadlock-*.desktop` files inside `desktop_dir` and refuses anything else. Title/description saves refresh an active entry automatically. Deleting a profile removes its entry first and aborts if that fails.

### 10. Headless launch (`main.rs`)

`wadlock --launch <id>` loads state, finds the profile, builds the plan and spawns it without touching the GUI. Failures print to stderr and call `util::notify_failure` (`notify-send --app-name=WADlock`) because a desktop shortcut has no terminal; a missing profile explains that the shortcut is stale and should be recreated from the Launch & desktop tab. `wadlock --profile <id>` starts the GUI directly on that profile (used by the shortcut's Configure action).

### 11. Source-only installation (`install.sh`)

**Policy:** the Linux version never ships precompiled binaries. There are no binary release assets, tarballs, AppImages or download modes; every Linux user builds WADlock locally from a source checkout with Cargo (Rust 1.92+). `install.sh` is a standalone Bash installer/uninstaller for that locally built copy and never touches the network.

- **Preconditions:** installation requires a real source checkout (`Cargo.toml`, `crates/wadlock-app/Cargo.toml`, `assets/wadlock.svg`, `assets/wadlock.png`, `assets/BRANDING-NOTICE.md` beside the script). Running from outside a checkout exits with clone + build instructions. `--uninstall` does not need Cargo or the checkout.
- **Build:** default runs `cargo build --release --locked` in the checkout and installs `target/release/wadlock`; a missing `cargo` fails with a rustup hint. `--no-build` only reuses an existing `target/release/wadlock` from that same checkout (development/reinstall convenience; fails if absent). The binary must answer `--version` with `wadlock <version>` before installation proceeds.
- **Options:** `--no-build`, `--icon PATH` (override with one `.svg` or `.png`; default uses both checkout icons), `--no-desktop` (binary only; skips icons, notice and launcher), `--user` (default), `--prefix DIR` (absolute path; `DIR/bin` + `DIR/share`), `--system` (`/usr/local`; requires root and never invokes sudo itself), `--uninstall` (same scope/prefix flags), `-h/--help`. Unknown or removed flags (including any legacy `--release`/`--version`/`--binary` modes) are rejected.
- **Install locations:** per-user default writes `~/.local/bin/wadlock` (0755) and uses `${XDG_DATA_HOME:-~/.local/share}` for the rest (XDG_DATA_HOME must be absolute). Installed files: `DATA_DIR/applications/wadlock.desktop` (0644), `DATA_DIR/icons/hicolor/scalable/apps/wadlock.svg` and `DATA_DIR/icons/hicolor/512x512/apps/wadlock.png` (0644), and `DATA_DIR/doc/wadlock/BRANDING-NOTICE.md` (0644). Every write goes through a temp file in the destination directory followed by `mv -f` (safe to replace a running binary on Linux).
- **Application launcher (`wadlock.desktop`):** `Type=Application`, `Version=1.0`, `Name=WADlock`, `GenericName=Doom Library & Launcher`, `Comment=Organize and launch UZDoom profiles, WADs and mods`, `Exec="<absolute installed binary>"` quoted per the Desktop Entry Exec spec (`\`, `"`, backtick and `$` escaped, `%` doubled, newline paths rejected), `Icon=wadlock`, `Terminal=false`, `Categories=Game;`, `Keywords=Doom;UZDoom;WAD;IWAD;Mod;Freedoom;Launcher;`, `StartupNotify=false`, `StartupWMClass=wadlock`. The temp name ends in `.desktop`, so `desktop-file-validate` (when installed) validates it before the final rename; `update-desktop-database` and `gtk-update-icon-cache` run best-effort. The winit window icon in `main.rs` is decoded from the bundled `assets/wadlock.png`, matching the installed icon. Per-profile game shortcuts are separate and created inside the app by `desktop.rs` (`Exec=… --launch <id>`, profile-artwork `Icon=`).
- **PATH and uninstall:** the script never edits shell startup files; if `BIN_DIR` is not on `PATH` it prints the export line to add. `--uninstall` removes only the five fixed installed files (binary, desktop entry, the two icon names, branding notice), refreshes caches and deliberately leaves the WADlock library untouched (state, profiles, saves, configs, downloads, artwork, per-profile shortcuts).

## UI layer (wadlock-app)

### Frame flow

```
App::logic (once per pass)                 App::ui
├─ poll_job(): take finished closure       ├─ onboarding_view  or  main_view
│    and run it against &mut self          │    ├─ Panel::left sidebar
├─ expire_toasts()                         │    └─ CentralPanel -> current view method
└─ flush_save() after 220 ms idle          ├─ overlays: modal, job card, toasts
                                           └─ if dirty: request repaint after 280 ms
```

Saving is debounced: `dirty()` marks the state and the timestamp; `App::ui` asks egui to repaint when a save is pending so `flush_save` in `logic` persists after 220 ms even if no further input arrives. Important transitions (launch, desktop create/remove, profile create/delete, job completions, onboarding finish/skip, engine selection) call `save_now()` immediately. Favorite toggles, launch-option/settings edits, sort changes and search selection rely on the debounce.

### Views

| View | Entry point | Highlights |
| --- | --- | --- |
| Library | `library_view` (`views/library.rs`) | Header with profile/WAD/mod counts, search box (filters title/description/tags), `+ New profile`. Spotlight card for the selected (or most recent) profile: 16:9 banner with a single frosted dark status chip (cyan dot, pale-cyan "Ready to play"/"Continue playing" label, thin accent border) at bottom-left; the right column top-aligns title, last-played/mod/IWAD line, truncated description and a compact row of large Play / Details / favourite buttons directly below. "All profiles" grid with sort buttons, responsive column count (`min 250 px` cards, 18 px gaps), profile cards (cover banner with scrim, favorite star, play button, icon tile, truncated title + "IWAD · N mods" meta) and action tiles (New profile; Engine & WADs when the grid only has the spotlight). Empty library state with onboarding restart and create actions. A warning callout when no engine resolves. |
| Profile detail | `detail_view` (`views/detail.rs`) | Full-width hero banner (allocated rect + overlay child UIs for Library back button, favorite button, Play button; icon tile; title, meta line). Tab row — **Loadout, Launch & desktop, All options, Artwork** — + status badge. Loadout: two columns — Profile title/description draft with Save, Game WAD combo with details and Open folder, Load order list (reorder arrows, toggle, name/meta, remove) with Suggest order / Add mods, info callout; right column Readiness card (background “Checking the loadout…” progress state, then status/counts/issue boxes/Recheck) and Engine mini card. Launch & desktop: Launch options (skill, start map with detected map chips, extra arguments with live validation, mute toggles), Config & saves (layered runtime config + saves paths, explanation of vanilla/Global/profile layers, open folder buttons; no shared/isolated config toggle), Desktop shortcut card (status badge, launcher preview tile, target path, `wadlock --launch <id>` preview, Create/Update/Remove), How launching works tips, Remove from library card. All options: embedded full options explorer for this profile (`detail_options` in `views/options.rs`), with layering explanation, search, Changed only filter, wrapping category chips and breadcrumb (`<title> › All options › <category>`). Artwork: two columns (Banner preview + file path; Icon preview, sources explanation, icon path, Regenerate and Choose image buttons). |
| Engine & WADs | `engine_view` (`views/engine.rs`) | Header + Re-detect. Upper engine controls use a two-column masonry at ≥980 px content width: left column stacks Active engine, Engine strategy (segmented buttons) and System UZDoom; right column stacks UZDoom Flatpak and Official AppImage (installed state, latest GitHub release/update hint, errors/Retry, Download/Update/Reinstall/Use). Below 980 px it falls back to a single stacked layout. Registered IWAD cards with thumbnail, game/source/version/size, path, regenerate-art/open-folder/remove icon buttons. Freedoom section with install/new-profile cards. "Other Doom-engine games" guidance card (owned IWADs, Blasphemer). Entering the view auto-runs the release check and Freedoom catalogue refresh (each once, sequential through the single job slot). |
| UZDoom Options | `options_view` + shared explorer (`views/options.rs`) | Top-level full options browser. Header title and **Editing** scope picker (Global defaults or any profile). Controls: search across option names/cvars/descriptions/categories/choices, **Changed only** toggle with count, summary of changed/engine options/layering. Wide (≥990 px central width): sticky left category rail with changed badges and an independently scrolling content pane; narrow: wrapping category chips above the scroll pane. Content has breadcrumbs (`UZDoom Options › [profile ›] category`), category header with description and changed/total counts, and grouped option cards. Each row shows label, Profile override/In-game pills, description, `cvar · Global/Default: baseline`, a right-aligned control column (right-to-left layout; reset button at far right, then Off/On segments, enum combo, slider + DragValue, vertically centred text with inherited placeholder + focused draft, sRGB colour picker with hex label) so controls sit flush with the card's right edge. Numeric controls keep the slider stepped to the option's declared increment (snapping on user edits), while the adjacent numeric field accepts finer values up to six decimals for non-integer options and preserves them unrounded (for example `0.16` on a `0.1`-step slider); integer options remain whole numbers. **Mod options** (profile scopes only) lists options declared by the enabled WAD/PK3/ZIP mods themselves, discovered in the background from bounded `CVARINFO`/`MENUDEF*`/`LANGUAGE*` reads and grouped by mod + menu page (`⛧ Spawn Settings`, `Configure Weapon Spawns`, …). Friendly labels come from MENUDEF + LANGUAGE, choices from `OptionValue`/`OptionString`, sliders carry their own ranges/precision, bools and `FlagOption` bits render as Off/On toggles (flag rows toggle one bit of a shared integer cvar such as `pb_zombieman_filter`, preserving other bits), and CVARINFO entries absent from MENUDEF appear under “Other mod settings”. Baselines follow inherited Global default → CVARINFO default; in-game changes captured from the runtime config appear as In-game profile values, and resets remove the profile value and clear the runtime cvar entry (or restore the baseline bit). While the scan is pending the category shows an animated “Looking for custom options…” card. **WAD & custom** category explains the config file being read, lists discovered game/mod section cvars grouped by section with text controls and reset, and adds a custom launch-override form with validation. Search shows result groups across categories, WAD options and custom overrides; empty states offer one-click filter reset. |
| App settings | `settings_view` (`views/settings.rs`) | Centered 940 px column: **Compatibility** card first (Wayland / fractional-scaling window fix toggle with On/Off status, explanation and detected single display size); Storage & logs card (config/data/cache paths with Open buttons, log path and Open logs folder); About card ending with a divider and “Created and maintained by Joscha Riedl”. Application-level only — all UZDoom engine settings, including the former global defaults, live in UZDoom Options. |
| New profile | `create_view` + shared `profile_form` (`views/create.rs`) | Centered 860 px column. If no IWAD exists, a card directs to Engine & WADs or importing an IWAD. Otherwise the shared form: Identity (title, description), Game WAD combo (changing IWAD updates still-default title/description), Mods (add dialog, list, remove, clear), error callout, Back/Cancel and Create profile buttons. |
| Onboarding | `onboarding_view` (`views/onboarding.rs`) | Top bar with brand and Skip setup; painted four-step stepper; centered content column (≤ 850 px). Welcome (hero, feature rows, Get started / Skip); Engine (status strip + three option cards, Back/Continue); Game WAD (continue-with-existing strip if IWADs exist, Freedoom cards with Install & continue / Use this, Back, later/import actions, note about owned/Blasphemer); Profile (shared form). A successful engine job or Freedoom install advances the step automatically via `after_engine_job` / `finish_freedoom_install`. |

Persistent sidebar (`app.rs::sidebar`): brand block (48 px UZDoom-cyan lock tile with the wordmark scaled to the subtitle width and vertically centred), primary navigation (Library, Engine & WADs, UZDoom Options, App settings), Quick Launch list (dynamically sized to the sidebar space above the footer/engine card — roughly 10 rows at 950 px height — with a ghost `+N in Library` button when profiles remain) and a bottom-up footer containing the engine status card plus, at the very bottom, the running version (`v<CARGO_PKG_VERSION>`) on the left and a clickable **GitHub Repo** link with the painted `Icon::Link` chain glyph on the right, opening `REPO_URL` (`https://github.com/joschariedl/wadlock`) through `util::open_url` (hover underlines the label).

### Theme, fonts, icons

`theme.rs` defines the UZDoom-accent palette (deep blue-teal obsidian surfaces: background `#060B0F`, sidebar `#081016`, cards `#0D171F`, hover `#12232D`, elevated `#162E3A`, input `#071118`, borders `#1A303D`/`#28495A`; official UZDoom cyan accent `ACCENT`/`UZDOOM_CYAN` `#2EEDFC`, hover `#73F4FF`, pressed `#14B4CA`, pale-cyan secondary `HIGHLIGHT` `#A8F8FF` for badges/favourites, deep-teal `UZDOOM_TEAL` `#033F53` also used as ink `ON_ACCENT` on cyan; semantic success `#4CD9A4`, warning `#F5C45C`, danger `#FF6B6B`, info `#6EDBEA`; text `UZDOOM_OFFWHITE` `#F3F4F4`/`#A8B8C2`/`#8099A8`). The former ember/gold constants were removed; `GOLD` was renamed `HIGHLIGHT`. `install(ctx)` registers the Barlow families (Proportional = Regular/Medium/SemiBold with built-in symbol/emoji fallbacks; named `wadlock-medium`, `wadlock-semibold`, `wadlock-display`, `wadlock-display-bold`), standard text styles (Body 14.5, Button 14.5, Heading 24, Small 12, Monospace 13), spacing (8 px item gap, button padding 14×7, interact size 36×34, floating 7–9 px scrollbar), and dark-mode widget visuals with 8 px corner radii. `theme::accent_scroll_area` scopes scrollbars to accent cyan (`ACCENT` idle, `ACCENT_HOVER` hovered, `HIGHLIGHT` active) without recoloring content widgets, and the floating handles stay subtly visible (dormant opacity 0.45). Styles are set for both dark and light themes though the app pins dark mode.

`widgets.rs` paints all icons (`Icon` enum: Library, Engine, Settings, Plus, Play, Search, Folder, Trash, Refresh, Desktop, Download, Star/StarFilled, Check, Warning, Info, Close, ArrowUp/Down/Left/Right, Lock, Picture, Options, Link) on a normalized square, plus the UZDoom-cyan brand tile with a deep-teal padlock whose body carries a cyan UZDoom emblem cutout, drawn as a 68-triangle `Mesh` from `UZDOOM_LOGO_TRIANGLES` (normalized to the emblem's bounding box; height 150/512 of the tile, centered at y 0.61 in the lock body — matching `assets/wadlock.svg`). `Options` is the vertical-sliders glyph used for UZDoom Options and the All options tab. `Btn` and `IconBtn` paint their own background, stroke and text/icon; kinds map to palettes (Primary cyan with deep-teal ink, Secondary elevated, Ghost transparent, Danger translucent red, DangerSolid solid red with off-white ink). Disabled buttons keep readable muted labels on dimmed fills; keyboard focus uses `paint_focus_ring` (2 px pale-cyan `HIGHLIGHT` outline offset 2 px) across buttons, icon buttons, toggles, favourites, sidebar navigation and focused library cards. `paint_cover` crops textures to fill rounded rects; `cover_uv` implements centre-crop math. `status_badge` and `pill` are painted compact tags. `progress_bar` supports determinate fill and an indeterminate sliding segment. `toggle` and `favorite_button` are custom-drawn clickable controls.

The window icon is the bundled 512×512 `assets/wadlock.png` (the same emblem installed by `install.sh`), decoded to `egui::IconData` in `main.rs`.

### Image cache (`images.rs`)

`ImageCache` keys textures by `Banner(path, scrim_u8)` / `Icon(path)`; placeholders are cached by seed string. On lookup it stats the file (1 byte..96 MB), returns the cached texture if mtime and length are unchanged, otherwise decodes with `image::ImageReader` (rejecting >16,384 px dimensions), downscales banners to ≤1440 px wide (Lanczos3), applies the scrim if requested for banners, converts to `ColorImage::from_rgba_unmultiplied` and uploads with linear magnification/minification plus linear mipmap filtering (`mipmap_mode = Some(Linear)`, generated by egui_glow) so icons downscaled in quick launch and profile cards stay smooth. Missing/invalid files transparently map to generated placeholders (`wadlock_core::artwork::placeholder_banner/icon`). Scrim strength 1.0 is used wherever text overlays the banner; 0.0 is used for the Artwork tab's preview and IWAD thumbnails.

### Background jobs (`jobs.rs`)

- `JobProgress` (Arc-shared) holds `done`/`total` atomics, a stage string mutex, the egui `Context`, and a throttled repaint timestamp (≤ one `request_repaint` per 70 ms from progress updates). `fraction()` returns `Some(done/total)` when a total is known; `stage()` returns the latest stage text.
- `spawn_job(ctx, label, cancellable, work)` creates progress/cancel handles and a one-shot channel, spawns a named thread running `work(progress, cancel) -> A` where `A: FnOnce(&mut WadlockApp) + Send + 'static`, and sends the apply closure when work returns. A panic/lost thread leaves the channel disconnected; `poll_job` reports the lost task with an error toast.
- The UI shows one `job` card (`job_overlay`) anchored bottom-right above the content, with a spinner, label, stage, a determinate bar for cancellable downloads (percent + human-readable bytes) or an indeterminate bar otherwise, and a Cancel button for cancellable jobs (which sets the atomic flag polled by core download loops). Starting buttons are disabled while a job is active. Completion closures call `finish_*` handlers that update state, refresh probes, persist, toast and conditionally advance onboarding.
- Onboarding and engine flows share the same job functions: `start_appimage_download`, `start_flatpak_install`, `start_flatpak_update`, `start_freedoom_install`, `start_release_check`, `start_freedoom_catalog_refresh`.

### Native file dialogs (`dialogs.rs`)

`rfd`'s synchronous picker API blocks its calling thread until the user chooses a file. Called from a view, that would stall the winit/egui event loop while the dialog is open, causing the compositor to mark WADlock as "not responding" (observed when the user used Locate executable to add an existing UZDoom AppImage). Every picker therefore runs asynchronously:

- `dialogs::spawn_dialog(ctx, work)` starts a named `wadlock-dialog` thread running `work() -> A`, where `A: FnOnce(&mut WadlockApp) + Send + 'static` is an apply closure capturing the dialog result. The closure is sent over a one-shot mpsc channel and the worker calls `ctx.request_repaint()`.
- `WadlockApp` keeps `ctx: egui::Context` and `dialog: Option<DialogHandle>`. `start_dialog(work)` refuses to open a second dialog while one is pending (info toast). `logic()` calls `poll_dialog()` before `poll_job()`; `DialogPoll::{Pending, Done, Lost}` behaves like the job poller (Lost → error toast). While a dialog is pending, a 250 ms repaint safety net is requested.
- Current wrappers and their apply methods: `add_mods_dialog` → `apply_added_mods`; `choose_custom_art` → `apply_custom_art_file`; `import_iwads_dialog` → `import_iwad_paths`; `views/engine.rs::choose_system_engine` → `apply_system_engine_choice`; `views/create.rs::create_add_mods_dialog` appends to `ui.create.mod_paths`. The error-path `rfd::MessageDialog` in `main.rs` (startup failure before the eframe loop exists) is the single intentional synchronous exception.

### Overlays & modals

- `modal_overlay` renders `ModalState::{DeleteProfile, RemoveIwad, RemoveFreedoomFile, Alert}` in an `egui::Modal` (420 px wide, card frame, dimmed backdrop) with Cancel/confirm buttons. `should_close()` (Escape/backdrop) dismisses without acting. Confirming dispatches `delete_profile_execute`, `remove_iwad_execute`, `release_downloaded_wad` (deletes a Freedoom-downloaded file only from WADlock's WAD folder and only when unused) or closes an alert.
- `toast_overlay` anchors a stack of up to four toasts at top-right (success/info 5 s, error 9 s; duplicates collapse; no manual dismiss). Toasts are used for completions, info and recoverable errors; launch and desktop-entry failures use modal alerts with full error chains.
- The job card anchors bottom-right, separate from toasts so both can be visible.

## Testing strategy

`install.sh` is verified manually in isolated `HOME`/prefix directories (Bash syntax check, local build and `--no-build` install/uninstall, `desktop-file-validate`, Exec quoting with spaces/`$`/`%`, notice installed/removed, rejection of outside-checkout/removed flags, and the mandatory real local reinstall after every change). The Rust test suite does not invoke the script.

`wadlock-core` carries unit tests without network or display requirements: WAD header/map parsing and PWAD-as-IWAD rejection; GAMEINFO/actor parsing; PK3 path map detection; PLAYPAL full-lump regression and picture decoding; placeholder sizes and cover crop; compatibility checks (missing IWAD blocks, map family warnings, suggested order); the bundled options catalog (every category non-empty, option metadata/choice invariants, key defaults and 7 texture-filter modes, curated-field mapping) and `IniValues`/game-section parsing, value equivalence, selective game-section cvar removal and per-profile layered config composition/extraction ({vanilla < Global < profile}, in-game extraction and revert-to-baseline, mouse-axis managed-field routing, legacy migration); settings ordering/validation/overlay (including overrides replacing global keys and all texture modes); launch plan construction (arg ordering, per-profile layered runtime config path/content, merged cvars, override order and replacement, wayland-window-fix toggle behavior, in-game change extraction/revert, missing/bad mods, unsafe ids, `window_fix_args` cases, ini value parsing and xrandr geometry parsing); desktop exec quoting, entry rendering, state, validation and foreign-file refusal; state roundtrip, corrupt-state backup, legacy `extra_cvars` migration and `wayland_window_fix` default/persistence; download digest parsing, catalogue validity, asset pickers and checksum mismatch wording. The app crate has 21 unit tests covering options-browser logic (shared managed fields, consistent control-column width across scopes, resolution pair handling, crosshair/override semantics, WAD config baselines, custom-cvar validation, search matching, numeric text precision, toggle label/polarity/default handling, enum default-to-choice-label equivalence across the catalog, layered Global/Default baselines with In-game markers, matching-default values not showing overrides/reset, reset clearing profile override/runtime entry, and mod options); views and exports are otherwise exercised manually in a headless compositor during development (details and API pitfalls in `AGENTS.md`). Network flows against the live UZDoom release API and Freedoom catalogue were verified manually and should remain manual/opt-in rather than part of the default test run.

## Known limitations and future work

- Windows support is planned but not implemented: the core model and launch planning are mostly portable; desktop entries, Flatpak, XDG paths and the current UI are Linux-specific. `download::windows_zip_asset` is prepared for the Windows installer path.
- PK7 archives are not inspected (only noted in the UI); 7z-based editing/reading would need another dependency.
- Compatibility checks are heuristic and static (no engine run, no real script parsing beyond actor/class names). Resource overlap ignores common metadata and only reports heavy overlap.
- The Flatpak engine accumulates filesystem overrides; there is no cleanup of old paths. A "reset overrides" maintenance action would be a future addition.
- AppImage updates are manual ("Reinstall / update AppImage" downloads the latest release and replaces the file, verifying the digest again). There is no self-update mechanism for WADlock itself.
- Tracking of playtime beyond `last_played` is not implemented yet (`playtime_secs` exists in the model).
- Load-order reordering uses buttons, not drag and drop.
- The artwork pipeline depends on Doom picture lumps and common image formats; exotic/modern formats (e.g. ANIMDEFS-driven title pictures or complex UI-defined art) fall back to placeholders.
- The welcome/onboarding and library initially assume a 1440×900-ish window; layouts are responsive enough for a minimum window of 1060×680, but the hero and multi-column views are tuned for the default size.
- **Linux distribution is source-only by owner policy:** no precompiled binaries are ever shipped; users need a Rust 1.92+ toolchain with Cargo and build locally from a clone. There is no auto-update; re-run `./install.sh` after pulling source changes. The script does not modify `PATH`; desktop/icon cache refreshes only run when the relevant desktop utilities are installed.
- The automatic Wayland fullscreen window-size fallback only detects single-display setups through `hyprctl` (Hyprland) or `xrandr` (X11/XWayland). Other Wayland compositors without XWayland, and multi-monitor setups, rely on the user setting Resolution (which still sends `win_w`/`win_h` while the global fix toggle is on). `detect_single_display_size` is cached for the process lifetime, so hot-plugging a display requires restarting WADlock for the App settings card/fallback to refresh.
- The UZDoom options catalog is generated for UZDoom 5.0.4 and checked in; a newer engine version's newly added cvars will not appear until `tools/gen_uzdoom_options.py` is re-run and the JSON regenerated. WAD/game/mod sections are discovered from the config file only after UZDoom has saved something there (or added as custom cvars), and editing them creates launch overrides rather than rewriting the ini.
- File dialogs are asynchronous, but the local work that follows a pick (hashing, zip inspection, artwork extraction) still runs synchronously on the UI thread; very large mod collections on slow storage could briefly stall the window.

## Dependency and asset notes

- `eframe` is built with `glow` (OpenGL) to avoid pulling in wgpu; `default-features = false` plus the explicit features listed in `crates/wadlock-app/Cargo.toml` keeps the binary and dependency graph smaller. `rfd` uses the xdg-desktop-portal backend with a synchronous `pick_file(s)` API.
- `ureq 3.6` provides HTTPS with rustls (no OpenSSL system dependency) and gzip support.
- `zip 9.10` uses the pure-Rust zlib-rs deflate backend; `image 0.25` is built only with `png`, `jpeg` and `webp` features.
- The release profile uses `lto = "thin"`, `codegen-units = 1`, `strip = "symbols"`, `opt-level = 3`.
- Fonts: Barlow/Barlow Condensed (OFL 1.1), downloaded from the Google Fonts repository and bundled under `crates/wadlock-app/assets/fonts/` with `OFL.txt`. The app icon (`assets/wadlock.svg` / `wadlock.png`, rasterized locally with `rsvg-convert`) uses UZDoom's official cyan/deep-teal palette with the adapted UZDoom emblem inside WADlock's padlock; the adapted artwork is CC BY-SA 4.0 (© 2025 The UZDoom Team / designed by Carlos "Cardboard Marty" Sanchez; see `assets/BRANDING-NOTICE.md`) while the rest of WADlock is MIT. The PNG is also embedded as the window icon. Other icons/placeholders are generated in code using the same cyan/teal palette.
