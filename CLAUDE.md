# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Tamlil fork

This repository is **Tamlil**, a fork of Meetily (upstream: `Zackriya-Solutions/meeting-minutes`, tracked as the `upstream` git remote). Keep the diff against upstream thin: put new behaviour in its own module and add small hook points in upstream code. Fork-specific modules:

- `frontend/src-tauri/src/model_registry/` – single catalog for whisper.cpp `.bin` and GGUF models: built-in defaults (upstream catalogs + ivrit.ai Hebrew models), user entries in `<app data>/models/registry.json`, and files discovered on disk. `whisper_engine` and `summary_engine::models` read from it. Frontend: `src/lib/model-registry.ts`, `src/components/AddModelDialog.tsx`.
- `frontend/src-tauri/src/language_routing/` – `language_routes` table (language → STT model, summary model, summary mode). `session::resolve_transcript_config` is the single route-aware reader of the transcript config; the transcription worker runs whisper language ID on early speech and swaps engines (early lines wait for the decision at most `DETECTION_MAX_HOLD`, 4 s, then go out with the current engine); `summary::service` applies routes and `processor` supports a direct-language mode (no English intermediate). Frontend: `src/lib/language-routes.ts`, `src/components/LanguageRoutesSettings.tsx`.
- `frontend/src-tauri/src/speaker_id/` – speaker identification: Kaldi-style fbank (`fbank.rs`, bit-exact with kaldi-native-fbank) + WeSpeaker CAM++ ONNX embeddings via `ort` (graph optimisation must stay disabled: the bundled runtime corrupts this model's output at Level1+), online cosine clustering per recording (`SpeakerTracker`), labels "You" (first mic voice) / "Speaker N". `profiles.rs` holds opt-in remembered voices (`<app data>/speaker_profiles.json`, created only when the user names a speaker; matched at 0.6 cosine, rechecked as a cluster grows). Who is "You": a profile marked `is_me` (named "me"/"אני" or "This is me" in Settings) is "You" wherever heard; otherwise the "my microphone is only me" setting (`MIC_IS_ME`, default on, synced from localStorage at startup) labels the first mic voice "You". Off, every voice is numbered. `voice_split.rs` cuts every clip where the voice changes before it is transcribed (live, second pass, import, re-transcription), so a line holds one person. Matching is stricter for clips of 6 s and more (0.65 instead of 0.45: measured on a real call, different men reach 0.6), a voice that resembles two remembered people keeps its number, and naming a speaker never averages two unlike voices: the second is stored beside the first (`VoiceProfile::others`). Real-meeting check: `qa_meeting_speakers` in `tests/qa_e2e.rs`. Hooked in the transcription worker, and as `FileSpeakers` (own tracker, nobody is "You") in `audio/import.rs` and `audio/retranscription.rs` so imported and re-transcribed files get the same labels; `speaker` / `speaker_index` travel through `TranscriptUpdate`, saved segments, the `transcripts.speaker` column and the API. Frontend: `src/components/SpeakerAvatar.tsx` (drawn monster avatars, no external assets), `src/components/SpeakerIdSettings.tsx`.
- `frontend/src-tauri/src/parakeet_engine/zipformer.rs` – k2 Zipformer2 streaming transducer on `ort` (fbank with `FbankOptions::k2()`, chunked encoder with cached states, greedy search). Registered as the `ivrit-zipformer-66m-he` model of the Parakeet engine (provider `parakeet`), 69 MB, Hebrew only: the default `he` route and the onboarding Hebrew download. ivrit whisper turbo stays the high-accuracy alternative; experimental whisper entries (`ivrit-large-v3-turbo-q4`, `ivrit-whisper-v2-d4`) live in the registry.
- Summary defaults: Gemma 4 (`gemma4:12b` on 16 GB machines, `gemma4:e4b` on 8 GB, Qwen 2B below) because it handles Hebrew and English alike; DictaLM 3.0/2.0 are built-in Hebrew-only alternatives. `complete_onboarding` (and startup, when no route exists) seeds the `he` language route (ivrit.ai streaming model, direct Hebrew summaries) and an `en` route to Parakeet v3; onboarding downloads it next to Parakeet, plus whisper `base` for language identification.
- Hebrew-first defaults: the language preference defaults to `he` (fixed, so no language identification runs; the user picks Auto or English in the recording-controls badge) and the global transcript model is `config::DEFAULT_TRANSCRIPT_PROVIDER/MODEL` = `parakeet` / `ivrit-zipformer-66m-he` (mirrored in `src/constants/modelDefaults.ts`). The routed-language event is emitted once per recording; the recording controls and the engine badge register Tauri listeners with a cancelled flag so the toast cannot repeat.
- Import accepts video containers (`mov`, `m4v`, `avi`, `wmv`, `mpg`, `3gp` next to `mp4`/`mkv`/`webm`): only the audio track is used, through the bundled ffmpeg where Symphonia has no demuxer (`audio/constants.rs`, `audio/decoder.rs`).
- `frontend/src-tauri/src/video_recording/` – screen recording next to the audio (macOS first). The main page offers three starts: transcribe only, record audio, record video; `set_next_recording_mode` parks the choice and the recording commands read it through small hooks (`save_audio_override`, `on_recording_started`, `on_pause`/`on_resume`, `on_capture_stopped`, `on_recording_finished`). `recorder.rs` runs one capture process per segment (pause ends a segment), then ffmpeg concat + mux with `audio.mp4` into `recording.mp4` in the meeting folder (noted as `video_file` in metadata.json). On macOS the capture process is `tamlil-capture` (`capture/tamlil-capture.swift`, ScreenCaptureKit + AVAssetWriter, compiled by `build/capture.rs` with swiftc and bundled through `tauri.macos.conf.json`): `list` prints displays (real names) and windows as JSON, `record --source display:<id>|window:<id>` writes a fragmented `.mov`, repeats the last frame while the picture is still so duration tracks real time, and stops on `q`. The bundled ffmpeg (avfoundation, displays only; `hevc_videotoolbox`/`h264_videotoolbox`) is the fallback when the helper is missing. Windows (`windows.rs`): displays and windows listed through PowerShell, `ddagrab` (Desktop Duplication) then `gdigrab` for displays, `gdigrab title=` for a window, encoders tried in order NVENC → AMF → Quick Sync → x264 (the first combination that survives 700 ms is remembered for the process). Linux (`x11.rs`, `x11rb`): RandR monitors and `_NET_CLIENT_LIST` windows, `x11grab` (`-window_id` for a window), x264; unsupported without `DISPLAY` (Wayland needs an X11 session), and `video_recording_support` returns the `reason`. The CI unit tests run under `xvfb-run` so the X11 lifecycle test executes. `settings.rs` (`video_recording.json`): codec auto/hevc/h264, scale full/half/quarter, fps, quality low/medium/high (bitrate at full size, scaled by picture area), cursor, last display. `TAMLIL_VIDEO_TEST_SOURCE=lavfi` records a synthetic picture so the lifecycle runs in unit tests on any OS. Frontend: three buttons in `RecordingControls.tsx`, "Video recording" section in `RecordingSettings.tsx`, "Play video" in meeting details (opens with the system player).
- `frontend/src-tauri/src/audio/mixed_stream.rs` – what the engine hears is the mix of microphone and system audio. `MixedStream` takes the mixer's 600 ms windows, resamples the mix to 16 kHz (`Decimator`, stateful FIR), runs one Silero detector and tags each segment with the louder side (`dominant_source`, summed over the segment's own time range) for speaker identification. Do not go back to one stream per side without testing on loudspeakers: 0.5.4 did, a call app delivers all remote people as one sound so it only separated "you", and muting echo per window chopped sentences and doubled lines. Speech without a pause is cut at the quietest moment of the last third once it reaches 15 s (`MAX_LIVE_SPEECH_MS`, `ContinuousVadProcessor::with_max_speech_ms`; batch paths do not set it). `invented_lines.rs` can drop low-confidence lines with hardly any words for a long clip (live and second pass), but is switched off (`DROP_LINES`, which also gates the whole-line drops in `WhisperEngine::clean_repetitive_text`): whisper's confidence here is only the text length, so real short sentences were at risk. `pipeline.rs` notes on `RecordingState` when the system stream first carries signal; `recording_commands::spawn_system_audio_watch` emits `system-audio-silent` (toast in `RecordingControls.tsx`) when another app has been playing sound for 15 s and the selected system device delivered nothing (macOS asks Core Audio which processes are playing; elsewhere it goes by time alone). Real-recording check: `qa_recording_live_path` in `tests/qa_e2e.rs`.
- `frontend/src-tauri/src/audio/noise_suppression.rs` – optional RNNoise on the microphone (off by default, `noise_suppression.json`, toggle in Recording settings). `NoiseSuppressionProcessor` must scale to the i16 range RNNoise expects. Measured with `qa_noise_suppression` in `tests/qa_e2e.rs`: a clear gain under fan noise or typing, but it changes words in quiet rooms. The system audio picker is hidden on macOS, where the tap records everything the Mac plays.
- `frontend/src-tauri/src/audio/mic_choice.rs` – macOS: when the system default microphone is a Bluetooth headset, "Default Microphone" records from the built-in one, because opening the headset microphone drops its sound to call quality. The headset is kept when another app already has its microphone open or the lid is closed; a microphone picked by name is never replaced. Hooked in `resolve_mic_or_default`.
- `frontend/src-tauri/src/audio/double_pass.rs` – the "double pass": while recording, the pipeline's `Collector` (handed over through `prepare`/`take_collector`) keeps the 16 kHz mix (i16) and the live VAD segment boundaries; after `min_section_secs` (default 300) of audio it cuts at the next pause of `pause_secs` (default 2, never inside speech; no pause means the whole rest is one section at stop) and sends the `Section` to a runner task that re-VADs it with the batch settings (2 s redemption, clips ≤ 25 s), transcribes each clip with the engine the live worker published (`set_live_engine`), always after the live backlog is empty (`live_queued`/`live_done` hooks), labels speakers with the recording's tracker, then `recording_saver::replace_range` swaps the lines in transcripts.json and `transcript-replaced` does the same in the UI (first-pass lines render lighter while a pass is active). Each clip is decoded with the previous clip's text as whisper's initial prompt (`ClipContext`: last 200 characters, dropped after a 30 s gap or when the text looks like a decoding loop; `WhisperEngine::transcribe_audio_with_options` / `TranscribeOptions`) and decoded at full quality whatever the hardware tier (`best_quality`: beam 5, temperature 0, full encoder context; `decoding_plan`). The stop sequence calls `finish` after the live worker and before the model unload; `double_pass_skip` cancels what is left. Settings in `double_pass.json` (`DoublePassSettings.tsx`).
- `llama-helper` accepts `messages` and applies the GGUF-embedded chat template (template name `auto`).
- Updates: continuous builds are versioned `<conf version>-<CI run number>` (build.yml stamps it), `ci.yml` publishes `latest.json` into the rolling `latest` pre-release when the `TAURI_SIGNING_PRIVATE_KEY` secret signed the bundles, and the updater endpoint points there (see docs/RELEASING.md).
- App icon: `docs/tamlil/app-icon.svg` is the source; `frontend/scripts/app-icons.mjs` renders it with the bundled Chromium and runs `tauri icon` (full-bleed for Windows/Linux/in-app, the tile inset to 824/1024 for the macOS `.icns`). Never hand-edit the PNGs in `src-tauri/icons/`.
- Fonts: Source Sans 3 (Latin) and Assistant (Hebrew, its companion face) are self-hosted in `src/app/fonts/` through `next/font/local`; Assistant is limited to the Hebrew range. `frontend/scripts/readme-screenshots.mjs` renders `docs/tamlil/screenshots/*.png` from the real UI in headless Chromium with the Tauri IPC mocked (`pnpm run dev`, then `node scripts/readme-screenshots.mjs`); the language routing table lives in Settings → Language.
- Telemetry is compiled out unless `TAMLIL_POSTHOG_KEY` is set at build time.
- Cloud sync / upload is intentionally **not** in this repository (private edition, configured by JSON, no UI).

