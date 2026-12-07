#!/usr/bin/env node
// README screenshots: renders the Next.js frontend in headless Chromium with the
// Tauri IPC mocked, and writes PNGs to docs/tamlil/screenshots/.
//
//   cd frontend && pnpm run dev            # Next on http://localhost:3118
//   node scripts/readme-screenshots.mjs    # in another shell
//
// Options (environment):
//   TAMLIL_URL   base URL of the dev server (default http://localhost:3118)
//   TAMLIL_OUT   output directory (default ../docs/tamlil/screenshots)
//   TAMLIL_ONLY  comma-separated list of screenshot names to produce
//
// Playwright is resolved with CommonJS `require` so a global install (NODE_PATH)
// works as well as a local one. Everything shown is fictional sample data.

import { createRequire } from 'node:module';
import { mkdirSync, statSync } from 'node:fs';
import { execFileSync } from 'node:child_process';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const require = createRequire(import.meta.url);
const { chromium } = require('playwright');

const here = path.dirname(fileURLToPath(import.meta.url));
const BASE = (process.env.TAMLIL_URL || 'http://localhost:3118').replace(/\/$/, '');
const OUT = process.env.TAMLIL_OUT || path.resolve(here, '../../docs/tamlil/screenshots');
const ONLY = process.env.TAMLIL_ONLY ? new Set(process.env.TAMLIL_ONLY.split(',')) : null;

// ---------------------------------------------------------------------------
// Sample data (fictional)
// ---------------------------------------------------------------------------

const MEETING_ID = 'meeting-2026-12-07-standup';
const MEETING_TITLE = 'סטנדאפ צוות מוצר';

const LINES = [
  { t: 4, d: 6.2, speaker: 'You', idx: 0, text: 'טוב, בואו נתחיל. יש לנו שלושה נושאים להיום.' },
  { t: 21, d: 9.1, speaker: 'Dana', idx: 1, text: 'סיימנו את המסך הראשון של ה-onboarding, נשאר ה-flow של ההרשאות.' },
  { t: 49, d: 7.4, speaker: 'Yuval', idx: 2, text: 'Quick note in English for the record: the API contract is frozen as of today.' },
  { t: 72, d: 5.8, speaker: 'You', idx: 0, text: 'מעולה, אז לא נוגעים ב-schema עד אחרי הדמו.' },
  { t: 100, d: 3.1, speaker: 'Dana', idx: 1, text: 'כן, עד מחר בצהריים.' },
];

const SUMMARY_MARKDOWN = `# סטנדאפ צוות מוצר – סיכום

## החלטות

- חוזה ה-API הוקפא החל מהיום; לא נוגעים ב-schema עד אחרי הדמו.
- המסך הראשון של ה-onboarding מאושר; ממשיכים ל-flow של ההרשאות.

## משימות

- [ ] Dana – להשלים את flow ההרשאות עד מחר בצהריים
- [ ] Yuval – להפיץ לצוות את חוזה ה-API הקפוא
- [ ] Noa – להכין את תסריט הדמו

## נקודות עיקריות

- נדונו שלושה נושאים; שניים נסגרו בפגישה עצמה.
- הדמו נשאר במועדו.
`;

const MEETINGS = [
  { id: MEETING_ID, title: MEETING_TITLE },
  { id: 'meeting-2026-12-04-design', title: 'Design review – onboarding' },
  { id: 'meeting-2026-12-02-sprint', title: 'תכנון ספרינט 14' },
  { id: 'meeting-2026-11-28-noa', title: 'סנכרון שבועי עם Noa' },
  { id: 'meeting-2026-11-25-kickoff', title: 'Kickoff: analytics dashboard' },
];

function wallClock(seconds) {
  const base = 9 * 3600 + 30 * 60 + seconds;
  const h = Math.floor(base / 3600);
  const m = Math.floor((base % 3600) / 60);
  const s = Math.floor(base % 60);
  return `${String(h).padStart(2, '0')}:${String(m).padStart(2, '0')}:${String(s).padStart(2, '0')}`;
}

