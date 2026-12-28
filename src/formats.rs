//! Extended ZX Spectrum 48K / 128K / TC2048 / Next format loaders:
//! - Tapes: `.PZX`, `.CSW` (v1 & v2, also reused by TZX 0x18), `.BLK`
//! - Cartridges: Sinclair Interface 2 `.ROM` / `.IF2` (16 KiB)
//! - Snapshots: `.SP` (VGASpec 48K), `.SLT` (Z80 + levels)
//! - Disks & Cartridges: `+3` `.DSK` (Standard & Extended CPC/Spectrum), `+D` `.MGT`/`.IMG`
//!   (48K/128K snapshots + BASIC/CODE), Microdrive `.MDR`, TR-DOS `.TRD`/`.SCL`,
//!   Opus Discovery `.OPD`/`.OPU`, Wafadrive `.WDR`
//! - Archives: `.ZIP` transparent peek & extraction for any supported playable format

use crate::snapshot::{parse_z80, LoadedSnapshot, MediaFormat};
use crate::spectrum::MachineModel;
use crate::tzx::{ParsedTzx, TapeCodeBlock, TzxBlock};
use crate::zxinfo::extract_zip_entries;
use flate2::read::ZlibDecoder;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// Result of parsing a disk/cartridge format into either a snapshot
/// or a standard `ParsedTzx` tape stream.
pub enum DecodedClassicMedia {
    Tape(ParsedTzx, Option<MachineModel>),
    Snapshot(LoadedSnapshot),
}

#[inline]
fn le_u16(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}

#[inline]
fn le_u32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

// ============================================================================
// 1. PZX Tape Format (.pzx) -> ParsedTzx
// ============================================================================

/// Parses a `.PZX` lossless ZX Spectrum tape image (`PZXT`, `PULS`, `DATA`, `PAUS`, `STOP`)
/// directly into `ParsedTzx` blocks for `TzxTapeDeck`.
pub fn parse_pzx(raw: &[u8]) -> Result<ParsedTzx, String> {
    if raw.len() < 8 || &raw[0..4] != b"PZXT" {
        return Err("Invalid PZX header (expected PZXT)".to_string());
    }
    let mut pos = 0usize;
    let mut blocks = Vec::new();
    let mut has_stop_48k = false;

    while pos + 8 <= raw.len() {
        let tag = &raw[pos..pos + 4];
        let size = le_u32(raw, pos + 4) as usize;
        pos += 8;
        if pos + size > raw.len() {
            break;
        }
        let chunk = &raw[pos..pos + size];
        pos += size;

        match tag {
            b"PZXT" | b"BRWS" => {
                blocks.push(TzxBlock::MetaNoop);
            }
            b"PULS" => {
                // Sequence of u16 LE pulse entries (with optional 0x8000 repeat & 0x8000 high-duration prefixes)
                // PZX spec: PULS always starts with low pulse level.
                blocks.push(TzxBlock::SetSignalLevel { level: false });
                let mut q = 0usize;
                let mut seq: Vec<u16> = Vec::new();
                while q + 2 <= chunk.len() {
                    let mut count = 1u32;
                    let mut val = le_u16(chunk, q);
                    q += 2;
                    if val > 0x8000 {
                        count = (val & 0x7FFF) as u32;
                        if q + 2 > chunk.len() {
                            break;
                        }
                        val = le_u16(chunk, q);
                        q += 2;
                    }
                    let dur: u32 = if val >= 0x8000 {
                        if q + 2 > chunk.len() {
                            break;
                        }
                        let lo = le_u16(chunk, q) as u32;
                        q += 2;
                        (((val & 0x7FFF) as u32) << 16) | lo
                    } else {
                        val as u32
                    };
                    if dur == 0 {
                        // Zero-duration pulse in PZX toggles polarity immediately; skip pair if even count
                        if (count & 1) == 1 {
                            seq.push(1);
                        }
                        continue;
                    }
                    if dur <= 65_535 && count > 16 {
                        if !seq.is_empty() {
                            blocks.push(TzxBlock::PulseSequence {
                                pulses: std::mem::take(&mut seq),
                            });
                        }
                        let mut rem = count;
                        while rem > 0 {
                            let c = rem.min(65_535) as u16;
                            blocks.push(TzxBlock::PureTone {
                                pulse_len: dur as u16,
                                count: c,
                            });
                            rem -= c as u32;
                        }
                    } else {
                        let clamped = dur.min(65_535) as u16;
                        for _ in 0..count.min(65_535) {
                            seq.push(clamped);
                        }
                    }
                }
                if !seq.is_empty() {
                    blocks.push(TzxBlock::PulseSequence { pulses: seq });
                }
            }
            b"DATA" if chunk.len() >= 8 => {
                let count_raw = le_u32(chunk, 0);
                let init_level = (count_raw & 0x8000_0000) != 0;
                let total_bits = (count_raw & 0x7FFF_FFFF) as usize;
                let tail = le_u16(chunk, 4);
                let p0 = chunk[6] as usize;
                let p1 = chunk[7] as usize;
                let hdr_end = 8 + (p0 + p1) * 2;
                if hdr_end > chunk.len() {
                    continue;
                }
                let mut s0 = Vec::with_capacity(p0);
                for i in 0..p0 {
                    s0.push(le_u16(chunk, 8 + i * 2));
                }
                let mut s1 = Vec::with_capacity(p1);
                for i in 0..p1 {
                    s1.push(le_u16(chunk, 8 + (p0 + i) * 2));
                }
                let data_bytes = &chunk[hdr_end..];
                let byte_len = (total_bits + 7) / 8;
                let avail = data_bytes.len().min(byte_len);
                let payload = data_bytes[..avail].to_vec();
                let used_last = match total_bits % 8 {
                    0 => 8u8,
                    r => r as u8,
                };

                blocks.push(TzxBlock::SetSignalLevel { level: !init_level });
                // Standard 2-pulse symmetric zero/one encoding? Emit PureData (fast & exact)!
                if s0.len() == 2 && s0[0] == s0[1] && s1.len() == 2 && s1[0] == s1[1] {
                    blocks.push(TzxBlock::PureData {
                        zero_len: s0[0],
                        one_len: s1[0],
                        used_bits_last: used_last,
                        pause_ms: 0,
                        data: payload,
                    });
                } else {
                    // Arbitrary pulse templates -> expand into PulseSequence
                    let mut seq = Vec::with_capacity(total_bits * 2);
                    for bit_i in 0..total_bits {
                        let byte_i = bit_i >> 3;
                        if byte_i >= payload.len() {
                            break;
                        }
                        let is_one = (payload[byte_i] & (0x80 >> (bit_i & 7))) != 0;
                        let tpl = if is_one { &s1 } else { &s0 };
                        seq.extend_from_slice(tpl);
                    }
                    blocks.push(TzxBlock::PulseSequence { pulses: seq });
                }
                if tail > 0 {
                    blocks.push(TzxBlock::PulseSequence { pulses: vec![tail] });
                }
            }
            b"PAUS" if chunk.len() >= 4 => {
                let raw_dur = le_u32(chunk, 0);
                let lvl = (raw_dur & 0x8000_0000) != 0;
                let dur_t = raw_dur & 0x7FFF_FFFF;
                blocks.push(TzxBlock::SetSignalLevel { level: lvl });
                let ms = ((dur_t + 1750) / 3500).min(65_535) as u16;
                if ms > 0 {
                    blocks.push(TzxBlock::Pause { pause_ms: ms });
                }
            }
            b"STOP" if chunk.len() >= 2 => {
                let flags = le_u16(chunk, 0);
                if flags == 1 {
                    has_stop_48k = true;
                    blocks.push(TzxBlock::StopIf48k);
                } else {
                    blocks.push(TzxBlock::Pause { pause_ms: 0 });
                }
            }
            _ => {
                blocks.push(TzxBlock::MetaNoop);
            }
        }
    }

    if blocks.is_empty() {
        return Err("PZX file contains no playable blocks".to_string());
    }

    Ok(ParsedTzx {
        blocks,
        code_blocks: Vec::new(),
        basic_block: None,
        raw_data_blocks: Vec::new(),
        has_custom_blocks: true,
        has_stop_48k,
        hw_info: Vec::new(),
        publisher: None,
        year: None,
    })
}