The rest of this file is the upstream guidance and still applies.

## Project Overview

**Meetily** is a privacy-first AI meeting assistant that captures, transcribes, and summarizes meetings entirely on local infrastructure. The supported application is the Tauri desktop app with a Rust core.

1. **Frontend**: Tauri-based desktop application (Rust + Next.js + TypeScript)
2. **Rust Backend**: Tauri commands, audio capture, transcription, storage, and summarization orchestration
3. **Legacy Backend Archive**: the old Python/FastAPI, Docker, and standalone whisper-server backend under `backend/` is archived and unsupported

### Key Technology Stack
- **Desktop App**: Tauri 2.x (Rust) + Next.js 14 + React 18
- **Audio Processing**: Rust (cpal, whisper-rs, professional audio mixing)
- **Transcription**: Whisper.cpp / whisper-rs and Parakeet paths in the Tauri app
- **App API Surface**: Tauri commands and events, not a separate FastAPI service
- **LLM Integration**: Ollama (local), Claude, Groq, OpenRouter

## Essential Development Commands

### Frontend Development (Tauri Desktop App)

**Location**: `/frontend`

```bash
# macOS Development
./clean_run.sh              # Clean build and run with info logging
./clean_run.sh debug        # Run with debug logging
./clean_build.sh            # Production build

# Windows Development
clean_run_windows.bat       # Clean build and run
clean_build_windows.bat     # Production build

# Manual Commands
pnpm install                # Install dependencies
pnpm run dev                # Next.js dev server (port 3118)
pnpm run tauri:dev          # Full Tauri development mode
pnpm run tauri:build        # Production build

# GPU-Specific Builds (for testing acceleration)
pnpm run tauri:dev:metal    # macOS Metal GPU
pnpm run tauri:dev:cuda     # NVIDIA CUDA
pnpm run tauri:dev:vulkan   # AMD/Intel Vulkan
pnpm run tauri:dev:cpu      # CPU-only (no GPU)
```

