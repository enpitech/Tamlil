'use client';

import { invoke } from '@tauri-apps/api/core';
import { appDataDir } from '@tauri-apps/api/path';
import { useCallback, useEffect, useState, useRef } from 'react';
import { Play, Pause, Square, Mic, Captions, Video, AlertCircle, X } from 'lucide-react';
import { ProcessRequest, SummaryResponse } from '@/types/summary';
import { listen } from '@tauri-apps/api/event';
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert"
import { Tooltip, TooltipContent, TooltipProvider, TooltipTrigger } from '@/components/ui/tooltip';
import Analytics from '@/lib/analytics';
import { useRecordingState } from '@/contexts/RecordingStateContext';
import type { TranscriptionErrorPayload } from '@/services/transcriptService';
import type { RoutedLanguageEvent } from '@/lib/language-routes';
import { LANGUAGES } from '@/constants/languages';
import { toast } from 'sonner';
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover';
import type { VideoSettings } from '@/components/RecordingSettings';

type VideoSource = { id: string; name: string; kind: 'display' | 'window'; app?: string };
type VideoSupport = { supported: boolean; sources: VideoSource[]; reason?: string };
import { TranscriptionEngineBadge } from '@/components/TranscriptionEngineBadge';

interface RecordingControlsProps {
  isRecording: boolean;
  barHeights: string[];
  onRecordingStop: (callApi?: boolean) => void;
  onRecordingStart: () => void;
  onTranscriptReceived: (summary: SummaryResponse) => void;
  onTranscriptionError?: (message: string) => void;
  onStopInitiated?: () => void; // Called immediately when stop button is clicked
  isRecordingDisabled: boolean;
  isParentProcessing: boolean;
  selectedDevices?: {
    micDevice: string | null;
    systemDevice: string | null;
  };
  meetingName?: string;
}

