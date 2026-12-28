import React, { useState, useEffect } from 'react';
import { Switch } from '@/components/ui/switch';
import { FolderOpen } from 'lucide-react';
import { invoke } from '@tauri-apps/api/core';
import { DeviceSelection, SelectedDevices } from '@/components/DeviceSelection';
import { NoiseSuppressionSettings } from '@/components/NoiseSuppressionSettings';
import Analytics from '@/lib/analytics';
import { toast } from 'sonner';
import { useRecordingState } from '@/contexts/RecordingStateContext';
import { useConfig } from '@/contexts/ConfigContext';

export interface RecordingPreferences {
  save_folder: string;
  auto_save: boolean;
  file_format: string;
  preferred_mic_device: string | null;
  preferred_system_device: string | null;
}

export interface VideoSettings {
  codec: string;
  scale: string;
  fps: number;
  quality: string;
  capture_cursor: boolean;
  source: string | null;
}

const VIDEO_BASE_KBPS: Record<string, number> = { low: 1500, medium: 3000, high: 6000 };
const VIDEO_AREA_FACTOR: Record<string, number> = { full: 1, half: 0.25, quarter: 0.0625 };
const SELECT_CLASS = "px-3 py-2 text-sm bg-white border border-gray-300 rounded-md shadow-sm focus:outline-none focus:ring-1 focus:ring-blue-500 focus:border-blue-500 disabled:bg-gray-50 disabled:text-gray-500";

interface RecordingSettingsProps {
  onSave?: (preferences: RecordingPreferences) => void;
}

