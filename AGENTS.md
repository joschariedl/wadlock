# AGENTS.md — working on Wadlock

This file is the quick-start guide for future coding agents (and humans) working in this repository. Read it before changing code. For user-facing documentation see [`README.md`](README.md); for deeper background see [`docs/DESIGN.md`](docs/DESIGN.md) and [`docs/SECURITY.md`](docs/SECURITY.md).

## What this project is

**Wadlock** is a native, local-first Rust launcher and library for **UZDoom** on Linux (Windows is planned later). It manages engines (Flatpak / official AppImage / system binary), game WADs (IWADs), mods, load orders, global and per-profile settings, automatic artwork, and `.desktop` shortcuts.

- Version: `0.1.0` (workspace-wide in the root `Cargo.toml`).
- Stack: Rust 2024 edition, MSRV 1.92; `egui`/`eframe 0.38.1` with the `glow` backend; `wadlock-core` is GUI-free.
- Binary name: `wadlock` (`crates/wadlock-app`, package `wadlock-app`).
- Repository root is the Cargo workspace; it is a local git repo (no remote configured yet).
- Default UI language is English. Copy tone is friendly, concise, and technically honest — show limits rather than hide them.

## Quick commands

```bash
cd <repo-root>
cargo check --workspace
cargo test --workspace          # 35+ core unit tests; no network or display needed
cargo build --release           # stripped, thin-LTO binary at target/release/wadlock
cargo fmt --all                 # run before finishing changes
cargo clippy --workspace --all-targets   # optional, when clippy is installed
```

Run with isolated state so tests never touch your real library:

```bash
export XDG_CONFIG_HOME=/tmp/wadlock-test/config
export XDG_DATA_HOME=/tmp/wadlock-test/data
export XDG_CACHE_HOME=/tmp/wadlock-test/cache
mkdir -p "$XDG_CONFIG_HOME" "$XDG_DATA_HOME" "$XDG_CACHE_HOME"
./target/release/wadlock
```

CLI modes (see `crates/wadlock-app/src/main.rs`): `wadlock`, `--profile <id>`, `--launch <id>`, `--version`, `--help`. `--launch` is the headless path used by desktop shortcuts.

## Repository map

```text
Cargo.toml                         workspace members, shared deps, release profile
README.md                          user-facing overview, features, usage, Freedoom note
AGENTS.md                          this file
LICENSE                            MIT
docs/DESIGN.md                     architecture, data flow, modules, algorithms
docs/SECURITY.md                   security model, verification, trust boundaries
crates/wadlock-core/               GUI-free library
  src/lib.rs                       module exports
  src/model.rs                     AppState + all serde-persisted types (STATE_VERSION = 1)
  src/paths.rs                     AppPaths (XDG dirs, profiles, engines, artwork, downloads, logs)
  src/state.rs                     load/save state.json, corrupt-state backup, normalization
  src/util.rs                      atomic writes, hashing, slugs, sizes, open_path, notify_failure
  src/settings.rs                  validation + GameSettings -> `+cvar value` args
  src/wad.rs                       bounded WAD/PK3 header & lump reading, maps, GAMEINFO,
                                   DECORATE/ZSCRIPT actor scan, picture + PLAYPAL decoding
  src/artwork.rs                   TITLEPIC/M_DOOM -> 1280x720 banner + 512x512 icon, custom art
  src/compat.rs                    advisory loadout checks, suggested order, CheckedMod
  src/download.rs                  GitHub UZDoom release API, Freedoom catalogue, verified
                                   AppImage & Freedoom installers (SHA-256)
  src/engine.rs                    engine discovery, Flatpak install/update, scoped overrides
  src/launch.rs                    LaunchPlan build/validation, spawn, log file, extra args
  src/desktop.rs                   .desktop rendering/quoting, install/validate/remove
  src/library.rs                   state mutations (add IWAD/profile/mods, load order, art)
crates/wadlock-app/                eframe/egui binary (`wadlock`)
  assets/fonts/                    Barlow + Barlow Condensed (OFL) + OFL.txt
  src/main.rs                      CLI parsing, headless launch, window options/icon
  src/app.rs                       WadlockApp, state, navigation, jobs, save debounce,
                                   sidebar, modal/job/toast overlays, page_scroll helpers
  src/theme.rs                     palette, font registration, egui style/visuals
  src/widgets.rs                   painted Icon set, logo, Btn/IconBtn, cards, pills, toggle,
                                   progress bar, callouts, pretty_path
  src/options.rs                   settings row/control widgets + full settings_controls form
  src/images.rs                    ImageCache: textures for art paths + baked scrims, placeholders
  src/jobs.rs                      single-slot worker thread + JobProgress + apply closures
  src/views/library.rs             home: header/search, spotlight, profile grid, action tiles
  src/views/detail.rs              profile hero, tabs (Loadout, Launch & desktop, Settings,
                                   Artwork), delete card
  src/views/engine.rs              engine strategy/sources, IWAD manager, Freedoom catalogue
  src/views/settings.rs            global defaults, storage/logs, about
  src/views/create.rs              new-profile view + shared profile_form
  src/views/onboarding.rs          four-step first-run wizard (Welcome, Engine, Game WAD, Profile)
```

