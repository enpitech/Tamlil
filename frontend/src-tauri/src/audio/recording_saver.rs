use std::sync::{Arc, Mutex};
use tokio::sync::Mutex as AsyncMutex;
use anyhow::Result;
use log::{info, warn, error};
use tauri::{AppHandle, Runtime, Emitter};
use tokio::sync::mpsc;
use serde::{Serialize, Deserialize};
use std::path::PathBuf;

use super::recording_state::AudioChunk;
use super::audio_processing::create_meeting_folder;
use super::incremental_saver::IncrementalAudioSaver;

/// Structured transcript segment for JSON export
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranscriptSegment {
    pub id: String,
    pub text: String,
    pub audio_start_time: f64, // Seconds from recording start
    pub audio_end_time: f64,   // Seconds from recording start
    pub duration: f64,          // Segment duration in seconds
    pub display_time: String,   // Formatted time for display like "[02:15]"
    pub confidence: f32,
    pub sequence_id: u64,
    /// Speaker label when speaker identification was on ("You", "Speaker 1", ...)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker_index: Option<u32>,
}

/// Meeting metadata structure
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeetingMetadata {
    pub version: String,
    pub meeting_id: Option<String>,
    pub meeting_name: Option<String>,
    pub created_at: String,
    pub completed_at: Option<String>,
    pub duration_seconds: Option<f64>,
    pub devices: DeviceInfo,
    pub audio_file: String,
    pub transcript_file: String,
    pub sample_rate: u32,
    pub status: String,  // "recording", "completed", "error"
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub microphone: Option<String>,
    pub system_audio: Option<String>,
}

/// Tamlil: a handle on the transcript lines of a recording that stays valid while
/// the saver itself is being moved through the stop sequence. The double pass
/// rewrites ranges through it.
#[derive(Clone)]
pub struct TranscriptStore {
    segments: Arc<Mutex<Vec<TranscriptSegment>>>,
    finalised_ranges: Arc<Mutex<Vec<(f64, f64)>>>,
    folder: Option<PathBuf>,
}

impl TranscriptStore {
    /// The double pass rewrote `[start, end)`: lines starting in it are replaced by
    /// `lines`, later live lines in it are ignored. Returns how many lines were removed.
    pub fn replace_range(&self, start: f64, end: f64, lines: Vec<TranscriptSegment>) -> usize {
        if let Ok(mut ranges) = self.finalised_ranges.lock() {
            ranges.push((start, end));
        }
        let removed = match self.segments.lock() {
            Ok(mut segments) => {
                let before = segments.len();
                segments.retain(|s| !(s.audio_start_time >= start && s.audio_start_time < end));
                let removed = before - segments.len();
                segments.extend(lines);
                segments.sort_by(|a, b| {
                    a.audio_start_time
                        .partial_cmp(&b.audio_start_time)
                        .unwrap_or(std::cmp::Ordering::Equal)
                        .then(a.sequence_id.cmp(&b.sequence_id))
                });
                removed
            }
            Err(_) => 0,
        };
        if let Some(folder) = &self.folder {
            if let Err(e) = write_transcripts_file(folder, &self.segments) {
                warn!("Failed to write transcripts after the double pass: {}", e);
            }
        }
        removed
    }
}

/// Write transcripts.json atomically from the shared line store.
fn write_transcripts_file(folder: &PathBuf, segments: &Arc<Mutex<Vec<TranscriptSegment>>>) -> Result<()> {
    let segments_clone = segments
        .lock()
        .map(|s| s.clone())
        .map_err(|_| anyhow::anyhow!("Failed to lock transcript segments"))?;
    info!("Writing {} transcript segments to JSON", segments_clone.len());

    let transcript_path = folder.join("transcripts.json");
    let temp_path = folder.join(".transcripts.json.tmp");
    let json = serde_json::json!({
        "version": "1.0",
        "segments": segments_clone,
        "last_updated": chrono::Utc::now().to_rfc3339(),
        "total_segments": segments_clone.len()
    });
    let json_string = serde_json::to_string_pretty(&json)
        .map_err(|e| anyhow::anyhow!("JSON serialization failed: {}", e))?;
    std::fs::write(&temp_path, &json_string)
        .map_err(|e| anyhow::anyhow!("Failed to write temp file {}: {}", temp_path.display(), e))?;
    std::fs::rename(&temp_path, &transcript_path)
        .map_err(|e| anyhow::anyhow!("Failed to rename transcript file to {}: {}", transcript_path.display(), e))?;
    info!("✅ Successfully wrote transcripts.json with {} segments", segments_clone.len());
    Ok(())
}

