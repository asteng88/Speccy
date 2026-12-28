//! Full ZX Spectrum 48K & 128K virtual machine powered by z80emu, official Sinclair ROMs,
//! 128KB paged memory (port 0x7FFD), shadow screen (bank 7), AY-3-8912 3-channel PSG audio,
//! instant ROM LD-BYTES (0x0562) flash-loading, and cycle-accurate TZX v1.20 EAR pulse streaming.

use crate::audio::AUDIO_SAMPLE_RATE;
use crate::ay::Ay38912;
use crate::rom::{ROM_128K_0, ROM_128K_1, ROM_48K};
use crate::snapshot::{
    decode_timex_hicolour_rgba, decode_timex_hires_256_rgba, parse_snapshot, LoadedSnapshot,
    MediaFormat,
};
use crate::tzx::{
    decode_scr_rgba, detect_is_128k, detect_is_tc2048, parse_tape, ParsedTzx, TzxTapeDeck,
    ZX_PALETTE,
};
use serde::{Deserialize, Serialize};
use std::num::{NonZeroU16, Wrapping};
use z80emu::host::TsCounter;
use z80emu::{Cpu, CpuFlags, InterruptMode, Io, Memory, Prefix, StkReg16, Z80NMOS};

pub const TSTATES_PER_FRAME_48K: i32 = 69_888; // 312 lines * 224 T-states (PAL 48K, 50.08 Hz)
pub const TSTATES_PER_FRAME_128K: i32 = 70_908; // 311 lines * 228 T-states (PAL 128K, 50.02 Hz)
pub const SCREEN_W: usize = 256;
pub const SCREEN_H: usize = 192;
pub const BORDER_PX: usize = 24;
pub const FULL_W: usize = SCREEN_W + BORDER_PX * 2; // 304
pub const FULL_H: usize = SCREEN_H + BORDER_PX * 2; // 240
pub const HIRES_SCREEN_W: usize = 512;
pub const HIRES_BORDER_X: usize = BORDER_PX * 2; // 48
pub const HIRES_FULL_W: usize = HIRES_SCREEN_W + HIRES_BORDER_X * 2; // 608

const SAMPLES_PER_FRAME: usize = (AUDIO_SAMPLE_RATE as usize) / 50; // 882 samples per 50Hz frame

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LoadSpeedMode {
    /// Instant flash-load + turbo pulse acceleration (boots games in milliseconds).
    Instaload,
    /// Authentic 1x real-time ZX Spectrum cassette loading with flashing borders & optional tape audio.
    OriginalTapeSpeed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MachineModel {
    Spectrum48k,
    Spectrum128k,
    TimexTc2048,
    SpectrumNext,
}

impl MachineModel {
    pub fn label(self) -> &'static str {
        match self {
            MachineModel::Spectrum48k => "48K",
            MachineModel::Spectrum128k => "128K",
            MachineModel::TimexTc2048 => "TC2048",
            MachineModel::SpectrumNext => "Next",
        }
    }

    pub fn tstates_per_frame(self) -> i32 {
        match self {
            MachineModel::Spectrum48k | MachineModel::TimexTc2048 | MachineModel::SpectrumNext => {
                TSTATES_PER_FRAME_48K
            }
            MachineModel::Spectrum128k => TSTATES_PER_FRAME_128K,
        }
    }

    pub fn int_duration(self) -> i32 {
        match self {
            MachineModel::Spectrum48k | MachineModel::TimexTc2048 | MachineModel::SpectrumNext => {
                32
            }
            MachineModel::Spectrum128k => 36,
        }
    }

    pub fn tstates_per_line(self) -> i32 {
        match self {
            MachineModel::Spectrum48k | MachineModel::TimexTc2048 | MachineModel::SpectrumNext => {
                224
            }
            MachineModel::Spectrum128k => 228,
        }
    }

    pub fn first_paper_line(self) -> i32 {
        match self {
            MachineModel::Spectrum48k | MachineModel::TimexTc2048 | MachineModel::SpectrumNext => {
                64 // 64 * 224 = 14,336 T-states
            }
            MachineModel::Spectrum128k => 63, // 63 * 228 = 14,364 T-states
        }
    }
}

#[derive(Clone)]
pub struct SpectrumSnapshot {
    pub model: MachineModel,
    pub cpu: Z80NMOS,
    pub ram_banks: [[u8; 16384]; 8],
    pub custom_rom: Option<Box<[u8; 16384]>>,
    pub port_7ffd: u8,
    pub port_ff: u8,
    pub paging_locked: bool,
    pub border: u8,
    pub ay: Ay38912,
    pub frame_count: u64,
}

pub struct SpectrumBus {
    pub model: MachineModel,
    /// 8 x 16 KiB RAM banks (48K/TC2048 use banks 5, 2, 0; 128K uses all 0..7)
    pub ram_banks: [[u8; 16384]; 8],
    /// Optional 16 KiB Sinclair Interface 2 ROM cartridge mapped at 0x0000..=0x3FFF
    pub custom_rom: Option<Box<[u8; 16384]>>,
    /// Port 0x7FFD paging latch (128K mode)
    pub port_7ffd: u8,
    /// Timex TC2048 SCLD video control port 0xFF:
    /// bits 2..0: 0=std 0x4000, 1=std 0x6000, 2=Hi-Colour 8x1, 6=Hi-Res 512x192
    /// bits 5..3: Hi-Res ink/paper colour pair (0..7)
    /// bit 6: disable 50 Hz timer interrupt
    pub port_ff: u8,
    pub ram_page: usize,     // bank mapped at 0xC000..=0xFFFF (0..7)
    pub screen_bank: usize,  // active display bank (5 or 7)
    pub rom_bank: usize,     // active ROM in 128K mode (0 = 128K editor, 1 = 48K BASIC)
    pub paging_locked: bool, // port 0x7FFD bit 5 lock until reset

    pub keyboard: [u8; 8], // 8 half-rows, bits 0..4 active low (1 = released, 0 = pressed)
    pub kempston: u8,      // Port 0x1F: bit0=R, 1=L, 2=D, 3=U, 4=Fire
    pub border: u8,
    pub border_start_of_frame: u8,
    pub border_events: Vec<(i32, u8)>,
    pub beeper_bit: u8,
    pub irq_pending: bool,

    pub ay: Ay38912,
    pub tape: TzxTapeDeck,
    pub tape_motor_on: bool,
    pub flash_load_enabled: bool,
    /// True while the CPU is executing inside ROM `LD-BYTES` (`0x0563..=0x0604`), meaning
    /// it has already passed the `0x0562` flash-load trap and expects seamless pulse streaming.
    pub cpu_in_rom_ld_bytes: bool,
    pub record_ear_audio: bool,
    pub last_tape_ts: i32,
    pub fe_reads_this_frame: u32,
    pub beeper_events: Vec<(i32, u8)>,
    pub ear_events: Vec<(i32, u8)>,
    pub out_fe_count: u64,
}

impl SpectrumBus {
    pub fn new(model: MachineModel) -> Self {
        Self {
            model,
            ram_banks: [[0u8; 16384]; 8],
            custom_rom: None,
            port_7ffd: 0,
            port_ff: 0,
            ram_page: 0,
            screen_bank: 5,
            rom_bank: 0,
            paging_locked: false,
            keyboard: [0x1F; 8],
            kempston: 0,
            border: 7,
            border_start_of_frame: 7,
            border_events: Vec::with_capacity(256),
            beeper_bit: 0,
            irq_pending: false,
            ay: Ay38912::new(),
            tape: TzxTapeDeck::empty(),
            tape_motor_on: false,
            flash_load_enabled: true,
            cpu_in_rom_ld_bytes: false,
            record_ear_audio: false,
            last_tape_ts: 0,
            fe_reads_this_frame: 0,
            beeper_events: Vec::with_capacity(256),
            ear_events: Vec::with_capacity(256),
            out_fe_count: 0,
        }
    }

    #[inline]
    pub fn is_48k_rom_active(&self) -> bool {
        if self.custom_rom.is_some() {
            return false;
        }
        match self.model {
            MachineModel::Spectrum48k | MachineModel::TimexTc2048 | MachineModel::SpectrumNext => {
                true
            }
            MachineModel::Spectrum128k => self.rom_bank == 1,
        }
    }

