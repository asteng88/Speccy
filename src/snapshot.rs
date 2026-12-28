//! ZX Spectrum snapshot parsers for `.SNA` (48K & 128K), `.Z80` (v1, v2, v3), and `.SZX` (ZX-State).
//!
//! Produces a unified `LoadedSnapshot` that restores CPU registers, RAM banks, 128K paging (`0x7FFD`),
//! Timex TC2048 SCLD mode (`0xFF`), border color, and AY-3-8912 PSG state directly into `Spectrum48k`.

use crate::spectrum::MachineModel;
use crate::tzx::decode_scr_rgba;
use flate2::read::ZlibDecoder;
use std::io::Read;

/// Media file kind recognized by Speccy's 48K / 128K / TC2048 / Next loader pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaFormat {
    // Tapes
    Tzx,
    Tap,
    Pzx,
    Csw,
    Blk,
    // Snapshots
    Z80,
    Sna,
    Szx,
    Slt,
    Sp,
    // Interface 2 ROM cartridges
    Rom,
    // Disks & Microdrive / Wafadrive
    Dsk,
    Mgt,
    Img,
    Mdr,
    Trd,
    Scl,
    Opd,
    Wdr,
    // ZX Spectrum Next
    Nex,
    // Container archive
    Zip,
}

impl MediaFormat {
    pub fn from_file_name(file_name: &str) -> Option<Self> {
        let lower = file_name.to_ascii_lowercase();
        if lower.ends_with(".tzx") {
            Some(Self::Tzx)
        } else if lower.ends_with(".tap") {
            Some(Self::Tap)
        } else if lower.ends_with(".pzx") {
            Some(Self::Pzx)
        } else if lower.ends_with(".csw") {
            Some(Self::Csw)
        } else if lower.ends_with(".blk") {
            Some(Self::Blk)
        } else if lower.ends_with(".z80") {
            Some(Self::Z80)
        } else if lower.ends_with(".sna") || lower.ends_with(".snx") {
            Some(Self::Sna)
        } else if lower.ends_with(".szx") {
            Some(Self::Szx)
        } else if lower.ends_with(".slt") {
            Some(Self::Slt)
        } else if lower.ends_with(".sp") {
            Some(Self::Sp)
        } else if lower.ends_with(".rom") || lower.ends_with(".if2") {
            Some(Self::Rom)
        } else if lower.ends_with(".dsk") {
            Some(Self::Dsk)
        } else if lower.ends_with(".mgt") {
            Some(Self::Mgt)
        } else if lower.ends_with(".img") {
            Some(Self::Img)
        } else if lower.ends_with(".mdr") {
            Some(Self::Mdr)
        } else if lower.ends_with(".trd") {
            Some(Self::Trd)
        } else if lower.ends_with(".scl") {
            Some(Self::Scl)
        } else if lower.ends_with(".opd") || lower.ends_with(".opu") {
            Some(Self::Opd)
        } else if lower.ends_with(".wdr") {
            Some(Self::Wdr)
        } else if lower.ends_with(".nex") {
            Some(Self::Nex)
        } else if lower.ends_with(".zip") {
            Some(Self::Zip)
        } else {
            None
        }
    }

    pub fn is_snapshot(self) -> bool {
        matches!(self, Self::Z80 | Self::Sna | Self::Szx | Self::Slt | Self::Sp)
    }

    #[allow(dead_code)]
    pub fn is_tape(self) -> bool {
        matches!(self, Self::Tzx | Self::Tap | Self::Pzx | Self::Csw | Self::Blk)
    }

    pub fn is_cartridge(self) -> bool {
        matches!(self, Self::Rom)
    }