### Legacy Backend Archive

**Location**: `/backend`

The Python/FastAPI backend, Docker setup, and standalone whisper-server scripts are archived for historical reference and migration context only. Do not use them for current development, new installs, production deployments, or issue triage for the supported app.

The archived FastAPI service had unauthenticated, development-oriented CORS behavior. Treat that behavior as obsolete legacy context, not as a supported production API.

### Service Endpoints
- **Frontend Dev**: http://localhost:3118

## High-Level Architecture

### Tauri Desktop Architecture

```
┌─────────────────────────────────────────────────────────────────┐
│                    Frontend (Tauri Desktop App)                  │
│  ┌──────────────────┐  ┌─────────────────┐  ┌────────────────┐ │
│  │   Next.js UI     │  │  Rust Backend   │  │ Whisper Engine │ │
│  │  (React/TS)      │←→│  (Audio + IPC)  │←→│  (Local STT)   │ │
│  └──────────────────┘  └─────────────────┘  └────────────────┘ │
│         ↑ Tauri Events           ↑ Audio Pipeline               │
└─────────────────────────────────────────────────────────────────┘
```

The current app does not require a separate FastAPI tier. Meeting persistence, local transcription, and summary orchestration are handled through the Rust/Tauri core.

### Audio Processing Pipeline (Critical Understanding)

