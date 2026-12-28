//! Offline ZX Spectrum Entry-Code Sheets, Safe Protection-Bypass POKEs, and Live Lenslok Prism Decoder.
//!
//! - Stores official code sheets (PNG scans + Markdown tables) and verified bypass POKEs in `code_sheets/`.
//! - On initial startup: if `code_sheets/manifest.json` already exists in the configured folder, uses it
//!   directly in-place; otherwise copies the bundled `code_sheets/` tree in the background while serving
//!   live lookups immediately from the seed.
//! - Built-in Lenslok Optical Prism Decoder uses the exact 16-strip permutation tables from Simon Owen's
//!   MIT-licensed LensKey (`https://github.com/simonowen/lenskey`), operating directly on the live
//!   256x192 ZX Spectrum framebuffer.

use crate::spectrum::{Spectrum48k, SCREEN_H, SCREEN_W};
use crate::vault::TapeEdition;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use z80emu::Cpu;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BypassPoke {
    pub bank: u8,
    pub addr: u16,
    pub value: u8,
    #[serde(default)]
    pub orig: u8,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BypassSet {
    pub label: String,
    pub pokes: Vec<BypassPoke>,
    /// Optional multi-byte RAM signature `(addr, expected_byte)` that must match before patching.
    #[serde(default)]
    pub verify_bytes: Vec<(u16, u8)>,
    /// If CPU PC is currently inside `[lo, hi]` (the entry-code prompt loop), jump directly to `jump_pc`.
    #[serde(default)]
    pub jump_if_pc_in: Option<(u16, u16)>,
    #[serde(default)]
    pub jump_pc: Option<u16>,
    #[serde(default)]
    pub jump_sp: Option<u16>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeSheetEntry {
    pub zxdb_id: u32,
    pub title: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub lenslok_preset: Option<String>,
    #[serde(default)]
    pub images: Vec<String>,
    #[serde(default)]
    pub texts: Vec<String>,
    #[serde(default)]
    pub bypasses: Vec<BypassSet>,
    #[serde(default)]
    pub note: String,
}

impl CodeSheetEntry {
    pub fn has_sheet_assets(&self) -> bool {
        !self.images.is_empty() || !self.texts.is_empty() || !self.note.trim().is_empty()
    }

    pub fn has_lenslok(&self) -> bool {
        self.lenslok_preset.is_some()
    }

    pub fn kind_badge(&self) -> &'static str {
        match self.kind.as_str() {
            "lenslok" => "Lenslok Prism",
            "code_sheet_and_lenslok" => "Code Sheet + Lenslok",
            "manual_code" => "Entry Code",
            _ => "Code Sheet",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct CodeSheetManifest {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    source: String,
    #[serde(default)]
    entries: Vec<CodeSheetEntry>,
}

/// Locates the default persistent `code_sheets` folder alongside `key_bindings` / `media_cache`.
pub fn resolve_default_code_sheets_dir() -> PathBuf {
    if let Ok(cwd) = std::env::current_dir() {
        if cwd.join("Cargo.toml").is_file() {
            return cwd.join("code_sheets");
        }
        if cwd.join("app").join("Cargo.toml").is_file() {
            return cwd.join("app").join("code_sheets");
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        for anc in exe.ancestors() {
            if anc.join("Cargo.toml").is_file() {
                return anc.join("code_sheets");
            }
        }
        if let Some(dir) = exe.parent() {
            return dir.join("code_sheets");
        }
    }
    PathBuf::from("code_sheets")
}

/// Fast O(1) check whether a directory already contains a `code_sheets` archive.
pub fn dir_has_code_sheets(dir: &Path) -> bool {
    dir.join("manifest.json").is_file()
}

fn find_seed_source(target: &Path) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("code_sheets"));
        }
    }
    candidates.push(resolve_default_code_sheets_dir());

    for cand in candidates {
        if !cand
            .to_string_lossy()
            .eq_ignore_ascii_case(&target.to_string_lossy())
            && dir_has_code_sheets(&cand)
        {
            return Some(cand);
        }
    }
    None
}

fn copy_code_sheets_recursive(src: &Path, dst: &Path, copied: &AtomicUsize) {
    let Ok(entries) = fs::read_dir(src) else {
        return;
    };
    let _ = fs::create_dir_all(dst);
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name.to_string_lossy().starts_with('.') {
            continue;
        }
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        let src_path = entry.path();
        let dst_path = dst.join(&name);
        if ft.is_dir() {
            copy_code_sheets_recursive(&src_path, &dst_path, copied);
        } else if ft.is_file() {
            let ext_ok = src_path
                .extension()
                .and_then(|s| s.to_str())
                .map(|e| {
                    matches!(
                        e.to_ascii_lowercase().as_str(),
                        "json" | "png" | "jpg" | "jpeg" | "md" | "txt"
                    )
                })
                .unwrap_or(false);
            if ext_ok && !dst_path.is_file() && fs::copy(&src_path, &dst_path).is_ok() {
                copied.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

fn norm_title(s: &str) -> String {
    let base = s.split('(').next().unwrap_or(s);
    let mut out = String::with_capacity(base.len());
    for ch in base.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        }
    }
    out
}

pub struct CodeSheetsStore {
    pub target_dir: PathBuf,
    seed_fallback_dir: Option<PathBuf>,
    pub installing: Arc<AtomicBool>,
    pub installed_files: Arc<AtomicUsize>,
    entries: Vec<CodeSheetEntry>,
    by_zxdb: HashMap<u32, usize>,
    by_norm_title: HashMap<String, usize>,
}

impl CodeSheetsStore {
    pub fn open_or_install(configured_path: &str) -> Self {
        let target_dir = if configured_path.trim().is_empty() {
            resolve_default_code_sheets_dir()
        } else {
            PathBuf::from(configured_path.trim())
        };
        let installing = Arc::new(AtomicBool::new(false));
        let installed_files = Arc::new(AtomicUsize::new(0));
        let mut seed_fallback_dir = None;

        let active_manifest_dir = if dir_has_code_sheets(&target_dir) {
            Some(target_dir.clone())
        } else if let Some(seed) = find_seed_source(&target_dir) {
            seed_fallback_dir = Some(seed.clone());
            installing.store(true, Ordering::Relaxed);
            let dst = target_dir.clone();
            let flag = installing.clone();
            let counter = installed_files.clone();
            let seed_clone = seed.clone();
            std::thread::spawn(move || {
                copy_code_sheets_recursive(&seed_clone, &dst, &counter);
                flag.store(false, Ordering::Relaxed);
            });
            Some(seed)
        } else {
            None
        };

        let manifest = active_manifest_dir
            .and_then(|d| fs::read_to_string(d.join("manifest.json")).ok())
            .and_then(|txt| {
                serde_json::from_str::<CodeSheetManifest>(txt.trim_start_matches('\u{feff}')).ok()
            })
            .unwrap_or_default();

        let mut by_zxdb = HashMap::with_capacity(manifest.entries.len());
        let mut by_norm_title = HashMap::with_capacity(manifest.entries.len() * 2);
        for (idx, e) in manifest.entries.iter().enumerate() {
            by_zxdb.insert(e.zxdb_id, idx);
            let nt = norm_title(&e.title);
            if !nt.is_empty() {
                by_norm_title.entry(nt).or_insert(idx);
            }
            for alias in &e.aliases {
                let na = norm_title(alias);
                if !na.is_empty() {
                    by_norm_title.entry(na).or_insert(idx);
                }
            }
        }

        Self {
            target_dir,
            seed_fallback_dir,
            installing,
            installed_files,
            entries: manifest.entries,
            by_zxdb,
            by_norm_title,
        }
    }

    pub fn is_available(&self) -> bool {
        !self.entries.is_empty()
            || dir_has_code_sheets(&self.target_dir)
            || self
                .seed_fallback_dir
                .as_deref()
                .map_or(false, dir_has_code_sheets)
    }

    pub fn entry_count(&self) -> usize {
        self.entries.len()
    }

    pub fn reconfigure(&mut self, configured_path: &str) {
        *self = Self::open_or_install(configured_path);
    }

    /// Looks up code sheet / bypass / Lenslok metadata by exact ZXDB ID first, then normalized title/filename.
    pub fn lookup(
        &self,
        ed: &TapeEdition,
        game_title: &str,
        zxdb_id: Option<u32>,
    ) -> Option<&CodeSheetEntry> {
        if let Some(id) = zxdb_id {
            if let Some(&idx) = self.by_zxdb.get(&id) {
                return self.entries.get(idx);
            }
        }
        let nt = norm_title(game_title);
        if let Some(&idx) = self.by_norm_title.get(&nt) {
            return self.entries.get(idx);
        }
        let stem = Path::new(&ed.file_name)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(&ed.file_name);
        let ns = norm_title(stem);
        if let Some(&idx) = self.by_norm_title.get(&ns) {
            return self.entries.get(idx);
        }
        None
    }

    /// Resolves a relative asset path (`sheets/2589_Jet_Set_Willy_1.png`) on disk.
    pub fn resolve_asset_path(&self, rel: &str) -> Option<PathBuf> {
        let p1 = self.target_dir.join(rel);
        if p1.is_file() {
            return Some(p1);
        }
        if let Some(ref seed) = self.seed_fallback_dir {
            let p2 = seed.join(rel);
            if p2.is_file() {
                return Some(p2);
            }
        }
        None
    }

    /// Loads a Markdown/text code table file into plain displayable text.
    pub fn load_sheet_text(&self, rel: &str) -> Option<String> {
        let path = self.resolve_asset_path(rel)?;
        let raw = fs::read_to_string(path).ok()?;
        let mut out = Vec::new();
        for line in raw.lines() {
            let t = line.trim();
            if t == "```" || t.starts_with("# ") {
                continue;
            }
            out.push(line);
        }
        Some(out.join("\n").trim().to_string())
    }
}

/// Result of applying a protection-bypass POKE set to live Spectrum RAM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BypassApplyResult {
    Applied { bytes: usize, jumped: bool },
    AlreadyApplied,
    EditionMismatch {
        addr: u16,
        expected: u8,
        actual: u8,
    },
}

/// Safely applies a `BypassSet` to live 48K/128K Spectrum RAM.
/// - Checks `verify_bytes` signature (if present) BEFORE modifying anything.
/// - When `verify_orig` is true, every POKE with a non-zero `orig` byte must currently match `orig`
///   (or already equal `value`) so mismatched editions are never corrupted.
/// - If `jump_if_pc_in` matches the current Z80 PC and `jump_pc` is set, jumps straight past the
///   entry-code screen into the game!
pub fn apply_bypass_set(
    vm: &mut Spectrum48k,
    set: &BypassSet,
    verify_orig: bool,
) -> BypassApplyResult {
    if set.pokes.is_empty() && set.jump_pc.is_none() {
        return BypassApplyResult::AlreadyApplied;
    }

    // Refuse blind patching when verify_orig is requested and the BypassSet has zero signature bytes
    if verify_orig && set.verify_bytes.is_empty() && set.pokes.iter().all(|p| p.orig == 0) {
        let addr = set.pokes.first().map(|p| p.addr).unwrap_or(0);
        return BypassApplyResult::EditionMismatch {
            addr,
            expected: 0,
            actual: vm.bus.read_byte(addr),
        };
    }

    // 1. Verify optional multi-byte code signature first
    for &(addr, expected) in &set.verify_bytes {
        let actual = vm.bus.read_byte(addr);
        if actual != expected {
            return BypassApplyResult::EditionMismatch {
                addr,
                expected,
                actual,
            };
        }
    }

    // 2. Verify each POKE's expected original byte (if non-zero)
    let mut all_already = true;
    for p in &set.pokes {
        let cur = vm.bus.read_pok_byte(p.bank, p.addr);
        if cur != p.value {
            all_already = false;
            if verify_orig && p.orig != 0 && cur != p.orig {
                return BypassApplyResult::EditionMismatch {
                    addr: p.addr,
                    expected: p.orig,
                    actual: cur,
                };
            }
        }
    }

    // 3. Apply RAM POKEs
    let mut written = 0usize;
    for p in &set.pokes {
        let cur = vm.bus.read_pok_byte(p.bank, p.addr);
        if cur != p.value {
            vm.bus.write_pok_byte(p.bank, p.addr, p.value);
            written += 1;
        }
    }

    // 4. Optional instant skip out of an active entry-code prompt loop
    let mut jumped = false;
    if let (Some((lo, hi)), Some(target_pc)) = (set.jump_if_pc_in, set.jump_pc) {
        let pc = vm.cpu.get_pc();
        if pc >= lo && pc <= hi {
            if let Some(sp) = set.jump_sp {
                vm.cpu.set_sp(sp);
            }
            vm.cpu.set_pc(target_pc);
            jumped = true;
        }
    }

    if all_already && !jumped {
        BypassApplyResult::AlreadyApplied
    } else {
        BypassApplyResult::Applied {
            bytes: written,
            jumped,
        }
    }
}

// ============================================================================
// Built-in Live Lenslok Optical Prism Decoder
// Strip permutation tables from Simon Owen's LensKey (MIT License)
// ============================================================================

pub const LENSLOK_STRIPS: usize = 16;

#[derive(Debug, Clone, Copy)]
pub struct LenslokPreset {
    pub id: &'static str,
    pub label: &'static str,
    pub strips: [i32; LENSLOK_STRIPS],
}

pub const LENSLOK_PRESETS: &[LenslokPreset] = &[
    LenslokPreset {
        id: "ace",
        label: "ACE (Air Combat Emulator)",
        strips: [0, -81, -31, 13, -62, -41, 22, 0, 0, -22, 39, 58, -12, 29, 70, 0],
    },
    LenslokPreset {
        id: "art_studio",
        label: "Art Studio",
        strips: [0, -41, -30, -68, -52, -11, -20, 0, 0, 32, 60, 11, 22, 49, 71, 0],
    },
    LenslokPreset {
        id: "elite",
        label: "Elite",
        strips: [0, -41, -57, -77, 10, -28, -19, 0, 0, 43, -10, 22, 32, 77, 58, 0],
    },
    LenslokPreset {
        id: "gac",
        label: "Graphic Adventure Creator",
        strips: [0, -77, -28, -4, -19, -59, -39, 0, 0, 20, 51, 10, 10, 66, 28, 0],
    },
    LenslokPreset {
        id: "jewels_of_darkness",
        label: "Jewels of Darkness",
        strips: [0, -40, -57, -71, 14, -27, -21, 0, 0, 42, -12, 22, 27, 67, 53, 0],
    },
    LenslokPreset {
        id: "moon_cresta",
        label: "Mooncresta",
        strips: [0, -79, -31, -7, -22, -61, -44, 0, 0, 18, 50, 7, 67, 39, 27, 0],
    },
    LenslokPreset {
        id: "price_of_magik",
        label: "Price of Magik",
        strips: [0, -27, -39, -71, -6, -17, -48, 0, 0, 51, 64, 7, 40, 17, 79, 0],
    },
    LenslokPreset {
        id: "tomahawk",
        label: "Tomahawk",
        strips: [0, -82, -31, -58, -20, -42, 10, 0, 0, -10, 32, 65, 20, 44, 80, 0],
    },
    LenslokPreset {
        id: "tt_racer",
        label: "TT Racer",
        strips: [0, -20, -41, -69, -53, 6, -29, 0, 0, -9, 64, 20, 46, 33, 81, 0],
    },
];

pub fn lenslok_preset_index(id: &str) -> usize {
    LENSLOK_PRESETS
        .iter()
        .position(|p| p.id.eq_ignore_ascii_case(id))
        .unwrap_or(2)
}

#[derive(Debug, Clone, Copy)]
pub struct LenslokParams {
    pub preset_idx: usize,
    pub center_x: i32,
    pub top_y: i32,
    pub half_width: i32,
    pub height: i32,
    pub show_guide_overlay: bool,
}

impl Default for LenslokParams {
    fn default() -> Self {
        Self {
            preset_idx: 2,
            center_x: 128,
            top_y: 68,
            half_width: 48,
            height: 44,
            show_guide_overlay: true,
        }
    }
}

/// Computes the 16 horizontal sample X positions (in 256x192 Spectrum coordinates) for the active preset.
pub fn lenslok_sample_xs(params: &LenslokParams) -> [i32; LENSLOK_STRIPS] {
    let preset = &LENSLOK_PRESETS[params.preset_idx.min(LENSLOK_PRESETS.len() - 1)];
    let mut xs = [0i32; LENSLOK_STRIPS];
    for i in 0..LENSLOK_STRIPS {
        let pct = if preset.strips[i] != 0 {
            preset.strips[i]
        } else {
            101
        };
        xs[i] = params.center_x + ((params.half_width * pct) / 100);
    }
    xs
}

/// Unscrambles a live 256x192 RGBA Spectrum framebuffer through the selected Lenslok prism table,
/// producing a crisp 16x32 RGBA preview bitmap of the decoded 2-character security code.
pub fn decode_lenslok_rgba(
    screen_256x192_rgba: &[u8],
    params: &LenslokParams,
) -> (usize, usize, Vec<u8>) {
    const OUT_W: usize = LENSLOK_STRIPS;
    const OUT_H: usize = 32;
    let mut out = vec![0u8; OUT_W * OUT_H * 4];
    if screen_256x192_rgba.len() < SCREEN_W * SCREEN_H * 4 {
        return (OUT_W, OUT_H, out);
    }

    let xs = lenslok_sample_xs(params);
    let src_h = params.height.max(4);
    for sy in 0..OUT_H {
        let y = (params.top_y + ((sy as i32 * src_h) / OUT_H as i32)).clamp(0, SCREEN_H as i32 - 1)
            as usize;
        for sx in 0..OUT_W {
            let x = xs[sx].clamp(0, SCREEN_W as i32 - 1) as usize;
            let src_idx = (y * SCREEN_W + x) * 4;
            let dst_idx = (sy * OUT_W + sx) * 4;
            out[dst_idx..dst_idx + 4].copy_from_slice(&screen_256x192_rgba[src_idx..src_idx + 4]);
        }
    }
    (OUT_W, OUT_H, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initial_setup_copies_code_sheets_without_overwriting() {
        let base = std::env::temp_dir().join("zx_vault_cs_install_test");
        let _ = fs::remove_dir_all(&base);
        let src = base.join("seed");
        let dst = base.join("installed");
        fs::create_dir_all(src.join("sheets")).unwrap();
        fs::write(src.join("manifest.json"), r#"{"version":1,"entries":[]}"#).unwrap();
        fs::write(src.join("sheets").join("test.md"), "# Seed\n").unwrap();

        fs::create_dir_all(dst.join("sheets")).unwrap();
        fs::write(dst.join("sheets").join("test.md"), "# User Custom\n").unwrap();

        let copied = AtomicUsize::new(0);
        copy_code_sheets_recursive(&src, &dst, &copied);
        assert_eq!(copied.load(Ordering::Relaxed), 1);
        assert!(dir_has_code_sheets(&dst));
        assert_eq!(
            fs::read_to_string(dst.join("sheets").join("test.md")).unwrap(),
            "# User Custom\n"
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn safe_poke_bypass_verifies_original_bytes() {
        let mut vm = Spectrum48k::new();
        vm.bus.write_pok_byte(8, 34483, 202);
        vm.bus.write_pok_byte(8, 34484, 202);
        vm.bus.write_pok_byte(8, 34485, 135);
        let set = BypassSet {
            label: "Skip Colour Code".to_string(),
            pokes: vec![BypassPoke {
                bank: 8,
                addr: 34483,
                value: 195,
                orig: 202,
            }],
            verify_bytes: vec![(34484, 202), (34485, 135)],
            jump_if_pc_in: None,
            jump_pc: None,
            jump_sp: None,
        };
        assert_eq!(
            apply_bypass_set(&mut vm, &set, true),
            BypassApplyResult::Applied {
                bytes: 1,
                jumped: false
            }
        );
        assert_eq!(vm.bus.read_pok_byte(8, 34483), 195);
        assert_eq!(
            apply_bypass_set(&mut vm, &set, true),
            BypassApplyResult::AlreadyApplied
        );

        // Mismatched signature must NOT overwrite RAM
        vm.bus.write_pok_byte(8, 34483, 0x77);
        assert_eq!(
            apply_bypass_set(&mut vm, &set, true),
            BypassApplyResult::EditionMismatch {
                addr: 34483,
                expected: 202,
                actual: 0x77,
            }
        );
        assert_eq!(vm.bus.read_pok_byte(8, 34483), 0x77);
    }

    #[test]
    fn lenslok_decoder_unscrambles_synthetic_strips() {
        let mut fb = vec![0u8; SCREEN_W * SCREEN_H * 4];
        let params = LenslokParams {
            preset_idx: lenslok_preset_index("elite"),
            center_x: 128,
            top_y: 60,
            half_width: 50,
            height: 32,
            show_guide_overlay: true,
        };
        let xs = lenslok_sample_xs(&params);
        let x1 = xs[1] as usize;
        for y in 60..92 {
            let idx = (y * SCREEN_W + x1) * 4;
            fb[idx] = 255;
            fb[idx + 1] = 255;
            fb[idx + 2] = 255;
            fb[idx + 3] = 255;
        }
        let (w, h, out) = decode_lenslok_rgba(&fb, &params);
        assert_eq!((w, h), (16, 32));
        let dst = (16 * w + 1) * 4;
        assert_eq!(&out[dst..dst + 4], &[255, 255, 255, 255]);
    }

    #[test]
    fn ported_code_sheets_lookup_jsw_and_elite() {
        let dir = resolve_default_code_sheets_dir();
        if !dir_has_code_sheets(&dir) {
            return;
        }
        let store = CodeSheetsStore::open_or_install(&dir.to_string_lossy());
        let ed = TapeEdition {
            label: "Original Release".to_string(),
            file_name: "Jet Set Willy.tzx".to_string(),
            rel_path: r"J\Jet Set Willy.tzx".to_string(),
            full_path: String::new(),
            size_bytes: 0,
            embedded_idx: None,
            is_next: false,
            version: None,
        };
        let jsw = store
            .lookup(&ed, "Jet Set Willy", Some(2589))
            .expect("Jet Set Willy entry present in code_sheets");
        assert!(!jsw.images.is_empty());
        assert!(!jsw.bypasses.is_empty());
        let jsw_png = store
            .resolve_asset_path(&jsw.images[0])
            .expect("JSW PNG path exists");
        let (jw, jh, jrgba) =
            crate::media::load_rgba_png_file(&jsw_png).expect("JSW PNG decodes to RGBA");
        assert!(jw >= 200 && jh >= 100 && jrgba.len() == (jw as usize * jh as usize * 4));

        for entry in &store.entries {
            for rel in &entry.images {
                let p = store
                    .resolve_asset_path(rel)
                    .unwrap_or_else(|| panic!("missing code sheet image {rel}"));
                let (w, h, _) = crate::media::load_rgba_png_file(&p)
                    .unwrap_or_else(|| panic!("failed to decode code sheet PNG {rel}"));
                assert!(w > 0 && h > 0);
            }
            for bset in &entry.bypasses {
                assert!(
                    !bset.verify_bytes.is_empty(),
                    "Bypass '{}' for '{}' must have verified Z80 signature bytes",
                    bset.label,
                    entry.title
                );
            }
        }

        let elite_ed = TapeEdition {
            label: "Original Release".to_string(),
            file_name: "Elite.tzx".to_string(),
            rel_path: r"E\Elite.tzx".to_string(),
            full_path: String::new(),
            size_bytes: 0,
            embedded_idx: None,
            is_next: false,
            version: None,
        };
        let elite = store
            .lookup(&elite_ed, "Elite", Some(1601))
            .expect("Elite Lenslok entry present in code_sheets");
        assert_eq!(elite.lenslok_preset.as_deref(), Some("elite"));
    }

    #[test]
    fn real_jet_set_willy_tape_bypass_jumps_cleanly_into_playable_game() {
        let jsw_path = Path::new(r"E:\TZX Vault\Tzx\J\Jet Set Willy.tzx");
        if !jsw_path.is_file() {
            return;
        }
        let dir = resolve_default_code_sheets_dir();
        if !dir_has_code_sheets(&dir) {
            return;
        }
        let raw = fs::read(jsw_path).expect("read Jet Set Willy.tzx");
        let mut vm = Spectrum48k::new();
        let out = vm
            .load_tzx_with_speed(
                "Jet Set Willy.tzx",
                r"J\Jet Set Willy.tzx",
                &raw,
                Some(crate::spectrum::MachineModel::Spectrum48k),
                crate::spectrum::LoadSpeedMode::Instaload,
                false,
                18_000,
            )
            .expect("boot Jet Set Willy.tzx");
        assert!(out.blocks_consumed > 0);

        // Before bypass: sitting inside colour-code routine (0x86AC..=0x87C9)
        let pc_before = vm.cpu.get_pc();
        assert!(
            (0x86AC..=0x87C9).contains(&pc_before),
            "expected JSW at colour code prompt, got PC=0x{pc_before:04X}"
        );

        let store = CodeSheetsStore::open_or_install(&dir.to_string_lossy());
        let ed = TapeEdition {
            label: "Original Release".to_string(),
            file_name: "Jet Set Willy.tzx".to_string(),
            rel_path: r"J\Jet Set Willy.tzx".to_string(),
            full_path: jsw_path.to_string_lossy().to_string(),
            size_bytes: raw.len() as u64,
            embedded_idx: None,
            is_next: false,
            version: None,
        };
        let entry = store
            .lookup(&ed, "Jet Set Willy", Some(2589))
            .expect("JSW manifest entry");
        let res = apply_bypass_set(&mut vm, &entry.bypasses[0], true);
        assert_eq!(
            res,
            BypassApplyResult::Applied {
                bytes: 2,
                jumped: true
            }
        );

        // Run 40 frames: JSW must enter its live title screen (PC >= 0x87CA, rich > 1100)!
        for _ in 0..40 {
            vm.run_frame();
        }
        assert!(
            vm.cpu.get_pc() >= 0x87CA,
            "JSW should be running title/game, got PC=0x{:04X}",
            vm.cpu.get_pc()
        );
        assert!(
            vm.screen_richness_score() > 1100,
            "JSW title screen should be rendered, got richness {}",
            vm.screen_richness_score()
        );

        // Press ENTER (row 6, bit 0) -> must actually enter The Bathroom (live gameplay)!
        let title_hash = vm.screen_hash();
        vm.bus.clear_inputs();
        vm.bus.press_key(6, 0);
        for _ in 0..8 {
            vm.run_frame();
        }
        vm.bus.clear_inputs();
        for _ in 0..30 {
            vm.run_frame();
        }
        assert_ne!(
            vm.screen_hash(),
            title_hash,
            "Pressing Enter after JSW bypass must start live gameplay!"
        );
    }

    #[test]
    #[ignore]
    fn audit_all_vault_bypass_pokes() {
        let cases: &[(u32, &str, &str)] = &[
            (348, "Avalon", r"E:\TZX Vault\Tzx\A\Avalon.tzx"),
            (376, "Backpackers", r"E:\TZX Vault\Tzx\B\Backpackers Guide To The Universe.tzx"),
            (611, "Bobsleigh", r"E:\TZX Vault\Tzx\B\Bobsleigh.tzx"),
            (1702, "F-15 Strike Eagle", r"E:\TZX Vault\Tzx\F\F15 Strike Eagle.tzx"),
            (1704, "F-16 Combat Pilot", r"E:\TZX Vault\Tzx\F\F-16 Combat Pilot.tzx"),
            (2040, "Giant's Revenge", r"E:\TZX Vault\Tzx\Denied\Thor Computer Software\Giant's Revenge.tzx"),
            (2595, "Jet Set Willy II", r"E:\TZX Vault\Tzx\J\Jet Set Willy II.tzx"),
            (3420, "Night Gunner", r"E:\TZX Vault\Tzx\N\Night Gunner.tzx"),
            (3811, "Poli Diaz", r"E:\TZX Vault\Tzx\P\Poli Diaz Boxeo.tzx"),
            (4106, "Rescate en el Golfo", r"E:\TZX Vault\Tzx\R\Rescate En El Golfo - Part 1.tzx"),
            (5170, "TMHT Coin-Op", r"E:\TZX Vault\Tzx\T\Teenage Mutant Hero Turtles - The Coin-Op - Side 1.tzx"),
            (5317, "Tomahawk", r"E:\TZX Vault\Tzx\T\Tomahawk.tzx"),
            (5436, "TT Racer", r"E:\TZX Vault\Tzx\T\TT Racer.tzx"),
        ];
        let dir = resolve_default_code_sheets_dir();
        let store = CodeSheetsStore::open_or_install(&dir.to_string_lossy());
        for &(eid, name, path_str) in cases {
            if !Path::new(path_str).is_file() {
                eprintln!("SKIP {eid} {name}: missing file");
                continue;
            }
            let raw = fs::read(path_str).unwrap();
            let mut vm = Spectrum48k::new();
            let boot = vm.load_tzx_with_speed(
                Path::new(path_str).file_name().unwrap().to_str().unwrap(),
                path_str,
                &raw,
                None,
                crate::spectrum::LoadSpeedMode::Instaload,
                false,
                18_000,
            );
            let Ok(out) = boot else {
                eprintln!("BOOT ERR {eid} {name}: {:?}", boot.err());
                continue;
            };
            let entry = store
                .entries
                .iter()
                .find(|e| e.zxdb_id == eid)
                .expect("entry in manifest");
            eprintln!(
                "\n=== {eid} {name} | model={:?} blks={}/{} PC=0x{:04X} rich={} ===",
                out.model,
                out.blocks_consumed,
                out.total_blocks,
                vm.cpu.get_pc(),
                vm.screen_richness_score()
            );
            for bset in &entry.bypasses {
                eprintln!("  Bypass: {}", bset.label);
                for p in &bset.pokes {
                    let cur = vm.bus.read_pok_byte(p.bank, p.addr);
                    let ctx: Vec<String> = (-3i32..=5)
                        .map(|d| {
                            let a = (p.addr as i32 + d).clamp(0, 65535) as u16;
                            let b = vm.bus.read_pok_byte(p.bank, a);
                            if d == 0 {
                                format!("[{:02X}]", b)
                            } else {
                                format!("{:02X}", b)
                            }
                        })
                        .collect();
                    eprintln!(
                        "    @{}(0x{:04X}) bank={} cur=0x{:02X}({}) -> val=0x{:02X}({}) | around: {}",
                        p.addr,
                        p.addr,
                        p.bank,
                        cur,
                        cur,
                        p.value,
                        p.value,
                        ctx.join(" ")
                    );
                }
            }
        }
    }
}