## Core invariants — do not break these

1. **`wadlock-core` stays GUI-free.** No `eframe`/`egui`/`rfd` dependencies there. The app calls core functions and owns all UI state. Windows support later means reusing core unchanged where possible.
2. **No shell for launching or desktop entries.** `Command::new(program).args(...)` only. Desktop `Exec` values are built from the current executable plus `--launch`/`--profile` with a validated profile id (`valid_id`) and spec-compliant quoting. Extra launch arguments are parsed with `shell-words` and passed as an argument vector.
3. **Validate everything that reaches the filesystem.**
   - Profile ids: `util::valid_id` (ASCII alphanumeric, `-`, `_`, max 64). Never build a path from an unvalidated id.
   - Flatpak ids: `engine::valid_flatpak_id`; it must not start with `-`.
   - Map names: `util::valid_map_name` (no spaces/commas/plus, ≤16 chars).
   - Cvar names/values: `settings::validate_cvar_name` / `validate_cvar_value` (value must not start with `+`).
   - Removal is limited to `wadlock-*.desktop` files inside `paths.desktop_dir`; the "delete downloaded WAD" action only deletes files in `paths.wads_dir` and refuses if any profile still uses the IWAD.
4. **Downloads are verified before use.**
   - UZDoom AppImage: SHA-256 comes from GitHub's release asset `digest` (`sha256:<hex>`). Refuse if GitHub published no digest. Verify, then rename into `engines/` and `chmod 0755`. Never execute an unverified download.
   - Freedoom: stream zip to a `.part` file, locate the requested `.wad` entry inside the archive, read only that entry (no extraction of entry names to disk), check WAD signature and the SHA-256 published by Freedoom, then atomically write to `wads/`.
   - Downloads are size-capped and abort on cancel; metadata requests use a short 30 s timeout.
5. **Settings never rewrite UZDoom's ini.** They are merged (global overlaid with profile when `inherit_global_settings`) and passed as `+cvar value` pairs by `launch::build_plan`. `ConfigMode::Global` shares `paths.global_config`; `ConfigMode::Isolated` copies the global ini once to the profile folder and uses that.
6. **State changes are explicit.** `library::*` functions mutate `&mut AppState`; the UI wrapper methods in `app.rs` call them and then `dirty()`/`save_now()`. Persisted fields in `model.rs` need `#[serde(default)]` (or `default_true`) so old `state.json` files keep loading. Changing persisted shape in a breaking way means bumping `STATE_VERSION` and adding migration in `state.rs` (and refusing newer versions).
7. **Artwork extraction detail (easy to regress):** `PLAYPAL` is 14 × 768 bytes; `read_wad_palette` must read up to 64 KiB and use the first 768 bytes. There is a regression test in `wad.rs` (`reads_palette_from_full_playpal_lump`) — keep it. Do not "optimise" the read limit back to 768 or Freedoom's TITLEPIC silently turns into a placeholder banner.
8. **Read-only inspection of mod formats.** WAD/PK3 readers in `wad.rs` are bounded (lump count, file size, script read budgets, zip entry count) and never execute or extract anything. PK7 is deliberately not inspected; it still launches with a note in the readiness panel.
9. **No accounts, telemetry, auto-update, or third-party game downloads.** Only these network endpoints are used: `api.github.com/repos/UZDoom/UZDoom/releases/latest`, GitHub release asset URL for the Linux AppImage, `freedoom.github.io/download.json` and the Freedoom GitHub zip URLs it lists, and `flathub.org` via the `flatpak` CLI. `GITHUB_TOKEN` is sent only to `api.github.com`.

