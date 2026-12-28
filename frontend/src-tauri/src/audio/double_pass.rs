//! Tamlil: the double pass.
//!
//! The live transcript is built from short voice-activity clips (half a second of
//! silence ends a clip). That keeps it close to real time, but it is also what hurts
//! accuracy: whisper sees a few seconds at a time, pads the rest of its 30-second
//! window and leans on its language prior. The double pass re-transcribes the meeting
//! in sections while it is still being recorded. Once `min_section_secs` of audio have
//! accumulated and the speakers pause for `pause_secs`, the audio up to that pause is
//! cut off and run again through the same loaded engine with the batch settings (clips
//! of up to 25 s cut at real silences), one clip at a time and always after any live
//! chunk that is waiting. The result replaces the live lines of that time range in the
//! saved transcript and in the UI. At stop, the tail since the last cut gets the same
//! treatment before the model is unloaded. Speakers who never pause are not interrupted:
//! nothing is cut until the recording ends.
//!
//! Pieces: [`Collector`] lives in the audio pipeline and sees the mixed audio and the
//! live VAD segments; it hands [`Section`]s to the runner task started by [`prepare`].
//! The transcription worker publishes its engine and its backlog so the runner can
//! yield to it. [`finish`] (stop sequence) waits for the runner to drain.

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use anyhow::{anyhow, Result};
use log::{debug, info, warn};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Runtime};
use tauri_plugin_store::StoreExt;
use tokio::sync::mpsc;

use super::recording_saver::TranscriptSegment;
use super::recording_state::DeviceType;
use super::transcription::{TranscriptUpdate, TranscriptionEngine};

pub const SAMPLE_RATE: usize = 16_000;
/// Longest clip handed to the engine (whisper's window is 30 s).
const MAX_CLIP_SAMPLES: usize = 25 * SAMPLE_RATE;
/// Silence that ends a clip in the second pass (the live path uses 500 ms).
const BATCH_VAD_REDEMPTION_MS: u32 = 2000;
/// Clips shorter than this are not worth a model call.
const MIN_CLIP_SAMPLES: usize = SAMPLE_RATE / 10;

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

const STORE_FILE: &str = "double_pass.json";
const STORE_KEY: &str = "settings";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Settings {
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Audio that must accumulate before a pause may close a section.
    #[serde(default = "default_min_section")]
    pub min_section_secs: f64,
    /// Silence that counts as a pause.
    #[serde(default = "default_pause")]
    pub pause_secs: f64,
}

fn default_true() -> bool { true }
fn default_min_section() -> f64 { 300.0 }
fn default_pause() -> f64 { 2.0 }

impl Default for Settings {
    fn default() -> Self {
        Self { enabled: true, min_section_secs: default_min_section(), pause_secs: default_pause() }
    }
}

impl Settings {
    /// Out-of-range values from a hand-edited file fall back to the defaults.
    pub fn normalised(mut self) -> Self {
        if !(30.0..=3600.0).contains(&self.min_section_secs) || !self.min_section_secs.is_finite() {
            self.min_section_secs = default_min_section();
        }
        if !(0.5..=10.0).contains(&self.pause_secs) || !self.pause_secs.is_finite() {
            self.pause_secs = default_pause();
        }
        self
    }
}

pub fn load_settings<R: Runtime>(app: &AppHandle<R>) -> Settings {
    let Ok(store) = app.store(STORE_FILE) else { return Settings::default() };
    store
        .get(STORE_KEY)
        .and_then(|v| serde_json::from_value::<Settings>(v).ok())
        .map(Settings::normalised)
        .unwrap_or_default()
}

pub fn save_settings<R: Runtime>(app: &AppHandle<R>, settings: &Settings) -> Result<()> {
    let store = app.store(STORE_FILE)?;
    store.set(STORE_KEY, serde_json::to_value(settings)?);
    store.save()?;
    Ok(())
}

#[tauri::command]
pub fn double_pass_get_settings<R: Runtime>(app: AppHandle<R>) -> Settings {
    load_settings(&app)
}

