//! Tamlil: what the transcription engine hears is the mix of the microphone and the
//! system audio, the same sound the recording keeps.
//!
//! 0.5.4 transcribed the two sides as separate streams. A call app plays all remote
//! participants as one sound, so that only ever told "you" from "everyone else", and
//! without headphones the microphone hears the loudspeakers: muting that echo window by
//! window cut sentences into scraps, and what the detector missed was transcribed twice.
//! Voices are told apart by speaker identification, which works on the mix.
//!
//! [`MixedStream`] resamples the mix to 16 kHz, runs one speech detector on it and tags
//! each segment with the side that was louder while it lasted (speaker identification
//! uses that to decide who may be "You"). Speech without a pause is cut every
//! [`MAX_LIVE_SPEECH_MS`] at the quietest moment, so the live text never waits for minutes.

use anyhow::Result;
use std::collections::VecDeque;

use super::recording_state::DeviceType;
use super::vad::{ContinuousVadProcessor, SpeechSegment};

pub const SAMPLE_RATE: usize = 16_000;
/// Longest stretch of uninterrupted speech the live path holds back.
pub const MAX_LIVE_SPEECH_MS: u32 = 15_000;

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
// Mixed stream: one detector on the mix
// ---------------------------------------------------------------------------

/// Which source a mixed segment mostly came from. System audio wins only when it
/// clearly dominates, so a mic-only setup always reports the microphone.
pub(crate) fn dominant_source(mic_energy: f64, system_energy: f64) -> DeviceType {
    if system_energy > mic_energy * 1.5 && system_energy > 0.0 {
        DeviceType::System
    } else {
        DeviceType::Microphone
    }
}

fn energy(samples: &[f32]) -> f64 {
    samples.iter().map(|s| (*s as f64) * (*s as f64)).sum()
}

/// Energy of both sides during one window of the recording's timeline.
struct WindowEnergy {
    start_ms: f64,
    end_ms: f64,
    mic: f64,
    system: f64,
}

pub struct MixedStream {
    resampler: Resampler,
    vad: ContinuousVadProcessor,
    /// Windows that a segment still to come may cover.
    energies: VecDeque<WindowEnergy>,
    input_rate: f64,
    input_samples: u64,
    /// The mix at 16 kHz from the last `process` call.
    pub last_mix: Vec<f32>,
}

impl MixedStream {
    pub fn new(input_rate: u32, redemption_time_ms: u32) -> Result<Self> {
        Ok(Self {
            resampler: Resampler::new(input_rate),
            vad: ContinuousVadProcessor::new(SAMPLE_RATE as u32, redemption_time_ms)?.with_max_speech_ms(MAX_LIVE_SPEECH_MS),
            energies: VecDeque::new(),
            input_rate: input_rate as f64,
            input_samples: 0,
            last_mix: Vec::new(),
        })
    }

    /// One window of the mix, with the two sides it was made of. Returns the speech
    /// segments that completed, each tagged with the side that dominated it.
    pub fn process(&mut self, mix: &[f32], mic: &[f32], system: &[f32]) -> Result<Vec<(SpeechSegment, DeviceType)>> {
        let start_ms = self.input_samples as f64 * 1000.0 / self.input_rate;
        self.input_samples += mix.len() as u64;
        let end_ms = self.input_samples as f64 * 1000.0 / self.input_rate;
        self.energies.push_back(WindowEnergy { start_ms, end_ms, mic: energy(mic), system: energy(system) });

        self.last_mix.clear();
        self.resampler.process(mix, &mut self.last_mix);
        // The filter overshoots on a loud mix; the detector refuses samples beyond full scale
        for s in self.last_mix.iter_mut() {
            *s = s.clamp(-1.0, 1.0);
        }
        let segments = self.vad.process_audio(&self.last_mix)?;
        let tagged = self.tag(segments);
        // Nothing older than the longest open segment (plus its padding) is asked for again
        let horizon = end_ms - 2.0 * MAX_LIVE_SPEECH_MS as f64;
        while self.energies.front().is_some_and(|w| w.end_ms < horizon) {
            self.energies.pop_front();
        }
        Ok(tagged)
    }

    /// End of the recording: whatever speech is still open.
    pub fn flush(&mut self) -> Result<Vec<(SpeechSegment, DeviceType)>> {
        let segments = self.vad.flush()?;
        Ok(self.tag(segments))
    }

    /// Whether somebody is speaking right now.
    pub fn in_speech(&self) -> bool {
        self.vad.in_speech()
    }

