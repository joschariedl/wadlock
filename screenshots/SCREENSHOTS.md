# WADlock — Website Screenshots & UI Function Guide

Screenshots of **WADlock 0.1.0-beta.10** (Linux, dark theme) for use on the WADlock website.
All images are **1920 × 1200 PNG** (16:10, the same aspect ratio as the previous 1440 × 900 website set) captured from the running beta 10 release build at a larger window size. They contain only the WADlock app content — no window border, titlebar or desktop frame — so no website CSS change is needed while more of each screen is visible and scrollable sections look less cramped.

Highlights visible in these captures: **collapsible Mod Packs and Map Packs** with pack headers, custom pack names and overflow actions (06–08), **compact playlist cards and the inline map playlist editor** (07), **separate profile Maps controls** and map-file selection (02–03), **independent banner/background artwork** (04), **complete descriptions for all 539 options** (09–10), **WADlock Settings** (11), and **Engine & IWADs** with Flatpak/AppImage/system strategies (12).

Each section lists:

- the file name,
- a suggested **caption** and **alt text** (ready to paste into HTML/Markdown),
- the **functions represented** on screen, grouped by UI area,
- **callout ideas** if you want to add numbered labels/arrows over the image.

Example data is a real library with Doom IWADs, Freedoom, Project Brutality and the Ashes 2063 / Afterglow / Hard Reset mods, run against an isolated demo library folder (`~/wadlock-demo`) so the real library was untouched. The two Map Library playlists were populated for the demo so the playlist UI is visible. Some captures show that demo folder or the author's local game/mod paths; crop or blur them if desired.

## Quick reference

| # | File | View | Best used for |
|---|------|------|---------------|
| 01 | `screenshots/01-library.png` | Library home | Hero image, landing page overview |
| 02 | `screenshots/02-profile-overview.png` | Profile → Loadout (top) | Profile page, dedicated palette hero, compatibility checks |
| 03 | `screenshots/03-profile-load-order.png` | Profile → Loadout (scrolled) | Load order and mod management |
| 04 | `screenshots/04-profile-artwork.png` | Profile → Artwork | Automatic artwork / banner picker |
| 05 | `screenshots/05-profile-keymap.png` | Profile → Keymap | Keyboard, mouse and controller bindings |
| 06 | `screenshots/06-mod-library.png` | Mod Library | Shared mod registry, hashes, usage |
| 07 | `screenshots/07-map-library.png` | Map Library | Map playlists and drag-ordering |
| 08 | `screenshots/08-map-library-files.png` | Map Library (Map Pack expanded) | Map files, detected slots and families |
| 09 | `screenshots/09-options-video.png` | UZDoom Options → Video mode | Full options browser, overrides and baselines |
| 10 | `screenshots/10-mod-options.png` | UZDoom Options → Mod options | Mod-declared options discovered automatically |
| 11 | `screenshots/11-settings.png` | WADlock Settings | Display monitor picker, compatibility, storage, backups, about |
| 12 | `screenshots/12-engine-iwads.png` | Engine & IWADs | Engine installation and IWAD management |

---

## 01-library.png — Library (home)

**Suggested caption:** Everything you play, one click away.
**Suggested alt text:** WADlock Library showing the “Project Brutality” Album Spotlight with Play and Details buttons, a grid of eight Doom profile cards including the last played profile, the Quick Launch sidebar with Project Brutality pinned first, and the active UZDoom engine.

**Functions represented**

- **Sidebar navigation**
  - WADlock brand / logo.
  - Primary views with counts: **Library** (8 profiles), **Engine & IWADs**, **Mod Library**, **Map Library**, **UZDoom Options**, **WADlock Settings**.
  - **Quick Launch**: recently played profiles for direct one-click launch; the last played profile (Project Brutality) is pinned first, and all eight profiles fit at this larger window height.
  - **Engine status card** at the bottom of the sidebar (“AppImage 5.0.4” with a live green dot); clicking it opens Engine & IWADs.
  - Footer: version `v0.1.0-beta.10` plus **Website** and **GitHub** links.
