# Changelog

All notable changes to **Speccy** will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [1.1.0] - 2026-12-27

### Added
- **Expanded 48K, 128K, TC2048 & Next Format Support**:
  - **Tapes**: `.TAP`, `.PZX`, `.CSW` (v1 & v2, plus TZX block `0x18`), and `.BLK` alongside `.TZX`.
  - **Snapshots**: `.Z80` (v1/v2/v3), `.SNA`/`.SNX` (48K & 128K), `.SZX` (with zlib RAM pages & SCLD), `.SP`, and `.SLT`.
  - **Cartridges & Disks**: Sinclair Interface 2 `.ROM`/`.IF2` (16 KiB direct ROM slot), `+3` `.DSK` (Standard & Extended), `+D` `.MGT`/`.IMG` (snapshots + BASIC/CODE), Microdrive `.MDR`, TR-DOS `.TRD`/`.SCL`, Opus Discovery `.OPD`/`.OPU`, and Wafadrive `.WDR`.
  - **Transparent `.ZIP` Support**: Fast central-directory peek during vault scanning and automatic extraction on launch/preview (including zipped `.NEX` archives with sibling esxDOS asset files).
  - **Automatic Non-Game Filtering**: Vault scanner automatically skips non-game folders (`Adventure Flyers`, `Adverts`, `Manuals`, `Maps`, `MP3`, `Newsletters`, `PC Disks`, `Inlays`, `Scans`, `Magazines`, etc.) and non-Spectrum files (`.pdf`, `.jpg`, `.mp3`, etc.).
- **Timex TC2048 Machine Mode**: Full SCLD port `$FF` video modes in the ULA renderer (512x192 Hi-Res at 608x240, 256x192 8x1 Hi-Colour, Screen 1 at `0x6000`, and IRQ suppress bit 6), with dedicated `TC2048` machine filter and switcher.
- **New This Week Library Tab (ZXInfo API)**:
  - Live feed from `api.zxinfo.dk` with on-disk caching, platform info/filters, and direct **Spectrum Computing** & **ZXInfo** links.
  - One-click **Download** from both Spectrum Computing (ZXDB) and free **Itch.io** releases, plus a **Download All** batch queue with progress bar.
  - Automatic paid-game detection on Itch.io that switches the action button to an amber **Buy** button with price display.
- **ZX Spectrum Next Developer Loop**: Watch a project folder via `notify`, auto-rebuild with `sjasmplus` or `asm198x` on file changes, and hot-load the compiled `.nex` directly into embedded `jnext`.
- **Edition & Version Tracking**: Detects version upgrades across multi-edition titles (e.g. `v1.0 -> v1.1`, `beta -> final`), persists play history, and displays a "Newer version available" badge on game cards.
- **Library Storage Mode (Pointer vs. Copy to Library)**: Toggle in **Settings -> Vault Folders** to either keep games in their original folders (pointers only) or incrementally copy playable 48K/128K/TC2048/Next games into a customizable Speccy Library folder (defaulting to `<Speccy install dir>\library`), with native **Browse** folder pickers (`rfd`) on all folder inputs.
- **ModernUI & Settings / Dependency Manager**: Upgraded to `asteng88/ModernUI` (11 themes, 784+ Fluent Duotone SVG icons), added an in-app **Settings & Dependency Manager** with live version inspection, one-click updates, streaming output log, and `scripts/update_deps.ps1` offline fallback.

### Fixed
- **Per-Button Hover Highlight Isolation**: Keyed Fluent button, switch, and chip hover animations on per-instance `resp.id` (plus per-card `push_id`), preventing hover highlights from activating across multiple cards with identical button labels.
- **UTF-8 Emoji Safety**: Guarded string slicing in the Itch.io HTML scraper and dependency version parser against multi-byte UTF-8 character boundaries (such as flag emojis).
- **External Browser Links on Windows**: Enabled `eframe` `"links"` and added direct Windows Shell URL launching (`rundll32.exe url.dll,FileProtocolHandler`) so external game and Spectrum Computing links always open reliably.

## [1.0.1] - 2026-11-28

### Changed
- **Updated Splash Screen**: Replaced the splash screen title graphic with **SPECCY** to match the app branding and title bar.
- **Documentation Polish**: Cleaned up non-ASCII symbols across repository documentation and release notes for consistent rendering.

## [1.0.0] - 2026-11-28

### Added
- **ZX Spectrum 48K & 128K Emulation**: Full Z80 emulation with authentic 48K/128K ROMs, 128K memory paging, AY-3-8912 + beeper sound, PAL raster border rendering, Instaload, Original Tape Speed (1x) with optional tape audio, and quick save/load states (`F5`/`F8`).
- **ZX Spectrum Next (`.nex`) Emulation**: Integrated upstream `jorgegv/jnext` (`v1.4.15`) as a git submodule behind a clean C/C++ FFI bridge with automatic esxDOS sibling-folder mounting, bundled 48K ROM seeding, full Next graphics modes, and adaptive-gain TurboSound + DAC + Beeper audio matching classic 48K/128K loudness.
- **High-Speed Library & Media Vault**: Virtualized 60-120 FPS library supporting 12,000+ tapes, Software House and A-Z browsing, live search, `[ All | 48K | 128K | Next ]` machine filter, background loading/gameplay screenshot capture, per-edition modal picker, and configurable vault folders.
- **Screen Image Controls**: Capture/replace in-game (`F7`) and loading (`Shift+F7`) screenshots and selectively clear load-screen, in-game, or both images.
- **12,929 Per-Game Key Bindings (`.md`)**: Offline Markdown control guides with automatic initial-setup installation, Inspector display, and automatic arrow-key mapping to each game's authentic ZX keyboard matrix keys.
- **Entry-Code Sheets, Safe Bypass POKEs & Live Lenslok Decoder**:
  - 48 protected titles with 27 high-res PNG code sheets and 18 Markdown code tables viewable in a non-blocking, zoomable floating window beside the Spectrum.
  - 11 live-audited, Z80 signature-verified protection-bypass POKEs (including instant colour-code skip for *Jet Set Willy*) with manual-by-default Inspector button and opt-in Auto-Bypass toggle.
  - Built-in live **Lenslok Optical Prism Decoder** supporting all 9 classic Lenslok titles with an on-screen alignment guide overlay.
- **Branding, Icons & Splash Screen**:
  - Single-source `VERSION` file (`1.0.0`) shown in the titlebar (`Speccy v1.0.0 by Station 88 Retro`) and Settings modal with clickable `station88retro.com` link.
  - Custom cropped rounded Speccy icon exported as `SVG`, multi-size `app.ico` + individual `.ico` set (`16`-`256` px), embedded into both `dev` and `release` Windows `.exe` binaries and the window titlebar.
  - Animated retro-futuristic startup splash screen with Sinclair rainbow shimmer progress bar and click/key skip.
- **Clean Zero-Game First-Run Experience**: No games are bundled with the executable; fresh installs open cleanly to an onboarding view prompting you to configure your own `.tzx` and `.nex` folders.