## UI architecture (wadlock-app)

- `WadlockApp` (`app.rs`) owns `paths`, `state`, `view`, `images`, engine probe cache, release/catalogue cache, `report_cache`, `ui` state, the single background `job`, and `toasts`.
- `eframe::App for WadlockApp` lives in `app.rs`:
  - `logic()` → polls the job, expires toasts, flushes the debounced save.
  - `ui()` → `onboarding_view` while `!state.first_run_complete`, else `main_view` (left sidebar + `CentralPanel` with the current view); then overlays (modal, job card, toasts); requests a repaint if dirty so the debounced save flushes.
- `UiState` holds transient UI state: search text, active detail tab, title/description draft (`ProfileDraft`), modal (`ModalState`), creation draft (`CreateDraft`), onboarding step, `reset_scroll` flag.
- Views are `impl WadlockApp` methods in `views/*.rs`, dispatched from `main_view`. To add a screen: add a `View` variant, add a method in a module, dispatch it, and add a sidebar/nav entry if it is top-level.
- Detail view model: `Profile` is cloned for rendering each frame; local copies of settings/launch/options are mutated and written back via `state.profile_mut(id)` when `changed`. Title/description are edited through `self.ui.draft` and committed with `save_profile_draft` (also auto-committed when leaving the page via `commit_draft_if_dirty`).
- Background jobs: `jobs::spawn_job(ctx, label, cancellable, work)` where `work(progress, cancel) -> A` and `A: FnOnce(&mut WadlockApp) + Send + 'static`. Only one job runs at a time (`self.job`); UI buttons that start jobs should be disabled with `job_active()`/`can_start_job`. Core download functions take `&mut dyn FnMut(u64, Option<u64>)` and `&dyn Fn() -> bool` for progress/cancel. Completion handlers on `WadlockApp` update state, save, toast, and advance onboarding when appropriate (`after_engine_job`, `finish_freedoom_install`).
- Image cache: `ImageCache::banner(ctx, path, seed, scrim)` and `::icon(ctx, path, seed)`. Banner textures bake in a bottom/top darkening scrim (`scrim` 0.0–1.0) so overlaid text is readable; pass `0.0` for unprejudiced previews. Cache entries reload on mtime/size changes. Missing files produce deterministic generated placeholders from `wadlock_core::artwork::placeholder_banner/icon`.
- Theme helpers: `theme::body/medium/semibold/display/display_bold(size)` map to named Barlow families registered in `theme::install`. Palette constants live in `theme.rs` (obsidian backgrounds, ember accent, gold, success/warning/danger/info). Use these instead of literal colours.
- Painted widgets (`widgets.rs`):
  - `Icon` enum + `paint_icon` — all UI glyphs are painted, not font glyphs, so they render identically everywhere. Add a new enum variant and a drawing arm rather than using emoji/unicode symbols.
  - `Btn` (kinds Primary, Secondary, Ghost, Danger, DangerSolid; `.icon()`, `.small()`, `.large()`, `.height()`, `.width()`, `.fill_width()`) and `IconBtn` (`.ghost()`, `.size()`, `.icon_scale()`). Both support keyboard activation via `Response::clicked()` and show focus outlines. Use `ui.add_enabled(cond, ...)` to disable.
  - `favorite_button`, `toggle`, `pill`, `status_badge`, `progress_bar`, `callout`, `pretty_path` (replaces `$HOME` with `~`), `h1`.
- Settings controls (`options.rs`): `setting_row` places a title/help on the left and control(s) on the right in a right-to-left slot — add widgets to the control closure in **visual right-to-left order**. `opt_bool`, `opt_percent`, `opt_drag`, `opt_drag_u32`, `opt_choice`, `extra_cvars_editor`, and the full `settings_controls(ui, &mut GameSettings, global: Option<&GameSettings>) -> bool`. `global = Some` is "profile overrides" (`Inherit` label); `None` is global/standalone defaults (`Default` label). Profile settings also show validation errors for the merged effective settings.
- `page_scroll_opts(ui, id_salt, reset, |ui| ...)` wraps a view in a `ScrollArea` with 28/24 px side padding and 22 px top padding. `reset = self.ui.reset_scroll` jumps to the top after switching profiles or tabs.

