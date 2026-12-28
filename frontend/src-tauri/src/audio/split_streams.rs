//! Tamlil: the microphone and the system audio are transcribed as two streams.
//!
//! The recording stays a single mixed file, but speech detection and transcription
//! run on each stream by itself: when you and a remote participant talk at the same
//! time the engine gets two clean clips instead of one garbled mix, every clip knows
//! which side it came from (so "You" is exact), and the mixing headroom never touches
//! what the engine hears. The one thing the mix used to hide is echo: without
//! headphones the microphone picks up the remote voices from the loudspeakers, and a
//! separate microphone stream would transcribe them a second time. [`EchoDetector`]
//! compares each microphone window with the system audio just before it and mutes the
//! microphone for windows that are mostly a delayed copy of the system sound.
//!
//! [`StreamSplitter`] owns the two detectors and the 48 kHz → 16 kHz decimators; the
//! pipeline feeds it the aligned windows the mixer already produces.

use anyhow::Result;
use log::{debug, info};

use super::recording_state::DeviceType;
use super::vad::{ContinuousVadProcessor, SpeechSegment};

pub const SAMPLE_RATE: usize = 16_000;

// ---------------------------------------------------------------------------
// Decimator: stateful FIR low-pass + integer decimation, no seams between windows
// ---------------------------------------------------------------------------

pub struct Decimator {
    ratio: usize,
    taps: Vec<f32>,
    buf: Vec<f32>,
}

impl Decimator {
    pub fn new(ratio: usize) -> Self {
        let ratio = ratio.max(1);
        // Windowed sinc, cutoff a little under the new Nyquist, 16 taps per input sample of delay.
        let n = 16 * ratio + 1;
        let fc = 0.45 / ratio as f64;
        let mid = (n - 1) as f64 / 2.0;
        let mut taps: Vec<f64> = (0..n)
            .map(|i| {
                let x = i as f64 - mid;
                let sinc = if x == 0.0 { 2.0 * fc } else { (2.0 * std::f64::consts::PI * fc * x).sin() / (std::f64::consts::PI * x) };
                let window = 0.54 - 0.46 * (2.0 * std::f64::consts::PI * i as f64 / (n - 1) as f64).cos();
                sinc * window
            })
            .collect();
        let sum: f64 = taps.iter().sum();
        for t in taps.iter_mut() {
            *t /= sum;
        }
        Self { ratio, taps: taps.into_iter().map(|t| t as f32).collect(), buf: Vec::new() }
    }

    /// Input at the high rate in, output at the low rate appended to `out`.
    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if self.ratio == 1 {
            out.extend_from_slice(input);
            return;
        }
        self.buf.extend_from_slice(input);
        let n = self.taps.len();
        let mut i = 0;
        while i + n <= self.buf.len() {
            let acc: f32 = self.buf[i..i + n].iter().zip(&self.taps).map(|(a, b)| a * b).sum();
            out.push(acc);
            i += self.ratio;
        }
        self.buf.drain(..i);
    }
}

/// 48 kHz (or any integer multiple of 16 kHz) to 16 kHz; other rates go through the
/// generic resampler window by window.
pub enum Resampler {
    Fir(Decimator),
    Generic(u32),
}

impl Resampler {
    pub fn new(input_rate: u32) -> Self {
        if input_rate as usize % SAMPLE_RATE == 0 {
            Self::Fir(Decimator::new(input_rate as usize / SAMPLE_RATE))
        } else {
            Self::Generic(input_rate)
        }
    }

    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        match self {
            Self::Fir(d) => d.process(input, out),
            Self::Generic(rate) => out.extend(super::audio_processing::resample_audio(input, *rate, SAMPLE_RATE as u32)),
        }
    }
}

// ---------------------------------------------------------------------------
// Echo detector
// ---------------------------------------------------------------------------

/// Longest acoustic delay looked for between the loudspeakers and the microphone.
const ECHO_MAX_LAG_SECS: f32 = 0.25;
/// Normalised cross-correlation above which a microphone window counts as echo.
const ECHO_THRESHOLD: f32 = 0.5;
/// Correlation runs at this rate; speech keeps enough structure below 4 kHz.
const ECHO_RATE: usize = 8_000;
/// Below this RMS a window is silence and nothing is compared.
const ECHO_MIN_RMS: f32 = 1e-3;

pub struct EchoDetector {
    max_lag: usize,
    /// Tail of the previous system window (at ECHO_RATE) so a lag can reach back into it.
    sys_history: Vec<f32>,
    pub last_score: f32,
    pub last_lag_ms: f32,
}

fn halve(input: &[f32]) -> Vec<f32> {
    input.chunks(2).map(|c| c.iter().sum::<f32>() / c.len() as f32).collect()
}