// ============================================================================
// 2. CSW Compressed Square Wave (.csw v1 & v2, plus TZX block 0x18)
// ============================================================================

/// Decodes raw CSW RLE or Z-RLE pulse runs into T-state pulse durations (at 3.5 MHz Z80 clock).
pub fn decode_csw_pulses(
    sample_rate: u32,
    compression: u8, // 1 = RLE, 2 = Z-RLE (zlib)
    payload: &[u8],
) -> Result<Vec<u16>, String> {
    let rate = sample_rate.max(1) as u64;
    let rle_bytes: Vec<u8> = match compression {
        1 => payload.to_vec(),
        2 => {
            let mut dec = ZlibDecoder::new(payload);
            let mut buf = Vec::new();
            dec.read_to_end(&mut buf)
                .map_err(|e| format!("CSW Z-RLE inflate error: {e}"))?;
            buf
        }
        other => return Err(format!("Unsupported CSW compression type: {other}")),
    };

    let mut pulses = Vec::with_capacity(rle_bytes.len());
    let mut i = 0usize;
    while i < rle_bytes.len() {
        let samples = if rle_bytes[i] != 0 {
            let v = rle_bytes[i] as u64;
            i += 1;
            v
        } else if i + 5 <= rle_bytes.len() {
            let v = le_u32(&rle_bytes, i + 1) as u64;
            i += 5;
            v
        } else {
            break;
        };
        let tstates = ((samples.saturating_mul(3_500_000)) + (rate / 2)) / rate;
        if tstates == 0 {
            continue;
        }
        pulses.push(tstates.min(65_535) as u16);
    }
    Ok(pulses)
}

/// Parses a standalone `.CSW` v1 or v2 tape image into `ParsedTzx`.
pub fn parse_csw(raw: &[u8]) -> Result<ParsedTzx, String> {
    if raw.len() < 32 || &raw[0..22] != b"Compressed Square Wave" {
        return Err("Invalid CSW header".to_string());
    }
    let major = raw[23];
    let (sample_rate, compression, flags, data_off) = if major == 1 {
        let rate = le_u16(raw, 25) as u32;
        let comp = raw[27];
        let flg = raw[28];
        (rate, comp, flg, 32usize)
    } else if major == 2 && raw.len() >= 52 {
        let rate = le_u32(raw, 25);
        let comp = raw[33];
        let flg = raw[34];
        let hdr_ext = raw[35] as usize;
        (rate, comp, flg, 52usize + hdr_ext)
    } else {
        return Err(format!("Unsupported CSW version {major}"));
    };

    if data_off >= raw.len() {
        return Err("Truncated CSW payload".to_string());
    }
    let pulses = decode_csw_pulses(sample_rate, compression, &raw[data_off..])?;
    if pulses.is_empty() {
        return Err("CSW file contains no pulses".to_string());
    }

    let init_high = (flags & 0x01) != 0;
    let blocks = vec![
        TzxBlock::SetSignalLevel { level: !init_high },
        TzxBlock::PulseSequence { pulses },
        TzxBlock::Pause { pause_ms: 1000 },
    ];

    Ok(ParsedTzx {
        blocks,
        code_blocks: Vec::new(),
        basic_block: None,
        raw_data_blocks: Vec::new(),
        has_custom_blocks: true,
        has_stop_48k: false,
        hw_info: Vec::new(),
        publisher: None,
        year: None,
    })
}

// ============================================================================
// 3. Interface 2 ROM Cartridges (.rom / .if2)
// ============================================================================

/// Loads a Sinclair ZX Interface 2 ROM cartridge (up to 16 KiB; padded with 0xFF if 8 KiB).
pub fn parse_if2_rom(raw: &[u8]) -> Result<Box<[u8; 16384]>, String> {
    if raw.is_empty() || raw.len() > 16384 {
        return Err(format!(
            "Invalid Interface 2 ROM size: {} bytes (expected 1..=16384 bytes)",
            raw.len()
        ));
    }
    let mut rom = Box::new([0xFFu8; 16384]);
    rom[..raw.len()].copy_from_slice(raw);
    Ok(rom)
}

// ============================================================================
// 4. VGASpec .SP Snapshot (48K) & .SLT Snapshot
// ============================================================================

/// Parses a `.SP` 48K snapshot (38-byte header starting with `"SP"` + 49,152 bytes RAM).
pub fn parse_sp(raw: &[u8]) -> Result<LoadedSnapshot, String> {
    if raw.len() < 38 + 49_152 || &raw[0..2] != b"SP" {
        return Err("Invalid .SP snapshot header or length".to_string());
    }
    let mut snap = LoadedSnapshot::default();
    snap.model = MachineModel::Spectrum48k;
    snap.bc = le_u16(raw, 6);
    snap.de = le_u16(raw, 8);
    snap.hl = le_u16(raw, 10);
    snap.af = le_u16(raw, 12);
    snap.ix = le_u16(raw, 14);
    snap.iy = le_u16(raw, 16);
    snap.bc_alt = le_u16(raw, 18);
    snap.de_alt = le_u16(raw, 20);
    snap.hl_alt = le_u16(raw, 22);
    snap.af_alt = le_u16(raw, 24);
    snap.r = raw[26];
    snap.i = raw[27];
    snap.sp = le_u16(raw, 28);
    snap.pc = le_u16(raw, 30);
    snap.border = raw[34] & 0x07;
    let status = raw[36];
    snap.iff1 = (status & 0x01) != 0;
    snap.iff2 = (status & 0x04) != 0;
    snap.im = if (status & 0x02) != 0 {
        2
    } else if (status & 0x08) != 0 {
        0
    } else {
        1
    };

    snap.ram_banks[5].copy_from_slice(&raw[38..38 + 16384]);
    snap.ram_banks[2].copy_from_slice(&raw[38 + 16384..38 + 32768]);
    snap.ram_banks[0].copy_from_slice(&raw[38 + 32768..38 + 49152]);
    Ok(snap)
}