const SAVED_TRANSCRIPTS = LINES.map((l, i) => ({
  id: `${MEETING_ID}-${i + 1}`,
  text: l.text,
  timestamp: wallClock(l.t),
  sequence_id: i + 1,
  chunk_start_time: l.t,
  is_partial: false,
  confidence: 0.93 - i * 0.01,
  audio_start_time: l.t,
  audio_end_time: l.t + l.d,
  duration: l.d,
  speaker: l.speaker,
  speaker_index: l.idx,
}));

const LIVE_UPDATES = LINES.map((l, i) => ({
  text: l.text,
  timestamp: wallClock(l.t),
  source: 'mixed',
  sequence_id: i + 1,
  chunk_start_time: l.t,
  is_partial: false,
  confidence: 0.93 - i * 0.01,
  audio_start_time: l.t,
  audio_end_time: l.t + l.d,
  duration: l.d,
  speaker: l.speaker,
  speaker_index: l.idx,
}));

const HOME = '/Users/dana';

const MOCK_DATA = {
  meetingId: MEETING_ID,
  meetingTitle: MEETING_TITLE,
  meetings: MEETINGS,
  transcripts: SAVED_TRANSCRIPTS,
  summaryMarkdown: SUMMARY_MARKDOWN,
  home: HOME,
  videoSources: [
    { id: 'display:1', name: 'Built-in Retina Display (2880×1800) · main', kind: 'display' },
    { id: 'display:2', name: 'DELL U2720Q (3840×2160)', kind: 'display' },
    { id: 'window:71', name: 'Weekly sync', kind: 'window', app: 'zoom.us' },
    { id: 'window:72', name: 'Meet – Product standup', kind: 'window', app: 'Google Chrome' },
  ],
  videoSettings: { codec: 'auto', scale: 'half', fps: 15, quality: 'medium', capture_cursor: true, source: 'display:1' },
  whisperModels: [
    { name: 'base', display_name: 'base', path: `${HOME}/Library/Application Support/Tamlil/models/ggml-base.bin`, size_mb: 142, accuracy: 'Good', speed: 'Fast', status: 'Available', origin: 'built_in', languages: [] },
    { name: 'ivrit-large-v3-turbo', display_name: 'ivrit.ai Whisper large-v3 turbo (Hebrew)', path: `${HOME}/Library/Application Support/Tamlil/models/ggml-ivrit-ai-yi-whisper-large-v3-turbo-ggml-model.bin`, size_mb: 1549, accuracy: 'High', speed: 'Medium', status: 'Available', origin: 'built_in', languages: ['he'] },
    { name: 'large-v3-turbo-q5_0', display_name: 'large-v3-turbo-q5_0', path: '', size_mb: 547, accuracy: 'High', speed: 'Medium', status: 'Missing', origin: 'built_in', languages: [] },
  ],
  parakeetModels: [
    { name: 'ivrit-zipformer-66m-he', display_name: 'ivrit.ai Streaming (Hebrew)', path: `${HOME}/Library/Application Support/Tamlil/models/parakeet/ivrit-zipformer-66m-he`, size_mb: 69, accuracy: 'High', speed: 'Very Fast', status: 'Available', quantization: 'int8', languages: ['he'] },
    { name: 'parakeet-tdt-0.6b-v3-int8', display_name: 'Parakeet v3 (English + European)', path: `${HOME}/Library/Application Support/Tamlil/models/parakeet/parakeet-tdt-0.6b-v3-int8`, size_mb: 670, accuracy: 'High', speed: 'Very Fast', status: 'Available', quantization: 'int8', languages: [] },
    { name: 'parakeet-tdt-0.6b-v2-int8', display_name: 'Parakeet v2 (English)', path: '', size_mb: 661, accuracy: 'High', speed: 'Very Fast', status: 'Missing', quantization: 'int8', languages: ['en'] },
  ],
  builtinModels: [
    { name: 'gemma4:12b', display_name: 'Gemma 4 12B (Best quality, 16 GB RAM)', status: { type: 'available' }, path: `${HOME}/Library/Application Support/Tamlil/models/llm/gemma4-12b.gguf`, size_mb: 6653, context_size: 32768, description: 'Hebrew and English alike', gguf_file: 'gemma4-12b.gguf' },
    { name: 'gemma4:e4b', display_name: 'Gemma 4 E4B (Recommended)', status: { type: 'not_downloaded' }, path: '', size_mb: 4916, context_size: 32768, description: '', gguf_file: 'gemma4-e4b.gguf' },
    { name: 'dictalm3:12b', display_name: 'DictaLM 3.0 12B (Hebrew, best quality)', status: { type: 'not_downloaded' }, path: '', size_mb: 7300, context_size: 8192, description: '', gguf_file: 'dictalm3-12b.gguf' },
  ],
  routes: [
    { language: 'he', stt_provider: 'parakeet', stt_model: 'ivrit-zipformer-66m-he', summary_provider: 'builtin-ai', summary_model: 'gemma4:12b', summary_mode: 'direct', enabled: true },
    { language: 'en', stt_provider: 'parakeet', stt_model: 'parakeet-tdt-0.6b-v3-int8', summary_provider: null, summary_model: null, summary_mode: 'direct', enabled: true },
  ],
  speakerStatus: { enabled: true, mic_is_me: true, model_available: true, model_path: `${HOME}/Library/Application Support/Tamlil/models/speaker/campplus.onnx`, model_size_mb: 28 },
  speakerProfiles: [
    { id: 'voice-omri', name: 'Omri', samples: 11, is_me: true, updated_at: '2026-12-05T10:12:00Z' },
    { id: 'voice-dana', name: 'Dana', samples: 14, is_me: false, updated_at: '2026-12-07T09:41:00Z' },
  ],
};