### egui / eframe 0.38 API gotchas (learned the hard way)

- `eframe::App` requires `fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame)` (there is no `update` callback in this version). Side/top panels are `egui::Panel::left/top/bottom(id).show(ui, ...)`; `CentralPanel::default().show(ui, ...)` still exists. `Panel::show` takes `&mut Ui`, not `&Context`.
- **Overlay content on an allocated rect:** allocate the region first, then use `ui.new_child(UiBuilder::new().id_salt("…").max_rect(inner_rect).layout(...))` and draw into that child. Do **not** use `ui.scope_builder` or `ui.put` for overlays inside a vertical flow after allocating the background: their returned rect advances the parent's cursor and will push following content into the hero. See `detail_hero` for the pattern (top strip child, play button child).
- `TextEdit::frame(...)` now takes an `egui::Frame`; use `.frame(egui::Frame::NONE)` to opt out, not `false`.
- `Id::unique("name")` replaced `Id::new` for modal/area ids (the latter is deprecated). `ScrollArea::id_salt` requires `Hash + Debug`.
- `TextureHandle::size_vec2` is deprecated; use `resolution_vec2()`. `egui::Visuals` has no `code_bg_color`.
- Images with rounded corners + center-crop: `widgets::paint_cover(ui, rect, &texture, corner_radius)` uses `Image::new((id, size)).uv(cover_uv(...)).fit_to_exact_size(rect.size()).maintain_aspect_ratio(false).corner_radius(corner)`. `corner` accepts a `u8` or a full `CornerRadius` (top-only rounding in profile cards).
- Labels wrap by default only in vertical layouts; in horizontal rows they extend. For single-line text use `Label::new(...).truncate()` with a finite width (allocate a text column of computed width), or paint with `painter.text` and pre-truncate via `util::truncate_chars`. For wrapped labels inside fixed-width columns use `.wrap()` and `ui.set_width(w)`.
- `Response::clicked()` already includes keyboard Space/Enter and accessibility activation when the widget has focus; custom `Btn`/`IconBtn` use `allocate_exact_size(..., Sense::click())` and work with Tab/Enter (focus outlines are painted).
- Prefer `ui.allocate_ui_with_layout(vec2(w, 0.0), Layout::top_down(Align::Min), |ui| { ui.set_width(w); ... })` for fixed-width columns. `horizontal_top` + two such children gives side-by-side cards; compute both widths from `ui.available_width()` before the closures.
- `egui::Modal::new(Id::unique(...)).frame(...).show(ctx, |ui| ...)` is used for confirmations/alerts in `modal_overlay`; `.should_close()` handles Escape/backdrop.
- `egui::Panel::top` in onboarding plus `CentralPanel` both live inside the root `Ui` supplied to `App::ui`; do not mix them with the main sidebar layout in the same frame.

## Core algorithms and where to look

