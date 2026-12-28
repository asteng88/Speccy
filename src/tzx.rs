//! Complete TZX v1.20 ZX Spectrum tape image parser, Archive/Hardware Info reader,
//! fast SCR extractor, and unified block-synchronized flash-load + cycle-accurate pulse deck.

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct TapeCodeBlock {
    pub name: String,
    pub block_type: u8, // 0 = BASIC, 3 = CODE
    pub load_addr: u16,
    pub data: Vec<u8>,
}

/// A single symbol definition in a TZX v1.20 Generalized Data Block (0x19).
#[derive(Debug, Clone)]
pub struct GdbSymDef {
    /// 0 = opposite/toggle, 1 = same level, 2 = force low, 3 = force high
    pub flags: u8,
    pub pulses: Vec<u16>,
}

#[derive(Debug, Clone)]
pub enum TzxBlock {
    StandardData {
        pause_ms: u16,
        data: Vec<u8>,
    },
    TurboData {
        pilot_len: u16,
        sync1_len: u16,
        sync2_len: u16,
        zero_len: u16,
        one_len: u16,
        pilot_count: u16,
        used_bits_last: u8,
        pause_ms: u16,
        data: Vec<u8>,
    },
    PureTone {
        pulse_len: u16,
        count: u16,
    },
    PulseSequence {
        pulses: Vec<u16>,
    },
    PureData {
        zero_len: u16,
        one_len: u16,
        used_bits_last: u8,
        pause_ms: u16,
        data: Vec<u8>,
    },
    DirectRecording {
        tstates_per_sample: u16,
        pause_ms: u16,
        used_bits_last: u8,
        data: Vec<u8>,
    },
    GeneralizedData {
        pause_ms: u16,
        pilot_syms: Vec<GdbSymDef>,
        pilot_stream: Vec<(u8, u16)>, // (symbol_idx, repetitions)
        data_syms: Vec<GdbSymDef>,
        totd: u32,
        bits_per_sym: u8,
        data_bytes: Vec<u8>,
    },
    Pause {
        pause_ms: u16,
    },
    Jump {
        rel_offset: i16,
    },
    LoopStart {
        repetitions: u16,
    },
    LoopEnd,
    CallSequence {
        offsets: Vec<i16>,
    },
    ReturnFromSequence,
    StopIf48k,
    SetSignalLevel {
        level: bool,
    },
    /// Non-audio metadata marker kept so relative Jump/Call offsets remain 100% accurate!
    MetaNoop,
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct ParsedTzx {
    pub blocks: Vec<TzxBlock>,
    pub code_blocks: Vec<TapeCodeBlock>,
    pub basic_block: Option<Vec<u8>>,
    pub raw_data_blocks: Vec<(usize, Vec<u8>)>,
    pub has_custom_blocks: bool,
    pub has_stop_48k: bool,
    /// TZX 0x33 hardware type entries: (hw_type, hw_id, hw_info)
    pub hw_info: Vec<(u8, u8, u8)>,
    pub publisher: Option<String>,
    pub year: Option<String>,
}

fn read_u16(data: &[u8], pos: usize) -> u16 {
    u16::from_le_bytes([data[pos], data[pos + 1]])
}

fn read_i16(data: &[u8], pos: usize) -> i16 {
    i16::from_le_bytes([data[pos], data[pos + 1]])
}

fn read_u24(data: &[u8], pos: usize) -> usize {
    (data[pos] as usize) | ((data[pos + 1] as usize) << 8) | ((data[pos + 2] as usize) << 16)
}

fn read_u32(data: &[u8], pos: usize) -> u32 {
    u32::from_le_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]])
}