#[tauri::command]
pub fn double_pass_set_settings<R: Runtime>(app: AppHandle<R>, settings: Settings) -> Result<Settings, String> {
    let settings = settings.normalised();
    save_settings(&app, &settings).map_err(|e| e.to_string())?;
    Ok(settings)
}

/// Give up on the sections still waiting (the user does not want to wait at stop).
#[tauri::command]
pub fn double_pass_skip() {
    if let Some(runner) = RUNNER.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        runner.progress.cancelled.store(true, Ordering::SeqCst);
        info!("Double pass: remaining sections skipped on request");
    }
}

/// What the UI shows while sections are being refined.
#[derive(Debug, Clone, Serialize)]
pub struct ProgressEvent {
    /// "section" while recording, "tail" for the final pass at stop, "done" when the runner ends
    pub phase: &'static str,
    pub start: f64,
    pub end: f64,
    pub sections_done: usize,
    pub sections_queued: usize,
}

// ---------------------------------------------------------------------------
// 48 kHz -> 16 kHz: a stateful FIR low-pass and integer decimation, so the
// section audio has no seams at the 50 ms mixing windows.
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

enum Resampler {
    Fir(Decimator),
    Generic(u32),
}

impl Resampler {
    fn new(input_rate: u32) -> Self {
        if input_rate as usize % SAMPLE_RATE == 0 {
            Self::Fir(Decimator::new(input_rate as usize / SAMPLE_RATE))
        } else {
            Self::Generic(input_rate)
        }
    }

    fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        match self {
            Self::Fir(d) => d.process(input, out),
            Self::Generic(rate) => out.extend(super::audio_processing::resample_audio(input, *rate, SAMPLE_RATE as u32)),
        }
    }
}

// ---------------------------------------------------------------------------
// Collector: lives in the pipeline, decides where sections end
// ---------------------------------------------------------------------------

/// A live VAD segment as the pipeline sent it, kept so the second pass can tell
/// which device a clip mostly came from (that decides who may be "You").
#[derive(Debug, Clone)]
pub struct LiveSegment {
    pub start: f64,
    pub end: f64,
    pub device: DeviceType,
}

/// Audio handed to the runner: `[start, end)` seconds of the recording, 16 kHz mono.
pub struct Section {
    pub start: f64,
    pub end: f64,
    pub samples: Vec<i16>,
    pub live: Vec<LiveSegment>,
    pub is_tail: bool,
}

pub struct Collector {
    resampler: Resampler,
    scratch: Vec<f32>,
    /// 16 kHz audio since the last cut, as i16 to keep a long section affordable.
    audio: Vec<i16>,
    /// Absolute 16 kHz sample index of `audio[0]`.
    base: usize,
    total: usize,
    last_cut: f64,
    last_speech_end: Option<f64>,
    segments: Vec<LiveSegment>,
    settings: Settings,
    sender: mpsc::UnboundedSender<Section>,
    sections_sent: usize,
}

impl Collector {
    pub fn new(input_rate: u32, settings: Settings, sender: mpsc::UnboundedSender<Section>) -> Self {
        Self {
            resampler: Resampler::new(input_rate),
            scratch: Vec::new(),
            audio: Vec::new(),
            base: 0,
            total: 0,
            last_cut: 0.0,
            last_speech_end: None,
            segments: Vec::new(),
            settings,
            sender,
            sections_sent: 0,
        }
    }

    /// Current position on the recording's timeline, in seconds.
    pub fn now(&self) -> f64 {
        self.total as f64 / SAMPLE_RATE as f64
    }