- **Library header**
  - Library title and summary stats (“8 profiles · 8 game IWADs · 10 mod files in profiles”).
  - **Search profiles** field.
  - **+ New profile** primary action.
- **Album Spotlight** (hero for the latest played profile, falling back to the selected profile)
  - Full-width banner artwork with a blurred, darkened colour backdrop taken from the same artwork.
  - Status chip (“CONTINUE PLAYING” when the profile has been played, otherwise “READY TO PLAY”).
  - “SPOTLIGHT” kicker, profile title, last-played time and number of enabled mods, IWAD and playtime, description.
  - **Play** (launch immediately) and **Details** (open profile page) buttons.
  - Favourite star in the top-right corner.
- **Profile grid controls**
  - **All profiles** heading with count.
  - **Favourites** toggle filter and **All tags** tag filter.
  - **CARD SIZE** slider: resizes profile cards and changes the column count automatically.
  - **SORT** segmented control: Recently played / A–Z / Recently added.
- **Profile cards**
  - Full-bleed artwork cards with READY / CONTINUE status chip, favourite star, profile icon, title, IWAD and mod count, and a round **Play** button on each card.
  - All eight profiles are visible in the grid; the spotlighted last played Project Brutality profile stays listed here too instead of being removed from the library.
  - Clicking the card opens the profile; the play button launches it. A **New profile** tile sits below the fold in this crop.

**Suggested callouts:** ① Quick Launch · ② Album Spotlight (Play / Details) · ③ Search & New profile · ④ Card size + sort · ⑤ One-click Play on cards · ⑥ Engine status + Website/GitHub links.

---

## 02-profile-overview.png — Profile → Loadout (top)

**Suggested caption:** Every profile gets a dedicated hero built from its own logo, artwork and colours.
**Suggested alt text:** WADlock profile page for Ashes 2063 with a dedicated palette hero: the Ashes 2063 logo on a warm palette-lit panel at left, a darkened title-screen panorama, the profile title, metadata, description and Play button on the right, and a five-swatch palette strip, above the seven profile tabs and Loadout cards.

**Functions represented**

- **Dedicated palette hero** (baked 1440×387 hero asset, `profile-<id>-hero.png`)
  - **Dominant-colour spectrum background** computed from the profile's artwork, blended into a darkened **Title-screen panorama** on the right.
  - **Left logo panel** (36.5% of the width): extracted mod/game logo on a palette-lit radial glow with subtle concentric rings (falls back to a rounded profile icon when no logo exists), fading smoothly into the panorama.
  - **Five-swatch palette strip** bottom-right: light, warm, mid, dark mix and cyan brand accent.
  - **Right info column**: profile title, meta line (IWAD · enabled mods · last played · playtime), profile description and primary **Play** button.
  - **Top overlay controls**: **Library** back button, **Profile actions** menu (Duplicate profile, Export bundle…, Import bundle…, Delete profile…) and favourite star.
  - Avoids cropping the selected 8:5 banner; cards, the Library spotlight and page backdrop still use the selected 8:5 banner, while the hero refreshes with automatic artwork or custom banner/icon changes.
- **Profile tabs** (seven sections): **Loadout**, **Launch & desktop**, **Maps**, **Keymap**, **All options**, **Artwork**, **Backup/Restore**.
  - Current launch status pill on the right (**Ready** / warnings / blocked).
- **Profile details card**
  - Editable **Title**, **Description** and comma-separated **Tags** used by Library search and tag filters.
  - **Save details** button (also `Ctrl+Enter`) and unsaved-changes indicator.
- **Readiness card**
  - **Recheck** button and overall status (“Ready to play — 0 errors · 0 warnings · 1 note”).
  - Advisory compatibility findings, e.g. **15 maps detected** with the first map slots and a hint to set a start map or leave it on the menu.
- **Engine card**
  - Shows that **UZDoom is ready**, the selected engine path and a shortcut to **Engine & IWADs**.
- **Game IWAD card** (starts below the fold)
  - Core game WAD picker for the profile.

**Suggested callouts:** ① Logo panel + title panorama · ② Five-swatch palette strip · ③ Profile actions + favourite · ④ Title, meta, description + Play · ⑤ Seven profile tabs + status pill · ⑥ Editable title/description/tags · ⑦ Compatibility readiness + Recheck · ⑧ Engine status.