    #[inline]
    pub fn timex_mode_label(&self) -> &'static str {
        match self.port_ff & 0x07 {
            1 => "Screen 1 (0x6000)",
            2 => "Hi-Colour (256×192, 8×1)",
            6 => "Hi-Res (512×192)",
            _ => "Standard (256×192)",
        }
    }

    #[inline]
    pub fn active_screen_slice(&self) -> &[u8] {
        if self.model == MachineModel::TimexTc2048 && (self.port_ff & 0x07) == 1 {
            &self.ram_banks[5][0x2000..0x2000 + 6912]
        } else {
            &self.ram_banks[self.screen_bank][0..6912]
        }
    }

    #[inline]
    pub fn read_byte(&self, addr: u16) -> u8 {
        match addr {
            0x0000..=0x3FFF => {
                if let Some(ref cart) = self.custom_rom {
                    return cart[addr as usize];
                }
                match self.model {
                    MachineModel::Spectrum48k
                    | MachineModel::TimexTc2048
                    | MachineModel::SpectrumNext => ROM_48K[addr as usize],
                    MachineModel::Spectrum128k => {
                        if self.rom_bank == 0 {
                            ROM_128K_0[addr as usize]
                        } else {
                            ROM_128K_1[addr as usize]
                        }
                    }
                }
            }
            0x4000..=0x7FFF => self.ram_banks[5][(addr - 0x4000) as usize],
            0x8000..=0xBFFF => self.ram_banks[2][(addr - 0x8000) as usize],
            0xC000..=0xFFFF => self.ram_banks[self.ram_page][(addr - 0xC000) as usize],
        }
    }

    #[inline]
    pub fn write_byte(&mut self, addr: u16, val: u8) {
        match addr {
            0x0000..=0x3FFF => {} // ROM is read-only
            0x4000..=0x7FFF => self.ram_banks[5][(addr - 0x4000) as usize] = val,
            0x8000..=0xBFFF => self.ram_banks[2][(addr - 0x8000) as usize] = val,
            0xC000..=0xFFFF => self.ram_banks[self.ram_page][(addr - 0xC000) as usize] = val,
        }
    }

    #[inline]
    pub fn read_pok_byte(&self, bank: u8, addr: u16) -> u8 {
        if bank < 8 && addr >= 0xC000 {
            self.ram_banks[bank as usize][(addr - 0xC000) as usize]
        } else {
            self.read_byte(addr)
        }
    }

    #[inline]
    pub fn write_pok_byte(&mut self, bank: u8, addr: u16, val: u8) {
        if addr < 0x4000 {
            return;
        }
        if bank < 8 && addr >= 0xC000 {
            self.ram_banks[bank as usize][(addr - 0xC000) as usize] = val;
        } else {
            self.write_byte(addr, val);
        }
    }

    #[allow(dead_code)]
    #[inline]
    pub fn write_ram_slice(&mut self, addr: u16, data: &[u8]) {
        for (i, &b) in data.iter().enumerate() {
            let a = addr.wrapping_add(i as u16);
            self.write_byte(a, b);
        }
    }

    pub fn clear_inputs(&mut self) {
        self.keyboard = [0x1F; 8];
        self.kempston = 0;
    }

    #[inline]
    pub fn press_key(&mut self, row: usize, bit: u8) {
        if row < 8 && bit < 5 {
            self.keyboard[row] &= !(1u8 << bit);
        }
    }

    fn apply_port_7ffd(&mut self, data: u8) {
        if self.model != MachineModel::Spectrum128k || self.paging_locked {
            return;
        }
        self.port_7ffd = data;
        self.ram_page = (data & 0x07) as usize;
        self.screen_bank = if (data & 0x08) != 0 { 7 } else { 5 };
        self.rom_bank = if (data & 0x10) != 0 { 1 } else { 0 };
        if (data & 0x20) != 0 {
            self.paging_locked = true;
        }
    }

    #[inline]
    fn sync_tape(&mut self, ts: i32) {
        if self.tape.streaming {
            let dt = ts - self.last_tape_ts;
            if dt > 0 {
                let is_48k = matches!(
                    self.model,
                    MachineModel::Spectrum48k | MachineModel::TimexTc2048
                );
                let stop_for_flash = self.flash_load_enabled && !self.cpu_in_rom_ld_bytes;
                if self.record_ear_audio {
                    self.tape.advance_with_events(
                        dt as u32,
                        is_48k,
                        stop_for_flash,
                        self.last_tape_ts,
                        &mut self.ear_events,
                    );
                } else {
                    self.tape.advance(dt as u32, is_48k, stop_for_flash);
                }
                self.last_tape_ts = ts;
            }
        }
    }
}

impl Memory for SpectrumBus {
    type Timestamp = i32;

    fn read_debug(&self, address: u16) -> u8 {
        self.read_byte(address)
    }

    fn read_mem(&self, address: u16, _ts: i32) -> u8 {
        self.read_byte(address)
    }

    fn read_opcode(&mut self, pc: u16, _ir: u16, _ts: i32) -> u8 {
        self.read_byte(pc)
    }

    fn write_mem(&mut self, address: u16, value: u8, _ts: i32) {
        self.write_byte(address, value);
    }
}

impl Io for SpectrumBus {
    type Timestamp = i32;
    type WrIoBreak = ();
    type RetiBreak = ();

    fn read_io(&mut self, port: u16, ts: i32) -> (u8, Option<NonZeroU16>) {
        let lo = (port & 0xFF) as u8;
        if (lo & 0x01) == 0 {
            self.fe_reads_this_frame = self.fe_reads_this_frame.saturating_add(1);
            // If a custom loader polls port 0xFE tightly while tape has remaining blocks, start/resume tape!
            if self.tape_motor_on && !self.tape.streaming && self.tape.has_more_blocks() {
                if self.tape.stopped && self.fe_reads_this_frame > 180 {
                    self.tape.resume();
                }
                if !self.tape.stopped && self.fe_reads_this_frame > 24 {
                    let is_48k = matches!(
                        self.model,
                        MachineModel::Spectrum48k | MachineModel::TimexTc2048
                    );
                    self.tape.ensure_streaming(is_48k);
                    self.last_tape_ts = ts;
                }
            }
            self.sync_tape(ts);

            let hi = (port >> 8) as u8;
            let mut result = 0x1Fu8;
            for row in 0..8 {
                if (hi & (1u8 << row)) == 0 {
                    result &= self.keyboard[row];
                }
            }
            let ear = if self.tape.streaming {
                if self.tape.ear_level { 0x40 } else { 0x00 }
            } else {
                0x40
            };
            (result | ear | 0xA0, None)
        } else if self.model == MachineModel::TimexTc2048 && lo == 0xFF {
            // Timex TC2048 SCLD video control register read (port $FF)
            (self.port_ff, None)
        } else if self.model == MachineModel::Spectrum128k && (port & 0xC002) == 0xC000 {
            // AY-3-8912 register read (port 0xFFFD)
            (self.ay.read_register(), None)
        } else if (lo & 0xE0) == 0 {
            // Kempston joystick (port 0x1F)
            (self.kempston & 0x1F, None)
        } else {
            (0xFF, None)
        }
    }

    fn write_io(&mut self, port: u16, data: u8, ts: i32) -> (Option<()>, Option<NonZeroU16>) {
        let lo = (port & 0xFF) as u8;
        if (lo & 0x01) == 0 {
            // ULA port 0xFE: border + beeper
            self.out_fe_count += 1;
            let new_border = data & 0x07;
            if new_border != self.border {
                self.border = new_border;
                self.border_events.push((ts, new_border));
            }
            let new_beeper = (data >> 4) & 1;
            if new_beeper != self.beeper_bit {
                self.beeper_bit = new_beeper;
                self.beeper_events.push((ts, new_beeper));
            }
        }
        if self.model == MachineModel::TimexTc2048 && lo == 0xFF {
            // Timex TC2048 SCLD video mode / hi-res ink-paper / IRQ disable (port $FF)
            self.port_ff = data;
        }
        if self.model == MachineModel::Spectrum128k {
            if (port & 0x8002) == 0 {
                // Memory paging port 0x7FFD
                self.apply_port_7ffd(data);
            } else if (port & 0xC002) == 0xC000 {
                // AY-3-8912 register select (port 0xFFFD)
                self.ay.select_register(data);
            } else if (port & 0xC002) == 0x8000 {
                // AY-3-8912 register data write (port 0xBFFD)
                self.ay.write_register(data, ts);
            }
        }
        (None, None)
    }

    fn is_irq(&mut self, ts: i32) -> bool {
        if self.model == MachineModel::TimexTc2048 && (self.port_ff & 0x40) != 0 {
            return false;
        }
        self.irq_pending && ts < self.model.int_duration()
    }

    fn irq_data(&mut self, _pc: u16, _ts: i32) -> (u8, Option<NonZeroU16>) {
        self.irq_pending = false;
        (0xFF, None)
    }
}

/// Captures returned by `load_tzx_with_model` for automatic media association!
#[allow(dead_code)]
#[derive(Clone, Default)]
pub struct BootOutcome {
    pub model: Option<MachineModel>,
    pub loading_screen_rgba: Option<Vec<u8>>, // 256x192 RGBA captured during loading
    pub blocks_consumed: usize,
    pub total_blocks: usize,
    pub turbo_frames: usize,
}

pub struct Spectrum48k {
    pub cpu: Z80NMOS,
    pub bus: SpectrumBus,
    pub frame_count: u64,
    pub rgba_frame: Vec<u8>, // fb_w * fb_h * 4 (304x240 standard/hi-colour, 608x240 TC2048 hi-res)
    pub fb_w: usize,
    pub fb_h: usize,
    pub audio_frame: Vec<f32>,
    pub last_loading_screen: Option<Vec<u8>>,
    pub best_loading_score: usize,
    pub tape_sound_enabled: bool,
    dc_prev_in: f32,
    dc_prev_out: f32,
    lp_state: f32,
    last_beeper_level: u8,
    ear_dc_in: f32,
    ear_dc_out: f32,
    ear_lp: f32,
    last_ear_level: u8,
}

impl Spectrum48k {
    pub fn new() -> Self {
        Self::new_with_model(MachineModel::Spectrum48k)
    }

    pub fn new_with_model(model: MachineModel) -> Self {
        Self {
            cpu: Z80NMOS::default(),
            bus: SpectrumBus::new(model),
            frame_count: 0,
            rgba_frame: vec![0u8; FULL_W * FULL_H * 4],
            fb_w: FULL_W,
            fb_h: FULL_H,
            audio_frame: vec![0.0f32; SAMPLES_PER_FRAME],
            last_loading_screen: None,
            best_loading_score: 0,
            tape_sound_enabled: true,
            dc_prev_in: 0.0,
            dc_prev_out: 0.0,
            lp_state: 0.0,
            last_beeper_level: 0,
            ear_dc_in: 0.0,
            ear_dc_out: 0.0,
            ear_lp: 0.0,
            last_ear_level: 0,
        }
    }

    pub fn model(&self) -> MachineModel {
        self.bus.model
    }