    /// Priority used when picking the best playable file inside a `.zip` archive (lower is preferred).
    pub fn priority(self) -> u8 {
        match self {
            Self::Nex => 0,
            Self::Tzx => 1,
            Self::Tap | Self::Blk => 2,
            Self::Pzx => 3,
            Self::Szx => 4,
            Self::Z80 | Self::Slt => 5,
            Self::Sna => 6,
            Self::Rom => 7,
            Self::Dsk => 8,
            Self::Mgt | Self::Img => 9,
            Self::Trd | Self::Scl => 10,
            Self::Mdr => 11,
            Self::Opd => 12,
            Self::Csw => 13,
            Self::Sp => 14,
            Self::Wdr => 15,
            Self::Zip => 99,
        }
    }

    pub fn badge(self) -> &'static str {
        match self {
            Self::Tzx => "TZX",
            Self::Tap => "TAP",
            Self::Pzx => "PZX",
            Self::Csw => "CSW",
            Self::Blk => "BLK",
            Self::Z80 => "Z80",
            Self::Sna => "SNA",
            Self::Szx => "SZX",
            Self::Slt => "SLT",
            Self::Sp => "SP",
            Self::Rom => "ROM",
            Self::Dsk => "+3 DSK",
            Self::Mgt => "+D MGT",
            Self::Img => "+D IMG",
            Self::Mdr => "MDR",
            Self::Trd => "TRD",
            Self::Scl => "SCL",
            Self::Opd => "OPD",
            Self::Wdr => "WDR",
            Self::Nex => "NEX",
            Self::Zip => "ZIP",
        }
    }
}

/// Decoded machine state from a `.SNA`, `.Z80`, or `.SZX` snapshot file.
#[derive(Debug, Clone)]
pub struct LoadedSnapshot {
    pub model: MachineModel,
    pub af: u16,
    pub bc: u16,
    pub de: u16,
    pub hl: u16,
    pub af_alt: u16,
    pub bc_alt: u16,
    pub de_alt: u16,
    pub hl_alt: u16,
    pub ix: u16,
    pub iy: u16,
    pub sp: u16,
    pub pc: u16,
    pub i: u8,
    pub r: u8,
    pub im: u8,
    pub iff1: bool,
    pub iff2: bool,
    pub halted: bool,
    pub border: u8,
    pub port_7ffd: u8,
    pub port_ff: u8,
    pub ram_banks: [[u8; 16384]; 8],
    pub ay_selected: u8,
    pub ay_regs: Option<[u8; 16]>,
}

impl Default for LoadedSnapshot {
    fn default() -> Self {
        Self {
            model: MachineModel::Spectrum48k,
            af: 0,
            bc: 0,
            de: 0,
            hl: 0,
            af_alt: 0,
            bc_alt: 0,
            de_alt: 0,
            hl_alt: 0,
            ix: 0,
            iy: 0,
            sp: 0xFFFF,
            pc: 0,
            i: 0x3F,
            r: 0,
            im: 1,
            iff1: true,
            iff2: true,
            halted: false,
            border: 7,
            port_7ffd: 0,
            port_ff: 0,
            ram_banks: [[0u8; 16384]; 8],
            ay_selected: 0,
            ay_regs: None,
        }
    }
}

#[inline]
fn le_u16(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}

#[inline]
fn le_u32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

/// Dispatches snapshot parsing by filename extension or magic bytes (`ZXST` for `.SZX`).
pub fn parse_snapshot(file_name: &str, raw: &[u8]) -> Result<LoadedSnapshot, String> {
    if raw.len() >= 8 && &raw[0..4] == b"ZXST" {
        return parse_szx(raw);
    }
    if raw.len() >= 38 + 49_152 && &raw[0..2] == b"SP" {
        return crate::formats::parse_sp(raw);
    }
    match MediaFormat::from_file_name(file_name) {
        Some(MediaFormat::Sna) => parse_sna(raw),
        Some(MediaFormat::Z80) => parse_z80(raw),
        Some(MediaFormat::Slt) => crate::formats::parse_slt(raw),
        Some(MediaFormat::Sp) => crate::formats::parse_sp(raw),
        Some(MediaFormat::Szx) => parse_szx(raw),
        _ => Err(format!("Unsupported snapshot format: {}", file_name)),
    }
}