---

## 03-profile-load-order.png — Profile → Loadout (load order)

**Suggested caption:** Drag, reorder and toggle mods — the load order is always clear.
**Suggested alt text:** WADlock profile Loadout scrolled to the Game IWAD picker, Load order card with mod rows, drag handles, enable toggles and Add mods, and the Lump winners inspector.

**Functions represented**

- **Game IWAD card**
  - Dropdown to choose the profile's base game (**DOOM II · Doom 2**), file size/family and path, plus **Open folder**.
- **Load order card**
  - Short instructions: files load top to bottom; drag the grip to reorder (a cyan insertion line marks where a mod will land), or use the arrows; later entries win shared lumps.
  - **Suggest order** button for the heuristic load-order suggestion.
  - **+ Add mods** button.
  - **Reuse from mod library** dropdown: pick an already-registered mod without copying or rehashing it; shows how many known mods are available to add.
  - Each **mod row** has:
    - drag grip and up/down reorder arrows,
    - enabled/disabled toggle,
    - mod title and metadata (type, size, map count, actor count),
    - trash button to remove it from the profile.
  - Rows are the reference for shared-lump warnings and compatibility checks.
- **How mods are passed to UZDoom** card
  - Explains that enabled files pass to UZDoom with `-file` in load order and DeHackEd patches use `-deh`.
- **Lump winners** card
  - Lists shared lump winners across enabled mods (for example `mapinfo.txt` won by `lightmodepatch.pk3`) so load-order overrides are easy to inspect.
- **Engine card** (right column)
  - Confirms the engine used by this profile and links to Engine & IWADs.

**Suggested callouts:** ① Game IWAD picker · ② Suggest order · ③ Add mods / Reuse from mod library · ④ Drag handle + arrows to reorder · ⑤ Enable toggle per mod · ⑥ Mod metadata (size, maps, actors) · ⑦ Lump winners.

---

## 04-profile-artwork.png — Profile → Artwork

**Suggested caption:** Automatic artwork from your mods — or pick the banner you like best.
**Suggested alt text:** WADlock Artwork tab showing an automatic banner preview, the generated profile icon, regenerate/choose-image buttons, and a grid of extracted banner options including title screen, intermission screen, logo and credits screen.

**Functions represented**

- **Banner card**
  - Three-lane layout: **Banner** lane with a full-width 8:5 preview, **Automatic** / **Custom** badge, compact path, **Choose banner image…** and a 3-column **Banner options** gallery.
  - Explains which artwork families WADlock extracts: title screens, logos, intermission/credit/help backdrops, and more from enabled mods and the game IWAD.
  - Banner file path.
  - **Choose banner image…**.
  - Automatic artwork also generates the dedicated wide **palette hero** (logo panel + title-screen panorama + dominant-colour spectrum + palette strip) shown on the profile page; choosing a different extracted banner updates the 8:5 banner/cards, while the hero uses the composed artwork and refreshes with artwork or custom-art updates.
- **Background card**
  - **Background** lane with a full-width 16:9 preview, **Automatic** / **Custom** badge, compact path, **Choose background image…** and a 3-column **Background options** gallery.
  - Background file path and **Choose background image…**.
- **Icon card**
  - 512 × 512 profile icon preview, used on cards, the sidebar quick-launch rows and shortcut icons, with an **Automatic** / **Custom** badge.
  - Icon file path and **Choose icon image…** (custom PNG/JPG/WebP; the square quick-launch/desktop icon keeps its background, while the profile header uses a transparent logo copy by default).
  - **ICON BACKGROUND** checkmark checklist: **Render .desktop / .lnk icon with background**, **Render profile header icon with background**, **Render Quick Launch bar icon with background**, and **Render Library profile card icon with background**.
- **Regenerate artwork card**
  - Explains automatic artwork generation (mods in reverse load order then game IWAD, palette, banner/background/icon sources, cyan lock fallback, loadout refresh vs fixed custom art).
  - Single **Regenerate artwork** button (rebuilds banner, background and icon and restores automatic artwork).
