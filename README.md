<p align="center">
  <img src="assets/splash.png" alt="Speccy - ZX Spectrum Vault by Station 88 Retro" width="100%" />
</p>

<p align="center">
  <img src="assets/icons/speccy_icon.png" alt="Speccy Icon" width="96" />
</p>

<h1 align="center">Speccy</h1>

<p align="center">
  <strong>ZX Spectrum 48K, 128K &amp; ZX Spectrum Next Desktop Emulator and Vault</strong><br />
  <em>by <a href="https://station88retro.com">Station 88 Retro</a></em>
</p>

<p align="center">
  <a href="https://github.com/asteng88/Speccy/releases/tag/v1.0.0"><img src="https://img.shields.io/badge/version-1.0.0-brightgreen?style=for-the-badge" alt="Version 1.0.0" /></a>
  <img src="https://img.shields.io/badge/platform-Windows%20x64-0078D4?style=for-the-badge" alt="Windows x64" />
  <img src="https://img.shields.io/badge/built%20with-Rust%20%2B%20egui-orange?style=for-the-badge" alt="Built with Rust + egui" />
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-GPLv3-blue?style=for-the-badge" alt="GPLv3 License" /></a>
</p>

---

**Speccy** is a fast, modern, zero-friction desktop emulator and game library for **Sinclair ZX Spectrum 48K**, **ZX Spectrum 128K**, and **ZX Spectrum Next (`.nex`)** software. Point it at your own `.tzx` and `.nex` folders for instant loading/gameplay previews, 12,900+ per-game control guides, offline entry-code sheets, verified protection-bypass POKEs, and a built-in live Lenslok optical prism decoder. *(No copyrighted games are bundled with Speccy.)*

## Features

