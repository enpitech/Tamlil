//! Speaker identification: who is talking in each transcript segment.
//!
//! Every VAD speech chunk is turned into a speaker embedding with a small
//! WeSpeaker CAM++ model (ONNX, runs on CPU in a few milliseconds) and matched
//! against the speakers heard so far in the recording by cosine similarity.
//! New voices get the next free label: "Speaker 1", "Speaker 2", ...
//!
//! Who is "You": when the user has marked a remembered voice as their own
//! (`profiles::VoiceProfile::is_me`) that voice is "You" wherever it is heard.
//! Otherwise, while the "my microphone is only me" setting is on (default),
//! every chunk whose audio came mostly from the microphone (the pipeline tags
//! each VAD segment with its dominant source) is the user. Turn it off when
//! other people share the mic (a phone on speaker, a meeting room); voices are
//! then told apart by embedding alone.
//!
//! Labels are per recording; only voices the user names are stored.

pub mod commands;
pub mod fbank;
pub mod profiles;
pub mod voice_split;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use anyhow::{anyhow, Context, Result};
use ndarray::Array3;
use ort::execution_providers::CPUExecutionProvider;
use ort::inputs;
use ort::session::builder::GraphOptimizationLevel;
use ort::session::Session;
use ort::value::TensorRef;
use serde::Serialize;

use crate::audio::vad::SpeechSegment;
use crate::audio::RecordingDeviceType as DeviceType;

/// WeSpeaker CAM++ (VoxCeleb, large-margin fine-tuned), Apache-2.0, 28 MB.
pub const MODEL_FILE: &str = "wespeaker-voxceleb-campplus-lm.onnx";
pub const MODEL_URL: &str =
    "https://huggingface.co/Wespeaker/wespeaker-voxceleb-campplus-LM/resolve/c5e01c6fcffcce160861e7e79782828320192b5c/voxceleb_CAM%2B%2B_LM.onnx";
pub const MODEL_BYTES: u64 = 29_292_449;

/// Cosine similarity needed to join an existing speaker. Same-speaker clips of a
/// few seconds typically score 0.5-0.8 with CAM++, different speakers 0.0-0.3.
const SAME_SPEAKER_THRESHOLD: f32 = 0.45;
/// The same with enough speech on both sides. Measured on a 48-minute call with five
/// people: clips of 6 s and more score 0.8-0.94 against their own speaker and mostly
/// 0.4-0.6, at times 0.7, against somebody else.
const SAME_SPEAKER_THRESHOLD_LONG: f32 = 0.65;
const LONG_SECONDS: f32 = 6.0;
/// Shorter chunks are too unreliable to open a new speaker; they attach to the
/// closest existing one (or the previous speaker when nothing is close) unless
/// they are clearly nobody we know (see `CLEARLY_NEW_THRESHOLD`).
const MIN_SECONDS_FOR_NEW_SPEAKER: f32 = 3.0;
/// A chunk at least this long may open a new speaker when its similarity to
/// every known voice is below `CLEARLY_NEW_THRESHOLD`. Two seconds of a known
/// speaker can score as little as 0.2.
const MIN_SECONDS_FOR_CLEARLY_NEW: f32 = 1.2;
const CLEARLY_NEW_THRESHOLD: f32 = 0.15;
/// Hard cap so noise cannot create endless speakers.
const MAX_SPEAKERS: usize = 12;
/// Similarity needed to label a voice with a remembered (named) profile.
/// Calibration on FLEURS (qa/embed_reference.py): same speaker 0.55-0.89 between
/// halves of one clip, different speakers at most 0.31.
const PROFILE_MATCH_THRESHOLD: f32 = 0.5;
/// The next closest person must be at least this much less similar; a voice that
/// resembles two people stays "Speaker N" rather than getting the wrong name.
const PROFILE_MARGIN: f32 = 0.1;
/// A clip this similar to one remembered person, and this much less to anyone else,
/// is that person even when a cluster of this recording is close enough to take it.
const CERTAIN_PROFILE: f32 = 0.7;
const CERTAIN_MARGIN: f32 = 0.2;
/// A clip moves a speaker's centroid only when the next closest speaker is at least
/// this much less similar, so that clusters do not grow towards each other.
const CENTROID_MARGIN: f32 = 0.1;
/// Re-check unnamed speakers against remembered voices once their centroid
/// has this many clips (early guesses are noisy).
const PROFILE_RECHECK_AT: &[u32] = &[3, 6, 12];