fn rms(x: &[f32]) -> f32 {
    if x.is_empty() {
        return 0.0;
    }
    (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt()
}

impl EchoDetector {
    pub fn new() -> Self {
        let max_lag = (ECHO_MAX_LAG_SECS * ECHO_RATE as f32) as usize;
        Self { max_lag, sys_history: vec![0.0; max_lag], last_score: 0.0, last_lag_ms: 0.0 }
    }

    /// Peak normalised cross-correlation between the microphone window and the system
    /// audio up to `ECHO_MAX_LAG_SECS` earlier. Both windows are 16 kHz and the same length.
    pub fn score(&mut self, mic_16k: &[f32], sys_16k: &[f32]) -> f32 {
        let mic = halve(mic_16k);
        let sys = halve(sys_16k);
        // System signal with the previous tail in front: index lag..lag+len lines up with mic
        let mut sys_ext = std::mem::take(&mut self.sys_history);
        sys_ext.extend_from_slice(&sys);
        let keep = sys_ext.len().saturating_sub(self.max_lag);
        self.sys_history = sys_ext[keep..].to_vec();

        let mic_rms = rms(&mic);
        let sys_rms = rms(&sys);
        if mic_rms < ECHO_MIN_RMS || sys_rms < ECHO_MIN_RMS {
            self.last_score = 0.0;
            return 0.0;
        }
        let n = mic.len();
        let mic_energy: f32 = mic.iter().map(|v| v * v).sum();
        let mut best = 0.0f32;
        let mut best_lag = 0usize;
        // Coarse search every 4 samples (0.5 ms), then refine around the best
        let mut lag = 0;
        while lag <= self.max_lag {
            let r = correlate(&mic, &sys_ext, self.max_lag - lag, n, mic_energy);
            if r > best {
                best = r;
                best_lag = lag;
            }
            lag += 4;
        }
        let lo = best_lag.saturating_sub(4);
        let hi = (best_lag + 4).min(self.max_lag);
        for lag in lo..=hi {
            let r = correlate(&mic, &sys_ext, self.max_lag - lag, n, mic_energy);
            if r > best {
                best = r;
                best_lag = lag;
            }
        }
        self.last_score = best;
        self.last_lag_ms = best_lag as f32 * 1000.0 / ECHO_RATE as f32;
        best
    }

    pub fn is_echo(&mut self, mic_16k: &[f32], sys_16k: &[f32]) -> bool {
        self.score(mic_16k, sys_16k) >= ECHO_THRESHOLD
    }
}

/// Normalised correlation of `mic` with `sys_ext[offset..offset+n]`.
fn correlate(mic: &[f32], sys_ext: &[f32], offset: usize, n: usize, mic_energy: f32) -> f32 {
    let Some(sys) = sys_ext.get(offset..offset + n) else { return 0.0 };
    let mut dot = 0.0f32;
    let mut sys_energy = 0.0f32;
    for (a, b) in mic.iter().zip(sys) {
        dot += a * b;
        sys_energy += b * b;
    }
    if sys_energy <= 0.0 || mic_energy <= 0.0 {
        return 0.0;
    }
    dot.abs() / (mic_energy * sys_energy).sqrt()
}

// ---------------------------------------------------------------------------
// Stream splitter: two detectors fed by the mixer's aligned windows
// ---------------------------------------------------------------------------

pub struct StreamSplitter {
    mic_resampler: Resampler,
    sys_resampler: Resampler,
    mic_vad: ContinuousVadProcessor,
    sys_vad: ContinuousVadProcessor,
    echo: EchoDetector,
    /// The 16 kHz windows from the last `process` call (microphone already muted where
    /// it was echo), for anyone who wants the streams the detectors saw.
    pub last_mic: Vec<f32>,
    pub last_sys: Vec<f32>,
    windows: u64,
    echo_windows: u64,
}

impl StreamSplitter {
    pub fn new(input_rate: u32, redemption_time_ms: u32) -> Result<Self> {
        Ok(Self {
            mic_resampler: Resampler::new(input_rate),
            sys_resampler: Resampler::new(input_rate),
            mic_vad: ContinuousVadProcessor::new(SAMPLE_RATE as u32, redemption_time_ms)?,
            sys_vad: ContinuousVadProcessor::new(SAMPLE_RATE as u32, redemption_time_ms)?,
            echo: EchoDetector::new(),
            last_mic: Vec::new(),
            last_sys: Vec::new(),
            windows: 0,
            echo_windows: 0,
        })
    }

    /// One aligned pair of windows at the input rate. Returns the speech segments that
    /// completed, each with the stream it came from, in order of their start.
    pub fn process(&mut self, mic: &[f32], sys: &[f32]) -> Result<Vec<(SpeechSegment, DeviceType)>> {
        self.last_mic.clear();
        self.last_sys.clear();
        self.mic_resampler.process(mic, &mut self.last_mic);
        self.sys_resampler.process(sys, &mut self.last_sys);
        self.windows += 1;

        if self.echo.is_echo(&self.last_mic, &self.last_sys) {
            self.echo_windows += 1;
            if self.echo_windows % 50 == 1 {
                debug!(
                    "🔁 Microphone window is echo of the system audio (r={:.2}, lag {:.0} ms); muted for transcription",
                    self.echo.last_score, self.echo.last_lag_ms
                );
            }
            for s in self.last_mic.iter_mut() {
                *s = 0.0;
            }
        }

        let mut out: Vec<(SpeechSegment, DeviceType)> = Vec::new();
        for segment in self.mic_vad.process_audio(&self.last_mic)? {
            out.push((segment, DeviceType::Microphone));
        }
        for segment in self.sys_vad.process_audio(&self.last_sys)? {
            out.push((segment, DeviceType::System));
        }
        out.sort_by(|a, b| a.0.start_timestamp_ms.partial_cmp(&b.0.start_timestamp_ms).unwrap_or(std::cmp::Ordering::Equal));
        Ok(out)
    }

    /// End of the recording: whatever speech is still open on either stream.
    pub fn flush(&mut self) -> Result<Vec<(SpeechSegment, DeviceType)>> {
        let mut out: Vec<(SpeechSegment, DeviceType)> = Vec::new();
        for segment in self.mic_vad.flush()? {
            out.push((segment, DeviceType::Microphone));
        }
        for segment in self.sys_vad.flush()? {
            out.push((segment, DeviceType::System));
        }
        out.sort_by(|a, b| a.0.start_timestamp_ms.partial_cmp(&b.0.start_timestamp_ms).unwrap_or(std::cmp::Ordering::Equal));
        if self.windows > 0 {
            info!(
                "🎙️ Streams: {} windows, {} muted as echo ({:.0}%)",
                self.windows, self.echo_windows, self.echo_windows as f64 * 100.0 / self.windows as f64
            );
        }
        Ok(out)
    }

    /// Whether either stream is inside a speech segment right now.
    pub fn in_speech(&self) -> bool {
        self.mic_vad.in_speech() || self.sys_vad.in_speech()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Speech-like audio: syllables at 4 Hz with a pitch glide, harmonics up to 3 kHz
    /// under three formant bumps. Silero detects it as speech at any rate. `seed`
    /// changes pitch and melody so two voices differ.
    fn speech_like(seconds: f32, rate: u32, seed: f32, on: impl Fn(f32) -> bool) -> Vec<f32> {
        let n = (seconds * rate as f32) as usize;
        (0..n)
            .map(|i| {
                let t = i as f32 / rate as f32;
                if !on(t) {
                    return 0.0;
                }
                let syllable = ((t * 4.0).fract() * std::f32::consts::PI).sin().max(0.0);
                let f0 = 120.0 + seed * 30.0 + 40.0 * ((t * 4.0).floor() * 1.7 + seed).sin();
                let mut v = 0.0;
                for k in 1..=25 {
                    let f = f0 * k as f32;
                    let formant = (-((f - 600.0) / 250.0).powi(2)).exp()
                        + 0.6 * (-((f - 1500.0) / 300.0).powi(2)).exp()
                        + 0.3 * (-((f - 2500.0) / 400.0).powi(2)).exp();
                    v += (formant + 0.05) / k as f32 * (2.0 * std::f32::consts::PI * f * t).sin();
                }
                0.25 * syllable * v
            })
            .collect()
    }

    fn delayed_copy(x: &[f32], delay_samples: usize, gain: f32, noise: f32) -> Vec<f32> {
        let mut rng = 12345u32;
        (0..x.len())
            .map(|i| {
                rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
                let n = ((rng >> 8) as f32 / (1u32 << 24) as f32 - 0.5) * 2.0 * noise;
                let echo = if i >= delay_samples { x[i - delay_samples] * gain } else { 0.0 };
                echo + n
            })
            .collect()
    }

    #[test]
    fn decimator_keeps_time_and_passes_low_frequencies() {
        let mut d = Decimator::new(3);
        let input: Vec<f32> = (0..96_000).map(|i| (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 48_000.0).sin()).collect();
        let mut out = Vec::new();
        for chunk in input.chunks(2400) {
            d.process(chunk, &mut out);
        }
        assert!((out.len() as i64 - 32_000).abs() <= 20, "got {} samples", out.len());
        let r = rms(&out[8000..]);
        assert!((r - 0.707).abs() < 0.02, "440 Hz tone attenuated: rms {}", r);

        let mut d = Decimator::new(3);
        let high: Vec<f32> = (0..96_000).map(|i| (2.0 * std::f32::consts::PI * 12_000.0 * i as f32 / 48_000.0).sin()).collect();
        let mut out = Vec::new();
        d.process(&high, &mut out);
        assert!(rms(&out[8000..]) < 0.02, "12 kHz leaked through");
    }

    #[test]
    fn echo_is_recognised_and_own_speech_is_not() {
        let window = 9600; // 600 ms at 16 kHz
        let remote = speech_like(6.0, 16_000, 0.0, |_| true);
        let own = speech_like(6.0, 16_000, 1.7, |_| true);

        // Loudspeaker echo: 80 ms later, a third of the level, with room noise
        let echo = delayed_copy(&remote, 1280, 0.33, 0.01);
        let mut det = EchoDetector::new();
        let mut scores = Vec::new();
        for (m, s) in echo.chunks(window).zip(remote.chunks(window)) {
            scores.push(det.score(m, s));
        }
        let hits = scores.iter().filter(|r| **r >= ECHO_THRESHOLD).count();
        assert!(hits >= scores.len() - 1, "echo missed: {:?}", scores);
        assert!((det.last_lag_ms - 80.0).abs() < 2.0, "lag {} ms", det.last_lag_ms);

        // Somebody else talking on this side: no relation to the system audio
        let mut det = EchoDetector::new();
        let scores: Vec<f32> = own.chunks(window).zip(remote.chunks(window)).map(|(m, s)| det.score(m, s)).collect();
        assert!(scores.iter().all(|r| *r < ECHO_THRESHOLD), "own speech taken for echo: {:?}", scores);

        // Double talk: own voice on top of the echo stays a microphone window
        let mixed: Vec<f32> = own.iter().zip(&echo).map(|(a, b)| a + b).collect();
        let mut det = EchoDetector::new();
        let scores: Vec<f32> = mixed.chunks(window).zip(remote.chunks(window)).map(|(m, s)| det.score(m, s)).collect();
        assert!(scores.iter().all(|r| *r < ECHO_THRESHOLD), "double talk muted: {:?}", scores);

        // Silence on either side is never echo
        let mut det = EchoDetector::new();
        assert_eq!(det.score(&vec![0.0; window], &remote[..window]), 0.0);
        assert_eq!(det.score(&remote[..window], &vec![0.0; window]), 0.0);
    }

    #[test]
    fn streams_are_segmented_separately_and_echo_is_not_transcribed_twice() {
        if crate::ensure_onnx_runtime_available().is_err() {
            eprintln!("onnx runtime unavailable; skipping");
            return;
        }
        let rate = 48_000u32;
        let window = 28_800; // the mixer's 600 ms window
        // Remote side talks 1-4 s and 9-12 s; this side talks 5-8 s
        let remote = speech_like(14.0, rate, 0.0, |t| (1.0..4.0).contains(&t) || (9.0..12.0).contains(&t));
        let own = speech_like(14.0, rate, 1.7, |t| (5.0..8.0).contains(&t));
        // The microphone hears this side plus an echo of the remote side
        let echo = delayed_copy(&remote, 48 * 80, 0.33, 0.005);
        let mic: Vec<f32> = own.iter().zip(&echo).map(|(a, b)| a + b).collect();

        let mut splitter = StreamSplitter::new(rate, 500).unwrap();
        let mut segments = Vec::new();
        for (m, s) in mic.chunks(window).zip(remote.chunks(window)) {
            segments.extend(splitter.process(m, s).unwrap());
        }
        segments.extend(splitter.flush().unwrap());

        let describe: Vec<(String, f64, f64)> = segments
            .iter()
            .map(|(s, d)| (format!("{:?}", d), (s.start_timestamp_ms / 100.0).round() / 10.0, (s.end_timestamp_ms / 100.0).round() / 10.0))
            .collect();
        let system: Vec<_> = segments.iter().filter(|(_, d)| *d == DeviceType::System).collect();
        let microphone: Vec<_> = segments.iter().filter(|(_, d)| *d == DeviceType::Microphone).collect();
        assert_eq!(system.len(), 2, "system segments: {:?}", describe);
        assert_eq!(microphone.len(), 1, "microphone segments (echo must be muted): {:?}", describe);
        let (own_seg, _) = microphone[0];
        assert!((own_seg.start_timestamp_ms / 1000.0 - 5.0).abs() < 0.6, "{:?}", describe);
        assert!((own_seg.end_timestamp_ms / 1000.0 - 8.0).abs() < 0.8, "{:?}", describe);
        assert!(splitter.echo_windows >= 8, "echo windows muted: {}", splitter.echo_windows);
        // In order of start time
        let starts: Vec<f64> = segments.iter().map(|(s, _)| s.start_timestamp_ms).collect();
        assert!(starts.windows(2).all(|w| w[0] <= w[1]));
    }
}

