//! Cycle-accurate AY-3-8912 3-channel Programmable Sound Generator (PSG)
//! for ZX Spectrum 128K emulation (ports 0xFFFD select/read, 0xBFFD write).

/// Logarithmic 4-bit amplitude table matching real AY-3-8912 analog output levels.
const AY_VOL_TABLE: [f32; 16] = [
    0.0000, 0.0137, 0.0205, 0.0291, 0.0423, 0.0618, 0.0847, 0.1369,
    0.1691, 0.2647, 0.3527, 0.4499, 0.5704, 0.6873, 0.8482, 1.0000,
];

/// Valid bitmasks for each of the 16 AY-3-8912 registers.
const REG_MASKS: [u8; 16] = [
    0xFF, 0x0F, // R0, R1: Channel A 12-bit tone period
    0xFF, 0x0F, // R2, R3: Channel B 12-bit tone period
    0xFF, 0x0F, // R4, R5: Channel C 12-bit tone period
    0x1F,       // R6: 5-bit noise period
    0xFF,       // R7: Mixer control (I/O + noise/tone enable, active low)
    0x1F,       // R8: Channel A amplitude / envelope enable
    0x1F,       // R9: Channel B amplitude / envelope enable
    0x1F,       // R10: Channel C amplitude / envelope enable
    0xFF, 0xFF, // R11, R12: 16-bit envelope period
    0x0F,       // R13: Envelope shape
    0xFF,       // R14: I/O port A
    0xFF,       // R15: I/O port B
];

#[derive(Clone)]
pub struct Ay38912 {
    pub regs: [u8; 16],
    pub selected_reg: u8,
    /// Pending register writes within the current video frame: (tstate, reg, value)
    pub events: Vec<(i32, u8, u8)>,

    // Synthesis state (only mutated during audio synthesis)
    synth_regs: [u8; 16],
    tone_cnt: [u32; 3],
    tone_out: [bool; 3],
    noise_cnt: u32,
    noise_lfsr: u32,
    env_cnt: u32,
    env_step: i32,
    env_holding: bool,
    env_attack: bool,
    env_alternate: bool,
    env_hold: bool,
    env_continue: bool,
    clock_accum: f64,
}

impl Ay38912 {
    pub fn new() -> Self {
        Self {
            regs: [0u8; 16],
            selected_reg: 0,
            events: Vec::with_capacity(128),
            synth_regs: [0u8; 16],
            tone_cnt: [0; 3],
            tone_out: [false; 3],
            noise_cnt: 0,
            noise_lfsr: 1,
            env_cnt: 0,
            env_step: 0,
            env_holding: true,
            env_attack: false,
            env_alternate: false,
            env_hold: false,
            env_continue: false,
            clock_accum: 0.0,
        }
    }

    #[allow(dead_code)]
    pub fn reset(&mut self) {
        self.regs = [0u8; 16];
        self.selected_reg = 0;
        self.events.clear();
        self.synth_regs = [0u8; 16];
        self.tone_cnt = [0; 3];
        self.tone_out = [false; 3];
        self.noise_cnt = 0;
        self.noise_lfsr = 1;
        self.env_cnt = 0;
        self.env_step = 0;
        self.env_holding = true;
        self.clock_accum = 0.0;
    }

    #[inline]
    pub fn select_register(&mut self, val: u8) {
        self.selected_reg = val & 0x0F;
    }

    #[inline]
    pub fn read_register(&self) -> u8 {
        let r = (self.selected_reg & 0x0F) as usize;
        self.regs[r] & REG_MASKS[r]
    }

    #[inline]
    pub fn write_register(&mut self, val: u8, ts: i32) {
        let r = (self.selected_reg & 0x0F) as usize;
        let masked = val & REG_MASKS[r];
        self.regs[r] = masked;
        self.events.push((ts, r as u8, masked));
    }

    /// Restores all 16 AY-3-8912 registers and selected register immediately (for snapshot loading).
    pub fn restore_state(&mut self, selected: u8, regs: &[u8; 16]) {
        self.reset();
        self.selected_reg = selected & 0x0F;
        for r in 0..16usize {
            let v = regs[r] & REG_MASKS[r];
            self.regs[r] = v;
            self.apply_synth_reg(r, v);
        }
    }

    pub fn begin_frame(&mut self) {
        self.events.clear();
    }

    /// Commits pending frame events into synthesis registers when skipping audio generation (turbo mode).
    pub fn flush_events_no_audio(&mut self) {
        let events = std::mem::take(&mut self.events);
        for &(_, r, v) in &events {
            self.apply_synth_reg(r as usize, v);
        }
    }

    fn apply_synth_reg(&mut self, r: usize, v: u8) {
        self.synth_regs[r] = v;
        if r == 13 {
            // Writing R13 resets the envelope generator
            self.env_cnt = 0;
            self.env_continue = (v & 0x08) != 0;
            self.env_attack = (v & 0x04) != 0;
            self.env_alternate = (v & 0x02) != 0;
            self.env_hold = (v & 0x01) != 0;
            self.env_holding = false;
            self.env_step = if self.env_attack { 0 } else { 15 };
        }
    }

