//! Screen capture through the bundled ffmpeg: one process per segment (a pause
//! ends a segment, a resume starts the next), hardware encoding where the
//! platform offers it, and at the end the segments are joined and muxed with
//! the meeting's audio into `recording.mp4`.

use anyhow::{anyhow, Context, Result};
use log::{info, warn};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use super::settings::VideoSettings;

/// A screen that can be recorded.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct VideoSource {
    /// Capture-device id understood by the platform input (avfoundation index on macOS).
    pub id: String,
    pub name: String,
}

/// Test input (`TAMLIL_VIDEO_TEST_SOURCE=lavfi`): a synthetic picture, so the
/// recorder can run where there is no screen.
fn test_source() -> Option<String> {
    std::env::var("TAMLIL_VIDEO_TEST_SOURCE").ok().filter(|v| !v.is_empty())
}

/// Screen recording is offered on macOS; other platforms come later.
pub fn supported() -> bool {
    cfg!(target_os = "macos") || test_source().is_some()
}

fn ffmpeg_path() -> Result<PathBuf> {
    crate::audio::ffmpeg::find_ffmpeg_path().ok_or_else(|| anyhow!("ffmpeg is not available"))
}

/// Screens offered by the platform capture device.
pub fn list_sources() -> Result<Vec<VideoSource>> {
    if test_source().is_some() {
        return Ok(vec![VideoSource { id: "test".to_string(), name: "Test pattern".to_string() }]);
    }
    if cfg!(target_os = "macos") {
        let ffmpeg = ffmpeg_path()?;
        let output = Command::new(&ffmpeg)
            .args(["-hide_banner", "-f", "avfoundation", "-list_devices", "true", "-i", ""])
            .stdin(Stdio::null())
            .output()
            .context("listing avfoundation devices")?;
        // The listing goes to stderr and exits non-zero by design.
        let text = String::from_utf8_lossy(&output.stderr);
        return Ok(parse_avfoundation_screens(&text));
    }
    Ok(Vec::new())
}

/// `[AVFoundation indev @ 0x...] [2] Capture screen 0` → id "2", name "Display 1".
fn parse_avfoundation_screens(listing: &str) -> Vec<VideoSource> {
    let mut sources = Vec::new();
    let mut in_video = false;
    for line in listing.lines() {
        if line.contains("AVFoundation video devices") {
            in_video = true;
            continue;
        }
        if line.contains("AVFoundation audio devices") {
            break;
        }
        if !in_video {
            continue;
        }
        let Some(open) = line.find("] [") else { continue };
        let rest = &line[open + 3..];
        let Some(close) = rest.find(']') else { continue };
        let id = rest[..close].trim();
        let name = rest[close + 1..].trim();
        if !id.chars().all(|c| c.is_ascii_digit()) || !name.starts_with("Capture screen") {
            continue;
        }
        let n: usize = name.trim_start_matches("Capture screen").trim().parse().unwrap_or(sources.len());
        sources.push(VideoSource { id: id.to_string(), name: format!("Display {}", n + 1) });
    }
    sources
}

fn scale_factor(settings: &VideoSettings) -> Option<f32> {
    match settings.scale.as_str() {
        "half" => Some(0.5),
        "quarter" => Some(0.25),
        _ => None,
    }
}

/// Target bitrate in kbit/s: the quality picks the full-size rate, a smaller
/// picture needs proportionally less.
pub fn bitrate_kbps(settings: &VideoSettings) -> u32 {
    let full: f32 = match settings.quality.as_str() {
        "low" => 1500.0,
        "high" => 6000.0,
        _ => 3000.0,
    };
    let area = scale_factor(settings).map(|f| f * f).unwrap_or(1.0).max(0.1);
    ((full * area).round() as u32).max(300)
}