/// New recording saver using incremental saving strategy
pub struct RecordingSaver {
    incremental_saver: Option<Arc<AsyncMutex<IncrementalAudioSaver>>>,
    meeting_folder: Option<PathBuf>,
    meeting_name: Option<String>,
    metadata: Option<MeetingMetadata>,
    transcript_segments: Arc<Mutex<Vec<TranscriptSegment>>>,
    /// Tamlil: time ranges the double pass has rewritten; late live lines inside them are dropped
    finalised_ranges: Arc<Mutex<Vec<(f64, f64)>>>,
    is_saving: Arc<Mutex<bool>>,
}

impl RecordingSaver {
    pub fn new() -> Self {
        Self {
            incremental_saver: None,
            meeting_folder: None,
            meeting_name: None,
            metadata: None,
            transcript_segments: Arc::new(Mutex::new(Vec::new())),
            finalised_ranges: Arc::new(Mutex::new(Vec::new())),
            is_saving: Arc::new(Mutex::new(false)),
        }
    }

    /// Set the meeting name for this recording session
    pub fn set_meeting_name(&mut self, name: Option<String>) {
        self.meeting_name = name;
    }

    /// Set device information in metadata
    pub fn set_device_info(&mut self, mic_name: Option<String>, sys_name: Option<String>) {
        if let Some(ref mut metadata) = self.metadata {
            metadata.devices.microphone = mic_name;
            metadata.devices.system_audio = sys_name;

            // Write updated metadata to disk if folder exists
            if let Some(folder) = &self.meeting_folder {
                let metadata_clone = metadata.clone();
                if let Err(e) = self.write_metadata(folder, &metadata_clone) {
                    warn!("Failed to update metadata with device info: {}", e);
                }
            }
        }
    }

    /// Add or update a structured transcript segment (upserts based on sequence_id)
    /// Also saves incrementally to disk
    pub fn add_transcript_segment(&self, segment: TranscriptSegment) {
        if self.is_finalised(segment.audio_start_time) {
            info!("Dropping live segment {} at {:.1}s: the double pass already rewrote that range",
                  segment.id, segment.audio_start_time);
            return;
        }
        if let Ok(mut segments) = self.transcript_segments.lock() {
            // Check if segment with same sequence_id exists (update it)
            if let Some(existing) = segments.iter_mut().find(|s| s.sequence_id == segment.sequence_id) {
                *existing = segment.clone();
                info!("Updated transcript segment {} (seq: {}) - total segments: {}",
                      segment.id, segment.sequence_id, segments.len());
            } else {
                // New segment, add it
                segments.push(segment.clone());
                info!("Added new transcript segment {} (seq: {}) - total segments: {}",
                      segment.id, segment.sequence_id, segments.len());
            }
        } else {
            error!("Failed to lock transcript segments for adding segment {}", segment.id);
        }

        // NEW: Save incrementally to disk
        if let Some(folder) = &self.meeting_folder {
            if let Err(e) = self.write_transcripts_json(folder) {
                warn!("Failed to write incremental transcript update: {}", e);
            }
        }
    }

    /// Legacy method for backward compatibility - converts text to basic segment
    pub fn add_transcript_chunk(&self, text: String) {
        let segment = TranscriptSegment {
            id: format!("seg_{}", chrono::Utc::now().timestamp_millis()),
            text,
            audio_start_time: 0.0,
            audio_end_time: 0.0,
            duration: 0.0,
            display_time: "[00:00]".to_string(),
            confidence: 1.0,
            sequence_id: 0,
            speaker: None,
            speaker_index: None,
        };
        self.add_transcript_segment(segment);
    }