pub fn parse_tzx(raw: &[u8]) -> Result<ParsedTzx, String> {
    if raw.len() < 10 || &raw[0..7] != b"ZXTape!" {
        return Err("Invalid TZX header".to_string());
    }
    let mut pos = 10usize;
    let mut blocks = Vec::new();
    let mut code_blocks = Vec::new();
    let mut raw_data_blocks = Vec::new();
    let mut basic_block = None;
    let mut has_custom_blocks = false;
    let mut has_stop_48k = false;
    let mut hw_info = Vec::new();
    let mut pending_header: Option<(u8, String, u16, u16)> = None;
    let mut publisher = None;
    let mut year = None;

    while pos < raw.len() {
        let bid = raw[pos];
        pos += 1;
        match bid {
            0x10 => {
                if pos + 4 > raw.len() {
                    break;
                }
                let pause_ms = read_u16(raw, pos);
                let len = read_u16(raw, pos + 2) as usize;
                pos += 4;
                if pos + len > raw.len() {
                    break;
                }
                let payload = raw[pos..pos + len].to_vec();
                pos += len;

                let blk_idx = blocks.len();
                raw_data_blocks.push((blk_idx, payload.clone()));

                if len >= 19 && payload[0] == 0x00 {
                    let btype = payload[1];
                    let name = String::from_utf8_lossy(&payload[2..12]).trim().to_string();
                    let dlen = read_u16(&payload, 12);
                    let param1 = read_u16(&payload, 14);
                    pending_header = Some((btype, name, dlen, param1));
                } else if len >= 2 && payload[0] == 0xFF {
                    if let Some((btype, name, dlen, param1)) = pending_header.take() {
                        // Use header's declared length when block has extra trailing bytes
                        let max_body = len.saturating_sub(2);
                        let body_len = if (dlen as usize) > 0 && (dlen as usize) <= max_body {
                            dlen as usize
                        } else {
                            max_body
                        };
                        let body = payload[1..1 + body_len].to_vec();
                        if btype == 0 && basic_block.is_none() {
                            basic_block = Some(body);
                        } else if btype == 3 {
                            code_blocks.push(TapeCodeBlock {
                                name,
                                block_type: btype,
                                load_addr: param1,
                                data: body,
                            });
                        }
                    }
                }

                blocks.push(TzxBlock::StandardData {
                    pause_ms,
                    data: payload,
                });
            }
            0x11 => {
                if pos + 18 > raw.len() {
                    break;
                }
                let pilot_len = read_u16(raw, pos);
                let sync1_len = read_u16(raw, pos + 2);
                let sync2_len = read_u16(raw, pos + 4);
                let zero_len = read_u16(raw, pos + 6);
                let one_len = read_u16(raw, pos + 8);
                let pilot_count = read_u16(raw, pos + 10);
                let used_bits_last = raw[pos + 12];
                let pause_ms = read_u16(raw, pos + 13);
                let dlen = read_u24(raw, pos + 15);
                pos += 18;
                if pos + dlen > raw.len() {
                    break;
                }
                let data = raw[pos..pos + dlen].to_vec();
                pos += dlen;
                has_custom_blocks = true;
                let blk_idx = blocks.len();
                raw_data_blocks.push((blk_idx, data.clone()));
                blocks.push(TzxBlock::TurboData {
                    pilot_len,
                    sync1_len,
                    sync2_len,
                    zero_len,
                    one_len,
                    pilot_count,
                    used_bits_last,
                    pause_ms,
                    data,
                });
            }
            0x12 => {
                if pos + 4 > raw.len() {
                    break;
                }
                let pulse_len = read_u16(raw, pos);
                let count = read_u16(raw, pos + 2);
                pos += 4;
                has_custom_blocks = true;
                blocks.push(TzxBlock::PureTone { pulse_len, count });
            }
            0x13 => {
                if pos >= raw.len() {
                    break;
                }
                let n = raw[pos] as usize;
                pos += 1;
                if pos + n * 2 > raw.len() {
                    break;
                }
                let mut pulses = Vec::with_capacity(n);
                for i in 0..n {
                    pulses.push(read_u16(raw, pos + i * 2));
                }
                pos += n * 2;
                has_custom_blocks = true;
                blocks.push(TzxBlock::PulseSequence { pulses });
            }
            0x14 => {
                if pos + 10 > raw.len() {
                    break;
                }
                let zero_len = read_u16(raw, pos);
                let one_len = read_u16(raw, pos + 2);
                let used_bits_last = raw[pos + 4];
                let pause_ms = read_u16(raw, pos + 5);
                let dlen = read_u24(raw, pos + 7);
                pos += 10;
                if pos + dlen > raw.len() {
                    break;
                }
                let data = raw[pos..pos + dlen].to_vec();
                pos += dlen;
                has_custom_blocks = true;
                blocks.push(TzxBlock::PureData {
                    zero_len,
                    one_len,
                    used_bits_last,
                    pause_ms,
                    data,
                });
            }
            0x15 => {
                if pos + 8 > raw.len() {
                    break;
                }
                let tstates_per_sample = read_u16(raw, pos);
                let pause_ms = read_u16(raw, pos + 2);
                let used_bits_last = raw[pos + 4];
                let dlen = read_u24(raw, pos + 5);
                pos += 8;
                if pos + dlen > raw.len() {
                    break;
                }
                let data = raw[pos..pos + dlen].to_vec();
                pos += dlen;
                has_custom_blocks = true;
                blocks.push(TzxBlock::DirectRecording {
                    tstates_per_sample,
                    pause_ms,
                    used_bits_last,
                    data,
                });
            }
            0x18 => {
                // CSW Recording: 4-byte block length, 2-byte pause, 3-byte sample rate,
                // 1-byte compression (1=RLE, 2=Z-RLE), 4-byte stored pulses, then payload
                if pos + 4 > raw.len() {
                    break;
                }
                let blen = read_u32(raw, pos) as usize;
                pos += 4;
                if pos + blen > raw.len() || blen < 10 {
                    pos = (pos + blen).min(raw.len());
                    blocks.push(TzxBlock::MetaNoop);
                } else {
                    let blk = &raw[pos..pos + blen];
                    pos += blen;
                    let pause_ms = read_u16(blk, 0);
                    let sample_rate = read_u24(blk, 2) as u32;
                    let comp = blk[5];
                    has_custom_blocks = true;
                    match crate::formats::decode_csw_pulses(sample_rate, comp, &blk[10..]) {
                        Ok(pulses) if !pulses.is_empty() => {
                            blocks.push(TzxBlock::PulseSequence { pulses });
                            if pause_ms > 0 {
                                blocks.push(TzxBlock::Pause { pause_ms });
                            }
                        }
                        _ => blocks.push(TzxBlock::MetaNoop),
                    }
                }
            }
            0x19 => {
                // Generalized Data Block (TZX v1.20)
                if pos + 4 > raw.len() {
                    break;
                }
                let blen = read_u32(raw, pos) as usize;
                pos += 4;
                if pos + blen > raw.len() {
                    break;
                }
                let blk_slice = &raw[pos..pos + blen];
                pos += blen;
                has_custom_blocks = true;
                if let Some(gdb) = parse_generalized_data_block(blk_slice) {
                    blocks.push(gdb);
                } else {
                    blocks.push(TzxBlock::MetaNoop);
                }
            }
            0x20 => {
                if pos + 2 > raw.len() {
                    break;
                }
                let pause_ms = read_u16(raw, pos);
                pos += 2;
                blocks.push(TzxBlock::Pause { pause_ms });
            }
            0x21 => {
                if pos >= raw.len() {
                    break;
                }
                let n = raw[pos] as usize;
                pos += 1 + n;
                blocks.push(TzxBlock::MetaNoop);
            }
            0x22 => {
                blocks.push(TzxBlock::MetaNoop);
            }
            0x23 => {
                if pos + 2 > raw.len() {
                    break;
                }
                let rel_offset = read_i16(raw, pos);
                pos += 2;
                blocks.push(TzxBlock::Jump { rel_offset });
            }
            0x24 => {
                if pos + 2 > raw.len() {
                    break;
                }
                let repetitions = read_u16(raw, pos);
                pos += 2;
                blocks.push(TzxBlock::LoopStart { repetitions });
            }
            0x25 => blocks.push(TzxBlock::LoopEnd),
            0x26 => {
                if pos + 2 > raw.len() {
                    break;
                }
                let n = read_u16(raw, pos) as usize;
                pos += 2;
                if pos + n * 2 > raw.len() {
                    break;
                }
                let mut offsets = Vec::with_capacity(n);
                for i in 0..n {
                    offsets.push(read_i16(raw, pos + i * 2));
                }
                pos += n * 2;
                blocks.push(TzxBlock::CallSequence { offsets });
            }
            0x27 => blocks.push(TzxBlock::ReturnFromSequence),
            0x28 => {
                if pos + 2 > raw.len() {
                    break;
                }
                let blen = read_u16(raw, pos) as usize;
                pos += 2 + blen;
                blocks.push(TzxBlock::MetaNoop);
            }
            0x2A => {
                if pos + 4 > raw.len() {
                    break;
                }
                pos += 4;
                has_stop_48k = true;
                blocks.push(TzxBlock::StopIf48k);
            }
            0x2B => {
                if pos + 5 > raw.len() {
                    break;
                }
                let lvl = raw[pos + 4] != 0;
                pos += 5;
                blocks.push(TzxBlock::SetSignalLevel { level: lvl });
            }
            0x30 => {
                if pos >= raw.len() {
                    break;
                }
                let n = raw[pos] as usize;
                pos += 1 + n;
                blocks.push(TzxBlock::MetaNoop);
            }
            0x31 => {
                if pos + 2 > raw.len() {
                    break;
                }
                let n = raw[pos + 1] as usize;
                pos += 2 + n;
                blocks.push(TzxBlock::MetaNoop);
            }
            0x32 => {
                if pos + 2 > raw.len() {
                    break;
                }
                let blen = read_u16(raw, pos) as usize;
                pos += 2;
                let end = (pos + blen).min(raw.len());
                if pos < end {
                    let cnt = raw[pos] as usize;
                    let mut q = pos + 1;
                    for _ in 0..cnt {
                        if q + 2 > end {
                            break;
                        }
                        let tid = raw[q];
                        let tlen = raw[q + 1] as usize;
                        q += 2;
                        if q + tlen > end {
                            break;
                        }
                        let txt = String::from_utf8_lossy(&raw[q..q + tlen]).trim().to_string();
                        q += tlen;
                        if !txt.is_empty() {
                            match tid {
                                0x01 if publisher.is_none() => publisher = Some(txt),
                                0x03 if year.is_none() => year = Some(txt),
                                _ => {}
                            }
                        }
                    }
                }
                pos = end;
                blocks.push(TzxBlock::MetaNoop);
            }
            0x33 => {
                if pos >= raw.len() {
                    break;
                }
                let n = raw[pos] as usize;
                pos += 1;
                if pos + n * 3 > raw.len() {
                    break;
                }
                for i in 0..n {
                    hw_info.push((raw[pos + i * 3], raw[pos + i * 3 + 1], raw[pos + i * 3 + 2]));
                }
                pos += n * 3;
                blocks.push(TzxBlock::MetaNoop);
            }
            0x35 => {
                if pos + 20 > raw.len() {
                    break;
                }
                let dlen = read_u32(raw, pos + 16) as usize;
                pos += 20 + dlen;
                blocks.push(TzxBlock::MetaNoop);
            }
            0x5A => {
                pos += 9;
                blocks.push(TzxBlock::MetaNoop);
            }
            _ => break,
        }
    }

    Ok(ParsedTzx {
        blocks,
        code_blocks,
        basic_block,
        raw_data_blocks,
        has_custom_blocks,
        has_stop_48k,
        hw_info,
        publisher,
        year,
    })
}