/// Parses a `.SLT` (Super Level Trap) snapshot — standard `.Z80` snapshot with optional trailing levels.
pub fn parse_slt(raw: &[u8]) -> Result<LoadedSnapshot, String> {
    parse_z80(raw)
}

// ============================================================================
// 5. Shared Synthetic Standard-Tape Builder (for Disk / Cartridge Files)
// ============================================================================

struct DiskFileEntry {
    name: String,
    file_type: u8, // 0 = BASIC, 3 = CODE
    param1: u16,   // autostart line (BASIC) or load addr (CODE)
    param2: u16,   // vars offset (BASIC) or 32768 (CODE)
    data: Vec<u8>,
}

fn xor_checksum(bytes: &[u8]) -> u8 {
    bytes.iter().fold(0u8, |acc, &b| acc ^ b)
}

fn make_std_header_block(f: &DiskFileEntry) -> Vec<u8> {
    let mut hdr = vec![0u8; 19];
    hdr[0] = 0x00; // header flag
    hdr[1] = f.file_type;
    let name_bytes = f.name.as_bytes();
    for i in 0..10 {
        hdr[2 + i] = name_bytes.get(i).copied().unwrap_or(b' ');
    }
    let len = f.data.len().min(65535) as u16;
    hdr[12..14].copy_from_slice(&len.to_le_bytes());
    hdr[14..16].copy_from_slice(&f.param1.to_le_bytes());
    hdr[16..18].copy_from_slice(&f.param2.to_le_bytes());
    hdr[18] = xor_checksum(&hdr[..18]);
    hdr
}

fn make_std_data_block(data: &[u8]) -> Vec<u8> {
    let mut blk = Vec::with_capacity(data.len() + 2);
    blk.push(0xFF); // data flag
    blk.extend_from_slice(data);
    let chk = xor_checksum(&blk);
    blk.push(chk);
    blk
}

/// Rewrites common disk/microdrive BASIC `LOAD *"m";1;"name"` or `LOAD d1"name"` statements
/// into standard Sinclair `LOAD "name"` so BASIC loaders boot cleanly through `TzxTapeDeck`!
fn adapt_disk_basic_for_tape(basic: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(basic.len());
    let mut i = 0usize;
    while i < basic.len() {
        // Sinclair BASIC token 0xEF = LOAD
        if basic[i] == 0xEF {
            out.push(0xEF);
            i += 1;
            // Skip spaces
            while i < basic.len() && basic[i] == b' ' {
                i += 1;
            }
            // Pattern A: `*"m";1;"filename"` or `*"b";1;"filename"` (Microdrive / Opus / Wafadrive)
            if i < basic.len() && basic[i] == b'*' {
                // Advance up to the second quote pair (`"filename"`)
                let mut quotes = 0usize;
                let mut j = i + 1;
                while j < basic.len() && basic[j] != 0x0D && quotes < 2 {
                    if basic[j] == b'"' {
                        quotes += 1;
                    }
                    j += 1;
                }
                if quotes == 2 {
                    while j < basic.len() && basic[j] != b'"' && basic[j] != 0x0D {
                        j += 1;
                    }
                    if j < basic.len() && basic[j] == b'"' {
                        i = j;
                        continue;
                    }
                }
            }
            // Pattern B: `d1"filename"` / `D1"filename"` (+D / DISCiPLE)
            if i + 2 < basic.len()
                && (basic[i] == b'd' || basic[i] == b'D')
                && (basic[i + 1] == b'1' || basic[i + 1] == b'2' || basic[i + 1] == b'*')
                && basic[i + 2] == b'"'
            {
                i += 2;
                continue;
            }
        } else {
            out.push(basic[i]);
            i += 1;
        }
    }
    out
}

fn build_parsed_tzx_from_disk_files(mut files: Vec<DiskFileEntry>) -> Result<ParsedTzx, String> {
    if files.is_empty() {
        return Err("Disk/cartridge image contains no runnable Spectrum files".to_string());
    }
    // Sort so boot/run/disk BASIC loader comes first, followed by CODE / SCREEN$ blocks
    files.sort_by_key(|f| {
        let l = f.name.trim().to_ascii_lowercase();
        let is_boot_name = l == "run" || l == "boot" || l == "disk" || l == "loader" || l == "auto";
        match (f.file_type, is_boot_name) {
            (0, true) => 0,
            (0, false) => 1,
            (3, _) => 2,
            _ => 3,
        }
    });

    let mut blocks = Vec::new();
    let mut code_blocks = Vec::new();
    let mut raw_data_blocks = Vec::new();
    let mut basic_block = None;

    for mut f in files {
        if f.file_type == 0 {
            let adapted = adapt_disk_basic_for_tape(&f.data);
            // Adjust vars offset if basic length shrank
            let diff = f.data.len().saturating_sub(adapted.len()) as u16;
            f.param2 = f.param2.saturating_sub(diff);
            f.data = adapted;
            if basic_block.is_none() {
                basic_block = Some(f.data.clone());
            }
        } else if f.file_type == 3 {
            code_blocks.push(TapeCodeBlock {
                name: f.name.clone(),
                block_type: 3,
                load_addr: f.param1,
                data: f.data.clone(),
            });
        }
        let hdr = make_std_header_block(&f);
        let dat = make_std_data_block(&f.data);
        raw_data_blocks.push((blocks.len(), hdr.clone()));
        blocks.push(TzxBlock::StandardData {
            pause_ms: 500,
            data: hdr,
        });
        raw_data_blocks.push((blocks.len(), dat.clone()));
        blocks.push(TzxBlock::StandardData {
            pause_ms: 1000,
            data: dat,
        });
    }

    Ok(ParsedTzx {
        blocks,
        code_blocks,
        basic_block,
        raw_data_blocks,
        has_custom_blocks: false,
        has_stop_48k: false,
        hw_info: Vec::new(),
        publisher: None,
        year: None,
    })
}

// ============================================================================
// 6. +D / DISCiPLE Disk Images (.mgt / .img)
// ============================================================================

