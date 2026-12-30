// audio/transcription/worker.rs
//
// Parallel transcription worker pool and chunk processing logic.

use super::engine::TranscriptionEngine;
use super::provider::TranscriptionError;
use crate::audio::AudioChunk;
use log::{error, info, warn};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use tauri::{AppHandle, Emitter, Runtime};

// Sequence counter for transcript updates
static SEQUENCE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Tamlil: the next transcript sequence id, shared with the double pass so its
/// lines sort with the live ones.
pub fn next_sequence_id() -> u64 {
    SEQUENCE_COUNTER.fetch_add(1, Ordering::SeqCst)
}

// Speech detection flag - reset per recording session
static SPEECH_DETECTED_EMITTED: AtomicBool = AtomicBool::new(false);

/// Reset the speech detected flag for a new recording session
pub fn reset_speech_detected_flag() {
    SPEECH_DETECTED_EMITTED.store(false, Ordering::SeqCst);
    info!("🔍 SPEECH_DETECTED_EMITTED reset to: {}", SPEECH_DETECTED_EMITTED.load(Ordering::SeqCst));
}

/// Returns true if the transcript text is non-trivial and should be emitted.
/// Filters empty/whitespace-only text; no confidence gating is applied.
/// A live chunk cut where the voice changes (one chunk when it does not).
fn split_chunk_by_voice(chunk: AudioChunk) -> Vec<AudioChunk> {
    if chunk.sample_rate != 16_000 {
        return vec![chunk];
    }
    let AudioChunk { data, sample_rate, timestamp, chunk_id, device_type } = chunk;
    let seconds = data.len() as f64 / sample_rate as f64;
    let segment = crate::audio::vad::SpeechSegment {
        samples: data,
        start_timestamp_ms: timestamp * 1000.0,
        end_timestamp_ms: (timestamp + seconds) * 1000.0,
        confidence: 1.0,
    };
    crate::speaker_id::split_by_voice(vec![segment])
        .into_iter()
        .map(|s| AudioChunk {
            data: s.samples,
            sample_rate,
            timestamp: s.start_timestamp_ms / 1000.0,
            chunk_id,
            device_type: device_type.clone(),
        })
        .collect()
}

