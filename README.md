<div align="center">

<img src="docs/tamlil/banner.svg" alt="Tamlil — local-first meeting notes, Hebrew-first" width="100%">

<br>

**Record, transcribe and summarize meetings on your own machine.**
No cloud, no account, no telemetry. Built for Hebrew and mixed Hebrew/English meetings, works in 50+ languages. Speakers are told apart by voice, each with its own avatar.

<br>

<a href="https://github.com/enpitech/Tamlil/releases/download/latest/Tamlil-macos-arm64.dmg"><img src="docs/tamlil/btn-macos.svg" alt="Download for macOS (Apple Silicon, .dmg)" height="64"></a>
&nbsp;
<a href="https://github.com/enpitech/Tamlil/releases/download/latest/Tamlil-windows-x64-setup.exe"><img src="docs/tamlil/btn-windows.svg" alt="Download for Windows (x64 setup .exe)" height="64"></a>
&nbsp;
<a href="https://github.com/enpitech/Tamlil/releases/download/latest/Tamlil-linux-x64.AppImage"><img src="docs/tamlil/btn-linux.svg" alt="Download for Linux (x64 AppImage)" height="64"></a>

<a href="https://github.com/enpitech/Tamlil/releases/tag/latest"><img src="docs/tamlil/btn-all.svg" alt="All downloads" height="64"></a>

<sub>Latest build from <code>main</code>, refreshed by CI on every push. Also available: <a href="https://github.com/enpitech/Tamlil/releases/download/latest/Tamlil-windows-x64.msi">Windows .msi</a> · <a href="https://github.com/enpitech/Tamlil/releases/download/latest/Tamlil-linux-x64.deb">Linux .deb</a> · <a href="https://github.com/enpitech/Tamlil/releases">versioned releases</a></sub>

<br><br>