export const RecordingControls: React.FC<RecordingControlsProps> = ({
  isRecording,
  barHeights,
  onRecordingStop,
  onRecordingStart,
  onTranscriptReceived,
  onTranscriptionError,
  onStopInitiated,
  isRecordingDisabled,
  isParentProcessing,
  selectedDevices,
  meetingName,
}) => {
  // Use global recording state context for pause state (syncs with tray operations)
  const recordingState = useRecordingState();
  const isPaused = recordingState.isPaused;
  const isStartingRecording = recordingState.isStartingRecording;

  const [showPlayback, setShowPlayback] = useState(false);
  const [recordingPath, setRecordingPath] = useState<string | null>(null);
  const [transcript, setTranscript] = useState<string>('');
  const [isProcessing, setIsProcessing] = useState(false);
  const [isStarting, setIsStarting] = useState(false);
  const [isStopping, setIsStopping] = useState(false);
  const [isPausing, setIsPausing] = useState(false);
  const [isResuming, setIsResuming] = useState(false);
  const MIN_RECORDING_DURATION = 2000; // 2 seconds minimum recording time
  const [transcriptionErrors, setTranscriptionErrors] = useState(0);
  const [isValidatingModel, setIsValidatingModel] = useState(false);
  const [speechDetected, setSpeechDetected] = useState(false);
  const [deviceError, setDeviceError] = useState<{ title: string, message: string } | null>(null);

  // Tamlil: start modes (transcribe / audio / video)
  const [videoSupported, setVideoSupported] = useState(false);
  const [videoUnsupportedReason, setVideoUnsupportedReason] = useState<string | null>(null);
  const [videoSources, setVideoSources] = useState<VideoSource[]>([]);
  const [loadingSources, setLoadingSources] = useState(false);
  const [preferredSource, setPreferredSource] = useState<string | null>(null);
  const [videoPickerOpen, setVideoPickerOpen] = useState(false);
  const [videoActive, setVideoActive] = useState(false);

  useEffect(() => {
    let cancelled = false;
    (async () => {
      try {
        const support = await invoke<VideoSupport>('video_recording_support');
        if (cancelled) return;
        setVideoSupported(support.supported);
        setVideoUnsupportedReason(support.reason ?? null);
        setVideoSources(support.sources);
        const settings = await invoke<VideoSettings>('get_video_settings');
        if (!cancelled && settings.source) {
          setPreferredSource(settings.source);
        }
      } catch (error) {
        console.error('Failed to query video recording support:', error);
      }
    })();
    return () => { cancelled = true; };
  }, []);

  // Windows open and close, so the list is refreshed every time the video button is pressed
  const refreshVideoSources = useCallback(async (): Promise<VideoSource[]> => {
    setLoadingSources(true);
    try {
      const support = await invoke<VideoSupport>('video_recording_support');
      setVideoSources(support.sources);
      return support.sources;
    } catch (error) {
      console.error('Failed to list displays and windows:', error);
      return videoSources;
    } finally {
      setLoadingSources(false);
    }
  }, [videoSources]);

  useEffect(() => {
    if (!isRecording) setVideoActive(false);
  }, [isRecording]);

  const currentTime = 0;
  const duration = 0;
  const isPlaying = false;
  const progress = 0;

  const formatTime = (time: number) => {
    const minutes = Math.floor(time / 60);
    const seconds = Math.floor(time % 60);
    return `${minutes}:${seconds.toString().padStart(2, '0')}`;
  };

  useEffect(() => {
    const checkTauri = async () => {
      try {
        const result = await invoke('is_recording');
        console.log('Tauri is initialized and ready, is_recording result:', result);
      } catch (error) {
        console.error('Tauri initialization error:', error);
        alert('Failed to initialize recording. Please check the console for details.');
      }
    };
    checkTauri();
  }, []);

  const handleStartRecording = useCallback(async () => {
    if (isStarting || isValidatingModel || isStartingRecording) return;
    console.log('Starting recording...');
    console.log('Selected devices:', selectedDevices);
    console.log('Meeting name:', meetingName);
    console.log('Current isRecording state:', isRecording);

    setShowPlayback(false);
    setTranscript(''); // Clear any previous transcript
    setSpeechDetected(false); // Reset speech detection on new recording

    try {
      // Call the validation callback which will:
      // 1. Check if model is ready
      // 2. Show appropriate toast/modal
      // 3. Call backend if valid
      // 4. Update UI state
      await onRecordingStart();
    } catch (error) {
      console.error('Failed to start recording:', error);
      console.error('Error details:', {
        message: error instanceof Error ? error.message : String(error),
        name: error instanceof Error ? error.name : 'Unknown',
        stack: error instanceof Error ? error.stack : undefined
      });

      // Parse error message to provide user-friendly feedback
      const errorMsg = error instanceof Error ? error.message : String(error);

      // Check for device-related errors
      if (errorMsg.includes('microphone') || errorMsg.includes('mic') || errorMsg.includes('input')) {
        setDeviceError({
          title: 'Microphone Not Available',
          message: 'Unable to access your microphone. Please check that:\n• Your microphone is connected\n• The app has microphone permissions\n• No other app is using the microphone'
        });
      } else if (errorMsg.includes('system audio') || errorMsg.includes('speaker') || errorMsg.includes('output')) {
        setDeviceError({
          title: 'System Audio Not Available',
          message: 'Unable to capture system audio. Please check that:\n• A virtual audio device (like BlackHole) is installed\n• The app has screen recording permissions (macOS)\n• System audio is properly configured'
        });
      } else if (errorMsg.includes('permission')) {
        setDeviceError({
          title: 'Permission Required',
          message: 'Recording permissions are required. Please:\n• Grant microphone access in System Settings\n• Grant screen recording access for system audio (macOS)\n• Restart the app after granting permissions'
        });
      } else {
        setDeviceError({
          title: 'Recording Failed',
          message: 'Unable to start recording. Please check your audio device settings and try again.'
        });
      }
    }
  }, [onRecordingStart, isStarting, isValidatingModel, selectedDevices, meetingName, isRecording]);

  const startWithMode = useCallback(async (mode: 'transcribe' | 'audio' | 'video', source: string | null = null) => {
    try {
      await invoke('set_next_recording_mode', { mode, source });
    } catch (error) {
      toast.error(typeof error === 'string' ? error : error instanceof Error ? error.message : 'Could not start recording');
      return;
    }
    handleStartRecording();
  }, [handleStartRecording]);

  const stopRecordingAction = useCallback(async () => {
    console.log('Executing stop recording...');
    try {
      setIsProcessing(true);
      const dataDir = await appDataDir();
      const timestamp = new Date().toISOString().replace(/[:.]/g, '-');
      const savePath = `${dataDir}/recording-${timestamp}.wav`;
      console.log('Saving recording to:', savePath);
      console.log('About to call stop_recording command');
      const result = await invoke('stop_recording', {
        args: {
          save_path: savePath
        }
      });
      console.log('stop_recording command completed successfully:', result);
      setRecordingPath(savePath);
      // setShowPlayback(true);
      setIsProcessing(false);
      // Track successful transcription
      Analytics.trackTranscriptionSuccess();
      onRecordingStop(true);
    } catch (error) {
      console.error('Failed to stop recording:', error);
      if (error instanceof Error) {
        console.error('Error details:', {
          message: error.message,
          name: error.name,
          stack: error.stack,
        });
        if (error.message.includes('No recording in progress')) {
          return;
        }
      } else if (typeof error === 'string' && error.includes('No recording in progress')) {
        return;
      } else if (error && typeof error === 'object' && 'toString' in error) {
        if (error.toString().includes('No recording in progress')) {
          return;
        }
      }
      setIsProcessing(false);
      onRecordingStop(false);
    } finally {
      setIsStopping(false);
    }
  }, [onRecordingStop]);

  const handleStopRecording = useCallback(async () => {
    console.log('handleStopRecording called - isRecording:', isRecording, 'isStarting:', isStarting, 'isStopping:', isStopping, 'isStartingRecording:', isStartingRecording);
    if (!isRecording || isStarting || isStopping || isStartingRecording) {
      console.log('Early return from handleStopRecording due to state check');
      return;
    }

    console.log('Stopping recording...');

    // Notify parent immediately (for UI state updates)
    onStopInitiated?.();

    setIsStopping(true);

    // Immediately trigger the stop action
    await stopRecordingAction();
  }, [isRecording, isStarting, isStopping, isStartingRecording, stopRecordingAction, onStopInitiated]);

  const handlePauseRecording = useCallback(async () => {
    if (!isRecording || isPaused || isPausing) return;

    console.log('Pausing recording...');
    setIsPausing(true);

    try {
      await invoke('pause_recording');
      // isPaused state now managed by RecordingStateContext via events
      console.log('Recording paused successfully');
    } catch (error) {
      console.error('Failed to pause recording:', error);
      alert('Failed to pause recording. Please check the console for details.');
    } finally {
      setIsPausing(false);
    }
  }, [isRecording, isPaused, isPausing]);

  const handleResumeRecording = useCallback(async () => {
    if (!isRecording || !isPaused || isResuming) return;

    console.log('Resuming recording...');
    setIsResuming(true);

    try {
      await invoke('resume_recording');
      // isPaused state now managed by RecordingStateContext via events
      console.log('Recording resumed successfully');
    } catch (error) {
      console.error('Failed to resume recording:', error);
      alert('Failed to resume recording. Please check the console for details.');
    } finally {
      setIsResuming(false);
    }
  }, [isRecording, isPaused, isResuming]);

  useEffect(() => {
    return () => {
      // Cleanup on unmount if needed
    };
  }, []);

  // The parent passes fresh arrow functions on every render; keep the latest ones in refs so the
  // Tauri listeners below are registered once per mount instead of torn down on each render.
  const onRecordingStopRef = useRef(onRecordingStop);
  const onTranscriptionErrorRef = useRef(onTranscriptionError);
  useEffect(() => {
    onRecordingStopRef.current = onRecordingStop;
    onTranscriptionErrorRef.current = onTranscriptionError;
  }, [onRecordingStop, onTranscriptionError]);

  useEffect(() => {
    console.log('Setting up recording event listeners');
    let cancelled = false;
    const unsubscribes: (() => void)[] = [];

    // Register a listener; if the effect was cleaned up while awaiting, unlisten immediately.
    // Returns false when cancelled so setup can stop.
    const register = async <T,>(eventName: string, handler: (event: { payload: T }) => void): Promise<boolean> => {
      const unlisten = await listen<T>(eventName, handler);
      if (cancelled) {
        unlisten();
        return false;
      }
      unsubscribes.push(unlisten);
      return true;
    };

    const setupListeners = async () => {
      try {
        // Transcript error listener - handles both regular and actionable errors
        if (!(await register<string>('transcript-error', (event) => {
          console.log('transcript-error event received:', event);
          console.error('Transcription error received:', event.payload);
          const errorMessage = event.payload;

          Analytics.trackTranscriptionError(errorMessage);
          console.log('Tracked transcription error:', errorMessage);

          setTranscriptionErrors(prev => {
            const newCount = prev + 1;
            console.log('Transcription error count incremented:', newCount);
            return newCount;
          });
          setIsProcessing(false);
          console.log('Calling onRecordingStopRef.current(false) due to transcript error');
          onRecordingStopRef.current(false);
          if (onTranscriptionErrorRef.current) {
            onTranscriptionErrorRef.current(errorMessage);
          }
        }))) return;

        // Transcription error listener - handles structured error objects with actionable flag
        if (!(await register<TranscriptionErrorPayload>('transcription-error', (event) => {
          console.log('transcription-error event received:', event);
          console.error('Transcription error received:', event.payload);

          const errorMessage = event.payload.userMessage || event.payload.error;

          Analytics.trackTranscriptionError(errorMessage);
          console.log('Tracked transcription error:', errorMessage);

          setTranscriptionErrors(prev => {
            const newCount = prev + 1;
            console.log('Transcription error count incremented:', newCount);
            return newCount;
          });
          setIsProcessing(false);

          if (event.payload.phase === 'active') {
            console.log('Calling onRecordingStopRef.current(false) due to active transcription error');
            onRecordingStopRef.current(false);
          }

          // For actionable errors (like model loading failures), the main page will handle showing the model selector
          // For regular errors, they are handled by useModalState global listener which shows a toast
        }))) return;

        // Pause/Resume events are now handled by RecordingStateContext
        // No need for duplicate listeners here

        // Speech detected listener - for UX feedback when VAD detects speech
        if (!(await register('speech-detected', (event) => {
          console.log('speech-detected event received:', event);
          setSpeechDetected(true);
        }))) return;

        // Video recording lifecycle
        if (!(await register('video-recording-started', () => {
          setVideoActive(true);
        }))) return;

        if (!(await register<{ message: string }>('video-recording-error', (event) => {
          setVideoActive(false);
          toast.error('Video recording', { description: event.payload?.message });
        }))) return;

        // The system device delivered nothing: the other side is not being transcribed
        if (!(await register<{ message: string }>('system-audio-silent', (event) => {
          toast.warning('System audio is not coming through', {
            id: 'system-audio-silent',
            description: event.payload?.message,
            duration: 20000,
          });
        }))) return;

        if (!(await register<{ path: string }>('video-recording-finished', () => {
          setVideoActive(false);
          toast.success('Video saved');
        }))) return;

        // Language routing: the backend identified the spoken language and (maybe) switched models
        if (!(await register<RoutedLanguageEvent>('transcription-language-routed', (event) => {
          const { language, provider, model, switched } = event.payload;
          const name = LANGUAGES.find((l) => l.code === language)?.name ?? language.toUpperCase();
          const engine = provider === 'parakeet' ? 'Parakeet' : 'Whisper';
          if (switched) {
            toast.info(`${name} detected`, {
              id: 'language-routed',
              description: `Switched transcription to ${engine} ${model}`,
              duration: 5000,
            });
          } else {
            toast.info(`${name} detected`, {
              id: 'language-routed',
              description: `Continuing with ${engine} ${model}`,
              duration: 3000,
            });
          }
        }))) return;

        console.log('Recording event listeners set up successfully');
      } catch (error) {
        console.error('Failed to set up recording event listeners:', error);
      }
    };

    setupListeners();

    return () => {
      console.log('Cleaning up recording event listeners');
      cancelled = true;
      unsubscribes.forEach(unsubscribe => {
        if (unsubscribe && typeof unsubscribe === 'function') {
          unsubscribe();
        }
      });
      unsubscribes.length = 0;
    };
  }, []);

  return (
    <TooltipProvider>
      <div className="flex flex-col space-y-2">
        <div className="flex flex-nowrap whitespace-nowrap items-center space-x-2 bg-white rounded-full shadow-lg px-4 py-2">
          {isProcessing && !isParentProcessing ? (
            <div className="flex items-center space-x-2">
              <div className="animate-spin rounded-full h-5 w-5 border-b-2 border-gray-900"></div>
              <span className="text-sm text-gray-600">Processing recording...</span>
            </div>
          ) : (
            <>
              {showPlayback ? (
                <>
                  <button
                    onClick={handleStartRecording}
                    className="w-10 h-10 flex items-center justify-center bg-red-500 rounded-full text-white hover:bg-red-600 transition-colors"
                  >
                    <Mic size={16} />
                  </button>

                  <div className="w-px h-6 bg-gray-200 mx-1" />

                  <div className="flex items-center space-x-1 mx-2">
                    <div className="text-sm text-gray-600 min-w-[40px]">
                      {formatTime(currentTime)}
                    </div>
                    <div
                      className="relative w-24 h-1 bg-gray-200 rounded-full"
                    >
                      <div
                        className="absolute h-full bg-blue-500 rounded-full"
                        style={{ width: `${progress}%` }}
                      />
                    </div>
                    <div className="text-sm text-gray-600 min-w-[40px]">
                      {formatTime(duration)}
                    </div>
                  </div>

                  <button
                    className="w-10 h-10 flex items-center justify-center bg-gray-300 rounded-full text-white cursor-not-allowed"
                    disabled
                  >
                    <Play size={16} />
                  </button>
                </>
              ) : (
                <>
                  {!isRecording ? (
                    // Start buttons: transcribe only / record audio / record video
                    <>
                      {(() => {
                        const startDisabled = isStarting || isProcessing || isRecordingDisabled || isValidatingModel || isStartingRecording;
                        const busy = isValidatingModel || isStartingRecording;
                        const btnClass = (disabled: boolean) =>
                          `w-10 h-10 flex items-center justify-center ${disabled ? 'bg-gray-400' : 'bg-red-500 hover:bg-red-600'} rounded-full text-white transition-colors relative`;
                        const spinner = <div className="animate-spin rounded-full h-5 w-5 border-b-2 border-white"></div>;
                        const videoDisabled = startDisabled || !videoSupported || loadingSources;
                        const videoButton = (
                          <button
                            onClick={async () => {
                              Analytics.trackButtonClick('start_video_recording', 'recording_controls');
                              const sources = await refreshVideoSources();
                              if (sources.length > 1) {
                                setVideoPickerOpen(true);
                              } else {
                                startWithMode('video', sources[0]?.id ?? null);
                              }
                            }}
                            disabled={videoDisabled}
                            className={btnClass(videoDisabled)}
                          >
                            {busy || loadingSources ? spinner : <Video size={18} />}
                          </button>
                        );
                        const displays = videoSources.filter((s) => s.kind !== 'window');
                        const windows = videoSources.filter((s) => s.kind === 'window');
                        const sourceButton = (source: VideoSource) => (
                          <button
                            key={source.id}
                            onClick={() => {
                              setVideoPickerOpen(false);
                              startWithMode('video', source.id);
                            }}
                            className={`w-full text-left px-2 py-1.5 text-sm rounded hover:bg-gray-100 ${source.id === preferredSource ? 'font-semibold' : ''}`}
                            title={source.app ? `${source.app}: ${source.name}` : source.name}
                          >
                            {source.kind === 'window' ? (
                              <span className="flex items-baseline gap-1.5 min-w-0">
                                {source.app && <span className="text-xs text-gray-500 shrink-0">{source.app}</span>}
                                <span className="truncate">{source.name}</span>
                              </span>
                            ) : (
                              <span className="block truncate">{source.name}</span>
                            )}
                          </button>
                        );
                        return (
                          <>
                            <Tooltip>
                              <TooltipTrigger asChild>
                                <button
                                  onClick={() => {
                                    Analytics.trackButtonClick('start_transcribe', 'recording_controls');
                                    startWithMode('transcribe');
                                  }}
                                  disabled={startDisabled}
                                  className={btnClass(startDisabled)}
                                >
                                  {busy ? spinner : <Captions size={18} />}
                                </button>
                              </TooltipTrigger>
                              <TooltipContent><p>Transcribe</p></TooltipContent>
                            </Tooltip>
                            <Tooltip>
                              <TooltipTrigger asChild>
                                <button
                                  onClick={() => {
                                    Analytics.trackButtonClick('start_recording', 'recording_controls');
                                    startWithMode('audio');
                                  }}
                                  disabled={startDisabled}
                                  className={btnClass(startDisabled)}
                                >
                                  {busy ? spinner : <Mic size={18} />}
                                </button>
                              </TooltipTrigger>
                              <TooltipContent><p>Record audio</p></TooltipContent>
                            </Tooltip>
                            <Popover open={videoPickerOpen} onOpenChange={setVideoPickerOpen}>
                              <Tooltip>
                                <PopoverTrigger asChild>
                                  <TooltipTrigger asChild>
                                    {/* span keeps the tooltip working when the button is disabled */}
                                    <span className="inline-flex">{videoButton}</span>
                                  </TooltipTrigger>
                                </PopoverTrigger>
                                <TooltipContent>
                                  <p className="max-w-xs">{videoSupported ? 'Record video' : (videoUnsupportedReason ?? 'Video recording is not available here')}</p>
                                </TooltipContent>
                              </Tooltip>
                              <PopoverContent className="w-80 p-2 max-h-80 overflow-y-auto">
                                <div className="text-xs font-medium text-gray-500 px-2 pb-1">
                                  {windows.length > 0 ? 'Record which display or window?' : 'Record which display?'}
                                </div>
                                {windows.length > 0 && displays.length > 0 && (
                                  <div className="text-[10px] uppercase tracking-wide text-gray-400 px-2 pt-1">Displays</div>
                                )}
                                {displays.map(sourceButton)}
                                {windows.length > 0 && (
                                  <div className="text-[10px] uppercase tracking-wide text-gray-400 px-2 pt-2">Windows</div>
                                )}
                                {windows.map(sourceButton)}
                              </PopoverContent>
                            </Popover>
                          </>
                        );
                      })()}
                    </>
                  ) : (
                    // Recording controls (pause/resume + stop)
                    <>
                      <Tooltip>
                        <TooltipTrigger asChild>
                          <button
                            onClick={() => {
                              if (isPaused) {
                                Analytics.trackButtonClick('resume_recording', 'recording_controls');
                                handleResumeRecording();
                              } else {
                                Analytics.trackButtonClick('pause_recording', 'recording_controls');
                                handlePauseRecording();
                              }
                            }}
                            disabled={isPausing || isResuming || isStopping}
                            className={`w-10 h-10 flex items-center justify-center ${isPausing || isResuming || isStopping
                              ? 'bg-gray-200 border-2 border-gray-300 text-gray-400'
                              : 'bg-white border-2 border-gray-300 text-gray-600 hover:border-gray-400 hover:bg-gray-50'
                              } rounded-full transition-colors relative`}
                          >
                            {isPaused ? <Play size={16} /> : <Pause size={16} />}
                            {(isPausing || isResuming) && (
                              <div className="absolute -top-8 text-gray-600 font-medium text-xs">
                                {isPausing ? 'Pausing...' : 'Resuming...'}
                              </div>
                            )}
                          </button>
                        </TooltipTrigger>
                        <TooltipContent>
                          <p>{isPaused ? 'Resume recording' : 'Pause recording'}</p>
                        </TooltipContent>
                      </Tooltip>

                      <Tooltip>
                        <TooltipTrigger asChild>
                          <button
                            onClick={() => {
                              Analytics.trackButtonClick('stop_recording', 'recording_controls');
                              handleStopRecording();
                            }}
                            disabled={isStopping || isPausing || isResuming || isStartingRecording}
                            className={`w-10 h-10 flex items-center justify-center ${isStopping || isPausing || isResuming || isStartingRecording ? 'bg-gray-400' : 'bg-red-500 hover:bg-red-600'
                              } rounded-full text-white transition-colors relative`}
                          >
                            <Square size={16} />
                            {isStopping && (
                              <div className="absolute -top-8 text-gray-600 font-medium text-xs">
                                Stopping...
                              </div>
                            )}
                          </button>
                        </TooltipTrigger>
                        <TooltipContent>
                          <p>Stop recording</p>
                        </TooltipContent>
                      </Tooltip>
                    </>
                  )}

                  {isRecording && videoActive && (
                    <div className="flex items-center space-x-1 text-xs text-red-500 ml-2">
                      <Video size={14} />
                      <span>REC</span>
                    </div>
                  )}

                  <div className="flex items-center space-x-1 mx-4">
                    {barHeights.map((height, index) => (
                      <div
                        key={index}
                        className={`w-1 rounded-full transition-all duration-200 ${isPaused ? 'bg-orange-500' : 'bg-red-500'
                          }`}
                        style={{
                          height: isRecording && !isPaused ? height : '4px',
                          opacity: isPaused ? 0.6 : 1,
                        }}
                      />
                    ))}
                  </div>
                </>
              )}
            </>
          )}

          <div className="w-px h-6 bg-gray-200 mx-1" />
          <TranscriptionEngineBadge isRecording={isRecording} />
        </div>

        {/* Show validation status only */}
        {isValidatingModel && (
          <div className="text-xs text-gray-600 text-center mt-2">
            Validating speech recognition...
          </div>
        )}

        {/* Device error alert */}
        {deviceError && (
          <Alert variant="destructive" className="mt-4 border-red-300 bg-red-50">
            <AlertCircle className="h-5 w-5 text-red-600" />
            <button
              onClick={() => setDeviceError(null)}
              className="absolute right-3 top-3 text-red-600 hover:text-red-800 transition-colors"
              aria-label="Close alert"
            >
              <X className="h-4 w-4" />
            </button>
            <AlertTitle className="text-red-800 font-semibold mb-2">
              {deviceError.title}
            </AlertTitle>
            <AlertDescription className="text-red-700">
              {deviceError.message.split('\n').map((line, i) => (
                <div key={i} className={i > 0 ? 'ml-2' : ''}>
                  {line}
                </div>
              ))}
            </AlertDescription>
          </Alert>
        )}

        {/* {showPlayback && recordingPath && (
        <div className="text-sm text-gray-600 px-4">
          Recording saved to: {recordingPath}
        </div>
      )} */}
      </div>
    </TooltipProvider>
  );
};