static MODELS_DIR: OnceLock<PathBuf> = OnceLock::new();
static ENABLED: AtomicBool = AtomicBool::new(true);
/// "My microphone is only me": the first mic voice is "You" unless a remembered
/// voice is marked as the user.
static MIC_IS_ME: AtomicBool = AtomicBool::new(true);
static ENGINE: Mutex<Option<Arc<SpeakerEngine>>> = Mutex::new(None);
static TRACKER: Mutex<Option<SpeakerTracker>> = Mutex::new(None);

pub fn init(app_data_dir: &Path) {
    let dir = app_data_dir.join("models").join("speaker");
    if let Err(e) = std::fs::create_dir_all(&dir) {
        log::warn!("Could not create speaker models dir {}: {}", dir.display(), e);
    }
    let _ = MODELS_DIR.set(dir);
    profiles::init(app_data_dir);
}

/// Name the speaker with this index in the current recording and remember the
/// voice. Returns the new label for the index.
pub fn name_speaker(index: u32, name: &str) -> Result<SpeakerLabel> {
    let name = name.trim();
    if name.is_empty() {
        return Err(anyhow!("Name must not be empty"));
    }
    let mut guard = TRACKER.lock().map_err(|_| anyhow!("Speaker tracker poisoned"))?;
    let tracker = guard
        .as_mut()
        .ok_or_else(|| anyhow!("No speakers in the current recording"))?;
    let speaker = tracker
        .speakers
        .get(index as usize)
        .cloned()
        .ok_or_else(|| anyhow!("Speaker {} not found in the current recording", index))?;
    let profile = if profiles::is_me_alias(name) {
        profiles::with_mut(|store| store.upsert_me(&speaker.centroid, speaker.count))?
    } else {
        profiles::with_mut(|store| store.upsert_named(name, &speaker.centroid, speaker.count))?
    };
    let label = profile_label(&profile);
    let speaker = &mut tracker.speakers[index as usize];
    speaker.label = label.clone();
    speaker.profile_id = Some(profile.id);
    if label == "You" {
        tracker.has_you = true;
    }
    Ok(SpeakerLabel { index, label, confidence: 1.0, relabeled: true })
}

/// Apply a profile change (renamed, marked as "me", deleted) to the speakers of
/// the current recording. Returns the labels that changed.
pub fn relabel_profile(profile_id: &str, new_label: Option<&str>) -> Vec<SpeakerLabel> {
    let mut changed = Vec::new();
    if let Ok(mut guard) = TRACKER.lock() {
        if let Some(tracker) = guard.as_mut() {
            for (i, speaker) in tracker.speakers.iter_mut().enumerate() {
                if speaker.profile_id.as_deref() != Some(profile_id) {
                    continue;
                }
                let label = match new_label {
                    Some(l) => l.to_string(),
                    None => {
                        speaker.profile_id = None;
                        tracker.remote_count += 1;
                        format!("Speaker {}", tracker.remote_count)
                    }
                };
                if speaker.label != label {
                    speaker.label = label.clone();
                    changed.push(SpeakerLabel { index: i as u32, label, confidence: 1.0, relabeled: true });
                }
            }
        }
    }
    changed
}

/// Transcript label for a remembered voice: the user's own voice is "You".
pub fn profile_label(profile: &profiles::VoiceProfile) -> String {
    if profile.is_me {
        "You".to_string()
    } else {
        profile.name.clone()
    }
}

/// The label stored for a name typed by the user: "me" (or "אני") is "You".
pub fn stored_label(name: &str) -> String {
    let name = name.trim();
    if profiles::is_me_alias(name) {
        "You".to_string()
    } else {
        name.to_string()
    }
}