fn should_emit_transcript(text: &str) -> bool {
    !text.trim().is_empty()
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct TranscriptUpdate {
    pub text: String,
    pub timestamp: String, // Wall-clock time for reference (e.g., "14:30:05")
    pub source: String,
    pub sequence_id: u64,
    pub chunk_start_time: f64, // Legacy field, kept for compatibility
    pub is_partial: bool,
    pub confidence: f32,
    // NEW: Recording-relative timestamps for playback sync
    pub audio_start_time: f64, // Seconds from recording start (e.g., 125.3)
    pub audio_end_time: f64,   // Seconds from recording start (e.g., 128.6)
    pub duration: f64,          // Segment duration in seconds (e.g., 3.3)
    /// Speaker label ("You", "Speaker 1", ...) when speaker identification is on
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker: Option<String>,
    /// Stable per-recording speaker index (drives the avatar in the UI)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker_index: Option<u32>,
}

// NOTE: get_transcript_history and get_recording_meeting_name functions
// have been moved to recording_commands.rs where they have access to RECORDING_MANAGER

/// Optimized parallel transcription task ensuring ZERO chunk loss
pub fn start_transcription_task<R: Runtime>(
    app: AppHandle<R>,
    transcription_receiver: tokio::sync::mpsc::UnboundedReceiver<AudioChunk>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        info!("🚀 Starting optimized parallel transcription task - guaranteeing zero chunk loss");

        // Initialize transcription engine (Whisper or Parakeet based on config)
        let transcription_engine = match super::engine::get_or_init_transcription_engine(&app).await {
            Ok(engine) => engine,
            Err(e) => {
                error!("Failed to initialize transcription engine: {}", e);
                let _ = app.emit("transcription-error", serde_json::json!({
                    "error": e,
                    "userMessage": "Recording failed: Unable to initialize speech recognition. Please check your model settings.",
                    "actionable": true,
                    "phase": "active"
                }));
                return;
            }
        };
        crate::audio::double_pass::set_live_engine(&transcription_engine);

        // Create parallel workers for faster processing while preserving ALL chunks
        const NUM_WORKERS: usize = 1; // Serial processing ensures transcripts emit in chronological order
        let (work_sender, work_receiver) = tokio::sync::mpsc::unbounded_channel::<AudioChunk>();
        let work_receiver = Arc::new(tokio::sync::Mutex::new(work_receiver));

        // Track completion: AtomicU64 for chunks queued, AtomicU64 for chunks completed
        let chunks_queued = Arc::new(AtomicU64::new(0));
        let chunks_completed = Arc::new(AtomicU64::new(0));
        let input_finished = Arc::new(AtomicBool::new(false));

        info!("📊 Starting {} transcription worker{} (serial mode for ordered emission)", NUM_WORKERS, if NUM_WORKERS == 1 { "" } else { "s" });

        // Spawn worker tasks
        let mut worker_handles = Vec::new();
        for worker_id in 0..NUM_WORKERS {
            let engine_clone = match &transcription_engine {
                TranscriptionEngine::Whisper(e) => TranscriptionEngine::Whisper(e.clone()),
                TranscriptionEngine::Parakeet(e) => TranscriptionEngine::Parakeet(e.clone()),
                TranscriptionEngine::Provider(p) => TranscriptionEngine::Provider(p.clone()),
            };
            let app_clone = app.clone();
            let work_receiver_clone = work_receiver.clone();
            let chunks_completed_clone = chunks_completed.clone();
            let input_finished_clone = input_finished.clone();
            let chunks_queued_clone = chunks_queued.clone();

            let worker_handle = tokio::spawn(async move {
                info!("👷 Worker {} started", worker_id);
                let mut engine_clone = engine_clone;

                // Language routing (auto mode): collect the first seconds of speech,
                // identify the language, and switch to the routed model if one is configured.
                let mut language_router = LanguageRouter::new(
                    crate::language_routing::session::auto_detection_wanted(&app_clone).await,
                );

                // PRE-VALIDATE model state to avoid repeated async calls per chunk
                let initial_model_loaded = engine_clone.is_model_loaded().await;
                let current_model = engine_clone
                    .get_current_model()
                    .await
                    .unwrap_or_else(|| "unknown".to_string());

                let engine_name = engine_clone.provider_name();

                if initial_model_loaded {
                    info!(
                        "✅ Worker {} pre-validation: {} model '{}' is loaded and ready",
                        worker_id, engine_name, current_model
                    );
                } else {
                    warn!("⚠️ Worker {} pre-validation: {} model not loaded - chunks may be skipped", worker_id, engine_name);
                }

                // Chunks waiting for the language decision (see LanguageRouter)
                let mut held: Vec<AudioChunk> = Vec::new();
                let mut hold = HoldLimit::default();

                loop {
                    // Try to get a chunk to process
                    let received = {
                        let mut receiver = work_receiver_clone.lock().await;
                        next_before(&mut receiver, hold.deadline()).await
                    };

                    let batch: Vec<AudioChunk> = match received {
                        Received::TimedOut => {
                            info!("🌐 Language still unknown: showing what was said with the current model");
                            hold.release();
                            std::mem::take(&mut held)
                        }
                        Received::Chunk(chunk) => {
                            // Language identification + model routing on the first seconds of
                            // speech. Chunks are held until the language is known, so the opening
                            // seconds are transcribed by the routed model rather than the global one
                            // (at most DETECTION_MAX_SECS of audio, then detection gives up).
                            // They wait at most DETECTION_MAX_HOLD: someone who says two words and
                            // pauses must see them. After that, lines go out with the current
                            // engine while identification keeps collecting speech.
                            if language_router.pending() {
                                if let Some(new_engine) =
                                    language_router.observe(&chunk, &engine_clone, &app_clone).await
                                {
                                    engine_clone = new_engine;
                                    crate::audio::double_pass::set_live_engine(&engine_clone);
                                }
                                if language_router.pending() && hold.start() {
                                    held.push(chunk);
                                    continue;
                                }
                            }
                            hold.release();
                            let mut batch = std::mem::take(&mut held);
                            batch.push(chunk);
                            batch
                        }
                        Received::Closed => {
                            hold.release();
                            if !held.is_empty() {
                                // The stream ended before the language was decided: transcribe
                                // what was held with the current engine.
                                language_router.abandon();
                                std::mem::take(&mut held)
                            } else {
                            // No more chunks available
                            if input_finished_clone.load(Ordering::SeqCst) {
                                // Double-check that all queued chunks are actually completed
                                let final_queued = chunks_queued_clone.load(Ordering::SeqCst);
                                let final_completed = chunks_completed_clone.load(Ordering::SeqCst);

                                if final_completed >= final_queued {
                                    info!(
                                        "👷 Worker {} finishing - all {}/{} chunks processed",
                                        worker_id, final_completed, final_queued
                                    );
                                    break;
                                } else {
                                    warn!("👷 Worker {} detected potential chunk loss: {}/{} completed, waiting...", worker_id, final_completed, final_queued);
                                    // AGGRESSIVE POLLING: Reduced from 50ms to 5ms for faster chunk detection during shutdown
                                    tokio::time::sleep(tokio::time::Duration::from_millis(5)).await;
                                }
                            } else {
                                // AGGRESSIVE POLLING: Reduced from 10ms to 1ms for faster response during shutdown
                                tokio::time::sleep(tokio::time::Duration::from_millis(1)).await;
                            }
                            continue;
                            }
                        }
                    };

                    // One person per line. The extra pieces count as queued chunks, so that
                    // the end-of-recording bookkeeping still adds up.
                    let received = batch.len();
                    let unsplit = batch.clone();
                    let batch = tokio::task::spawn_blocking(move || {
                        batch.into_iter().flat_map(split_chunk_by_voice).collect::<Vec<_>>()
                    })
                    .await
                    .unwrap_or_else(|e| {
                        error!("Splitting by voice failed: {}", e);
                        unsplit
                    });
                    for _ in received..batch.len() {
                        chunks_queued_clone.fetch_add(1, Ordering::SeqCst);
                        crate::audio::double_pass::live_queued();
                    }

                    for chunk in batch {
                            // PERFORMANCE OPTIMIZATION: Reduce logging in hot path
                            // Only log every 10th chunk per worker to reduce I/O overhead
                            let should_log_this_chunk = chunk.chunk_id % 10 == 0;

                            if should_log_this_chunk {
                                info!(
                                    "👷 Worker {} processing chunk {} with {} samples",
                                    worker_id,
                                    chunk.chunk_id,
                                    chunk.data.len()
                                );
                            }

                            // Check if model is still loaded before processing
                            if !engine_clone.is_model_loaded().await {
                                warn!("⚠️ Worker {}: Model unloaded, but continuing to preserve chunk {}", worker_id, chunk.chunk_id);
                                // Still count as completed even if we can't process
                                chunks_completed_clone.fetch_add(1, Ordering::SeqCst);
                                crate::audio::double_pass::live_done();
                                continue;
                            }

                            let chunk_timestamp = chunk.timestamp;
                            let chunk_duration = chunk.data.len() as f64 / chunk.sample_rate as f64;

                            // Speaker identification runs on a copy of the chunk (the chunk itself is
                            // moved into transcription). Skipped entirely when the feature is off.
                            let speaker_audio = if crate::speaker_id::is_active() {
                                Some((
                                    if chunk.sample_rate != 16_000 {
                                        crate::audio::audio_processing::resample_audio(&chunk.data, chunk.sample_rate, 16_000)
                                    } else {
                                        chunk.data.clone()
                                    },
                                    chunk.device_type.clone(),
                                ))
                            } else {
                                None
                            };

                            // Transcribe with provider-agnostic approach
                            match transcribe_chunk_with_provider(
                                &engine_clone,
                                chunk,
                                &app_clone,
                            )
                            .await
                            {
                                Ok((transcript, confidence_opt, is_partial)) => {
                                    let confidence_str = match confidence_opt {
                                        Some(c) => format!("{:.2}", c),
                                        None => "N/A".to_string(),
                                    };

                                    info!("🔍 Worker {} transcription result: text='{}', confidence={}, partial={}",
                worker_id, transcript, confidence_str, is_partial);

                                    if should_emit_transcript(&transcript)
                                        && !crate::audio::invented_lines::is_invented(&transcript, confidence_opt, chunk_duration)
                                    {
                                        // Who said it (only for chunks that produced text)
                                        let speaker = speaker_audio
                                            .as_ref()
                                            .and_then(|(audio, device)| crate::speaker_id::identify(audio, device.clone()));
                                        if let Some(s) = speaker.as_ref().filter(|s| s.relabeled) {
                                            // A remembered voice was recognised: earlier lines with this index get the name
                                            crate::audio::recording_commands::relabel_saved_speaker(s.index, &s.label);
                                            let _ = app_clone.emit("speaker-renamed", s);
                                        }
                                        // PERFORMANCE: Only log transcription results, not every processing step
                                        info!("✅ Worker {} transcribed: {} (confidence: {}, partial: {})",
                                              worker_id, transcript, confidence_str, is_partial);

                                        // Emit speech-detected event for frontend UX (only on first detection per session)
                                        // This is lightweight and provides better user feedback
                                        let current_flag = SPEECH_DETECTED_EMITTED.load(Ordering::SeqCst);
                                        info!("🔍 Checking speech-detected flag: current={}, will_emit={}", current_flag, !current_flag);

                                        if !current_flag {
                                            SPEECH_DETECTED_EMITTED.store(true, Ordering::SeqCst);
                                            match app_clone.emit("speech-detected", serde_json::json!({
                                                "message": "Speech activity detected"
                                            })) {
                                                Ok(_) => info!("🎤 ✅ First speech detected - successfully emitted speech-detected event"),
                                                Err(e) => error!("🎤 ❌ Failed to emit speech-detected event: {}", e),
                                            }
                                        } else {
                                            info!("🔍 Speech already detected in this session, not re-emitting");
                                        }

                                        // Generate sequence ID and calculate timestamps FIRST
                                        let sequence_id = SEQUENCE_COUNTER.fetch_add(1, Ordering::SeqCst);
                                        let audio_start_time = chunk_timestamp; // Already in seconds from recording start
                                        let audio_end_time = chunk_timestamp + chunk_duration;

                                        // Save structured transcript segment to recording manager (only final results)
                                        // Save ALL segments (partial and final) to ensure complete JSON
                                        // Create structured segment with full timestamp data
                                        // NOTE: This is now handled via the transcript-update event emission below
                                        // The recording_commands module listens to these events and saves them
                                        // This decouples the transcription worker from direct RECORDING_MANAGER access

                                        // Emit transcript update with NEW recording-relative timestamps

                                        let update = TranscriptUpdate {
                                            text: transcript,
                                            timestamp: format_current_timestamp(), // Wall-clock for reference
                                            source: "Audio".to_string(),
                                            sequence_id,
                                            chunk_start_time: chunk_timestamp, // Legacy compatibility
                                            is_partial,
                                            confidence: confidence_opt.unwrap_or(0.85), // Default for providers without confidence
                                            // NEW: Recording-relative timestamps for sync
                                            audio_start_time,
                                            audio_end_time,
                                            duration: chunk_duration,
                                            speaker: speaker.as_ref().map(|s| s.label.clone()),
                                            speaker_index: speaker.as_ref().map(|s| s.index),
                                        };

                                        if let Err(e) = app_clone.emit("transcript-update", &update)
                                        {
                                            error!(
                                                "Worker {}: Failed to emit transcript update: {}",
                                                worker_id, e
                                            );
                                        }
                                        // PERFORMANCE: Removed verbose logging of every emission
                                    }
                                }
                                Err(e) => {
                                    // Improved error handling with specific cases
                                    match e {
                                        TranscriptionError::AudioTooShort { .. } => {
                                            // Skip silently, this is expected for very short chunks
                                            info!("Worker {}: {}", worker_id, e);
                                            chunks_completed_clone.fetch_add(1, Ordering::SeqCst);
                                            crate::audio::double_pass::live_done();
                                            continue;
                                        }
                                        TranscriptionError::ModelNotLoaded => {
                                            warn!("Worker {}: Model unloaded during transcription", worker_id);
                                            chunks_completed_clone.fetch_add(1, Ordering::SeqCst);
                                            crate::audio::double_pass::live_done();
                                            continue;
                                        }
                                        _ => {
                                            warn!("Worker {}: Transcription failed: {}", worker_id, e);
                                            let _ = app_clone.emit("transcription-warning", e.to_string());
                                        }
                                    }
                                }
                            }

                            // Mark chunk as completed
                            let completed =
                                chunks_completed_clone.fetch_add(1, Ordering::SeqCst) + 1;
                            crate::audio::double_pass::live_done();
                            let queued = chunks_queued_clone.load(Ordering::SeqCst);

                            // PERFORMANCE: Only log progress every 5th chunk to reduce I/O overhead
                            if completed % 5 == 0 || should_log_this_chunk {
                                info!(
                                    "Worker {}: Progress {}/{} chunks ({:.1}%)",
                                    worker_id,
                                    completed,
                                    queued,
                                    (completed as f64 / queued.max(1) as f64 * 100.0)
                                );
                            }

                            // Emit progress event for frontend
                            let progress_percentage = if queued > 0 {
                                (completed as f64 / queued as f64 * 100.0) as u32
                            } else {
                                100
                            };

                            let _ = app_clone.emit("transcription-progress", serde_json::json!({
                                "worker_id": worker_id,
                                "chunks_completed": completed,
                                "chunks_queued": queued,
                                "progress_percentage": progress_percentage,
                                "message": format!("Worker {} processing... ({}/{})", worker_id, completed, queued)
                            }));
                    }
                }

                info!("👷 Worker {} completed", worker_id);
            });

            worker_handles.push(worker_handle);
        }

        // Main dispatcher: receive chunks and distribute to workers
        let mut receiver = transcription_receiver;
        while let Some(chunk) = receiver.recv().await {
            let queued = chunks_queued.fetch_add(1, Ordering::SeqCst) + 1;
            crate::audio::double_pass::live_queued();
            info!(
                "📥 Dispatching chunk {} to workers (total queued: {})",
                chunk.chunk_id, queued
            );

            if let Err(_) = work_sender.send(chunk) {
                error!("❌ Failed to send chunk to workers - this should not happen!");
                break;
            }
        }

        // Signal that input is finished
        input_finished.store(true, Ordering::SeqCst);
        drop(work_sender); // Close the channel to signal workers

        let total_chunks_queued = chunks_queued.load(Ordering::SeqCst);
        info!("📭 Input finished with {} total chunks queued. Waiting for all {} workers to complete...",
              total_chunks_queued, NUM_WORKERS);

        // Emit final chunk count to frontend
        let _ = app.emit("transcription-queue-complete", serde_json::json!({
            "total_chunks": total_chunks_queued,
            "message": format!("{} chunks queued for processing - waiting for completion", total_chunks_queued)
        }));

        // Wait for all workers to complete
        for (worker_id, handle) in worker_handles.into_iter().enumerate() {
            if let Err(e) = handle.await {
                error!("❌ Worker {} panicked: {:?}", worker_id, e);
            } else {
                info!("✅ Worker {} completed successfully", worker_id);
            }
        }

        // Final verification with retry logic to catch any stragglers
        let mut verification_attempts = 0;
        const MAX_VERIFICATION_ATTEMPTS: u32 = 10;

        loop {
            let final_queued = chunks_queued.load(Ordering::SeqCst);
            let final_completed = chunks_completed.load(Ordering::SeqCst);

            if final_queued == final_completed {
                info!(
                    "🎉 ALL {} chunks processed successfully - ZERO chunks lost!",
                    final_completed
                );
                break;
            } else if verification_attempts < MAX_VERIFICATION_ATTEMPTS {
                verification_attempts += 1;
                warn!("⚠️ Chunk count mismatch (attempt {}): {} queued, {} completed - waiting for stragglers...",
                     verification_attempts, final_queued, final_completed);

                // Wait a bit for any remaining chunks to be processed
                tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;
            } else {
                error!(
                    "❌ CRITICAL: After {} attempts, chunk loss detected: {} queued, {} completed",
                    MAX_VERIFICATION_ATTEMPTS, final_queued, final_completed
                );

                // Emit critical error event
                let _ = app.emit(
                    "transcript-chunk-loss-detected",
                    serde_json::json!({
                        "chunks_queued": final_queued,
                        "chunks_completed": final_completed,
                        "chunks_lost": final_queued - final_completed,
                        "message": "Some transcript chunks may have been lost during shutdown"
                    }),
                );
                break;
            }
        }

        info!("✅ Parallel transcription task completed - all workers finished, ready for model unload");
    })
}

