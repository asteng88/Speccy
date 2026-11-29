# Changelog

All notable changes to **Speccy** will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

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