    /// Start accumulation with optional incremental saving
    ///
    /// # Arguments
    /// * `auto_save` - If true, creates checkpoints and enables saving. If false, audio chunks are discarded.
    pub fn start_accumulation(
        &mut self,
        auto_save: bool,
        mut receiver: mpsc::UnboundedReceiver<AudioChunk>,
    ) {
        if auto_save {
            info!("Initializing incremental audio saver for recording (auto-save ENABLED)");
        } else {
            info!("Starting recording without audio saving (auto-save DISABLED - transcripts only)");
        }

        // Initialize meeting folder and incremental saver ONLY if auto_save is enabled
        if auto_save {
            if let Some(name) = self.meeting_name.clone() {
                match self.initialize_meeting_folder(&name, true) {
                    Ok(()) => info!("Successfully initialized meeting folder with checkpoints"),
                    Err(e) => {
                        error!("Failed to initialize meeting folder: {}", e);
                        // Continue anyway - will use fallback flat structure
                    }
                }
            }
        } else {
            // When auto_save is false, still create meeting folder for transcripts/metadata
            // but skip .checkpoints directory
            if let Some(name) = self.meeting_name.clone() {
                match self.initialize_meeting_folder(&name, false) {
                    Ok(()) => info!("Successfully initialized meeting folder (transcripts only)"),
                    Err(e) => {
                        error!("Failed to initialize meeting folder: {}", e);
                    }
                }
            }
        }

        // Start accumulation task
        let is_saving_clone = self.is_saving.clone();
        let incremental_saver_arc = self.incremental_saver.clone();
        let save_audio = auto_save;

        tokio::spawn(async move {
            info!("Recording saver accumulation task started (save_audio: {})", save_audio);

            while let Some(chunk) = receiver.recv().await {
                // Check if we should continue
                let should_continue = if let Ok(is_saving) = is_saving_clone.lock() {
                    *is_saving
                } else {
                    false
                };

                if !should_continue {
                    break;
                }

                // Only process audio chunks if auto_save is enabled
                if save_audio {
                    // Add chunk to incremental saver
                    if let Some(saver_arc) = &incremental_saver_arc {
                        let mut saver_guard = saver_arc.lock().await;
                        if let Err(e) = saver_guard.add_chunk(chunk) {
                            error!("Failed to add chunk to incremental saver: {}", e);
                        }
                    } else {
                        error!("Incremental saver not available while accumulating");
                    }
                } else {
                    // auto_save is false: discard audio chunk (no-op)
                    // Transcription already happened in the pipeline before this point
                }
            }

            info!("Recording saver accumulation task ended");
        });

        // Set saving flag
        if let Ok(mut is_saving) = self.is_saving.lock() {
            *is_saving = true;
        }
    }

    /// Initialize meeting folder structure and metadata
    ///
    /// # Arguments
    /// * `meeting_name` - Name of the meeting
    /// * `create_checkpoints` - Whether to create .checkpoints/ directory and IncrementalAudioSaver
    fn initialize_meeting_folder(&mut self, meeting_name: &str, create_checkpoints: bool) -> Result<()> {
        // Load preferences to get base recordings folder
        let base_folder = super::recording_preferences::get_default_recordings_folder();

        // Create meeting folder structure (with or without .checkpoints/ subdirectory)
        let meeting_folder = create_meeting_folder(&base_folder, meeting_name, create_checkpoints)?;

        // Only initialize incremental saver if checkpoints are needed (auto_save is true)
        if create_checkpoints {
            let incremental_saver = IncrementalAudioSaver::new(meeting_folder.clone(), 48000)?;
            self.incremental_saver = Some(Arc::new(AsyncMutex::new(incremental_saver)));
            info!("✅ Incremental audio saver initialized for meeting: {}", meeting_name);
        } else {
            info!("⚠️  Skipped incremental audio saver (auto-save disabled)");
        }

        // Create initial metadata
        let metadata = MeetingMetadata {
            version: "1.0".to_string(),
            meeting_id: None,  // Will be set by backend
            meeting_name: Some(meeting_name.to_string()),
            created_at: chrono::Utc::now().to_rfc3339(),
            completed_at: None,
            duration_seconds: None,
            devices: DeviceInfo {
                microphone: None,  // Could be enhanced to store actual device names
                system_audio: None,
            },
            audio_file: if create_checkpoints { "audio.mp4".to_string() } else { "".to_string() },
            transcript_file: "transcripts.json".to_string(),
            sample_rate: 48000,
            status: "recording".to_string(),
        };

        // Write initial metadata.json
        self.write_metadata(&meeting_folder, &metadata)?;

        self.meeting_folder = Some(meeting_folder);
        self.metadata = Some(metadata);

        Ok(())
    }

    /// Write metadata.json to disk (atomic write with temp file)
    fn write_metadata(&self, folder: &PathBuf, metadata: &MeetingMetadata) -> Result<()> {
        let metadata_path = folder.join("metadata.json");
        let temp_path = folder.join(".metadata.json.tmp");

        let json_string = serde_json::to_string_pretty(metadata)?;
        std::fs::write(&temp_path, json_string)?;
        std::fs::rename(&temp_path, &metadata_path)?;  // Atomic

        Ok(())
    }