    /// Mixed audio at the pipeline's rate, in the order it was recorded.
    pub fn push_audio(&mut self, mixed: &[f32]) {
        self.scratch.clear();
        self.resampler.process(mixed, &mut self.scratch);
        self.audio.extend(self.scratch.iter().map(|s| (s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16));
        self.total += self.scratch.len();
    }

    /// A live VAD segment was sent for transcription.
    pub fn on_segment(&mut self, start: f64, end: f64, device: DeviceType) {
        self.segments.push(LiveSegment { start, end, device });
        self.last_speech_end = Some(self.last_speech_end.map_or(end, |e| e.max(end)));
    }

    /// Called after every mixing window. Closes a section when the speakers have
    /// paused long enough after enough audio. Returns the section's range when one
    /// was sent.
    pub fn tick(&mut self, in_speech: bool) -> Option<(f64, f64)> {
        if in_speech {
            return None;
        }
        let now = self.now();
        match self.last_speech_end {
            None => {
                // Nobody has spoken since the last cut: drop the silence once it is long enough.
                if now - self.last_cut >= self.settings.min_section_secs {
                    self.cut_at(now, false);
                }
                None
            }
            Some(end) => {
                if now - end < self.settings.pause_secs || end - self.last_cut < self.settings.min_section_secs {
                    return None;
                }
                self.cut_at(end + self.settings.pause_secs / 2.0, false)
            }
        }
    }

    /// The recording ended: everything since the last cut is the tail.
    pub fn finish(mut self) {
        let now = self.now();
        self.cut_at(now, true);
        info!("Double pass: collector done, {} section(s) sent", self.sections_sent);
    }

    fn cut_at(&mut self, cut: f64, is_tail: bool) -> Option<(f64, f64)> {
        let cut_sample = ((cut * SAMPLE_RATE as f64) as usize).clamp(self.base, self.base + self.audio.len());
        let cut = cut_sample as f64 / SAMPLE_RATE as f64;
        let samples: Vec<i16> = self.audio.drain(..cut_sample - self.base).collect();
        self.base = cut_sample;
        let (live, rest): (Vec<LiveSegment>, Vec<LiveSegment>) = std::mem::take(&mut self.segments).into_iter().partition(|s| s.start < cut);
        self.segments = rest;
        self.last_speech_end = self.segments.iter().map(|s| s.end).fold(None, |m: Option<f64>, e| Some(m.map_or(e, |m| m.max(e))));
        let range = (self.last_cut, cut);
        self.last_cut = cut;
        if live.is_empty() {
            debug!("Double pass: {:.1}s-{:.1}s had no speech, dropped", range.0, range.1);
            return None;
        }
        let section = Section { start: range.0, end: range.1, samples, live, is_tail };
        info!(
            "Double pass: section {:.1}s-{:.1}s ({} live clips{}) queued",
            section.start, section.end, section.live.len(), if is_tail { ", tail" } else { "" }
        );
        if self.sender.send(section).is_err() {
            warn!("Double pass: runner is gone, section dropped");
            return None;
        }
        self.sections_sent += 1;
        Some(range)
    }
}

// ---------------------------------------------------------------------------
// Runner: one task per recording, fed by the collector
// ---------------------------------------------------------------------------

struct Progress {
    queued: AtomicUsize,
    done: AtomicUsize,
    cancelled: AtomicBool,
}

struct Runner {
    handle: tokio::task::JoinHandle<()>,
    progress: Arc<Progress>,
}

static RUNNER: Mutex<Option<Runner>> = Mutex::new(None);
/// Collector built by [`prepare`], picked up by the pipeline when it starts.
static PENDING_COLLECTOR: Mutex<Option<Collector>> = Mutex::new(None);
/// The engine the live worker is using right now (it can change with language routing).
static LIVE_ENGINE: Mutex<Option<TranscriptionEngine>> = Mutex::new(None);
/// Live chunks queued but not yet transcribed; the second pass waits for zero.
static LIVE_BACKLOG: AtomicI64 = AtomicI64::new(0);

fn clone_engine(e: &TranscriptionEngine) -> TranscriptionEngine {
    match e {
        TranscriptionEngine::Whisper(w) => TranscriptionEngine::Whisper(w.clone()),
        TranscriptionEngine::Parakeet(p) => TranscriptionEngine::Parakeet(p.clone()),
        TranscriptionEngine::Provider(p) => TranscriptionEngine::Provider(p.clone()),
    }
}

/// Worker hook: the engine live chunks go through (initially and after a route switch).
pub fn set_live_engine(engine: &TranscriptionEngine) {
    *LIVE_ENGINE.lock().unwrap_or_else(|e| e.into_inner()) = Some(clone_engine(engine));
}

/// Worker hook: a live chunk was queued.
pub fn live_queued() {
    LIVE_BACKLOG.fetch_add(1, Ordering::SeqCst);
}

/// Worker hook: a live chunk was processed (or skipped).
pub fn live_done() {
    LIVE_BACKLOG.fetch_sub(1, Ordering::SeqCst);
}

/// Recording start: read the settings and, when the feature is on, start the runner
/// and park a collector for the pipeline. Call before the pipeline is built.
pub fn prepare<R: Runtime>(app: &AppHandle<R>, input_rate: u32) {
    abort();
    LIVE_BACKLOG.store(0, Ordering::SeqCst);
    let settings = load_settings(app);
    if !settings.enabled {
        info!("Double pass: off");
        return;
    }
    let (tx, rx) = mpsc::unbounded_channel::<Section>();
    let progress = Arc::new(Progress { queued: AtomicUsize::new(0), done: AtomicUsize::new(0), cancelled: AtomicBool::new(false) });
    let handle = tokio::spawn(run(app.clone(), rx, progress.clone()));
    *RUNNER.lock().unwrap_or_else(|e| e.into_inner()) = Some(Runner { handle, progress });
    *PENDING_COLLECTOR.lock().unwrap_or_else(|e| e.into_inner()) = Some(Collector::new(input_rate, settings.clone(), tx));
    info!(
        "Double pass: on (sections of at least {:.0}s, cut at {:.1}s pauses)",
        settings.min_section_secs, settings.pause_secs
    );
}

/// Pipeline hook: the collector parked by [`prepare`], if any.
pub fn take_collector() -> Option<Collector> {
    PENDING_COLLECTOR.lock().unwrap_or_else(|e| e.into_inner()).take()
}

/// Whether a runner is active for the current recording.
pub fn is_active() -> bool {
    RUNNER.lock().unwrap_or_else(|e| e.into_inner()).is_some()
}

/// Stop sequence: wait for the queued sections (including the tail) to be refined.
/// Runs after the live worker finished and before the model is unloaded.
pub async fn finish<R: Runtime>(app: &AppHandle<R>) {
    PENDING_COLLECTOR.lock().unwrap_or_else(|e| e.into_inner()).take();
    let runner = RUNNER.lock().unwrap_or_else(|e| e.into_inner()).take();
    let Some(Runner { handle, progress }) = runner else { return };
    let started = Instant::now();
    let mut ticker = tokio::time::interval(std::time::Duration::from_millis(500));
    tokio::pin!(handle);
    loop {
        tokio::select! {
            res = &mut handle => {
                if let Err(e) = res { warn!("Double pass: runner task failed: {:?}", e); }
                break;
            }
            _ = ticker.tick() => {
                let done = progress.done.load(Ordering::SeqCst);
                let queued = progress.queued.load(Ordering::SeqCst);
                let _ = app.emit("recording-shutdown-progress", serde_json::json!({
                    "stage": "second_pass",
                    "message": format!("Second pass: refining the transcript ({} of {} sections, {}s)", done.min(queued), queued, started.elapsed().as_secs()),
                    "progress": 55,
                }));
            }
        }
    }
    *LIVE_ENGINE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    info!("Double pass: finished in {:.1}s", started.elapsed().as_secs_f32());
}

/// Drop the runner without waiting (recording failed to start, or was cleaned up).
pub fn abort() {
    PENDING_COLLECTOR.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(runner) = RUNNER.lock().unwrap_or_else(|e| e.into_inner()).take() {
        runner.progress.cancelled.store(true, Ordering::SeqCst);
        runner.handle.abort();
    }
    *LIVE_ENGINE.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

async fn run<R: Runtime>(app: AppHandle<R>, mut rx: mpsc::UnboundedReceiver<Section>, progress: Arc<Progress>) {
    let mut context = ClipContext::default();
    while let Some(section) = rx.recv().await {
        progress.queued.fetch_add(1, Ordering::SeqCst);
        if progress.cancelled.load(Ordering::SeqCst) {
            progress.done.fetch_add(1, Ordering::SeqCst);
            continue;
        }
        let _ = app.emit(
            "double-pass-progress",
            ProgressEvent {
                phase: if section.is_tail { "tail" } else { "section" },
                start: section.start,
                end: section.end,
                sections_done: progress.done.load(Ordering::SeqCst),
                sections_queued: progress.queued.load(Ordering::SeqCst),
            },
        );
        let started = Instant::now();
        let range = (section.start, section.end);
        match process_section(&app, section, &progress, &mut context).await {
            Ok(n) => info!(
                "Double pass: {:.1}s-{:.1}s refined into {} line(s) in {:.1}s",
                range.0, range.1, n, started.elapsed().as_secs_f32()
            ),
            Err(e) => warn!("Double pass: {:.1}s-{:.1}s kept the live lines: {}", range.0, range.1, e),
        }
        progress.done.fetch_add(1, Ordering::SeqCst);
    }
    let _ = app.emit(
        "double-pass-progress",
        ProgressEvent {
            phase: "done",
            start: 0.0,
            end: 0.0,
            sections_done: progress.done.load(Ordering::SeqCst),
            sections_queued: progress.queued.load(Ordering::SeqCst),
        },
    );
}

/// Wait until no live chunk is waiting for the engine. `false` when cancelled.
async fn wait_for_live_idle(progress: &Progress) -> bool {
    loop {
        if progress.cancelled.load(Ordering::SeqCst) {
            return false;
        }
        if LIVE_BACKLOG.load(Ordering::SeqCst) <= 0 {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

fn live_engine() -> Option<TranscriptionEngine> {
    LIVE_ENGINE.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(clone_engine)
}

/// Longest gap after which the previous clip no longer counts as context.
const CONTEXT_MAX_GAP_SECS: f64 = 30.0;
/// Characters of the previous clip handed to whisper as its prompt (it reads the
/// last ones; whisper's prompt window is 224 tokens).
const CONTEXT_MAX_CHARS: usize = 200;

/// The words just before the clip being transcribed, carried across sections.
#[derive(Debug, Default, Clone)]
pub struct ClipContext {
    text: String,
    end: f64,
}

impl ClipContext {
    /// Prompt for a clip starting at `start`, or `None` when the previous clip is
    /// too old, empty, or looks like a decoding loop (which would poison the next clip).
    pub fn prompt_for(&self, start: f64) -> Option<String> {
        if self.text.trim().is_empty() || start - self.end > CONTEXT_MAX_GAP_SECS || looks_degenerate(&self.text) {
            return None;
        }
        Some(tail_chars(self.text.trim(), CONTEXT_MAX_CHARS))
    }

    pub fn remember(&mut self, text: &str, end: f64) {
        self.text = text.to_string();
        self.end = end;
    }
}

fn tail_chars(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    let skip = count - max_chars;
    let cut = text.char_indices().nth(skip).map(|(i, _)| i).unwrap_or(0);
    // Start at a word boundary so the prompt does not open mid-word
    let tail = &text[cut..];
    match tail.find(char::is_whitespace) {
        Some(ws) if ws + 1 < tail.len() => tail[ws + 1..].to_string(),
        _ => tail.to_string(),
    }
}

/// A clip whose words mostly repeat is a whisper loop, not speech.
fn looks_degenerate(text: &str) -> bool {
    let words: Vec<&str> = text.split_whitespace().collect();
    if words.len() < 8 {
        return false;
    }
    let mut counts = std::collections::HashMap::new();
    for w in &words {
        *counts.entry(*w).or_insert(0usize) += 1;
    }
    let top = counts.values().copied().max().unwrap_or(0);
    top * 3 > words.len() || counts.len() * 3 < words.len()
}

/// One clip through whatever engine the live path is using. `prompt` is the text of
/// the preceding clip; only whisper can use it.
pub(crate) async fn transcribe_clip(engine: &TranscriptionEngine, samples: Vec<f32>, prompt: Option<String>) -> Result<(String, f32)> {
    match engine {
        TranscriptionEngine::Whisper(w) => {
            let language = crate::language_routing::session::whisper_language();
            let options = crate::whisper_engine::TranscribeOptions { initial_prompt: prompt, best_quality: true };
            let (text, confidence, _) = w.transcribe_audio_with_options(samples, language, options).await?;
            Ok((text, confidence))
        }
        TranscriptionEngine::Parakeet(p) => Ok((p.transcribe_audio(samples).await?, 0.9)),
        TranscriptionEngine::Provider(p) => {
            let language = crate::language_routing::session::whisper_language();
            let result = p.transcribe(samples, language).await.map_err(|e| anyhow!(e.to_string()))?;
            Ok((result.text, result.confidence.unwrap_or(0.85)))
        }
    }
}

/// Which live device a clip at `[start, end)` mostly overlapped.
fn device_for(live: &[LiveSegment], start: f64, end: f64) -> DeviceType {
    let mut mic = 0.0;
    let mut sys = 0.0;
    for s in live {
        let overlap = (s.end.min(end) - s.start.max(start)).max(0.0);
        match s.device {
            DeviceType::Microphone => mic += overlap,
            DeviceType::System => sys += overlap,
        }
    }
    if sys > mic { DeviceType::System } else { DeviceType::Microphone }
}

fn display_time(seconds: f64) -> String {
    let total = seconds.max(0.0) as u64;
    format!("[{:02}:{:02}]", total / 60, total % 60)
}

/// Re-transcribe one section and swap its lines in. Returns the number of new lines.
async fn process_section<R: Runtime>(app: &AppHandle<R>, section: Section, progress: &Progress, context: &mut ClipContext) -> Result<usize> {
    let audio: Vec<f32> = section.samples.iter().map(|s| *s as f32 / i16::MAX as f32).collect();
    let clips = tokio::task::spawn_blocking(move || -> Result<Vec<super::vad::SpeechSegment>> {
        let segments = super::vad::get_speech_chunks(&audio, BATCH_VAD_REDEMPTION_MS)?;
        let mut clips = Vec::new();
        for segment in &segments {
            if segment.samples.len() > MAX_CLIP_SAMPLES {
                clips.extend(super::common::split_segment_at_silence(segment, MAX_CLIP_SAMPLES));
            } else {
                clips.push(segment.clone());
            }
        }
        Ok(clips)
    })
    .await
    .map_err(|e| anyhow!("VAD task panicked: {}", e))??;

    debug!("Double pass: {:.1}s-{:.1}s has {} clip(s)", section.start, section.end, clips.len());
    let mut lines: Vec<TranscriptSegment> = Vec::new();
    for clip in clips {
        if clip.samples.len() < MIN_CLIP_SAMPLES {
            continue;
        }
        if !wait_for_live_idle(progress).await {
            return Err(anyhow!("skipped"));
        }
        let engine = live_engine().ok_or_else(|| anyhow!("no live engine"))?;
        if !engine.is_model_loaded().await {
            return Err(anyhow!("model unloaded"));
        }
        let start = section.start + clip.start_timestamp_ms / 1000.0;
        let end = section.start + clip.end_timestamp_ms / 1000.0;
        let (text, confidence) = transcribe_clip(&engine, clip.samples.clone(), context.prompt_for(start)).await?;
        let text = text.trim().to_string();
        if text.is_empty() {
            continue;
        }
        context.remember(&text, end);
        let speaker = crate::speaker_id::identify(&clip.samples, device_for(&section.live, start, end));
        if let Some(s) = speaker.as_ref().filter(|s| s.relabeled) {
            super::recording_commands::relabel_saved_speaker(s.index, &s.label);
            let _ = app.emit("speaker-renamed", s);
        }
        let sequence_id = super::transcription::next_sequence_id();
        lines.push(TranscriptSegment {
            id: format!("seg_{}", sequence_id),
            text,
            audio_start_time: start,
            audio_end_time: end,
            duration: end - start,
            display_time: display_time(start),
            confidence,
            sequence_id,
            speaker: speaker.as_ref().map(|s| s.label.clone()),
            speaker_index: speaker.as_ref().map(|s| s.index),
        });
    }
    if lines.is_empty() {
        return Err(anyhow!("the second pass heard no speech"));
    }
    let removed = super::recording_commands::replace_transcript_range(section.start, section.end, lines.clone());
    debug!("Double pass: replaced {} live line(s)", removed);
    let updates: Vec<TranscriptUpdate> = lines
        .iter()
        .map(|l| TranscriptUpdate {
            text: l.text.clone(),
            timestamp: l.display_time.clone(),
            source: "Audio".to_string(),
            sequence_id: l.sequence_id,
            chunk_start_time: l.audio_start_time,
            is_partial: false,
            confidence: l.confidence,
            audio_start_time: l.audio_start_time,
            audio_end_time: l.audio_end_time,
            duration: l.duration,
            speaker: l.speaker.clone(),
            speaker_index: l.speaker_index,
        })
        .collect();
    let _ = app.emit(
        "transcript-replaced",
        serde_json::json!({ "start": section.start, "end": section.end, "segments": updates }),
    );
    Ok(lines.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collector(min_section: f64, pause: f64) -> (Collector, mpsc::UnboundedReceiver<Section>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let settings = Settings { enabled: true, min_section_secs: min_section, pause_secs: pause };
        (Collector::new(48_000, settings, tx), rx)
    }

    fn advance(c: &mut Collector, seconds: f64) {
        // 50 ms windows of a quiet tone, like the pipeline sends
        let window: Vec<f32> = (0..2400).map(|i| (i as f32 * 0.05).sin() * 0.1).collect();
        let windows = (seconds / 0.05).round() as usize;
        for _ in 0..windows {
            c.push_audio(&window);
        }
    }

    #[test]
    fn decimator_keeps_time_and_passes_low_frequencies() {
        let mut d = Decimator::new(3);
        let secs = 2.0;
        let input: Vec<f32> = (0..(48_000.0 * secs) as usize)
            .map(|i| (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 48_000.0).sin())
            .collect();
        let mut out = Vec::new();
        for chunk in input.chunks(2400) {
            d.process(chunk, &mut out);
        }
        // One output per three inputs, minus the filter's warm-up
        assert!((out.len() as i64 - 32_000).abs() <= 20, "got {} samples", out.len());
        let rms = (out[8000..].iter().map(|s| s * s).sum::<f32>() / (out.len() - 8000) as f32).sqrt();
        assert!((rms - 0.707).abs() < 0.02, "440 Hz tone attenuated: rms {}", rms);

        // A tone above the new Nyquist is removed instead of aliased
        let mut d = Decimator::new(3);
        let high: Vec<f32> = (0..96_000)
            .map(|i| (2.0 * std::f32::consts::PI * 12_000.0 * i as f32 / 48_000.0).sin())
            .collect();
        let mut out = Vec::new();
        d.process(&high, &mut out);
        let rms = (out[8000..].iter().map(|s| s * s).sum::<f32>() / (out.len() - 8000) as f32).sqrt();
        assert!(rms < 0.02, "12 kHz leaked through: rms {}", rms);
    }

    #[test]
    fn cuts_at_a_pause_after_enough_audio_and_sends_the_tail() {
        let (mut c, mut rx) = collector(60.0, 2.0);
        // 70 s of talking in 10 s segments with short gaps: never a 2 s pause
        for i in 0..7 {
            advance(&mut c, 10.0);
            c.on_segment(i as f64 * 10.0 + 0.2, i as f64 * 10.0 + 9.5, DeviceType::Microphone);
            assert!(c.tick(false).is_none(), "cut too early at segment {}", i);
        }
        // Silence: 1.9 s after the last speech end is not a pause yet
        advance(&mut c, 1.4);
        assert!(c.tick(false).is_none());
        // 2 s after the last speech end (69.5 s) the section closes at 70.5 s
        advance(&mut c, 0.6);
        let cut = c.tick(false).expect("section expected");
        assert_eq!(cut.0, 0.0);
        assert!((cut.1 - 70.5).abs() < 0.06, "cut at {}", cut.1);
        let section = rx.try_recv().expect("section sent");
        assert_eq!(section.live.len(), 7);
        assert!(!section.is_tail);
        assert!((section.samples.len() as f64 / 16_000.0 - 70.5).abs() < 0.06);

        // Then more talking and the end of the recording
        advance(&mut c, 20.0);
        c.on_segment(72.0, 90.0, DeviceType::System);
        assert!(c.tick(false).is_none(), "not enough audio for a second section");
        c.finish();
        let tail = rx.try_recv().expect("tail sent");
        assert!(tail.is_tail);
        assert!((tail.start - 70.5).abs() < 0.06);
        assert!((tail.end - 92.0).abs() < 0.06);
        assert_eq!(tail.live.len(), 1);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn silence_is_dropped_without_a_section_and_speech_is_never_cut() {
        let (mut c, mut rx) = collector(60.0, 2.0);
        advance(&mut c, 61.0);
        assert!(c.tick(false).is_none());
        assert!(rx.try_recv().is_err(), "silence must not be transcribed");
        assert!(c.audio.len() < 16_000, "silent audio should have been released");

        // A speaker who never stops: the pause check never passes while speech is on
        for i in 0..12 {
            advance(&mut c, 10.0);
            c.on_segment(61.0 + i as f64 * 10.0, 71.0 + i as f64 * 10.0, DeviceType::Microphone);
            assert!(c.tick(true).is_none());
        }
        assert!(rx.try_recv().is_err());
        c.finish();
        let tail = rx.try_recv().expect("tail");
        assert_eq!(tail.live.len(), 12);
    }

    #[test]
    fn device_follows_the_overlapping_live_segment() {
        let live = vec![
            LiveSegment { start: 0.0, end: 5.0, device: DeviceType::Microphone },
            LiveSegment { start: 5.0, end: 20.0, device: DeviceType::System },
        ];
        assert_eq!(device_for(&live, 1.0, 4.0), DeviceType::Microphone);
        assert_eq!(device_for(&live, 3.0, 12.0), DeviceType::System);
        assert_eq!(device_for(&live, 30.0, 31.0), DeviceType::Microphone);
    }

    #[test]
    fn clip_context_prompts_with_the_recent_tail_only() {
        let mut ctx = ClipContext::default();
        assert_eq!(ctx.prompt_for(10.0), None, "nothing said yet");

        ctx.remember("שלום לכולם, נתחיל בסקירה של הרבעון", 12.0);
        assert_eq!(ctx.prompt_for(13.5).as_deref(), Some("שלום לכולם, נתחיל בסקירה של הרבעון"));
        assert_eq!(ctx.prompt_for(50.0), None, "too long ago");

        // Long text: only the last words, never cut inside a word or a character
        let long: String = (0..60).map(|i| format!("מילה{} ", i)).collect();
        ctx.remember(&long, 100.0);
        let p = ctx.prompt_for(101.0).unwrap();
        assert!(p.chars().count() <= CONTEXT_MAX_CHARS);
        assert!(p.starts_with("מילה"), "starts mid-word: {}", p);
        assert!(p.ends_with("מילה59"));

        // A decoding loop is not context
        ctx.remember("תודה תודה תודה תודה תודה תודה תודה תודה תודה", 200.0);
        assert_eq!(ctx.prompt_for(201.0), None);
        assert!(!looks_degenerate("אז מה שאמרתי קודם זה שהתקציב של השנה הבאה צריך להיות מוכן עד סוף החודש"));
    }

    #[test]
    fn second_pass_decodes_at_full_quality_on_any_tier() {
        use crate::whisper_engine::decoding_plan;
        assert_eq!(decoding_plan(false, 1, 0.4), (1, 0.4));
        assert_eq!(decoding_plan(true, 1, 0.4), (5, 0.0));
        assert_eq!(decoding_plan(true, 5, 0.1), (5, 0.0));
    }

    #[test]
    fn settings_fall_back_on_nonsense() {
        let s = Settings { enabled: false, min_section_secs: 1.0, pause_secs: 99.0 }.normalised();
        assert!(!s.enabled);
        assert_eq!(s.min_section_secs, 300.0);
        assert_eq!(s.pause_secs, 2.0);
    }
}
