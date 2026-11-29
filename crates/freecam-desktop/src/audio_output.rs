//! Low-latency Windows WASAPI audio playback engine via `cpal`.
//! Routes phone microphone audio to speakers OR a Virtual Audio Cable (e.g., VB-Cable)
//! so Zoom, Discord, OBS, and Meet can use the phone as a high-quality Virtual Microphone.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use parking_lot::Mutex;

// ~100 ms stereo ring buffer at 48 kHz (keeps live mic low-latency while preventing ambient synth underruns)
const MAX_BUFFER_SAMPLES: usize = 9_600;

/// Thread-safe handle used by async network/simulator tasks to push PCM audio frames
/// into the WASAPI playback ring buffer without touching non-Send `cpal::Stream`.
#[derive(Clone)]
pub struct AudioPusher {
    buffer: Arc<Mutex<VecDeque<f32>>>,
    level_bits: Arc<AtomicU32>,
    sample_rate_hz: Arc<AtomicU32>,
}

impl AudioPusher {
    /// Returns the active output device sample rate (defaults to 48,000 Hz before stream opens).
    pub fn sample_rate_hz(&self) -> u32 {
        self.sample_rate_hz.load(Ordering::Relaxed).max(8_000)
    }

    /// Returns the number of stereo sample frames currently queued in the ring buffer.
    pub fn buffered_frames(&self) -> usize {
        self.buffer.lock().len() / 2
    }

    /// Push incoming 48kHz signed 16-bit PCM bytes (mono or stereo) from the Android phone.
    pub fn push_pcm_i16(&self, pcm_bytes: &[u8], stereo: bool) {
        if pcm_bytes.len() < 2 {
            return;
        }
        let mut buf = self.buffer.lock();
        if buf.len() > MAX_BUFFER_SAMPLES {
            let excess = buf.len() - (MAX_BUFFER_SAMPLES / 4);
            buf.drain(0..excess);
        }

        let mut sum_sq = 0.0f32;
        let mut count = 0usize;
        for chunk in pcm_bytes.chunks_exact(2) {
            let sample_i16 = i16::from_le_bytes([chunk[0], chunk[1]]);
            let sample = (sample_i16 as f32) / 32768.0;
            sum_sq += sample * sample;
            count += 1;
            if stereo {
                buf.push_back(sample);
            } else {
                buf.push_back(sample);
                buf.push_back(sample);
            }
        }
        if count > 0 {
            let rms = (sum_sq / (count as f32)).sqrt().min(1.0);
            let prev = f32::from_bits(self.level_bits.load(Ordering::Relaxed));
            let smoothed = prev * 0.65 + rms * 0.35;
            self.level_bits.store(smoothed.to_bits(), Ordering::Relaxed);
        }
    }
}

pub struct AudioOutputEngine {
    buffer: Arc<Mutex<VecDeque<f32>>>,
    muted: Arc<AtomicBool>,
    /// Gain stored as f32 bits (default 1.0).
    gain_bits: Arc<AtomicU32>,
    /// Peak/RMS meter level in [0.0, 1.0] stored as f32 bits.
    level_bits: Arc<AtomicU32>,
    /// Active WASAPI output sample rate in Hz.
    sample_rate_hz: Arc<AtomicU32>,
    stream: Option<cpal::Stream>,
    active_device_name: String,
    available_devices: Vec<String>,
}

impl AudioOutputEngine {
    /// Creates the audio engine lazily without opening a live WASAPI stream while idle.
    pub fn new() -> Self {
        let mut engine = Self {
            buffer: Arc::new(Mutex::new(VecDeque::with_capacity(MAX_BUFFER_SAMPLES))),
            muted: Arc::new(AtomicBool::new(false)),
            gain_bits: Arc::new(AtomicU32::new(1.0f32.to_bits())),
            level_bits: Arc::new(AtomicU32::new(0.0f32.to_bits())),
            sample_rate_hz: Arc::new(AtomicU32::new(48_000)),
            stream: None,
            active_device_name: "Default Output".to_string(),
            available_devices: Vec::new(),
        };
        engine.refresh_devices();
        engine
    }