export function RecordingSettings({ onSave }: RecordingSettingsProps) {
  const [preferences, setPreferences] = useState<RecordingPreferences>({
    save_folder: '',
    auto_save: true,
    file_format: 'mp4',
    preferred_mic_device: null,
    preferred_system_device: null
  });
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [showRecordingNotification, setShowRecordingNotification] = useState(true);
  const { isRecording } = useRecordingState();
  const { setSelectedDevices } = useConfig();
  const [videoSettings, setVideoSettings] = useState<VideoSettings | null>(null);
  const isMac = typeof navigator !== 'undefined' && navigator.userAgent.includes('Mac');

  useEffect(() => {
    invoke<VideoSettings>('get_video_settings')
      .then(setVideoSettings)
      .catch((error) => console.error('Failed to load video settings:', error));
  }, []);

  const updateVideoSettings = async (patch: Partial<VideoSettings>) => {
    if (!videoSettings) return;
    const next = { ...videoSettings, ...patch };
    setVideoSettings(next);
    try {
      setVideoSettings(await invoke<VideoSettings>('set_video_settings', { settings: next }));
    } catch (error) {
      console.error('Failed to save video settings:', error);
      toast.error('Failed to save video settings');
      setVideoSettings(videoSettings);
    }
  };

  const videoKbps = videoSettings
    ? Math.max(300, (VIDEO_BASE_KBPS[videoSettings.quality] ?? 3000) * (VIDEO_AREA_FACTOR[videoSettings.scale] ?? 1))
    : 0;
  const videoMbPerHour = Math.round((videoKbps * 3600 / 8 / 1000) / 10) * 10;

  // Load recording preferences on component mount
  useEffect(() => {
    const loadPreferences = async () => {
      try {
        const prefs = await invoke<RecordingPreferences>('get_recording_preferences');
        setPreferences(prefs);
      } catch (error) {
        console.error('Failed to load recording preferences:', error);
        // If loading fails, get default folder path
        try {
          const defaultPath = await invoke<string>('get_default_recordings_folder_path');
          setPreferences(prev => ({ ...prev, save_folder: defaultPath }));
        } catch (defaultError) {
          console.error('Failed to get default folder path:', defaultError);
        }
      } finally {
        setLoading(false);
      }
    };

    loadPreferences();
  }, []);

  // Load recording notification preference
  useEffect(() => {
    const loadNotificationPref = async () => {
      try {
        const { Store } = await import('@tauri-apps/plugin-store');
        const store = await Store.load('preferences.json');
        const show = await store.get<boolean>('show_recording_notification') ?? true;
        setShowRecordingNotification(show);
      } catch (error) {
        console.error('Failed to load notification preference:', error);
      }
    };
    loadNotificationPref();
  }, []);

  const handleAutoSaveToggle = async (enabled: boolean) => {
    const newPreferences = { ...preferences, auto_save: enabled };
    setPreferences(newPreferences);
    await savePreferences(newPreferences);

    // Track auto-save setting change
    await Analytics.track('auto_save_recording_toggled', {
      enabled: enabled.toString()
    });
  };

  const handleDeviceChange = async (devices: SelectedDevices) => {
    const newPreferences = {
      ...preferences,
      preferred_mic_device: devices.micDevice,
      preferred_system_device: devices.systemDevice
    };
    setPreferences(newPreferences);
    // Sync the in-memory selection ConfigContext exposes to the start path.
    // Without this, the picker only writes to disk (loaded into context once at
    // app mount), so a newly-chosen mic isn't honored until the next launch —
    // start keeps sending the stale launch-time device.
    setSelectedDevices(devices);
    await savePreferences(newPreferences);

    // Track default device preference changes
    // Note: Individual device selection analytics are tracked in DeviceSelection component
    await Analytics.track('default_devices_changed', {
      has_preferred_microphone: (!!devices.micDevice).toString(),
      has_preferred_system_audio: (!!devices.systemDevice).toString()
    });
  };

  const handleOpenFolder = async () => {
    try {
      await invoke('open_recordings_folder');
    } catch (error) {
      console.error('Failed to open recordings folder:', error);
    }
  };

  const handleNotificationToggle = async (enabled: boolean) => {
    try {
      setShowRecordingNotification(enabled);
      const { Store } = await import('@tauri-apps/plugin-store');
      const store = await Store.load('preferences.json');
      await store.set('show_recording_notification', enabled);
      await store.save();
      toast.success('Preference saved');
      await Analytics.track('recording_notification_preference_changed', {
        enabled: enabled.toString()
      });
    } catch (error) {
      console.error('Failed to save notification preference:', error);
      toast.error('Failed to save preference');
    }
  };

  const savePreferences = async (prefs: RecordingPreferences) => {
    setSaving(true);
    try {
      await invoke('set_recording_preferences', { preferences: prefs });
      onSave?.(prefs);

      // Show success toast with device details
      const micDevice = prefs.preferred_mic_device || 'Default';
      const systemDevice = prefs.preferred_system_device || 'Default';
      toast.success("Device preferences saved", {
        description: `Microphone: ${micDevice}, System Audio: ${systemDevice}`
      });
    } catch (error) {
      console.error('Failed to save recording preferences:', error);
      toast.error("Failed to save device preferences", {
        description: error instanceof Error ? error.message : String(error)
      });
    } finally {
      setSaving(false);
    }
  };

  if (loading) {
    return (
      <div className="animate-pulse">
        <div className="h-4 bg-gray-200 rounded w-1/4 mb-4"></div>
        <div className="h-8 bg-gray-200 rounded mb-4"></div>
      </div>
    );
  }

  return (
    <div className="space-y-6">
      <div>
        <h3 className="text-lg font-semibold mb-4">Recording Settings</h3>
        <p className="text-sm text-gray-600 mb-6">
          Configure how your audio recordings are saved during meetings.
        </p>
      </div>

      {/* Auto Save Toggle */}
      <div className="flex items-center justify-between p-4 border rounded-lg">
        <div className="flex-1">
          <div className="font-medium">Save Audio Recordings</div>
          <div className="text-sm text-gray-600">
            Automatically save audio files when recording stops
          </div>
        </div>
        <Switch
          checked={preferences.auto_save}
          onCheckedChange={handleAutoSaveToggle}
          disabled={saving}
        />
      </div>

      {/* Folder Location - Only shown when auto_save is enabled */}
      {preferences.auto_save && (
        <div className="space-y-4">
          <div className="p-4 border rounded-lg bg-gray-50">
            <div className="font-medium mb-2">Save Location</div>
            <div className="text-sm text-gray-600 mb-3 break-all">
              {preferences.save_folder || 'Default folder'}
            </div>
            <button
              onClick={handleOpenFolder}
              className="flex items-center gap-2 px-3 py-2 text-sm border border-gray-300 rounded-md hover:bg-gray-50 transition-colors"
            >
              <FolderOpen className="w-4 h-4" />
              Open Folder
            </button>
          </div>

          <div className="p-4 border rounded-lg bg-blue-50">
            <div className="text-sm text-blue-800">
              <strong>File Format:</strong> {preferences.file_format.toUpperCase()} files
            </div>
            <div className="text-xs text-blue-600 mt-1">
              Recordings are saved with timestamp: recording_YYYYMMDD_HHMMSS.{preferences.file_format}
            </div>
          </div>
        </div>
      )}

      {/* Info when auto_save is disabled */}
      {!preferences.auto_save && (
        <div className="p-4 border rounded-lg bg-yellow-50">
          <div className="text-sm text-yellow-800">
            Audio recording is disabled. Enable "Save Audio Recordings" to automatically save your meeting audio.
          </div>
        </div>
      )}

      {/* Video recording */}
      {videoSettings && (
        <div className="space-y-4 border-t pt-6">
          <div>
            <h4 className="text-base font-medium text-gray-900">Video recording</h4>
            <p className="text-sm text-gray-600">
              Screen recording for meetings started with Record video. Hardware encoding is used where available.
            </p>
            {!isMac && (
              <p className="text-xs text-gray-500 mt-1">Records a display or a single window on macOS (ScreenCaptureKit), Windows (Desktop Duplication, NVENC/AMF/Quick Sync when present) and Linux X11 sessions.</p>
            )}
          </div>

          <div className="p-4 border rounded-lg space-y-3">
            <label className="flex items-center justify-between gap-4 text-sm">
              <span className="font-medium">Codec</span>
              <select className={SELECT_CLASS} value={videoSettings.codec} onChange={(e) => updateVideoSettings({ codec: e.target.value })}>
                <option value="auto">Auto (recommended)</option>
                <option value="hevc">HEVC (H.265, smaller files)</option>
                <option value="h264">H.264 (most compatible)</option>
              </select>
            </label>
            <label className="flex items-center justify-between gap-4 text-sm">
              <span className="font-medium">Picture size</span>
              <select className={SELECT_CLASS} value={videoSettings.scale} onChange={(e) => updateVideoSettings({ scale: e.target.value })}>
                <option value="full">Full size (1:1)</option>
                <option value="half">Half size (1:2)</option>
                <option value="quarter">Quarter size (1:4)</option>
              </select>
            </label>
            <label className="flex items-center justify-between gap-4 text-sm">
              <span className="font-medium">Frame rate</span>
              <select className={SELECT_CLASS} value={videoSettings.fps} onChange={(e) => updateVideoSettings({ fps: Number(e.target.value) })}>
                {[5, 10, 15, 30].map((n) => (
                  <option key={n} value={n}>{n} fps</option>
                ))}
              </select>
            </label>
            <label className="flex items-center justify-between gap-4 text-sm">
              <span className="font-medium">Quality</span>
              <select className={SELECT_CLASS} value={videoSettings.quality} onChange={(e) => updateVideoSettings({ quality: e.target.value })}>
                <option value="low">Low</option>
                <option value="medium">Medium</option>
                <option value="high">High</option>
              </select>
            </label>
            <div className="flex items-center justify-between gap-4 text-sm">
              <span className="font-medium">Show cursor</span>
              <Switch
                checked={videoSettings.capture_cursor}
                onCheckedChange={(checked) => updateVideoSettings({ capture_cursor: checked })}
              />
            </div>
          </div>

          <div className="text-xs text-gray-600">
            <div>About {videoMbPerHour} MB per hour of video</div>
            <div>Video is saved as recording.mp4 in the meeting folder, next to the audio.</div>
          </div>
        </div>
      )}

      {/* Recording Notification Toggle */}
      <div className="flex items-center justify-between p-4 border rounded-lg">
        <div className="flex-1">
          <div className="font-medium">Recording Start Notification</div>
          <div className="text-sm text-gray-600">
            Show reminder to inform participants when recording starts
          </div>
        </div>
        <Switch
          checked={showRecordingNotification}
          onCheckedChange={handleNotificationToggle}
        />
      </div>

      {/* Device Preferences */}
      <div className="space-y-4">
        <div className="border-t pt-6">
          <h4 className="text-base font-medium text-gray-900 mb-4">Default Audio Devices</h4>
          <p className="text-sm text-gray-600 mb-4">
            Set the audio devices to record from. They will be automatically selected when starting new recordings.
          </p>

          {isRecording && (
            <p
              role="status"
              aria-live="polite"
              className="text-sm text-amber-700 bg-amber-50 border border-amber-200 rounded-md p-2 mb-4"
            >
              Device selection is locked while a recording is in progress. Connecting a new device mid-recording will not switch to it. Stop the current meeting to change devices.
            </p>
          )}

          <div className="border rounded-lg p-4 bg-gray-50">
            <DeviceSelection
              selectedDevices={{
                micDevice: preferences.preferred_mic_device,
                systemDevice: preferences.preferred_system_device
              }}
              onDeviceChange={handleDeviceChange}
              disabled={saving || isRecording}
            />
          </div>
          <NoiseSuppressionSettings disabled={isRecording} />
        </div>
      </div>
    </div>
  );
}