fn input_args(source: &str, settings: &VideoSettings) -> Vec<String> {
    let fps = settings.fps.clamp(1, 60).to_string();
    if test_source().is_some() {
        return vec![
            "-re".into(),
            "-f".into(), "lavfi".into(),
            "-i".into(), format!("testsrc2=size=1280x720:rate={}", fps),
        ];
    }
    if cfg!(target_os = "macos") {
        return vec![
            "-f".into(), "avfoundation".into(),
            "-capture_cursor".into(), if settings.capture_cursor { "1".into() } else { "0".into() },
            "-framerate".into(), fps,
            "-i".into(), format!("{}:none", source),
        ];
    }
    if cfg!(target_os = "windows") {
        return vec![
            "-f".into(), "gdigrab".into(),
            "-framerate".into(), fps,
            "-draw_mouse".into(), if settings.capture_cursor { "1".into() } else { "0".into() },
            "-i".into(), "desktop".into(),
        ];
    }
    vec![
        "-f".into(), "x11grab".into(),
        "-framerate".into(), fps,
        "-draw_mouse".into(), if settings.capture_cursor { "1".into() } else { "0".into() },
        "-i".into(), std::env::var("DISPLAY").unwrap_or_else(|_| ":0.0".into()),
    ]
}

fn encoder_args(settings: &VideoSettings) -> Vec<String> {
    let mut args: Vec<String> = Vec::new();
    let mut filters: Vec<String> = Vec::new();
    if let Some(f) = scale_factor(settings) {
        // Even dimensions, as every encoder wants
        filters.push(format!("scale=trunc(iw*{f}/2)*2:trunc(ih*{f}/2)*2"));
    }
    if !filters.is_empty() {
        args.push("-vf".into());
        args.push(filters.join(","));
    }
    let kbps = bitrate_kbps(settings);
    let hardware = cfg!(target_os = "macos") && test_source().is_none();
    let codec = match settings.codec.as_str() {
        "h264" => "h264",
        "hevc" => "hevc",
        _ if hardware => "hevc",
        _ => "h264",
    };
    args.push("-pix_fmt".into());
    args.push("yuv420p".into());
    args.push("-c:v".into());
    match (codec, hardware) {
        ("hevc", true) => {
            args.push("hevc_videotoolbox".into());
            args.extend(["-allow_sw".into(), "1".into(), "-tag:v".into(), "hvc1".into()]);
        }
        ("h264", true) => {
            args.push("h264_videotoolbox".into());
            args.extend(["-allow_sw".into(), "1".into()]);
        }
        ("hevc", false) => {
            args.push("libx265".into());
            args.extend(["-preset".into(), "ultrafast".into(), "-tag:v".into(), "hvc1".into()]);
        }
        _ => {
            args.push("libx264".into());
            args.extend(["-preset".into(), "ultrafast".into(), "-tune".into(), "zerolatency".into()]);
        }
    }
    args.extend([
        "-b:v".into(), format!("{}k", kbps),
        "-maxrate".into(), format!("{}k", kbps * 3 / 2),
        "-bufsize".into(), format!("{}k", kbps * 2),
        "-g".into(), (settings.fps.clamp(1, 60) * 2).to_string(),
        // A crash mid-recording must still leave a playable file
        "-movflags".into(), "+frag_keyframe+empty_moov+default_base_moof".into(),
        "-an".into(),
    ]);
    args
}

/// A running screen recording: segments on disk plus the live ffmpeg process.
pub struct ScreenRecorder {
    ffmpeg: PathBuf,
    meeting_folder: PathBuf,
    work_dir: PathBuf,
    source: String,
    settings: VideoSettings,
    segments: Vec<PathBuf>,
    child: Option<Child>,
    /// First failure seen; reported once at the end so the audio side is never disturbed.
    pub failure: Option<String>,
}

impl ScreenRecorder {
    pub fn start(meeting_folder: &Path, source: &str, settings: VideoSettings) -> Result<Self> {
        let ffmpeg = ffmpeg_path()?;
        let work_dir = meeting_folder.join("video");
        std::fs::create_dir_all(&work_dir).context("creating the video folder")?;
        let mut recorder = Self {
            ffmpeg,
            meeting_folder: meeting_folder.to_path_buf(),
            work_dir,
            source: source.to_string(),
            settings,
            segments: Vec::new(),
            child: None,
            failure: None,
        };
        recorder.start_segment()?;
        Ok(recorder)
    }

    pub fn is_capturing(&self) -> bool {
        self.child.is_some()
    }