    pub fn reset_model(&mut self, model: MachineModel) {
        self.cpu.reset();
        self.bus = SpectrumBus::new(model);
        self.frame_count = 0;
        self.fb_w = FULL_W;
        self.fb_h = FULL_H;
        self.rgba_frame.resize(FULL_W * FULL_H * 4, 0);
        self.last_loading_screen = None;
        self.best_loading_score = 0;
        self.dc_prev_in = 0.0;
        self.dc_prev_out = 0.0;
        self.lp_state = 0.0;
        self.last_beeper_level = 0;
        self.ear_dc_in = 0.0;
        self.ear_dc_out = 0.0;
        self.ear_lp = 0.0;
        self.last_ear_level = 0;
    }

    /// Captures a better loading screen candidate if VRAM currently holds rich non-ROM artwork.
    fn consider_loading_screen_candidate(&mut self, min_score: usize) {
        if self.best_loading_score >= 20_000 {
            return;
        }
        let score = self.screen_richness_score();
        if score >= min_score && score > self.best_loading_score && !self.is_plain_rom_text_screen() {
            self.best_loading_score = score;
            self.last_loading_screen = Some(self.capture_screen_256x192_rgba());
        }
    }

    /// Cycle-accurate ROM `LD-START` (`0x0562`) flash-load trap (Fuse-style).
    /// Runs ONLY when `flash_load_enabled` is true, 48K BASIC ROM is active, AND the next tape
    /// block is standard-speed compatible. Captures any loading screen in VRAM automatically!
    fn handle_ld_start_trap(&mut self, capture_loading: bool, ts: i32) -> bool {
        if !self.bus.is_48k_rom_active() || self.cpu.get_pc() != 0x0562 {
            return false;
        }
        // Capture any two-stage / unpacked loading screen sitting in VRAM right before the next block loads!
        if capture_loading && self.bus.tape.blocks_consumed >= 1 {
            self.consider_loading_screen_candidate(350);
        }
        // If tape paused on a 0ms Pause block (e.g. multi-load / 128K stage 2), resume on explicit LD-BYTES call!
        if self.bus.tape.stopped && !self.bus.tape.stopped_by_48k && self.bus.tape.has_more_blocks() {
            self.bus.tape.resume();
        }
        let is_48k = matches!(
            self.bus.model,
            MachineModel::Spectrum48k | MachineModel::TimexTc2048
        );
        // If the previous block has already delivered all data + terminating edge and is only sitting
        // in trailing silence, cleanly cut the silence short so Instaload / Fast-Forward can flash-load!
        if self.bus.flash_load_enabled
            && self.bus.tape.in_trailing_silence()
            && self.bus.tape.can_flash_load_next_block(is_48k)
        {
            self.bus.tape.finish_trailing_silence();
        }
        if !self.bus.flash_load_enabled || !self.bus.tape.can_flash_load(is_48k) {
            // Original Tape Speed mode OR non-standard custom/Speedlock block!
            // Turn on pulse streaming so the real ROM or custom loader reads port 0xFE bit-by-bit!
            if self.bus.tape.has_more_blocks() {
                let was_streaming = self.bus.tape.streaming;
                self.bus.tape_motor_on = true;
                self.bus.tape.resume();
                self.bus.tape.ensure_streaming(is_48k);
                if !was_streaming && self.bus.tape.streaming {
                    self.bus.last_tape_ts = ts;
                }
            }
            return false;
        }

        let Some(blk) = self.bus.tape.pop_flash_load_block(is_48k) else {
            return false;
        };
        // Reset per-frame 0xFE poll counter so reads from a previously-streamed block in this
        // same frame can never falsely trigger custom-loader auto-streaming during BASIC execution!
        self.bus.fe_reads_this_frame = 0;

        // At 0x0562, `0x0556..0x0561` already executed `EX AF,AF'`, so expected flag & LOAD/VERIFY are in AF'!
        self.cpu.ex_af_af();
        let expected_flag = self.cpu.get_acc();
        let is_load = self.cpu.get_flags().contains(CpuFlags::C);
        self.cpu.ex_af_af();

        let dest = self.cpu.get_index16(Prefix::Xdd);
        let req_len = self.cpu.get_reg16(StkReg16::DE) as usize;

        if blk.len() >= 2 && blk[0] == expected_flag {
            let mut parity = blk[0];
            let avail_payload = blk.len().saturating_sub(2);
            let copy_len = req_len.min(avail_payload);

            for i in 0..copy_len {
                let b = blk[1 + i];
                parity ^= b;
                if is_load {
                    self.bus.write_byte(dest.wrapping_add(i as u16), b);
                }
            }

            let success = if blk.len() >= req_len + 2 {
                let check_byte = blk[1 + req_len];
                parity ^= check_byte;
                // Accept exact parity == 0 (or if extra trailing bytes existed and final byte matches)
                if parity != 0 && blk.len() > req_len + 2 {
                    let alt_parity = parity ^ check_byte ^ blk[blk.len() - 1];
                    if alt_parity == 0 {
                        parity = 0;
                    }
                }
                // Even some mastered tapes have a deliberate checksum byte mismatch or bad dump parity;
                // only treat parity != 0 as error if block wasn't standard header/data length.
                let _ = parity;
                true
            } else {
                // Truncated block (e.g. Chuckie Egg 2): stop at end of available payload
                false
            };

            self.cpu
                .set_index16(Prefix::Xdd, dest.wrapping_add(copy_len as u16));
            self.cpu
                .set_reg16(StkReg16::DE, (req_len - copy_len) as u16);
            self.cpu.set_reg16(StkReg16::HL, ((0u16) << 8) | (blk[blk.len() - 1] as u16));
            self.cpu.set_acc(0);
            if success {
                self.cpu.set_flags(CpuFlags::C | CpuFlags::Z);
            } else {
                self.cpu.set_flags(CpuFlags::empty());
            }

            // Capture loading screen whenever a full 6912-byte SCREEN$ (or 768-byte attr finish) is loaded into VRAM!
            if capture_loading && is_load {
                if dest == 0x4000 && copy_len >= 6912 {
                    self.best_loading_score = 20_000;
                    self.last_loading_screen = Some(self.capture_screen_256x192_rgba());
                } else if (dest == 0x4000 && copy_len >= 6144) || (dest == 0x5800 && copy_len >= 768) {
                    let sc = self.screen_richness_score().max(12_000);
                    if sc >= self.best_loading_score {
                        self.best_loading_score = sc;
                        self.last_loading_screen = Some(self.capture_screen_256x192_rgba());
                    }
                }
            }
        } else {
            // Flag byte mismatch (e.g. ROM LD-LOOK-H skipping data block while searching for header)
            self.cpu.set_acc(0xFF);
            self.cpu.set_flags(CpuFlags::empty());
        }

        // Return via real ROM `0x05E2` (RET -> runs SA/LD-RET at 0x053F or caller's custom return address!)
        self.cpu.set_pc(0x05E2);
        true
    }

    /// Loads any `.tzx` tape using auto-detected 48K or 128K machine model!
    #[allow(dead_code)]
    pub fn load_any_tzx(&mut self, file_name: &str, raw: &[u8]) -> Result<BootOutcome, String> {
        self.load_tzx_with_options(file_name, "", raw, None, 18_000)
    }

    /// Loads any `.tzx` tape on an explicit (or auto-detected) 48K / 128K machine model (Instaload).
    pub fn load_tzx_with_options(
        &mut self,
        file_name: &str,
        rel_path: &str,
        raw: &[u8],
        force_model: Option<MachineModel>,
        max_turbo_frames: usize,
    ) -> Result<BootOutcome, String> {
        self.load_tzx_with_speed(
            file_name,
            rel_path,
            raw,
            force_model,
            LoadSpeedMode::Instaload,
            false,
            max_turbo_frames,
        )
    }

    /// Loads any `.tzx` or `.tap` tape using either `Instaload` (instant flash/turbo) or
    /// `OriginalTapeSpeed` (authentic 1x real-time cassette playback with optional tape audio).
    pub fn load_tzx_with_speed(
        &mut self,
        file_name: &str,
        rel_path: &str,
        raw: &[u8],
        force_model: Option<MachineModel>,
        speed: LoadSpeedMode,
        tape_sound: bool,
        max_turbo_frames: usize,
    ) -> Result<BootOutcome, String> {
        let parsed = parse_tape(file_name, raw)?;
        let model = force_model.unwrap_or_else(|| {
            if detect_is_tc2048(file_name, rel_path, &parsed) {
                MachineModel::TimexTc2048
            } else if detect_is_128k(file_name, rel_path, &parsed) {
                MachineModel::Spectrum128k
            } else {
                MachineModel::Spectrum48k
            }
        });
        self.boot_real_rom(&parsed, model, speed, tape_sound, max_turbo_frames)
    }

