//! How the screen is recorded: codec, picture size, frame rate, quality, cursor,
//! and the display picked last time. Stored in `video_recording.json`.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Runtime};
use tauri_plugin_store::StoreExt;

const STORE_FILE: &str = "video_recording.json";
const STORE_KEY: &str = "settings";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct VideoSettings {
    /// "auto" (hardware HEVC on macOS, H.264 elsewhere), "hevc" or "h264"
    #[serde(default = "default_codec")]
    pub codec: String,
    /// "full" (1:1), "half" (1:2) or "quarter" (1:4) of the screen's pixel size
    #[serde(default = "default_scale")]
    pub scale: String,
    #[serde(default = "default_fps")]
    pub fps: u32,
    /// "low", "medium" or "high": the bitrate at full size
    #[serde(default = "default_quality")]
    pub quality: String,
    #[serde(default = "default_true")]
    pub capture_cursor: bool,
    /// Capture-device id of the display chosen last time
    #[serde(default)]
    pub source: Option<String>,
}

fn default_codec() -> String { "auto".into() }
fn default_scale() -> String { "half".into() }
fn default_fps() -> u32 { 10 }
fn default_quality() -> String { "medium".into() }
fn default_true() -> bool { true }

impl Default for VideoSettings {
    fn default() -> Self {
        Self {
            codec: default_codec(),
            scale: default_scale(),
            fps: default_fps(),
            quality: default_quality(),
            capture_cursor: true,
            source: None,
        }
    }
}

impl VideoSettings {
    /// Unknown values fall back to the defaults so a hand-edited file cannot break recording.
    pub fn normalised(mut self) -> Self {
        if !["auto", "hevc", "h264"].contains(&self.codec.as_str()) { self.codec = default_codec(); }
        if !["full", "half", "quarter"].contains(&self.scale.as_str()) { self.scale = default_scale(); }
        if !["low", "medium", "high"].contains(&self.quality.as_str()) { self.quality = default_quality(); }
        if !(1..=60).contains(&self.fps) { self.fps = default_fps(); }
        self
    }
}

pub fn load<R: Runtime>(app: &AppHandle<R>) -> VideoSettings {
    let Ok(store) = app.store(STORE_FILE) else { return VideoSettings::default() };
    store
        .get(STORE_KEY)
        .and_then(|v| serde_json::from_value::<VideoSettings>(v).ok())
        .map(VideoSettings::normalised)
        .unwrap_or_default()
}

pub fn save<R: Runtime>(app: &AppHandle<R>, settings: &VideoSettings) -> Result<()> {
    let store = app.store(STORE_FILE)?;
    store.set(STORE_KEY, serde_json::to_value(settings)?);
    store.save()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_values_fall_back() {
        let s = VideoSettings { codec: "av1".into(), scale: "tiny".into(), fps: 0, quality: "best".into(), capture_cursor: false, source: Some("1".into()) }.normalised();
        assert_eq!(s.codec, "auto");
        assert_eq!(s.scale, "half");
        assert_eq!(s.fps, 10);
        assert_eq!(s.quality, "medium");
        assert!(!s.capture_cursor);
        assert_eq!(s.source.as_deref(), Some("1"));
    }
}