The audio system has **two parallel paths** with different purposes:

```
Raw Audio (Mic + System)
         ↓
┌────────────────────────────────────────────────────────────┐
│              Audio Pipeline Manager                         │
│  (frontend/src-tauri/src/audio/pipeline.rs)                │
└─────────────┬──────────────────────────┬───────────────────┘
              ↓                          ↓
    ┌─────────────────┐        ┌─────────────────────┐
    │ Recording Path  │        │ Transcription Path  │
    │ (Pre-mixed)     │        │ (VAD-filtered)      │
    └─────────────────┘        └─────────────────────┘
              ↓                          ↓
    RecordingSaver.save()      WhisperEngine.transcribe()
```

**Key Insight**: The pipeline performs **professional audio mixing** (RMS-based ducking, clipping prevention) for recording, while simultaneously applying **Voice Activity Detection (VAD)** to send only speech segments to Whisper for transcription.

### Audio Device Modularization (Recently Completed)

**Context**: The audio system was refactored from a monolithic 1028-line `core.rs` file into focused modules. See [AUDIO_MODULARIZATION_PLAN.md](AUDIO_MODULARIZATION_PLAN.md) for details.

```
audio/
├── devices/                    # Device discovery and configuration
│   ├── discovery.rs           # list_audio_devices, trigger_audio_permission
│   ├── microphone.rs          # default_input_device
│   ├── speakers.rs            # default_output_device
│   ├── configuration.rs       # AudioDevice types, parsing
│   └── platform/              # Platform-specific implementations
│       ├── windows.rs         # WASAPI logic (~200 lines)
│       ├── macos.rs           # ScreenCaptureKit logic
│       └── linux.rs           # ALSA/PulseAudio logic
├── capture/                   # Audio stream capture
│   ├── microphone.rs          # Microphone capture stream
│   ├── system.rs              # System audio capture stream
│   └── core_audio.rs          # macOS ScreenCaptureKit integration
├── pipeline.rs                # Audio mixing and VAD processing
├── recording_manager.rs       # High-level recording coordination
├── recording_commands.rs      # Tauri command interface
└── recording_saver.rs         # Audio file writing
```