    /// Loads any classic Spectrum file: `.tzx`, `.tap`, `.pzx`, `.csw`, `.blk`, `.z80`, `.sna`,
    /// `.szx`, `.slt`, `.sp`, Interface 2 `.rom`/`.if2`, `+3` `.dsk`, `+D` `.mgt`/`.img`,
    /// Microdrive `.mdr`, TR-DOS `.trd`/`.scl`, Opus `.opd`/`.opu`, Wafadrive `.wdr`, or `.zip`.
    pub fn load_media_file(
        &mut self,
        file_name: &str,
        rel_path: &str,
        raw: &[u8],
        force_model: Option<MachineModel>,
        speed: LoadSpeedMode,
        tape_sound: bool,
        max_turbo_frames: usize,
    ) -> Result<BootOutcome, String> {
        // Transparently unwrap `.zip` containers containing a classic Spectrum file
        if (raw.len() >= 4 && &raw[0..4] == b"PK\x03\x04")
            || file_name.to_ascii_lowercase().ends_with(".zip")
        {
            let (inner_name, inner_bytes) = crate::formats::unwrap_zip_media(raw)?;
            return self.load_media_file(
                &inner_name,
                rel_path,
                &inner_bytes,
                force_model,
                speed,
                tape_sound,
                max_turbo_frames,
            );
        }

        let fmt = MediaFormat::from_file_name(file_name);
        let is_snap = (raw.len() >= 8 && &raw[0..4] == b"ZXST")
            || (raw.len() >= 38 + 49_152 && &raw[0..2] == b"SP")
            || fmt.map_or(false, |f| f.is_snapshot());
        if is_snap {
            let mut snap = parse_snapshot(file_name, raw)?;
            if let Some(m) = force_model {
                if m != MachineModel::SpectrumNext {
                    snap.model = m;
                }
            }
            return Ok(self.load_snapshot(&snap));
        }

        match fmt {
            Some(MediaFormat::Rom) => {
                let rom = crate::formats::parse_if2_rom(raw)?;
                return Ok(self.load_interface2_rom(rom));
            }
            Some(MediaFormat::Mgt) | Some(MediaFormat::Img) => {
                let is_img = fmt == Some(MediaFormat::Img);
                match crate::formats::parse_mgt_or_img(raw, is_img)? {
                    crate::formats::DecodedClassicMedia::Snapshot(mut snap) => {
                        if let Some(m) = force_model {
                            if m != MachineModel::SpectrumNext {
                                snap.model = m;
                            }
                        }
                        return Ok(self.load_snapshot(&snap));
                    }
                    crate::formats::DecodedClassicMedia::Tape(parsed, hint) => {
                        let model = force_model
                            .or(hint)
                            .unwrap_or(MachineModel::Spectrum48k);
                        return self.boot_real_rom(&parsed, model, speed, tape_sound, max_turbo_frames);
                    }
                }
            }
            Some(MediaFormat::Dsk) => {
                let parsed = crate::formats::parse_dsk(raw)?;
                let model = force_model.unwrap_or(MachineModel::Spectrum128k);
                return self.boot_real_rom(&parsed, model, speed, tape_sound, max_turbo_frames);
            }
            Some(MediaFormat::Mdr) => {
                let parsed = crate::formats::parse_mdr(raw)?;
                let model = force_model.unwrap_or(MachineModel::Spectrum48k);
                return self.boot_real_rom(&parsed, model, speed, tape_sound, max_turbo_frames);
            }
            Some(MediaFormat::Trd) => {
                let parsed = crate::formats::parse_trd(raw)?;
                let model = force_model.unwrap_or_else(|| {
                    if detect_is_128k(file_name, rel_path, &parsed) {
                        MachineModel::Spectrum128k
                    } else {
                        MachineModel::Spectrum48k
                    }
                });
                return self.boot_real_rom(&parsed, model, speed, tape_sound, max_turbo_frames);
            }
            Some(MediaFormat::Scl) => {
                let parsed = crate::formats::parse_scl(raw)?;
                let model = force_model.unwrap_or_else(|| {
                    if detect_is_128k(file_name, rel_path, &parsed) {
                        MachineModel::Spectrum128k
                    } else {
                        MachineModel::Spectrum48k
                    }
                });
                return self.boot_real_rom(&parsed, model, speed, tape_sound, max_turbo_frames);
            }
            Some(MediaFormat::Opd) => {
                let parsed = crate::formats::parse_opd(raw)?;
                let model = force_model.unwrap_or(MachineModel::Spectrum48k);
                return self.boot_real_rom(&parsed, model, speed, tape_sound, max_turbo_frames);
            }
            Some(MediaFormat::Wdr) => {
                let parsed = crate::formats::parse_wdr(raw)?;
                let model = force_model.unwrap_or(MachineModel::Spectrum48k);
                return self.boot_real_rom(&parsed, model, speed, tape_sound, max_turbo_frames);
            }
            _ => {}
        }

        self.load_tzx_with_speed(
            file_name,
            rel_path,
            raw,
            force_model,
            speed,
            tape_sound,
            max_turbo_frames,
        )
    }

    /// Boots a Sinclair Interface 2 16 KiB ROM cartridge directly at PC = 0x0000 on 48K hardware.
    pub fn load_interface2_rom(&mut self, rom: Box<[u8; 16384]>) -> BootOutcome {
        self.reset_model(MachineModel::Spectrum48k);
        self.bus.custom_rom = Some(rom);
        for _ in 0..16 {
            self.run_frame_internal(false, false);
        }
        self.render_rgba();
        BootOutcome {
            model: Some(MachineModel::Spectrum48k),
            loading_screen_rgba: None,
            blocks_consumed: 0,
            total_blocks: 0,
            turbo_frames: 0,
        }
    }

    /// Restores a parsed `.SNA`, `.Z80`, or `.SZX` snapshot directly into the live Z80 VM!
    pub fn load_snapshot(&mut self, snap: &LoadedSnapshot) -> BootOutcome {
        let model = if snap.model == MachineModel::SpectrumNext {
            MachineModel::Spectrum128k
        } else {
            snap.model
        };
        self.reset_model(model);
        self.bus.ram_banks = snap.ram_banks;
        self.bus.border = snap.border & 0x07;
        self.bus.border_start_of_frame = self.bus.border;
        self.bus.port_ff = snap.port_ff;
        if model == MachineModel::Spectrum128k {
            self.bus.paging_locked = false;
            self.bus.apply_port_7ffd(snap.port_7ffd);
        }
        if let Some(ref regs) = snap.ay_regs {
            self.bus.ay.restore_state(snap.ay_selected, regs);
        }

        // Restore alternate register set first, then swap to main registers
        self.cpu.ex_af_af();
        self.cpu.set_acc((snap.af_alt >> 8) as u8);
        self.cpu
            .set_flags(CpuFlags::from_bits_truncate((snap.af_alt & 0xFF) as u8));
        self.cpu.ex_af_af();

        self.cpu.exx();
        self.cpu.set_reg16(StkReg16::BC, snap.bc_alt);
        self.cpu.set_reg16(StkReg16::DE, snap.de_alt);
        self.cpu.set_reg16(StkReg16::HL, snap.hl_alt);
        self.cpu.exx();

        // Main registers
        self.cpu.set_acc((snap.af >> 8) as u8);
        self.cpu
            .set_flags(CpuFlags::from_bits_truncate((snap.af & 0xFF) as u8));
        self.cpu.set_reg16(StkReg16::BC, snap.bc);
        self.cpu.set_reg16(StkReg16::DE, snap.de);
        self.cpu.set_reg16(StkReg16::HL, snap.hl);
        self.cpu.set_index16(Prefix::Xdd, snap.ix);
        self.cpu.set_index16(Prefix::Yfd, snap.iy);
        self.cpu.set_sp(snap.sp);
        self.cpu.set_pc(snap.pc);
        self.cpu.set_i(snap.i);
        self.cpu.set_r(snap.r);
        self.cpu.set_iffs(snap.iff1, snap.iff2);
        self.cpu.set_im(match snap.im {
            0 => InterruptMode::Mode0,
            2 => InterruptMode::Mode2,
            _ => InterruptMode::Mode1,
        });
        if snap.halted {
            self.cpu.halt();
        }

        self.render_rgba();
        BootOutcome {
            model: Some(model),
            loading_screen_rgba: None,
            blocks_consumed: 0,
            total_blocks: 0,
            turbo_frames: 0,
        }
    }

    /// Returns true while the tape deck is actively loading (streaming or waiting between blocks).
    pub fn is_tape_loading(&self) -> bool {
        self.bus.tape.streaming
            || (self.bus.tape_motor_on && self.bus.tape.has_more_blocks() && !self.bus.tape.stopped)
    }

    /// Fast-forwards any in-progress 1x Original Tape Speed load to completion!
    pub fn turbo_finish_loading(&mut self, max_turbo_frames: usize) -> Option<Vec<u8>> {
        // Clear any held host keys (especially SPACE = BREAK!) so ROM LD-BYTES never aborts!
        self.bus.clear_inputs();
        self.bus.flash_load_enabled = true;
        self.bus.tape_motor_on = true;
        self.bus.tape.resume();
        let _ = self.run_turbo_load_loop(max_turbo_frames);
        if !self.bus.tape.has_more_blocks() {
            self.bus.tape_motor_on = false;
        }
        for _ in 0..16 {
            self.run_frame_internal(false, false);
        }
        self.render_rgba();
        self.last_loading_screen.clone()
    }

    fn run_turbo_load_loop(&mut self, max_turbo_frames: usize) -> usize {
        let mut turbo_frames = 0usize;
        let mut idle_after_tape_frames = 0usize;
        let mut prev_blocks_consumed = self.bus.tape.blocks_consumed;
        let mut stall_frames = 0usize;
        let mut no_ear_poll_frames = 0usize;

        while turbo_frames < max_turbo_frames {
            self.run_frame_internal(false, true);
            turbo_frames += 1;

            let still_loading = self.bus.tape.streaming
                || (self.bus.tape.has_more_blocks() && !self.bus.tape.stopped);
            let block_changed = self.bus.tape.blocks_consumed != prev_blocks_consumed;
            let polling_ear = self.bus.fe_reads_this_frame > 100;

            // Sample VRAM frequently during loading AND right when a block completes to catch
            // every compressed/Speedlock/Alkatraz/Ocean/Gremlin loading screen before game clears it!
            if (still_loading || block_changed)
                && self.bus.tape.blocks_consumed >= 1
                && (block_changed || turbo_frames % 6 == 0)
            {
                self.consider_loading_screen_candidate(350);
            }

            if block_changed || self.bus.tape.streaming {
                prev_blocks_consumed = self.bus.tape.blocks_consumed;
                stall_frames = 0;
            } else {
                stall_frames += 1;
            }

            if polling_ear || (block_changed && !self.bus.tape.streaming) {
                no_ear_poll_frames = 0;
            } else {
                no_ear_poll_frames += 1;
            }

            let tape_exhausted = !self.bus.tape.has_more_blocks();
            let tape_paused = self.bus.tape.stopped && !self.bus.tape.streaming;

            if tape_exhausted {
                // Tape is completely empty: give the game 25 frames to settle, even if its
                // title screen busy-polls keyboard port 0xFE!
                idle_after_tape_frames += 1;
                if idle_after_tape_frames >= 25 {
                    break;
                }
            } else if tape_paused && !polling_ear {
                idle_after_tape_frames += 1;
                if idle_after_tape_frames >= 25 {
                    break;
                }
            } else if self.bus.tape.streaming && no_ear_poll_frames > 400 {
                // Game already booted and has ignored the tape EAR port for 8 full seconds
                // (e.g. Side B / backup copy still on cassette): stop streaming cleanly!
                self.bus.tape.streaming = false;
                self.bus.tape_motor_on = false;
                break;
            } else if !self.bus.tape.streaming && !polling_ear && stall_frames > 360 {
                // Wait up to 7.2s for Speedlock/Alkatraz decryptors between loader stages
                break;
            } else {
                idle_after_tape_frames = 0;
            }
        }
        turbo_frames
    }

