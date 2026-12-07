//! Screen recording next to the audio recording (Tamlil).
//!
//! The main page offers three ways to start: transcribe only, record audio, or
//! record video. The choice for the next recording is parked here
//! (`set_next_recording_mode`) and read by the recording commands through small
//! hooks: `save_audio_override` decides whether audio is kept, and
//! `on_recording_started` / `on_pause` / `on_resume` / `on_capture_stopped` /
//! `on_recording_finished` drive the screen recorder. The screen itself is
//! captured by the bundled ffmpeg (see `recorder`), encoded with the hardware
//! encoder where there is one, and muxed with the meeting audio into
//! `recording.mp4` in the meeting folder.

pub mod recorder;
pub mod settings;
#[cfg(target_os = "windows")]
pub mod windows;
#[cfg(target_os = "linux")]
pub mod x11;

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use log::{info, warn};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, Runtime};

use recorder::{ScreenRecorder, VideoSource};
pub use settings::VideoSettings;

pub const VIDEO_FILE: &str = "recording.mp4";

/// What the next recording should keep.
#[derive(Debug, Clone, PartialEq)]
pub enum SessionMode {
    /// Live transcript only; no audio file
    Transcribe,
    /// Audio file and transcript
    Audio,
    /// Screen video, audio file and transcript
    Video { source: String },
}

/// The parked choice and when it was made: it only applies to a recording that
/// starts right after the click, never to a later start from the tray or a hotkey.
static NEXT_MODE: Mutex<Option<(SessionMode, std::time::Instant)>> = Mutex::new(None);
const NEXT_MODE_TTL: std::time::Duration = std::time::Duration::from_secs(30);

fn pending_mode(take: bool) -> Option<SessionMode> {
    let mut guard = NEXT_MODE.lock().ok()?;
    let fresh = guard.as_ref().map(|(_, at)| at.elapsed() <= NEXT_MODE_TTL).unwrap_or(false);
    if !fresh {
        *guard = None;
        return None;
    }
    if take { guard.take().map(|(m, _)| m) } else { guard.as_ref().map(|(m, _)| m.clone()) }
}
static RECORDER: Mutex<Option<ScreenRecorder>> = Mutex::new(None);

/// Hook for the recording start: the mode chosen on the main page overrides the
/// "save audio" preference for this recording. `None` keeps the preference.
pub fn save_audio_override() -> Option<bool> {
    match pending_mode(false)? {
        SessionMode::Transcribe => Some(false),
        SessionMode::Audio | SessionMode::Video { .. } => Some(true),
    }
}

/// Hook: audio capture is running and the meeting folder exists. Starts the
/// screen recorder when video was asked for; a failure is reported to the
/// frontend and the audio recording goes on.
pub fn on_recording_started<R: Runtime>(app: &AppHandle<R>, meeting_folder: Option<PathBuf>) {
    let Some(SessionMode::Video { source }) = pending_mode(true) else { return };
    let Some(folder) = meeting_folder else {
        report_error(app, "Video was not recorded: the meeting folder is not available");
        return;
    };
    let settings = settings::load(app);
    match ScreenRecorder::start(&folder, &source, settings) {
        Ok(rec) => {
            if let Ok(mut guard) = RECORDER.lock() {
                *guard = Some(rec);
            }
            let _ = app.emit("video-recording-started", serde_json::json!({ "source": source }));
        }
        Err(e) => report_error(app, &format!("Screen recording could not start: {}", e)),
    }
}

pub fn is_recording() -> bool {
    RECORDER.lock().map(|g| g.is_some()).unwrap_or(false)
}

pub fn on_pause() {
    if let Ok(mut guard) = RECORDER.lock() {
        if let Some(rec) = guard.as_mut() {
            rec.pause();
        }
    }
}

pub fn on_resume<R: Runtime>(app: &AppHandle<R>) {
    let result = RECORDER.lock().ok().and_then(|mut g| g.as_mut().map(|rec| rec.resume()));
    if let Some(Err(e)) = result {
        report_error(app, &format!("Screen recording could not resume: {}", e));
    }
}

/// Hook: audio capture just stopped; end the video at the same moment.
pub fn on_capture_stopped() {
    if let Ok(mut guard) = RECORDER.lock() {
        if let Some(rec) = guard.as_mut() {
            rec.stop_segment();
        }
    }
}

/// Hook: the audio file is final. Join the video segments, mux the audio in,
/// note the file in metadata.json and tell the frontend.
pub async fn on_recording_finished<R: Runtime>(app: &AppHandle<R>, meeting_folder: Option<PathBuf>) {
    let recorder = RECORDER.lock().ok().and_then(|mut g| g.take());
    let Some(recorder) = recorder else { return };
    let Some(folder) = meeting_folder else { return };
    let app = app.clone();
    let audio = folder.join("audio.mp4");
    let failure_seen = recorder.failure.clone();
    let result = tokio::task::spawn_blocking(move || recorder.finish(Some(&audio))).await;
    match result {
        Ok(Ok(path)) => {
            if let Some(f) = failure_seen {
                warn!("Screen recording finished with an earlier problem: {}", f);
            }
            note_video_in_metadata(&folder, VIDEO_FILE);
            let _ = app.emit("video-recording-finished", serde_json::json!({ "path": path.to_string_lossy() }));
        }
        Ok(Err(e)) => report_error(&app, &format!("The video could not be saved: {}", e)),
        Err(e) => report_error(&app, &format!("The video could not be saved: {}", e)),
    }
}