// ---------------------------------------------------------------------------
// Tauri IPC mock, installed with page.addInitScript before any navigation.
// `data` is MOCK_DATA, `state` is per-screenshot (recording on/off).
// ---------------------------------------------------------------------------

function installTauriMock({ data, state }) {
  const w = window;
  let nextCallbackId = 1;
  const callbacks = new Map(); // callbackId -> { fn, once }
  const listeners = new Map(); // event -> Map(eventId -> callbackId)
  let nextEventId = 1;
  const unknown = new Set();

  const transformCallback = (cb, once = false) => {
    const id = nextCallbackId++;
    callbacks.set(id, { fn: cb, once });
    // Tauri also exposes the callback as window[`_${id}`]; keep parity.
    Object.defineProperty(w, `_${id}`, {
      value: (payload) => {
        const entry = callbacks.get(id);
        if (!entry) return;
        if (entry.once) callbacks.delete(id);
        return entry.fn(payload);
      },
      writable: false,
      configurable: true,
    });
    return id;
  };

  const emit = (event, payload) => {
    const map = listeners.get(event);
    if (!map) return 0;
    let n = 0;
    for (const [eventId, callbackId] of map) {
      const entry = callbacks.get(callbackId);
      if (entry) {
        n += 1;
        try {
          entry.fn({ event, id: eventId, payload });
        } catch (err) {
          console.error('[mock] listener threw for', event, err);
        }
      }
    }
    return n;
  };

  const recordingState = () => ({
    is_recording: state.recording,
    is_paused: false,
    is_active: state.recording,
    recording_duration: state.recording ? 118 : null,
    active_duration: state.recording ? 118 : null,
  });

  const notificationSettings = {
    recording_notifications: true,
    time_based_reminders: false,
    meeting_reminders: false,
    respect_do_not_disturb: true,
    notification_sound: false,
    system_permission_granted: true,
    consent_given: true,
    manual_dnd_mode: false,
    notification_preferences: {
      show_recording_started: true,
      show_recording_stopped: true,
      show_recording_paused: false,
      show_recording_resumed: false,
      show_transcription_complete: true,
      show_meeting_reminders: false,
      show_system_errors: true,
      meeting_reminder_minutes: [5],
    },
  };

  const appData = `${data.home}/Library/Application Support/Tamlil`;
  const meetingFolder = `${data.home}/Documents/Tamlil/Recordings/${data.meetingId}`;

  const handlers = {
    // --- event plugin -----------------------------------------------------
    'plugin:event|listen': ({ event, handler }) => {
      const eventId = nextEventId++;
      if (!listeners.has(event)) listeners.set(event, new Map());
      listeners.get(event).set(eventId, handler);
      return eventId;
    },
    'plugin:event|unlisten': ({ event, eventId }) => {
      listeners.get(event)?.delete(eventId);
      return null;
    },
    'plugin:event|emit': ({ event, payload }) => { emit(event, payload); return null; },
    'plugin:event|emit_to': ({ event, payload }) => { emit(event, payload); return null; },

    // --- other plugins -------------------------------------------------------
    'plugin:app|version': () => '0.5.0',
    'plugin:app|name': () => 'Tamlil',
    'plugin:app|tauri_version': () => '2.6.0',
    'plugin:updater|check': () => null,
    'plugin:path|resolve_directory': () => appData,
    'plugin:path|join': ({ paths }) => paths.join('/'),
    'plugin:path|basename': ({ path }) => path.split('/').pop(),
    'plugin:path|dirname': ({ path }) => path.split('/').slice(0, -1).join('/'),
    'plugin:os|locale': () => 'en-US',
    'plugin:os|hostname': () => 'macbook',
    'plugin:store|load': () => 1,
    'plugin:store|get_store': () => 1,
    'plugin:store|get': ({ key }) => (key === 'show_recording_notification' ? [true, true] : [null, false]),
    'plugin:store|set': () => null,
    'plugin:store|save': () => null,
    'plugin:store|has': () => false,
    'plugin:store|keys': () => [],
    'plugin:resources|close': () => null,

    // --- onboarding / startup ----------------------------------------------
    get_onboarding_status: () => ({
      completed: true,
      current_step: 4,
      version: '0.5.0',
      completed_at: '2026-11-20T08:00:00Z',
      model_status: { parakeet: 'downloaded', summary: 'downloaded', selected_summary_model: 'gemma4:12b' },
    }),
    check_first_launch: () => false,
    get_audio_devices: () => [
      { name: 'MacBook Pro Microphone', device_type: 'Input' },
      { name: 'BlackHole 2ch', device_type: 'Output' },
      { name: 'MacBook Pro Speakers', device_type: 'Output' },
    ],
    get_recording_preferences: () => ({
      save_folder: `${data.home}/Documents/Tamlil/Recordings`,
      auto_save: true,
      file_format: 'mp4',
      // DeviceSelection matches these against `${name} (input|output)`.
      preferred_mic_device: 'MacBook Pro Microphone (input)',
      preferred_system_device: 'BlackHole 2ch (output)',
    }),
    set_recording_preferences: () => null,
    get_default_recordings_folder_path: () => `${data.home}/Documents/Tamlil/Recordings`,
    get_database_directory: () => appData,
    whisper_get_models_directory: () => `${appData}/models`,
    parakeet_get_models_directory: () => `${appData}/models/parakeet`,
    builtin_ai_get_models_directory: () => `${appData}/models/llm`,
    registry_get_models_directory: () => `${appData}/models`,
    get_notification_settings: () => notificationSettings,
    set_notification_settings: () => null,
    set_language_preference: () => null,
    get_current_audio_backend: () => 'coreaudio',
    get_audio_backend_info: () => [{ id: 'coreaudio', name: 'Core Audio', description: 'Native macOS audio' }],
    get_active_audio_output: () => 'MacBook Pro Speakers',

    // --- recording -------------------------------------------------------------
    is_recording: () => state.recording,
    get_recording_state: recordingState,
    get_recording_meeting_name: () => (state.recording ? data.meetingTitle : null),
    get_transcript_history: () => [],
    get_transcription_status: () => ({ chunks_in_queue: 0, is_processing: false, last_activity_ms: 0 }),
    get_meeting_folder_path: () => meetingFolder,
    has_audio_checkpoints: () => false,
    set_next_recording_mode: () => null,
    start_recording: () => null,
    start_recording_with_devices_and_meeting: () => null,
    stop_recording: () => null,
    pause_recording: () => null,
    resume_recording: () => null,
    video_recording_support: () => ({ supported: true, sources: data.videoSources }),
    get_video_settings: () => data.videoSettings,
    set_video_settings: ({ settings }) => settings,

    // --- transcription models --------------------------------------------------
    whisper_init: () => null,
    parakeet_init: () => null,
    whisper_get_available_models: () => data.whisperModels,
    parakeet_get_available_models: () => data.parakeetModels,
    whisper_has_available_models: () => true,
    parakeet_has_available_models: () => true,
    whisper_is_model_loaded: () => true,
    parakeet_is_model_loaded: () => true,
    whisper_get_current_model: () => 'base',
    parakeet_get_current_model: () => 'ivrit-zipformer-66m-he',
    registry_list_models: () => [],
    api_get_transcript_config: () => ({ provider: 'parakeet', model: 'ivrit-zipformer-66m-he', apiKey: null }),
    api_save_transcript_config: () => null,
    api_get_transcript_api_key: () => null,
    language_routes_list: () => data.routes,
    language_routes_upsert: ({ route }) => route,
    language_routes_delete: () => null,
    language_routes_detected_language: () => (state.recording ? 'he' : null),

    // --- summary models ----------------------------------------------------------
    api_get_model_config: () => ({
      provider: 'builtin-ai',
      model: 'gemma4:12b',
      whisperModel: 'large-v3',
      apiKey: null,
      ollamaEndpoint: null,
    }),
    api_save_model_config: () => null,
    api_get_api_key: () => null,
    api_get_custom_openai_config: () => null,
    get_ollama_models: () => [],
    builtin_ai_list_models: () => data.builtinModels,
    builtin_ai_get_recommended_model: () => 'gemma4:12b',
    builtin_ai_is_model_ready: () => true,
    builtin_ai_get_available_summary_model: () => 'gemma4:12b',
    builtin_ai_get_model_info: ({ modelName }) => data.builtinModels.find((m) => m.name === modelName) ?? null,
    api_get_auto_generate_setting: () => true,
    api_list_templates: () => [
      { id: 'standard_meeting', name: 'Standard Meeting Notes', description: 'A standard template for general meetings, focusing on key outcomes and actions.' },
      { id: 'daily_standup', name: 'Daily Standup', description: 'Time-boxed daily updates for engineering/product teams.' },
      { id: 'project_sync', name: 'Project Sync', description: 'Status, blockers and next steps for a project.' },
      { id: 'retrospective', name: 'Retrospective', description: 'What went well, what did not, and what to change.' },
    ],
    maintenance_data_report: () => ({
      locations: [
        { path: appData, kind: 'data', exists: true, size_bytes: 184_000_000 },
        { path: `${appData}/models`, kind: 'models', exists: true, size_bytes: 7_400_000_000 },
        { path: `${data.home}/Library/WebKit/ai.tamlil.app`, kind: 'webview', exists: true, size_bytes: 12_000_000 },
        { path: `${data.home}/Library/Caches/ai.tamlil.app`, kind: 'cache', exists: true, size_bytes: 3_000_000 },
      ],
      app_path: '/Applications/Tamlil.app',
      total_bytes: 7_599_000_000,
      models_bytes: 7_400_000_000,
    }),

    // --- speaker identification ---------------------------------------------------
    speaker_id_get_status: () => data.speakerStatus,
    speaker_id_set_enabled: () => null,
    speaker_id_set_mic_is_me: () => null,
    speaker_id_name_speaker: () => null,
    speaker_profiles_list: () => data.speakerProfiles,
    speaker_profiles_set_me: () => null,
    speaker_profiles_delete: () => null,
    speaker_profiles_clear: () => null,

    // --- meetings -----------------------------------------------------------------
    api_get_meetings: () => data.meetings,
    api_search_transcripts: () => [],
    api_get_meeting_metadata: ({ meetingId }) => {
      const m = data.meetings.find((x) => x.id === meetingId) ?? data.meetings[0];
      return {
        id: m.id,
        title: m.title,
        created_at: '2026-12-07T09:30:00Z',
        updated_at: '2026-12-07T09:48:00Z',
        folder_path: meetingFolder,
      };
    },
    api_get_meeting: ({ meetingId }) => ({
      id: meetingId,
      title: data.meetingTitle,
      created_at: '2026-12-07T09:30:00Z',
      updated_at: '2026-12-07T09:48:00Z',
      transcripts: data.transcripts,
      folder_path: meetingFolder,
    }),
    api_get_meeting_transcripts: ({ limit, offset }) => {
      const start = offset ?? 0;
      const slice = data.transcripts.slice(start, start + (limit ?? data.transcripts.length));
      return { transcripts: slice, total_count: data.transcripts.length, has_more: start + slice.length < data.transcripts.length };
    },
    api_get_summary: ({ meetingId }) => ({
      status: 'completed',
      meetingName: data.meetingTitle,
      meeting_id: meetingId,
      start: '2026-12-07T09:48:10Z',
      end: '2026-12-07T09:48:52Z',
      data: { markdown: data.summaryMarkdown },
      error: null,
    }),
    api_get_meeting_summary_language: () => ({ language: 'he', storage: 'metadata' }),
    api_get_meeting_detected_summary_language: () => ({ language: 'he', storage: 'metadata' }),
    api_detect_transcript_summary_language: () => ({ language: 'he', reason: 'detected' }),
    api_save_meeting_summary_language: ({ summaryLanguage }) => ({ language: summaryLanguage, storage: 'metadata' }),
    api_save_meeting_detected_summary_language: ({ summaryLanguage }) => ({ language: summaryLanguage, storage: 'metadata' }),
    meeting_video_file: () => `${meetingFolder}/recording.mp4`,
    api_save_meeting_title: () => null,
    api_rename_meeting_speaker: () => null,
  };

  w.__TAURI_INTERNALS__ = {
    metadata: {
      currentWindow: { label: 'main' },
      currentWebview: { label: 'main', windowLabel: 'main' },
      windows: [{ label: 'main' }],
      webviews: [{ label: 'main', windowLabel: 'main' }],
    },
    transformCallback,
    unregisterCallback(id) {
      callbacks.delete(id);
      try { delete w[`_${id}`]; } catch { /* ignore */ }
    },
    convertFileSrc(p) { return p; },
    async invoke(cmd, args = {}) {
      const handler = handlers[cmd];
      if (!handler) {
        if (!unknown.has(cmd)) {
          unknown.add(cmd);
          console.warn(`[mock] unknown command: ${cmd}`, JSON.stringify(args));
        }
        return null;
      }
      return handler(args ?? {});
    },
  };
  w.__TAURI_EVENT_PLUGIN_INTERNALS__ = {
    unregisterListener(event, eventId) { listeners.get(event)?.delete(eventId); },
  };
  w.__TAURI_OS_PLUGIN_INTERNALS__ = {
    platform: 'macos', os_type: 'macos', family: 'unix', version: '15.1', arch: 'aarch64', eol: '\n', exe_extension: '',
  };
  // Some hooks only poll the backend when the legacy global is present.
  w.__TAURI__ = {};
  w.isTauri = true;

  w.__tamlilMock = {
    state,
    emit,
    listenerCount: (event) => listeners.get(event)?.size ?? 0,
    unknownCommands: () => Array.from(unknown),
  };

  // Per-viewer preferences the app reads from localStorage.
  try {
    localStorage.setItem('primaryLanguage', 'he');
    localStorage.setItem('showConfidenceIndicator', 'true');
    localStorage.setItem('isAutoSummary', 'true');
    localStorage.setItem('tamlil.speakerId.enabled', 'true');
    localStorage.setItem('tamlil.speakerId.micIsMe', 'true');
    localStorage.setItem('summaryLanguageDefault', 'he');
    sessionStorage.setItem('recovery_dialog_shown', 'true');
  } catch { /* ignore */ }
}

