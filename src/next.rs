//! Safe Rust wrapper around the embedded `jorgegv/jnext` ZX Spectrum Next core
//! (`vendor/jnext`, compiled via `build.rs` + `ffi/next_bridge.cpp`), plus a
//! zero-dependency pure-Rust `.nex` header & embedded loading-screen extractor.

extern crate libz_sys;

use crate::rom::ROM_48K;
use crate::tzx::decode_scr_rgba;
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int};
use std::path::Path;

#[repr(C)]
struct RawNextVm {
    _private: [u8; 0],
}

extern "C" {
    fn next_vm_create() -> *mut RawNextVm;
    fn next_vm_destroy(vm: *mut RawNextVm);
    fn next_vm_load_nex_with_rom(
        vm: *mut RawNextVm,
        nex_path: *const c_char,
        root_dir: *const c_char,
        silent: c_int,
        rom48: *const u8,
        rom48_len: usize,
    ) -> c_int;
    fn next_vm_last_error(vm: *const RawNextVm) -> *const c_char;
    fn next_vm_run_frame(vm: *mut RawNextVm);
    fn next_vm_release_all_keys(vm: *mut RawNextVm);
    fn next_vm_set_matrix_key(vm: *mut RawNextVm, row: c_int, col: c_int, pressed: c_int);
    #[allow(dead_code)]
    fn next_vm_set_extended_key(vm: *mut RawNextVm, ext_id: c_int, pressed: c_int);
    fn next_vm_set_joy_left(vm: *mut RawNextVm, bits12: u16);
    fn next_vm_framebuffer(vm: *mut RawNextVm, out_w: *mut c_int, out_h: *mut c_int) -> *const u32;
    fn next_vm_read_audio_mono_f32(vm: *mut RawNextVm, out_pcm: *mut f32, max_samples: c_int) -> c_int;
    fn next_vm_clear_audio(vm: *mut RawNextVm);
    #[allow(dead_code)]
    fn next_vm_soft_reset(vm: *mut RawNextVm);
    fn next_vm_cpu_speed_code(vm: *const RawNextVm) -> u8;
}

/// Canonical `jnext` framebuffer dimensions (`640 x 256` ARGB8888; displayed vertically doubled
/// at `640 x 512` = 5:4 / CRT 4:3 so both 256x192, 320x256, and 640x256 modes are razor sharp).
pub const NEXT_FB_W: usize = 640;
pub const NEXT_FB_H: usize = 256;
#[allow(dead_code)]
pub const NEXT_DISP_X: usize = 64;
#[allow(dead_code)]
pub const NEXT_DISP_Y: usize = 32;
#[allow(dead_code)]
pub const NEXT_DISP_W: usize = 512;
#[allow(dead_code)]
pub const NEXT_DISP_H: usize = 192;

pub struct NextVm {
    ptr: *mut RawNextVm,
    pub rgba_frame: Vec<u8>,
    pub fb_w: usize,
    pub fb_h: usize,
    pub audio_frame: Vec<f32>,
    dc_prev_x: f32,
    dc_prev_y: f32,
    agc_gain: f32,
    pub frame_count: u64,
    pub loaded_path: String,
}

// Each NextVm owns an isolated jnext::Emulator instance; safe to move across threads.
unsafe impl Send for NextVm {}

impl Drop for NextVm {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe { next_vm_destroy(self.ptr) };
            self.ptr = std::ptr::null_mut();
        }
    }
}

impl NextVm {
    pub fn new() -> Self {
        let ptr = unsafe { next_vm_create() };
        assert!(!ptr.is_null(), "next_vm_create() returned null");
        Self {
            ptr,
            rgba_frame: vec![0u8; NEXT_FB_W * NEXT_FB_H * 4],
            fb_w: NEXT_FB_W,
            fb_h: NEXT_FB_H,
            audio_frame: Vec::with_capacity(2048),
            dc_prev_x: 0.0,
            dc_prev_y: 0.0,
            agc_gain: 48.0,
            frame_count: 0,
            loaded_path: String::new(),
        }
    }

