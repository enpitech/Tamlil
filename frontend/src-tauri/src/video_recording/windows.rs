//! Windows: displays and application windows for ffmpeg's `ddagrab`
//! (Desktop Duplication) and `gdigrab` inputs. The listing comes from
//! PowerShell so no native enumeration code is needed.

use anyhow::{anyhow, Context, Result};
use std::process::{Command, Stdio};

use super::recorder::VideoSource;

const LIST_SCRIPT: &str = r#"
Add-Type -AssemblyName System.Windows.Forms
$screens = @([System.Windows.Forms.Screen]::AllScreens | ForEach-Object {
  [pscustomobject]@{ name = $_.DeviceName; x = $_.Bounds.X; y = $_.Bounds.Y; w = $_.Bounds.Width; h = $_.Bounds.Height; primary = $_.Primary }
})
$self = $PID
$windows = @(Get-Process | Where-Object { $_.MainWindowTitle -ne '' -and $_.MainWindowHandle -ne 0 -and $_.Id -ne $self } | ForEach-Object {
  [pscustomobject]@{ app = $_.ProcessName; title = $_.MainWindowTitle }
})
[pscustomobject]@{ displays = $screens; windows = $windows } | ConvertTo-Json -Depth 4 -Compress
"#;

fn powershell() -> Command {
    let mut cmd = Command::new("powershell");
    cmd.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", LIST_SCRIPT]);
    cmd.stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Displays first (`display:<idx>:<x>:<y>:<w>:<h>`), then windows (`window:<title>`).
pub fn sources() -> Result<Vec<VideoSource>> {
    let output = powershell().output().context("running PowerShell to list displays and windows")?;
    if !output.status.success() {
        return Err(anyhow!("PowerShell {}: {}", output.status, String::from_utf8_lossy(&output.stderr).trim()));
    }
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).context("reading the PowerShell listing")?;
    Ok(parse_listing(&json))
}

/// ConvertTo-Json writes a one-element array as a bare object; accept both.
fn as_array(v: Option<&serde_json::Value>) -> Vec<serde_json::Value> {
    match v {
        Some(serde_json::Value::Array(a)) => a.clone(),
        Some(serde_json::Value::Object(_)) => vec![v.unwrap().clone()],
        _ => Vec::new(),
    }
}

pub(crate) fn parse_listing(json: &serde_json::Value) -> Vec<VideoSource> {
    let mut sources = Vec::new();
    let displays = as_array(json.get("displays"));
    let several = displays.len() > 1;
    for (i, d) in displays.iter().enumerate() {
        let num = |k: &str| d.get(k).and_then(|v| v.as_i64()).unwrap_or(0);
        let (x, y, w, h) = (num("x"), num("y"), num("w"), num("h"));
        if w <= 0 || h <= 0 {
            continue;
        }
        let raw = d.get("name").and_then(|v| v.as_str()).unwrap_or("");
        let mut name = if several {
            format!("Display {} ({}×{})", i + 1, w, h)
        } else {
            format!("Display ({}×{})", w, h)
        };
        if several && d.get("primary").and_then(|v| v.as_bool()).unwrap_or(false) {
            name.push_str(" · main");
        }
        let _ = raw; // "\\.\DISPLAY1" says nothing to the user
        sources.push(VideoSource::display(format!("display:{}:{}:{}:{}:{}", i, x, y, w, h), name));
    }
    for w in as_array(json.get("windows")) {
        let title = w.get("title").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
        if title.is_empty() {
            continue;
        }
        let app = w.get("app").and_then(|v| v.as_str()).unwrap_or("").to_string();
        sources.push(VideoSource { id: format!("window:{}", title), name: title, kind: "window".into(), app: Some(app).filter(|a| !a.is_empty()) });
    }
    sources
}