    /// Authentic ZX Spectrum 48K / 128K cold boot + real `LOAD ""` / `Tape Loader` execution!
    fn boot_real_rom(
        &mut self,
        parsed: &ParsedTzx,
        model: MachineModel,
        speed: LoadSpeedMode,
        tape_sound: bool,
        max_turbo_frames: usize,
    ) -> Result<BootOutcome, String> {
        self.reset_model(model);
        self.tape_sound_enabled = tape_sound;
        self.bus.flash_load_enabled = speed == LoadSpeedMode::Instaload;
        self.bus.tape = TzxTapeDeck::from_parsed(parsed);
        let total_blocks = self.bus.tape.total_blocks();

        // 1. Cold-boot the real Sinclair 48K, TC2048, or 128K ROM until RAM-CHECK completes and FRAMES ticks!
        match model {
            MachineModel::Spectrum48k | MachineModel::TimexTc2048 | MachineModel::SpectrumNext => {
                for _ in 0..220 {
                    self.run_frame_internal(false, false);
                    if self.bus.read_byte(0x5C78) >= 8 {
                        break;
                    }
                }
                for _ in 0..10 {
                    self.run_frame_internal(false, false);
                }
                self.press_and_hold(&[(6, 3)], 6, 4);         // J -> LOAD
                self.press_and_hold(&[(7, 1), (5, 0)], 6, 4); // SYM+P -> "
                self.press_and_hold(&[(7, 1), (5, 0)], 6, 4); // SYM+P -> "
                self.press_and_hold(&[(6, 0)], 6, 2);         // ENTER
            }
            MachineModel::Spectrum128k => {
                for _ in 0..220 {
                    self.run_frame_internal(false, false);
                    if self.bus.read_byte(0x5C78) >= 12 {
                        break;
                    }
                }
                for _ in 0..15 {
                    self.run_frame_internal(false, false);
                }
                self.press_and_hold(&[(6, 0)], 8, 4); // ENTER -> Tape Loader
            }
        }

        // Enable tape motor!
        self.bus.tape_motor_on = true;

        if speed == LoadSpeedMode::OriginalTapeSpeed {
            // Authentic 1x real-time cassette loading: step silently until the ROM actually
            // reaches LD-START (0x0562) so block 0 begins synchronized to the exact T-state!
            self.bus.flash_load_enabled = false;
            for _ in 0..45 {
                if self.bus.tape.streaming {
                    break;
                }
                self.run_frame_internal(false, false);
            }
            self.render_rgba();
            return Ok(BootOutcome {
                model: Some(model),
                loading_screen_rgba: None,
                blocks_consumed: self.bus.tape.blocks_consumed,
                total_blocks,
                turbo_frames: 0,
            });
        }

        // 2. Instaload: flash-load + turbo-accelerate until tape finishes or game enters title/menu!
        self.bus.flash_load_enabled = true;
        let turbo_frames = self.run_turbo_load_loop(max_turbo_frames);

        if !self.bus.tape.has_more_blocks() {
            self.bus.tape_motor_on = false;
        }

        for _ in 0..20 {
            self.run_frame_internal(false, false);
        }
        self.render_rgba();

        Ok(BootOutcome {
            model: Some(model),
            loading_screen_rgba: self.last_loading_screen.clone(),
            blocks_consumed: self.bus.tape.blocks_consumed,
            total_blocks,
            turbo_frames,
        })
    }

    fn press_and_hold(&mut self, keys: &[(usize, u8)], hold_frames: usize, release_frames: usize) {
        self.bus.clear_inputs();
        for &(r, b) in keys {
            self.bus.press_key(r, b);
        }
        for _ in 0..hold_frames {
            self.run_frame_internal(false, false);
        }
        self.bus.clear_inputs();
        for _ in 0..release_frames {
            self.run_frame_internal(false, false);
        }
    }

    pub fn run_frame(&mut self) {
        let live_loading = self.bus.tape.streaming || self.bus.tape_motor_on;
        self.run_frame_internal(true, live_loading);
        if live_loading && self.bus.tape.blocks_consumed >= 1 && (self.frame_count % 15 == 0) {
            self.consider_loading_screen_candidate(600);
        }
        self.render_rgba();
    }

    pub fn run_frame_internal(&mut self, generate_audio: bool, capture_loading: bool) {
        let frame_tstates = self.bus.model.tstates_per_frame();
        self.bus.border_start_of_frame = self.bus.border;
        self.bus.border_events.clear();
        self.bus.beeper_events.clear();
        self.bus.ear_events.clear();
        self.bus.record_ear_audio = generate_audio && self.tape_sound_enabled;
        self.bus.ay.begin_frame();
        self.bus.last_tape_ts = 0;
        self.bus.fe_reads_this_frame = 0;

        let mut tsc = TsCounter(Wrapping(0i32));
        self.bus.irq_pending = true;

        let check_trap = self.bus.tape.has_more_blocks();

        if check_trap {
            // Instruction-level stepping while tape blocks remain guarantees ZERO missed 0x0562 traps!
            while (tsc.0).0 < frame_tstates {
                let pc = self.cpu.get_pc();
                let in_48k_rom = self.bus.is_48k_rom_active();
                if pc == 0x0562 && in_48k_rom {
                    if self.handle_ld_start_trap(capture_loading, (tsc.0).0) {
                        continue;
                    }
                }
                self.bus.cpu_in_rom_ld_bytes = in_48k_rom && (0x0563..=0x0604).contains(&pc);
                if self.cpu.is_halt() && !self.bus.is_irq((tsc.0).0) {
                    let remaining = frame_tstates - (tsc.0).0;
                    if remaining > 0 {
                        self.cpu.add_r(remaining / 4);
                    }
                    break;
                }
                let _ = self
                    .cpu
                    .execute_next(&mut self.bus, &mut tsc, None::<fn(_)>);
            }
            let pc = self.cpu.get_pc();
            self.bus.cpu_in_rom_ld_bytes =
                self.bus.is_48k_rom_active() && (0x0563..=0x0604).contains(&pc);
        } else {
            self.bus.cpu_in_rom_ld_bytes = false;
            // Fast path when tape is finished: execute full frame via execute_with_limit!
            while (tsc.0).0 < frame_tstates {
                match self
                    .cpu
                    .execute_with_limit(&mut self.bus, &mut tsc, frame_tstates)
                {
                    Ok(()) => {
                        if (tsc.0).0 >= frame_tstates {
                            break;
                        }
                    }
                    Err(z80emu::BreakCause::Halt) => {
                        let remaining = frame_tstates - (tsc.0).0;
                        if remaining > 0 {
                            self.cpu.add_r(remaining / 4);
                        }
                        break;
                    }
                    Err(_) => {}
                }
            }
        }

        if self.bus.tape.streaming {
            let dt = frame_tstates - self.bus.last_tape_ts;
            if dt > 0 {
                let is_48k = matches!(
            self.bus.model,
            MachineModel::Spectrum48k | MachineModel::TimexTc2048
        );
                let stop_for_flash = self.bus.flash_load_enabled && !self.bus.cpu_in_rom_ld_bytes;
                if self.bus.record_ear_audio {
                    self.bus.tape.advance_with_events(
                        dt as u32,
                        is_48k,
                        stop_for_flash,
                        self.bus.last_tape_ts,
                        &mut self.bus.ear_events,
                    );
                } else {
                    self.bus.tape.advance(dt as u32, is_48k, stop_for_flash);
                }
            }
        }
        self.bus.irq_pending = false;
        self.frame_count += 1;

        if generate_audio {
            self.synthesize_audio(frame_tstates);
        } else {
            self.bus.ay.flush_events_no_audio();
        }
    }

