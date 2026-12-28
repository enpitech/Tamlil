//! Screen capture: one capture process per segment (a pause ends a segment, a
//! resume starts the next), hardware encoding where the platform offers it,
//! and at the end the segments are joined and muxed with the meeting's audio
//! into `recording.mp4`.
//!
//! Capture programs:
//! * macOS: the bundled `tamlil-capture` helper (ScreenCaptureKit, see
//!   `capture/tamlil-capture.swift`) records a display or a single window;
//!   the bundled ffmpeg (avfoundation, displays only) is the fallback.
//! * Windows: ffmpeg with Desktop Duplication (`ddagrab`) for displays and
//!   GDI (`gdigrab`) for single windows; NVENC, AMF or Quick Sync when the
//!   machine has them, x264 otherwise (`windows.rs`).
//! * Linux: ffmpeg `x11grab` of a RandR monitor or an X window, x264 (`x11.rs`).
//!
//! The first segment tries the input/encoder combinations in order until one
//! survives its first moment; the winner is remembered for the rest of the
//! process.

use anyhow::{anyhow, Context, Result};
use log::{info, warn};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::settings::VideoSettings;

/// A screen or window that can be recorded.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct VideoSource {
    /// `display:…` / `window:…` in the platform's own encoding, or the
    /// avfoundation device index for ffmpeg on macOS.
    pub id: String,
    pub name: String,
    /// "display" or "window".
    pub kind: String,
    /// Owning application, for windows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
}

impl VideoSource {
    pub(crate) fn display(id: impl Into<String>, name: impl Into<String>) -> Self {
        Self { id: id.into(), name: name.into(), kind: "display".into(), app: None }
    }
}

/// Listing printed by `tamlil-capture list`.
#[derive(Debug, Deserialize)]
struct HelperListing {
    #[serde(default)]
    displays: Vec<HelperDisplay>,
    #[serde(default)]
    windows: Vec<HelperWindow>,
}

#[derive(Debug, Deserialize)]
struct HelperDisplay {
    id: String,
    name: String,
    #[serde(default)]
    width: u32,
    #[serde(default)]
    height: u32,
    #[serde(default)]
    main: bool,
}

#[derive(Debug, Deserialize)]
struct HelperWindow {
    id: String,
    #[serde(default)]
    app: String,
    #[serde(default)]
    title: String,
}

/// Test input (`TAMLIL_VIDEO_TEST_SOURCE=lavfi`): a synthetic picture, so the
/// recorder can run where there is no screen.
fn test_source() -> Option<String> {
    std::env::var("TAMLIL_VIDEO_TEST_SOURCE").ok().filter(|v| !v.is_empty())
}

/// Why screen recording is not possible here, if it is not.
pub fn support_reason() -> Result<(), String> {
    if test_source().is_some() || cfg!(target_os = "macos") || cfg!(target_os = "windows") {
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    {
        if super::x11::display_name().is_some() {
            return Ok(());
        }
        return Err("Screen recording needs an X11 display (DISPLAY is not set). On Wayland, log in to an X11 session; only XWayland windows can be captured otherwise.".to_string());
    }
    #[allow(unreachable_code)]
    Err("Screen recording is not available on this platform".to_string())
}

pub fn supported() -> bool {
    support_reason().is_ok()
}

fn ffmpeg_path() -> Result<PathBuf> {
    crate::audio::ffmpeg::find_ffmpeg_path().ok_or_else(|| anyhow!("ffmpeg is not available"))
}

/// The ScreenCaptureKit helper next to the app binary (macOS), or the path in
/// `TAMLIL_CAPTURE_HELPER` for development.
fn capture_helper_path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("TAMLIL_CAPTURE_HELPER").map(PathBuf::from).filter(|p| p.is_file()) {
        return Some(p);
    }
    if !cfg!(target_os = "macos") {
        return None;
    }
    let exe = std::env::current_exe().ok()?;
    let candidate = exe.parent()?.join("tamlil-capture");
    candidate.is_file().then_some(candidate)
}

fn helper_sources(helper: &Path) -> Result<Vec<VideoSource>> {
    let output = Command::new(helper).arg("list").stdin(Stdio::null()).output().context("running the capture helper")?;
    if !output.status.success() {
        return Err(anyhow!("capture helper {}: {}", output.status, String::from_utf8_lossy(&output.stderr).trim()));
    }
    let listing: HelperListing = serde_json::from_slice(&output.stdout).context("reading the capture helper listing")?;
    Ok(parse_helper_listing(listing))
}