/// Fast instant screen extraction from a `.SNA`, `.Z80`, or `.SZX` snapshot (no emulation needed!).
pub fn extract_snapshot_screen_rgba(file_name: &str, raw: &[u8]) -> Option<Vec<u8>> {
    let snap = parse_snapshot(file_name, raw).ok()?;
    let screen_bank = if snap.model == MachineModel::Spectrum128k && (snap.port_7ffd & 0x08) != 0 {
        7
    } else {
        5
    };
    let bank = &snap.ram_banks[screen_bank];
    if snap.model == MachineModel::TimexTc2048 {
        match snap.port_ff & 0x07 {
            1 => return Some(decode_scr_rgba(&bank[0x2000..0x3B00])),
            2 => return Some(decode_timex_hicolour_rgba(bank)),
            6 => return Some(decode_timex_hires_256_rgba(bank, (snap.port_ff >> 3) & 0x07)),
            _ => {}
        }
    }
    Some(decode_scr_rgba(&bank[0..6912]))
}

/// Decodes a Timex TC2048 Hi-Colour (8×1 attributes) screen from bank 5 into 256×192 RGBA8.
pub fn decode_timex_hicolour_rgba(bank5: &[u8; 16384]) -> Vec<u8> {
    use crate::tzx::ZX_PALETTE;
    let mut rgba = vec![0u8; 256 * 192 * 4];
    for y in 0..192usize {
        let third = (y >> 6) & 3;
        let line_in_char = y & 7;
        let char_row = (y >> 3) & 7;
        let row_off = (third << 11) | (line_in_char << 8) | (char_row << 5);
        for col in 0..32usize {
            let bits = bank5[row_off + col];
            let attr = bank5[0x2000 + row_off + col];
            let bright = if (attr & 0x40) != 0 { 8 } else { 0 };
            let ink = ZX_PALETTE[(attr & 0x07) as usize + bright];
            let paper = ZX_PALETTE[((attr >> 3) & 0x07) as usize + bright];
            for bit in 0..8usize {
                let px = if (bits & (0x80 >> bit)) != 0 { ink } else { paper };
                let dst = (y * 256 + col * 8 + bit) * 4;
                rgba[dst..dst + 4].copy_from_slice(&px);
            }
        }
    }
    rgba
}

/// Decodes a Timex TC2048 512×192 Hi-Res screen downsampled 2:1 horizontally to 256×192 RGBA8 for thumbnails.
pub fn decode_timex_hires_256_rgba(bank5: &[u8; 16384], color_code: u8) -> Vec<u8> {
    use crate::tzx::ZX_PALETTE;
    let code = (color_code & 0x07) as usize;
    let ink = ZX_PALETTE[code + 8];
    let paper = ZX_PALETTE[(7 - code) + 8];
    let mut rgba = vec![0u8; 256 * 192 * 4];
    for y in 0..192usize {
        let third = (y >> 6) & 3;
        let line_in_char = y & 7;
        let char_row = (y >> 3) & 7;
        let row_off = (third << 11) | (line_in_char << 8) | (char_row << 5);
        for col in 0..32usize {
            let even = bank5[row_off + col];
            let odd = bank5[0x2000 + row_off + col];
            for pair in 0..4usize {
                let p0 = if (even & (0x80 >> (pair * 2))) != 0 { ink } else { paper };
                let p1 = if (even & (0x40 >> (pair * 2))) != 0 { ink } else { paper };
                let dst = (y * 256 + col * 8 + pair) * 4;
                for c in 0..3 {
                    rgba[dst + c] = ((p0[c] as u16 + p1[c] as u16) / 2) as u8;
                }
                rgba[dst + 3] = 0xFF;
            }
            for pair in 0..4usize {
                let p0 = if (odd & (0x80 >> (pair * 2))) != 0 { ink } else { paper };
                let p1 = if (odd & (0x40 >> (pair * 2))) != 0 { ink } else { paper };
                let dst = (y * 256 + col * 8 + 4 + pair) * 4;
                for c in 0..3 {
                    rgba[dst + c] = ((p0[c] as u16 + p1[c] as u16) / 2) as u8;
                }
                rgba[dst + 3] = 0xFF;
            }
        }
    }
    rgba
}

