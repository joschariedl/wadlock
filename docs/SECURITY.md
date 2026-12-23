# Wadlock — Security model

Wadlock runs on a user's desktop, starts game engines with user-chosen files, downloads executables and game data, and writes launcher entries. This document describes the trust boundaries, what Wadlock verifies, how it avoids command injection and path abuse, and where the remaining risk lies.

Wadlock is a local application, not a sandbox for the mods you choose to run: **UZDoom loads mods with the same rights as your user account.** The controls below are about making Wadlock's own behaviour predictable and refusing to run or install anything that fails verification.

## Principles

1. **Local-first, no ambient authority.** No accounts, telemetry, analytics, auto-updaters or background network calls. Network requests happen only for explicit user actions or the one-time release/catalogue check when opening Engine & WADs (and the engine step of setup).
2. **No shell, ever.** Processes are spawned with `std::process::Command` and an explicit argument vector. Wadlock never uses `sh -c`, `eval`, `system`, batch scripts, or string interpolation into a command line for launching the engine or invoking `flatpak`.
3. **Verify before you trust.** Downloaded executables and WADs must match a SHA-256 digest from a trusted source before they are moved into their final location or executed. Missing digests mean refusal, not a warning.
4. **Least privilege for the Flatpak sandbox.** When the Flatpak engine is used, only the paths needed for the current launch are exposed, WAD files read-only and profile config/saves read-write. Existing unrelated overrides are left alone, and Wadlock never grants broad host access.
5. **Treat all files and network responses as untrusted input.** Every external byte is parsed behind bounds checks, size limits, allowlisted hosts/characters, and fallible error handling. Nothing on disk is overwritten outside Wadlock's own directories without being the explicit target of a user action.
6. **Fail closed and explain.** Invalid ids, escaping paths, checksum mismatches and unrecognised download hosts abort the action with a human-readable message; a failed desktop-entry validation removes the entry rather than leaving it behind.

## Trust boundaries and controls

### Command execution