fn parse_helper_listing(listing: HelperListing) -> Vec<VideoSource> {
    let mut sources: Vec<VideoSource> = Vec::new();
    let several = listing.displays.len() > 1;
    for d in listing.displays {
        let mut name = d.name;
        if several && d.width > 0 && d.height > 0 {
            name = format!("{} ({}×{})", name, d.width, d.height);
        }
        if several && d.main {
            name.push_str(" · main");
        }
        sources.push(VideoSource::display(d.id, name));
    }
    for w in listing.windows {
        let name = if w.title.is_empty() { w.app.clone() } else { w.title };
        sources.push(VideoSource { id: w.id, name, kind: "window".into(), app: Some(w.app).filter(|a| !a.is_empty()) });
    }
    sources
}

/// Displays and windows that can be recorded.
pub fn list_sources() -> Result<Vec<VideoSource>> {
    if test_source().is_some() {
        return Ok(vec![VideoSource::display("test", "Test pattern")]);
    }
    if let Some(helper) = capture_helper_path() {
        match helper_sources(&helper) {
            Ok(sources) if !sources.is_empty() => return Ok(sources),
            Ok(_) => warn!("The capture helper listed nothing; falling back to ffmpeg"),
            Err(e) => warn!("Capture helper listing failed ({}); falling back to ffmpeg", e),
        }
    }
    #[cfg(target_os = "windows")]
    {
        return super::windows::sources();
    }
    #[cfg(target_os = "linux")]
    {
        return super::x11::sources();
    }
    #[allow(unreachable_code)]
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
        sources.push(VideoSource::display(id, format!("Display {}", n + 1)));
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

fn fps(settings: &VideoSettings) -> u32 {
    settings.fps.clamp(1, 60)
}

/// Ways to open the source with ffmpeg, best first: (label, input args).
fn input_candidates(source: &str, settings: &VideoSettings) -> Result<Vec<(String, Vec<String>)>> {
    let fps = fps(settings);
    if test_source().is_some() {
        return Ok(vec![(
            "lavfi".into(),
            vec!["-re".into(), "-f".into(), "lavfi".into(), "-i".into(), format!("testsrc2=size=1280x720:rate={}", fps)],
        )]);
    }
    #[cfg(target_os = "windows")]
    {
        return super::windows::input_candidates(source, fps, settings.capture_cursor);
    }
    #[cfg(target_os = "linux")]
    {
        return Ok(vec![("x11grab".into(), super::x11::input_args(source, fps, settings.capture_cursor)?)]);
    }
    #[allow(unreachable_code)]
    Ok(vec![(
        "avfoundation".into(),
        vec![
            "-f".into(), "avfoundation".into(),
            "-capture_cursor".into(), if settings.capture_cursor { "1".into() } else { "0".into() },
            "-framerate".into(), fps.to_string(),
            "-i".into(), format!("{}:none", source),
        ],
    )])
}

/// Video encoders to try, best first: (encoder, pixel format).
fn encoder_candidates(settings: &VideoSettings) -> Vec<(&'static str, &'static str)> {
    let codec = settings.codec.as_str();
    if test_source().is_some() {
        return vec![(if codec == "hevc" { "libx265" } else { "libx264" }, "yuv420p")];
    }
    if cfg!(target_os = "macos") {
        return match codec {
            "h264" => vec![("h264_videotoolbox", "yuv420p"), ("libx264", "yuv420p")],
            _ => vec![("hevc_videotoolbox", "yuv420p"), ("h264_videotoolbox", "yuv420p"), ("libx264", "yuv420p")],
        };
    }
    if cfg!(target_os = "windows") {
        let hevc = [("hevc_nvenc", "yuv420p"), ("hevc_amf", "yuv420p"), ("hevc_qsv", "nv12")];
        let h264 = [("h264_nvenc", "yuv420p"), ("h264_amf", "yuv420p"), ("h264_qsv", "nv12")];
        return match codec {
            "hevc" => hevc.iter().chain([("libx265", "yuv420p")].iter()).copied().collect(),
            "h264" => h264.iter().chain([("libx264", "yuv420p")].iter()).copied().collect(),
            // Hardware HEVC is the small file; software HEVC is too slow for live capture
            _ => hevc.iter().chain(h264.iter()).chain([("libx264", "yuv420p")].iter()).copied().collect(),
        };
    }
    match codec {
        "hevc" => vec![("libx265", "yuv420p")],
        _ => vec![("libx264", "yuv420p")],
    }
}

/// Filter and encoder arguments for one encoder.
fn encoder_args(settings: &VideoSettings, encoder: &str, pix_fmt: &str) -> Vec<String> {
    let mut args: Vec<String> = Vec::new();
    // Even dimensions, as every encoder wants; smaller when asked
    let f = scale_factor(settings).unwrap_or(1.0);
    args.push("-vf".into());
    args.push(format!("scale=trunc(iw*{f}/2)*2:trunc(ih*{f}/2)*2"));
    let kbps = bitrate_kbps(settings);
    args.extend(["-pix_fmt".into(), pix_fmt.into(), "-c:v".into(), encoder.into()]);
    match encoder {
        "hevc_videotoolbox" => args.extend(["-allow_sw".into(), "1".into(), "-tag:v".into(), "hvc1".into()]),
        "h264_videotoolbox" => args.extend(["-allow_sw".into(), "1".into()]),
        "libx265" => args.extend(["-preset".into(), "ultrafast".into(), "-tag:v".into(), "hvc1".into()]),
        "libx264" => args.extend(["-preset".into(), "ultrafast".into(), "-tune".into(), "zerolatency".into()]),
        e if e.starts_with("hevc_") => args.extend(["-tag:v".into(), "hvc1".into()]),
        _ => {}
    }
    args.extend([
        "-b:v".into(), format!("{}k", kbps),
        "-maxrate".into(), format!("{}k", kbps * 3 / 2),
        "-bufsize".into(), format!("{}k", kbps * 2),
        "-g".into(), (fps(settings) * 2).to_string(),
        // A crash mid-recording must still leave a playable file
        "-movflags".into(), "+frag_keyframe+empty_moov+default_base_moof".into(),
        "-an".into(),
    ]);
    args
}

/// One way to run ffmpeg for a segment.
#[derive(Debug, Clone)]
struct Attempt {
    label: String,
    input: Vec<String>,
    encoder: Vec<String>,
}

/// The attempt that worked last time, tried first from then on.
static PREFERRED: Mutex<Option<String>> = Mutex::new(None);

fn attempts(source: &str, settings: &VideoSettings) -> Result<Vec<Attempt>> {
    let mut list = Vec::new();
    for (input_label, input) in input_candidates(source, settings)? {
        for (encoder, pix_fmt) in encoder_candidates(settings) {
            list.push(Attempt {
                label: format!("{}/{}", input_label, encoder),
                input: input.clone(),
                encoder: encoder_args(settings, encoder, pix_fmt),
            });
        }
    }
    if let Some(preferred) = PREFERRED.lock().ok().and_then(|p| p.clone()) {
        if let Some(pos) = list.iter().position(|a| a.label == preferred) {
            let a = list.remove(pos);
            list.insert(0, a);
        }
    }
    Ok(list)
}

/// Arguments for `tamlil-capture record` (everything but `--source`/`--output`).
fn helper_args(settings: &VideoSettings) -> Vec<String> {
    let codec = match settings.codec.as_str() {
        "h264" => "h264",
        _ => "hevc",
    };
    vec![
        "--codec".into(), codec.into(),
        "--scale".into(), scale_factor(settings).unwrap_or(1.0).to_string(),
        "--fps".into(), fps(settings).to_string(),
        "--bitrate".into(), bitrate_kbps(settings).to_string(),
        "--cursor".into(), if settings.capture_cursor { "1".into() } else { "0".into() },
    ]
}

/// Which program captures the picture.
#[derive(Debug, Clone)]
enum Backend {
    /// `tamlil-capture` (ScreenCaptureKit): displays and windows.
    Helper(PathBuf),
    /// ffmpeg with the platform screen input.
    Ffmpeg,
}

/// A running screen recording: segments on disk plus the live capture process.
pub struct ScreenRecorder {
    ffmpeg: PathBuf,
    backend: Backend,
    meeting_folder: PathBuf,
    work_dir: PathBuf,
    source: String,
    settings: VideoSettings,
    segments: Vec<PathBuf>,
    child: Option<Child>,
    /// First failure seen; reported once at the end so the audio side is never disturbed.
    pub failure: Option<String>,
}

fn hide_console(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let _ = cmd;
}

/// A capture process that exited during its first moment, with what it said.
#[derive(Debug)]
struct StartFailure {
    what: String,
    status: String,
    stderr: String,
}

impl std::fmt::Display for StartFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} did not start ({}): {}", self.what, self.status, self.stderr.trim())
    }
}