**When working on audio features**:
- Device detection issues → `devices/discovery.rs` or `devices/platform/{windows,macos,linux}.rs`
- Microphone/speaker problems → `devices/microphone.rs` or `devices/speakers.rs`
- Audio capture issues → `capture/microphone.rs` or `capture/system.rs`
- Mixing/processing problems → `pipeline.rs`
- Recording workflow → `recording_manager.rs`

### Rust ↔ Frontend Communication (Tauri Architecture)

**Command Pattern** (Frontend → Rust):
```typescript
// Frontend: src/app/page.tsx
await invoke('start_recording', {
  mic_device_name: "Built-in Microphone",
  system_device_name: "BlackHole 2ch",
  meeting_name: "Team Standup"
});
```

```rust
// Rust: src/lib.rs
#[tauri::command]
async fn start_recording<R: Runtime>(
    app: AppHandle<R>,
    mic_device_name: Option<String>,
    system_device_name: Option<String>,
    meeting_name: Option<String>
) -> Result<(), String> {
    // Implementation delegates to audio::recording_commands
}
```

**Event Pattern** (Rust → Frontend):
```rust
// Rust: Emit transcript updates
app.emit("transcript-update", TranscriptUpdate {
    text: "Hello world".to_string(),
    timestamp: chrono::Utc::now(),
    // ...
})?;
```

```typescript
// Frontend: Listen for events
await listen<TranscriptUpdate>('transcript-update', (event) => {
  setTranscripts(prev => [...prev, event.payload]);
});
```

### Whisper Model Management

**Model Storage Locations**:
- **Development**: `frontend/models/`
- **Production (macOS)**: `~/Library/Application Support/Meetily/models/`
- **Production (Windows)**: `%APPDATA%\Meetily\models\`

**Model Loading** (frontend/src-tauri/src/whisper_engine/whisper_engine.rs):
```rust
pub async fn load_model(&self, model_name: &str) -> Result<()> {
    // Automatically detects GPU capabilities (Metal/CUDA/Vulkan)
    // Falls back to CPU if GPU unavailable
}
```

**GPU Acceleration**:
- **macOS**: Metal + CoreML (automatically enabled)
- **Windows/Linux**: CUDA (NVIDIA), Vulkan (AMD/Intel), or CPU
- Configure via Cargo features: `--features cuda`, `--features vulkan`

## Critical Development Patterns

### 1. Audio Buffer Management

**Ring Buffer Mixing** (pipeline.rs):
- Mic and system audio arrive asynchronously at different rates
- Ring buffer accumulates samples until both streams have aligned windows (50ms)
- Professional mixing applies RMS-based ducking to prevent system audio from drowning out microphone
- Uses `VecDeque` for efficient windowed processing

### 2. Thread Safety and Async Boundaries

**Recording State** (recording_state.rs):
```rust
pub struct RecordingState {
    is_recording: Arc<AtomicBool>,
    audio_sender: Arc<RwLock<Option<mpsc::UnboundedSender<AudioChunk>>>>,
    // ...
}
```

**Key Pattern**: Use `Arc<RwLock<T>>` for shared state across async tasks, `Arc<AtomicBool>` for simple flags.

### 3. Error Handling and Logging

**Performance-Aware Logging** (lib.rs):
```rust
#[cfg(debug_assertions)]
macro_rules! perf_debug {
    ($($arg:tt)*) => { log::debug!($($arg)*) };
}