/// Rename a speaker in a meeting folder's transcripts.json (the copy next to
/// the audio, kept in step with the database). Returns the lines changed.
pub fn rename_in_transcript_file(folder: &Path, old: &str, new: &str) -> Result<usize> {
    let path = folder.join("transcripts.json");
    if !path.is_file() {
        return Ok(0);
    }
    let text = std::fs::read_to_string(&path)?;
    let mut json: serde_json::Value = serde_json::from_str(&text)?;
    let mut changed = 0;
    if let Some(segments) = json.get_mut("segments").and_then(|s| s.as_array_mut()) {
        for segment in segments.iter_mut() {
            if segment.get("speaker").and_then(|v| v.as_str()) == Some(old) {
                segment["speaker"] = serde_json::Value::String(new.to_string());
                changed += 1;
            }
        }
    }
    if changed > 0 {
        json["last_updated"] = serde_json::Value::String(chrono::Utc::now().to_rfc3339());
        let tmp = folder.join(".transcripts.json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(&json)?)?;
        std::fs::rename(&tmp, &path)?;
    }
    Ok(changed)
}

/// Current label of every speaker in the recording.
pub fn current_labels() -> Vec<SpeakerLabel> {
    TRACKER
        .lock()
        .ok()
        .and_then(|g| {
            g.as_ref().map(|t| {
                t.speakers
                    .iter()
                    .enumerate()
                    .map(|(i, s)| SpeakerLabel { index: i as u32, label: s.label.clone(), confidence: 1.0, relabeled: false })
                    .collect()
            })
        })
        .unwrap_or_default()
}

pub fn models_dir() -> Option<PathBuf> {
    MODELS_DIR.get().cloned()
}

pub fn model_path() -> Option<PathBuf> {
    models_dir().map(|d| d.join(MODEL_FILE))
}

pub fn model_is_available() -> bool {
    model_path()
        .and_then(|p| std::fs::metadata(p).ok())
        .map(|m| m.len() == MODEL_BYTES)
        .unwrap_or(false)
}

pub fn set_enabled(enabled: bool) {
    ENABLED.store(enabled, Ordering::SeqCst);
}

pub fn is_enabled() -> bool {
    ENABLED.load(Ordering::SeqCst)
}

pub fn set_mic_is_me(value: bool) {
    MIC_IS_ME.store(value, Ordering::SeqCst);
}

pub fn mic_is_me() -> bool {
    MIC_IS_ME.load(Ordering::SeqCst)
}

/// Enabled by the user and the model is on disk.
pub fn is_active() -> bool {
    is_enabled() && model_is_available()
}

/// Forget all speakers (call at the start of every recording).
pub fn reset_session() {
    if let Ok(mut guard) = TRACKER.lock() {
        *guard = Some(SpeakerTracker::for_session());
    }
}

/// Drop the loaded model (after deleting the file, or to free memory).
pub fn unload() {
    if let Ok(mut guard) = ENGINE.lock() {
        *guard = None;
    }
}

fn engine() -> Result<Arc<SpeakerEngine>> {
    if let Ok(guard) = ENGINE.lock() {
        if let Some(engine) = guard.as_ref() {
            return Ok(engine.clone());
        }
    }
    let path = model_path().ok_or_else(|| anyhow!("Speaker models directory not initialised"))?;
    if !model_is_available() {
        return Err(anyhow!("Speaker model not downloaded"));
    }
    let engine = Arc::new(SpeakerEngine::load(&path)?);
    if let Ok(mut guard) = ENGINE.lock() {
        *guard = Some(engine.clone());
    }
    Ok(engine)
}

/// Identify the speaker of a 16 kHz mono chunk. Returns `None` when speaker
/// identification is off, the model is missing, or the clip is unusable.
pub fn identify(audio_16k: &[f32], device: DeviceType) -> Option<SpeakerLabel> {
    if !is_active() {
        return None;
    }
    let engine = match engine() {
        Ok(e) => e,
        Err(e) => {
            log::warn!("Speaker identification unavailable: {}", e);
            return None;
        }
    };
    let embedding = match engine.embed(audio_16k) {
        Ok(Some(e)) => e,
        Ok(None) => return None,
        Err(e) => {
            log::warn!("Speaker embedding failed: {}", e);
            return None;
        }
    };
    let seconds = audio_16k.len() as f32 / fbank::SAMPLE_RATE as f32;
    let mut guard = TRACKER.lock().ok()?;
    let tracker = guard.get_or_insert_with(SpeakerTracker::for_session);
    Some(tracker.assign(&embedding, device, seconds))
}

/// Cut each segment (16 kHz) where the voice changes, so a line holds one person.
/// Segments come back unchanged when speaker identification is off.
pub fn split_by_voice(segments: Vec<SpeechSegment>) -> Vec<SpeechSegment> {
    if !is_active() {
        return segments;
    }
    match engine() {
        Ok(engine) => segments.into_iter().flat_map(|s| engine.split(s)).collect(),
        Err(e) => {
            log::warn!("Lines are not split by voice: {}", e);
            segments
        }
    }
}

/// Speaker labelling for a file (import, retranscription). Keeps its own tracker
/// so a live recording is never disturbed, and never guesses "You": a file has no
/// microphone channel, so every voice is numbered unless a remembered voice marked
/// as the user matches. `None` when the feature is off or the model is missing.
pub struct FileSpeakers {
    engine: Arc<SpeakerEngine>,
    tracker: SpeakerTracker,
    /// Number given at first -> name, for voices recognised only later in the file.
    recognised: Vec<(String, String)>,
}

impl FileSpeakers {
    pub fn new() -> Option<Self> {
        if !is_active() {
            return None;
        }
        match engine() {
            Ok(engine) => Some(Self::with_engine(engine)),
            Err(e) => {
                log::warn!("Speaker identification unavailable for this file: {}", e);
                None
            }
        }
    }

    /// For tests and tools that load the model themselves.
    pub fn with_engine(engine: Arc<SpeakerEngine>) -> Self {
        Self { engine, tracker: SpeakerTracker::with_mic_guess(false), recognised: Vec::new() }
    }

    /// Label one 16 kHz mono segment; `None` when it is too short or unusable.
    pub fn label(&mut self, audio_16k: &[f32]) -> Option<String> {
        let embedding = match self.engine.embed(audio_16k) {
            Ok(Some(e)) => e,
            Ok(None) => return None,
            Err(e) => {
                log::warn!("Speaker embedding failed: {}", e);
                return None;
            }
        };
        let seconds = audio_16k.len() as f32 / fbank::SAMPLE_RATE as f32;
        let before = self.tracker.labels();
        let given = self.tracker.assign(&embedding, DeviceType::System, seconds);
        if given.relabeled {
            self.recognised.push((before[given.index as usize].clone(), given.label.clone()));
        }
        Some(given.label)
    }

    /// The label a line ends up with once the whole file has been heard.
    pub fn settled(&self, label: Option<String>) -> Option<String> {
        label.map(|l| self.recognised.iter().find(|(old, _)| *old == l).map_or(l, |(_, name)| name.clone()))
    }

    pub fn speaker_count(&self) -> usize {
        self.tracker.speaker_count()
    }
}

// ============================================================================
// Embedding model
// ============================================================================

pub struct SpeakerEngine {
    session: Mutex<Session>,
    input_name: String,
    output_name: String,
}

impl SpeakerEngine {
    pub fn load(path: &Path) -> Result<Self> {
        crate::ensure_onnx_runtime_available()?;
        // Graph optimisation is OFF on purpose: with the bundled onnxruntime every
        // level above `Disable` silently corrupts this model's embeddings (verified
        // against the Kaldi/onnxruntime reference in qa/embed_reference.py: cosine
        // 1.000 disabled vs 0.04-0.5 at Level1+). The model is 28 MB; the cost is
        // a few milliseconds. TAMLIL_ORT_OPT=1..3 re-enables it for experiments.
        let opt_level = match std::env::var("TAMLIL_ORT_OPT").as_deref() {
            Ok("1") => GraphOptimizationLevel::Level1,
            Ok("2") => GraphOptimizationLevel::Level2,
            Ok("3") => GraphOptimizationLevel::Level3,
            _ => GraphOptimizationLevel::Disable,
        };
        let session = Session::builder()?
            .with_optimization_level(opt_level)?
            .with_execution_providers(vec![CPUExecutionProvider::default().build()])?
            .with_intra_threads(2)?
            .commit_from_file(path)
            .with_context(|| format!("Failed to load speaker model {}", path.display()))?;
        let input_name = session
            .inputs
            .first()
            .map(|i| i.name.clone())
            .ok_or_else(|| anyhow!("Speaker model has no inputs"))?;
        let output_name = session
            .outputs
            .first()
            .map(|o| o.name.clone())
            .ok_or_else(|| anyhow!("Speaker model has no outputs"))?;
        log::info!(
            "Speaker model loaded ({} -> {}) from {}",
            input_name,
            output_name,
            path.display()
        );
        Ok(Self {
            session: Mutex::new(session),
            input_name,
            output_name,
        })
    }

    /// `segment` cut where the voice changes (one part when it does not).
    pub fn split(&self, segment: SpeechSegment) -> Vec<SpeechSegment> {
        let ranges = voice_split::split_ranges(&segment.samples, |audio| self.embed(audio).ok().flatten());
        voice_split::cut_segment(segment, &ranges)
    }

    /// L2-normalised embedding of a 16 kHz clip, or `None` if too short.
    pub fn embed(&self, audio_16k: &[f32]) -> Result<Option<Vec<f32>>> {
        let Some(feats) = fbank::compute_fbank(audio_16k) else {
            return Ok(None);
        };
        if feats.len() < 20 {
            return Ok(None);
        }
        let frames = feats.len();
        let mut array = Array3::<f32>::zeros((1, frames, fbank::NUM_MEL_BINS));
        for (t, feat) in feats.iter().enumerate() {
            for (m, v) in feat.iter().enumerate() {
                array[[0, t, m]] = *v;
            }
        }
        let mut session = self
            .session
            .lock()
            .map_err(|_| anyhow!("Speaker model session poisoned"))?;
        let outputs = session.run(inputs![
            self.input_name.as_str() => TensorRef::from_array_view(array.view())?
        ])?;
        let output = outputs
            .get(self.output_name.as_str())
            .ok_or_else(|| anyhow!("Speaker model output '{}' missing", self.output_name))?
            .try_extract_array::<f32>()?;
        let mut embedding: Vec<f32> = output.iter().copied().collect();
        let norm = embedding.iter().map(|v| v * v).sum::<f32>().sqrt();
        if !norm.is_finite() || norm == 0.0 {
            return Ok(None);
        }
        for v in embedding.iter_mut() {
            *v /= norm;
        }
        Ok(Some(embedding))
    }
}

// ============================================================================
// Online clustering
// ============================================================================

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct SpeakerLabel {
    /// Stable zero-based index within the recording (drives the avatar).
    pub index: u32,
    /// Display label: "You", "Speaker 1", ...
    pub label: String,
    /// Similarity to the matched centroid (1.0 for a brand-new speaker).
    pub confidence: f32,
    /// The label of this index just changed (matched a remembered voice or was
    /// named by the user); earlier lines with this index should be updated.
    #[serde(default)]
    pub relabeled: bool,
}

#[derive(Debug, Clone)]
struct Speaker {
    /// Average voice, weighted by how long each clip is.
    centroid: Vec<f32>,
    count: u32,
    seconds: f32,
    label: String,
    /// Remembered voice this speaker was matched to or saved as.
    profile_id: Option<String>,
}

fn remembered_voice(embedding: &[f32]) -> Option<profiles::VoiceProfile> {
    remembered_voice_with(embedding, PROFILE_MATCH_THRESHOLD, PROFILE_MARGIN)
}

fn remembered_voice_with(embedding: &[f32], threshold: f32, margin: f32) -> Option<profiles::VoiceProfile> {
    profiles::with(|store| store.best_match(embedding))
        .flatten()
        .filter(|(_, sim, runner_up)| *sim >= threshold && sim - runner_up >= margin)
        .map(|(p, _, _)| p)
}

#[derive(Debug)]
pub struct SpeakerTracker {
    speakers: Vec<Speaker>,
    last_index: Option<usize>,
    remote_count: u32,
    has_you: bool,
    /// Label the first microphone voice "You" (no remembered "me" voice to rely on).
    guess_you: bool,
}

impl Default for SpeakerTracker {
    fn default() -> Self {
        Self { speakers: Vec::new(), last_index: None, remote_count: 0, has_you: false, guess_you: true }
    }
}

fn cosine(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b.iter()).map(|(x, y)| x * y).sum()
}