/// How long early speech may wait for the language decision. The wait starts with the
/// first held chunk and happens once per recording.
#[derive(Default)]
struct HoldLimit {
    since: Option<tokio::time::Instant>,
    released: bool,
}

impl HoldLimit {
    /// Whether a chunk may (still) be held; starts the clock on the first one.
    fn start(&mut self) -> bool {
        if self.released {
            return false;
        }
        let since = *self.since.get_or_insert_with(tokio::time::Instant::now);
        since.elapsed() < crate::language_routing::session::DETECTION_MAX_HOLD
    }

    fn deadline(&self) -> Option<tokio::time::Instant> {
        self.since
            .filter(|_| !self.released)
            .map(|since| since + crate::language_routing::session::DETECTION_MAX_HOLD)
    }

    fn release(&mut self) {
        self.released = true;
    }
}

enum Received<T> {
    Chunk(T),
    TimedOut,
    Closed,
}

/// The next chunk, or `TimedOut` when none arrives before the deadline.
async fn next_before<T>(
    receiver: &mut tokio::sync::mpsc::UnboundedReceiver<T>,
    deadline: Option<tokio::time::Instant>,
) -> Received<T> {
    let next = match deadline {
        Some(deadline) => match tokio::time::timeout_at(deadline, receiver.recv()).await {
            Ok(next) => next,
            Err(_) => return Received::TimedOut,
        },
        None => receiver.recv().await,
    };
    next.map_or(Received::Closed, Received::Chunk)
}