    /// Loads a `.nex` file and automatically mounts its parent directory to jnext's esxDOS stub
    /// so multi-file Next games (streaming `.bin`/`.bmp`/`.dat` assets) run with zero user setup.
    pub fn load_nex(&mut self, nex_path: &Path, silent: bool) -> Result<(), String> {
        let nex_str = nex_path.to_string_lossy().to_string();
        let root_str = nex_path
            .parent()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();
        let c_nex = CString::new(nex_str.as_str()).map_err(|e| format!("Invalid path: {e}"))?;
        let c_root = CString::new(root_str.as_str()).map_err(|e| format!("Invalid root dir: {e}"))?;

        let ok = unsafe {
            next_vm_load_nex_with_rom(
                self.ptr,
                c_nex.as_ptr(),
                c_root.as_ptr(),
                if silent { 1 } else { 0 },
                ROM_48K.as_ptr(),
                ROM_48K.len(),
            )
        };
        if ok == 0 {
            let err = unsafe {
                let p = next_vm_last_error(self.ptr);
                if p.is_null() {
                    "Unknown jnext load error".to_string()
                } else {
                    CStr::from_ptr(p).to_string_lossy().into_owned()
                }
            };
            return Err(err);
        }
        self.loaded_path = nex_str;
        self.frame_count = 0;
        self.audio_frame.clear();
        self.dc_prev_x = 0.0;
        self.dc_prev_y = 0.0;
        self.agc_gain = 48.0;
        self.refresh_rgba();
        Ok(())
    }

    pub fn run_frame(&mut self, collect_audio: bool) {
        unsafe { next_vm_run_frame(self.ptr) };
        self.frame_count += 1;
        self.audio_frame.clear();
        if collect_audio {
            self.audio_frame.resize(2048, 0.0);
            let n = unsafe {
                next_vm_read_audio_mono_f32(
                    self.ptr,
                    self.audio_frame.as_mut_ptr(),
                    self.audio_frame.len() as c_int,
                )
            };
            self.audio_frame.truncate(n.max(0) as usize);
            // jnext's VHDL-accurate 13-bit mixer allocates full simultaneous headroom for
            // 3x TurboSound AY + 4x DAC + Beeper + Pi I2S, so individual Next games vary
            // widely in raw amplitude (e.g. single-AY games sit around 0.004 RMS vs 0.03 RMS
            // for 3x AY + DAC games, and ABC stereo-to-mono halves hard-panned channels).
            // AC-couple via a 1-pole DC blocker (~35 Hz), apply smooth adaptive makeup gain
            // targeting classic 48K/128K perceived loudness (~0.62 RMS), and soft-limit with
            // tanh so both quiet single-AY and loud TurboSound/DAC titles match 48K/128K
            // cleanly with zero clipping or silence pumping.
            let mut px = self.dc_prev_x;
            let mut py = self.dc_prev_y;
            let mut sq_sum = 0.0f64;
            let mut raw_peak = 0.0f32;
            for s in &mut self.audio_frame {
                let x = *s;
                let y = x - px + 0.995 * py;
                px = x;
                py = y;
                *s = y;
                sq_sum += (y as f64) * (y as f64);
                raw_peak = raw_peak.max(y.abs());
            }
            self.dc_prev_x = px;
            self.dc_prev_y = py;

            let prev_gain = self.agc_gain;
            let len = self.audio_frame.len();
            if len > 0 {
                let frame_rms = (sq_sum / len as f64).sqrt() as f32;
                if frame_rms > 0.00015 {
                    let rms_target_gain = 0.64 / frame_rms;
                    let peak_cap_gain = 3.2 / raw_peak.max(0.0005);
                    let desired = rms_target_gain.min(peak_cap_gain).clamp(24.0, 260.0);
                    let alpha = if desired < self.agc_gain { 0.25 } else { 0.14 };
                    self.agc_gain += alpha * (desired - self.agc_gain);
                }
                let new_gain = self.agc_gain;
                let inv_len = 1.0 / len as f32;
                const LIMIT: f32 = 1.18;
                for (i, s) in self.audio_frame.iter_mut().enumerate() {
                    let g = prev_gain + (new_gain - prev_gain) * (i as f32 * inv_len);
                    *s = LIMIT * ((*s * g) / LIMIT).tanh();
                }
            }
        }
        self.refresh_rgba();
    }

