//! Linux: displays (RandR monitors) and windows of the X11 session, for
//! ffmpeg's `x11grab` input. Wayland sessions are reachable only through
//! XWayland, so only X11 windows show up there.

use anyhow::{anyhow, Context, Result};
use x11rb::connection::Connection;
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, MapState, Window};
use x11rb::rust_connection::RustConnection;

use super::recorder::VideoSource;

/// The X display to capture (`DISPLAY`), if the session has one.
pub fn display_name() -> Option<String> {
    std::env::var("DISPLAY").ok().filter(|d| !d.is_empty())
}

/// Displays first (`display:<x>:<y>:<w>:<h>`), then windows (`window:<id>`).
pub fn sources() -> Result<Vec<VideoSource>> {
    let (conn, screen_num) = x11rb::connect(None).context("connecting to the X display")?;
    let screen = conn.setup().roots[screen_num].clone();
    let root = screen.root;
    let mut sources = Vec::new();

    let monitors = conn
        .randr_get_monitors(root, true)
        .ok()
        .and_then(|c| c.reply().ok())
        .map(|r| r.monitors)
        .unwrap_or_default();
    if monitors.is_empty() {
        sources.push(VideoSource::display(
            format!("display:0:0:{}:{}", screen.width_in_pixels, screen.height_in_pixels),
            format!("Screen ({}×{})", screen.width_in_pixels, screen.height_in_pixels),
        ));
    } else {
        let several = monitors.len() > 1;
        for m in &monitors {
            let name = conn
                .get_atom_name(m.name)
                .ok()
                .and_then(|c| c.reply().ok())
                .map(|r| String::from_utf8_lossy(&r.name).to_string())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| "Display".to_string());
            let mut label = format!("{} ({}×{})", name, m.width, m.height);
            if several && m.primary {
                label.push_str(" · main");
            }
            sources.push(VideoSource::display(format!("display:{}:{}:{}:{}", m.x, m.y, m.width, m.height), label));
        }
    }

    for w in list_windows(&conn, root)? {
        sources.push(w);
    }
    Ok(sources)
}

fn atom(conn: &RustConnection, name: &str) -> Result<u32> {
    Ok(conn.intern_atom(false, name.as_bytes())?.reply()?.atom)
}

fn string_property(conn: &RustConnection, window: Window, property: u32, kind: u32) -> Option<String> {
    let reply = conn.get_property(false, window, property, kind, 0, 4096).ok()?.reply().ok()?;
    if reply.value.is_empty() {
        return None;
    }
    Some(String::from_utf8_lossy(&reply.value).trim_end_matches('\0').to_string())
}

fn list_windows(conn: &RustConnection, root: Window) -> Result<Vec<VideoSource>> {
    let net_client_list = atom(conn, "_NET_CLIENT_LIST")?;
    let net_wm_name = atom(conn, "_NET_WM_NAME")?;
    let utf8_string = atom(conn, "UTF8_STRING")?;
    let own_pid = std::process::id();
    let net_wm_pid = atom(conn, "_NET_WM_PID")?;

    // Managed windows from the window manager; without one, the root's children
    let mut ids: Vec<Window> = conn
        .get_property(false, root, net_client_list, AtomEnum::WINDOW, 0, u32::MAX)
        .ok()
        .and_then(|c| c.reply().ok())
        .and_then(|r| r.value32().map(|v| v.collect()))
        .unwrap_or_default();
    if ids.is_empty() {
        ids = conn.query_tree(root)?.reply()?.children;
    }

    let mut windows = Vec::new();
    for id in ids {
        let Ok(attrs) = conn.get_window_attributes(id).and_then(|c| Ok(c.reply())) else { continue };
        let Ok(attrs) = attrs else { continue };
        if attrs.map_state != MapState::VIEWABLE || attrs.override_redirect {
            continue;
        }
        let Ok(geo) = conn.get_geometry(id).and_then(|c| Ok(c.reply())) else { continue };
        let Ok(geo) = geo else { continue };
        if geo.width < 120 || geo.height < 80 {
            continue;
        }
        let title = string_property(conn, id, net_wm_name, utf8_string)
            .or_else(|| string_property(conn, id, AtomEnum::WM_NAME.into(), AtomEnum::STRING.into()))
            .unwrap_or_default();
        let class = string_property(conn, id, AtomEnum::WM_CLASS.into(), AtomEnum::STRING.into())
            .and_then(|c| c.split('\0').filter(|s| !s.is_empty()).last().map(|s| s.to_string()))
            .unwrap_or_default();
        if title.is_empty() && class.is_empty() {
            continue;
        }
        let pid = conn
            .get_property(false, id, net_wm_pid, AtomEnum::CARDINAL, 0, 1)
            .ok()
            .and_then(|c| c.reply().ok())
            .and_then(|r| r.value32().and_then(|mut v| v.next()));
        if pid == Some(own_pid) {
            continue;
        }
        let name = if title.is_empty() { class.clone() } else { title };
        windows.push(VideoSource {
            id: format!("window:{}", id),
            name,
            kind: "window".into(),
            app: Some(class).filter(|c| !c.is_empty()),
        });
    }
    Ok(windows)
}