/// Parses a 48K (49,179 bytes) or 128K (131,103 / 147,487 bytes) `.SNA` snapshot.
pub fn parse_sna(raw: &[u8]) -> Result<LoadedSnapshot, String> {
    if raw.len() < 49_179 {
        return Err(format!(
            "SNA snapshot too short: {} bytes (expected at least 49179)",
            raw.len()
        ));
    }

    let mut snap = LoadedSnapshot::default();
    snap.i = raw[0];
    snap.hl_alt = le_u16(raw, 1);
    snap.de_alt = le_u16(raw, 3);
    snap.bc_alt = le_u16(raw, 5);
    snap.af_alt = le_u16(raw, 7);
    snap.hl = le_u16(raw, 9);
    snap.de = le_u16(raw, 11);
    snap.bc = le_u16(raw, 13);
    snap.iy = le_u16(raw, 15);
    snap.ix = le_u16(raw, 17);
    let iff2 = (raw[19] & 0x04) != 0;
    snap.iff2 = iff2;
    snap.iff1 = iff2;
    snap.r = raw[20];
    snap.af = le_u16(raw, 21);
    snap.sp = le_u16(raw, 23);
    snap.im = (raw[25] & 0x03).min(2);
    snap.border = raw[26] & 0x07;

    let is_128k = raw.len() >= 131_103;
    if is_128k {
        snap.model = MachineModel::Spectrum128k;
        snap.pc = le_u16(raw, 49_179);
        snap.port_7ffd = raw[49_181];
        let ram_page = (snap.port_7ffd & 0x07) as usize;

        snap.ram_banks[5].copy_from_slice(&raw[27..27 + 16384]);
        snap.ram_banks[2].copy_from_slice(&raw[27 + 16384..27 + 32768]);
        snap.ram_banks[ram_page].copy_from_slice(&raw[27 + 32768..27 + 49152]);

        let mut pos = 49_183usize;
        for bank in 0..8usize {
            if bank == 5 || bank == 2 || bank == ram_page {
                continue;
            }
            if pos + 16384 > raw.len() {
                break;
            }
            snap.ram_banks[bank].copy_from_slice(&raw[pos..pos + 16384]);
            pos += 16384;
        }
    } else {
        snap.model = MachineModel::Spectrum48k;
        snap.ram_banks[5].copy_from_slice(&raw[27..27 + 16384]);
        snap.ram_banks[2].copy_from_slice(&raw[27 + 16384..27 + 32768]);
        snap.ram_banks[0].copy_from_slice(&raw[27 + 32768..27 + 49152]);

        // 48K SNA stores PC on the stack (restored via RETN): pop PC from (SP) and SP += 2
        let read_48k = |banks: &[[u8; 16384]; 8], addr: u16| -> u8 {
            match addr {
                0x4000..=0x7FFF => banks[5][(addr - 0x4000) as usize],
                0x8000..=0xBFFF => banks[2][(addr - 0x8000) as usize],
                0xC000..=0xFFFF => banks[0][(addr - 0xC000) as usize],
                _ => 0,
            }
        };
        let lo = read_48k(&snap.ram_banks, snap.sp);
        let hi = read_48k(&snap.ram_banks, snap.sp.wrapping_add(1));
        snap.pc = u16::from_le_bytes([lo, hi]);
        snap.sp = snap.sp.wrapping_add(2);
    }

    Ok(snap)
}