// ---------------------------------------------------------------------------
// Playwright driver
// ---------------------------------------------------------------------------

const VIEWPORT = { width: 1280, height: 800 };
const UA = 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Tamlil/0.5.0';

async function newPage(browser, { recording = false } = {}) {
  const context = await browser.newContext({
    viewport: VIEWPORT,
    deviceScaleFactor: 2,
    colorScheme: 'light',
    userAgent: UA,
    locale: 'en-US',
    timezoneId: 'Asia/Jerusalem',
  });
  await context.addInitScript(installTauriMock, { data: MOCK_DATA, state: { recording } });
  const page = await context.newPage();
  page.on('dialog', (d) => d.dismiss().catch(() => {}));
  page.on('console', (msg) => {
    const text = msg.text();
    if (text.startsWith('[mock]')) console.log('  ', text);
    else if (msg.type() === 'error' && !/favicon|hydrat/i.test(text)) console.log('   console.error:', text.slice(0, 200));
  });
  page.on('pageerror', (err) => console.log('   pageerror:', String(err).slice(0, 200)));
  return { context, page };
}

async function settle(page, ms = 600) {
  await page.waitForLoadState('networkidle').catch(() => {});
  await page.evaluate(() => document.fonts.ready);
  await page.waitForTimeout(ms);
}

