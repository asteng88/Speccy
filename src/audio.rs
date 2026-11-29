//! Real-time 1-bit ZX Spectrum ULA beeper audio output via cpal.

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

pub const AUDIO_SAMPLE_RATE: u32 = 44_100;

pub struct BeeperAudio {
    buffer: Arc<Mutex<VecDeque<f32>>>,
    muted: Arc<Mutex<bool>>,
    _stream: Option<cpal::Stream>,
}

impl BeeperAudio {
    pub fn new(enabled: bool) -> Self {
        let buffer = Arc::new(Mutex::new(VecDeque::with_capacity(8192)));
        let muted = Arc::new(Mutex::new(!enabled));
        if !enabled {
            return Self {
                buffer,
                muted,
                _stream: None,
            };
        }

        let stream = Self::try_open_stream(buffer.clone(), muted.clone());
        Self {
            buffer,
            muted,
            _stream: stream,
        }
    }

    fn try_open_stream(
        buffer: Arc<Mutex<VecDeque<f32>>>,
        muted: Arc<Mutex<bool>>,
    ) -> Option<cpal::Stream> {
        let host = cpal::default_host();
        let device = host.default_output_device()?;
        let default_cfg = device.default_output_config().ok()?;
        let channels = default_cfg.channels() as usize;
        let device_rate = default_cfg.sample_rate().0;
        let ratio = AUDIO_SAMPLE_RATE as f64 / device_rate.max(1) as f64;
        let mut phase = 0.0f64;
        let mut last_sample = 0.0f32;

        let config: cpal::StreamConfig = default_cfg.into();
        let stream = device
            .build_output_stream(
                &config,
                move |data: &mut [f32], _| {
                    let is_muted = *muted.lock().unwrap();
                    let mut buf = buffer.lock().unwrap();
                    for frame in data.chunks_mut(channels) {
                        phase += ratio;
                        while phase >= 1.0 {
                            phase -= 1.0;
                            if let Some(s) = buf.pop_front() {
                                last_sample = s;
                            } else {
                                last_sample *= 0.95;
                            }
                        }
                        let out = if is_muted { 0.0 } else { last_sample * 0.28 };
                        for ch in frame.iter_mut() {
                            *ch = out;
                        }
                    }
                },
                |_err| {},
                None,
            )
            .ok()?;
        stream.play().ok()?;
        Some(stream)
    }

    pub fn push_samples(&self, samples: &[f32]) {
        if *self.muted.lock().unwrap() {
            return;
        }
        let mut buf = self.buffer.lock().unwrap();
        // Keep latency tight (~60ms max)
        if buf.len() > 4096 {
            let drain = buf.len() - 2048;
            buf.drain(0..drain);
        }
        buf.extend(samples.iter().copied());
    }

    pub fn set_muted(&self, mute: bool) {
        *self.muted.lock().unwrap() = mute;
        if mute {
            self.buffer.lock().unwrap().clear();
        }
    }

    #[allow(dead_code)]
    pub fn is_muted(&self) -> bool {
        *self.muted.lock().unwrap()
    }

    pub fn clear(&self) {
        self.buffer.lock().unwrap().clear();
    }
}
