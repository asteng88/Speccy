# Contributing to Speccy

Thank you for your interest in contributing to **Speccy**!

## Development Setup

1. Clone with submodules:
   ```powershell
   git clone --recursive https://github.com/asteng88/Speccy.git
   cd Speccy
   ```
2. Build and run unit tests:
   ```powershell
   cargo test --release
   cargo build --release
   ```
3. Run the headless self-test:
   ```powershell
   .\target\release\ultimate-zx-collection.exe --self-test shots\selftest.json
   ```

## Guidelines
- **Keep `vendor/jnext` untouched**: All integration code for ZX Spectrum Next lives in `ffi/` and `src/next.rs` so upstream `jorgegv/jnext` updates remain a clean submodule bump.
- **Zero compiler warnings**: Ensure both `cargo build --release` and `cargo test --release` complete with zero warnings.
- **Bypass POKE Safety**: Any entry added to `code_sheets/manifest.json` with `bypasses` **must** include live-verified `verify_bytes` (and non-zero `orig` bytes where applicable) so mismatched editions or fan hacks can never have RAM corrupted.
- **Versioning**: Bump `VERSION` and `Cargo.toml` together and update `CHANGELOG.md` for every release.