async function shoot(page, name) {
  const file = path.join(OUT, `${name}.png`);
  await page.screenshot({ path: file, type: 'png' });
  const kb = Math.round(statSync(file).size / 1024);
  console.log(`✓ ${name}.png (${kb} KB)`);
  return file;
}

/** The sidebar starts collapsed; expand it so the meeting list is part of the picture. */
async function expandSidebar(page) {
  const toggle = page.locator('button:has(svg.lucide-chevron-right-circle), button:has(svg.lucide-circle-chevron-right)').first();
  if (await toggle.count()) {
    await toggle.click();
    await page.waitForTimeout(450); // sidebar width transition
  }
}

const SCREENS = {
  // 1. Home page during a recording: live transcript with speaker chips.
  async 'home-recording'(browser) {
    const { context, page } = await newPage(browser, { recording: true });
    await page.goto(`${BASE}/`);
    await page.getByRole('button', { name: /copy/i }).or(page.locator('select[aria-label="Transcription model"]')).first().waitFor({ timeout: 30000 }).catch(() => {});
    await settle(page, 1200);
    await expandSidebar(page);
    // Wait until the transcript and routing listeners are registered, then feed the lines.
    await page.waitForFunction(() => window.__tamlilMock.listenerCount('transcript-update') > 0, null, { timeout: 15000 });
    await page.waitForFunction(() => window.__tamlilMock.listenerCount('transcription-language-routed') > 0, null, { timeout: 15000 }).catch(() => {});
    await page.evaluate(() => window.__tamlilMock.emit('transcription-language-routed', {
      language: 'he', confidence: 0.97, provider: 'parakeet', model: 'ivrit-zipformer-66m-he', switched: false,
    }));
    await page.evaluate(() => window.__tamlilMock.emit('speech-detected', { message: 'speech' }));
    for (const update of LIVE_UPDATES) {
      await page.evaluate((u) => window.__tamlilMock.emit('transcript-update', u), update);
      await page.waitForTimeout(350);
    }
    // Let the streaming animation of the last line finish and the "Hebrew detected" toast expire.
    await page.waitForTimeout(3800);
    await page.waitForSelector('[data-sonner-toast]', { state: 'detached', timeout: 8000 }).catch(() => {});
    await shoot(page, 'home-recording');
    await context.close();
  },

  // 2. Idle home page with the video source picker open.
  async 'home-video-picker'(browser) {
    const { context, page } = await newPage(browser, { recording: false });
    await page.goto(`${BASE}/`);
    const videoButton = page.locator('button:has(svg.lucide-video)').first();
    await videoButton.waitFor({ timeout: 30000 });
    await settle(page, 800);
    await expandSidebar(page);
    await videoButton.hover();
    await videoButton.click();
    await page.getByText(/Record which display or window\?/).waitFor({ timeout: 10000 });
    await page.waitForTimeout(500);
    await shoot(page, 'home-video-picker');
    await context.close();
  },

  // 3. A saved meeting: transcript with speakers on the left, Hebrew summary on the right.
  async 'meeting-details'(browser) {
    const { context, page } = await newPage(browser, { recording: false });
    await page.goto(`${BASE}/meeting-details?id=${encodeURIComponent(MEETING_ID)}`);
    await page.getByText('Quick note in English for the record', { exact: false }).first().waitFor({ timeout: 30000 });
    await page.getByText('נקודות עיקריות', { exact: false }).first().waitFor({ timeout: 30000 });
    await settle(page, 1200);
    await expandSidebar(page);
    await shoot(page, 'meeting-details');
    await context.close();
  },

  // 4. Settings → Language: the models each language uses (language routing).
  async 'settings-language'(browser) {
    const { context, page } = await newPage(browser, { recording: false });
    await page.goto(`${BASE}/settings`);
    const tab = page.getByRole('tab', { name: 'Language' });
    await tab.waitFor({ timeout: 30000 });
    await settle(page, 600);
    await tab.click();
    await page.getByRole('heading', { name: 'Models per language' }).waitFor({ timeout: 10000 });
    await page.getByText('Hebrew', { exact: true }).first().waitFor({ timeout: 10000 });
    await settle(page, 800);
    await expandSidebar(page);
    await shoot(page, 'settings-language');
    await context.close();
  },

  // 5. Settings → Recordings with the "Video recording" section.
  async 'settings-video'(browser) {
    const { context, page } = await newPage(browser, { recording: false });
    await page.goto(`${BASE}/settings`);
    await page.getByRole('tab', { name: /Recordings/ }).click();
    const heading = page.getByRole('heading', { name: 'Video recording' });
    await heading.waitFor({ timeout: 30000 });
    await settle(page, 600);
    await expandSidebar(page);
    await heading.evaluate((el) => el.scrollIntoView({ block: 'start' }));
    await page.evaluate(() => {
      // Keep the section header in view with a little breathing room above it.
      const el = document.evaluate("//h4[text()='Video recording']", document, null, XPathResult.FIRST_ORDERED_NODE_TYPE, null).singleNodeValue;
      let p = el?.parentElement;
      while (p && p.scrollHeight <= p.clientHeight) p = p.parentElement;
      if (p) p.scrollTop -= 24; else window.scrollBy(0, -24);
    });
    await page.waitForTimeout(400);
    await shoot(page, 'settings-video');
    await context.close();
  },

  // 6. Settings → Transcription → Identify speakers (remembered voices).
  async 'settings-speakers'(browser) {
    const { context, page } = await newPage(browser, { recording: false });
    await page.goto(`${BASE}/settings`);
    await page.getByRole('tab', { name: /Transcription/ }).click();
    const heading = page.getByRole('heading', { name: 'Identify speakers' });
    await heading.waitFor({ timeout: 30000 });
    await page.getByText('Remembered voices').waitFor({ timeout: 10000 });
    await settle(page, 600);
    await expandSidebar(page);
    await heading.evaluate((el) => el.closest('.rounded-lg')?.scrollIntoView({ block: 'center' }));
    await page.waitForTimeout(400);
    await shoot(page, 'settings-speakers');
    await context.close();
  },
};