    fn tag(&self, segments: Vec<SpeechSegment>) -> Vec<(SpeechSegment, DeviceType)> {
        segments
            .into_iter()
            .map(|s| {
                let (mic, system) = self
                    .energies
                    .iter()
                    .filter(|w| w.end_ms > s.start_timestamp_ms && w.start_ms < s.end_timestamp_ms)
                    .fold((0.0, 0.0), |(m, y), w| (m + w.mic, y + w.system));
                (s, dominant_source(mic, system))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|v| v * v).sum::<f32>() / x.len().max(1) as f32).sqrt()
    }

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
    fn dominant_source_prefers_microphone_unless_system_clearly_wins() {
        assert_eq!(dominant_source(0.0, 0.0), DeviceType::Microphone);
        assert_eq!(dominant_source(1.0, 1.2), DeviceType::Microphone);
        assert_eq!(dominant_source(1.0, 2.0), DeviceType::System);
        assert_eq!(dominant_source(0.0, 0.1), DeviceType::System);
        assert_eq!(energy(&[0.5, -0.5]), 0.5);
    }

    /// A mix at full scale must not trip the detector's input check.
    #[test]
    fn clipped_audio_is_accepted() {
        if crate::ensure_onnx_runtime_available().is_err() {
            return;
        }
        let loud: Vec<f32> = speech_like(3.0, 48_000, 0.0, |_| true).iter().map(|s| (s * 50.0).clamp(-1.0, 1.0)).collect();
        let mut stream = MixedStream::new(48_000, 500).unwrap();
        for w in loud.chunks(28_800) {
            stream.process(w, w, w).unwrap();
            assert!(stream.last_mix.iter().all(|s| s.abs() <= 1.0));
        }
    }

    /// Loudspeakers heard by the microphone: one line per utterance, none twice.
    #[test]
    fn echo_does_not_double_or_chop_speech() {
        if crate::ensure_onnx_runtime_available().is_err() {
            return;
        }
        let rate = 48_000u32;
        let remote = speech_like(14.0, rate, 0.0, |t| (1.0..4.0).contains(&t) || (9.0..12.0).contains(&t));
        let own = speech_like(14.0, rate, 1.7, |t| (5.5..7.5).contains(&t));
        let delay = 48 * 80;
        let mic: Vec<f32> = (0..own.len()).map(|i| own[i] + if i >= delay { remote[i - delay] * 0.33 } else { 0.0 }).collect();
        let mut stream = MixedStream::new(rate, 500).unwrap();
        let mut got = Vec::new();
        for (m, s) in mic.chunks(28_800).zip(remote.chunks(28_800)) {
            let mix: Vec<f32> = m.iter().zip(s).map(|(a, b)| (a + b).clamp(-1.0, 1.0)).collect();
            got.extend(stream.process(&mix, m, s).unwrap());
        }
        got.extend(stream.flush().unwrap());
        let seen: Vec<_> = got.iter().map(|(s, d)| (s.start_timestamp_ms, s.end_timestamp_ms, d.clone())).collect();
        assert_eq!(got.len(), 3, "{:?}", seen);
        assert_eq!(got[0].1, DeviceType::System, "{:?}", seen);
        assert_eq!(got[1].1, DeviceType::Microphone, "{:?}", seen);
        assert_eq!(got[2].1, DeviceType::System, "{:?}", seen);
    }

    /// Somebody who never pauses: text keeps coming, no audio is lost or repeated.
    #[test]
    fn uninterrupted_speech_is_cut_without_gaps_or_overlap() {
        if crate::ensure_onnx_runtime_available().is_err() {
            return;
        }
        let speech = speech_like(50.0, 16_000, 0.0, |t| (1.0..48.0).contains(&t));
        let silence = vec![0.0f32; 9_600];
        let mut stream = MixedStream::new(16_000, 500).unwrap();
        let mut got = Vec::new();
        let mut waited: f64 = 0.0;
        for (i, w) in speech.chunks(9_600).enumerate() {
            let now = (i + 1) as f64 * 600.0;
            for (s, _) in stream.process(w, &silence[..w.len()], w).unwrap() {
                waited = waited.max(now - s.start_timestamp_ms);
                got.push(s);
            }
        }
        got.extend(stream.flush().unwrap().into_iter().map(|(s, _)| s));
        let spans: Vec<_> = got.iter().map(|s| (s.start_timestamp_ms, s.end_timestamp_ms)).collect();
        assert!(got.len() >= 4, "{:?}", spans);
        assert!(waited <= MAX_LIVE_SPEECH_MS as f64 + 1_500.0, "held back {} ms: {:?}", waited, spans);
        for pair in got.windows(2) {
            assert!((pair[1].start_timestamp_ms - pair[0].end_timestamp_ms).abs() < 1.0, "{:?}", spans);
        }
        for s in &got {
            let ms = s.samples.len() as f64 / 16.0;
            assert!((ms - (s.end_timestamp_ms - s.start_timestamp_ms)).abs() < 1.0, "{:?}", spans);
        }
    }
}