    /// Write transcripts.json to disk (atomic write with temp file)
    fn write_transcripts_json(&self, folder: &PathBuf) -> Result<()> {
        write_transcripts_file(folder, &self.transcript_segments)
    }

    // in frontend/src-tauri/src/audio/recording_saver.rs
    pub fn get_stats(&self) -> (usize, u32) {
        if let Some(ref saver) = self.incremental_saver {
            if let Ok(guard) = saver.try_lock() {
                (guard.get_checkpoint_count() as usize, 48000)
            } else {
                (0, 48000)
            }
        } else {
            (0, 48000)
        }
    }

    /// Stop and save using incremental saving approach
    ///
    /// # Arguments
    /// * `app` - Tauri app handle for emitting events
    /// * `recording_duration` - Actual recording duration in seconds (from RecordingState)
    pub async fn stop_and_save<R: Runtime>(
        &mut self,
        app: &AppHandle<R>,
        recording_duration: Option<f64>
    ) -> Result<Option<String>, String> {
        info!("Stopping recording saver");

        // Stop accumulation
        if let Ok(mut is_saving) = self.is_saving.lock() {
            *is_saving = false;
        }

        // Give time for final chunks
        tokio::time::sleep(tokio::time::Duration::from_millis(200)).await;

        // Check if incremental saver exists (indicates auto_save was enabled)
        let should_save_audio = self.incremental_saver.is_some();

        if !should_save_audio {
            info!("⚠️  No audio saver initialized (auto-save was disabled) - skipping audio finalization");
            info!("✅ Transcripts and metadata already saved incrementally");
            return Ok(None);
        }

        // Finalize incremental saver (merge checkpoints into final audio.mp4)
        let final_audio_path = if let Some(saver_arc) = &self.incremental_saver {
            let mut saver = saver_arc.lock().await;
            match saver.finalize().await {
                Ok(path) => {
                    info!("✅ Successfully finalized audio: {}", path.display());
                    path
                }
                Err(e) => {
                    error!("❌ Failed to finalize incremental saver: {}", e);
                    return Err(format!("Failed to finalize audio: {}", e));
                }
            }
        } else {
            error!("No incremental saver initialized - cannot save recording");
            return Err("No incremental saver initialized".to_string());
        };

        // Save final transcripts.json with validation
        if let Some(folder) = &self.meeting_folder {
            if let Err(e) = self.write_transcripts_json(folder) {
                error!("❌ Failed to write final transcripts: {}", e);
                return Err(format!("Failed to save transcripts: {}", e));
            }

            // Verify transcripts were written correctly
            let transcript_path = folder.join("transcripts.json");
            if !transcript_path.exists() {
                error!("❌ Transcript file was not created at: {}", transcript_path.display());
                return Err("Transcript file verification failed".to_string());
            }
            info!("✅ Transcripts saved and verified at: {}", transcript_path.display());
        }

        // Update metadata to completed status with actual recording duration
        if let (Some(folder), Some(mut metadata)) = (&self.meeting_folder, self.metadata.clone()) {
            metadata.status = "completed".to_string();
            metadata.completed_at = Some(chrono::Utc::now().to_rfc3339());

            // Use actual recording duration from RecordingState (more accurate than transcript segments)
            // Falls back to last transcript segment if duration not provided
            metadata.duration_seconds = recording_duration.or_else(|| {
                if let Ok(segments) = self.transcript_segments.lock() {
                    segments.last().map(|seg| seg.audio_end_time)
                } else {
                    None
                }
            });

            if let Err(e) = self.write_metadata(folder, &metadata) {
                error!("❌ Failed to update metadata to completed: {}", e);
                return Err(format!("Failed to update metadata: {}", e));
            }

            info!("✅ Metadata updated with duration: {:?}s", metadata.duration_seconds);
        }

        // Emit save event with audio and transcript paths
        let save_event = serde_json::json!({
            "audio_file": final_audio_path.to_string_lossy(),
            "transcript_file": self.meeting_folder.as_ref()
                .map(|f| f.join("transcripts.json").to_string_lossy().to_string()),
            "meeting_name": self.meeting_name,
            "meeting_folder": self.meeting_folder.as_ref()
                .map(|f| f.to_string_lossy().to_string())
        });

        if let Err(e) = app.emit("recording-saved", &save_event) {
            warn!("Failed to emit recording-saved event: {}", e);
        }

        // Clean up transcript segments
        if let Ok(mut segments) = self.transcript_segments.lock() {
            segments.clear();
        }
        if let Ok(mut ranges) = self.finalised_ranges.lock() {
            ranges.clear();
        }

        Ok(Some(final_audio_path.to_string_lossy().to_string()))
    }