    pub fn ensure_started(&mut self) {
        if self.stream.is_none() {
            let dev = self.active_device_name.clone();
            let target = if dev == "Default Output" {
                None
            } else {
                Some(dev.as_str())
            };
            let _ = self.select_device(target);
        }
    }

    pub fn stop(&mut self) {
        self.stream = None;
        self.buffer.lock().clear();
        self.level_bits.store(0.0f32.to_bits(), Ordering::Relaxed);
    }

    pub fn pusher(&self) -> AudioPusher {
        AudioPusher {
            buffer: self.buffer.clone(),
            level_bits: self.level_bits.clone(),
            sample_rate_hz: self.sample_rate_hz.clone(),
        }
    }

    pub fn refresh_devices(&mut self) {
        let host = cpal::default_host();
        let mut names = vec!["Default Output".to_string()];
        if let Ok(devs) = host.output_devices() {
            for dev in devs {
                if let Ok(name) = dev.name() {
                    if !names.contains(&name) {
                        names.push(name);
                    }
                }
            }
        }
        self.available_devices = names;
    }

    pub fn available_devices(&self) -> &[String] {
        &self.available_devices
    }

    pub fn active_device_name(&self) -> &str {
        &self.active_device_name
    }

    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Relaxed);
    }

    pub fn set_gain(&self, gain: f32) {
        self.gain_bits
            .store(gain.clamp(0.0, 2.5).to_bits(), Ordering::Relaxed);
    }

    pub fn level(&self) -> f32 {
        f32::from_bits(self.level_bits.load(Ordering::Relaxed))
    }

    pub fn select_device(&mut self, device_name: Option<&str>) -> Result<(), String> {
        self.stream = None;
        let host = cpal::default_host();

        let device = match device_name {
            Some(name) if name != "Default Output" => host
                .output_devices()
                .map_err(|e| e.to_string())?
                .find(|d| d.name().ok().as_deref() == Some(name))
                .ok_or_else(|| format!("Audio device '{name}' not found"))?,
            _ => host
                .default_output_device()
                .ok_or_else(|| "No default audio output device".to_string())?,
        };

        let chosen_name = device
            .name()
            .unwrap_or_else(|_| "Default Output".to_string());
        let default_cfg = device
            .default_output_config()
            .map_err(|e| format!("default_output_config failed: {e}"))?;

        let channels = default_cfg.channels() as usize;
        self.sample_rate_hz
            .store(default_cfg.sample_rate().0.max(8_000), Ordering::Relaxed);
        let config: cpal::StreamConfig = default_cfg.into();

        let buf = self.buffer.clone();
        let muted = self.muted.clone();
        let gain_bits = self.gain_bits.clone();

        let err_fn = |err| tracing::warn!("Audio stream error: {err}");
        let stream = device
            .build_output_stream(
                &config,
                move |data: &mut [f32], _| {
                    let is_muted = muted.load(Ordering::Relaxed);
                    let gain = f32::from_bits(gain_bits.load(Ordering::Relaxed));
                    let mut guard = buf.lock();
                    for frame in data.chunks_mut(channels.max(1)) {
                        let left = guard.pop_front().unwrap_or(0.0);
                        let right = guard.pop_front().unwrap_or(left);
                        if is_muted {
                            for s in frame.iter_mut() {
                                *s = 0.0;
                            }
                        } else {
                            if let Some(s) = frame.get_mut(0) {
                                *s = (left * gain).clamp(-1.0, 1.0);
                            }
                            if let Some(s) = frame.get_mut(1) {
                                *s = (right * gain).clamp(-1.0, 1.0);
                            }
                            for s in frame.iter_mut().skip(2) {
                                *s = 0.0;
                            }
                        }
                    }
                },
                err_fn,
                None,
            )
            .map_err(|e| format!("build_output_stream failed: {e}"))?;

        stream.play().map_err(|e| format!("stream.play failed: {e}"))?;
        self.stream = Some(stream);
        self.active_device_name = device_name
            .map(|s| s.to_string())
            .unwrap_or(chosen_name);
        Ok(())
    }
}

impl Default for AudioOutputEngine {
    fn default() -> Self {
        Self::new()
    }
}