#[cfg(not(debug_assertions))]
macro_rules! perf_debug {
    ($($arg:tt)*) => {};  // Zero overhead in release builds
}
```

**Usage**: Use `perf_debug!()` and `perf_trace!()` for hot-path logging that should be eliminated in production.

### 4. Frontend State Management

**Sidebar Context** (components/Sidebar/SidebarProvider.tsx):
- Global state for meetings list, current meeting, recording status
- Communicates with the Rust/Tauri core through Tauri commands and events
- Keeps React state synchronized with native recording, meeting, transcript, and summary state

**Pattern**: Tauri commands update Rust state → Emit events → Frontend listeners update React state → Context propagates to components

## Common Development Tasks

### Adding a New Audio Device Platform

1. Create platform file: `audio/devices/platform/{platform_name}.rs`
2. Implement device enumeration for the platform
3. Add platform-specific configuration in `audio/devices/configuration.rs`
4. Update `audio/devices/platform/mod.rs` to export new platform functions
5. Test with `cargo check` and platform-specific device tests

### Adding a New Tauri Command

1. Define command in `src/lib.rs`:
   ```rust
   #[tauri::command]
   async fn my_command(arg: String) -> Result<String, String> { /* ... */ }
   ```
2. Register in `tauri::Builder`:
   ```rust
   .invoke_handler(tauri::generate_handler![
       start_recording,
       my_command,  // Add here
   ])
   ```
3. Call from frontend:
   ```typescript
   const result = await invoke<string>('my_command', { arg: 'value' });
   ```

### Modifying Audio Pipeline Behavior

**Location**: `frontend/src-tauri/src/audio/pipeline.rs`

Key components:
- `AudioMixerRingBuffer`: Manages mic + system audio synchronization
- `ProfessionalAudioMixer`: RMS-based ducking and mixing
- `AudioPipelineManager`: Orchestrates VAD, mixing, and distribution

**Testing Audio Changes**:
```bash
# Enable verbose audio logging
RUST_LOG=app_lib::audio=debug ./clean_run.sh

# Monitor audio metrics in real-time
# Check Developer Console in the app (Cmd+Shift+I on macOS)
```

### Tauri Backend Development

Current app behavior should be implemented in the Rust/Tauri core, not in the archived Python backend. Add new frontend-facing behavior through Tauri commands/events and existing Rust services under `frontend/src-tauri/src`.

Do not add new endpoints to `backend/app/main.py`; that FastAPI code is legacy archive material only.

## Testing and Debugging

### Frontend Debugging

**Enable Rust Logging**:
```bash
# macOS
RUST_LOG=debug ./clean_run.sh