/// Parses a Miles Gordon Technology `+D` / `DISCiPLE` disk image (`.MGT` or `.IMG`).
/// Directly loads 48K (type 5) or 128K (type 9) snapshots if present; otherwise extracts BASIC/CODE files!
pub fn parse_mgt_or_img(raw: &[u8], is_img_layout: bool) -> Result<DecodedClassicMedia, String> {
    if raw.len() < 819_200 {
        return Err(format!(
            "Invalid MGT/IMG disk size: {} bytes (expected 819200)",
            raw.len()
        ));
    }

    let read_sector = |track_byte: u8, sector_1based: u8| -> Option<&[u8]> {
        if sector_1based == 0 || sector_1based > 10 {
            return None;
        }
        let side = if (track_byte & 0x80) != 0 { 1usize } else { 0usize };
        let trk = (track_byte & 0x7F) as usize;
        if trk >= 80 {
            return None;
        }
        let sec = (sector_1based - 1) as usize;
        let linear_sec = if is_img_layout {
            (side * 80 + trk) * 10 + sec
        } else {
            (trk * 2 + side) * 10 + sec
        };
        let off = linear_sec * 512;
        if off + 512 <= raw.len() {
            Some(&raw[off..off + 512])
        } else {
            None
        }
    };

    let read_chain = |start_trk: u8, start_sec: u8, max_bytes: usize| -> Vec<u8> {
        let mut out = Vec::with_capacity(max_bytes.min(131_072));
        let mut trk = start_trk;
        let mut sec = start_sec;
        let mut safety = 0usize;
        while trk != 0 || sec != 0 {
            if safety > 400 || out.len() >= max_bytes {
                break;
            }
            safety += 1;
            let Some(s) = read_sector(trk, sec) else {
                break;
            };
            let take = 510.min(max_bytes.saturating_sub(out.len()));
            out.extend_from_slice(&s[..take]);
            trk = s[510];
            sec = s[511];
        }
        out
    };

    let mut disk_files: Vec<DiskFileEntry> = Vec::new();

    // Directory spans tracks 0..4 (side 0), 10 sectors per track, 2 x 256-byte entries per sector = 80 entries
    for trk in 0..4u8 {
        for sec in 1..=10u8 {
            let Some(s) = read_sector(trk, sec) else { continue };
            for slot in 0..2usize {
                let ent = &s[slot * 256..(slot + 1) * 256];
                let ftype = ent[0] & 0x3F;
                if ftype == 0 {
                    continue;
                }
                let name = String::from_utf8_lossy(&ent[1..11]).trim().to_string();
                let start_trk = ent[13];
                let start_sec = ent[14];

                // Type 5 = 48K Snapshot, Type 9 = 128K Snapshot!
                if ftype == 5 || ftype == 9 {
                    let mut snap = LoadedSnapshot::default();
                    snap.iy = le_u16(ent, 212);
                    snap.ix = le_u16(ent, 214);
                    snap.de_alt = le_u16(ent, 216);
                    snap.bc_alt = le_u16(ent, 218);
                    snap.hl_alt = le_u16(ent, 220);
                    snap.af_alt = le_u16(ent, 222);
                    snap.de = le_u16(ent, 224);
                    snap.bc = le_u16(ent, 226);
                    snap.hl = le_u16(ent, 228);
                    let ir = le_u16(ent, 230);
                    snap.i = (ir >> 8) as u8;
                    snap.r = (ir & 0xFF) as u8;
                    snap.sp = le_u16(ent, 232);
                    snap.im = 1;
                    snap.iff1 = true;
                    snap.iff2 = true;
                    snap.border = 0;

                    if ftype == 9 {
                        snap.model = MachineModel::Spectrum128k;
                        let data = read_chain(start_trk, start_sec, 131_073);
                        if data.len() >= 131_073 {
                            snap.port_7ffd = data[0];
                            for b in 0..8usize {
                                snap.ram_banks[b]
                                    .copy_from_slice(&data[1 + b * 16384..1 + (b + 1) * 16384]);
                            }
                            let ram_page = (snap.port_7ffd & 0x07) as usize;
                            let read_mem = |addr: u16| -> u8 {
                                match addr {
                                    0x4000..=0x7FFF => snap.ram_banks[5][(addr - 0x4000) as usize],
                                    0x8000..=0xBFFF => snap.ram_banks[2][(addr - 0x8000) as usize],
                                    0xC000..=0xFFFF => {
                                        snap.ram_banks[ram_page][(addr - 0xC000) as usize]
                                    }
                                    _ => 0,
                                }
                            };
                            // MGT snapshots push AF, then PC onto the stack
                            let af_lo = read_mem(snap.sp);
                            let af_hi = read_mem(snap.sp.wrapping_add(1));
                            snap.af = u16::from_le_bytes([af_lo, af_hi]);
                            let pc_lo = read_mem(snap.sp.wrapping_add(2));
                            let pc_hi = read_mem(snap.sp.wrapping_add(3));
                            snap.pc = u16::from_le_bytes([pc_lo, pc_hi]);
                            snap.sp = snap.sp.wrapping_add(4);
                            return Ok(DecodedClassicMedia::Snapshot(snap));
                        }
                    } else {
                        snap.model = MachineModel::Spectrum48k;
                        let data = read_chain(start_trk, start_sec, 49_152);
                        if data.len() >= 49_152 {
                            snap.ram_banks[5].copy_from_slice(&data[0..16384]);
                            snap.ram_banks[2].copy_from_slice(&data[16384..32768]);
                            snap.ram_banks[0].copy_from_slice(&data[32768..49152]);
                            let read_mem = |addr: u16| -> u8 {
                                match addr {
                                    0x4000..=0x7FFF => snap.ram_banks[5][(addr - 0x4000) as usize],
                                    0x8000..=0xBFFF => snap.ram_banks[2][(addr - 0x8000) as usize],
                                    0xC000..=0xFFFF => snap.ram_banks[0][(addr - 0xC000) as usize],
                                    _ => 0,
                                }
                            };
                            let af_lo = read_mem(snap.sp);
                            let af_hi = read_mem(snap.sp.wrapping_add(1));
                            snap.af = u16::from_le_bytes([af_lo, af_hi]);
                            let pc_lo = read_mem(snap.sp.wrapping_add(2));
                            let pc_hi = read_mem(snap.sp.wrapping_add(3));
                            snap.pc = u16::from_le_bytes([pc_lo, pc_hi]);
                            snap.sp = snap.sp.wrapping_add(4);
                            return Ok(DecodedClassicMedia::Snapshot(snap));
                        }
                    }
                } else if ftype == 1 || ftype == 4 || ftype == 7 {
                    // 1 = BASIC, 4 = CODE, 7 = SCREEN$
                    let dlen = le_u16(ent, 212) as usize;
                    let start = le_u16(ent, 214);
                    let vars_or_auto = le_u16(ent, 216);
                    let auto_line = le_u16(ent, 218);
                    let data = read_chain(start_trk, start_sec, dlen.max(1));
                    if !data.is_empty() {
                        let (bt, p1, p2) = match ftype {
                            1 => (0u8, auto_line, vars_or_auto),
                            7 => (3u8, 16384u16, 32768u16),
                            _ => (3u8, start, 32768u16),
                        };
                        disk_files.push(DiskFileEntry {
                            name,
                            file_type: bt,
                            param1: p1,
                            param2: p2,
                            data,
                        });
                    }
                }
            }
        }
    }

    let parsed = build_parsed_tzx_from_disk_files(disk_files)?;
    Ok(DecodedClassicMedia::Tape(parsed, None))
}