/// Collects early speech, identifies its language and swaps the transcription
/// engine according to the configured language routes.
struct LanguageRouter {
    active: bool,
    buffer: Vec<f32>,
    attempts: u8,
}

impl LanguageRouter {
    const SAMPLE_RATE: usize = 16_000;
    const MAX_ATTEMPTS: u8 = 3;

    fn new(active: bool) -> Self {
        if active {
            info!("🌐 Language routing active: waiting for speech to identify the language");
        }
        Self { active, buffer: Vec::new(), attempts: 0 }
    }

    fn pending(&self) -> bool {
        self.active
    }

    /// Stop waiting for a decision (stream ended); held chunks go to the current engine.
    fn abandon(&mut self) {
        if self.active {
            info!("🌐 Language identification abandoned: stream ended before a decision");
        }
        self.active = false;
        self.buffer.clear();
    }

    /// Feed a chunk. Returns a replacement engine when routing selected a different model.
    async fn observe<R: Runtime>(
        &mut self,
        chunk: &AudioChunk,
        engine: &TranscriptionEngine,
        app: &AppHandle<R>,
    ) -> Option<TranscriptionEngine> {
        use crate::language_routing::session;

        let samples: Vec<f32> = if chunk.sample_rate != 16_000 {
            crate::audio::audio_processing::resample_audio(&chunk.data, chunk.sample_rate, 16_000)
        } else {
            chunk.data.clone()
        };
        self.buffer.extend_from_slice(&samples);

        let seconds = self.buffer.len() as f32 / Self::SAMPLE_RATE as f32;
        if seconds < session::DETECTION_WINDOW_SECS {
            return None;
        }

        self.attempts += 1;
        let preferred = session::routed_whisper_models(app).await;
        let detection = detect_language_with_available_whisper(engine, &self.buffer, &preferred).await;
        let (code, confidence) = match detection {
            Ok(result) => result,
            Err(e) => {
                warn!("🌐 Language detection unavailable, keeping the configured model: {}", e);
                self.active = false;
                self.buffer.clear();
                return None;
            }
        };

        let exhausted = self.attempts >= Self::MAX_ATTEMPTS || seconds >= session::DETECTION_MAX_SECS;
        if confidence < session::DETECTION_MIN_CONFIDENCE && !exhausted {
            info!(
                "🌐 Language guess '{}' ({:.2}) below threshold, collecting more speech",
                code, confidence
            );
            return None;
        }

        self.active = false;
        self.buffer.clear();
        session::set_detected(&code);

        let before_provider = engine.provider_name().to_string();
        let before_model = engine.get_current_model().await.unwrap_or_default();
        let config = session::resolve_transcript_config(app).await;

        let current_is_whisper = matches!(engine, TranscriptionEngine::Whisper(_));
        let same_engine = match config.provider.as_str() {
            "localWhisper" => current_is_whisper && before_model == config.model,
            "parakeet" => matches!(engine, TranscriptionEngine::Parakeet(_)) && before_model == config.model,
            _ => true,
        };

        if same_engine {
            info!("🌐 Detected '{}' ({:.2}); current model already matches the route", code, confidence);
            session::emit_routed(
                app,
                &session::RoutedLanguageEvent {
                    language: code,
                    confidence,
                    provider: config.provider,
                    model: config.model,
                    switched: false,
                },
            );
            return None;
        }

        info!(
            "🌐 Detected '{}' ({:.2}); switching transcription from {} '{}' to {} '{}'",
            code, confidence, before_provider, before_model, config.provider, config.model
        );
        if let Err(e) = super::engine::validate_transcription_model_ready(app).await {
            warn!("🌐 Routed model not ready ({}); keeping '{}'", e, before_model);
            let _ = app.emit(
                "transcription-error",
                &serde_json::json!({
                    "error": e,
                    "userMessage": format!(
                        "The model configured for '{}' is not available. Continuing with '{}'.",
                        code, before_model
                    ),
                    "actionable": true,
                    "phase": "active"
                }),
            );
            return None;
        }
        match super::engine::get_or_init_transcription_engine(app).await {
            Ok(new_engine) => {
                session::emit_routed(
                    app,
                    &session::RoutedLanguageEvent {
                        language: code,
                        confidence,
                        provider: config.provider,
                        model: config.model,
                        switched: true,
                    },
                );
                Some(new_engine)
            }
            Err(e) => {
                warn!("🌐 Failed to switch transcription engine ({}); keeping '{}'", e, before_model);
                None
            }
        }
    }
}