# Windows (PowerShell)
$env:RUST_LOG="debug"; ./clean_run_windows.bat
```

**Developer Tools**:
- Open DevTools: `Cmd+Shift+I` (macOS) or `Ctrl+Shift+I` (Windows)
- Console Toggle: Built into app UI (console icon)
- View Rust logs: Check terminal output

### Audio Pipeline Debugging

**Key Metrics** (emitted by pipeline):
- Buffer sizes (mic/system)
- Mixing window count
- VAD detection rate
- Dropped chunk warnings

**Monitor via Developer Console**: The app includes real-time metrics display when recording.

## Platform-Specific Notes

### macOS
- **Audio Capture**: Uses ScreenCaptureKit for system audio (macOS 13+)
- **GPU**: Metal + CoreML automatically enabled
- **Permissions**: Requires microphone + screen recording permissions
- **System Audio**: Requires virtual audio device (BlackHole) for system capture

### Windows
- **Audio Capture**: Uses WASAPI (Windows Audio Session API)
- **GPU**: CUDA (NVIDIA) or Vulkan (AMD/Intel) via Cargo features
- **Build Tools**: Requires Visual Studio Build Tools with C++ workload
- **System Audio**: Uses WASAPI loopback for system capture

### Linux
- **Audio Capture**: ALSA/PulseAudio
- **GPU**: CUDA (NVIDIA) or Vulkan via Cargo features
- **Dependencies**: Requires cmake, llvm, libomp

## Performance Optimization Guidelines

### Audio Processing
- Use `perf_debug!()` / `perf_trace!()` for hot-path logging (zero cost in release)
- Batch audio metrics using `AudioMetricsBatcher` (pipeline.rs)
- Pre-allocate buffers with `AudioBufferPool` (buffer_pool.rs)
- VAD filtering reduces Whisper load by ~70% (only processes speech)

### Whisper Transcription
- **Model Selection**: Balance accuracy vs speed
  - Development: `base` or `small` (fast iteration)
  - Production: `medium` or `large-v3` (best quality)
- **GPU Acceleration**: 5-10x faster than CPU
- **Parallel Processing**: Available in `whisper_engine/parallel_processor.rs` for batch workloads

### Frontend Performance
- React state updates batched via Sidebar context
- Transcript rendering virtualized for large meetings
- Audio level monitoring throttled to 60fps

## Important Constraints and Gotchas

1. **Audio Chunk Size**: Pipeline expects consistent 48kHz sample rate. Resampling happens at capture time.

2. **Platform Audio Quirks**:
   - macOS: ScreenCaptureKit requires macOS 13+, needs screen recording permission
   - Windows: WASAPI exclusive mode can conflict with other apps
   - System audio requires virtual device (BlackHole on macOS, WASAPI loopback on Windows)

3. **Whisper Model Loading**: Models are loaded once and cached. Changing models requires app restart or manual unload/reload.

4. **No Separate Backend Dependency**: Meeting persistence, transcription, and LLM features are handled by the Tauri app. Do not reintroduce the archived FastAPI backend as a supported requirement.

5. **Legacy FastAPI Security Context**: The archived FastAPI/CORS behavior is unsupported legacy code and must not be treated as a supported production API.

6. **File Paths**: Use Tauri's path APIs (`downloadDir`, etc.) for cross-platform compatibility. Never hardcode paths.

7. **Audio Permissions**: Request permissions early. macOS requires both microphone AND screen recording for system audio.

## Repository-Specific Conventions

- **Logging Format**: Rust logs should include enough module context to diagnose app behavior
- **Error Handling**: Rust uses `anyhow::Result`, frontend uses try-catch with user-friendly messages
- **Naming**: Audio devices use "microphone" and "system" consistently (not "input"/"output")
- **Git Branches**:
  - `main`: Stable releases
  - `fix/*`: Bug fixes
  - `enhance/*`: Feature enhancements
  - Current: `fix/audio-mixing` (working on audio pipeline improvements)

## Key Files Reference

**Core Coordination**:
- [frontend/src-tauri/src/lib.rs](frontend/src-tauri/src/lib.rs) - Main Tauri entry point, command registration
- [frontend/src-tauri/src/audio/mod.rs](frontend/src-tauri/src/audio/mod.rs) - Audio module exports
- [frontend/src-tauri/src/database/mod.rs](frontend/src-tauri/src/database/mod.rs) - Local database module

**Audio System**:
- [frontend/src-tauri/src/audio/recording_manager.rs](frontend/src-tauri/src/audio/recording_manager.rs) - Recording orchestration
- [frontend/src-tauri/src/audio/pipeline.rs](frontend/src-tauri/src/audio/pipeline.rs) - Audio mixing and VAD
- [frontend/src-tauri/src/audio/recording_saver.rs](frontend/src-tauri/src/audio/recording_saver.rs) - Audio file writing

**UI Components**:
- [frontend/src/app/page.tsx](frontend/src/app/page.tsx) - Main recording interface
- [frontend/src/components/Sidebar/SidebarProvider.tsx](frontend/src/components/Sidebar/SidebarProvider.tsx) - Global state management

**Whisper Integration**:
- [frontend/src-tauri/src/whisper_engine/whisper_engine.rs](frontend/src-tauri/src/whisper_engine/whisper_engine.rs) - Whisper model management and transcription