// ============================================================================
// 7. Sinclair Interface 1 Microdrive Cartridges (.mdr)
// ============================================================================

/// Parses a Sinclair Microdrive `.MDR` cartridge image (254 sectors x 543 bytes) into `ParsedTzx`.
pub fn parse_mdr(raw: &[u8]) -> Result<ParsedTzx, String> {
    const SEC_SIZE: usize = 543;
    if raw.len() < SEC_SIZE {
        return Err("MDR cartridge image too short".to_string());
    }
    let num_sectors = raw.len() / SEC_SIZE;
    // Map filename -> ordered records (recnum -> slice)
    let mut by_name: BTreeMap<String, BTreeMap<u8, Vec<u8>>> = BTreeMap::new();

    for i in 0..num_sectors {
        let s = &raw[i * SEC_SIZE..(i + 1) * SEC_SIZE];
        let hdflag = s[0];
        let recflg = s[15];
        if (hdflag & 0x01) == 0 {
            continue;
        }
        // Valid data record has bit 1 clear (0 = data, 2 = EOF, 4 = PRINT/empty? bit 2 set = unused)
        if (recflg & 0x04) != 0 {
            continue;
        }
        let recnum = s[16];
        let reclen = (le_u16(s, 17) as usize).min(512);
        if reclen == 0 {
            continue;
        }
        let name = String::from_utf8_lossy(&s[19..29]).trim().to_string();
        if name.is_empty() {
            continue;
        }
        by_name
            .entry(name)
            .or_default()
            .insert(recnum, s[30..30 + reclen].to_vec());
    }

    let mut files = Vec::new();
    for (name, recs) in by_name {
        let mut full = Vec::new();
        for (_, chunk) in recs {
            full.extend_from_slice(&chunk);
        }
        if full.len() < 10 {
            continue;
        }
        // First 9 bytes of a Microdrive file are the Interface 1 header:
        // [0]=type (0=BASIC, 3=CODE), [1..3]=len, [3..5]=start/vars, [5..7]=vars_len, [7..9]=autostart
        let ftype = full[0];
        let dlen = le_u16(&full, 1) as usize;
        let param_a = le_u16(&full, 3);
        let auto_line = le_u16(&full, 7);
        let body = &full[9..];
        let take = if dlen > 0 && dlen <= body.len() {
            dlen
        } else {
            body.len()
        };
        if ftype == 0 {
            files.push(DiskFileEntry {
                name,
                file_type: 0,
                param1: auto_line,
                param2: param_a,
                data: body[..take].to_vec(),
            });
        } else if ftype == 3 {
            files.push(DiskFileEntry {
                name,
                file_type: 3,
                param1: param_a,
                param2: 32768,
                data: body[..take].to_vec(),
            });
        }
    }

    build_parsed_tzx_from_disk_files(files)
}

// ============================================================================
// 8. TR-DOS Disk Images (.trd & .scl)
// ============================================================================

/// Parses a TR-DOS `.TRD` disk image (256-byte sectors, track 0 sectors 0..7 directory) into `ParsedTzx`.
pub fn parse_trd(raw: &[u8]) -> Result<ParsedTzx, String> {
    if raw.len() < 256 * 9 {
        return Err("TRD disk image too short".to_string());
    }
    let mut files = Vec::new();
    for idx in 0..128usize {
        let off = idx * 16;
        if off + 16 > raw.len() {
            break;
        }
        let ent = &raw[off..off + 16];
        if ent[0] == 0x00 {
            break;
        }
        if ent[0] == 0x01 {
            continue; // deleted file
        }
        let name = String::from_utf8_lossy(&ent[0..8]).trim().to_string();
        let ext = ent[8] as char;
        let start = le_u16(ent, 9);
        let len = le_u16(ent, 11) as usize;
        let sectors = ent[13] as usize;
        let first_sec = ent[14] as usize;
        let first_trk = ent[15] as usize;
        let byte_off = (first_trk * 16 + first_sec) * 256;
        let max_len = sectors * 256;
        if byte_off >= raw.len() {
            continue;
        }
        let take = if len > 0 && len <= max_len { len } else { max_len }
            .min(raw.len() - byte_off);
        let data = raw[byte_off..byte_off + take].to_vec();
        if ext == 'B' || ext == 'b' {
            files.push(DiskFileEntry {
                name,
                file_type: 0,
                param1: 0,
                param2: len.min(65535) as u16,
                data,
            });
        } else if ext == 'C' || ext == 'c' {
            files.push(DiskFileEntry {
                name,
                file_type: 3,
                param1: start,
                param2: 32768,
                data,
            });
        }
    }
    build_parsed_tzx_from_disk_files(files)
}

/// Parses a TR-DOS `.SCL` container (`"SINCLAIR"` magic + directory + contiguous 256-byte sectors).
pub fn parse_scl(raw: &[u8]) -> Result<ParsedTzx, String> {
    if raw.len() < 10 || &raw[0..8] != b"SINCLAIR" {
        return Err("Invalid SCL header (expected SINCLAIR)".to_string());
    }
    let count = raw[8] as usize;
    let data_start = 9 + count * 14;
    if data_start > raw.len() {
        return Err("Truncated SCL directory".to_string());
    }
    let mut cursor = data_start;
    let mut files = Vec::new();
    for i in 0..count {
        let ent = &raw[9 + i * 14..9 + (i + 1) * 14];
        let name = String::from_utf8_lossy(&ent[0..8]).trim().to_string();
        let ext = ent[8] as char;
        let start = le_u16(ent, 9);
        let len = le_u16(ent, 11) as usize;
        let sectors = ent[13] as usize;
        let sec_bytes = sectors * 256;
        if cursor >= raw.len() {
            break;
        }
        let avail = (raw.len() - cursor).min(sec_bytes);
        let take = if len > 0 && len <= avail { len } else { avail };
        let data = raw[cursor..cursor + take].to_vec();
        cursor = cursor.saturating_add(sec_bytes);
        if ext == 'B' || ext == 'b' {
            files.push(DiskFileEntry {
                name,
                file_type: 0,
                param1: 0,
                param2: len.min(65535) as u16,
                data,
            });
        } else if ext == 'C' || ext == 'c' {
            files.push(DiskFileEntry {
                name,
                file_type: 3,
                param1: start,
                param2: 32768,
                data,
            });
        }
    }
    build_parsed_tzx_from_disk_files(files)
}