- **Banner options**
  - 3-column options gallery in the Banner lane with a counter (“15 options”), compact thumbnails inside an internal scroll and an **ACTIVE** badge.
  - Each tile shows the artwork thumbnail, a label (Title screen, Intermission screen, Logo, Credits screen, …), the source lump name and the mod/IWAD filename.
  - Clicking a tile switches that profile's banner immediately.

**Suggested callouts:** ① Banner preview + choose image · ② Background preview + choose image · ③ Compact banner/background options grids · ④ Icon preview + choose image · ⑤ Regenerate artwork card + explanation.

---

## 05-profile-keymap.png — Profile → Keymap

**Suggested caption:** Keyboard, mouse and controller bindings, with readable labels for your layout.
**Suggested alt text:** WADlock Keymap tab showing a searchable key-binding list, a Changed only filter, layer counts and movement actions with keyboard and controller key chips ready to rebind.

**Functions represented**

- **Key bindings card**
  - Layering explanation: vanilla UZDoom bindings are the baseline, overridden by Global defaults, then profile edits and in-game changes; Reset to Global restores the inherited binding.
  - **Search options, cvars, keys** field.
  - **Changed only** filter.
  - Live counts (“0 changed · 74 actions · inheriting global”).
  - Mod `KEYCONF` actions appear automatically when mods declare them.
- **Binding rows** grouped by action category (e.g. **MOVEMENT**)
  - Action name and console command (e.g. Move forward → `+forward`, Move backward → `+back`, Strafe left → `+moveleft`).
  - **Key chips**: current keyboard keys and controller inputs (e.g. `L Stick Up` + `W`).
  - **×** on a chip to unbind that key.
  - **+ Key** to capture a replacement/additional key or controller button.
  - Modified rows show Profile override / In-game pills and a Reset action; clicking a key chip starts capture (Esc cancels).

**Suggested callouts:** ① Search + Changed only · ② Vanilla → Global → Profile layering · ③ Action category · ④ Key & controller chips · ⑤ × unbind · ⑥ + Key capture · ⑦ Layout-aware keycap labels.

---

## 06-mod-library.png — Mod Library

**Suggested caption:** Mods stay where they are — WADlock only remembers them.
**Suggested alt text:** WADlock Mod Library showing folder-based Mod Packs — an expanded Ashes Collection pack with its mod rows, collapsed Core Mods, HUD & UI and Gameplay Tweaks packs, an individual sample mod, and each row's size, truncated SHA-256 hash, usage note, path and edit, forget, rehash and open-folder actions.

**Functions represented**

- **Header**
  - **Mod Library** title and stats (“15 mods · 3 in profiles · 5.92 KB · 4 mod packs”).
  - **Search mods** field.
  - **+ Add mods…** to register files without assigning them to a profile; **Refresh changed** appears when files on disk have changed.
- **Mod packs**
  - Folder-based groups with custom pack names (for example **Core Mods**) and a **Mod pack** pill, mod count, size, path, rename pencil, `…` menu and chevron to expand/collapse.
  - The sample fixture expands **Ashes Collection** to show its mod rows while keeping the other packs collapsed, plus one **Individual mods** row.
- **Mod rows** (one per shared mod file)
  - Kind badge (**PK3** / WAD / PK7 / DEH…), filename, size, SHA-256 hash prefix.
  - **Used by N profile(s)** with profile names, so you can see where a mod is active.
  - Original file path; WADlock never moves or copies the file.
  - Row actions:
    - **Edit title and note** (inline rename/note used in lists and load orders),
    - **Forget** from the library (removes profile and playlist references after confirmation; never deletes the file),
    - **Refresh / rehash** changed file,
    - **Open containing folder**.
- **Shared library behaviour**
  - Detects external file changes live; changed or missing files are flagged immediately.
  - Reusing a known mod across profiles avoids rehashing; duplicate-content detection compares hashes.
  - PK7 archives receive the same bounded read-only inspection as WAD/PK3/ZIP mods: map slots, lump lists, GAMEINFO, actors, banner artwork/PLAYPAL, custom options/key actions and shared-lump overlap checks.

