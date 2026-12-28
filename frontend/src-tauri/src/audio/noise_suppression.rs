//! Tamlil: whether the microphone goes through RNNoise. Off by default.
//!
//! Measured with `qa_noise_suppression` (tests/qa_e2e.rs) on real Hebrew speech: under
//! fan noise or typing it saves many words that are otherwise lost, but in a quiet room
//! it changes words that were right, so it is the user's choice. Stored in
//! `noise_suppression.json` and read when a recording starts.

use std::sync::atomic::{AtomicBool, Ordering};

use tauri::{AppHandle, Runtime};
use tauri_plugin_store::StoreExt;

const STORE_FILE: &str = "noise_suppression.json";
const STORE_KEY: &str = "enabled";

static ENABLED: AtomicBool = AtomicBool::new(false);

/// For the microphone stream being opened (at the start or after a device swap).
pub fn is_enabled() -> bool {
    ENABLED.load(Ordering::SeqCst)
}

/// Hook: a recording is about to start.
pub fn prepare<R: Runtime>(app: &AppHandle<R>) {
    ENABLED.store(noise_suppression_get(app.clone()), Ordering::SeqCst);
}

#[tauri::command]
pub fn noise_suppression_get<R: Runtime>(app: AppHandle<R>) -> bool {
    app.store(STORE_FILE)
        .ok()
        .and_then(|store| store.get(STORE_KEY))
        .and_then(|value| value.as_bool())
        .unwrap_or(false)
}

#[tauri::command]
pub fn noise_suppression_set<R: Runtime>(app: AppHandle<R>, enabled: bool) -> Result<(), String> {
    let store = app.store(STORE_FILE).map_err(|e| e.to_string())?;
    store.set(STORE_KEY, enabled);
    store.save().map_err(|e| e.to_string())
}