/// Decompresses `.Z80` RLE stream (`0xED 0xED <count> <value>`) into `out`.
fn decompress_z80_rle(src: &[u8], expected_len: usize, has_v1_marker: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(expected_len);
    let mut i = 0usize;
    while i < src.len() && out.len() < expected_len {
        if has_v1_marker
            && i + 4 <= src.len()
            && src[i] == 0x00
            && src[i + 1] == 0xED
            && src[i + 2] == 0xED
            && src[i + 3] == 0x00
        {
            break;
        }
        if i + 3 < src.len() && src[i] == 0xED && src[i + 1] == 0xED {
            let count = src[i + 2] as usize;
            let val = src[i + 3];
            let rem = expected_len.saturating_sub(out.len());
            for _ in 0..count.min(rem) {
                out.push(val);
            }
            i += 4;
        } else {
            out.push(src[i]);
            i += 1;
        }
    }
    if out.len() < expected_len {
        out.resize(expected_len, 0);
    }
    out
}

/// Parses a v1, v2, or v3 `.Z80` snapshot (48K, 128K, and Timex TC2048).
pub fn parse_z80(raw: &[u8]) -> Result<LoadedSnapshot, String> {
    if raw.len() < 30 {
        return Err(format!("Z80 snapshot too short: {} bytes", raw.len()));
    }

    let mut snap = LoadedSnapshot::default();
    let a = raw[0];
    let f = raw[1];
    snap.af = ((a as u16) << 8) | (f as u16);
    snap.bc = le_u16(raw, 2);
    snap.hl = le_u16(raw, 4);
    let pc_v1 = le_u16(raw, 6);
    snap.sp = le_u16(raw, 8);
    snap.i = raw[10];
    let flags1 = if raw[12] == 0xFF { 1 } else { raw[12] };
    snap.r = (raw[11] & 0x7F) | ((flags1 & 0x01) << 7);
    snap.border = (flags1 >> 1) & 0x07;
    let v1_compressed = (flags1 & 0x20) != 0;

    snap.de = le_u16(raw, 13);
    snap.bc_alt = le_u16(raw, 15);
    snap.de_alt = le_u16(raw, 17);
    snap.hl_alt = le_u16(raw, 19);
    let a_alt = raw[21];
    let f_alt = raw[22];
    snap.af_alt = ((a_alt as u16) << 8) | (f_alt as u16);
    snap.iy = le_u16(raw, 23);
    snap.ix = le_u16(raw, 25);
    snap.iff1 = raw[27] != 0;
    snap.iff2 = raw[28] != 0;
    snap.im = (raw[29] & 0x03).min(2);

    if pc_v1 != 0 {
        // Version 1 (48K)
        snap.model = MachineModel::Spectrum48k;
        snap.pc = pc_v1;
        let ram = if v1_compressed {
            decompress_z80_rle(&raw[30..], 49_152, true)
        } else {
            let mut buf = vec![0u8; 49_152];
            let avail = raw.len().saturating_sub(30).min(49_152);
            buf[..avail].copy_from_slice(&raw[30..30 + avail]);
            buf
        };
        snap.ram_banks[5].copy_from_slice(&ram[0..16384]);
        snap.ram_banks[2].copy_from_slice(&ram[16384..32768]);
        snap.ram_banks[0].copy_from_slice(&ram[32768..49152]);
        return Ok(snap);
    }

    // Version 2 or Version 3
    if raw.len() < 34 {
        return Err("Truncated Z80 v2/v3 header".to_string());
    }
    let ext_len = le_u16(raw, 30) as usize;
    if raw.len() < 32 + ext_len || ext_len < 23 {
        return Err(format!("Invalid Z80 extended header length: {}", ext_len));
    }
    let is_v2 = ext_len == 23;
    snap.pc = le_u16(raw, 32);
    let hw_mode = raw[34];
    let hw_flags = if ext_len >= 6 { raw[37] } else { 0 };
    let modify_hw = (hw_flags & 0x80) != 0;

    snap.model = if is_v2 {
        match hw_mode {
            0 | 1 => MachineModel::Spectrum48k,
            3 | 4 => {
                if modify_hw {
                    MachineModel::Spectrum48k
                } else {
                    MachineModel::Spectrum128k
                }
            }
            7 | 8 => MachineModel::TimexTc2048,
            _ => MachineModel::Spectrum48k,
        }
    } else {
        match hw_mode {
            0 | 1 | 3 => MachineModel::Spectrum48k,
            4 | 5 | 6 | 9 | 12 | 13 => {
                if hw_mode == 4 && modify_hw {
                    MachineModel::Spectrum48k
                } else {
                    MachineModel::Spectrum128k
                }
            }
            14 | 15 => MachineModel::TimexTc2048,
            _ => MachineModel::Spectrum48k,
        }
    };

    if snap.model == MachineModel::Spectrum128k {
        snap.port_7ffd = raw[35];
    }
    if snap.model == MachineModel::TimexTc2048 && ext_len >= 5 {
        // In Z80 v3 for TC2048, byte 36 holds last OUT to port 0xFF (SCLD video mode)
        snap.port_ff = raw[36];
    }
    if ext_len >= 23 {
        snap.ay_selected = raw[38] & 0x0F;
        let mut regs = [0u8; 16];
        regs.copy_from_slice(&raw[39..55]);
        if snap.model == MachineModel::Spectrum128k || (hw_flags & 0x04) != 0 {
            snap.ay_regs = Some(regs);
        }
    }

    // Parse paged memory blocks
    let mut pos = 32 + ext_len;
    let is_128k = snap.model == MachineModel::Spectrum128k;
    while pos + 3 <= raw.len() {
        let blk_len = le_u16(raw, pos) as usize;
        let page = raw[pos + 2];
        pos += 3;

        let page_data = if blk_len == 0xFFFF {
            if pos + 16384 > raw.len() {
                break;
            }
            let d = raw[pos..pos + 16384].to_vec();
            pos += 16384;
            d
        } else {
            if pos + blk_len > raw.len() {
                break;
            }
            let d = decompress_z80_rle(&raw[pos..pos + blk_len], 16384, false);
            pos += blk_len;
            d
        };

        let target_bank = if is_128k {
            if (3..=10).contains(&page) {
                Some((page - 3) as usize)
            } else {
                None
            }
        } else {
            match page {
                4 => Some(2), // 0x8000..0xBFFF
                5 => Some(0), // 0xC000..0xFFFF
                8 => Some(5), // 0x4000..0x7FFF
                _ => None,
            }
        };

        if let Some(bank) = target_bank {
            snap.ram_banks[bank].copy_from_slice(&page_data[..16384]);
        }
    }

    Ok(snap)
}