// ============================================================================
// 9. ZX Spectrum +3 Disk Images (.dsk — Standard & Extended CPC/Spectrum DSK)
// ============================================================================

/// Parses a ZX Spectrum +3 `.DSK` image (Standard `MV - CPC` or `EXTENDED CPC DSK`)
/// and extracts `+3DOS` BASIC/CODE files into `ParsedTzx` (for 128K execution).
pub fn parse_dsk(raw: &[u8]) -> Result<ParsedTzx, String> {
    if raw.len() < 256 {
        return Err("DSK image too short".to_string());
    }
    let is_ext = raw.starts_with(b"EXTENDED");
    let is_std = raw.starts_with(b"MV - CPC");
    if !is_ext && !is_std {
        return Err("Unsupported DSK header (expected MV - CPC or EXTENDED)".to_string());
    }
    let num_tracks = raw[48] as usize;
    let num_sides = raw[49].max(1) as usize;
    let std_track_size = le_u16(raw, 50) as usize;

    // Collect sectors per (track, side): map sector_id -> bytes
    let mut tracks: Vec<BTreeMap<u8, Vec<u8>>> = Vec::new();
    let mut pos = 256usize;
    let total_tracks = num_tracks * num_sides;
    for t in 0..total_tracks {
        let t_size = if is_ext {
            (raw.get(52 + t).copied().unwrap_or(0) as usize) * 256
        } else {
            std_track_size
        };
        if t_size == 0 || pos + 256 > raw.len() {
            tracks.push(BTreeMap::new());
            pos = pos.saturating_add(t_size);
            continue;
        }
        let thdr = &raw[pos..pos + 256];
        let mut secs = BTreeMap::new();
        if thdr.starts_with(b"Track-Info") {
            let nsec = thdr[21] as usize;
            let mut spos = pos + 256;
            for si in 0..nsec.min(29) {
                let info = &thdr[24 + si * 8..24 + (si + 1) * 8];
                let sec_id = info[2];
                let sz_code = info[3];
                let data_len = if is_ext {
                    le_u16(info, 6) as usize
                } else {
                    128usize << (sz_code.min(6) as usize)
                };
                if spos + data_len <= raw.len() {
                    secs.insert(sec_id, raw[spos..spos + data_len].to_vec());
                }
                spos = spos.saturating_add(data_len);
            }
        }
        tracks.push(secs);
        pos = pos.saturating_add(t_size);
    }

    // Standard +3DOS / Spectrum +3 disk geometry: 1 reserved track (track 0),
    // 9 x 512-byte sectors per track (IDs 1..=9), 1 KiB allocation blocks starting at track 1!
    let read_block = |blk: usize| -> Vec<u8> {
        let mut out = Vec::with_capacity(1024);
        let first_sec_abs = 9 + blk * 2; // skip track 0 (9 sectors)
        for delta in 0..2usize {
            let abs = first_sec_abs + delta;
            let trk = abs / 9;
            let sec_id = ((abs % 9) + 1) as u8;
            if let Some(smap) = tracks.get(trk) {
                if let Some(bytes) = smap.get(&sec_id) {
                    out.extend_from_slice(bytes);
                }
            }
        }
        out
    };

    // Directory lives in blocks 0 and 1 (64 x 32-byte CP/M directory entries)
    let mut dir_bytes = read_block(0);
    dir_bytes.extend_from_slice(&read_block(1));

    let mut file_extents: BTreeMap<String, Vec<(u8, u8, Vec<u8>)>> = BTreeMap::new();
    for entry in dir_bytes.chunks_exact(32) {
        if entry[0] != 0x00 {
            continue; // user 0 active files only (0xE5 = deleted/empty)
        }
        let raw_name: String = entry[1..9]
            .iter()
            .map(|&b| (b & 0x7F) as char)
            .collect::<String>()
            .trim()
            .to_string();
        let raw_ext: String = entry[9..12]
            .iter()
            .map(|&b| (b & 0x7F) as char)
            .collect::<String>()
            .trim()
            .to_string();
        if raw_name.is_empty() {
            continue;
        }
        let full_name = if raw_ext.is_empty() {
            raw_name
        } else {
            format!("{raw_name}.{raw_ext}")
        };
        let ext_num = entry[12];
        let rec_cnt = entry[15];
        let allocs: Vec<u8> = entry[16..32].iter().copied().filter(|&b| b != 0).collect();
        file_extents
            .entry(full_name)
            .or_default()
            .push((ext_num, rec_cnt, allocs));
    }

    let mut files = Vec::new();
    for (name, mut exts) in file_extents {
        exts.sort_by_key(|(en, _, _)| *en);
        let mut raw_file = Vec::new();
        for (_, rec_cnt, allocs) in exts {
            let mut ext_data = Vec::new();
            for blk in allocs {
                ext_data.extend_from_slice(&read_block(blk as usize));
            }
            let valid = (rec_cnt as usize) * 128;
            if valid > 0 && valid < ext_data.len() {
                ext_data.truncate(valid);
            }
            raw_file.extend_from_slice(&ext_data);
        }
        // Check for 128-byte PLUS3DOS header
        if raw_file.len() >= 128 && &raw_file[0..8] == b"PLUS3DOS" {
            let ftype = raw_file[15];
            let dlen = le_u16(&raw_file, 16) as usize;
            let p1 = le_u16(&raw_file, 18);
            let p2 = le_u16(&raw_file, 20);
            let body = &raw_file[128..];
            let take = if dlen > 0 && dlen <= body.len() {
                dlen
            } else {
                body.len()
            };
            if ftype == 0 || ftype == 3 {
                files.push(DiskFileEntry {
                    name,
                    file_type: ftype,
                    param1: p1,
                    param2: p2,
                    data: body[..take].to_vec(),
                });
            }
        }
    }

    build_parsed_tzx_from_disk_files(files)
}

// ============================================================================
// 10. Opus Discovery Disk Images (.opd / .opu) & Wafadrive (.wdr)
// ============================================================================