impl SpeakerTracker {
    /// Tracker for a new recording, honouring the "mic is me" setting. When a
    /// remembered voice is marked as the user, that voice decides who "You" is
    /// and the microphone guess is skipped.
    pub fn for_session() -> Self {
        let has_me = profiles::with(|store| store.has_me()).unwrap_or(false);
        Self { guess_you: mic_is_me() && !has_me, ..Self::default() }
    }

    pub fn with_mic_guess(guess_you: bool) -> Self {
        Self { guess_you, ..Self::default() }
    }

    pub fn assign(&mut self, embedding: &[f32], device: DeviceType, seconds: f32) -> SpeakerLabel {
        // "My microphone is only me": whatever comes mostly from the mic is the user.
        if self.guess_you && device == DeviceType::Microphone {
            if let Some(idx) = self.speakers.iter().position(|s| s.label == "You") {
                let sim = cosine(embedding, &self.speakers[idx].centroid);
                self.update_centroid(idx, embedding, seconds);
                self.last_index = Some(idx);
                return SpeakerLabel { index: idx as u32, label: "You".to_string(), confidence: sim.max(0.0), relabeled: false };
            }
            if self.speakers.len() < MAX_SPEAKERS {
                self.has_you = true;
                self.speakers.push(Speaker { centroid: embedding.to_vec(), count: 1, seconds, label: "You".to_string(), profile_id: None });
                let idx = self.speakers.len() - 1;
                self.last_index = Some(idx);
                return SpeakerLabel { index: idx as u32, label: "You".to_string(), confidence: 1.0, relabeled: false };
            }
        }

        let certain = (seconds >= MIN_SECONDS_FOR_NEW_SPEAKER)
            .then(|| remembered_voice_with(embedding, CERTAIN_PROFILE, CERTAIN_MARGIN))
            .flatten();
        self.assign_known(embedding, device, seconds, certain)
    }