/// Identify the language of the buffered speech. Delegates to
/// `language_routing::session::identify_language`, which uses a general whisper
/// model (never a language-specific fine-tune when a general one is available).
async fn detect_language_with_available_whisper(
    engine: &TranscriptionEngine,
    audio: &[f32],
    preferred_models: &[String],
) -> std::result::Result<(String, f32), String> {
    let whisper = match engine {
        TranscriptionEngine::Whisper(w) => Some(w),
        _ => None,
    };
    crate::language_routing::session::identify_language(whisper, audio, preferred_models).await
}

/// Transcribe audio chunk using the appropriate provider (Whisper, Parakeet, or trait-based)
/// Returns: (text, confidence Option, is_partial)
async fn transcribe_chunk_with_provider<R: Runtime>(
    engine: &TranscriptionEngine,
    chunk: AudioChunk,
    app: &AppHandle<R>,
) -> std::result::Result<(String, Option<f32>, bool), TranscriptionError> {
    // Convert to 16kHz mono for transcription
    let transcription_data = if chunk.sample_rate != 16000 {
        crate::audio::audio_processing::resample_audio(&chunk.data, chunk.sample_rate, 16000)
    } else {
        chunk.data
    };

    // Skip VAD processing here since the pipeline already extracted speech using VAD
    let speech_samples = transcription_data;

    // Check for empty samples - improved error handling
    if speech_samples.is_empty() {
        warn!(
            "Audio chunk {} is empty, skipping transcription",
            chunk.chunk_id
        );
        return Err(TranscriptionError::AudioTooShort {
            samples: 0,
            minimum: 1600, // 100ms at 16kHz
        });
    }

    // Calculate energy for logging/monitoring only
    let energy: f32 =
        speech_samples.iter().map(|&x| x * x).sum::<f32>() / speech_samples.len() as f32;
    info!(
        "Processing speech audio chunk {} with {} samples (energy: {:.6})",
        chunk.chunk_id,
        speech_samples.len(),
        energy
    );

    // Transcribe using the appropriate engine (with improved error handling)
    match engine {
        TranscriptionEngine::Whisper(whisper_engine) => {
            // Language preference, with the auto-detected language pinned when routing is active
            let language = crate::language_routing::session::whisper_language();

            match whisper_engine
                .transcribe_audio_with_confidence(speech_samples, language)
                .await
            {
                Ok((text, confidence, is_partial)) => {
                    let cleaned_text = text.trim().to_string();
                    if cleaned_text.is_empty() {
                        return Ok((String::new(), Some(confidence), is_partial));
                    }

                    info!(
                        "Whisper transcription complete for chunk {}: '{}' (confidence: {:.2}, partial: {})",
                        chunk.chunk_id, cleaned_text, confidence, is_partial
                    );

                    Ok((cleaned_text, Some(confidence), is_partial))
                }
                Err(e) => {
                    error!(
                        "Whisper transcription failed for chunk {}: {}",
                        chunk.chunk_id, e
                    );

                    let transcription_error = TranscriptionError::EngineFailed(e.to_string());
                    let _ = app.emit(
                        "transcription-error",
                        &serde_json::json!({
                            "error": transcription_error.to_string(),
                            "userMessage": format!("Transcription failed: {}", transcription_error),
                            "actionable": false,
                            "phase": "active"
                        }),
                    );

                    Err(transcription_error)
                }
            }
        }
        TranscriptionEngine::Parakeet(parakeet_engine) => {
            match parakeet_engine.transcribe_audio(speech_samples).await {
                Ok(text) => {
                    let cleaned_text = text.trim().to_string();
                    if cleaned_text.is_empty() {
                        return Ok((String::new(), None, false));
                    }

                    info!(
                        "Parakeet transcription complete for chunk {}: '{}'",
                        chunk.chunk_id, cleaned_text
                    );

                    // Parakeet doesn't provide confidence or partial results
                    Ok((cleaned_text, None, false))
                }
                Err(e) => {
                    error!(
                        "Parakeet transcription failed for chunk {}: {}",
                        chunk.chunk_id, e
                    );

                    let transcription_error = TranscriptionError::EngineFailed(e.to_string());
                    let _ = app.emit(
                        "transcription-error",
                        &serde_json::json!({
                            "error": transcription_error.to_string(),
                            "userMessage": format!("Transcription failed: {}", transcription_error),
                            "actionable": false,
                            "phase": "active"
                        }),
                    );

                    Err(transcription_error)
                }
            }
        }
        TranscriptionEngine::Provider(provider) => {
            // NEW: Trait-based provider (clean, unified interface)
            let language = crate::language_routing::session::whisper_language();

            match provider.transcribe(speech_samples, language).await {
                Ok(result) => {
                    let cleaned_text = result.text.trim().to_string();
                    if cleaned_text.is_empty() {
                        return Ok((String::new(), result.confidence, result.is_partial));
                    }

                    let confidence_str = match result.confidence {
                        Some(c) => format!("confidence: {:.2}", c),
                        None => "no confidence".to_string(),
                    };

                    info!(
                        "{} transcription complete for chunk {}: '{}' ({}, partial: {})",
                        provider.provider_name(),
                        chunk.chunk_id,
                        cleaned_text,
                        confidence_str,
                        result.is_partial
                    );

                    Ok((cleaned_text, result.confidence, result.is_partial))
                }
                Err(e) => {
                    error!(
                        "{} transcription failed for chunk {}: {}",
                        provider.provider_name(),
                        chunk.chunk_id,
                        e
                    );

                    let _ = app.emit(
                        "transcription-error",
                        &serde_json::json!({
                            "error": e.to_string(),
                            "userMessage": format!("Transcription failed: {}", e),
                            "actionable": false,
                            "phase": "active"
                        }),
                    );

                    Err(e)
                }
            }
        }
    }
}