    /// Get the meeting folder path (for passing to backend)
    pub fn get_meeting_folder(&self) -> Option<&PathBuf> {
        self.meeting_folder.as_ref()
    }

    /// Tamlil: a speaker was named mid-recording; give the lines already
    /// held this label too, so transcripts.json matches what the user sees.
    pub fn relabel_speaker(&self, index: u32, label: &str) {
        let changed = match self.transcript_segments.lock() {
            Ok(mut segments) => {
                let mut n = 0;
                for s in segments.iter_mut().filter(|s| s.speaker_index == Some(index)) {
                    if s.speaker.as_deref() != Some(label) {
                        s.speaker = Some(label.to_string());
                        n += 1;
                    }
                }
                n
            }
            Err(_) => 0,
        };
        if changed > 0 {
            if let Some(folder) = &self.meeting_folder {
                if let Err(e) = self.write_transcripts_json(folder) {
                    warn!("Failed to write transcripts after renaming a speaker: {}", e);
                }
            }
        }
    }

    fn is_finalised(&self, at: f64) -> bool {
        self.finalised_ranges
            .lock()
            .map(|r| r.iter().any(|(s, e)| at >= *s && at < *e))
            .unwrap_or(false)
    }

    /// Tamlil: a handle the double pass can keep while the saver moves through the stop sequence
    pub fn transcript_store(&self) -> TranscriptStore {
        TranscriptStore {
            segments: self.transcript_segments.clone(),
            finalised_ranges: self.finalised_ranges.clone(),
            folder: self.meeting_folder.clone(),
        }
    }

    /// Tamlil: the double pass rewrote `[start, end)` (see `TranscriptStore::replace_range`)
    pub fn replace_range(&self, start: f64, end: f64, lines: Vec<TranscriptSegment>) -> usize {
        self.transcript_store().replace_range(start, end, lines)
    }

    /// Get accumulated transcript segments (for reload sync)
    pub fn get_transcript_segments(&self) -> Vec<TranscriptSegment> {
        if let Ok(segments) = self.transcript_segments.lock() {
            segments.clone()
        } else {
            Vec::new()
        }
    }

    /// Get meeting name (for reload sync)
    pub fn get_meeting_name(&self) -> Option<String> {
        self.meeting_name.clone()
    }
}

impl Default for RecordingSaver {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod double_pass_tests {
    use super::*;

    fn line(seq: u64, start: f64, text: &str) -> TranscriptSegment {
        TranscriptSegment {
            id: format!("seg_{}", seq),
            text: text.to_string(),
            audio_start_time: start,
            audio_end_time: start + 2.0,
            duration: 2.0,
            display_time: "[00:00]".to_string(),
            confidence: 0.9,
            sequence_id: seq,
            speaker: None,
            speaker_index: None,
        }
    }

    #[test]
    fn replace_range_swaps_lines_and_ignores_late_live_ones() {
        let saver = RecordingSaver::new();
        for (seq, start) in [(1, 1.0), (2, 4.0), (3, 7.0), (4, 12.0)] {
            saver.add_transcript_segment(line(seq, start, "live"));
        }
        let removed = saver.replace_range(0.0, 10.0, vec![line(10, 0.5, "second pass"), line(11, 6.0, "second pass")]);
        assert_eq!(removed, 3);
        let texts: Vec<(f64, String)> = saver.get_transcript_segments().into_iter().map(|s| (s.audio_start_time, s.text)).collect();
        assert_eq!(texts, vec![(0.5, "second pass".into()), (6.0, "second pass".into()), (12.0, "live".into())]);

        // A live line for the rewritten range that arrives late is stale
        saver.add_transcript_segment(line(5, 8.0, "late live"));
        assert_eq!(saver.get_transcript_segments().len(), 3);
        // but lines after the range are still welcome
        saver.add_transcript_segment(line(6, 15.0, "live"));
        assert_eq!(saver.get_transcript_segments().len(), 4);

        // The handle lent to the stop-time tail pass edits the same lines
        let store = saver.transcript_store();
        assert_eq!(store.replace_range(10.0, 20.0, vec![line(12, 12.5, "tail pass")]), 2);
        let texts: Vec<String> = saver.get_transcript_segments().into_iter().map(|s| s.text).collect();
        assert_eq!(texts, vec!["second pass", "second pass", "tail pass"]);
    }
}