**Suggested callouts:** ① Search + Add mods · ② Kind + size + SHA-256 · ③ Profile usage · ④ Edit title/note · ⑤ Forget (non-destructive) · ⑥ Rehash / open folder.

---

## 07-map-library.png — Map Library (expanded playlist + Map Pack)

**Suggested caption:** Build ordered map playlists and apply them to any profile.
**Suggested alt text:** WADlock Map Library showing an expanded Afterglow Sampler playlist with six numbered map rows, a collapsed Ashes Campaign Map Pack, an expanded Classic Maps Map Pack with two map file cards (Doom 2 Reloaded and Plutonia Redux), map-count and pack pills, chevrons, edit pencils and overflow menus.

**Functions represented**

- **Header**
  - **Map Library** title and stats (“5 map files · 66 map slots · 2 map packs · 1 playlist”).
  - **Search maps** field and **+ Add maps…**.
- **Map playlists card**
  - Explanation: ordered map campaigns for a profile; applying a playlist loads its map files in order and starts on the first map; use the overflow menu to relink missing files or remove a playlist.
  - **+ New playlist** button; creating a playlist expands the inline editor below it.
  - Each **playlist card** shows its name, map-count pill (e.g. `6 MAPS`), description, chevron **Expand / Collapse** action, pencil **Edit** action and `…` overflow menu with **Relink missing…** and **Remove playlist…**.
  - The expanded **Afterglow Sampler** card shows a read-only **MAPS IN THIS PLAYLIST (6)** list with numbered entries, `MAP10`–`MAP15` slot pills and filenames; **Edit** still opens the full editor with name/description fields, drag reorder and add controls.
- **Map packs heading and Map Packs**
  - **Map packs** heading card explains folder grouping; each pack header shows its name (`Ashes Campaign`, `Classic Maps`), **Map pack** / file / map pills, folder path and size, rename pencil, overflow menu and chevron.
  - **Ashes Campaign** is collapsed (3 files · 48 maps). **Classic Maps** is expanded (2 files · 17 maps) and shows two map file cards: **Doom 2 Reloaded** (8 maps, MAP01–MAP08) and **Plutonia Redux** (9 maps, MAP01–MAP09), with **PK3**, **DOOM 2 / FINAL DOOM**, map slots, path and per-file actions.

**Suggested callouts:** ① New playlist · ② Expanded playlist rows (slot + file) · ③ Expand/collapse + Edit + overflow actions · ④ Collapsed Map Pack header · ⑤ Expanded Map Pack file cards.

---

## 08-map-library-files.png — Map Library (Map Pack expanded)

**Suggested caption:** Every map pack's slots and game family, detected automatically.
**Suggested alt text:** WADlock Map Library with the Ashes Campaign Map Pack expanded beneath a compact playlist card, showing three map file cards with PK3 and DOOM 2 / FINAL DOOM pills, map counts, usage, map slot lists, paths and per-file edit, refresh, forget and open actions, plus the collapsed Classic Maps pack below.

**Functions represented**

- **Top of Map Library**
  - Compact **Afterglow Sampler** playlist card and the **Map packs** heading card remain visible above the packs.
  - Expanded **Ashes Campaign** Map Pack header with **Map pack** / file / map pills, folder path and size, rename pencil, `…` overflow menu and downward chevron; the collapsed **Classic Maps** pack header sits below the file cards.
- **Map file cards** inside the expanded pack
  - File name plus **PK3** (or WAD/PK7) and game-family pills (e.g. **DOOM 2 / FINAL DOOM**).
  - Summary line: number of maps, file size, profile usage and playlist usage (“15 maps · 1.68 KB · In 1 profile · In 1 playlist”).
  - **Map slot pills** for every detected slot (MAP00–MAP09, MAP50–MAP54, etc.; long lists show “+N more”).
  - Path and per-file actions:
    - **Forget** map from library (removes profile and playlist references after confirmation; never deletes the file),
    - **Edit title and note**,
    - **Refresh map metadata** (rehash + rescan slots when changed),
    - **Open containing folder**.
  - Missing files show a **Missing** pill; externally changed files show **Changed on disk**; playlist cards surface missing entries too.