function compress(files) {
  let pngquant = null;
  try { execFileSync('which', ['pngquant'], { stdio: 'ignore' }); pngquant = 'pngquant'; } catch { /* not installed */ }
  if (!pngquant) return;
  for (const file of files) {
    if (statSync(file).size <= 600 * 1024) continue;
    try {
      execFileSync(pngquant, ['--force', '--skip-if-larger', '--quality=80-98', '--output', file, file], { stdio: 'ignore' });
      console.log(`  compressed ${path.basename(file)} → ${Math.round(statSync(file).size / 1024)} KB`);
    } catch { /* keep the original */ }
  }
}

async function main() {
  mkdirSync(OUT, { recursive: true });
  // Make sure the dev server answers before launching a browser.
  const res = await fetch(`${BASE}/`).catch(() => null);
  if (!res || !res.ok) {
    console.error(`No dev server at ${BASE}. Start it with: cd frontend && pnpm run dev`);
    process.exit(1);
  }
  const browser = await chromium.launch();
  const written = [];
  let failed = 0;
  try {
    for (const [name, run] of Object.entries(SCREENS)) {
      if (ONLY && !ONLY.has(name)) continue;
      console.log(`→ ${name}`);
      try {
        await run(browser);
        written.push(path.join(OUT, `${name}.png`));
      } catch (err) {
        failed += 1;
        console.error(`✗ ${name}: ${err.message}`);
      }
    }
  } finally {
    await browser.close();
  }
  compress(written);
  console.log(`Done: ${written.length} written to ${OUT}${failed ? `, ${failed} failed` : ''}`);
  process.exit(failed ? 1 : 0);
}

main().catch((err) => { console.error(err); process.exit(1); });