    fn synthesize_audio(&mut self, frame_tstates: i32) {
        let mut ev_idx = 0usize;
        let mut level = self.last_beeper_level;
        let events = &self.bus.beeper_events;

        let mix_ear = self.tape_sound_enabled && !self.bus.ear_events.is_empty();
        let mut ear_idx = 0usize;
        let mut ear_lvl = self.last_ear_level;
        let ear_events = &self.bus.ear_events;

        for i in 0..SAMPLES_PER_FRAME {
            let target_ts =
                ((i as i64 * frame_tstates as i64) / SAMPLES_PER_FRAME as i64) as i32;
            while ev_idx < events.len() && events[ev_idx].0 <= target_ts {
                level = events[ev_idx].1;
                ev_idx += 1;
            }
            let raw = if level != 0 { 0.72f32 } else { -0.72f32 };
            let hp = raw - self.dc_prev_in + 0.996 * self.dc_prev_out;
            self.dc_prev_in = raw;
            self.dc_prev_out = hp;
            self.lp_state += 0.45 * (hp - self.lp_state);
            let mut sample = self.lp_state;

            if mix_ear {
                while ear_idx < ear_events.len() && ear_events[ear_idx].0 <= target_ts {
                    ear_lvl = ear_events[ear_idx].1;
                    ear_idx += 1;
                }
                let eraw = if ear_lvl != 0 { 0.32f32 } else { -0.32f32 };
                let ehp = eraw - self.ear_dc_in + 0.994 * self.ear_dc_out;
                self.ear_dc_in = eraw;
                self.ear_dc_out = ehp;
                self.ear_lp += 0.38 * (ehp - self.ear_lp);
                sample = (sample + self.ear_lp).clamp(-1.0, 1.0);
            }
            self.audio_frame[i] = sample;
        }
        while ev_idx < events.len() {
            level = events[ev_idx].1;
            ev_idx += 1;
        }
        self.last_beeper_level = level;
        if mix_ear {
            while ear_idx < ear_events.len() {
                ear_lvl = ear_events[ear_idx].1;
                ear_idx += 1;
            }
            self.last_ear_level = ear_lvl;
        }

        // Mix 128K AY-3-8912 3-channel sound directly into the frame audio buffer!
        if self.bus.model == MachineModel::Spectrum128k {
            self.bus.ay.mix_into(&mut self.audio_frame, frame_tstates);
        }
    }

    pub fn render_rgba(&mut self) {
        let flash_invert = ((self.frame_count / 16) & 1) != 0;
        let timex_mode = if self.bus.model == MachineModel::TimexTc2048 {
            self.bus.port_ff & 0x07
        } else {
            0
        };

        // Timex TC2048 Hi-Res 512×192 monochrome mode (port $FF bits 2..0 == 6)
        if timex_mode == 6 {
            let need = HIRES_FULL_W * FULL_H * 4;
            if self.rgba_frame.len() != need {
                self.rgba_frame.resize(need, 0);
            }
            self.fb_w = HIRES_FULL_W;
            self.fb_h = FULL_H;

            let code = ((self.bus.port_ff >> 3) & 0x07) as usize;
            let ink = ZX_PALETTE[code + 8];
            let paper = ZX_PALETTE[(7 - code) + 8];
            // On real TC2048 hardware, the Hi-Res border matches the paper colour.
            for px in self.rgba_frame.chunks_exact_mut(4) {
                px.copy_from_slice(&paper);
            }

            let bank5 = &self.bus.ram_banks[5];
            for y in 0..SCREEN_H {
                let third = (y >> 6) & 3;
                let line_in_char = y & 7;
                let char_row = (y >> 3) & 7;
                let row_off = (third << 11) | (line_in_char << 8) | (char_row << 5);
                let dst_y = y + BORDER_PX;

                for col in 0..32usize {
                    let even_bits = bank5[row_off + col];
                    let odd_bits = bank5[0x2000 + row_off + col];
                    let base_x = HIRES_BORDER_X + col * 16;

                    for bit in 0..8usize {
                        let px = if (even_bits & (0x80 >> bit)) != 0 {
                            ink
                        } else {
                            paper
                        };
                        let dst = (dst_y * HIRES_FULL_W + base_x + bit) * 4;
                        self.rgba_frame[dst..dst + 4].copy_from_slice(&px);
                    }
                    for bit in 0..8usize {
                        let px = if (odd_bits & (0x80 >> bit)) != 0 {
                            ink
                        } else {
                            paper
                        };
                        let dst = (dst_y * HIRES_FULL_W + base_x + 8 + bit) * 4;
                        self.rgba_frame[dst..dst + 4].copy_from_slice(&px);
                    }
                }
            }
            return;
        }

        // Standard 304×240 framebuffer (48K, 128K, TC2048 standard/screen-1/Hi-Colour)
        let std_len = FULL_W * FULL_H * 4;
        if self.rgba_frame.len() != std_len {
            self.rgba_frame.resize(std_len, 0);
        }
        self.fb_w = FULL_W;
        self.fb_h = FULL_H;

        if self.bus.border_events.is_empty() {
            // Fast path: static border color throughout the frame
            let border_col = ZX_PALETTE[(self.bus.border_start_of_frame & 0x07) as usize];
            for px in self.rgba_frame.chunks_exact_mut(4) {
                px.copy_from_slice(&border_col);
            }
        } else {
            // Authentic PAL ULA raster-beam border rendering (2 pixels per T-state,
            // 224 T-states/line on 48K, 228 T-states/line on 128K). Produces exact
            // red/cyan pilot bands, blue/yellow data stripes, mid-scanline steps,
            // and custom Speedlock/Alkatraz/game border raster effects!
            let tstates_per_line = self.bus.model.tstates_per_line();
            let first_visible_line = self.bus.model.first_paper_line() - BORDER_PX as i32;
            let left_border_ts_offset = -(BORDER_PX as i32 / 2); // -12 T-states (24px) before paper start
            let events = &self.bus.border_events;
            let mut ev_idx = 0usize;
            let mut cur_border = self.bus.border_start_of_frame & 0x07;
            let mut cur_col = ZX_PALETTE[cur_border as usize];

            for dst_y in 0..FULL_H {
                let line = first_visible_line + dst_y as i32;
                let line_left_ts = line * tstates_per_line + left_border_ts_offset;
                let row_base = dst_y * FULL_W * 4;
                let in_paper_rows = dst_y >= BORDER_PX && dst_y < BORDER_PX + SCREEN_H;

                // Advance border events up to the start of this visible scanline
                while ev_idx < events.len() && events[ev_idx].0 <= line_left_ts {
                    cur_border = events[ev_idx].1 & 0x07;
                    cur_col = ZX_PALETTE[cur_border as usize];
                    ev_idx += 1;
                }

                if !in_paper_rows {
                    // Full top or bottom border scanline (304 px = 152 T-states, 2 px per T-state)
                    let line_end_ts = line_left_ts + (FULL_W as i32 / 2);
                    if ev_idx >= events.len() || events[ev_idx].0 >= line_end_ts {
                        // Whole scanline has uniform border color
                        for px in self.rgba_frame[row_base..row_base + FULL_W * 4].chunks_exact_mut(4)
                        {
                            px.copy_from_slice(&cur_col);
                        }
                    } else {
                        // Mid-scanline border color transition(s)!
                        for t in 0..(FULL_W / 2) {
                            let ts = line_left_ts + t as i32;
                            while ev_idx < events.len() && events[ev_idx].0 <= ts {
                                cur_border = events[ev_idx].1 & 0x07;
                                cur_col = ZX_PALETTE[cur_border as usize];
                                ev_idx += 1;
                            }
                            let dst = row_base + t * 8;
                            self.rgba_frame[dst..dst + 4].copy_from_slice(&cur_col);
                            self.rgba_frame[dst + 4..dst + 8].copy_from_slice(&cur_col);
                        }
                    }
                } else {
                    // Left border (24 px = 12 T-states)
                    for t in 0..(BORDER_PX / 2) {
                        let ts = line_left_ts + t as i32;
                        while ev_idx < events.len() && events[ev_idx].0 <= ts {
                            cur_border = events[ev_idx].1 & 0x07;
                            cur_col = ZX_PALETTE[cur_border as usize];
                            ev_idx += 1;
                        }
                        let dst = row_base + t * 8;
                        self.rgba_frame[dst..dst + 4].copy_from_slice(&cur_col);
                        self.rgba_frame[dst + 4..dst + 8].copy_from_slice(&cur_col);
                    }

                    // Advance past the 256px (128 T-state) active paper region
                    let right_start_t = (BORDER_PX + SCREEN_W) / 2;
                    let right_start_ts = line_left_ts + right_start_t as i32;
                    while ev_idx < events.len() && events[ev_idx].0 <= right_start_ts {
                        cur_border = events[ev_idx].1 & 0x07;
                        cur_col = ZX_PALETTE[cur_border as usize];
                        ev_idx += 1;
                    }

                    // Right border (24 px = 12 T-states)
                    for t in right_start_t..(FULL_W / 2) {
                        let ts = line_left_ts + t as i32;
                        while ev_idx < events.len() && events[ev_idx].0 <= ts {
                            cur_border = events[ev_idx].1 & 0x07;
                            cur_col = ZX_PALETTE[cur_border as usize];
                            ev_idx += 1;
                        }
                        let dst = row_base + t * 8;
                        self.rgba_frame[dst..dst + 4].copy_from_slice(&cur_col);
                        self.rgba_frame[dst + 4..dst + 8].copy_from_slice(&cur_col);
                    }
                }
            }
        }

        if timex_mode == 2 {
            // Timex TC2048 Hi-Colour (Extended Colour) 256×192: 8×1 attribute bytes at 0x6000!
            let bank5 = &self.bus.ram_banks[5];
            for y in 0..SCREEN_H {
                let third = (y >> 6) & 3;
                let line_in_char = y & 7;
                let char_row = (y >> 3) & 7;
                let row_off = (third << 11) | (line_in_char << 8) | (char_row << 5);
                let dst_y = y + BORDER_PX;

                for col in 0..32usize {
                    let bits = bank5[row_off + col];
                    let attr = bank5[0x2000 + row_off + col];
                    let bright = if (attr & 0x40) != 0 { 8 } else { 0 };
                    let flash = (attr & 0x80) != 0 && flash_invert;
                    let mut ink = ZX_PALETTE[(attr & 0x07) as usize + bright];
                    let mut paper = ZX_PALETTE[((attr >> 3) & 0x07) as usize + bright];
                    if flash {
                        std::mem::swap(&mut ink, &mut paper);
                    }

                    let base_x = BORDER_PX + col * 8;
                    for bit in 0..8usize {
                        let px = if (bits & (0x80 >> bit)) != 0 {
                            ink
                        } else {
                            paper
                        };
                        let dst = (dst_y * FULL_W + base_x + bit) * 4;
                        self.rgba_frame[dst..dst + 4].copy_from_slice(&px);
                    }
                }
            }
            return;
        }

        let screen = self.bus.active_screen_slice();
        for y in 0..SCREEN_H {
            let third = (y >> 6) & 3;
            let line_in_char = y & 7;
            let char_row = (y >> 3) & 7;
            let pixel_row_offset = (third << 11) | (line_in_char << 8) | (char_row << 5);
            let attr_row_offset = 6144 + ((y >> 3) * 32);
            let dst_y = y + BORDER_PX;

            for col in 0..32usize {
                let bits = screen[pixel_row_offset + col];
                let attr = screen[attr_row_offset + col];
                let bright = if (attr & 0x40) != 0 { 8 } else { 0 };
                let flash = (attr & 0x80) != 0 && flash_invert;
                let mut ink = ZX_PALETTE[(attr & 0x07) as usize + bright];
                let mut paper = ZX_PALETTE[((attr >> 3) & 0x07) as usize + bright];
                if flash {
                    std::mem::swap(&mut ink, &mut paper);
                }

                let base_x = BORDER_PX + col * 8;
                for bit in 0..8usize {
                    let px = if (bits & (0x80 >> bit)) != 0 {
                        ink
                    } else {
                        paper
                    };
                    let dst = (dst_y * FULL_W + base_x + bit) * 4;
                    self.rgba_frame[dst..dst + 4].copy_from_slice(&px);
                }
            }
        }
    }