impl std::error::Error for StartFailure {}

/// Whether ffmpeg's complaint is about the screen input (so no encoder will help)
/// rather than about the encoder it was paired with.
fn input_is_dead(stderr: &str, input_label: &str) -> bool {
    let s = stderr.to_ascii_lowercase();
    let encoder_problem = ["encoder", "nvcuda", "nvenc", "amf", "qsv", "libx264"].iter().any(|k| s.contains(k));
    if encoder_problem {
        return false;
    }
    ["error opening input", "could not find", "can't find", "unknown input format", "no such", "input/output error", "permission denied"]
        .iter()
        .any(|k| s.contains(k))
        || (!input_label.is_empty() && s.contains(&input_label.to_ascii_lowercase()))
}

/// Spawn and give the process a moment: an input that cannot be opened or an
/// encoder that cannot initialise fails right away. Polls, so a quick failure
/// costs only as long as it takes.
fn spawn_and_check(mut cmd: Command, what: &str) -> Result<Child> {
    cmd.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped());
    hide_console(&mut cmd);
    let mut child = cmd.spawn().with_context(|| format!("starting {}", what))?;
    let deadline = Instant::now() + Duration::from_millis(700);
    loop {
        if let Ok(Some(status)) = child.try_wait() {
            let stderr = child.stderr.take().map(read_all).unwrap_or_default();
            return Err(StartFailure { what: what.to_string(), status: status.to_string(), stderr }.into());
        }
        if Instant::now() >= deadline {
            return Ok(child);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

impl ScreenRecorder {
    pub fn start(meeting_folder: &Path, source: &str, settings: VideoSettings) -> Result<Self> {
        let ffmpeg = ffmpeg_path()?;
        let helper_source = cfg!(target_os = "macos") && (source.starts_with("display:") || source.starts_with("window:"));
        let backend = match capture_helper_path() {
            Some(helper) if helper_source => Backend::Helper(helper),
            _ if helper_source => return Err(anyhow!("the screen-capture helper is not available")),
            _ => Backend::Ffmpeg,
        };
        let work_dir = meeting_folder.join("video");
        std::fs::create_dir_all(&work_dir).context("creating the video folder")?;
        let mut recorder = Self {
            ffmpeg,
            backend,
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
        let number = self.segments.len() + 1;
        // Both programs end the segment on 'q' from stdin and then finish the file
        let (child, path) = match self.backend.clone() {
            Backend::Helper(helper) => {
                let path = self.work_dir.join(format!("segment-{:03}.mov", number));
                let mut cmd = Command::new(&helper);
                cmd.arg("record").arg("--source").arg(&self.source).arg("--output").arg(&path);
                cmd.args(helper_args(&self.settings));
                info!("🎥 Starting screen capture segment {} of {} → {}", number, self.source, path.display());
                (spawn_and_check(cmd, "the screen capture")?, path)
            }
            Backend::Ffmpeg => {
                let path = self.work_dir.join(format!("segment-{:03}.mp4", number));
                let mut last_error = None;
                let mut started = None;
                // An input that cannot be opened fails whatever the encoder; skip its other combinations
                let mut dead_input: Option<String> = None;
                for attempt in attempts(&self.source, &self.settings)? {
                    let input_label = attempt.label.split('/').next().unwrap_or("").to_string();
                    if dead_input.as_deref() == Some(input_label.as_str()) {
                        continue;
                    }
                    let mut cmd = Command::new(&self.ffmpeg);
                    // No `-nostdin`: the segment is ended with 'q' on stdin so ffmpeg writes the trailer
                    cmd.args(["-hide_banner", "-loglevel", "error", "-y"]);
                    cmd.args(&attempt.input);
                    cmd.args(&attempt.encoder);
                    cmd.arg(&path);
                    info!("🎥 Starting screen capture segment {} of {} with {} → {}", number, self.source, attempt.label, path.display());
                    match spawn_and_check(cmd, &format!("screen capture ({})", attempt.label)) {
                        Ok(child) => {
                            if let Ok(mut p) = PREFERRED.lock() {
                                *p = Some(attempt.label.clone());
                            }
                            started = Some(child);
                            break;
                        }
                        Err(e) => {
                            warn!("{}", e);
                            let stderr = e.downcast_ref::<StartFailure>().map(|f| f.stderr.clone()).unwrap_or_default();
                            if input_is_dead(&stderr, &input_label) {
                                dead_input = Some(input_label.clone());
                            }
                            last_error = Some(e);
                        }
                    }
                }
                match started {
                    Some(child) => (child, path),
                    None => return Err(last_error.unwrap_or_else(|| anyhow!("no way to capture the screen"))),
                }
            }
        };
        self.segments.push(path);
        self.child = Some(child);
        Ok(())
    }

    /// End the running segment gracefully (the capture writes the file trailer).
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
                    warn!("the capture did not finish the segment in time; killing it");
                    let _ = child.kill();
                    let _ = child.wait();
                    return;
                }
                Err(e) => {
                    warn!("waiting for the capture failed: {}", e);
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
    let mut cmd = Command::new(ffmpeg);
    cmd.args(["-hide_banner", "-nostdin", "-loglevel", "error", "-y"]).args(args).stdin(Stdio::null());
    hide_console(&mut cmd);
    let output = cmd.output().context("running ffmpeg")?;
    if !output.status.success() {
        return Err(anyhow!("ffmpeg {}: {}", output.status, String::from_utf8_lossy(&output.stderr).trim()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tests share the process-wide test-source switch; keep them from overlapping.
    static TEST_SOURCE_LOCK: Mutex<()> = Mutex::new(());

    fn probe(ffmpeg: &Path, file: &Path) -> String {
        let out = Command::new(ffmpeg).args(["-hide_banner", "-i", &file.to_string_lossy()]).output().unwrap();
        String::from_utf8_lossy(&out.stderr).to_string()
    }

    fn ffmpeg_has(ffmpeg: &Path, what: &str, name: &str) -> bool {
        Command::new(ffmpeg).args(["-hide_banner", what]).output().map(|o| String::from_utf8_lossy(&o.stdout).contains(name)).unwrap_or(false)
    }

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
        assert_eq!(sources, vec![VideoSource::display("1", "Display 1"), VideoSource::display("2", "Display 2")]);
    }

    #[test]
    fn parses_helper_listing() {
        let json = r#"{"displays":[{"id":"display:1","name":"Built-in Retina Display","width":2880,"height":1800,"main":true},
            {"id":"display:2","name":"DELL U2720Q","width":3840,"height":2160,"main":false}],
            "windows":[{"id":"window:77","app":"zoom.us","title":"Zoom Meeting","width":1200,"height":800},
            {"id":"window:78","app":"Safari","title":"","width":900,"height":700}]}"#;
        let listing: HelperListing = serde_json::from_str(json).unwrap();
        let sources = parse_helper_listing(listing);
        assert_eq!(sources.len(), 4);
        assert_eq!(sources[0].id, "display:1");
        assert_eq!(sources[0].name, "Built-in Retina Display (2880×1800) · main");
        assert_eq!(sources[0].kind, "display");
        assert_eq!(sources[1].name, "DELL U2720Q (3840×2160)");
        assert_eq!(sources[2].kind, "window");
        assert_eq!(sources[2].name, "Zoom Meeting");
        assert_eq!(sources[2].app.as_deref(), Some("zoom.us"));
        assert_eq!(sources[3].name, "Safari", "a window without a title is named after its app");

        // A single display needs no size or "main" marker
        let one: HelperListing = serde_json::from_str(r#"{"displays":[{"id":"display:1","name":"Built-in Retina Display","width":2880,"height":1800,"main":true}]}"#).unwrap();
        assert_eq!(parse_helper_listing(one)[0].name, "Built-in Retina Display");
    }

    #[test]
    fn helper_args_follow_settings() {
        let mut s = VideoSettings::default(); // auto codec, half, 10 fps, medium, cursor
        let args = helper_args(&s);
        assert_eq!(args, vec!["--codec", "hevc", "--scale", "0.5", "--fps", "10", "--bitrate", "750", "--cursor", "1"]);
        s.codec = "h264".into();
        s.scale = "full".into();
        s.capture_cursor = false;
        let args = helper_args(&s);
        assert_eq!(args, vec!["--codec", "h264", "--scale", "1", "--fps", "10", "--bitrate", "3000", "--cursor", "0"]);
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
        let args = encoder_args(&s, "libx264", "yuv420p");
        assert!(args.windows(2).any(|w| w[0] == "-vf" && w[1].starts_with("scale=")));
        assert!(args.contains(&"-an".to_string()));
        assert!(args.windows(2).any(|w| w[0] == "-b:v" && w[1] == "750k"));
        assert!(args.windows(2).any(|w| w[0] == "-c:v" && w[1] == "libx264"));
        let hw = encoder_args(&s, "hevc_nvenc", "yuv420p");
        assert!(hw.windows(2).any(|w| w[0] == "-tag:v" && w[1] == "hvc1"));
        assert!(!hw.contains(&"-preset".to_string()));
    }

    #[test]
    fn a_failed_encoder_does_not_condemn_the_input() {
        let nvenc = "[hevc_nvenc @ 0000012e1d1ef540] Cannot load nvcuda.dll\n[vost#0:0/hevc_nvenc @ 0000012e1d1eedc0] [enc:hevc_nvenc @ 0000012e1d1d0340] Error while opening encoder - maybe incorrect parameters such as bit_rate, rate, width or height.";
        assert!(!input_is_dead(nvenc, "gdigrab"));
        assert!(!input_is_dead("[h264_qsv @ 0x1] Error initializing an internal MFX session: unsupported (-3)", "gdigrab"));
        assert!(input_is_dead("[gdigrab @ 000001] Can't find window 'Notepad', aborting.\n[in#0 @ 000002] Error opening input: Input/output error", "gdigrab"));
        assert!(input_is_dead("[ddagrab @ 0x1] Failed to create D3D11 device", "ddagrab"));
        assert!(input_is_dead("Unknown input format: 'ddagrab'", "ddagrab"));
        assert!(input_is_dead("[x11grab @ 0x1] Cannot open display :1, error 1.", "x11grab"));
    }

    #[test]
    fn encoder_candidates_end_in_software() {
        let mut s = VideoSettings::default();
        for codec in ["auto", "hevc", "h264"] {
            s.codec = codec.into();
            let c = encoder_candidates(&s);
            assert!(!c.is_empty());
            let last = c.last().unwrap().0;
            assert!(last == "libx264" || last == "libx265", "{}: {:?}", codec, c);
        }
    }

    /// Full lifecycle on a synthetic source: start, pause, resume, stop, join,
    /// mux with a generated audio track. Needs ffmpeg with lavfi and libx264.
    #[test]
    fn records_pauses_and_muxes() {
        let _guard = TEST_SOURCE_LOCK.lock().unwrap();
        let Some(ffmpeg) = crate::audio::ffmpeg::find_ffmpeg_path() else {
            eprintln!("ffmpeg not found; skipping");
            return;
        };
        if !ffmpeg_has(&ffmpeg, "-demuxers", "lavfi") || !ffmpeg_has(&ffmpeg, "-encoders", "libx264") {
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
        let info = probe(&ffmpeg, &out);
        assert!(info.contains("Video: h264"), "{}", info);
        assert!(info.contains("Audio: aac"), "{}", info);
        assert!(info.contains("640x360"), "half of 1280x720 expected: {}", info);
    }

    /// Windows: list displays and windows through PowerShell, record the first
    /// display and a Notepad window for a moment (ddagrab, falling back to
    /// gdigrab; hardware encoders, falling back to x264). Runs on the Windows
    /// CI runner, which is a real Windows desktop.
    #[cfg(target_os = "windows")]
    #[test]
    fn windows_lists_and_records_display_and_window() {
        let _guard = TEST_SOURCE_LOCK.lock().unwrap();
        std::env::remove_var("TAMLIL_VIDEO_TEST_SOURCE");
        let Some(ffmpeg) = crate::audio::ffmpeg::find_ffmpeg_path() else {
            eprintln!("ffmpeg not found; skipping");
            return;
        };
        assert!(supported());
        let mut notepad = Command::new("notepad.exe").spawn().ok();
        std::thread::sleep(Duration::from_millis(2500));

        let sources = list_sources().expect("list sources");
        eprintln!("sources: {:#?}", sources);
        let display = sources.iter().find(|s| s.kind == "display").expect("a display is listed");
        let mut settings = VideoSettings::default();
        settings.fps = 10;
        settings.scale = "half".into();
        let dir = tempfile::tempdir().unwrap();
        let rec = ScreenRecorder::start(dir.path(), &display.id, settings.clone()).expect("start display capture");
        std::thread::sleep(Duration::from_millis(2000));
        let out = rec.finish(None).expect("finish display capture");
        let info = probe(&ffmpeg, &out);
        eprintln!("display capture ({:?}):\n{}", PREFERRED.lock().unwrap().clone(), info);
        assert!(info.contains("Video: h264") || info.contains("Video: hevc"), "{}", info);

        let notepad_window = sources
            .iter()
            .find(|s| s.kind == "window" && s.app.as_deref().map(|a| a.eq_ignore_ascii_case("notepad")).unwrap_or(false));
        match notepad_window {
            Some(window) => {
                let dir2 = tempfile::tempdir().unwrap();
                let rec = ScreenRecorder::start(dir2.path(), &window.id, settings).expect("start window capture");
                std::thread::sleep(Duration::from_millis(2000));
                let out = rec.finish(None).expect("finish window capture");
                let info = probe(&ffmpeg, &out);
                eprintln!("window capture of {:?}:\n{}", window.name, info);
                assert!(info.contains("Video: h264") || info.contains("Video: hevc"), "{}", info);
            }
            None => eprintln!("WARNING: no Notepad window listed (no interactive desktop?); window capture not exercised"),
        }
        if let Some(mut n) = notepad.take() {
            let _ = n.kill();
            let _ = n.wait();
        }
    }

    /// Linux: list the X display and a window of our own, record each for a
    /// moment through x11grab. Runs under Xvfb in CI; skipped without DISPLAY.
    #[cfg(target_os = "linux")]
    #[test]
    fn x11_lists_and_records_display_and_window() {
        let _guard = TEST_SOURCE_LOCK.lock().unwrap();
        std::env::remove_var("TAMLIL_VIDEO_TEST_SOURCE");
        if super::super::x11::display_name().is_none() {
            eprintln!("no DISPLAY; skipping");
            return;
        }
        let Some(ffmpeg) = crate::audio::ffmpeg::find_ffmpeg_path() else {
            eprintln!("ffmpeg not found; skipping");
            return;
        };
        if !ffmpeg_has(&ffmpeg, "-devices", "x11grab") {
            eprintln!("ffmpeg lacks x11grab; skipping");
            return;
        }
        assert!(supported());
        let window = super::super::x11::test_support::open("Tamlil test window", 320, 240).expect("open a window");
        std::thread::sleep(Duration::from_millis(300));

        let sources = list_sources().expect("list sources");
        let display = sources.iter().find(|s| s.kind == "display").expect("a display is listed");
        assert!(display.name.contains('×'), "{:?}", display);
        let listed = sources.iter().find(|s| s.id == format!("window:{}", window.id)).expect("our window is listed");
        assert_eq!(listed.name, "Tamlil test window");
        assert_eq!(listed.app.as_deref(), Some("TamlilTest"));

        let mut settings = VideoSettings::default();
        settings.fps = 10;
        settings.scale = "full".into();
        let dir = tempfile::tempdir().unwrap();
        let rec = ScreenRecorder::start(dir.path(), &listed.id, settings.clone()).expect("start window capture");
        std::thread::sleep(Duration::from_millis(1500));
        let out = rec.finish(None).expect("finish window capture");
        let info = probe(&ffmpeg, &out);
        assert!(info.contains("Video: h264"), "{}", info);
        assert!(info.contains("320x240"), "window size expected: {}", info);

        let dir2 = tempfile::tempdir().unwrap();
        let rec = ScreenRecorder::start(dir2.path(), &display.id, settings).expect("start display capture");
        std::thread::sleep(Duration::from_millis(1200));
        let out = rec.finish(None).expect("finish display capture");
        let info = probe(&ffmpeg, &out);
        assert!(info.contains("Video: h264"), "{}", info);
        drop(window);
    }
}