**Suggested callouts:** ① Expanded Map Pack header · ② File + format + family pills · ③ Maps/size/profile/playlist usage · ④ Detected map slots · ⑤ Edit / refresh / forget / open.

---

## 09-options-video.png — UZDoom Options (Global defaults → Video mode)

**Suggested caption:** Every UZDoom option, explained — with real baselines.
**Suggested alt text:** WADlock UZDoom Options browser showing the settings category rail, a search field, Changed only filter, and Video mode rows including Resolution width and height overrides, the Monitor option, rendering API, render mode, fullscreen and HiDPI toggles.

**Functions represented**

- **Header**
  - **UZDoom Options** title and subtitle explaining the layer model: vanilla UZDoom defaults → Global defaults → profile/in-game overrides, reset returns to baseline.
  - **Editing** scope picker: **Global defaults** or any profile (this screenshot edits Global defaults).
- **Search & filters**
  - **Search options, cvars, keys, descriptions**.
  - **Changed only** toggle.
  - Summary counts (“21 changed · 539 engine options · Global defaults”).
- **Category rail**
  - All 15 UZDoom categories with changed/option badges (Video mode, Display & rendering, Gameplay, Player, HUD & messages, Automap, Sound & MIDI, Mouse, Controller, Haptics, Accessibility, Network, Compatibility, Miscellaneous, Controls) plus **Key bindings**.
- **Option rows** (e.g. Video mode — “3 changed · 15 options”)
  - Option label, description in plain language, cvar name and baseline source (e.g. `vid_defwidth · UZDoom default: 640`).
  - **OVERRIDE** pill on modified values; reset **×** button.
  - Control types: slider + numeric field (Resolution width 3840 / height 2160), combo boxes (Preferred Rendering API, Render Mode), segmented No/Yes toggles (Fullscreen, Retina/HiDPI support), numbers, text, colours.
  - Changing a value back to the baseline removes the override automatically.

**Suggested callouts:** ① Editing scope picker · ② Search + Changed only · ③ Category rail with change counts · ④ OVERRIDE pill + reset × · ⑤ Baseline & cvar explained under each row · ⑥ Sliders + exact numeric entry.

---

## 10-mod-options.png — UZDoom Options → Mod options (profile scope)

**Suggested caption:** Mods like Project Brutality bring their own options — WADlock finds them.
**Suggested alt text:** WADlock UZDoom Options scoped to the Project Brutality profile, showing the Mod options category with 270 discovered options, grouped pages, a Spawn Rules dropdown, sliders and flag toggles with defaults.

**Functions represented**

- **Scope & breadcrumbs**
  - **Editing: Project Brutality** selected in the scope picker.
  - Counts: “21 changed · 539 engine options · inheriting global”.
  - Breadcrumb `Project Brutality › All options › Mod options`.
- **Mod options header**
  - **Mod options** card: “2 changed · 270 options”.
  - Explains automatic discovery from enabled mods' `CVARINFO` (names, types, defaults — type keywords parsed case-insensitively, UTF-8 BOM stripped), `MENUDEF` (labels, choices, sliders including mod-defined `Slider_*`/`*slider` widgets, flag toggles, menu pages, `;`-separated statements) and `LANGUAGE` (text and tooltips) in WAD, PK3/ZIP and PK7 files, before UZDoom ever saves them; edits are launch `+cvar` overrides; in-game saved values appear as In-game profile overrides; mod files are never modified.
- **Discovered option groups**
  - Per-mod source header (`project-brutality.zip` · `270 OPTIONS`).
  - Menu page groups such as **SPAWN SETTINGS** and **SPAWN SETTINGS › CONFIGURE WEAPON SPAWNS**.
  - Rows:
    - **Spawn Rules** combo with `Mod default · Dynamic Progression` (`SpawnBalance`).
    - **Levels In Mapset** slider with numeric value 32 (`levelsToPlay · Mod default: 32`).
    - **Flag toggles** such as **Backpacks Spawn Upgrades** (`On`; `pb_NoUpgrades · Mod default: On`) and **MG-42 Outside Of Wolfenstein Maps** (`Off`), flipping individual bits of shared flag cvars.
  - Same override/reset semantics as engine options; searchable from the top search box.
  - Parser coverage also includes mixed-case CVARINFO types (`Server Int V5_MDist` etc.), custom bool choice sets, decimal step inference (`0.25` → 2 decimals) and mod-defined slider widgets such as `Slider_PBVP` (the four PBVP voxel sliders appear under **Item Voxel Settings** with their ranges).