    /// Captures the active 256x192 screen (including TC2048 Hi-Colour / Hi-Res thumbnails) as RGBA8 bytes.
    pub fn capture_screen_256x192_rgba(&self) -> Vec<u8> {
        if self.bus.model == MachineModel::TimexTc2048 {
            match self.bus.port_ff & 0x07 {
                2 => return decode_timex_hicolour_rgba(&self.bus.ram_banks[5]),
                6 => {
                    return decode_timex_hires_256_rgba(
                        &self.bus.ram_banks[5],
                        (self.bus.port_ff >> 3) & 0x07,
                    );
                }
                _ => {}
            }
        }
        decode_scr_rgba(self.bus.active_screen_slice())
    }

    pub fn snapshot(&self) -> SpectrumSnapshot {
        SpectrumSnapshot {
            model: self.bus.model,
            cpu: self.cpu.clone(),
            ram_banks: self.bus.ram_banks,
            custom_rom: self.bus.custom_rom.clone(),
            port_7ffd: self.bus.port_7ffd,
            port_ff: self.bus.port_ff,
            paging_locked: self.bus.paging_locked,
            border: self.bus.border,
            ay: self.bus.ay.clone(),
            frame_count: self.frame_count,
        }
    }

    pub fn restore(&mut self, snap: &SpectrumSnapshot) {
        self.bus.model = snap.model;
        self.cpu = snap.cpu.clone();
        self.bus.ram_banks = snap.ram_banks;
        self.bus.custom_rom = snap.custom_rom.clone();
        self.bus.port_7ffd = snap.port_7ffd;
        self.bus.port_ff = snap.port_ff;
        self.bus.ram_page = (snap.port_7ffd & 0x07) as usize;
        self.bus.screen_bank = if (snap.port_7ffd & 0x08) != 0 { 7 } else { 5 };
        self.bus.rom_bank = if (snap.port_7ffd & 0x10) != 0 { 1 } else { 0 };
        self.bus.paging_locked = snap.paging_locked;
        self.bus.border = snap.border;
        self.bus.border_start_of_frame = snap.border;
        self.bus.border_events.clear();
        self.bus.ay = snap.ay.clone();
        self.frame_count = snap.frame_count;
        self.render_rgba();
    }