- **Engine launch** (`launch.rs`, `main.rs`): `build_plan` constructs all arguments as `OsString`s and `spawn_plan` runs `Command::new(program).args(&args)`. Program paths come only from state written by Wadlock: the detected `flatpak` binary with a validated app id, a configured AppImage inside Wadlock's folder, or an executable file chosen by the user. There is no shell expansion of paths, mod names, map names, cvars or extra arguments.
- **Extra arguments** (`launch::parse_extra_args` / `validate_extra_args`): the free-form "Extra arguments" field is split with `shell-words` (quotes supported) and passed as separate arguments. Limits: 64 arguments, 4096 bytes each, no NUL bytes, unbalanced quotes fail. This is intentionally equivalent to a user adding flags on their own command line; the UI labels it as advanced.
- **Map names** (`util::valid_map_name`): `+map` is only followed by a validated name (ASCII alphanumeric, `_`, `-`, ≤16 chars, non-empty). This prevents accidentally injecting console commands through `+map`, since UZDoom treats `+`/`-` tokens specially.
- **Settings cvars** (`settings.rs`): cvar names must start with an ASCII letter and contain only alphanumerics, `_` and `.`; values must be a single non-empty line, ≤256 chars, without control characters, and must not start with `+` (which could be parsed as another command). The same validation applies to every entry in `GameSettings::overrides` and legacy `extra_cvars`, whether created by the options browser's controls, the WAD & custom category or the custom-cvar form. The UI validates before launch and `to_cvar_args` returns an error on invalid data instead of launching. Options-browser edits are emitted as `+cvar value` launch arguments after curated settings (profile overrides replace global keys with the same name); the browser only **reads** UZDoom's ini sections to show WAD/game/mod baselines and never writes those sections.
- **Flatpak invocation** (`engine.rs`): all `flatpak` calls use `Command::new("flatpak").args([...])`. The app id is validated with `valid_flatpak_id` (ASCII alphanumerics, `.`, `_`, `-`; non-empty; ≤128 chars; must not start with `-` to rule out option injection). Filesystem overrides reject paths containing `:` or newlines (Flatpak's `--filesystem` syntax cannot quote them) and require absolute paths.
- **Opening folders** (`util::open_path`): uses `xdg-open <path>` directly with the path as a single argument; failures become toasts. `notify_failure` calls `notify-send` with fixed `--app-name=Wadlock` and separate arguments for summary/body.

### Desktop shortcuts (`.desktop`)

- The `Exec` keys are generated from Wadlock's running executable path (`std::env::current_exe`) and a **validated profile id** (`valid_id`: ASCII alphanumeric, `-`, `_`, ≤64 chars). No user-supplied command string is ever stored in a desktop file. The only argument forms are `--launch <id>` and `--profile <id>`.
- Quoting follows the freedesktop Desktop Entry spec: each argument is wrapped in double quotes; `"`, `` ` ``, `$` and `\` are backslash-escaped; `%` is doubled to avoid field-code expansion; newlines/control characters are replaced or removed. Free-text `Name`/`Comment` values escape backslashes and strip control characters (tabs/newlines collapsed to spaces) so they cannot inject new keys or sections.
- The file is written atomically. If `desktop-file-validate` is on `PATH`, Wadlock validates the file and deletes it on any validation failure. Then `update-desktop-database` is run if available.
- Removal only accepts file names matching `wadlock-*.desktop` located directly in Wadlock's desktop directory; the parent is canonicalized and compared against `paths.desktop_dir`. Foreign files are refused.
- `Icon=` is an absolute path to a PNG inside Wadlock's artwork directory. The launcher handles reading it; no code is executed from it.
- **Residual risk:** `.desktop` files are a user-controlled launcher mechanism. Anyone who can edit your `~/.local/share/applications` can create entries anyway; Wadlock's own entries only call your Wadlock binary with a profile id.
- **Installed application entry (`install.sh`):** the installer-generated `wadlock.desktop` contains only `Exec="<absolute installed wadlock path>"` with Desktop Entry quoting (`\`, `"`, `` ` ``, `$` escaped; `%` doubled; newlines rejected) and `Icon=wadlock`; it passes `desktop-file-validate` when that tool is available. It is not a profile shortcut and contains no user-supplied fields beyond the chosen install path. The installer never edits shell startup files.

### Source-only installer (`install.sh`)

- **No precompiled Wadlock binaries.** Linux builds are source-only by policy: there are no binary release assets, tarballs, AppImages or installer download modes for Wadlock itself. `install.sh` performs no network requests (no `curl`/`wget`, version lookup, tokens or checksum downloads); it requires a local Wadlock source checkout and runs `cargo build --release --locked`. `--no-build` only reuses a `target/release/wadlock` already built in that same checkout. (UZDoom engines and Freedoom WADs managed *by* the app remain separate upstream downloads with the verification described in the next section.)
- **Local validation before install:** the installed binary is the local release build; it must answer `--version` with `wadlock <version>` before installation. Icons and the branding notice come from the checkout's `assets/` directory unless the user explicitly supplies `--icon PATH` (a readable `.svg`/`.png` file). No remote script or archive is executed or extracted.
- **No implicit elevation:** per-user installs write only to `~/.local/bin` and `${XDG_DATA_HOME:-~/.local/share}`. `--system` requires the caller to run the script as root (it never invokes sudo); `--prefix` requires an absolute path. All installs write via temp file + `mv` in the destination directory. `--uninstall` removes only the five fixed installed paths (binary, desktop entry, SVG icon, PNG icon, branding notice) and never deletes the Wadlock library, saves, configs, downloads or profile shortcuts. The script never edits shell startup files.
- **Third-party branding:** the app icon includes an adapted UZDoom emblem licensed CC BY-SA 4.0; `assets/BRANDING-NOTICE.md`, README and the app's About card carry attribution, the change note, the license link and a not-affiliated/endorsed disclaimer. The installer installs the notice under `doc/wadlock/BRANDING-NOTICE.md`. This is a licensing obligation, separate from the security controls above.
- **Non-goals / residual risks:** the installer requires Bash, `install` (coreutils), a Rust 1.92+ toolchain with Cargo and the checkout; optional desktop validators/cache updaters are used only if present. It does not auto-update; updates are an explicit pull + re-run. Building from source means users trust the cloned repository and the Cargo/crates.io dependency graph (constrained by `Cargo.lock`) rather than a precompiled binary; malicious build scripts or dependencies would run with the builder's privileges, as with any Rust project. The source-only policy removes the precompiled-binary download/signing supply chain entirely.

### Downloads and verification

| Artifact | Metadata source | Integrity source | Validation before use |
| --- | --- | --- | --- |
| UZDoom AppImage | `https://api.github.com/repos/UZDoom/UZDoom/releases/latest` (HTTPS, GitHub API) | Asset `digest` field published by GitHub (`sha256:<hex>`); only accepted as 64 hex digits | Asset must be on `https://github.com/UZDoom/`; digest must exist; stream hashes while downloading into a `.part` file; size is capped (asset size + 1 MiB when known, otherwise 512 MiB); final SHA-256 must match; only then is the file renamed into `engines/` and marked `0755`. |
| Freedoom WAD | `https://freedoom.github.io/download.json` over HTTPS, or the bundled 0.13.0 catalogue when offline | Per-WAD SHA-256 in the catalogue entry | Entry filename must be a safe `.wad` name; URL must be HTTPS on `github.com/freedoom/` or `freedoom.github.io`; version non-empty; SHA-256 must be 64 hex digits. The zip is streamed to a `.part` file (≤256 MiB), opened read-only, only the requested base filename entry is read (≤256 MiB) — zip entry names are never used as filesystem paths — the data must start with `IWAD`/`PWAD`, SHA-256 must match, then it is written atomically into `wads/`. |
| Flatpak app | Flathub remote | Flathub/OSTree package signing handled by `flatpak` itself | `flatpak install --user --noninteractive -y flathub org.zdoom.UZDoom`; success is confirmed by `flatpak info` finding the app afterwards. |

Details and residual risks:

- Downloads only happen on explicit user actions (Install from Flathub, Download AppImage, Install Freedoom, Reinstall/update AppImage) or after clicking Update on the Flatpak card. The GitHub release check and Freedoom catalogue refresh are GET-only metadata requests, triggered once when opening Engine & WADs (or during onboarding's Engine step only via the manual download buttons; the release check itself is not auto-run in onboarding). No telemetry is sent; the User-Agent identifies Wadlock and its version.
- A `GITHUB_TOKEN` environment variable, if present, is attached as a Bearer token **only** to requests whose URL starts with `https://api.github.com/`; it is never sent to GitHub asset downloads or any other host.
- HTTPS is provided by rustls through `ureq`; there is no option to disable certificate verification. Redirects are handled by `ureq`'s default policy (HTTPS enforced for the original URL). The final asset URL is checked against the `https://github.com/UZDoom/` prefix before starting the stream.
- Metadata requests use a 30 s global timeout / 12 s connect timeout. Downloads use a 30 min global timeout / 20 s connect timeout. There is no resume logic; cancelling or failing deletes the `.part` file.
- **Trust in sources:** GitHub's release digest and Freedoom's published hashes are trusted as authoritative for their projects. If those upstream accounts/releases were compromised, verification would not help. Pinning a specific version would reduce exposure to upstream changes but would block security fixes; Wadlock intentionally follows the latest verified release and shows the version.
- `install_freedoom` reads the zip in memory for the single needed WAD and never extracts arbitrary entries, so zip-slip/path traversal via entry names is not possible.
- The bundled Freedoom catalogue exists so the app is useful offline and still verifiable; the live catalogue refresh only replaces the list if every entry passes the validation above.
- **Residual risk:** the downloaded AppImage is executed as your user. Its integrity depends on GitHub's digest and the UZDoom project. GNU/Linux AppImages do not provide a sandbox; the official AppImage runs with your user's privileges (the Flatpak option provides sandboxing for the engine itself). Wadlock does not execute the AppImage during installation; it only sets the executable bit.

### Untrusted files: WADs, PK3s, mods and artwork

- **Inspection only.** `wad.rs` reads headers, directories and bounded lumps; `mod_options.rs` likewise reads only bounded text lumps (`CVARINFO`, `MENUDEF*`, `LANGUAGE*`) from enabled WAD/PK3/ZIP files to present mod-defined options. Neither extracts archives to disk, loads native code or runs scripts. DECORATE/ZSCRIPT text is scanned line-by-line only to collect actor/class names for collision hints. Mod option names are validated with `validate_cvar_name` and values with `validate_cvar_value` before they enter the same launch-override path; CVARINFO/MENUDEF/LANGUAGE readers cap individual inputs at 512 KiB/2 MiB/2 MiB, ≤24 language entries and ≤200,000 zip entries, and PK7 is skipped.
- **Bounds:** WAD files ≤4 GiB, ≤1,000,000 lumps, directory and lump extents validated against file length, lump reads ≤64 MiB by default (scripts ≤8 MiB total, palette ≤64 KiB, pictures ≤32 MiB), zip archives ≤200,000 entries, script entry reads capped to an 8 MiB budget, GAMEINFO read capped at 256 KiB. Non-UTF-8 lump names use lossy conversion and are trimmed at NUL; lump names are never used as filesystem paths.
- **Picture decoding** validates width/height (1..=8192), column table bounds, post bounds and overflow before indexing the 256-entry palette; malformed pictures fail to a placeholder rather than panicking. Image decoding for artwork/custom art rejects files >64 MB and dimensions >16,384 px; only PNG/JPEG/WebP/GIF are tried via magic bytes or the `image` crate, and results are re-encoded to PNG by Wadlock.
- **Archive paths in artwork lookup** (`read_zip_entry`) are matched case-insensitively against a fixed allowlist of candidate names (`titlepic`, `graphics/titlepic.png`, etc.); no entry name comes from the archive when choosing what to read.
- **Mod files are used in place.** Imports register canonical paths; Wadlock does not copy mods into its own folder (except downloaded Freedoom WADs and verified engines). Removing a mod from a profile or library never deletes the source file. The only deletions are: `.part` download temp files, a desktop entry Wadlock created, and a Freedoom-downloaded WAD inside `wads_dir` when the user explicitly confirms and no profile uses it.
- **PK7** archives are not inspected. Wadlock says so in the compatibility panel and does not claim to validate their contents.
- **Residual risk:** the compatibility checks are advisory and static. A mod can contain whatever UZDoom can execute or load (scripts, DeHackEd patches, binary data) and will run with your user's permissions. Only load mods you trust, as with any Doom source port.

### Filesystem safety

- **Ids and paths.** Profile ids come from `Uuid::new_v4()` and are re-validated with `valid_id` before being used in launch paths (`build_plan`) or desktop entries (`render_desktop_entry`). `library::add_iwad`/`build_mod_entry` canonicalize user-chosen paths before storing them, and duplicates are checked on canonical paths. `load_state` normalizes and warns about duplicate/empty profile ids rather than trusting the file blindly. Every state-file path is still checked (existence, file vs directory) before use.
- **Deletion guards.** Desktop removal validates the `wadlock-*.desktop` prefix and that the file's parent canonicalizes to Wadlock's desktop directory. Deleting a downloaded Freedoom file requires the parent canonicalize to `paths.wads_dir`, requires no profile using that IWAD, and is reached only from an explicit modal confirmation.
- **State file permissions.** `state.json` is written atomically (unique temp sibling → fsync → rename) and set to mode `0600` on Unix. It contains library paths and settings, not secrets; the restrictive mode is still good hygiene on multi-user systems.
- **Corrupt/newer state.** Unparseable JSON is moved to `state.json.1` (next free suffix) and a fresh library starts with an explanatory warning; a state file whose `version` is newer than `STATE_VERSION` is refused with an error, preventing an older binary from overwriting a newer library.
- **Config isolation.** The global UZDoom ini lives in `<config>/uzdoom/global.ini`, a subfolder separate from `state.json`, so a Flatpak filesystem override for the config directory never exposes the library state file to the sandboxed game.

### Flatpak sandbox overrides

When the resolved engine is the Flatpak, `launch::build_plan` calls `flatpak_apply_overrides` with:

- **read-only:** the IWAD path and every enabled mod path (paths are passed as-is; if a path does not exist at override time it is skipped — launch-time file existence is checked separately and the plan fails if a WAD is missing);
- **read-write:** the parent directory of the chosen config file (only the global config folder or that profile's folder, never the library state folder) and the profile's saves directory (created if missing; errors are propagated, not silently ignored).

If a path contains `:` or a newline, the override helper returns an error and the launch is aborted, because Flatpak's `--filesystem` syntax cannot represent it safely. The override command is `flatpak override --user --filesystem=<path>:ro|rw <id>`; it appends to the per-user override list for that app, leaving existing unrelated permissions intact. **Residual risk:** overrides persist after the launch and accumulate across profiles/WAD folders over time; they are only the specific files/folders involved in launches, never `host` or `home`. Users can inspect or reset them with `flatpak override --user --show org.zdoom.UZDoom` / `--reset`.

### Local data and privacy

- No analytics, crash reporting, usage counters or network sync. The launch log (`logs/wadlock.log`) contains local file paths, the engine argument vector and the game's stdout/stderr; it stays on your computer and is opened only when you choose "Open logs folder".
- Downloaded and generated artwork is stored under `artwork_dir` as PNGs. Extracted WAD art is not sent anywhere. Live network metadata requests only reveal your IP and User-Agent to GitHub/Freedoom as any download would.
- `library_roots` exists in the model for future folder scanning but no automatic scanning of your drives is performed.
- For the Wayland window fix (`launch::detect_single_display_size`), the global **Wayland / fractional-scaling window fix** toggle (default on) decides whether window-size/position cvars are emitted at all. When enabled, fullscreen launches that do not pin a resolution — and the App settings Compatibility card — may run local `hyprctl monitors -j` and/or `xrandr --current` with no arguments to read the single display's dimensions. These are local, read-only queries, cached for the process lifetime; the parsed result is only used as `+win_w`/`+win_h` integers after a 320..32768 sanity range check, and the commands are skipped on non-Linux targets. Disabling the toggle removes all window-size and position cvars from launch plans.
- The options browser reads the shared `global.ini` (and for Isolated profiles the profile's `uzdoom.ini` when it exists, otherwise the global config as a display fallback) to list saved game/mod section cvars as baselines. The readable content is only shown as text and passed back through the same validated cvar pipeline when overridden; item names/values are never executed and ini sections are never modified by the browser.

## Threat summary

| Threat | Mitigation | Residual risk |
| --- | --- | --- |
| Malicious/corrupted download | SHA-256 verification against GitHub digest / Freedoom catalogue, HTTPS, fixed hosts, size caps, refusal when no digest exists | Compromise of the upstream release or hash source |
| Command injection through profile fields, maps, cvars, mod names or extra arguments | Argument-vector spawning; validation of ids, maps and cvars; no shell; desktop `Exec` only references `wadlock --launch <valid-id>` | Advanced "Extra arguments" intentionally pass arbitrary UZDoom tokens (user-controlled) |
| Malicious `.desktop` content or icon paths | Spec-compliant quoting, free-text escaping, validation with `desktop-file-validate` when available, removal on validation failure; installer entry is generated from a quoted absolute path and fixed fields | Launchers themselves can execute desktop entries; user should only create shortcuts for profiles they use |
| Tampered precompiled Wadlock binary or binary download | None distributed: Linux builds are source-only, `install.sh` has no download mode and only installs the local `cargo build --release --locked` result after a `--version` sanity check | Users must trust the cloned source and Cargo/crates.io dependencies; a compromised local Rust toolchain or malicious dependency build script is outside Wadlock's control |
| Zip-slip / archive extraction abuse | Freedoom zip entries are never extracted by name; only a dedicated in-memory read of one allowlisted entry; no archive extraction elsewhere | None known in Wadlock's code |
| Path traversal via profile ids | `valid_id` on launch/desktop generation; UUID generation; normalization and warnings on state load | None known |
| Arbitrary file deletion | Deletions limited to Wadlock-created desktop entries and Freedoom-downloaded WADs inside `wads_dir` with explicit confirmation and usage checks | None known |
| Malformed WAD/PK3/image causing crashes or huge allocations | Strict bounds, size limits, fallible parsing, saturating/checked arithmetic for offsets, placeholder fallbacks | Underlying decoder crates (`image`, `zip`) process untrusted data; keep dependencies patched |
| Sandbox bypass via Flatpak | Only exact WAD files read-only and the profile's config/saves directories read-write are added; no host/home grants | Persistent per-path overrides accumulate and are visible to anyone who can run `flatpak override --show` |
| Local state tampering | State is plain local JSON owned by the user; launch re-validates ids/paths and IWAD headers rather than trusting the file | A local attacker with write access to your user's config could craft profiles just as they could alter your own launcher shortcuts |
| Execution of untrusted mods | Advisory compatibility checks of headers/load order; user chooses files; no automatic download of mods | UZDoom can execute mod scripts with your user's privileges; this is inherent to running mods |

## Reporting a vulnerability

If this project is published on GitHub, please report security issues privately via the repository's security advisory / private report channel rather than opening a public issue with exploit details. Include the Wadlock version, Linux distribution, steps to reproduce, and whether the engine is Flatpak, AppImage or system. Until a channel exists, treat findings as you would for any local open-source project and avoid disclosing details publicly before a fix is available.

## Hardening ideas for the future

- Reset or reconcile stale Flatpak filesystem overrides when profiles/loadouts are removed, or provide a one-click "Reset sandbox overrides" action with a preview.
- Optional signature verification in addition to SHA-256 if upstream projects publish signed release metadata (e.g. minisign/Sigstore).
- Expose a way to run the AppImage under a sandbox (bubblewrap/Flatpak) for users who want isolation without Flathub.
- Fuzz the WAD/PK3/picture/zip parsers and add property tests for offset arithmetic.
- Optional per-profile environment scrubbing or resource limits when launching the engine.