fn report_error<R: Runtime>(app: &AppHandle<R>, message: &str) {
    warn!("{}", message);
    let _ = app.emit("video-recording-error", serde_json::json!({ "message": message }));
}

fn note_video_in_metadata(folder: &Path, file: &str) {
    let path = folder.join("metadata.json");
    let Ok(text) = std::fs::read_to_string(&path) else { return };
    let Ok(mut value) = serde_json::from_str::<serde_json::Value>(&text) else { return };
    if let Some(obj) = value.as_object_mut() {
        obj.insert("video_file".to_string(), serde_json::Value::String(file.to_string()));
        if let Ok(json) = serde_json::to_string_pretty(&value) {
            let _ = std::fs::write(&path, json);
        }
    }
}

async fn meeting_folder<R: Runtime>(app: &AppHandle<R>, meeting_id: &str) -> Result<Option<PathBuf>, String> {
    let state = app.state::<crate::state::AppState>();
    let folder: Option<Option<String>> = sqlx::query_scalar("SELECT folder_path FROM meetings WHERE id = ?")
        .bind(meeting_id)
        .fetch_optional(state.db_manager.pool())
        .await
        .map_err(|e| e.to_string())?;
    Ok(folder.flatten().map(PathBuf::from))
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct VideoSupport {
    pub supported: bool,
    pub sources: Vec<VideoSource>,
    /// Why recording is not possible here, when it is not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[tauri::command]
pub async fn video_recording_support() -> VideoSupport {
    if let Err(reason) = recorder::support_reason() {
        return VideoSupport { supported: false, sources: Vec::new(), reason: Some(reason) };
    }
    let sources = tokio::task::spawn_blocking(recorder::list_sources)
        .await
        .ok()
        .and_then(|r| r.map_err(|e| warn!("Listing screens failed: {}", e)).ok())
        .unwrap_or_default();
    VideoSupport { supported: true, sources, reason: None }
}

#[tauri::command]
pub async fn get_video_settings<R: Runtime>(app: AppHandle<R>) -> VideoSettings {
    settings::load(&app)
}

#[tauri::command]
pub async fn set_video_settings<R: Runtime>(app: AppHandle<R>, settings: VideoSettings) -> Result<VideoSettings, String> {
    let settings = settings.normalised();
    settings::save(&app, &settings).map_err(|e| e.to_string())?;
    info!("Video settings saved: {:?}", settings);
    Ok(settings)
}

/// "transcribe", "audio" or "video" (with the display to capture). Applies to
/// the next recording only.
#[tauri::command]
pub async fn set_next_recording_mode<R: Runtime>(app: AppHandle<R>, mode: String, source: Option<String>) -> Result<(), String> {
    let mode = match mode.as_str() {
        "transcribe" => SessionMode::Transcribe,
        "audio" => SessionMode::Audio,
        "video" => {
            recorder::support_reason()?;
            let source = match source.filter(|s| !s.is_empty()) {
                Some(s) => s,
                None => {
                    let listed = tokio::task::spawn_blocking(recorder::list_sources).await.ok().and_then(|r| r.ok()).unwrap_or_default();
                    listed.first().map(|s| s.id.clone()).ok_or_else(|| "No display available to record".to_string())?
                }
            };
            // Remember the display for next time
            let mut settings = settings::load(&app);
            if settings.source.as_deref() != Some(source.as_str()) {
                settings.source = Some(source.clone());
                let _ = settings::save(&app, &settings);
            }
            SessionMode::Video { source }
        }
        other => return Err(format!("Unknown recording mode '{}'", other)),
    };
    info!("Next recording mode: {:?}", mode);
    if let Ok(mut guard) = NEXT_MODE.lock() {
        *guard = Some((mode, std::time::Instant::now()));
    }
    Ok(())
}

#[tauri::command]
pub async fn is_video_recording() -> bool {
    is_recording()
}

/// The saved video of a meeting, when there is one.
#[tauri::command]
pub async fn meeting_video_file<R: Runtime>(app: AppHandle<R>, meeting_id: String) -> Result<Option<String>, String> {
    let Some(folder) = meeting_folder(&app, &meeting_id).await? else { return Ok(None) };
    let path = folder.join(VIDEO_FILE);
    Ok(path.exists().then(|| path.to_string_lossy().to_string()))
}

/// Play the meeting's video with the system player.
#[tauri::command]
pub async fn open_meeting_video<R: Runtime>(app: AppHandle<R>, meeting_id: String) -> Result<(), String> {
    let Some(folder) = meeting_folder(&app, &meeting_id).await? else { return Err("Meeting folder not found".into()) };
    let path = folder.join(VIDEO_FILE);
    if !path.exists() {
        return Err("This meeting has no video".into());
    }
    let (program, args): (&str, Vec<String>) = if cfg!(target_os = "macos") {
        ("open", vec![path.to_string_lossy().to_string()])
    } else if cfg!(target_os = "windows") {
        ("cmd", vec!["/C".into(), "start".into(), "".into(), path.to_string_lossy().to_string()])
    } else {
        ("xdg-open", vec![path.to_string_lossy().to_string()])
    };
    std::process::Command::new(program).args(&args).spawn().map_err(|e| format!("Could not open the video: {}", e))?;
    Ok(())
}