    /// `certain`: the remembered person this clip clearly is, if any.
    fn assign_known(
        &mut self,
        embedding: &[f32],
        device: DeviceType,
        seconds: f32,
        certain: Option<profiles::VoiceProfile>,
    ) -> SpeakerLabel {
        let mut sims: Vec<(usize, f32)> =
            self.speakers.iter().enumerate().map(|(i, s)| (i, cosine(embedding, &s.centroid))).collect();
        sims.sort_by(|a, b| b.1.total_cmp(&a.1));
        let mut best = sims.first().copied();
        let mut holds_certain = false; // `best` carries the name of `certain`
        let runner_up = sims.get(1).map_or(-1.0, |s| s.1);
        if let (Some(profile), Some((i, _))) = (&certain, best) {
            let holder = self.speakers.iter().position(|s| s.profile_id.as_deref() == Some(profile.id.as_str()));
            match holder {
                Some(h) => {
                    best = Some((h, cosine(embedding, &self.speakers[h].centroid)));
                    holds_certain = true;
                }
                // The closest cluster is somebody else: this person speaks for the first time
                None if self.speakers[i].profile_id.is_some() && self.speakers.len() < MAX_SPEAKERS => best = None,
                _ => {}
            }
        }

        if let Some((i, sim)) = best {
            let room = self.speakers.len() < MAX_SPEAKERS;
            let can_open_new = room
                && (seconds >= MIN_SECONDS_FOR_NEW_SPEAKER
                    || (seconds >= MIN_SECONDS_FOR_CLEARLY_NEW && sim < CLEARLY_NEW_THRESHOLD));
            let same = if holds_certain {
                f32::NEG_INFINITY
            } else if seconds.min(self.speakers[i].seconds) >= LONG_SECONDS {
                SAME_SPEAKER_THRESHOLD_LONG
            } else {
                SAME_SPEAKER_THRESHOLD
            };
            if sim >= same || !can_open_new {
                // Short or similar enough: attach to the closest voice, unless it is
                // plainly a different person and we have a previous speaker to fall back on.
                let idx = if holds_certain || sim >= SAME_SPEAKER_THRESHOLD * 0.7 {
                    i
                } else {
                    self.last_index.unwrap_or(i)
                };
                // Only a confident match may move the centroid; an unsure attachment
                // keeps the label but must not drag the voice model towards a stranger.
                // A well-known voice is only refined by clips that clearly belong to it.
                let needed = if self.speakers[idx].seconds >= LONG_SECONDS { SAME_SPEAKER_THRESHOLD_LONG } else { same };
                let confident = sim >= needed && seconds >= MIN_SECONDS_FOR_NEW_SPEAKER && sim - runner_up >= CENTROID_MARGIN;
                if holds_certain || confident {
                    self.update_centroid(idx, embedding, seconds);
                }
                self.last_index = Some(idx);
                let relabeled = self.recheck_remembered(idx);
                return SpeakerLabel {
                    index: idx as u32,
                    label: self.speakers[idx].label.clone(),
                    confidence: sim.max(0.0),
                    relabeled,
                };
            }
        }

        // New voice: a remembered (named) voice wins, otherwise "You" / "Speaker N"
        let remembered = remembered_voice(embedding)
            .filter(|p| !self.speakers.iter().any(|s| s.profile_id.as_deref() == Some(p.id.as_str())));
        let (label, profile_id) = if let Some(profile) = remembered {
            let label = profile_label(&profile);
            if label == "You" {
                self.has_you = true;
            }
            (label, Some(profile.id))
        } else if self.guess_you && device == DeviceType::Microphone && !self.has_you {
            self.has_you = true;
            ("You".to_string(), None)
        } else {
            self.remote_count += 1;
            (format!("Speaker {}", self.remote_count), None)
        };
        self.speakers.push(Speaker {
            centroid: embedding.to_vec(),
            count: 1,
            seconds,
            label: label.clone(),
            profile_id,
        });
        let idx = self.speakers.len() - 1;
        self.last_index = Some(idx);
        SpeakerLabel { index: idx as u32, label, confidence: 1.0, relabeled: false }
    }