    fn start_segment(&mut self) -> Result<()> {
        let path = self.work_dir.join(format!("segment-{:03}.mp4", self.segments.len() + 1));
        // No `-nostdin`: the segment is ended with 'q' on stdin so ffmpeg writes the trailer
        let mut cmd = Command::new(&self.ffmpeg);
        cmd.args(["-hide_banner", "-loglevel", "error", "-y"]);
        cmd.args(input_args(&self.source, &self.settings));
        cmd.args(encoder_args(&self.settings));
        cmd.arg(&path);
        cmd.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped());
        info!("🎥 Starting screen capture segment {} → {}", self.segments.len() + 1, path.display());
        let mut child = cmd.spawn().context("starting ffmpeg for screen capture")?;
        // An input that cannot be opened (no permission, bad device) fails within a moment
        std::thread::sleep(Duration::from_millis(700));
        if let Ok(Some(status)) = child.try_wait() {
            let stderr = child.stderr.take().map(read_all).unwrap_or_default();
            return Err(anyhow!("screen capture did not start ({}): {}", status, stderr.trim()));
        }
        self.segments.push(path);
        self.child = Some(child);
        Ok(())
    }

    /// End the running segment gracefully (ffmpeg writes the file trailer).
    pub fn stop_segment(&mut self) {
        let Some(mut child) = self.child.take() else { return };
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(b"q\n");
            let _ = stdin.flush();
        }
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    if !status.success() {
                        let stderr = child.stderr.take().map(read_all).unwrap_or_default();
                        let message = format!("screen capture ended with {}: {}", status, stderr.trim());
                        warn!("{}", message);
                        self.failure.get_or_insert(message);
                    }
                    return;
                }
                Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
                Ok(None) => {
                    warn!("ffmpeg did not finish the segment in time; killing it");
                    let _ = child.kill();
                    let _ = child.wait();
                    return;
                }
                Err(e) => {
                    warn!("waiting for ffmpeg failed: {}", e);
                    return;
                }
            }
        }
    }

    pub fn pause(&mut self) {
        self.stop_segment();
    }

    pub fn resume(&mut self) -> Result<()> {
        if self.child.is_none() {
            self.start_segment()?;
        }
        Ok(())
    }

    /// Join the segments and mux them with the meeting audio into
    /// `recording.mp4` next to it. Returns the final file.
    pub fn finish(mut self, audio: Option<&Path>) -> Result<PathBuf> {
        self.stop_segment();
        let segments: Vec<PathBuf> = self.segments.iter().filter(|p| std::fs::metadata(p).map(|m| m.len() > 0).unwrap_or(false)).cloned().collect();
        if segments.is_empty() {
            return Err(anyhow!(
                "no video was captured{}",
                self.failure.as_deref().map(|f| format!(": {}", f)).unwrap_or_default()
            ));
        }
        let video_only = if segments.len() == 1 {
            segments[0].clone()
        } else {
            let list = self.work_dir.join("segments.txt");
            let body: String = segments
                .iter()
                .map(|p| format!("file '{}'\n", p.display().to_string().replace('\'', "'\\''")))
                .collect();
            std::fs::write(&list, body)?;
            let joined = self.work_dir.join("joined.mp4");
            run_ffmpeg(&self.ffmpeg, &["-f", "concat", "-safe", "0", "-i", &list.to_string_lossy(), "-c", "copy", &joined.to_string_lossy()])?;
            joined
        };
        let final_path = self.meeting_folder.join("recording.mp4");
        let video_arg = video_only.to_string_lossy().to_string();
        let final_arg = final_path.to_string_lossy().to_string();
        match audio.filter(|a| a.exists()) {
            Some(audio) => {
                let audio_arg = audio.to_string_lossy().to_string();
                run_ffmpeg(&self.ffmpeg, &[
                    "-i", &video_arg, "-i", &audio_arg,
                    "-map", "0:v:0", "-map", "1:a:0", "-c", "copy",
                    "-movflags", "+faststart", &final_arg,
                ])?;
            }
            None => {
                run_ffmpeg(&self.ffmpeg, &["-i", &video_arg, "-c", "copy", "-movflags", "+faststart", &final_arg])?;
            }
        }
        let _ = std::fs::remove_dir_all(&self.work_dir);
        info!("🎬 Screen recording saved: {}", final_path.display());
        Ok(final_path)
    }
}