/// Parses a `.SZX` (ZX-State) snapshot including `Z80R`, `SPCR`, `RAMP` (raw & zlib), `AY`, and `SCLD` chunks.
pub fn parse_szx(raw: &[u8]) -> Result<LoadedSnapshot, String> {
    if raw.len() < 8 || &raw[0..4] != b"ZXST" {
        return Err("Invalid SZX magic header (expected ZXST)".to_string());
    }
    let machine_id = raw[6];
    let mut snap = LoadedSnapshot::default();
    snap.model = match machine_id {
        0 | 1 => MachineModel::Spectrum48k,
        2 | 3 | 4 | 5 | 6 | 7 | 12 | 13 => MachineModel::Spectrum128k,
        8 | 9 | 11 => MachineModel::TimexTc2048,
        _ => MachineModel::Spectrum48k,
    };

    let mut pos = 8usize;
    let mut saw_z80r = false;
    while pos + 8 <= raw.len() {
        let id = &raw[pos..pos + 4];
        let size = le_u32(raw, pos + 4) as usize;
        pos += 8;
        if pos + size > raw.len() {
            break;
        }
        let chunk = &raw[pos..pos + size];
        pos += size;

        match id {
            b"Z80R" if chunk.len() >= 31 => {
                saw_z80r = true;
                snap.af = le_u16(chunk, 0);
                snap.bc = le_u16(chunk, 2);
                snap.de = le_u16(chunk, 4);
                snap.hl = le_u16(chunk, 6);
                snap.af_alt = le_u16(chunk, 8);
                snap.bc_alt = le_u16(chunk, 10);
                snap.de_alt = le_u16(chunk, 12);
                snap.hl_alt = le_u16(chunk, 14);
                snap.ix = le_u16(chunk, 16);
                snap.iy = le_u16(chunk, 18);
                snap.sp = le_u16(chunk, 20);
                snap.pc = le_u16(chunk, 22);
                snap.i = chunk[24];
                snap.r = chunk[25];
                snap.iff1 = chunk[26] != 0;
                snap.iff2 = chunk[27] != 0;
                snap.im = (chunk[28] & 0x03).min(2);
                if chunk.len() >= 35 {
                    snap.halted = (chunk[34] & 0x02) != 0;
                }
            }
            b"SPCR" if chunk.len() >= 2 => {
                snap.border = chunk[0] & 0x07;
                snap.port_7ffd = chunk[1];
            }
            b"RAMP" if chunk.len() >= 3 => {
                let flags = le_u16(chunk, 0);
                let page_no = chunk[2] as usize;
                let payload = &chunk[3..];
                if page_no < 8 {
                    let compressed = (flags & 0x01) != 0;
                    if compressed {
                        let mut decoder = ZlibDecoder::new(payload);
                        let mut inflated = Vec::with_capacity(16384);
                        if decoder.read_to_end(&mut inflated).is_ok() {
                            let n = inflated.len().min(16384);
                            snap.ram_banks[page_no][..n].copy_from_slice(&inflated[..n]);
                        }
                    } else {
                        let n = payload.len().min(16384);
                        snap.ram_banks[page_no][..n].copy_from_slice(&payload[..n]);
                    }
                }
            }
            b"AY\0\0" if chunk.len() >= 18 => {
                snap.ay_selected = chunk[1] & 0x0F;
                let mut regs = [0u8; 16];
                regs.copy_from_slice(&chunk[2..18]);
                snap.ay_regs = Some(regs);
            }
            b"SCLD" if chunk.len() >= 2 => {
                // chunk[0] = port 0xF4, chunk[1] = port 0xFF
                snap.port_ff = chunk[1];
                snap.model = MachineModel::TimexTc2048;
            }
            _ => {}
        }
    }

    if !saw_z80r {
        return Err("SZX snapshot missing Z80R register block".to_string());
    }
    Ok(snap)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::ZlibEncoder;
    use flate2::Compression;
    use std::io::Write;

    #[test]
    fn parse_48k_sna_pops_pc_from_stack() {
        let mut raw = vec![0u8; 49_179];
        raw[0] = 0x3F; // I
        raw[19] = 0x04; // IFF2 = true
        raw[21] = 0x44; // F
        raw[22] = 0xAB; // A
        raw[23] = 0xFE; // SP lo = 0xFFFE
        raw[24] = 0xFF; // SP hi
        raw[25] = 1;    // IM 1
        raw[26] = 2;    // Red border
        // Put PC = 0x8000 at 0xFFFE..0xFFFF in bank 0 (offset 27 + 32768 + 0x3FFE)
        let sp_off = 27 + 32768 + 0x3FFE;
        raw[sp_off] = 0x00;
        raw[sp_off + 1] = 0x80;
        // Put a pixel byte at 0x4000
        raw[27] = 0xAA;

        let snap = parse_sna(&raw).unwrap();
        assert_eq!(snap.model, MachineModel::Spectrum48k);
        assert_eq!(snap.pc, 0x8000);
        assert_eq!(snap.sp, 0x0000);
        assert_eq!(snap.af, 0xAB44);
        assert_eq!(snap.border, 2);
        assert!(snap.iff1 && snap.iff2);
        assert_eq!(snap.ram_banks[5][0], 0xAA);
    }

    #[test]
    fn parse_z80_v1_compressed_and_v3_tc2048() {
        // v1 compressed: 0xED 0xED 0x08 0x55 -> 8 bytes of 0x55
        let mut v1 = vec![0u8; 30];
        v1[0] = 0x12; // A
        v1[1] = 0x34; // F
        v1[6] = 0x00;
        v1[7] = 0x81; // PC = 0x8100
        v1[12] = 0x20 | (3 << 1); // compressed + border 3
        v1.extend_from_slice(&[0xED, 0xED, 8, 0x55, 0x00, 0xED, 0xED, 0x00]);
        let s1 = parse_z80(&v1).unwrap();
        assert_eq!(s1.pc, 0x8100);
        assert_eq!(s1.border, 3);
        assert_eq!(&s1.ram_banks[5][0..8], &[0x55; 8]);

        // v3 TC2048 with port $FF = 0x06 (Hi-Res) and page 8 (bank 5)
        let mut v3 = vec![0u8; 32 + 54];
        v3[6] = 0;
        v3[7] = 0; // PC=0 signals v2/v3
        v3[30] = 54;
        v3[31] = 0; // v3 ext_len = 54
        v3[32] = 0x34;
        v3[33] = 0x82; // PC = 0x8234
        v3[34] = 14;   // TC2048
        v3[36] = 0x0E; // port_ff = Hi-Res + blue/yellow
        // Add 1 compressed page (page 8 -> bank 5): 0xED 0xED 16 0xF0
        v3.extend_from_slice(&[4, 0, 8, 0xED, 0xED, 16, 0xF0]);
        let s3 = parse_z80(&v3).unwrap();
        assert_eq!(s3.model, MachineModel::TimexTc2048);
        assert_eq!(s3.pc, 0x8234);
        assert_eq!(s3.port_ff, 0x0E);
        assert_eq!(&s3.ram_banks[5][0..16], &[0xF0; 16]);
    }

    #[test]
    fn parse_szx_with_zlib_ramp_and_scld() {
        let mut raw = Vec::new();
        raw.extend_from_slice(b"ZXST");
        raw.extend_from_slice(&[1, 4, 8, 0]); // v1.4, machine_id 8 = TC2048

        // Z80R chunk (37 bytes)
        let mut z80r = vec![0u8; 37];
        z80r[0..2].copy_from_slice(&0x1234u16.to_le_bytes()); // AF
        z80r[22..24].copy_from_slice(&0x9000u16.to_le_bytes()); // PC
        z80r[26] = 1; // IFF1
        z80r[27] = 1; // IFF2
        z80r[28] = 2; // IM2
        raw.extend_from_slice(b"Z80R");
        raw.extend_from_slice(&(z80r.len() as u32).to_le_bytes());
        raw.extend_from_slice(&z80r);

        // SCLD chunk (port_f4=0, port_ff=0x02 Hi-Colour)
        raw.extend_from_slice(b"SCLD");
        raw.extend_from_slice(&2u32.to_le_bytes());
        raw.extend_from_slice(&[0x00, 0x02]);

        // Compressed RAMP chunk for bank 5
        let mut page = vec![0u8; 16384];
        page[0] = 0xDE;
        page[0x2000] = 0x47; // Hi-Colour attr
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&page).unwrap();
        let zdata = enc.finish().unwrap();
        let mut ramp = Vec::with_capacity(3 + zdata.len());
        ramp.extend_from_slice(&1u16.to_le_bytes()); // flags: compressed
        ramp.push(5); // bank 5
        ramp.extend_from_slice(&zdata);
        raw.extend_from_slice(b"RAMP");
        raw.extend_from_slice(&(ramp.len() as u32).to_le_bytes());
        raw.extend_from_slice(&ramp);

        let snap = parse_szx(&raw).unwrap();
        assert_eq!(snap.model, MachineModel::TimexTc2048);
        assert_eq!(snap.pc, 0x9000);
        assert_eq!(snap.af, 0x1234);
        assert_eq!(snap.im, 2);
        assert_eq!(snap.port_ff, 0x02);
        assert_eq!(snap.ram_banks[5][0], 0xDE);
        assert_eq!(snap.ram_banks[5][0x2000], 0x47);
    }
}