    /// Once an unnamed speaker has enough clips, see whether the averaged voice
    /// matches a remembered profile. Returns true when the label changed.
    fn recheck_remembered(&mut self, idx: usize) -> bool {
        let speaker = &self.speakers[idx];
        if speaker.profile_id.is_some() || !PROFILE_RECHECK_AT.contains(&speaker.count) {
            return false;
        }
        let Some(profile) = remembered_voice(&speaker.centroid) else {
            return false;
        };
        if self.speakers.iter().any(|s| s.profile_id.as_deref() == Some(profile.id.as_str())) {
            return false;
        }
        let label = profile_label(&profile);
        let speaker = &mut self.speakers[idx];
        if speaker.label == "You" && label != "You" {
            self.has_you = false;
        }
        if label == "You" {
            self.has_you = true;
        }
        speaker.label = label;
        speaker.profile_id = Some(profile.id);
        true
    }

    fn update_centroid(&mut self, idx: usize, embedding: &[f32], seconds: f32) {
        let speaker = &mut self.speakers[idx];
        let n = speaker.seconds / seconds.max(0.1);
        for (c, e) in speaker.centroid.iter_mut().zip(embedding.iter()) {
            *c = (*c * n + e) / (n + 1.0);
        }
        let norm = speaker.centroid.iter().map(|v| v * v).sum::<f32>().sqrt();
        if norm > 0.0 {
            for c in speaker.centroid.iter_mut() {
                *c /= norm;
            }
        }
        speaker.count += 1;
        speaker.seconds += seconds;
    }