[![CI](https://github.com/enpitech/Tamlil/actions/workflows/ci.yml/badge.svg)](https://github.com/enpitech/Tamlil/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-0d9488.svg)](LICENSE.md)
[![Fork of Meetily](https://img.shields.io/badge/fork%20of-Meetily-6366f1.svg)](https://github.com/Zackriya-Solutions/meeting-minutes)

</div>

<br>

<p align="center">
  <img src="docs/tamlil/app-mockup.svg" alt="Tamlil: meetings sidebar, live transcript with Hebrew and English lines, and a summary written in Hebrew" width="100%">
</p>

<br>

## Features

- **Three ways to start a meeting**: *Transcribe* (live transcript only, nothing saved but the text), *Record audio* (audio file plus transcript) and *Record video* (a display or a single window plus audio and transcript). Pause and resume at any time.
- **Hebrew first, 50+ languages**: out of the box Hebrew runs on [ivrit.ai](https://www.ivrit.ai/)'s streaming model (69 MB, real-time on a laptop CPU), English on NVIDIA Parakeet, and the ivrit.ai whisper models are a click away when accuracy matters more than speed. Switch the language or the model from the recording bar.
- **Double pass**: the live transcript is written from short clips so it keeps up; in the background, once the speakers pause after a few minutes of talk, that section is transcribed again with whole sentences by the same model and the better text replaces the live lines. The last section is refined when you stop. On by default, Settings → Transcription.
- **Language routing**: map each language to its own transcription and summary models in Settings → Language. On *Auto Detect* the language is identified from the first seconds of speech and the right models take over for the rest of the meeting.
- **Two streams, not one mix**: your microphone and the other side of the call are detected and transcribed separately, so overlapping speech no longer garbles both, and remote voices that your microphone picks up from the loudspeakers are recognised as echo and not transcribed twice. The recording itself stays one mixed file.
- **Speakers told apart by voice**: every voice gets a stable label and a drawn avatar, during the recording and in the saved meeting. Name a speaker once and Tamlil recognises the voice in later meetings; mark your own voice so you are always "You". Works for imported and re-transcribed files too.
- **Summaries in the meeting's language**: Hebrew meetings get Hebrew summaries, with no English in between. Gemma 4 is the default (12B on 16 GB machines, E4B on 8 GB); DictaLM 3.0 and 2.0 are built-in Hebrew alternatives, and Ollama, Claude, Groq or OpenRouter can be used instead.
- **Import audio and video**: drop in a WAV, MP3, M4A, FLAC, OGG or WMA, or a video (MP4, MOV, MKV, WebM, AVI and more; only the audio track is used) and get a transcribed meeting with speakers.
- **Screen recording that fits on disk**: record a whole display or just the meeting window on macOS, Windows and Linux (X11); hardware HEVC or H.264 encoding where the machine has it (VideoToolbox, NVENC, AMF, Quick Sync), picture size at full, half or quarter scale, frame rate and quality presets with a storage estimate, and the cursor on or off. Pauses are cut out and the video is muxed with the meeting audio into one file next to the transcript.
- **Any model you like**: add any whisper.cpp `.bin` or GGUF model from a URL or a file; experimental Hebrew variants are listed and marked as such.
- **Yours, on your machine**: no cloud, no account, no telemetry. Settings → Preferences shows everything the app stores and can reset it or uninstall completely.
- **Keeps itself current**: the app checks the latest build at startup and installs it on request; every push to `main` becomes an update.

## Screenshots

<table>
  <tr>
    <td width="50%"><img src="docs/tamlil/screenshots/home-recording.png" alt="Live Hebrew and English transcript with a speaker avatar and name on every line"></td>
    <td width="50%"><img src="docs/tamlil/screenshots/home-video-picker.png" alt="The three start buttons and the picker listing displays and application windows to record"></td>
  </tr>
  <tr>
    <td align="center"><sub>Live transcript: every voice gets an avatar and a name</sub></td>
    <td align="center"><sub>Transcribe, record audio, or record a display or a single window</sub></td>
  </tr>
  <tr>
    <td><img src="docs/tamlil/screenshots/meeting-details.png" alt="A saved meeting: transcript with speakers on the left, a summary written in Hebrew on the right"></td>
    <td><img src="docs/tamlil/screenshots/settings-language.png" alt="Settings, Language tab: Hebrew routed to the ivrit.ai streaming model and Gemma 4, English to Parakeet"></td>
  </tr>
  <tr>
    <td align="center"><sub>A saved meeting with its summary, written in Hebrew</sub></td>
    <td align="center"><sub>Settings → Language: the models each language uses</sub></td>
  </tr>
  <tr>
    <td><img src="docs/tamlil/screenshots/settings-video.png" alt="Settings, Recordings tab: codec, picture size, frame rate, quality and cursor options with a storage estimate"></td>
    <td><img src="docs/tamlil/screenshots/settings-speakers.png" alt="Settings, Transcription tab: speaker identification with two remembered voices, one marked as me"></td>
  </tr>
  <tr>
    <td align="center"><sub>Video recording: codec, size, frame rate, quality, storage estimate</sub></td>
    <td align="center"><sub>Remembered voices, and which one is you</sub></td>
  </tr>
</table>

<sub>Rendered from the app's own UI by <code>frontend/scripts/readme-screenshots.mjs</code> with sample meeting content.</sub>

## How language routing works

<p align="center">
  <img src="docs/tamlil/routing.svg" alt="Diagram: meeting audio goes through language identification; Hebrew is routed to the ivrit.ai model and a Hebrew summary, English to the default models, other languages to the global settings" width="100%">
</p>

In **Settings → Language** map each language to its transcription and summary models. On *Auto Detect*, Tamlil identifies the language from the first seconds of speech and switches models for the rest of the meeting; routed languages get summaries written directly in that language. Any whisper.cpp `.bin` or GGUF model can be added from a URL or a file.

- **Platforms**: macOS on Apple Silicon (primary), Windows x64, Linux x64 (experimental). Unsigned builds: on macOS right-click → Open on first launch.
- **Build from source**: `cd frontend && pnpm install && ./clean_run.sh`. Details and architecture in [docs/UPSTREAM_README.md](docs/UPSTREAM_README.md).
- **CI and releases**: every push tests, bundles and refreshes the `latest` pre-release; signed versioned releases are manual. See [docs/RELEASING.md](docs/RELEASING.md).
- **Reset or uninstall**: Settings → Preferences → *Storage, reset and uninstall* shows everything stored on the machine and can reset it (keeping the models or not) or uninstall the app completely. If the app is already gone, run `scripts/uninstall-macos.sh`, `scripts/uninstall-windows.ps1` or `scripts/uninstall-linux.sh` (`--keep-models` keeps the downloaded models).
- **Upstream**: fork of [Meetily](https://github.com/Zackriya-Solutions/meeting-minutes) (MIT). Fork code lives in `model_registry/`, `language_routing/`, `speaker_id/`, `video_recording/`, `parakeet_engine/zipformer.rs` and `maintenance.rs`; sync with `git fetch upstream main && git rebase upstream/main`.

## Credits

Tamlil is built on [Meetily](https://github.com/Zackriya-Solutions/meeting-minutes) by [Zackriya Solutions](https://www.zackriya.com/) and its [contributors](https://github.com/Zackriya-Solutions/meeting-minutes/graphs/contributors), released under the MIT License (see [LICENSE.md](LICENSE.md)). Meetily in turn borrows from [whisper.cpp](https://github.com/ggerganov/whisper.cpp), [Screenpipe](https://github.com/mediar-ai/screenpipe) and [transcribe-rs](https://crates.io/crates/transcribe-rs), and uses NVIDIA's Parakeet model in the [ONNX conversion by istupakov](https://huggingface.co/istupakov/parakeet-tdt-0.6b-v3-onnx). Hebrew models come from [ivrit.ai](https://www.ivrit.ai/); speaker embeddings from [WeSpeaker](https://github.com/wenet-e2e/wespeaker). The original README is kept at [docs/UPSTREAM_README.md](docs/UPSTREAM_README.md).

<a href="https://github.com/enpitech/Tamlil/graphs/contributors"><img src="https://contrib.rocks/image?repo=enpitech/Tamlil" alt="Contributors to Tamlil and Meetily" /></a>