    pub fn clear_inputs(&mut self) {
        unsafe {
            next_vm_release_all_keys(self.ptr);
            next_vm_set_joy_left(self.ptr, 0);
        }
    }

    pub fn set_matrix_key(&mut self, row: usize, col: u8, pressed: bool) {
        unsafe {
            next_vm_set_matrix_key(self.ptr, row as c_int, col as c_int, if pressed { 1 } else { 0 });
        }
    }

    #[allow(dead_code)]
    pub fn set_extended_key(&mut self, ext_id: i32, pressed: bool) {
        unsafe {
            next_vm_set_extended_key(self.ptr, ext_id as c_int, if pressed { 1 } else { 0 });
        }
    }

    /// Drives Joy 0 (Kempston 1 / MD3 / MD6 on port 0x1F):
    /// bit 0=R, 1=L, 2=D, 3=U, 4=B(Fire1), 5=C(Fire2), 6=A, 7=START.
    pub fn set_joy_left(&mut self, bits12: u16) {
        unsafe { next_vm_set_joy_left(self.ptr, bits12) };
    }

    pub fn clear_audio(&mut self) {
        self.audio_frame.clear();
        self.dc_prev_x = 0.0;
        self.dc_prev_y = 0.0;
        unsafe { next_vm_clear_audio(self.ptr) };
    }

    #[allow(dead_code)]
    pub fn soft_reset(&mut self) {
        unsafe { next_vm_soft_reset(self.ptr) };
    }

    pub fn cpu_speed_label(&self) -> &'static str {
        match unsafe { next_vm_cpu_speed_code(self.ptr) } {
            1 => "7 MHz",
            2 => "14 MHz",
            3 => "28 MHz",
            _ => "3.5 MHz",
        }
    }

    pub fn refresh_rgba(&mut self) {
        let mut w: c_int = 0;
        let mut h: c_int = 0;
        let fb = unsafe { next_vm_framebuffer(self.ptr, &mut w, &mut h) };
        if fb.is_null() || w <= 0 || h <= 0 {
            return;
        }
        let wu = w as usize;
        let hu = h as usize;
        self.fb_w = wu;
        self.fb_h = hu;
        let total = wu * hu;
        if self.rgba_frame.len() != total * 4 {
            self.rgba_frame.resize(total * 4, 0);
        }
        let src = unsafe { std::slice::from_raw_parts(fb, total) };
        for (i, &argb) in src.iter().enumerate() {
            let dst = i * 4;
            self.rgba_frame[dst] = ((argb >> 16) & 0xFF) as u8;
            self.rgba_frame[dst + 1] = ((argb >> 8) & 0xFF) as u8;
            self.rgba_frame[dst + 2] = (argb & 0xFF) as u8;
            self.rgba_frame[dst + 3] = 0xFF;
        }
    }

    /// Captures a crisp `320 x 256` RGBA thumbnail (horizontally averaging 2:1 from `640 x 256`
    /// so Layer 2 320x256, 256x192, and 640x256 screens all look clean in the Library!).
    pub fn capture_screen_rgba(&self) -> (u32, u32, Vec<u8>) {
        if self.fb_w == 640 && self.fb_h == 256 && self.rgba_frame.len() == 640 * 256 * 4 {
            let out_w = 320usize;
            let out_h = 256usize;
            let mut out = vec![0u8; out_w * out_h * 4];
            for y in 0..out_h {
                for x in 0..out_w {
                    let s0 = (y * 640 + x * 2) * 4;
                    let s1 = s0 + 4;
                    let d = (y * out_w + x) * 4;
                    out[d] = ((self.rgba_frame[s0] as u16 + self.rgba_frame[s1] as u16) / 2) as u8;
                    out[d + 1] =
                        ((self.rgba_frame[s0 + 1] as u16 + self.rgba_frame[s1 + 1] as u16) / 2)
                            as u8;
                    out[d + 2] =
                        ((self.rgba_frame[s0 + 2] as u16 + self.rgba_frame[s1 + 2] as u16) / 2)
                            as u8;
                    out[d + 3] = 0xFF;
                }
            }
            return (out_w as u32, out_h as u32, out);
        }
        (self.fb_w as u32, self.fb_h as u32, self.rgba_frame.clone())
    }

    /// Heuristic visual richness score on the current Next framebuffer (detects non-blank artwork).
    pub fn screen_richness_score(&self) -> usize {
        if self.rgba_frame.len() < 4 {
            return 0;
        }
        let mut distinct = std::collections::HashSet::with_capacity(64);
        let mut non_black = 0usize;
        for px in self.rgba_frame.chunks_exact(4).step_by(17) {
            let rgb = ((px[0] as u32) << 16) | ((px[1] as u32) << 8) | (px[2] as u32);
            if rgb != 0 {
                non_black += 1;
            }
            if distinct.len() < 128 {
                distinct.insert(rgb & 0xE0E0E0);
            }
        }
        non_black / 4 + distinct.len() * 40
    }
}