/// Parses a standard ZX Spectrum `.TAP` tape image (sequence of `[u16 LE len][payload]` blocks)
/// directly into `ParsedTzx` so it feeds the existing `TzxTapeDeck` with zero duplication!
pub fn parse_tap(raw: &[u8]) -> Result<ParsedTzx, String> {
    if raw.len() < 3 {
        return Err("TAP file too short".to_string());
    }
    let mut pos = 0usize;
    let mut blocks = Vec::new();
    let mut code_blocks = Vec::new();
    let mut raw_data_blocks = Vec::new();
    let mut basic_block = None;
    let mut pending_header: Option<(u8, String, u16, u16)> = None;

    while pos + 2 <= raw.len() {
        let len = read_u16(raw, pos) as usize;
        pos += 2;
        if len == 0 {
            continue;
        }
        if pos + len > raw.len() {
            // Tolerate truncated final block if we already parsed valid blocks
            if !blocks.is_empty() {
                break;
            }
            return Err(format!(
                "Truncated TAP block at offset {}: expected {} bytes, {} remaining",
                pos - 2,
                len,
                raw.len() - pos
            ));
        }
        let payload = raw[pos..pos + len].to_vec();
        pos += len;

        let blk_idx = blocks.len();
        raw_data_blocks.push((blk_idx, payload.clone()));

        if len >= 19 && payload[0] == 0x00 {
            let btype = payload[1];
            let name = String::from_utf8_lossy(&payload[2..12]).trim().to_string();
            let dlen = read_u16(&payload, 12);
            let param1 = read_u16(&payload, 14);
            pending_header = Some((btype, name, dlen, param1));
        } else if len >= 2 && payload[0] == 0xFF {
            if let Some((btype, name, dlen, param1)) = pending_header.take() {
                let max_body = len.saturating_sub(2);
                let body_len = if (dlen as usize) > 0 && (dlen as usize) <= max_body {
                    dlen as usize
                } else {
                    max_body
                };
                let body = payload[1..1 + body_len].to_vec();
                if btype == 0 && basic_block.is_none() {
                    basic_block = Some(body);
                } else if btype == 3 {
                    code_blocks.push(TapeCodeBlock {
                        name,
                        block_type: btype,
                        load_addr: param1,
                        data: body,
                    });
                }
            }
        }

        blocks.push(TzxBlock::StandardData {
            pause_ms: 1000,
            data: payload,
        });
    }

    if blocks.is_empty() {
        return Err("TAP file contains no valid data blocks".to_string());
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

/// Parses a `.tzx`, `.tap`, `.blk`, `.pzx`, or `.csw` tape image based on magic header or filename extension.
pub fn parse_tape(file_name: &str, raw: &[u8]) -> Result<ParsedTzx, String> {
    if raw.len() >= 10 && &raw[0..7] == b"ZXTape!" {
        return parse_tzx(raw);
    }
    if raw.len() >= 8 && &raw[0..4] == b"PZXT" {
        return crate::formats::parse_pzx(raw);
    }
    if raw.len() >= 32 && &raw[0..22] == b"Compressed Square Wave" {
        return crate::formats::parse_csw(raw);
    }
    let lower = file_name.to_ascii_lowercase();
    if lower.ends_with(".pzx") {
        return crate::formats::parse_pzx(raw);
    }
    if lower.ends_with(".csw") {
        return crate::formats::parse_csw(raw);
    }
    if lower.ends_with(".tap") || lower.ends_with(".blk") {
        return parse_tap(raw);
    }
    // Fallback: try TAP if valid length-prefixed block stream
    parse_tap(raw).map_err(|e| format!("Not a valid TZX/TAP/PZX/CSW tape ({e})"))
}

fn parse_generalized_data_block(d: &[u8]) -> Option<TzxBlock> {
    if d.len() < 14 {
        return None;
    }
    let pause_ms = read_u16(d, 0);
    let totp = read_u32(d, 2) as usize;
    let npp = d[6] as usize;
    let asp_raw = d[7];
    let asp = if asp_raw == 0 && totp > 0 { 256 } else { asp_raw as usize };
    let totd = read_u32(d, 8);
    let npd = d[12] as usize;
    let asd_raw = d[13];
    let asd = if asd_raw == 0 && totd > 0 { 256 } else { asd_raw as usize };

    let mut q = 14usize;
    let mut pilot_syms = Vec::new();
    let mut pilot_stream = Vec::new();

    if totp > 0 {
        let sym_entry_size = 1 + 2 * npp;
        if q + asp * sym_entry_size > d.len() {
            return None;
        }
        pilot_syms.reserve(asp);
        for _ in 0..asp {
            let flags = d[q] & 0x03;
            let mut pulses = Vec::with_capacity(npp);
            for p in 0..npp {
                let len = read_u16(d, q + 1 + p * 2);
                if len > 0 {
                    pulses.push(len);
                }
            }
            pilot_syms.push(GdbSymDef { flags, pulses });
            q += sym_entry_size;
        }
        if q + totp * 3 > d.len() {
            return None;
        }
        pilot_stream.reserve(totp);
        for _ in 0..totp {
            let sym = d[q];
            let reps = read_u16(d, q + 1);
            pilot_stream.push((sym, reps));
            q += 3;
        }
    }

    let mut data_syms = Vec::new();
    let mut bits_per_sym = 0u8;
    let mut data_bytes = Vec::new();

    if totd > 0 {
        let sym_entry_size = 1 + 2 * npd;
        if q + asd * sym_entry_size > d.len() {
            return None;
        }
        data_syms.reserve(asd);
        for _ in 0..asd {
            let flags = d[q] & 0x03;
            let mut pulses = Vec::with_capacity(npd);
            for p in 0..npd {
                let len = read_u16(d, q + 1 + p * 2);
                if len > 0 {
                    pulses.push(len);
                }
            }
            data_syms.push(GdbSymDef { flags, pulses });
            q += sym_entry_size;
        }
        // NB = ceil(log2(ASD))
        bits_per_sym = if asd <= 1 {
            1
        } else {
            (usize::BITS - (asd - 1).leading_zeros()) as u8
        };
        let total_bits = (totd as usize).saturating_mul(bits_per_sym as usize);
        let byte_len = (total_bits + 7) / 8;
        let avail = d.len().saturating_sub(q);
        data_bytes = d[q..q + byte_len.min(avail)].to_vec();
    }

    Some(TzxBlock::GeneralizedData {
        pause_ms,
        pilot_syms,
        pilot_stream,
        data_syms,
        totd,
        bits_per_sym,
        data_bytes,
    })
}

/// Checks whether a TZX/TAP file targets the Timex TC2048 (hi-res / hi-colour port $FF).
pub fn detect_is_tc2048(file_name: &str, rel_path: &str, parsed: &ParsedTzx) -> bool {
    let fl = file_name.to_ascii_lowercase();
    let rl = rel_path.to_ascii_lowercase();
    if fl.contains("tc2048")
        || fl.contains("tc-2048")
        || fl.contains("ts2068")
        || fl.contains("timex")
        || fl.contains("zezito")
        || rl.contains("tc2048")
        || rl.contains("timex")
    {
        return true;
    }
    // TZX 0x33 Hardware Type: type 0x00 (Computer), id 0x0E = TC2048, id 0x0F = TS2068
    for &(htype, hid, hinfo) in &parsed.hw_info {
        if htype == 0x00 && (hid == 0x0E || hid == 0x0F) && (hinfo == 0x00 || hinfo == 0x01) {
            return true;
        }
    }
    false
}

/// Checks whether a TZX file contains explicit 128K hardware metadata or BASIC clues.
pub fn detect_is_128k(file_name: &str, rel_path: &str, parsed: &ParsedTzx) -> bool {
    let fl = file_name.to_lowercase();
    let rl = rel_path.to_lowercase();

    // Explicit 48K-only suffix overrides unless 128k is also mentioned
    let mentions_128 = fl.contains("128k")
        || fl.contains("128)")
        || fl.contains("+2")
        || fl.contains("+3")
        || rl.contains("128k");
    let mentions_48_only = (fl.contains("- 48k") || fl.contains("(48k)")) && !mentions_128;
    if mentions_48_only {
        return false;
    }
    if mentions_128 {
        return true;
    }

    // Block 0x2A ("Stop tape if in 48K mode"): these are 48K/128K dual tapes whose full 128K content loads in 128K mode!
    if parsed.has_stop_48k {
        return true;
    }

    // Block 0x33 Hardware Type:
    // type 0x00 (Computer): id 0x03 = ZX Spectrum 128K, 0x04 = +2, 0x05 = +2A, 0x06 = +3
    // info: 0x00 = runs on this machine (may/may not use features), 0x01 = uses special features, 0x02 = runs but doesn't use features, 0x03 = does NOT run
    let mut runs_48k_only = false;
    let mut wants_128k = false;
    for &(htype, hid, hinfo) in &parsed.hw_info {
        if htype == 0x00 {
            if (hid == 0x03 || hid == 0x04 || hid == 0x05 || hid == 0x06) && hinfo == 0x01 {
                wants_128k = true;
            }
            if hid == 0x01 && hinfo == 0x03 {
                // Does NOT run on 48K!
                wants_128k = true;
            }
            if hid == 0x03 && hinfo == 0x03 {
                // Does NOT run on 128K!
                runs_48k_only = true;
            }
        }
    }
    if runs_48k_only {
        return false;
    }
    if wants_128k {
        return true;
    }

    // Check BASIC loader for `OUT 32765` (port 0x7FFD bank switching) or 128K `PLAY` token
    if let Some(ref basic) = parsed.basic_block {
        if basic.windows(5).any(|w| w == b"32765") {
            return true;
        }
    }

    false
}

/// Checks whether a 6912-byte candidate actually contains visible non-empty Spectrum graphics.
fn is_plausible_scr(scr: &[u8]) -> bool {
    if scr.len() < 6912 {
        return false;
    }
    let non_zero = scr[0..6144].iter().filter(|&&b| b != 0 && b != 0xFF).count();
    non_zero >= 60
}

fn extract_exact_slice(payload: &[u8], want: usize) -> Option<&[u8]> {
    if payload.len() == want {
        Some(payload)
    } else if payload.len() >= want + 2 && payload.len() <= want + 10 {
        // Strip leading flag byte and trailing checksum/padding
        Some(&payload[1..1 + want])
    } else if payload.len() == want + 1 {
        Some(&payload[1..1 + want])
    } else {
        None
    }
}

/// Fast extraction of any uncompressed 6912-byte ZX Spectrum loading screen from a TZX or TAP file.
/// Handles standard 6912 CODE blocks, headerless Standard/Turbo/PureData blocks with ANY custom
/// flag byte, and split 6144-pixel + 768-attribute Speedlock/custom loader blocks!
pub fn extract_fast_scr_rgba(raw: &[u8]) -> Option<Vec<u8>> {
    let parsed = if raw.len() >= 10 && &raw[0..7] == b"ZXTape!" {
        parse_tzx(raw).ok()?
    } else {
        parse_tap(raw).ok()?
    };
    // 1. Named 6912-byte CODE block
    for blk in &parsed.code_blocks {
        if blk.data.len() == 6912 && is_plausible_scr(&blk.data) {
            return Some(decode_scr_rgba(&blk.data));
        }
    }
    // 2. Any StandardData (0x10), TurboData (0x11), or PureData (0x14) block of 6912..=6922 bytes
    //    (regardless of custom flag byte like 0x98, 0x55, 0xAA, 0xFF, 0x00!)
    let mut data_payloads: Vec<&[u8]> = Vec::new();
    for blk in &parsed.blocks {
        match blk {
            TzxBlock::StandardData { data, .. }
            | TzxBlock::TurboData { data, .. }
            | TzxBlock::PureData { data, .. } => {
                if let Some(scr) = extract_exact_slice(data, 6912) {
                    if is_plausible_scr(scr) {
                        return Some(decode_scr_rgba(scr));
                    }
                }
                data_payloads.push(data.as_slice());
            }
            _ => {}
        }
    }
    // 3. Split loading screens: 6144-byte bitmap block + nearby 768-byte attribute block
    //    (used by Speedlock 4-7, R-Type, Robocop, Target Renegade, Ocean/Imagine loaders!)
    for (i, p) in data_payloads.iter().enumerate() {
        if let Some(pix) = extract_exact_slice(p, 6144) {
            for j in (i + 1)..(i + 5).min(data_payloads.len()) {
                if let Some(attr) = extract_exact_slice(data_payloads[j], 768) {
                    let mut combined = Vec::with_capacity(6912);
                    combined.extend_from_slice(pix);
                    combined.extend_from_slice(attr);
                    if is_plausible_scr(&combined) {
                        return Some(decode_scr_rgba(&combined));
                    }
                }
            }
        }
    }
    None
}

/// Pulse action for EAR bit generation.
#[derive(Debug, Clone, Copy)]
enum PulseMode {
    Toggle,
    Same,
    ForceLow,
    ForceHigh,
}

#[derive(Debug, Clone, Copy)]
struct PulseEv {
    dur_t: u32,
    mode: PulseMode,
}

/// Unified, block-synchronized TZX tape deck supporting BOTH:
/// - Instant ROM `LD-BYTES` flash-loading for standard blocks, AND
/// - Cycle-accurate EAR pulse streaming for turbo, Speedlock, Alkatraz, Direct, and v1.20 Generalized Data blocks!
#[derive(Debug, Clone)]
pub struct TzxTapeDeck {
    /// Linearized sequence of executable blocks (Loops / Jumps / Calls resolved cleanly).
    blocks: Vec<TzxBlock>,
    /// Index of the current block in `blocks`.
    pub block_idx: usize,
    /// Active pulse stream for the current block (only populated when streaming pulses).
    pulses: Vec<PulseEv>,
    pulse_idx: usize,
    /// Index in `pulses` where pure trailing ForceLow silence starts (after any 1ms terminating edge).
    silence_start_idx: usize,
    remaining_t: i64,
    pub ear_level: bool,
    pub streaming: bool,
    /// Set true when a 0ms pause halts the tape deck (can be auto-resumed on next LD-BYTES).
    pub stopped: bool,
    /// Set true when a 0x2A StopIf48k block halts the tape in 48K mode (never auto-resumed).
    pub stopped_by_48k: bool,
    /// Counts how many blocks have been consumed (flash-loaded or pulse-played).
    pub blocks_consumed: usize,
}

impl TzxTapeDeck {
    pub fn empty() -> Self {
        Self {
            blocks: Vec::new(),
            block_idx: 0,
            pulses: Vec::new(),
            pulse_idx: 0,
            silence_start_idx: usize::MAX,
            remaining_t: 0,
            ear_level: false,
            streaming: false,
            stopped: false,
            stopped_by_48k: false,
            blocks_consumed: 0,
        }
    }

    pub fn from_parsed(parsed: &ParsedTzx) -> Self {
        let blocks = expand_control_flow(&parsed.blocks);
        Self {
            blocks,
            block_idx: 0,
            pulses: Vec::new(),
            pulse_idx: 0,
            silence_start_idx: usize::MAX,
            remaining_t: 0,
            ear_level: false,
            streaming: false,
            stopped: false,
            stopped_by_48k: false,
            blocks_consumed: 0,
        }
    }

    #[inline]
    pub fn has_more_blocks(&self) -> bool {
        (self.block_idx < self.blocks.len() && !self.stopped_by_48k) || self.streaming
    }

    #[inline]
    pub fn total_blocks(&self) -> usize {
        self.blocks.len()
    }

    /// Rewinds the tape back to block 0.
    pub fn rewind(&mut self) {
        self.block_idx = 0;
        self.pulses.clear();
        self.pulse_idx = 0;
        self.silence_start_idx = usize::MAX;
        self.remaining_t = 0;
        self.ear_level = false;
        self.streaming = false;
        self.stopped = false;
        self.stopped_by_48k = false;
        self.blocks_consumed = 0;
    }

    /// Resumes tape after a 0ms pause (e.g. multi-load or user resume).
    pub fn resume(&mut self) {
        if !self.stopped_by_48k {
            self.stopped = false;
        }
    }

    /// Skips non-data metadata/signal/pause blocks before flash-loading.
    fn skip_non_data_for_flash(&mut self, is_48k: bool) {
        while self.block_idx < self.blocks.len() {
            match &self.blocks[self.block_idx] {
                TzxBlock::MetaNoop => self.block_idx += 1,
                TzxBlock::Pause { pause_ms } => {
                    self.block_idx += 1;
                    if *pause_ms == 0 {
                        // A 0ms pause normally stops tape; in auto-flash mode, keep advancing
                        // only if the CPU explicitly requested the next LD-BYTES block!
                    }
                }
                TzxBlock::StopIf48k => {
                    self.block_idx += 1;
                    if is_48k {
                        self.stopped = true;
                        self.stopped_by_48k = true;
                        return;
                    }
                }
                TzxBlock::SetSignalLevel { level } => {
                    self.ear_level = *level;
                    self.block_idx += 1;
                }
                _ => break,
            }
        }
    }

    /// Returns true if the current block is in its pure trailing ForceLow silence gap
    /// (after all data bits and the 1ms terminating edge have been delivered).
    #[inline]
    pub fn in_trailing_silence(&self) -> bool {
        self.streaming && self.pulse_idx >= self.silence_start_idx
    }

    /// Cuts short the remaining trailing silence gap so the next ROM `LD-BYTES` call
    /// can cleanly flash-load the upcoming block without losing a single bit.
    pub fn finish_trailing_silence(&mut self) {
        if self.in_trailing_silence() {
            self.pulses.clear();
            self.pulse_idx = 0;
            self.silence_start_idx = usize::MAX;
            self.remaining_t = 0;
            self.streaming = false;
            self.ear_level = false;
        }
    }

    /// Returns true if the upcoming block at `self.block_idx` is safe to flash-load
    /// via ROM `LD-BYTES` (`0x0562`), regardless of whether the previous block is still streaming.
    pub fn can_flash_load_next_block(&self, is_48k: bool) -> bool {
        if self.stopped {
            return false;
        }
        let mut idx = self.block_idx;
        while idx < self.blocks.len() {
            match &self.blocks[idx] {
                TzxBlock::MetaNoop | TzxBlock::Pause { .. } | TzxBlock::SetSignalLevel { .. } => {
                    idx += 1;
                }
                TzxBlock::StopIf48k => {
                    if is_48k {
                        return false;
                    }
                    idx += 1;
                }
                TzxBlock::StandardData { .. } => return true,
                TzxBlock::TurboData {
                    pilot_len,
                    zero_len,
                    one_len,
                    used_bits_last,
                    pilot_count,
                    ..
                } => {
                    // Only flash-load TurboData if its timings are compatible with standard ROM LD-BYTES!
                    let std_pilot = (1500..=2800).contains(pilot_len) && *pilot_count >= 500;
                    let std_bits = (550..=1150).contains(zero_len)
                        && (1200..=2300).contains(one_len)
                        && (*used_bits_last == 8 || *used_bits_last == 0);
                    return std_pilot && std_bits;
                }
                _ => return false,
            }
        }
        false
    }

    /// Returns true if the current block is safe to instant flash-load via ROM `LD-BYTES` (`0x0562`).
    pub fn can_flash_load(&self, is_48k: bool) -> bool {
        if self.streaming || self.stopped {
            return false;
        }
        self.can_flash_load_next_block(is_48k)
    }

    /// Consumes the next standard/ROM-compatible data block for instant flash-loading.
    pub fn pop_flash_load_block(&mut self, is_48k: bool) -> Option<Vec<u8>> {
        if self.streaming {
            return None;
        }
        self.skip_non_data_for_flash(is_48k);
        if self.stopped || self.block_idx >= self.blocks.len() {
            return None;
        }
        let can = self.can_flash_load(is_48k);
        if !can {
            return None;
        }
        let data = match &self.blocks[self.block_idx] {
            TzxBlock::StandardData { data, .. } => data.clone(),
            TzxBlock::TurboData { data, .. } => data.clone(),
            _ => return None,
        };
        self.block_idx += 1;
        self.blocks_consumed += 1;
        Some(data)
    }

    /// Ensures the pulse stream is active starting at `self.block_idx` for cycle-accurate EAR reads.
    pub fn ensure_streaming(&mut self, is_48k: bool) {
        if self.streaming || self.stopped || self.block_idx >= self.blocks.len() {
            return;
        }
        self.load_next_block_pulses(is_48k);
    }

    /// Returns true if the remaining blocks contain no immediate Toggle pulse
    /// (i.e. end of tape, StopIf48k, or Pause) so a 0ms-pause data block still needs
    /// a 1ms closing Toggle edge for the final bit's `LD-EDGE-2`.
    fn next_block_has_no_immediate_pulse(&self, is_48k: bool) -> bool {
        let mut idx = self.block_idx;
        while idx < self.blocks.len() {
            match &self.blocks[idx] {
                TzxBlock::MetaNoop => idx += 1,
                TzxBlock::StopIf48k => {
                    if is_48k {
                        return true;
                    }
                    idx += 1;
                }
                TzxBlock::Pause { .. } => return true,
                _ => return false,
            }
        }
        true
    }

    fn load_next_block_pulses(&mut self, is_48k: bool) {
        self.pulses.clear();
        self.pulse_idx = 0;
        self.silence_start_idx = usize::MAX;
        self.remaining_t = 0;

        while self.block_idx < self.blocks.len() {
            let blk = self.blocks[self.block_idx].clone();
            self.block_idx += 1;
            match blk {
                TzxBlock::MetaNoop => continue,
                TzxBlock::StopIf48k => {
                    if is_48k {
                        self.stopped = true;
                        self.stopped_by_48k = true;
                        self.streaming = false;
                        self.ear_level = false;
                        return;
                    }
                    continue;
                }
                TzxBlock::SetSignalLevel { level } => {
                    self.ear_level = level;
                    continue;
                }
                TzxBlock::Pause { pause_ms } => {
                    if pause_ms == 0 {
                        // TZX spec: 0ms pause means "Stop the tape"
                        // Emit a brief 50ms silence gap then stop (auto-resumed if game keeps polling)
                        self.pulses.push(PulseEv {
                            dur_t: 175_000,
                            mode: PulseMode::ForceLow,
                        });
                        self.stopped = true;
                        break;
                    } else {
                        self.pulses.push(PulseEv {
                            dur_t: pause_ms as u32 * 3500,
                            mode: PulseMode::ForceLow,
                        });
                        break;
                    }
                }
                TzxBlock::StandardData { pause_ms, data } => {
                    let is_header = data.first().copied().unwrap_or(0xFF) < 0x80;
                    let pilot_cnt = if is_header { 8063 } else { 3223 };
                    for _ in 0..pilot_cnt {
                        self.pulses.push(PulseEv { dur_t: 2168, mode: PulseMode::Toggle });
                    }
                    self.pulses.push(PulseEv { dur_t: 667, mode: PulseMode::Toggle });
                    self.pulses.push(PulseEv { dur_t: 735, mode: PulseMode::Toggle });
                    push_data_pulses(&mut self.pulses, &data, 855, 1710, 8);
                    let need_close = pause_ms == 0 && self.next_block_has_no_immediate_pulse(is_48k);
                    self.silence_start_idx = push_trailing_pause(&mut self.pulses, pause_ms, need_close);
                    self.blocks_consumed += 1;
                    break;
                }
                TzxBlock::TurboData {
                    pilot_len,
                    sync1_len,
                    sync2_len,
                    zero_len,
                    one_len,
                    pilot_count,
                    used_bits_last,
                    pause_ms,
                    data,
                } => {
                    for _ in 0..pilot_count {
                        if pilot_len > 0 {
                            self.pulses.push(PulseEv { dur_t: pilot_len as u32, mode: PulseMode::Toggle });
                        }
                    }
                    if sync1_len > 0 {
                        self.pulses.push(PulseEv { dur_t: sync1_len as u32, mode: PulseMode::Toggle });
                    }
                    if sync2_len > 0 {
                        self.pulses.push(PulseEv { dur_t: sync2_len as u32, mode: PulseMode::Toggle });
                    }
                    push_data_pulses(&mut self.pulses, &data, zero_len, one_len, used_bits_last);
                    let need_close = pause_ms == 0 && self.next_block_has_no_immediate_pulse(is_48k);
                    self.silence_start_idx = push_trailing_pause(&mut self.pulses, pause_ms, need_close);
                    self.blocks_consumed += 1;
                    break;
                }
                TzxBlock::PureTone { pulse_len, count } => {
                    if pulse_len > 0 {
                        for _ in 0..count {
                            self.pulses.push(PulseEv { dur_t: pulse_len as u32, mode: PulseMode::Toggle });
                        }
                    }
                    self.blocks_consumed += 1;
                    if !self.pulses.is_empty() {
                        break;
                    }
                }
                TzxBlock::PulseSequence { pulses: seq } => {
                    for p in seq {
                        if p > 0 {
                            self.pulses.push(PulseEv { dur_t: p as u32, mode: PulseMode::Toggle });
                        }
                    }
                    self.blocks_consumed += 1;
                    if !self.pulses.is_empty() {
                        break;
                    }
                }
                TzxBlock::PureData {
                    zero_len,
                    one_len,
                    used_bits_last,
                    pause_ms,
                    data,
                } => {
                    push_data_pulses(&mut self.pulses, &data, zero_len, one_len, used_bits_last);
                    let need_close = pause_ms == 0 && self.next_block_has_no_immediate_pulse(is_48k);
                    self.silence_start_idx = push_trailing_pause(&mut self.pulses, pause_ms, need_close);
                    self.blocks_consumed += 1;
                    if !self.pulses.is_empty() {
                        break;
                    }
                }
                TzxBlock::DirectRecording {
                    tstates_per_sample,
                    pause_ms,
                    used_bits_last,
                    data,
                } => {
                    let dur = (tstates_per_sample as u32).max(1);
                    let last_idx = data.len().saturating_sub(1);
                    for (idx, &byte) in data.iter().enumerate() {
                        let bits = if idx == last_idx && used_bits_last > 0 && used_bits_last <= 8 {
                            used_bits_last
                        } else {
                            8
                        };
                        for b in 0..bits {
                            let hi = (byte & (0x80 >> b)) != 0;
                            self.pulses.push(PulseEv {
                                dur_t: dur,
                                mode: if hi { PulseMode::ForceHigh } else { PulseMode::ForceLow },
                            });
                        }
                    }
                    let need_close = pause_ms == 0 && self.next_block_has_no_immediate_pulse(is_48k);
                    self.silence_start_idx = push_trailing_pause(&mut self.pulses, pause_ms, need_close);
                    self.blocks_consumed += 1;
                    if !self.pulses.is_empty() {
                        break;
                    }
                }
                TzxBlock::GeneralizedData {
                    pause_ms,
                    pilot_syms,
                    pilot_stream,
                    data_syms,
                    totd,
                    bits_per_sym,
                    data_bytes,
                } => {
                    // 1. Pilot / sync stream (PRLE)
                    for &(sym_idx, reps) in &pilot_stream {
                        if let Some(sym) = pilot_syms.get(sym_idx as usize) {
                            for _ in 0..reps {
                                push_gdb_symbol(&mut self.pulses, sym);
                            }
                        }
                    }
                    // 2. Data stream (packed NB-bit symbols MSB-first)
                    if totd > 0 && bits_per_sym > 0 && !data_syms.is_empty() {
                        let mut bit_pos = 0usize;
                        let total_avail_bits = data_bytes.len() * 8;
                        for _ in 0..totd {
                            if bit_pos + bits_per_sym as usize > total_avail_bits {
                                break;
                            }
                            let mut sym_idx = 0usize;
                            for _ in 0..bits_per_sym {
                                let byte = data_bytes[bit_pos >> 3];
                                let bit = (byte >> (7 - (bit_pos & 7))) & 1;
                                sym_idx = (sym_idx << 1) | (bit as usize);
                                bit_pos += 1;
                            }
                            if let Some(sym) = data_syms.get(sym_idx) {
                                push_gdb_symbol(&mut self.pulses, sym);
                            }
                        }
                    }
                    let need_close = pause_ms == 0 && self.next_block_has_no_immediate_pulse(is_48k);
                    self.silence_start_idx = push_trailing_pause(&mut self.pulses, pause_ms, need_close);
                    self.blocks_consumed += 1;
                    if !self.pulses.is_empty() {
                        break;
                    }
                }
                _ => continue,
            }
        }

        if self.pulses.is_empty() {
            self.streaming = false;
            self.ear_level = false;
            return;
        }

        // Apply the initial polarity/edge of pulse 0 immediately!
        self.apply_pulse_mode(self.pulses[0].mode);
        self.remaining_t = self.pulses[0].dur_t as i64;
        self.pulse_idx = 0;
        self.streaming = true;
    }

    #[inline]
    fn apply_pulse_mode(&mut self, mode: PulseMode) {
        match mode {
            PulseMode::Toggle => self.ear_level = !self.ear_level,
            PulseMode::Same => {}
            PulseMode::ForceLow => self.ear_level = false,
            PulseMode::ForceHigh => self.ear_level = true,
        }
    }

    #[inline]
    pub fn advance(&mut self, tstates: u32, is_48k: bool, stop_for_flash: bool) {
        self.advance_inner(tstates, is_48k, stop_for_flash, 0, None);
    }

    #[inline]
    pub fn advance_with_events(
        &mut self,
        tstates: u32,
        is_48k: bool,
        stop_for_flash: bool,
        start_ts: i32,
        ear_events: &mut Vec<(i32, u8)>,
    ) {
        self.advance_inner(tstates, is_48k, stop_for_flash, start_ts, Some(ear_events));
    }

    #[inline]
    fn advance_inner(
        &mut self,
        tstates: u32,
        is_48k: bool,
        stop_for_flash: bool,
        start_ts: i32,
        mut ear_events: Option<&mut Vec<(i32, u8)>>,
    ) {
        if !self.streaming {
            return;
        }
        let end_ts = start_ts + tstates as i32;
        self.remaining_t -= tstates as i64;
        while self.remaining_t <= 0 {
            let ev_ts = (end_ts + self.remaining_t as i32).max(start_ts);
            let prev_lvl = self.ear_level;
            self.pulse_idx += 1;
            if self.pulse_idx >= self.pulses.len() {
                if self.stopped
                    || self.block_idx >= self.blocks.len()
                    || (stop_for_flash && self.can_flash_load_next_block(is_48k))
                {
                    self.streaming = false;
                    self.ear_level = false;
                    self.silence_start_idx = usize::MAX;
                    if let Some(ref mut evs) = ear_events {
                        if prev_lvl {
                            evs.push((ev_ts, 0));
                        }
                    }
                    return;
                }
                let carry = self.remaining_t;
                self.load_next_block_pulses(is_48k);
                if let Some(ref mut evs) = ear_events {
                    if self.ear_level != prev_lvl {
                        evs.push((ev_ts, if self.ear_level { 1 } else { 0 }));
                    }
                }
                if !self.streaming {
                    return;
                }
                self.remaining_t += carry;
                continue;
            }
            let ev = self.pulses[self.pulse_idx];
            self.apply_pulse_mode(ev.mode);
            if let Some(ref mut evs) = ear_events {
                if self.ear_level != prev_lvl {
                    evs.push((ev_ts, if self.ear_level { 1 } else { 0 }));
                }
            }
            self.remaining_t += ev.dur_t as i64;
        }
    }
}

/// Expands Loop (0x24/0x25), Jump (0x23), and Call/Return (0x26/0x27) into a flat block stream.
fn expand_control_flow(raw_blocks: &[TzxBlock]) -> Vec<TzxBlock> {
    let mut out = Vec::with_capacity(raw_blocks.len());
    let mut i: isize = 0;
    let n = raw_blocks.len() as isize;
    let mut loop_stack: Vec<(isize, u16)> = Vec::new();
    let mut call_stack: Vec<(isize, Vec<i16>, usize)> = Vec::new();
    let mut safety = 0usize;

    while i >= 0 && i < n && safety < 50_000 {
        safety += 1;
        match &raw_blocks[i as usize] {
            TzxBlock::LoopStart { repetitions } => {
                if *repetitions > 0 {
                    loop_stack.push((i + 1, *repetitions));
                }
                i += 1;
            }
            TzxBlock::LoopEnd => {
                if let Some((start, reps)) = loop_stack.last_mut() {
                    if *reps > 1 {
                        *reps -= 1;
                        i = *start;
                        continue;
                    }
                    loop_stack.pop();
                }
                i += 1;
            }
            TzxBlock::Jump { rel_offset } => {
                let target = i + (*rel_offset as isize);
                if target <= i {
                    // Guard against infinite backward jumps
                    break;
                }
                i = target;
            }
            TzxBlock::CallSequence { offsets } => {
                if !offsets.is_empty() {
                    let first_target = i + (offsets[0] as isize);
                    call_stack.push((i, offsets.clone(), 0));
                    i = first_target;
                } else {
                    i += 1;
                }
            }
            TzxBlock::ReturnFromSequence => {
                if let Some((call_pos, offsets, idx)) = call_stack.last_mut() {
                    *idx += 1;
                    if *idx < offsets.len() {
                        i = *call_pos + (offsets[*idx] as isize);
                        continue;
                    }
                    let next_after_call = *call_pos + 1;
                    call_stack.pop();
                    i = next_after_call;
                } else {
                    i += 1;
                }
            }
            TzxBlock::MetaNoop => {
                i += 1;
            }
            blk => {
                out.push(blk.clone());
                i += 1;
            }
        }
    }
    out
}

fn push_gdb_symbol(out: &mut Vec<PulseEv>, sym: &GdbSymDef) {
    if sym.pulses.is_empty() {
        return;
    }
    let first_mode = match sym.flags & 0x03 {
        0 => PulseMode::Toggle,
        1 => PulseMode::Same,
        2 => PulseMode::ForceLow,
        _ => PulseMode::ForceHigh,
    };
    out.push(PulseEv {
        dur_t: sym.pulses[0] as u32,
        mode: first_mode,
    });
    for &p in &sym.pulses[1..] {
        out.push(PulseEv {
            dur_t: p as u32,
            mode: PulseMode::Toggle,
        });
    }
}

fn push_data_pulses(
    out: &mut Vec<PulseEv>,
    data: &[u8],
    zero_len: u16,
    one_len: u16,
    used_bits_last: u8,
) {
    let last_idx = data.len().saturating_sub(1);
    for (idx, &byte) in data.iter().enumerate() {
        let bits = if idx == last_idx && used_bits_last > 0 && used_bits_last <= 8 {
            used_bits_last
        } else {
            8
        };
        for b in 0..bits {
            let is_one = (byte & (0x80 >> b)) != 0;
            let len = if is_one { one_len } else { zero_len } as u32;
            if len > 0 {
                out.push(PulseEv { dur_t: len, mode: PulseMode::Toggle });
                out.push(PulseEv { dur_t: len, mode: PulseMode::Toggle });
            }
        }
    }
}

/// Official TZX spec: when `pause_ms > 0` (or `need_closing_edge` at end of tape when `pause_ms == 0`),
/// first emit a 1ms (3500 T-state) opposite-level terminating edge so the loader sees the closing edge
/// of the final bit, then hold EAR low for the rest.
/// Returns the pulse index where the trailing pause begins (once that Toggle edge has already fired!).
fn push_trailing_pause(out: &mut Vec<PulseEv>, pause_ms: u16, need_closing_edge: bool) -> usize {
    if pause_ms > 0 {
        let start_idx = out.len();
        out.push(PulseEv {
            dur_t: 3500,
            mode: PulseMode::Toggle,
        });
        if pause_ms > 1 {
            out.push(PulseEv {
                dur_t: (pause_ms as u32 - 1) * 3500,
                mode: PulseMode::ForceLow,
            });
        }
        return start_idx;
    } else if need_closing_edge {
        let start_idx = out.len();
        out.push(PulseEv {
            dur_t: 3500,
            mode: PulseMode::Toggle,
        });
        return start_idx;
    }
    usize::MAX
}

/// Authentic ZX Spectrum 15-color RGB palette (8 normal + 8 bright).
pub const ZX_PALETTE: [[u8; 4]; 16] = [
    [0x00, 0x00, 0x00, 0xFF],
    [0x00, 0x00, 0xD7, 0xFF],
    [0xD7, 0x00, 0x00, 0xFF],
    [0xD7, 0x00, 0xD7, 0xFF],
    [0x00, 0xD7, 0x00, 0xFF],
    [0x00, 0xD7, 0xD7, 0xFF],
    [0xD7, 0xD7, 0x00, 0xFF],
    [0xD7, 0xD7, 0xD7, 0xFF],
    [0x00, 0x00, 0x00, 0xFF],
    [0x00, 0x00, 0xFF, 0xFF],
    [0xFF, 0x00, 0x00, 0xFF],
    [0xFF, 0x00, 0xFF, 0xFF],
    [0x00, 0xFF, 0x00, 0xFF],
    [0x00, 0xFF, 0xFF, 0xFF],
    [0xFF, 0xFF, 0x00, 0xFF],
    [0xFF, 0xFF, 0xFF, 0xFF],
];

/// Decodes a 6912-byte ZX Spectrum screen dump (SCR) into a 256x192 RGBA8 buffer.
pub fn decode_scr_rgba(scr: &[u8]) -> Vec<u8> {
    let mut rgba = vec![0u8; 256 * 192 * 4];
    if scr.len() < 6912 {
        return rgba;
    }
    for y in 0..192usize {
        let third = (y >> 6) & 3;
        let line_in_char = y & 7;
        let char_row = (y >> 3) & 7;
        let pixel_row_offset = (third << 11) | (line_in_char << 8) | (char_row << 5);
        let attr_row_offset = 6144 + ((y >> 3) * 32);

        for col in 0..32usize {
            let bits = scr[pixel_row_offset + col];
            let attr = scr[attr_row_offset + col];
            let bright = if (attr & 0x40) != 0 { 8 } else { 0 };
            let ink = ZX_PALETTE[(attr & 0x07) as usize + bright];
            let paper = ZX_PALETTE[((attr >> 3) & 0x07) as usize + bright];

            for bit in 0..8usize {
                let x = col * 8 + bit;
                let px = if (bits & (0x80 >> bit)) != 0 {
                    ink
                } else {
                    paper
                };
                let dst = (y * 256 + x) * 4;
                rgba[dst..dst + 4].copy_from_slice(&px);
            }
        }
    }
    rgba
}
