import React, { useState, useEffect } from "react";
import { invoke } from '@tauri-apps/api/core';
import { getVersion } from '@tauri-apps/api/app';
import Image from 'next/image';
import { UpdateDialog } from "./UpdateDialog";
import { updateService, UpdateInfo } from '@/services/updateService';
import { Button } from './ui/button';
import { Loader2, CheckCircle2 } from 'lucide-react';
import { toast } from 'sonner';


const REPOSITORY = 'https://github.com/enpitech/Tamlil';
const MEETILY = 'https://github.com/Zackriya-Solutions/meeting-minutes';

const FEATURES = [
    {
        title: 'On your machine',
        text: 'Recordings and transcripts are made and kept on this computer. No account, no telemetry.',
    },
    {
        title: 'Hebrew first',
        text: 'Hebrew runs on ivrit.ai models. English and 50+ other languages work too, and summaries follow the language of the meeting.',
    },
    {
        title: 'Knows who is talking',
        text: 'Speakers are told apart by voice. Name someone once and Tamlil recognises them next time.',
    },
    {
        title: 'Any model',
        text: 'Add your own speech and summary models. Cloud services such as Claude or Groq are used only if you choose them.',
    },
];

export function About() {
    const [currentVersion, setCurrentVersion] = useState<string>('');
    const [updateInfo, setUpdateInfo] = useState<UpdateInfo | null>(null);
    const [isChecking, setIsChecking] = useState(false);
    const [showUpdateDialog, setShowUpdateDialog] = useState(false);

    useEffect(() => {
        // Get current version on mount
        getVersion().then(setCurrentVersion).catch(console.error);
    }, []);

    const openLink = async (url: string) => {
        try {
            await invoke('open_external_url', { url });
        } catch (error) {
            console.error('Failed to open link:', error);
        }
    };

    const handleCheckForUpdates = async () => {
        setIsChecking(true);
        try {
            const info = await updateService.checkForUpdates(true);
            setUpdateInfo(info);
            if (info.available) {
                setShowUpdateDialog(true);
            } else {
                toast.success('You are running the latest version');
            }
        } catch (error: any) {
            console.error('Failed to check for updates:', error);
            toast.error('Failed to check for updates: ' + (error.message || 'Unknown error'));
        } finally {
            setIsChecking(false);
        }
    };

    return (
        <div className="p-4 space-y-4 h-[80vh] overflow-y-auto">
            {/* Compact Header */}
            <div className="text-center">
                <div className="mb-3">
                    <Image
                        src="icon_128x128.png"
                        alt="Tamlil Logo"
                        width={64}
                        height={64}
                        className="mx-auto"
                    />
                </div>
                <h1 className="text-xl font-bold text-gray-900">Tamlil</h1>
                {currentVersion && <span className="text-sm text-gray-500">v{currentVersion}</span>}
                <p className="text-base text-gray-600 mt-1">
                    Record, transcribe and summarize meetings on your own machine.
                </p>
                <div className="mt-3">
                    <Button
                        onClick={handleCheckForUpdates}
                        disabled={isChecking}
                        variant="outline"
                        size="sm"
                        className="text-xs"
                    >
                        {isChecking ? (
                            <>
                                <Loader2 className="h-3 w-3 mr-2 animate-spin" />
                                Checking...
                            </>
                        ) : (
                            <>
                                <CheckCircle2 className="h-3 w-3 mr-2" />
                                Check for Updates
                            </>
                        )}
                    </Button>
                    {updateInfo?.available && (
                        <div className="mt-2 text-xs text-blue-600">
                            Update available: v{updateInfo.version}
                        </div>
                    )}
                </div>
            </div>

            {/* Features */}
            <div className="grid grid-cols-2 gap-2">
                {FEATURES.map(({ title, text }) => (
                    <div key={title} className="bg-gray-50 rounded p-3">
                        <h2 className="font-bold text-sm text-gray-900 mb-1">{title}</h2>
                        <p className="text-xs text-gray-600 leading-relaxed">{text}</p>
                    </div>
                ))}
            </div>

            {/* Links */}
            <div className="flex justify-center gap-2">
                <Button variant="outline" size="sm" className="text-xs" onClick={() => openLink(`${REPOSITORY}/issues`)}>
                    Report a problem
                </Button>
                <Button variant="outline" size="sm" className="text-xs" onClick={() => openLink(REPOSITORY)}>
                    Source code
                </Button>
            </div>

            {/* Footer */}
            <div className="pt-2 border-t border-gray-200 text-center">
                <p className="text-xs text-gray-500">
                    Tamlil by Enpitech, built on{' '}
                    <button onClick={() => openLink(MEETILY)} className="underline hover:text-gray-700">
                        Meetily
                    </button>{' '}
                    by Zackriya Solutions. Open source, MIT License.
                </p>
            </div>

            {/* Update Dialog */}
            <UpdateDialog
                open={showUpdateDialog}
                onOpenChange={setShowUpdateDialog}
                updateInfo={updateInfo}
            />
        </div>

    )
}