    pub fn speaker_count(&self) -> usize {
        self.speakers.len()
    }

    fn labels(&self) -> Vec<String> {
        self.speakers.iter().map(|s| s.label.clone()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit(v: &[f32]) -> Vec<f32> {
        let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        v.iter().map(|x| x / n).collect()
    }

    #[test]
    fn clusters_similar_voices_and_opens_new_ones() {
        let mut t = SpeakerTracker::default();
        let a = unit(&[1.0, 0.0, 0.0, 0.0]);
        let a2 = unit(&[0.95, 0.1, 0.0, 0.0]);
        let b = unit(&[0.0, 1.0, 0.0, 0.0]);

        let first = t.assign(&a, DeviceType::Microphone, 3.0);
        assert_eq!(first.label, "You");
        assert_eq!(first.index, 0);

        let same = t.assign(&a2, DeviceType::Microphone, 3.0);
        assert_eq!(same.index, 0);
        assert!(same.confidence > 0.9);

        let other = t.assign(&b, DeviceType::System, 3.0);
        assert_eq!(other.label, "Speaker 1");
        assert_eq!(other.index, 1);
        assert_eq!(t.speaker_count(), 2);

        // A very short, unrelated clip must not create a third speaker
        let c = unit(&[0.0, 0.0, 1.0, 0.0]);
        let short = t.assign(&c, DeviceType::System, 1.0);
        assert_eq!(t.speaker_count(), 2);
        assert_eq!(short.index, 1, "falls back to the previous speaker");

        // "My microphone is only me": a different-sounding mic chunk is still "You"
        let d = unit(&[0.0, 0.0, 0.0, 1.0]);
        let second_mic = t.assign(&d, DeviceType::Microphone, 3.0);
        assert_eq!(second_mic.label, "You");
        assert_eq!(second_mic.index, 0);
        // ...but a different voice on system audio is a new speaker
        let far = t.assign(&d, DeviceType::System, 3.0);
        assert_eq!(far.label, "Speaker 2");
    }

    #[test]
    fn mic_guess_off_numbers_every_voice() {
        let mut t = SpeakerTracker::with_mic_guess(false);
        let a = unit(&[1.0, 0.0, 0.0]);
        let b = unit(&[0.0, 1.0, 0.0]);
        assert_eq!(t.assign(&a, DeviceType::Microphone, 3.0).label, "Speaker 1");
        assert_eq!(t.assign(&b, DeviceType::Microphone, 3.0).label, "Speaker 2");
        assert_eq!(t.assign(&a, DeviceType::Microphone, 3.0).index, 0);
    }

    #[test]
    fn me_profile_label_is_you() {
        let p = profiles::VoiceProfile {
            id: "x".into(),
            name: "Liran".into(),
            embedding: vec![1.0],
            samples: 1,
            others: Vec::new(),
            is_me: true,
            created_at: String::new(),
            updated_at: String::new(),
        };
        assert_eq!(profile_label(&p), "You");
        assert!(profiles::is_me_alias(" Me "));
        assert!(profiles::is_me_alias("אני"));
        assert!(!profiles::is_me_alias("Dana"));
    }

    #[test]
    fn short_but_clearly_different_voice_opens_a_speaker_without_polluting() {
        let mut t = SpeakerTracker::with_mic_guess(false);
        let a = unit(&[1.0, 0.0, 0.0]);
        let b = unit(&[0.0, 1.0, 0.0]);
        assert_eq!(t.assign(&a, DeviceType::System, 3.0).label, "Speaker 1");
        // 1.5 s of a voice orthogonal to Speaker 1: clearly new, gets its own label
        assert_eq!(t.assign(&b, DeviceType::System, 1.5).label, "Speaker 2");
        // 0.8 s of an unknown voice attaches to the previous speaker but leaves its centroid alone
        let c = unit(&[0.0, 0.0, 1.0]);
        let before = t.speakers[1].centroid.clone();
        let l = t.assign(&c, DeviceType::System, 0.8);
        assert_eq!(l.index, 1);
        assert_eq!(t.speakers[1].centroid, before);
        assert_eq!(t.speaker_count(), 2);
    }

    #[test]
    fn a_remembered_person_is_not_taken_by_somebody_elses_cluster() {
        let profile = |id: &str| profiles::VoiceProfile {
            id: id.into(),
            name: id.into(),
            embedding: Vec::new(),
            samples: 1,
            others: Vec::new(),
            is_me: false,
            created_at: String::new(),
            updated_at: String::new(),
        };
        let mut t = SpeakerTracker::with_mic_guess(false);
        let yossi = unit(&[1.0, 0.0, 0.0]);
        t.assign(&yossi, DeviceType::System, 5.0);
        t.speakers[0].profile_id = Some("yossi".into());
        // Close enough to Yossi's cluster to join it, but clearly Dana
        let dana = unit(&[0.5, 0.86, 0.0]);
        assert_eq!(t.assign_known(&dana, DeviceType::System, 5.0, None).index, 0);
        let centroid = t.speakers[0].centroid.clone();
        assert_eq!(t.assign_known(&dana, DeviceType::System, 5.0, Some(profile("dana"))).index, 1);
        assert_eq!(t.speakers[0].centroid, centroid);
        t.speakers[1].profile_id = Some("dana".into());
        // From then on the clip goes to the cluster that carries the name
        assert_eq!(t.assign_known(&yossi, DeviceType::System, 5.0, Some(profile("dana"))).index, 1);
    }

    #[test]
    fn long_clips_of_similar_voices_are_kept_apart() {
        let mut t = SpeakerTracker::with_mic_guess(false);
        let (a, b) = (unit(&[1.0, 0.0]), unit(&[0.55, 0.835]));
        assert_eq!(t.assign(&a, DeviceType::System, 10.0).index, 0);
        assert_eq!(t.assign(&b, DeviceType::System, 4.0).index, 0, "too short to tell");
        assert_eq!(t.assign(&b, DeviceType::System, 10.0).index, 1);
        assert_eq!(t.assign(&a, DeviceType::System, 10.0).index, 0);
        assert_eq!(t.assign(&b, DeviceType::System, 10.0).index, 1);
    }

    #[test]
    fn caps_speaker_count() {
        let mut t = SpeakerTracker::default();
        for i in 0..(MAX_SPEAKERS + 5) {
            let mut v = vec![0.0; MAX_SPEAKERS + 5];
            v[i] = 1.0;
            t.assign(&v, DeviceType::System, 5.0);
        }
        assert_eq!(t.speaker_count(), MAX_SPEAKERS);
    }

    #[test]
    fn default_state() {
        assert!(model_path().is_none() || model_path().is_some());
        assert!(is_enabled());
    }
}

#[cfg(test)]
mod rename_file_tests {
    use super::*;

    #[test]
    fn renames_speaker_in_transcript_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("transcripts.json");
        std::fs::write(
            &path,
            r#"{"version":"1.0","segments":[{"id":"a","text":"hi","speaker":"Speaker 1","speaker_index":1},{"id":"b","text":"yo","speaker":"You","speaker_index":0},{"id":"c","text":"ok","speaker":"Speaker 1","speaker_index":1}],"total_segments":3}"#,
        )
        .unwrap();
        assert_eq!(rename_in_transcript_file(dir.path(), "Speaker 1", "Dana").unwrap(), 2);
        let json: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let speakers: Vec<&str> = json["segments"].as_array().unwrap().iter().map(|s| s["speaker"].as_str().unwrap()).collect();
        assert_eq!(speakers, vec!["Dana", "You", "Dana"]);
        assert_eq!(json["total_segments"], 3, "other fields are kept");
        assert!(json.get("last_updated").is_some());
        assert_eq!(rename_in_transcript_file(dir.path(), "Nobody", "X").unwrap(), 0);
        assert_eq!(rename_in_transcript_file(&dir.path().join("missing"), "a", "b").unwrap(), 0);
    }

    #[test]
    fn me_is_stored_as_you() {
        assert_eq!(stored_label(" me "), "You");
        assert_eq!(stored_label("אני"), "You");
        assert_eq!(stored_label("Dana"), "Dana");
    }
}