- **State & paths:** `paths.rs` uses `directories::BaseDirs` and joins `wadlock`; `with_root` builds deterministic test paths. `state::load_state` backs up unreadable JSON to `state.json.1`, refuses `version > STATE_VERSION`, fills defaults and normalizes (`first_run_complete` becomes true if profiles exist).
- **WAD/PK3 inspection (`wad.rs`):** validates `IWAD`/`PWAD` header and directory bounds, collects uppercase lump names, finds `MAP##` / `E#M#` map markers (including inside PK3 paths), sets `GameFamily` from filename or maps, parses `GAMEINFO` (`IWAD=`, `GAMENAME=`), scans `DECORATE`/`ZSCRIPT`/`.zs`/`.zc`/`.dec` text for `actor`/`class` names. `read_wad_palette`, `decode_picture` and zip equivalents feed artwork. `ModInfo::summary()` is what the load-order row and compat docs show.
- **Artwork (`artwork.rs`):** `auto_art_for_iwad` / `auto_art_for_profile` search mods in reverse load order for TITLEPIC-like then logo lumps, falling back to the IWAD, then generated `placeholder_banner`/`placeholder_icon`. `render_banner` composes a blurred darkened cover background, centred pixel-art-friendly foreground (nearest-neighbour when upscaling small images), bottom readability gradient, and ember accent line. `render_icon` uses alpha art on a glowing circular background or a cover crop with vignette. `save_custom_banner/icon` centre-crop custom images. `library::refresh_auto_art` updates profile art when `artwork_auto` is true; loadout mutations call it.
- **Compatibility (`compat.rs`):** `inspect_profile` builds `CheckedMod` per entry (even disabled ones, for display); `check_profile` creates `Issue`s with severity Error/Warning/Info and stable `code`s; `CompatibilityReport::status()` maps to `LaunchStatus` (Blocked if any Error, Warnings if any Warning, else Ready). `suggested_order` is a heuristic sort (maps before resources before actors/conversions, DeHackEd last). In the UI `WadlockApp::report_for` caches by hashing iwad/mod paths, enabled flags, sha256 and file mtime/len; the Recheck button calls `invalidate_report()`.
- **Engine (`engine.rs`):** `find_system_engine` checks an explicit hint then `PATH` names; `flatpak_version` checks `--user` then system installation; `resolve_engine` implements Auto = System → AppImage → Flatpak; `install_flatpak` adds the Flathub remote if needed and installs non-interactively per user; `flatpak_apply_overrides` passes `--filesystem=<path>:ro|rw` for existing paths (and creates rw dirs). `WadlockApp::probe_engine` caches resolved engine, flatpak version, system hit, AppImage presence and a short summary shown in the sidebar footer.
- **Launch (`launch.rs`):** argument order is `-iwad`, `-file …`, `-deh …`, `-config`, `-savedir`, `-skill`, merged `+cvar value` pairs, mute overrides, `+map`, extra args. Extra args are split shell-style and bounded (64 args, 4096 bytes each, no NUL). AppImage sets `APPIMAGE_EXTRACT_AND_RUN=1` only when `/dev/fuse` is absent. Flatpak applies scoped overrides before spawning. The command + game output are appended to `logs/wadlock.log`; the child is spawned with stdin null and returned.
- **Desktop (`desktop.rs`):** file name `wadlock-<slug(title)>-<first 8 alnum of id>.desktop`; body contains a `[Desktop Action Configure]` section; `Exec` args are quoted per the Desktop Entry spec (`"` `` ` `` `$` `\` escaped, `%` doubled, control chars handled). `install_desktop` writes atomically, runs `desktop-file-validate` if available (removing the file on failure), then `update-desktop-database`. `remove_desktop` only deletes Wadlock-owned files inside the desktop dir. Note the desktop entry's `Icon=` is the absolute path to the profile's artwork PNG in Wadlock's data folder (there is no hicolor copy step).
- **Downloads (`download.rs`):** `fetch_text` uses a short-timeout agent and size limit; streaming downloads chunk-read into a `.part` file while hashing and report progress. `UzdoomRelease::assets` parse `digest`; `linux_appimage_asset` prefers the exact name `Linux-UZDoom-Release-x86_64.AppImage`; `windows_zip_asset` exists for the future Windows front end. Freedoom catalogue parsing validates filenames, HTTPS GitHub/Freedoom URLs, versions and 64-hex SHA-256s; `bundled_freedoom_catalog()` is the offline/fallback list.

## Verification playbook

- Always run `cargo fmt --all -- --check` (or `cargo fmt --all`) and `cargo test --workspace` before finishing.
- Core tests cover: WAD header/map parsing, rejecting PWAD as IWAD, GAMEINFO/actors, PLAYPAL regression and simple picture decoding, placeholder image sizes/cover crop, compatibility warnings/missing IWAD/suggested order, settings cvar order/validation/overlay, launch plan ordering (mods, `-deh`, config, cvars, skill, map, extra args), isolated config copy-once, missing/bad mods rejection, unsafe ids, desktop quoting/entry validation/foreign-file refusal, corrupt state backup and roundtrip, state and download helpers.
- **Real network paths** were verified manually against live endpoints (UZDoom 5.0.4 AppImage digest/size/executable; Freedoom 0.13.0 zips and extracted WAD hashes; live Freedoom catalogue matches bundled data). Do not put live-network tests into the default test suite.
- **GUI smoke testing** can be done in a headless compositor without touching the real library: run `sway` with `WLR_BACKENDS=headless WLR_LIBINPUT_NO_DEVICES=1 WLR_RENDERER=gles2` and a separate `XDG_RUNTIME_DIR`, launch Wadlock with temp `XDG_*` dirs, then capture with `grim`. In that environment `swaymsg` cursor press/release did not reach the client; `wtype` keyboard input did work (Tab focus + screenshot). Avoid leaving test hooks/env vars in shipped code; during development a temporary `#[cfg(debug_assertions)]` view selector is fine if removed before finishing.
- A useful headless launch smoke test: create a fake executable shell script as `state.engine.system_path`, run `wadlock --launch <profile-id>` with isolated `XDG_*` vars, and inspect the args it received and the tail of `logs/wadlock.log`. Also confirm `--launch doesnotexist` exits non-zero with a clear message.
- Manual smoke checklist for UI changes: onboarding Welcome/Engine/Game WAD/Profile fit at 1440×900; Library header/search/spotlight/grid/sidebar footer; profile Hero and all four tabs; mods list toggles/reorder/remove layout a11y labels; Engine & WADs cards and Freedoom list; Global settings top and bottom (storage/about); create view; delete modal; toast and job overlay alignment; dark long-text wrapping.

## Known limitations / good next tasks

- Windows front end: reuse `wadlock-core`; replace XDG/desktop-entry/Flatpak pieces with Windows equivalents (`.lnk` shortcuts, `%APPDATA%`/`%LOCALAPPDATA%`, engine discovery). `desktop.rs` and Flatpak-specific code are Linux-only.
- PK7 inspection is not implemented (informs the user and still launches). No GZDoom engine management — Wadlock targets UZDoom only by design.
- Flatpak overrides accumulate over time (Wadlock only ever adds scoped entries via `flatpak override --user`; there is no "forget old WAD paths" cleanup). Consider a reset/maintenance action later.
- AppImage updates are manual via "Reinstall / update AppImage" (release check shows when a newer tag exists). No auto-update loop by design.
- Drag-and-drop reordering in the load order would be a nice addition on top of the existing move-up/down buttons.
- Playtime is not tracked yet (only `last_played`); the model has a `playtime_secs` field to build on.
- The detail hero crops the 16:9 banner into a wide strip (top/bottom of the artwork is intentionally cut). If this becomes annoying, add a hero-texture variant in `artwork.rs`/`ImageCache` instead of changing the saved 1280×720 banner.
- Onboarding's engine step does not run the automatic GitHub release check (only the full Engine view does), to avoid racing the single job slot with a user's immediate install click.
- Settings rows write immediately with a debounced save; title/description in the profile use an explicit Save button / auto-commit on leaving. Keep this distinction when adding fields.
- Keep the repo clean of local test state, screenshots, and dev helper examples; they live outside the repo in `/tmp` during verification.

## Working agreements for agents

- Read `AGENTS.md` (this file), `README.md`, and the relevant module before editing. Investigate unfamiliar code; do not delete user work or files you did not create.
- Keep changes scoped and consistent with existing style (module-level docs, `anyhow` contexts, `pub(crate)` for app helpers, no `unwrap` on user input paths — tests may unwrap).
- When behaviour, architecture, storage, dependencies, commands, or known limitations change, update `README.md` and this file (and `docs/*` if relevant) in the same change.
- Never weaken security invariants above (verification, shell-free launching, path validation, scoped Flatpak access). New download sources must be HTTPS + fixed allowlisted hosts + pinned/verified SHA-256 and must show progress/cancel.
- Preserve the look and feel: dark obsidian surfaces, ember accent (`#E85D3D`), gold highlights (`#F2B84B`), Barlow Condensed display type + Barlow body, painted icons, rounded 10–16 px cards, 18 px grid gaps. Use `theme.rs`/`widgets.rs` tokens and widgets rather than ad-hoc colours or symbols.
- If you add a dependency, keep it slim and justified; prefer existing crates already in the workspace. Workspace dependency versions live in the root `Cargo.toml`.
- All tests must pass and the build should be warning-free (`cargo check --workspace` and `cargo test --workspace`). Run `cargo fmt --all`.