/// Converts a 3-bit color channel (0..7) to 8-bit (0..255).
#[inline]
fn rgb3_to_8(v: u8) -> u8 {
    let v = v & 0x07;
    (v << 5) | (v << 2) | (v >> 1)
}

/// Default ZX Spectrum Next RRRGGGBB 8-bit palette.
fn default_next_palette() -> [[u8; 4]; 256] {
    let mut pal = [[0u8; 4]; 256];
    for i in 0..256usize {
        let r = ((i >> 5) & 0x07) as u8;
        let g = ((i >> 2) & 0x07) as u8;
        let b2 = (i & 0x03) as u8;
        let b = (b2 << 1) | ((b2 != 0) as u8);
        pal[i] = [rgb3_to_8(r), rgb3_to_8(g), rgb3_to_8(b), 0xFF];
    }
    pal
}

/// Decodes a 512-byte 9-bit `.nex` palette block (256 × 2 bytes: `RRRGGGBB`, `0000000B`).
fn decode_next_palette_512(bytes: &[u8]) -> [[u8; 4]; 256] {
    let mut pal = [[0u8; 4]; 256];
    for i in 0..256usize {
        let b0 = bytes[i * 2];
        let b1 = bytes[i * 2 + 1];
        let r = (b0 >> 5) & 0x07;
        let g = (b0 >> 2) & 0x07;
        let b = ((b0 & 0x03) << 1) | (b1 & 0x01);
        pal[i] = [rgb3_to_8(r), rgb3_to_8(g), rgb3_to_8(b), 0xFF];
    }
    pal
}