/// Parses an Opus Discovery `.OPD`/`.OPU` disk image (256-byte sectors, catalog in sectors 1..8) into `ParsedTzx`.
pub fn parse_opd(raw: &[u8]) -> Result<ParsedTzx, String> {
    if raw.len() < 4096 {
        return Err("OPD disk image too short".to_string());
    }
    let mut files = Vec::new();
    // Opus Discovery catalog starts at sector 1 (offset 256), 16-byte entries:
    // [0..2]=first_block (LE), [2..4]=last_block (LE), [4..6]=last_blk_bytes, [6..16]=name[10]
    let cat = &raw[256..2048.min(raw.len())];
    for ent in cat.chunks_exact(16) {
        let first_blk = le_u16(ent, 0) as usize;
        let last_blk = le_u16(ent, 2) as usize;
        if first_blk == 0 || first_blk == 0xFFFF || last_blk < first_blk {
            continue;
        }
        let name = String::from_utf8_lossy(&ent[6..16]).trim().to_string();
        if name.is_empty() || name.eq_ignore_ascii_case("cat") {
            continue;
        }
        let start_off = first_blk * 256;
        let end_off = ((last_blk + 1) * 256).min(raw.len());
        if start_off + 7 >= end_off {
            continue;
        }
        let blob = &raw[start_off..end_off];
        // 7-byte Opus file header: [0]=type (0=BASIC, 3=CODE), [1..3]=len, [3..5]=start/autostart, [5..7]=vars
        let ftype = blob[0];
        let dlen = le_u16(blob, 1) as usize;
        let p1 = le_u16(blob, 3);
        let p2 = le_u16(blob, 5);
        let body = &blob[7..];
        let take = if dlen > 0 && dlen <= body.len() {
            dlen
        } else {
            body.len()
        };
        if ftype == 0 || ftype == 3 {
            files.push(DiskFileEntry {
                name,
                file_type: ftype,
                param1: p1,
                param2: p2,
                data: body[..take].to_vec(),
            });
        }
    }
    build_parsed_tzx_from_disk_files(files)
}

/// Parses a Rotronics Wafadrive `.WDR` image by scanning for standard Spectrum BASIC/CODE file headers.
pub fn parse_wdr(raw: &[u8]) -> Result<ParsedTzx, String> {
    if raw.len() < 256 {
        return Err("WDR image too short".to_string());
    }
    // Wafadrive images store 256-byte data blocks with 16-byte directory entries in the first wafer track
    // or standard Sinclair 9-byte file headers; extract any valid BASIC/CODE records cleanly.
    let mut files = Vec::new();
    let mut pos = 0usize;
    while pos + 20 < raw.len() {
        // Look for Wafadrive file descriptor signature: 0x00 (BASIC) or 0x03 (CODE) followed by printable 10-byte name
        let ftype = raw[pos];
        if (ftype == 0 || ftype == 3)
            && raw[pos + 1..pos + 11]
                .iter()
                .all(|&b| (0x20..=0x7E).contains(&b))
        {
            let dlen = le_u16(raw, pos + 11) as usize;
            let p1 = le_u16(raw, pos + 13);
            let p2 = le_u16(raw, pos + 15);
            if dlen >= 16 && dlen <= 49_152 && pos + 17 + dlen <= raw.len() {
                let name = String::from_utf8_lossy(&raw[pos + 1..pos + 11])
                    .trim()
                    .to_string();
                if !name.is_empty() {
                    files.push(DiskFileEntry {
                        name,
                        file_type: ftype,
                        param1: p1,
                        param2: p2,
                        data: raw[pos + 17..pos + 17 + dlen].to_vec(),
                    });
                    pos += 17 + dlen;
                    continue;
                }
            }
        }
        pos += 1;
    }
    build_parsed_tzx_from_disk_files(files)
}

// ============================================================================
// 11. Transparent ZIP Peek & Extraction for Vault Scanning and Playback
// ============================================================================

/// Fast EOCD-only peek at a `.zip` file on disk (reads only the tail central directory!)
/// to check whether it contains a playable 48K / 128K / TC2048 / Next file.
/// Returns `Some((inner_filename, MediaFormat))` for the highest-priority playable entry.
pub fn peek_zip_playable_entry(path: &Path) -> Option<(String, MediaFormat)> {
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    if len < 22 {
        return None;
    }
    let tail_len = len.min(65_557) as usize;
    file.seek(SeekFrom::End(-(tail_len as i64))).ok()?;
    let mut tail = vec![0u8; tail_len];
    file.read_exact(&mut tail).ok()?;

    let mut eocd = None;
    for i in (0..=tail.len() - 22).rev() {
        if &tail[i..i + 4] == b"PK\x05\x06" {
            eocd = Some(i);
            break;
        }
    }
    let eocd = eocd?;
    let total_entries = le_u16(&tail, eocd + 10) as usize;
    let cd_size = le_u32(&tail, eocd + 12) as usize;
    let cd_offset = le_u32(&tail, eocd + 16) as u64;

    if cd_size == 0 || cd_size > 2_000_000 || cd_offset + (cd_size as u64) > len {
        return None;
    }
    let mut cd = vec![0u8; cd_size];
    file.seek(SeekFrom::Start(cd_offset)).ok()?;
    file.read_exact(&mut cd).ok()?;

    let mut pos = 0usize;
    let mut best: Option<(u8, String, MediaFormat)> = None;
    for _ in 0..total_entries {
        if pos + 46 > cd.len() || &cd[pos..pos + 4] != b"PK\x01\x02" {
            break;
        }
        let uncomp_size = le_u32(&cd, pos + 24) as usize;
        let name_len = le_u16(&cd, pos + 28) as usize;
        let extra_len = le_u16(&cd, pos + 30) as usize;
        let comment_len = le_u16(&cd, pos + 32) as usize;
        if pos + 46 + name_len > cd.len() {
            break;
        }
        let entry_name = String::from_utf8_lossy(&cd[pos + 46..pos + 46 + name_len]).to_string();
        pos += 46 + name_len + extra_len + comment_len;

        let leaf = Path::new(&entry_name)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");
        if leaf.is_empty() || leaf.starts_with('.') || leaf.starts_with("._") {
            continue;
        }
        if let Some(fmt) = MediaFormat::from_file_name(leaf) {
            if fmt == MediaFormat::Zip {
                continue;
            }
            if fmt == MediaFormat::Rom && (uncomp_size == 0 || uncomp_size > 16_384) {
                continue;
            }
            let prio = fmt.priority();
            if best.as_ref().map_or(true, |(bp, _, _)| prio < *bp) {
                best = Some((prio, leaf.to_string(), fmt));
            }
        }
    }
    best.map(|(_, name, fmt)| (name, fmt))
}

/// Extracts a `.zip` containing a ZX Spectrum Next `.nex` (plus any sibling esxDOS asset files)
/// into a stable cache directory so `jnext` can mount the extracted directory as its esxDOS root.
/// Returns `(extracted_nex_path, nex_bytes)`.
pub fn materialize_next_zip(
    zip_path: &Path,
    cache_root: &Path,
) -> Result<(std::path::PathBuf, Vec<u8>), String> {
    let raw = std::fs::read(zip_path)
        .map_err(|e| format!("Failed to read Next ZIP {}: {e}", zip_path.display()))?;
    let mut h: u64 = 0xcbf29ce484222325;
    for b in zip_path.to_string_lossy().to_lowercase().bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h ^= raw.len() as u64;
    let out_dir = cache_root.join("next_zip_runs").join(format!("{:016x}", h));
    std::fs::create_dir_all(&out_dir)
        .map_err(|e| format!("Failed to create Next ZIP cache dir: {e}"))?;

    let entries = extract_zip_entries(&raw)?;
    let mut found_nex: Option<(std::path::PathBuf, Vec<u8>)> = None;

    for (entry_name, data) in entries {
        let mut safe_rel = std::path::PathBuf::new();
        for comp in Path::new(&entry_name).components() {
            if let std::path::Component::Normal(os) = comp {
                let s = os.to_string_lossy();
                if !s.starts_with("._") && !s.starts_with('.') {
                    safe_rel.push(os);
                }
            }
        }
        if safe_rel.as_os_str().is_empty() {
            continue;
        }
        let dest = out_dir.join(&safe_rel);
        if let Some(parent) = dest.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(&dest, &data);

        let is_nex = dest
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(MediaFormat::from_file_name)
            == Some(MediaFormat::Nex);
        if is_nex && found_nex.is_none() {
            found_nex = Some((dest, data));
        }
    }

    found_nex.ok_or_else(|| {
        format!(
            "ZIP archive {} does not contain a .nex file",
            zip_path.display()
        )
    })
}