    fn tick_psg(&mut self) {
        // 1. Tone generators A, B, C (clocked at AY_CLOCK / 16)
        for ch in 0..3 {
            let period = ((self.synth_regs[ch * 2] as u32)
                | (((self.synth_regs[ch * 2 + 1] & 0x0F) as u32) << 8))
                .max(1);
            self.tone_cnt[ch] += 1;
            if self.tone_cnt[ch] >= period {
                self.tone_cnt[ch] = 0;
                self.tone_out[ch] = !self.tone_out[ch];
            }
        }

        // 2. Noise generator (17-bit LFSR, clocked at half tone rate -> period * 2)
        let n_period = ((self.synth_regs[6] & 0x1F) as u32).max(1) * 2;
        self.noise_cnt += 1;
        if self.noise_cnt >= n_period {
            self.noise_cnt = 0;
            let bit0 = self.noise_lfsr & 1;
            let bit3 = (self.noise_lfsr >> 3) & 1;
            self.noise_lfsr = (self.noise_lfsr >> 1) | ((bit0 ^ bit3) << 16);
        }

        // 3. Envelope generator (clocked at AY_CLOCK / 16 -> period * 16 in AY/16 ticks, or period * 256 AY clocks)
        // Standard AY-3-8912: tone ticks every 8 AY clocks (half-period), envelope steps every 16 AY clocks * env_period.
        // Here tick_psg() runs every 8 AY clocks (16 Z80 T-states = 221,675 Hz), so envelope ticks every 2 * env_period.
        if !self.env_holding {
            let e_period = ((self.synth_regs[11] as u32)
                | ((self.synth_regs[12] as u32) << 8))
                .max(1)
                * 2;
            self.env_cnt += 1;
            if self.env_cnt >= e_period {
                self.env_cnt = 0;
                if self.env_attack {
                    self.env_step += 1;
                    if self.env_step > 15 {
                        if !self.env_continue {
                            self.env_step = 0;
                            self.env_holding = true;
                        } else if self.env_hold {
                            self.env_step = if self.env_alternate { 0 } else { 15 };
                            self.env_holding = true;
                        } else if self.env_alternate {
                            self.env_attack = false;
                            self.env_step = 15;
                        } else {
                            self.env_step = 0;
                        }
                    }
                } else {
                    self.env_step -= 1;
                    if self.env_step < 0 {
                        if !self.env_continue {
                            self.env_step = 0;
                            self.env_holding = true;
                        } else if self.env_hold {
                            self.env_step = if self.env_alternate { 15 } else { 0 };
                            self.env_holding = true;
                        } else if self.env_alternate {
                            self.env_attack = true;
                            self.env_step = 0;
                        } else {
                            self.env_step = 15;
                        }
                    }
                }
            }
        }
    }

    #[inline]
    fn current_sample(&self) -> f32 {
        let mixer = self.synth_regs[7];
        let noise_hi = (self.noise_lfsr & 1) != 0;
        let mut sum = 0.0f32;
        for ch in 0..3 {
            let tone_disabled = (mixer & (1 << ch)) != 0;
            let noise_disabled = (mixer & (1 << (ch + 3))) != 0;
            let gate = (tone_disabled || self.tone_out[ch]) && (noise_disabled || noise_hi);
            if gate {
                let amp_reg = self.synth_regs[8 + ch];
                let vol_idx = if (amp_reg & 0x10) != 0 {
                    self.env_step.clamp(0, 15) as usize
                } else {
                    (amp_reg & 0x0F) as usize
                };
                sum += AY_VOL_TABLE[vol_idx];
            }
        }
        // Normalize 3 channels into ~[-0.65, +0.65] range centered around 0
        (sum * 0.42) - 0.30
    }

    /// Mixes AY-3-8912 audio into `out` (44,100 Hz frame buffer) for the current frame.
    pub fn mix_into(&mut self, out: &mut [f32], tstates_per_frame: i32) {
        let n = out.len();
        if n == 0 {
            self.flush_events_no_audio();
            return;
        }
        // Check if AY has any non-zero output or events (avoid DC offset when silent on 48K/idle games)
        let active = !self.events.is_empty()
            || self.synth_regs[8] != 0
            || self.synth_regs[9] != 0
            || self.synth_regs[10] != 0;
        if !active {
            return;
        }

        // 128K AY clock = 1,773,400 Hz; tick_psg runs every 8 AY clocks = 221,675 Hz.
        // At 44,100 Hz output, that is ~5.02664 ticks per sample.
        let ticks_per_sample = (tstates_per_frame as f64 / 16.0) / (n as f64);
        let mut ev_idx = 0usize;
        let events = std::mem::take(&mut self.events);

        for (i, sample) in out.iter_mut().enumerate() {
            let target_ts =
                ((i as i64 * tstates_per_frame as i64) / n as i64) as i32;
            while ev_idx < events.len() && events[ev_idx].0 <= target_ts {
                let (_, r, v) = events[ev_idx];
                self.apply_synth_reg(r as usize, v);
                ev_idx += 1;
            }
            self.clock_accum += ticks_per_sample;
            let mut acc = 0.0f32;
            let mut cnt = 0u32;
            while self.clock_accum >= 1.0 {
                self.clock_accum -= 1.0;
                self.tick_psg();
                acc += self.current_sample();
                cnt += 1;
            }
            let ay_s = if cnt > 0 {
                acc / cnt as f32
            } else {
                self.current_sample()
            };
            *sample = (*sample + ay_s).clamp(-1.0, 1.0);
        }
        while ev_idx < events.len() {
            let (_, r, v) = events[ev_idx];
            self.apply_synth_reg(r as usize, v);
            ev_idx += 1;
        }
    }
}