/// `x11grab` input for a source id listed by [`sources`].
pub fn input_args(source: &str, fps: u32, cursor: bool) -> Result<Vec<String>> {
    let display = display_name().ok_or_else(|| anyhow!("DISPLAY is not set"))?;
    let mouse = if cursor { "1" } else { "0" };
    let mut args: Vec<String> = vec!["-f".into(), "x11grab".into(), "-framerate".into(), fps.to_string(), "-draw_mouse".into(), mouse.into()];
    if let Some(rest) = source.strip_prefix("display:") {
        let parts: Vec<&str> = rest.split(':').collect();
        if parts.len() == 4 {
            args.extend(["-video_size".into(), format!("{}x{}", parts[2], parts[3])]);
            args.extend(["-i".into(), format!("{}+{},{}", display, parts[0], parts[1])]);
        } else {
            args.extend(["-i".into(), display]);
        }
    } else if let Some(id) = source.strip_prefix("window:") {
        let id: u32 = id.parse().context("window id")?;
        args.extend(["-window_id".into(), id.to_string(), "-i".into(), display]);
    } else {
        return Err(anyhow!("unknown source '{}'", source));
    }
    Ok(args)
}

#[cfg(test)]
pub(crate) mod test_support {
    //! A mapped X window with a title, for the recorder tests under Xvfb.
    use super::*;
    use x11rb::protocol::xproto::{CreateWindowAux, PropMode, WindowClass};
    use x11rb::wrapper::ConnectionExt as _;
    use x11rb::COPY_DEPTH_FROM_PARENT;

    /// Keeps the connection alive, so the window stays mapped.
    pub struct TestWindow {
        #[allow(dead_code)]
        pub conn: RustConnection,
        pub id: Window,
    }

    pub fn open(title: &str, width: u16, height: u16) -> Result<TestWindow> {
        let (conn, screen_num) = x11rb::connect(None)?;
        let screen = conn.setup().roots[screen_num].clone();
        let id = conn.generate_id()?;
        conn.create_window(
            COPY_DEPTH_FROM_PARENT,
            id,
            screen.root,
            10,
            10,
            width,
            height,
            0,
            WindowClass::INPUT_OUTPUT,
            screen.root_visual,
            &CreateWindowAux::new().background_pixel(screen.white_pixel),
        )?;
        let net_wm_name = atom(&conn, "_NET_WM_NAME")?;
        let utf8_string = atom(&conn, "UTF8_STRING")?;
        conn.change_property8(PropMode::REPLACE, id, net_wm_name, utf8_string, title.as_bytes())?;
        conn.change_property8(PropMode::REPLACE, id, AtomEnum::WM_CLASS, AtomEnum::STRING, b"tamliltest\0TamlilTest\0")?;
        conn.map_window(id)?;
        conn.flush()?;
        Ok(TestWindow { conn, id })
    }
}