/// Ways to open a source, best first: Desktop Duplication for displays
/// (full resolution regardless of DPI scaling), GDI as the fallback and for
/// single windows.
pub fn input_candidates(source: &str, fps: u32, cursor: bool) -> Result<Vec<(String, Vec<String>)>> {
    let mouse = if cursor { "1" } else { "0" };
    if let Some(rest) = source.strip_prefix("display:") {
        let parts: Vec<&str> = rest.split(':').collect();
        if parts.len() != 5 {
            return Err(anyhow!("unknown display source '{}'", source));
        }
        let dda = vec![
            "-f".into(), "lavfi".into(),
            "-i".into(), format!("ddagrab=output_idx={}:framerate={}:draw_mouse={},hwdownload,format=bgra", parts[0], fps, mouse),
        ];
        let gdi = vec![
            "-f".into(), "gdigrab".into(),
            "-framerate".into(), fps.to_string(),
            "-draw_mouse".into(), mouse.into(),
            "-offset_x".into(), parts[1].into(),
            "-offset_y".into(), parts[2].into(),
            "-video_size".into(), format!("{}x{}", parts[3], parts[4]),
            "-i".into(), "desktop".into(),
        ];
        return Ok(vec![("ddagrab".into(), dda), ("gdigrab".into(), gdi)]);
    }
    if let Some(title) = source.strip_prefix("window:") {
        let gdi = vec![
            "-f".into(), "gdigrab".into(),
            "-framerate".into(), fps.to_string(),
            "-draw_mouse".into(), mouse.into(),
            "-i".into(), format!("title={}", title),
        ];
        return Ok(vec![("gdigrab".into(), gdi)]);
    }
    Err(anyhow!("unknown source '{}'", source))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_powershell_listing() {
        let json: serde_json::Value = serde_json::from_str(
            r#"{"displays":[{"name":"\\\\.\\DISPLAY1","x":0,"y":0,"w":2560,"h":1440,"primary":true},{"name":"\\\\.\\DISPLAY2","x":2560,"y":0,"w":1920,"h":1080,"primary":false}],
                "windows":[{"app":"Zoom","title":"Zoom Meeting"},{"app":"chrome","title":"Meet - Google Chrome"}]}"#,
        )
        .unwrap();
        let sources = parse_listing(&json);
        assert_eq!(sources.len(), 4);
        assert_eq!(sources[0].id, "display:0:0:0:2560:1440");
        assert_eq!(sources[0].name, "Display 1 (2560×1440) · main");
        assert_eq!(sources[1].name, "Display 2 (1920×1080)");
        assert_eq!(sources[2].id, "window:Zoom Meeting");
        assert_eq!(sources[2].app.as_deref(), Some("Zoom"));

        // A single display and a single window come back as bare objects
        let one: serde_json::Value = serde_json::from_str(
            r#"{"displays":{"name":"\\\\.\\DISPLAY1","x":0,"y":0,"w":1920,"h":1080,"primary":true},"windows":{"app":"Teams","title":"Standup | Microsoft Teams"}}"#,
        )
        .unwrap();
        let sources = parse_listing(&one);
        assert_eq!(sources.len(), 2);
        assert_eq!(sources[0].name, "Display (1920×1080)");
        assert_eq!(sources[1].id, "window:Standup | Microsoft Teams");
    }

    #[test]
    fn input_candidates_cover_both_grabbers() {
        let c = input_candidates("display:0:0:0:2560:1440", 10, true).unwrap();
        assert_eq!(c[0].0, "ddagrab");
        assert!(c[0].1.iter().any(|a| a.starts_with("ddagrab=output_idx=0:framerate=10:draw_mouse=1,hwdownload")));
        assert_eq!(c[1].0, "gdigrab");
        assert!(c[1].1.windows(2).any(|w| w[0] == "-video_size" && w[1] == "2560x1440"));
        let w = input_candidates("window:Zoom Meeting", 10, false).unwrap();
        assert_eq!(w.len(), 1);
        assert!(w[0].1.contains(&"title=Zoom Meeting".to_string()));
    }
}