**Suggested callouts:** ① Profile scope picker · ② Mod options counter · ③ Automatic CVARINFO/MENUDEF/LANGUAGE discovery · ④ Grouped mod menu pages · ⑤ Dropdown / numeric / flag-bit controls · ⑥ Mod default baselines.

---

## 11-settings.png — WADlock Settings

**Suggested caption:** Monitor choice, compatibility fixes, storage, backups and app info in one place.
**Suggested alt text:** WADlock Settings page with a Display monitor picker, Compatibility toggles (Wayland window fix, SDL video backend, update checks), Backup & restore Global defaults tiles, Storage & logs paths and an About card for version 0.1.0-beta.10.

**Functions represented**

- **Display card**
  - Lists every detected monitor with name, resolution and primary marker; clicking a row chooses where UZDoom opens on the next launch. The choice is stored in Global defaults as `vid_adapter`, so it also appears in UZDoom Options under Video mode. The capture shows the detected single display `HEADLESS-1 · 1920 × 1200` from the screenshot compositor.
- **Compatibility card**
  - **Wayland / fractional-scaling window fix** toggle (default On) with explanation of `win_w/win_h`, `win_x/win_y` and display detection. Detection queries Hyprland (`hyprctl`), sway (`swaymsg`), generic wlroots (`wlr-randr`) and X11/XWayland (`xrandr`); on multi-monitor setups it selects the focused/primary display (then origin/first) and pins fullscreen windows to that display's top-left corner. The capture shows the detected single display `1920 × 1200`.
  - **UZDoom SDL video backend** dropdown (Linux): Auto (default) / Wayland / X11 / XWayland — sets `SDL_VIDEODRIVER` for launches without changing WADlock's own window.
  - **Check GitHub for UZDoom updates** toggle (six-hour cached release checks; manual Check now still works).
  - On Windows the Wayland row is hidden and the copy is Windows-native.
- **Backup & restore Global defaults card**
  - **Save Global defaults backup** tile: writes Global UZDoom options, overrides and keybindings to portable JSON.
  - **Restore Global defaults backup** tile: replaces only Global defaults after confirmation; profiles keep their own settings and files.
  - Notes: “Portable JSON · Global defaults only · restore confirms first · profiles and files stay untouched.”
  - Annotation pointing to each profile's **Backup/Restore** tab for **Save-game backup (ZIP)** (saves folder only) and **Profile bundle (JSON)** (settings, keymaps, launch options, tags, shortcut preference).
- **Storage & logs card**
  - Shows **Configuration** (`~/wadlock-demo/config`), **Data** (`~/wadlock-demo/data`) and **Cache** (`~/wadlock-demo/cache`) locations with **Open** buttons (demo library paths in this capture).
  - Includes **Save-game snapshots** and opt-in **Auto-refresh changed files** toggles further down.
- **About card**
  - WADlock logo, version `v0.1.0-beta.10`, “native Rust & egui · MIT license”, creator credit and trust notes.
  - Short app description and trust bullets such as **Verified downloads** and **No shell at launch**.

**Suggested callouts:** ① Display monitor picker · ② Wayland window fix + detected display · ③ SDL video backend · ④ Update-check toggle · ⑤ Backup/Restore Global defaults · ⑥ Where save-game & profile backups live · ⑦ Storage paths with Open buttons · ⑧ Version & trust notes.

---

## 12-engine-iwads.png — Engine & IWADs

**Suggested caption:** Install UZDoom, import your games, and see what will launch.
**Suggested alt text:** WADlock Engine & IWADs page showing the active UZDoom AppImage, engine strategy buttons, Flatpak and official AppImage cards with a 5.0.5 update available, and the Game IWADs library starting with Freedoom: Phase 2.