### Emulation & Hardware Accuracy
- **ZX Spectrum 48K & 128K (`.tzx`)**: Cycle-accurate Z80 emulation (`z80emu`), authentic 48K & 128K ROMs, 128K RAM/ROM bank switching (`0x7FFD`), AY-3-8912 3-channel sound + ULA beeper, PAL raster-beam border rendering, and both **Instaload** and **Original Tape Speed (1x)** with optional authentic EAR tape audio.
- **ZX Spectrum Next (`.nex`)**: Powered by embedded [`jorgegv/jnext`](https://github.com/jorgegv/jnext) (`v1.4.15`) via a zero-dependency C/C++ FFI bridge - automatic sibling asset folder mounting via esxDOS, bundled 48K ROM seeding (no SD card image required), Layer 2 / Sprites / Tilemap rendering, and smooth adaptive-gain TurboSound + DAC + Beeper audio matching classic 48K/128K loudness.
- **Instant Save States & Quick Hotkeys**: Quick save/load (`F5` / `F8`), live 48K/128K model switching (`F6`), tape rewind (`F10`), CRT scanlines (`F2`), audio mute (`F3`), reset (`F4`), pause (`F9`), and pure borderless game-only fullscreen (`Shift+F`).

### High-Speed Library & Media Vault
- **12,000+ Tape Scalability**: Virtualized 60-120 FPS card grid with Software House grouping (Featured / A-Z / Z-A), A-Z browsing, live search, and instant **`[ All | 48K | 128K | Next ]`** machine filtering.
- **Automatic Loading & Gameplay Previews**: Background media scanner captures both loading screens and in-game screenshots automatically (visible games first, pausing while you play) and persists them to `media_cache/`.
- **In-Game Screenshot Management**: Replace the stored in-game shot (`F7`), replace the loading screen (`Shift+F7`), or selectively clear load/gameplay/both images right from the Player Inspector.
- **Multi-Edition Picker**: Clean modal grouping multiple releases of the same title with per-edition machine override (`Play Auto` / `Play 48K` / `Play 128K` / `Play Next`).

### Per-Game Key Bindings & Copy-Protection Tools
- **12,929 Per-Game Key Bindings (`.md`)**: Offline Markdown archive in [`key_bindings/`](key_bindings/README.md) automatically displays start keys, gameplay controls, and supported joysticks in the Machine Inspector - and automatically maps your **Arrow keys + Space** to each game's real keyboard matrix keys when **Arrows -> QAOP + Kempston** is enabled.
- **Offline Entry-Code Sheets (`code_sheets/`)**: 48 protected titles with **27 high-resolution PNG code sheets** and **18 Markdown code tables** (*Jet Set Willy*, *Jet Set Willy II*, *F-15 Strike Eagle*, *F-16 Combat Pilot*, *ATF*, *Tomahawk*, *Dragontorc*, *Avalon*, *Lode Runner*, *Night Gunner*, etc.). Opens in a draggable, zoomable, **non-blocking** floating window beside the Spectrum so you can read the grid and type codes directly into the game.
- **Safe Signature-Verified Bypass POKEs**: Optional **Bypass Code Check (POKE)** button (manual by default, plus an opt-in **Auto-Bypass Entry Codes** toggle). Every bypass verifies live Z80 machine-code signature bytes before patching - preventing corruption on mismatched editions or fan hacks. On *Jet Set Willy*, it jumps straight past the colour-code screen into the live title screen.
- **Built-In Live Lenslok Optical Prism Decoder**: Real-time 16-strip prism unscrambler (all 9 classic Lenslok titles: *ACE*, *Art Studio*, *Elite*, *Graphic Adventure Creator*, *Jewels of Darkness*, *Moon Cresta*, *Price of Magik*, *Tomahawk*, *TT Racer*) operating directly on the live 256x192 framebuffer with a toggleable alignment guide overlay.

---

## Quick Start (Windows)

### Option 1 - Download Release Binary (Recommended)
1. Download **`Speccy-v1.0.0-windows-x64.zip`** from the [v1.0.0 Release page](https://github.com/asteng88/Speccy/releases/tag/v1.0.0).
2. Extract the zip anywhere and launch **`Speccy.exe`**.
3. Open **Vault -> Vault Folders & Settings...** to point Speccy to your own `.tzx` (48K/128K) and `.nex` (Next) game folders.

### Option 2 - Build from Source
**Prerequisites (Windows x64):**
- [Rust toolchain](https://rustup.rs/) (`msvc` target)
- Visual Studio 2022 Build Tools (Desktop development with C++ + Windows 10/11 SDK for `rc.exe`)

```powershell
git clone --recursive https://github.com/asteng88/Speccy.git
cd Speccy
cargo build --release
.\target\release\ultimate-zx-collection.exe
```

To pull future upstream ZX Spectrum Next (`jnext`) improvements:
```powershell
git submodule update --remote vendor/jnext
cargo build --release
```

---

## Player Controls & Hotkeys

| Input / Hotkey | Action |
|---|---|
| `Arrow Keys` + `Space` / `Ctrl` | Kempston Joystick + auto-mapped game keys (or QAOP + Space) |
| `A-Z`, `0-9`, `Enter`, `Shift`, `,`/`;` | Full 40-key ZX Spectrum keyboard matrix |
| `Shift+F` | Toggle pure borderless Fullscreen Game Mode |
| `F2` | Toggle CRT Scanlines |
| `F3` | Mute / Unmute Audio |
| `F4` | Reset current game |
| `F5` / `F8` | Quick Save / Quick Load state (48K/128K) |
| `F6` | Switch between 48K and 128K model |
| `F7` / `Shift+F7` | Replace stored In-Game Screenshot / Loading Screen |
| `F9` | Pause / Resume Emulation |
| `F10` | Rewind Tape (for multi-load `.tzx` titles) |
| `Esc` | Close overlay / exit Fullscreen / return to Library |

---

## Project Layout

```text
|-- VERSION                  # Single source of truth for app version (1.0.0)
|-- Cargo.toml               # Rust crate manifest
|-- build.rs                 # Compiles jnext C++ FFI bridge & embeds Windows .ico
|-- src/
|   |-- main.rs              # UI, library, player, splash screen, overlays
|   |-- spectrum.rs          # ZX Spectrum 48K / 128K emulator & ULA raster renderer
|   |-- ay.rs                # AY-3-8912 3-channel PSG audio synthesizer
|   |-- audio.rs             # Low-latency cpal real-time audio stream
|   |-- tzx.rs               # TZX tape deck (Instaload + 1x EAR streaming)
|   |-- next.rs              # Safe Rust wrapper & AGC audio stage for jnext
|   |-- vault.rs             # Vault scanner, Software House classifier & cache
|   |-- media.rs             # Background loading/gameplay screenshot scanner
|   |-- keybindings.rs       # Offline .md key-bindings loader & arrow auto-mapper
|   |-- codesheets.rs        # Code sheets viewer, safe POKE bypass & Lenslok decoder
|   -- settings.rs          # Persistent user_settings.json
|-- ffi/                     # Minimal C/C++ bridge to vendor/jnext
|-- vendor/jnext/            # Git submodule: upstream jorgegv/jnext
|-- assets/                  # App icons (SVG, ICO set, PNG) & splash screen
|-- key_bindings/            # 12,929 per-game Markdown control guides
|-- code_sheets/             # 48 entry-code sheets, tables & verified bypass POKEs
-- roms/                    # Sinclair 48K & 128K ROM binaries
```

---

## Credits & Acknowledgments
- **Station 88 Retro** - [station88retro.com](https://station88retro.com)
- **[jorgegv/jnext](https://github.com/jorgegv/jnext)** (GPLv3) - Cycle-accurate ZX Spectrum Next FPGA-derived emulator core
- **[asteng88/ModernRust](https://github.com/asteng88/ModernRust)** (MIT) - Windows 11 Fluent Design UI library for `egui`
- **[Simon Owen - LensKey](https://github.com/simonowen/lenskey)** (MIT) - Lenslok 16-strip optical prism unscrambling tables
- **[ZXDB / Spectrum Computing](https://github.com/zxdb/ZXDB)** - Historical ZX Spectrum metadata, code sheets, and POKE preservation

## License
Licensed under the **GNU General Public License v3.0** - see [LICENSE](LICENSE) for full details.