/// Extracts the highest-priority playable Spectrum file out of an in-memory `.zip` archive.
pub fn unwrap_zip_media(raw: &[u8]) -> Result<(String, Vec<u8>), String> {
    let entries = extract_zip_entries(raw)?;
    let mut best: Option<(u8, String, Vec<u8>)> = None;
    for (name, data) in entries {
        let leaf = Path::new(&name)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        if leaf.is_empty() || leaf.starts_with('.') || leaf.starts_with("._") {
            continue;
        }
        if let Some(fmt) = MediaFormat::from_file_name(&leaf) {
            if fmt == MediaFormat::Zip {
                continue;
            }
            let prio = fmt.priority();
            if best.as_ref().map_or(true, |(bp, _, _)| prio < *bp) {
                best = Some((prio, leaf, data));
            }
        }
    }
    best.map(|(_, n, d)| (n, d))
        .ok_or_else(|| "ZIP archive does not contain a supported 48K/128K/Next file".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pzx_and_csw_v1_into_tzx_blocks() {
        // Minimal PZX: PZXT + PULS (2 pulses of 2168 T) + PAUS (35000 T = 10ms)
        let mut pzx = Vec::new();
        pzx.extend_from_slice(b"PZXT");
        pzx.extend_from_slice(&2u32.to_le_bytes());
        pzx.extend_from_slice(&[1, 0]);
        pzx.extend_from_slice(b"PULS");
        pzx.extend_from_slice(&4u32.to_le_bytes());
        pzx.extend_from_slice(&2168u16.to_le_bytes());
        pzx.extend_from_slice(&2168u16.to_le_bytes());
        pzx.extend_from_slice(b"PAUS");
        pzx.extend_from_slice(&4u32.to_le_bytes());
        pzx.extend_from_slice(&35_000u32.to_le_bytes());

        let parsed = parse_pzx(&pzx).expect("valid PZX");
        assert!(parsed.blocks.len() >= 3);

        // Minimal CSW v1: 44100 Hz, RLE=1, two pulses of 27 samples (~2143 T each)
        let mut csw = vec![0u8; 32];
        csw[0..22].copy_from_slice(b"Compressed Square Wave");
        csw[22] = 0x1A;
        csw[23] = 1; // v1
        csw[24] = 1;
        csw[25..27].copy_from_slice(&44_100u16.to_le_bytes());
        csw[27] = 1; // RLE
        csw.extend_from_slice(&[27, 27]);
        let parsed_csw = parse_csw(&csw).expect("valid CSW v1");
        assert_eq!(parsed_csw.blocks.len(), 3);
    }

    #[test]
    fn parses_if2_rom_and_sp_snapshot() {
        let rom_bytes = vec![0xF3u8; 16384]; // DI
        let rom = parse_if2_rom(&rom_bytes).expect("valid 16K IF2 ROM");
        assert_eq!(rom[0], 0xF3);
        assert!(parse_if2_rom(&vec![0u8; 32768]).is_err());

        let mut sp = vec![0u8; 38 + 49_152];
        sp[0..2].copy_from_slice(b"SP");
        sp[12..14].copy_from_slice(&0x1234u16.to_le_bytes()); // AF
        sp[30..32].copy_from_slice(&0x8000u16.to_le_bytes()); // PC
        sp[34] = 5; // Cyan border
        sp[38] = 0xAA; // first byte of screen RAM
        let snap = parse_sp(&sp).expect("valid SP snapshot");
        assert_eq!(snap.pc, 0x8000);
        assert_eq!(snap.af, 0x1234);
        assert_eq!(snap.border, 5);
        assert_eq!(snap.ram_banks[5][0], 0xAA);
    }

    #[test]
    fn parses_scl_and_mdr_into_standard_tape_blocks() {
        // Minimal SCL with 1 CODE file ("GAME", start=0x8000, len=4, 1 sector)
        let mut scl = Vec::new();
        scl.extend_from_slice(b"SINCLAIR");
        scl.push(1); // 1 file
        scl.extend_from_slice(b"GAME    ");
        scl.push(b'C');
        scl.extend_from_slice(&0x8000u16.to_le_bytes());
        scl.extend_from_slice(&4u16.to_le_bytes());
        scl.push(1); // 1 sector (256 bytes)
        let mut sec = vec![0u8; 256];
        sec[0..4].copy_from_slice(&[0x3E, 0x55, 0xC9, 0x00]);
        scl.extend_from_slice(&sec);

        let parsed = parse_scl(&scl).expect("valid SCL");
        assert_eq!(parsed.code_blocks.len(), 1);
        assert_eq!(parsed.code_blocks[0].name, "GAME");
        assert_eq!(parsed.code_blocks[0].load_addr, 0x8000);
        assert_eq!(parsed.code_blocks[0].data, vec![0x3E, 0x55, 0xC9, 0x00]);

        // Minimal MDR with 1 sector containing 1 CODE file ("run", 3 bytes)
        let mut mdr = vec![0u8; 543];
        mdr[0] = 0x01; // hdflag valid
        mdr[15] = 0x02; // EOF data record
        mdr[16] = 0; // recnum 0
        mdr[17..19].copy_from_slice(&12u16.to_le_bytes()); // 9-byte hdr + 3 bytes data
        mdr[19..29].copy_from_slice(b"run       ");
        mdr[30] = 3; // CODE
        mdr[31..33].copy_from_slice(&3u16.to_le_bytes());
        mdr[33..35].copy_from_slice(&0x9000u16.to_le_bytes());
        mdr[39..42].copy_from_slice(&[0x11, 0x22, 0x33]);

        let parsed_mdr = parse_mdr(&mdr).expect("valid MDR");
        assert_eq!(parsed_mdr.code_blocks.len(), 1);
        assert_eq!(parsed_mdr.code_blocks[0].load_addr, 0x9000);
        assert_eq!(parsed_mdr.code_blocks[0].data, vec![0x11, 0x22, 0x33]);
    }
}