/// Fast, zero-emulation extraction of any loading screen embedded in a `.nex` file header!
/// Supports Layer 2 (256x192 & 320x256), ULA (6912), LoRes (128x96), and Timex HiCol.
pub fn extract_nex_loading_screen_rgba(raw: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    if raw.len() < 512 || &raw[0..4] != b"Next" {
        return None;
    }
    let flags1 = raw[10];
    let flags2 = raw[154]; // NEX V1.2+: bit0 = L2 320x256x8, bit1 = L2 640x256x4
    let has_l2_256 = (flags1 & 0x01) != 0;
    let has_ula = (flags1 & 0x02) != 0;
    let has_lores = (flags1 & 0x04) != 0;
    let has_hires = (flags1 & 0x08) != 0;
    let has_hicol = (flags1 & 0x10) != 0;
    let no_palette = (flags1 & 0x80) != 0;
    let has_l2_320 = (flags2 & 0x01) != 0;
    let has_l2_640 = (flags2 & 0x02) != 0;

    let has_any_paletted = has_l2_256 || has_lores || has_l2_320 || has_l2_640;
    let mut off = 512usize;
    let pal = if has_any_paletted && !no_palette && raw.len() >= off + 512 {
        let p = decode_next_palette_512(&raw[off..off + 512]);
        off += 512;
        p
    } else {
        default_next_palette()
    };

    if has_l2_256 && raw.len() >= off + 49_152 {
        let mut rgba = vec![0u8; 256 * 192 * 4];
        for (i, &idx) in raw[off..off + 49_152].iter().enumerate() {
            rgba[i * 4..i * 4 + 4].copy_from_slice(&pal[idx as usize]);
        }
        return Some((256, 192, rgba));
    }
    if has_ula && raw.len() >= off + 6912 {
        return Some((256, 192, decode_scr_rgba(&raw[off..off + 6912])));
    }
    if has_lores && raw.len() >= off + 12_288 {
        let mut rgba = vec![0u8; 256 * 192 * 4];
        let src = &raw[off..off + 12_288];
        for y in 0..96usize {
            for x in 0..128usize {
                let col = pal[src[y * 128 + x] as usize];
                for dy in 0..2 {
                    for dx in 0..2 {
                        let d = ((y * 2 + dy) * 256 + (x * 2 + dx)) * 4;
                        rgba[d..d + 4].copy_from_slice(&col);
                    }
                }
            }
        }
        return Some((256, 192, rgba));
    }
    if has_hires && raw.len() >= off + 12_288 {
        off += 12_288;
    }
    if has_hicol && raw.len() >= off + 12_288 {
        // Basic fallback: decode first 6144 pixels with default attrs
        let mut scr = [0u8; 6912];
        scr[0..6144].copy_from_slice(&raw[off..off + 6144]);
        for i in 0..768 {
            scr[6144 + i] = raw[off + 6144 + (i * 8).min(6143)];
        }
        return Some((256, 192, decode_scr_rgba(&scr)));
    }
    if has_l2_320 && raw.len() >= off + 81_920 {
        // 320x256x8bpp is stored column-major (320 columns of 256 pixels)!
        let mut rgba = vec![0u8; 320 * 256 * 4];
        let src = &raw[off..off + 81_920];
        for x in 0..320usize {
            for y in 0..256usize {
                let col = pal[src[x * 256 + y] as usize];
                let d = (y * 320 + x) * 4;
                rgba[d..d + 4].copy_from_slice(&col);
            }
        }
        return Some((320, 256, rgba));
    }
    if has_l2_640 && raw.len() >= off + 81_920 {
        // 640x256x4bpp column-major (2 pixels per byte), downsampled 2:1 horizontally to 320x256
        let mut rgba = vec![0u8; 320 * 256 * 4];
        let src = &raw[off..off + 81_920];
        for x in 0..320usize {
            for y in 0..256usize {
                let byte = src[x * 256 + y];
                let c0 = pal[(byte >> 4) as usize];
                let c1 = pal[(byte & 0x0F) as usize];
                let d = (y * 320 + x) * 4;
                rgba[d] = ((c0[0] as u16 + c1[0] as u16) / 2) as u8;
                rgba[d + 1] = ((c0[1] as u16 + c1[1] as u16) / 2) as u8;
                rgba[d + 2] = ((c0[2] as u16 + c1[2] as u16) / 2) as u8;
                rgba[d + 3] = 0xFF;
            }
        }
        return Some((320, 256, rgba));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_synthetic_nex_layer2_256x192_screen() {
        let mut raw = vec![0u8; 512 + 512 + 49_152];
        raw[0..4].copy_from_slice(b"Next");
        raw[10] = 0x01; // Layer 2 256x192 + 512-byte 9-bit palette
        // Palette entry 1 = bright red (R=7, G=0, B=0) => 0b111_000_00 = 0xE0, b1 = 0x00
        raw[512 + 2] = 0xE0;
        raw[512 + 3] = 0x00;
        // First pixel uses index 1
        raw[1024] = 1;
        let (w, h, rgba) = extract_nex_loading_screen_rgba(&raw).expect("L2 256x192 screen");
        assert_eq!((w, h), (256, 192));
        assert_eq!(rgba.len(), 256 * 192 * 4);
        assert_eq!(&rgba[0..4], &[255, 0, 0, 255]);
    }

    #[test]
    fn headless_jnext_boots_real_nex_games_when_present() {
        let candidates = [
            r"E:\TZX Vault\Next\CycloNEXT.nex",
            r"E:\TZX Vault\Next\BombJack\BombJack.nex",
            r"C:\Users\asten\Downloads\ZX Spectrum Next\Aliens_Neoplasma_1_3\ZX Spectrum Next\AlienNeoplasma_EN.nex",
        ];
        let mut tested = 0usize;
        for path_str in &candidates {
            let p = Path::new(path_str);
            if !p.is_file() {
                continue;
            }
            let mut vm = NextVm::new();
            vm.load_nex(p, false)
                .unwrap_or_else(|e| panic!("Failed to load {}: {}", p.display(), e));
            let mut audio_samples = 0usize;
            let mut max_score = 0usize;
            let mut min_s = f32::MAX;
            let mut max_s = f32::MIN;
            let mut sum_abs_diff = 0.0f64;
            let mut prev_s = 0.0f32;
            for f in 1..=260 {
                if f == 50 {
                    vm.set_matrix_key(7, 0, true); // Space
                } else if f == 58 {
                    vm.clear_inputs();
                } else if f == 120 {
                    vm.set_matrix_key(4, 0, true); // '0' (BombJack 0-START)
                    vm.set_matrix_key(6, 0, true); // Enter
                } else if f == 128 {
                    vm.clear_inputs();
                } else if f == 180 {
                    vm.set_matrix_key(3, 0, true); // '1'
                    vm.set_joy_left(0x10);         // Fire
                } else if f == 188 {
                    vm.clear_inputs();
                }
                vm.run_frame(true);
                audio_samples += vm.audio_frame.len();
                for &s in &vm.audio_frame {
                    if s < min_s { min_s = s; }
                    if s > max_s { max_s = s; }
                    sum_abs_diff += (s - prev_s).abs() as f64;
                    prev_s = s;
                }
                if matches!(f, 30 | 60 | 120 | 160 | 220) {
                    max_score = max_score.max(vm.screen_richness_score());
                }
            }
            let (cw, ch, cap) = vm.capture_screen_rgba();
            assert_eq!(cap.len(), (cw * ch * 4) as usize);
            assert!(
                max_score > 100,
                "{} rendered blank screen (max_score={})",
                p.display(),
                max_score
            );
            assert!(
                audio_samples > 0 && (max_s - min_s) > 0.25 && sum_abs_diff > 1.0,
                "{} produced silent audio (min={:.4}, max={:.4})",
                p.display(),
                min_s,
                max_s
            );
            tested += 1;
        }
        assert!(tested > 0, "Expected at least one local .nex game to test");
    }

    #[test]
    #[ignore]
    fn measure_next_vs_classic_audio_loudness() {
        use crate::games::GAMES;
        use crate::spectrum::{LoadSpeedMode, MachineModel, Spectrum48k};

        // 1. Measure classic 48K beeper (Jetpac laser + flight, if present in local vault)
        if let Ok(raw) = std::fs::read(r"E:\TZX Vault\Tzx\Denied\Ultimate\Jetpac.tzx") {
            let mut vm = Spectrum48k::new();
            let _ = vm.load_tzx_with_speed("Jetpac.tzx", "", &raw, Some(MachineModel::Spectrum48k), LoadSpeedMode::Instaload, false, 20_000);
            for _ in 0..35 { vm.run_frame(); }
            vm.bus.press_key(3, 4); // '5' start
            for _ in 0..10 { vm.run_frame(); }
            vm.bus.clear_inputs();
            for _ in 0..90 { vm.run_frame(); }
            vm.bus.press_key(GAMES[0].keys.fire.0, GAMES[0].keys.fire.1);
            let mut sq = 0.0f64;
            let mut pk = 0.0f32;
            let mut cnt = 0usize;
            for _ in 0..80 {
                vm.run_frame();
                for &s in &vm.audio_frame {
                    sq += (s as f64) * (s as f64);
                    pk = pk.max(s.abs());
                    cnt += 1;
                }
            }
            eprintln!("CLASSIC 48K Jetpac SFX  : samples/f={:.1} RMS={:.4} peak={:.4}", cnt as f64 / 80.0, (sq / cnt.max(1) as f64).sqrt(), pk);
        }

        // 2. Measure classic 128K AY music (Robocop or 2088 or JSW title music)
        for (lbl, p, m) in [
            ("CLASSIC 48K JSW title", r"E:\TZX Vault\Tzx\J\Jet Set Willy (R D Foord Software).tzx", MachineModel::Spectrum48k),
            ("CLASSIC 128K Robocop", r"E:\TZX Vault\Tzx\R\Robocop.tzx", MachineModel::Spectrum128k),
            ("CLASSIC 128K 2088", r"E:\TZX Vault\Tzx\0..9\2088 - 128k (Summit).tzx", MachineModel::Spectrum128k),
        ] {
            if !Path::new(p).is_file() { continue; }
            let raw = std::fs::read(p).unwrap();
            let mut vm = Spectrum48k::new();
            if vm.load_tzx_with_speed(p, p, &raw, Some(m), LoadSpeedMode::Instaload, false, 18_000).is_ok() {
                let mut sq = 0.0f64;
                let mut pk = 0.0f32;
                let mut cnt = 0usize;
                for _ in 0..150 {
                    vm.run_frame();
                    for &s in &vm.audio_frame {
                        sq += (s as f64) * (s as f64);
                        pk = pk.max(s.abs());
                        cnt += 1;
                    }
                }
                eprintln!("{lbl:24}: samples/f={:.1} RMS={:.4} peak={:.4}", cnt as f64 / 150.0, (sq / cnt.max(1) as f64).sqrt(), pk);
            }
        }

        // 3. Measure all 4 real Next .nex games (both raw jnext & post-gain!)
        for p in [
            r"E:\TZX Vault\Next\abu-simbel-next-edition.nex",
            r"E:\TZX Vault\Next\CycloNEXT.nex",
            r"E:\TZX Vault\Next\PITFALL2-NEXT-RC1-CANDIDATE.NEX",
            r"E:\TZX Vault\Next\BombJack\BombJack.nex",
        ] {
            if !Path::new(p).is_file() { continue; }
            let mut vm = NextVm::new();
            vm.load_nex(Path::new(p), false).unwrap();
            let mut sq = 0.0f64;
            let mut pk = 0.0f32;
            let mut cnt = 0usize;
            let mut active_frames = 0usize;
            let mut active_sq = 0.0f64;
            let mut active_cnt = 0usize;
            for f in 1..=250 {
                if f == 40 { vm.set_matrix_key(7, 0, true); vm.set_joy_left(0x10); }
                else if f == 46 { vm.clear_inputs(); }
                else if f == 100 { vm.set_matrix_key(4, 0, true); vm.set_matrix_key(6, 0, true); vm.set_matrix_key(3, 0, true); }
                else if f == 106 { vm.clear_inputs(); }
                else if f == 160 { vm.set_joy_left(0x01); vm.set_matrix_key(5, 0, true); }
                else if f == 185 { vm.clear_inputs(); }
                vm.run_frame(true);
                let mut f_pk = 0.0f32;
                let mut f_sq = 0.0f64;
                for &s in &vm.audio_frame {
                    f_sq += (s as f64) * (s as f64);
                    f_pk = f_pk.max(s.abs());
                    cnt += 1;
                }
                sq += f_sq;
                pk = pk.max(f_pk);
                if f_pk > 0.02 {
                    active_frames += 1;
                    active_sq += f_sq;
                    active_cnt += vm.audio_frame.len();
                }
            }
            let name = Path::new(p).file_name().unwrap().to_str().unwrap();
            eprintln!(
                "NEXT {:20}: samples/f={:.1} allRMS={:.4} activeRMS={:.4} ({active_frames}/250f) peak={:.4}",
                &name[..name.len().min(20)],
                cnt as f64 / 250.0,
                (sq / cnt.max(1) as f64).sqrt(),
                (active_sq / active_cnt.max(1) as f64).sqrt(),
                pk
            );
        }
    }
}
