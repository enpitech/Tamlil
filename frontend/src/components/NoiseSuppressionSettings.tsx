'use client';

import { useEffect, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { toast } from 'sonner';
import { Switch } from '@/components/ui/switch';

/** Clean the microphone with RNNoise before it is recorded and transcribed. */
export function NoiseSuppressionSettings({ disabled = false }: { disabled?: boolean }) {
  const [enabled, setEnabled] = useState<boolean | null>(null);

  useEffect(() => {
    invoke<boolean>('noise_suppression_get')
      .then(setEnabled)
      .catch((err) => console.error('noise_suppression_get failed', err));
  }, []);

  const update = async (next: boolean) => {
    setEnabled(next);
    try {
      await invoke('noise_suppression_set', { enabled: next });
    } catch (err) {
      setEnabled(!next);
      toast.error('Could not save the noise suppression setting', {
        description: err instanceof Error ? err.message : String(err),
      });
    }
  };

  return (
    <div className="border border-gray-200 rounded-lg p-4 mt-4 flex items-start justify-between gap-4">
      <div>
        <h4 className="text-base font-medium text-gray-900">Noise suppression</h4>
        <p className="text-sm text-gray-500 mt-1">
          Removes background noise such as a fan or typing from your microphone. Turn it on in noisy
          places; in a quiet room the transcript is usually better without it. Applies from the next
          recording.
        </p>
      </div>
      <Switch
        checked={enabled ?? false}
        disabled={disabled || enabled === null}
        onCheckedChange={update}
        aria-label="Noise suppression"
      />
    </div>
  );
}