/// Format current timestamp (wall-clock time)
fn format_current_timestamp() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();

    let hours = (now.as_secs() / 3600) % 24;
    let minutes = (now.as_secs() / 60) % 60;
    let seconds = now.as_secs() % 60;

    format!("{:02}:{:02}:{:02}", hours, minutes, seconds)
}

/// Format recording-relative time as [MM:SS]
#[allow(dead_code)]
fn format_recording_time(seconds: f64) -> String {
    let total_seconds = seconds.floor() as u64;
    let minutes = total_seconds / 60;
    let secs = total_seconds % 60;

    format!("[{:02}:{:02}]", minutes, secs)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn keeps_short_acknowledgements() {
            assert!(should_emit_transcript("Yes"));
            assert!(should_emit_transcript("ok"));
        }

        #[test]
        fn drops_empty_and_whitespace_only() {
            assert!(!should_emit_transcript(""));
            assert!(!should_emit_transcript("   "));
        }

        #[tokio::test]
        async fn first_words_do_not_wait_for_more_speech() {
            use std::time::Duration;
            let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel::<u8>();
            sender.send(1).unwrap();
            let soon = Some(tokio::time::Instant::now() + Duration::from_millis(30));
            assert!(matches!(next_before(&mut receiver, soon).await, Received::Chunk(1)));
            // Silence after the first words: the wait ends by itself
            assert!(matches!(next_before(&mut receiver, soon).await, Received::TimedOut));
            // and nothing sent later is lost
            sender.send(2).unwrap();
            assert!(matches!(next_before(&mut receiver, None).await, Received::Chunk(2)));
            drop(sender);
            assert!(matches!(next_before(&mut receiver, None).await, Received::Closed));
        }

        #[test]
        fn speech_is_held_once_and_not_for_long() {
            let mut hold = HoldLimit::default();
            assert!(hold.deadline().is_none(), "nothing is waiting yet");
            assert!(hold.start());
            assert!(hold.deadline().is_some());
            hold.release();
            assert!(!hold.start() && hold.deadline().is_none(), "held a second time");

            let limit = crate::language_routing::session::DETECTION_MAX_HOLD;
            let mut late = HoldLimit { since: tokio::time::Instant::now().checked_sub(limit), released: false };
            assert!(!late.start(), "held past the limit");
        }
    }