impl Drop for ScreenRecorder {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn read_all(mut stream: std::process::ChildStderr) -> String {
    use std::io::Read;
    let mut s = String::new();
    let _ = stream.read_to_string(&mut s);
    s
}

fn run_ffmpeg(ffmpeg: &Path, args: &[&str]) -> Result<()> {
    let output = Command::new(ffmpeg)
        .args(["-hide_banner", "-nostdin", "-loglevel", "error", "-y"])
        .args(args)
        .stdin(Stdio::null())
        .output()
        .context("running ffmpeg")?;
    if !output.status.success() {
        return Err(anyhow!("ffmpeg {}: {}", output.status, String::from_utf8_lossy(&output.stderr).trim()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_avfoundation_screens() {
        let listing = "\
[AVFoundation indev @ 0x1] AVFoundation video devices:
[AVFoundation indev @ 0x1] [0] FaceTime HD Camera
[AVFoundation indev @ 0x1] [1] Capture screen 0
[AVFoundation indev @ 0x1] [2] Capture screen 1
[AVFoundation indev @ 0x1] AVFoundation audio devices:
[AVFoundation indev @ 0x1] [0] MacBook Pro Microphone
";
        let sources = parse_avfoundation_screens(listing);
        assert_eq!(
            sources,
            vec![
                VideoSource { id: "1".into(), name: "Display 1".into() },
                VideoSource { id: "2".into(), name: "Display 2".into() },
            ]
        );
    }

    #[test]
    fn bitrate_follows_quality_and_scale() {
        let mut s = VideoSettings::default(); // medium quality, half size
        assert_eq!(bitrate_kbps(&s), 750);
        s.scale = "full".into();
        assert_eq!(bitrate_kbps(&s), 3000);
        s.quality = "high".into();
        s.scale = "half".into();
        assert_eq!(bitrate_kbps(&s), 1500);
        s.quality = "low".into();
        s.scale = "quarter".into();
        assert_eq!(bitrate_kbps(&s), 300);
    }

    #[test]
    fn software_encoder_args_are_well_formed() {
        let mut s = VideoSettings::default();
        s.scale = "half".into();
        let args = encoder_args(&s);
        assert!(args.windows(2).any(|w| w[0] == "-vf" && w[1].starts_with("scale=")));
        assert!(args.contains(&"-an".to_string()));
        assert!(args.windows(2).any(|w| w[0] == "-b:v" && w[1] == "750k"));
    }

    /// Full lifecycle on a synthetic source: start, pause, resume, stop, join,
    /// mux with a generated audio track. Needs ffmpeg with lavfi and libx264.
    #[test]
    fn records_pauses_and_muxes() {
        let Some(ffmpeg) = crate::audio::ffmpeg::find_ffmpeg_path() else {
            eprintln!("ffmpeg not found; skipping");
            return;
        };
        let has = |what: &str, name: &str| {
            Command::new(&ffmpeg).args(["-hide_banner", what]).output().map(|o| String::from_utf8_lossy(&o.stdout).contains(name)).unwrap_or(false)
        };
        if !has("-demuxers", "lavfi") || !has("-encoders", "libx264") {
            eprintln!("ffmpeg lacks lavfi or libx264; skipping");
            return;
        }
        std::env::set_var("TAMLIL_VIDEO_TEST_SOURCE", "lavfi");
        let dir = tempfile::tempdir().unwrap();
        let audio = dir.path().join("audio.mp4");
        run_ffmpeg(&ffmpeg, &["-f", "lavfi", "-i", "sine=frequency=440:duration=4", "-c:a", "aac", &audio.to_string_lossy()]).unwrap();

        let mut settings = VideoSettings::default();
        settings.fps = 10;
        settings.scale = "half".into();
        let mut rec = ScreenRecorder::start(dir.path(), "test", settings).expect("start");
        assert!(rec.is_capturing());
        std::thread::sleep(Duration::from_millis(1500));
        rec.pause();
        assert!(!rec.is_capturing());
        rec.resume().expect("resume");
        std::thread::sleep(Duration::from_millis(1500));
        let out = rec.finish(Some(&audio)).expect("finish");
        std::env::remove_var("TAMLIL_VIDEO_TEST_SOURCE");

        assert!(out.exists());
        assert!(!dir.path().join("video").exists(), "work folder is removed");
        let probe = Command::new(&ffmpeg).args(["-hide_banner", "-i", &out.to_string_lossy()]).output().unwrap();
        let info = String::from_utf8_lossy(&probe.stderr);
        assert!(info.contains("Video: h264"), "{}", info);
        assert!(info.contains("Audio: aac"), "{}", info);
        assert!(info.contains("640x360"), "half of 1280x720 expected: {}", info);
    }
}