**Functions represented**

- **Header** with **Re-detect** button.
- **Active engine card**
  - Green ready check, engine kind (**UZDoom AppImage**), full executable path, **Ready** badge and launch strategy summary (“Strategy: AppImage · Profiles launched with Play use this engine”).
- **Engine strategy card**
  - Segmented buttons **Auto / Flatpak / AppImage / System**; Auto picks System → AppImage → Flatpak, selecting one pins it.
- **System UZDoom card**
  - Shows whether `uzdoom` was found on `PATH`; **Locate executable…** picker for a manual binary.
- **UZDoom Flatpak card**
  - Flathub install/management, per-user installs (no root password), scoped read/write access and automatic user Flathub remote; **Install from Flatpak** (or update/uninstall when present).
  - Sandbox access refreshes on every launch: WADlock replaces only its own managed filesystem entries (tracked in `config/flatpak-overrides.json`) with the current profile's read-only IWAD/mod files and read-write config/saves folders, so stale profile paths do not pile up; unrelated hand-added overrides are preserved. **Reset sandbox access** clears all user overrides for the app.
- **Official AppImage card**
  - Selected/installed state and version (`Installed · 5.0.4`), latest GitHub release version (`v5.0.5 · update available`) with **Check now**.
  - Explains download from UZDoom's GitHub releases, SHA-256 verification and portable install; buttons **Reinstall / update AppImage** and **Uninstall**.
- **Game IWADs section**
  - Stats (“8 game IWADs in your library”), **Refresh catalogue** and **Import IWADs…**. The capture shows demo-library paths under `~/wadlock-demo/data/wads`.
  - IWAD rows: 8:5 artwork thumbnail, game name (**Freedoom: Phase 2**), family/format/size, path, and per-row refresh/open/remove actions.
  - Below the fold: Freedoom installer (Phase 1, Phase 2, FreeDM verified downloads).

**Suggested callouts:** ① Re-detect · ② Active engine + path · ③ Strategy selector · ④ Flatpak / official AppImage cards · ⑤ Verified update & uninstall · ⑥ Import IWADs / Game IWAD library.

---

## Using these on the website

- **Hero / overview:** `01-library.png` for the landing page; `02-profile-overview.png` also showcases the dedicated palette hero. For a wide hero banner asset, crop `02-profile-overview.png` to the hero band (approx. 16:3, inset from the 236 px sidebar).
- **Feature blocks:** pair `02-profile-overview.png` (dedicated hero + profile tabs), `03-profile-load-order.png` (Load order), `04-profile-artwork.png` (Artwork), `05-profile-keymap.png` (Keymap), `06-mod-library.png` (Mod Library), `07-map-library.png` / `08-map-library-files.png` (Map Library), `09-options-video.png` / `10-mod-options.png` (UZDoom Options), `11-settings.png` (Backups & compatibility) and `12-engine-iwads.png` (Engine & IWADs).
- **Cropping:** all images are full 1920 × 1200 content-only app frames (236 px sidebar on the left, no titlebar/border), the same 16:10 aspect ratio as the earlier 1440 × 900 set — existing `aspect-ratio` / width CSS works unchanged while showing more UI. Keep full frames for feature grids; crop/zoom on the content area (x ≥ 236) for detail cards.
- **Overlay labels:** use the “Suggested callouts” lists above; the numbered labels are suggestions, not baked into the images.
- **Alt text / captions:** copy the suggested caption and alt text per image; they are plain-text ready.
- **Optimisation (optional):** convert PNGs to WebP/AVIF for production if the website prefers smaller payloads; keep the 1920 × 1200 size for crisp display on HiDPI screens.
- **Automated release capture:** the release workflow runs `tools/capture_screenshots.sh` in headless sway and updates this `screenshots/` folder (plus the README library image) automatically for each release so the website can pull the current set directly from the repository. If `main` protection blocks a direct workflow push, the workflow pushes an `automated/screenshots-<tag>` branch and opens/updates a PR for the folder update.