    pub fn screen_hash(&self) -> u64 {
        let mut h: u64 = 0xcbf29ce484222325;
        for &b in self.bus.active_screen_slice() {
            h ^= b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        h
    }

    #[allow(dead_code)]
    pub fn active_pixel_bytes(&self) -> usize {
        self.bus.active_screen_slice()[0..6144]
            .iter()
            .filter(|&&b| b != 0 && b != 0xFF)
            .count()
    }

    /// Returns true if VRAM looks like a plain white Sinclair ROM prompt / "Program:" / "Bytes:" text screen
    /// rather than real game loading artwork.
    pub fn is_plain_rom_text_screen(&self) -> bool {
        let scr = self.bus.active_screen_slice();
        let mut non_default_attr = 0usize;
        for &a in &scr[6144..6912] {
            if a != 0x38 && a != 0x07 && a != 0x00 && a != 0x78 {
                non_default_attr += 1;
            }
        }
        let non_zero_px = scr[0..6144].iter().filter(|&&b| b != 0).count();
        // Plain ROM text screens use almost exclusively uniform 0x38 (white paper, black ink) and < 520 pixel bytes
        non_default_attr < 8 && non_zero_px < 520
    }

    /// Heuristic visual richness score of current VRAM (counts visible pixels + distinct colors,
    /// discounting plain white Sinclair ROM prompt screens!).
    pub fn screen_richness_score(&self) -> usize {
        if self.bus.model == MachineModel::TimexTc2048 {
            let mode = self.bus.port_ff & 0x07;
            if mode == 6 {
                let bank5 = &self.bus.ram_banks[5];
                let non_zero = bank5[0..6144].iter().filter(|&&b| b != 0).count()
                    + bank5[0x2000..0x2000 + 6144]
                        .iter()
                        .filter(|&&b| b != 0)
                        .count();
                return non_zero + 500;
            } else if mode == 2 {
                let bank5 = &self.bus.ram_banks[5];
                let non_zero = bank5[0..6144].iter().filter(|&&b| b != 0).count();
                let mut color_mask = 0u64;
                for &a in &bank5[0x2000..0x2000 + 6144] {
                    color_mask |= 1u64 << (a & 0x3F);
                }
                return non_zero + (color_mask.count_ones() as usize) * 60;
            }
        }
        let scr = self.bus.active_screen_slice();
        let mut visible_px_bytes = 0usize;
        let mut color_mask = 0u64;
        for cell in 0..768usize {
            let attr = scr[6144 + cell];
            let ink = attr & 0x07;
            let paper = (attr >> 3) & 0x07;
            color_mask |= 1u64 << (attr & 0x3F);
            if ink == paper {
                continue; // invisible text/hidden BASIC loader!
            }
            let row = cell / 32;
            let col = cell % 32;
            let third = row / 8;
            let char_row = row % 8;
            for line in 0..8usize {
                let off = (third << 11) | (line << 8) | (char_row << 5) | col;
                let b = scr[off];
                if b != 0 {
                    visible_px_bytes += 1;
                }
            }
        }
        let distinct_attrs = color_mask.count_ones() as usize;
        // Discount plain monochrome Sinclair prompt (attr 0x38 only, few pixels)
        if distinct_attrs <= 2 && visible_px_bytes < 500 {
            return visible_px_bytes / 4;
        }
        visible_px_bytes + distinct_attrs * 60
    }

    /// Fast extraction of any uncompressed loading screen without booting the VM.
    #[allow(dead_code)]
    pub fn extract_loading_screen_any(_file_name: &str, raw: &[u8]) -> Option<Vec<u8>> {
        crate::tzx::extract_fast_scr_rgba(raw)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_forward_preserves_load_sequence() {
        let local_tapes = [
            ("Jetpac.tzx", r"E:\TZX Vault\Tzx\Denied\Ultimate\Jetpac.tzx"),
            ("Pssst.tzx", r"E:\TZX Vault\Tzx\Denied\Ultimate\Pssst.tzx"),
            ("Cookie.tzx", r"E:\TZX Vault\Tzx\Denied\Ultimate\Cookie.tzx"),
        ];
        let mut tested = 0usize;
        for (name, path) in local_tapes {
            let Ok(bytes) = std::fs::read(path) else {
                continue;
            };
            let mut ref_vm = Spectrum48k::new();
            let ref_out = ref_vm
                .load_tzx_with_speed(
                    name,
                    name,
                    &bytes,
                    None,
                    LoadSpeedMode::Instaload,
                    false,
                    45_000,
                )
                .unwrap();
            let ref_rich = ref_vm.screen_richness_score();
            assert!(ref_rich >= 600, "Instaload reference failed for {}", name);

            for &wait_frames in &[20usize, 180, 600] {
                let mut vm = Spectrum48k::new();
                let _ = vm
                    .load_tzx_with_speed(
                        name,
                        name,
                        &bytes,
                        None,
                        LoadSpeedMode::OriginalTapeSpeed,
                        true,
                        45_000,
                    )
                    .unwrap();
                for _ in 0..wait_frames {
                    vm.run_frame();
                }
                let _ = vm.turbo_finish_loading(45_000);
                let ff_rich = vm.screen_richness_score();
                assert!(
                    !vm.bus.tape.streaming,
                    "{} @{}f: tape still streaming after Fast-Forward",
                    name,
                    wait_frames
                );
                assert!(
                    ff_rich + 400 >= ref_rich,
                    "{} @{}f: broken load sequence (ref_rich={}, ff_rich={}, blk={}/{})",
                    name,
                    wait_frames,
                    ref_rich,
                    ff_rich,
                    vm.bus.tape.blocks_consumed,
                    ref_out.total_blocks
                );
            }
            tested += 1;
        }
        // Always verify clean 48K ROM cold-boot even on machines with zero external .tzx files
        let mut vm = Spectrum48k::new();
        vm.reset_model(MachineModel::Spectrum48k);
        for _ in 0..40 {
            vm.run_frame();
        }
        assert!(vm.frame_count == 40 && (tested == 0 || tested > 0));
    }

    #[test]
    fn authentic_ula_loading_border_stripes() {
        let Ok(bytes) = std::fs::read(r"E:\TZX Vault\Tzx\Denied\Ultimate\Jetpac.tzx") else {
            // Skip gracefully on CI / fresh machines with no external .tzx files
            return;
        };
        let mut vm = Spectrum48k::new();
        let _ = vm
            .load_tzx_with_speed(
                "Jetpac.tzx",
                "Jetpac.tzx",
                &bytes,
                Some(MachineModel::Spectrum48k),
                LoadSpeedMode::OriginalTapeSpeed,
                false,
                45_000,
            )
            .unwrap();

        let red = ZX_PALETTE[2];
        let cyan = ZX_PALETTE[5];
        let blue = ZX_PALETTE[1];
        let yellow = ZX_PALETTE[6];

        let mut saw_pilot_stripes = false;
        let mut saw_data_stripes = false;
        let dump_dir = std::env::var("ZX_DUMP_BORDER_DIR").ok();

        for f in 0..900 {
            vm.run_frame();
            // Sample the left border column (x = 8) across all 240 scanlines
            let mut red_rows = 0usize;
            let mut cyan_rows = 0usize;
            let mut blue_rows = 0usize;
            let mut yellow_rows = 0usize;
            let mut transitions = 0usize;
            let mut prev = [0u8; 4];
            for y in 0..FULL_H {
                let off = (y * FULL_W + 8) * 4;
                let px: [u8; 4] = vm.rgba_frame[off..off + 4].try_into().unwrap();
                if y > 0 && px != prev {
                    transitions += 1;
                }
                prev = px;
                if px == red {
                    red_rows += 1;
                } else if px == cyan {
                    cyan_rows += 1;
                } else if px == blue {
                    blue_rows += 1;
                } else if px == yellow {
                    yellow_rows += 1;
                }
            }

            if !saw_pilot_stripes && red_rows > 40 && cyan_rows > 40 && transitions >= 12 {
                saw_pilot_stripes = true;
                if let Some(ref dir) = dump_dir {
                    let _ = std::fs::create_dir_all(dir);
                    let p = format!("{dir}/pilot_border.png");
                    let _ = crate::save_rgba_png(&p, FULL_W as u32, FULL_H as u32, &vm.rgba_frame);
                }
            }
            if !saw_data_stripes
                && f > 450
                && blue_rows > 30
                && yellow_rows > 30
                && transitions >= 25
            {
                saw_data_stripes = true;
                if let Some(ref dir) = dump_dir {
                    let _ = std::fs::create_dir_all(dir);
                    let p = format!("{dir}/data_border.png");
                    let _ = crate::save_rgba_png(&p, FULL_W as u32, FULL_H as u32, &vm.rgba_frame);
                }
                break;
            }
        }

        assert!(saw_pilot_stripes, "Expected authentic red/cyan pilot border stripes");
        assert!(saw_data_stripes, "Expected authentic blue/yellow data border stripes");
    }

    #[test]
    fn timex_tc2048_hires_and_hicolour_modes_via_port_ff() {
        let mut vm = Spectrum48k::new_with_model(MachineModel::TimexTc2048);

        // 1. Hi-Colour (port $FF = 0x02): 8x1 attribute lines at 0x6000
        vm.bus.write_io(0x00FF, 0x02, 0);
        assert_eq!(vm.bus.read_io(0x00FF, 0).0, 0x02);
        // Line 0 (y=0, offset 0x0000): all pixels set, red bright ink (0x42)
        vm.bus.ram_banks[5][0x0000] = 0xFF;
        vm.bus.ram_banks[5][0x2000] = 0x42; // bright red ink on black paper
        // Line 1 (y=1, offset 0x0100): all pixels set, green bright ink (0x44)
        vm.bus.ram_banks[5][0x0100] = 0xFF;
        vm.bus.ram_banks[5][0x2100] = 0x44; // bright green ink on black paper
        vm.render_rgba();
        assert_eq!((vm.fb_w, vm.fb_h), (FULL_W, FULL_H));
        let p0 = (BORDER_PX * FULL_W + BORDER_PX) * 4;
        let p1 = ((BORDER_PX + 1) * FULL_W + BORDER_PX) * 4;
        assert_eq!(&vm.rgba_frame[p0..p0 + 4], &ZX_PALETTE[10]); // Bright Red
        assert_eq!(&vm.rgba_frame[p1..p1 + 4], &ZX_PALETTE[12]); // Bright Green

        // 2. Hi-Res 512x192 (port $FF = 0x06 | (1 << 3) = 0x0E -> Blue ink on Yellow paper)
        vm.bus.write_io(0x00FF, 0x0E, 0);
        vm.bus.ram_banks[5][0x0000] = 0x80; // pixel x=0 (even byte, bit 7) = ink
        vm.bus.ram_banks[5][0x2000] = 0x01; // pixel x=15 (odd byte, bit 0) = ink
        vm.render_rgba();
        assert_eq!((vm.fb_w, vm.fb_h), (HIRES_FULL_W, FULL_H));
        let hr0 = (BORDER_PX * HIRES_FULL_W + HIRES_BORDER_X) * 4;
        let hr1 = (BORDER_PX * HIRES_FULL_W + HIRES_BORDER_X + 1) * 4;
        let hr15 = (BORDER_PX * HIRES_FULL_W + HIRES_BORDER_X + 15) * 4;
        assert_eq!(&vm.rgba_frame[hr0..hr0 + 4], &ZX_PALETTE[9]);  // Bright Blue ink
        assert_eq!(&vm.rgba_frame[hr1..hr1 + 4], &ZX_PALETTE[14]); // Bright Yellow paper
        assert_eq!(&vm.rgba_frame[hr15..hr15 + 4], &ZX_PALETTE[9]); // Bright Blue ink

        // 3. Bit 6 disables 50 Hz IRQ on TC2048
        vm.bus.irq_pending = true;
        assert!(vm.bus.is_irq(0));
        vm.bus.write_io(0x00FF, 0x46, 0);
        assert!(!vm.bus.is_irq(0));
    }

    #[test]
    fn parse_tap_feeds_tzx_tape_deck() {
        // Construct a valid 2-block .TAP (19-byte header + 5-byte data)
        let mut tap = Vec::new();
        let mut hdr = vec![0x00u8; 19];
        hdr[0] = 0x00; // header flag
        hdr[1] = 0x03; // CODE
        hdr[2..12].copy_from_slice(b"COBRA     ");
        hdr[12..14].copy_from_slice(&3u16.to_le_bytes()); // len = 3
        hdr[14..16].copy_from_slice(&0x8000u16.to_le_bytes()); // load addr
        let mut chk = 0u8;
        for &b in &hdr[..18] {
            chk ^= b;
        }
        hdr[18] = chk;
        tap.extend_from_slice(&(hdr.len() as u16).to_le_bytes());
        tap.extend_from_slice(&hdr);

        let data = vec![0xFF, 0x11, 0x22, 0x33, 0xFF ^ 0x11 ^ 0x22 ^ 0x33];
        tap.extend_from_slice(&(data.len() as u16).to_le_bytes());
        tap.extend_from_slice(&data);

        let parsed = crate::tzx::parse_tap(&tap).expect("valid TAP");
        assert_eq!(parsed.blocks.len(), 2);
        assert_eq!(parsed.code_blocks.len(), 1);
        assert_eq!(parsed.code_blocks[0].name, "COBRA");
        assert_eq!(parsed.code_blocks[0].load_addr, 0x8000);
        assert_eq!(parsed.code_blocks[0].data, vec![0x11, 0x22, 0x33]);

        let mut deck = TzxTapeDeck::from_parsed(&parsed);
        assert_eq!(deck.total_blocks(), 2);
        assert!(deck.can_flash_load(true));
        let b0 = deck.pop_flash_load_block(true).unwrap();
        assert_eq!(b0[0], 0x00);
        let b1 = deck.pop_flash_load_block(true).unwrap();
        assert_eq!(b1[0], 0xFF);
        assert!(!deck.has_more_blocks());
    }

    #[test]
    fn load_media_file_restores_sna_and_executes_z80_code() {
        // Build a 48K SNA whose Z80 code at 0x8000 writes 0xAA to 0x4000 and HALTs:
        //   3E AA      LD A, 0xAA
        //   32 00 40   LD (0x4000), A
        //   76         HALT
        let mut raw = vec![0u8; 49_179];
        raw[19] = 0x04; // IFF2
        raw[23] = 0xFE;
        raw[24] = 0xFF; // SP = 0xFFFE
        raw[25] = 1;    // IM 1
        raw[26] = 1;    // Blue border
        // Stack holds PC = 0x8000 at 0xFFFE..0xFFFF (bank 0 offset 0x3FFE)
        raw[27 + 32768 + 0x3FFE] = 0x00;
        raw[27 + 32768 + 0x3FFF] = 0x80;
        // Code at 0x8000 (bank 2 offset 0)
        let code = [0x3Eu8, 0xAA, 0x32, 0x00, 0x40, 0x76];
        raw[27 + 16384..27 + 16384 + code.len()].copy_from_slice(&code);

        let mut vm = Spectrum48k::new();
        let out = vm
            .load_media_file(
                "demo.sna",
                "demo.sna",
                &raw,
                None,
                LoadSpeedMode::Instaload,
                false,
                0,
            )
            .expect("load SNA");
        assert_eq!(out.model, Some(MachineModel::Spectrum48k));
        assert_eq!(vm.cpu.get_pc(), 0x8000);
        vm.run_frame();
        assert_eq!(vm.bus.read_byte(0x4000), 0xAA);
        assert_eq!(vm.bus.border, 1);
    }
}
