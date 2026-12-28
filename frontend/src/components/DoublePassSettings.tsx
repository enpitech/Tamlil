'use client';

import { useEffect, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { toast } from 'sonner';
import { Switch } from '@/components/ui/switch';
import { Label } from '@/components/ui/label';

interface DoublePassSettingsData {
  enabled: boolean;
  min_section_secs: number;
  pause_secs: number;
}

const SECTION_MINUTES = [3, 5, 10, 15];

/**
 * The double pass re-transcribes each section of a recording in the background once the
 * speakers pause, with longer clips than the live path can afford, and swaps the result in.
 */
export function DoublePassSettings() {
  const [settings, setSettings] = useState<DoublePassSettingsData | null>(null);

  useEffect(() => {
    invoke<DoublePassSettingsData>('double_pass_get_settings')
      .then(setSettings)
      .catch((err) => console.error('double_pass_get_settings failed', err));
  }, []);

  const update = async (patch: Partial<DoublePassSettingsData>) => {
    if (!settings) return;
    const next = { ...settings, ...patch };
    setSettings(next);
    try {
      const saved = await invoke<DoublePassSettingsData>('double_pass_set_settings', { settings: next });
      setSettings(saved);
    } catch (err) {
      toast.error('Could not save the double pass setting', {
        description: err instanceof Error ? err.message : String(err),
      });
    }
  };

  return (
    <div className="border border-gray-200 rounded-lg p-4 space-y-3" data-testid="double-pass-settings">
      <div className="flex items-start justify-between gap-4">
        <div>
          <h4 className="text-base font-medium text-gray-900">Double pass</h4>
          <p className="text-sm text-gray-500 mt-1">
            While you record, each section is transcribed a second time in the background once the
            speakers pause, with whole sentences instead of short live clips, and the better text replaces
            the live lines. The last section is refined when you stop. Same model, no extra download.
          </p>
        </div>
        <Switch
          checked={settings?.enabled ?? true}
          disabled={!settings}
          onCheckedChange={(enabled) => update({ enabled })}
          aria-label="Double pass"
        />
      </div>
      {settings?.enabled && (
        <div className="flex items-center gap-3">
          <Label className="text-sm text-gray-700">Section length</Label>
          <select
            className="text-sm border border-gray-300 rounded-md px-2 py-1 bg-white"
            value={Math.round(settings.min_section_secs / 60)}
            onChange={(e) => update({ min_section_secs: Number(e.target.value) * 60 })}
          >
            {SECTION_MINUTES.map((m) => (
              <option key={m} value={m}>at least {m} min</option>
            ))}
          </select>
          <span className="text-xs text-gray-500">cut at the next pause of {settings.pause_secs} s</span>
        </div>
      )}
    </div>
  );
}
