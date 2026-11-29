//! Official Sinclair ZX Spectrum 48K and 128K system ROM images.
//!
//! Amstrad have kindly given their permission for the redistribution of their
//! copyrighted material but retain that copyright.

/// Sinclair ZX Spectrum 48K ROM (16 KiB, © 1982 Sinclair Research Ltd).
pub const ROM_48K: &[u8; 16384] = include_bytes!("../roms/48.rom");

/// Sinclair ZX Spectrum 128K ROM 0 — 128K Editor, Menu, Tape Loader & Syntax (16 KiB, © 1986 Sinclair Research Ltd).
pub const ROM_128K_0: &[u8; 16384] = include_bytes!("../roms/128-0.rom");

/// Sinclair ZX Spectrum 128K ROM 1 — 48K BASIC compatibility ROM (16 KiB, © 1982 Sinclair Research Ltd).
pub const ROM_128K_1: &[u8; 16384] = include_bytes!("../roms/128-1.rom");
