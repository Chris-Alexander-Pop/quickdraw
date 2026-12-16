//! Open or close a wheel from the pen, and aim it with the digitizer.
//!
//! `quickdraw --toggle` does not bind the dial socket. The first press
//! shows the wheel for the focused window. Another press closes it.
//! A tap of the pen tip runs the slice under the pen, or opens the next
//! nested layer and leaves the wheel up.

use std::fs::File;
use std::io::{ErrorKind, Read};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::Value;

use crate::config;

const SOCK_PATH: &str = "/tmp/dialpad.sock";
const FLAG_PATH: &str = "/tmp/quickdraw-pen.active";
const CLOSE_PATH: &str = "/tmp/quickdraw-pen.close";
const REPLY_PATH: &str = "/tmp/quickdraw-pen.reply";
/// Digitizer report 7 logical maxima (docs in px13-sa205h-linux).
const X_MAX: f32 = 17664.0;
const Y_MAX: f32 = 10496.0;
/// Hub radius of the 720px wheel, in the same logical pixels the overlay uses.
const HUB: f32 = 122.0;
const IN_RANGE: u8 = 0x01;
const TIP: u8 = 0x02;

/// True while a pen aimer is running. The overlay uses this to catch
/// taps on the wheel instead of passing them through.
pub fn active() -> bool {
    live_pid().is_some()
}

/// Ask a running pen aimer to exit. The overlay still has to end the session.
pub(crate) fn request_close() {
    let _ = std::fs::write(CLOSE_PATH, b"1\n");
}

const DRAW_WHEEL: &str = include_str!("../wheels/draw.toml");
const PEN_WHEEL: &str = include_str!("../wheels/pen.toml");
const CONTEXTS: &str = include_str!("../contexts.toml");

struct Flag;

impl Flag {
    fn create() -> std::io::Result<Self> {
        std::fs::write(FLAG_PATH, format!("{}\n", std::process::id()))?;
        Ok(Self)
    }
}

impl Drop for Flag {
    fn drop(&mut self) {
        let Ok(text) = std::fs::read_to_string(FLAG_PATH) else {
            return;
        };
        if text.trim() == std::process::id().to_string() {
            let _ = std::fs::remove_file(FLAG_PATH);
            let _ = std::fs::remove_file(REPLY_PATH);
            let _ = std::fs::remove_file(CLOSE_PATH);
        }
    }
}

pub fn toggle() -> Result<(), String> {
    if live_pid().is_some() {
        send(&serde_json::json!({
            "input": "session",
            "value": "end",
            "in_center": true,
        }))?;
        let _ = std::fs::write(CLOSE_PATH, b"1\n");
        eprintln!("quickdraw: pen wheel off");
        return Ok(());
    }
    let _ = std::fs::remove_file(CLOSE_PATH);
    open()
}

fn open() -> Result<(), String> {
    ensure_starters();
    let wheel = choose_wheel();
    let hidraw = digitizer_hidraw()?;
    let mut file = File::open(&hidraw).map_err(|err| format!("{}: {err}", hidraw.display()))?;
    set_nonblock(&file)?;
    let _ = std::fs::remove_file(REPLY_PATH);
    let reply = std::os::unix::net::UnixDatagram::bind(REPLY_PATH)
        .map_err(|err| format!("pen reply: {err}"))?;
    set_nonblock_fd(reply.as_raw_fd())?;
    let _flag = Flag::create().map_err(|err| format!("pen flag: {err}"))?;
    send(&serde_json::json!({
        "input": "session",
        "value": "start",
        "wheel": wheel,
        "source": "pen",
    }))?;

    let (width, height, transform) = panel();
    let mut buf = [0u8; 256];
    let mut tip_armed = false;
    let mut tip_down = false;
    let mut last_send = Instant::now() - Duration::from_secs(1);
    let mut last_angle = 0.0f32;
    let mut last_center = true;
    let mut aimed = false;

    loop {
        if Path::new(CLOSE_PATH).exists() {
            let _ = std::fs::remove_file(CLOSE_PATH);
            let _ = std::fs::remove_file(REPLY_PATH);
            return Ok(());
        }
        match file.read(&mut buf) {
            Ok(n) if n >= 2 && buf[0] == 0x07 => {
                let in_range = buf[1] & IN_RANGE != 0;
                let tip = in_range && buf[1] & TIP != 0;
                if !tip {
                    tip_armed = true;
                    tip_down = false;
                }
                if let Some((x, y)) = coords(&buf[..n]) {
                    let (angle, in_center) = aim(x, y, width, height, transform);
                    let due = last_send.elapsed() >= Duration::from_millis(16);
                    if due
                        && ((angle - last_angle).abs() > 1.0 || in_center != last_center || !aimed)
                    {
                        send(&serde_json::json!({
                            "input": "pointer",
                            "angle": angle,
                            "in_center": in_center,
                        }))?;
                        last_angle = angle;
                        last_center = in_center;
                        last_send = Instant::now();
                        aimed = true;
                    }
                }
                if tip_armed && tip && !tip_down {
                    tip_down = true;
                    let (angle, in_center) = if let Some((x, y)) = coords(&buf[..n]) {
                        aim(x, y, width, height, transform)
                    } else {
                        (last_angle, true)
                    };
                    eprintln!("quickdraw: pick angle {angle:.0} center {in_center}");
                    send(&serde_json::json!({
                        "input": "pick",
                        "angle": angle,
                        "in_center": in_center,
                    }))?;
                    if wait_reply(&reply) == Some(false) {
                        wait_tip_up(&mut file);
                        let _ = std::fs::remove_file(REPLY_PATH);
                        return Ok(());
                    }
                }
            }
            Ok(_) => {}
            Err(err)
                if err.kind() == ErrorKind::WouldBlock || err.kind() == ErrorKind::Interrupted =>
            {
                std::thread::sleep(Duration::from_millis(4));
            }
            Err(err) => return Err(format!("{}: {err}", hidraw.display())),
        }
    }
}

fn live_pid() -> Option<u32> {
    let text = std::fs::read_to_string(FLAG_PATH).ok()?;
    let pid = text.trim().parse::<u32>().ok()?;
    Path::new(&format!("/proc/{pid}")).exists().then_some(pid)
}

fn wait_reply(sock: &std::os::unix::net::UnixDatagram) -> Option<bool> {
    let deadline = Instant::now() + Duration::from_millis(250);
    let mut buf = [0u8; 16];
    while Instant::now() < deadline {
        match sock.recv(&mut buf) {
            Ok(n) => {
                let text = std::str::from_utf8(&buf[..n]).unwrap_or("");
                return Some(text.starts_with("open"));
            }
            Err(err)
                if err.kind() == ErrorKind::WouldBlock || err.kind() == ErrorKind::Interrupted =>
            {
                std::thread::sleep(Duration::from_millis(4));
            }
            Err(_) => return None,
        }
    }
    None
}

fn wait_tip_up(file: &mut File) {
    let deadline = Instant::now() + Duration::from_millis(400);
    let mut buf = [0u8; 256];
    while Instant::now() < deadline {
        match file.read(&mut buf) {
            Ok(n) if n >= 2 && buf[0] == 0x07 => {
                let tip = buf[1] & IN_RANGE != 0 && buf[1] & TIP != 0;
                if !tip {
                    return;
                }
            }
            Ok(_) => {}
            Err(err)
                if err.kind() == ErrorKind::WouldBlock || err.kind() == ErrorKind::Interrupted =>
            {
                std::thread::sleep(Duration::from_millis(4));
            }
            Err(_) => return,
        }
    }
}

fn coords(frame: &[u8]) -> Option<(u16, u16)> {
    if frame.len() < 6 || frame[0] != 0x07 || frame[1] & IN_RANGE == 0 {
        return None;
    }
    Some((
        u16::from_le_bytes([frame[2], frame[3]]),
        u16::from_le_bytes([frame[4], frame[5]]),
    ))
}

/// Dial degrees: 0 is up, clockwise. `in_center` is the wheel's hub.
pub(crate) fn aim(x: u16, y: u16, width: f32, height: f32, transform: i64) -> (f32, bool) {
    let nx = (x as f32 / X_MAX).clamp(0.0, 1.0);
    let ny = (y as f32 / Y_MAX).clamp(0.0, 1.0);
    let (nx, ny) = match transform {
        // Wayland 90° is counter-clockwise: left side up.
        1 => (1.0 - ny, nx),
        2 => (1.0 - nx, 1.0 - ny),
        // Right side up.
        3 => (ny, 1.0 - nx),
        _ => (nx, ny),
    };
    let width = width.max(1.0);
    let height = height.max(1.0);
    let dx = nx * width - width / 2.0;
    let dy = ny * height - height / 2.0;
    let mut angle = dx.atan2(-dy).to_degrees();
    if angle < 0.0 {
        angle += 360.0;
    }
    let in_center = dx * dx + dy * dy < HUB * HUB;
    (angle, in_center)
}

/// Hover highlights a slice. A tip tap runs it. Stops when `stop` is set.
/// Used while the finger wheel is up, so the pen can drive that wheel too.
pub(crate) fn spawn_touch_aim(stop: std::sync::Arc<std::sync::atomic::AtomicBool>) {
    std::thread::spawn(move || {
        if let Err(err) = watch_touch(&stop) {
            eprintln!("quickdraw: pen aim: {err}");
        }
    });
}

fn watch_touch(stop: &std::sync::atomic::AtomicBool) -> Result<(), String> {
    use std::sync::atomic::Ordering;

    let hidraw = digitizer_hidraw()?;
    let mut file = File::open(&hidraw).map_err(|err| format!("{}: {err}", hidraw.display()))?;
    set_nonblock(&file)?;
    let (width, height, transform) = panel();
    let mut buf = [0u8; 256];
    let mut tip_armed = false;
    let mut tip_down = false;
    let mut last_send = Instant::now() - Duration::from_secs(1);
    let mut last_angle = 0.0f32;
    let mut last_center = true;
    let mut aimed = false;

    while !stop.load(Ordering::Relaxed) {
        match file.read(&mut buf) {
            Ok(n) if n >= 2 && buf[0] == 0x07 => {
                let in_range = buf[1] & IN_RANGE != 0;
                let tip = in_range && buf[1] & TIP != 0;
                if !tip {
                    tip_armed = true;
                    tip_down = false;
                }
                if let Some((x, y)) = coords(&buf[..n]) {
                    let (angle, in_center) = aim(x, y, width, height, transform);
                    let due = last_send.elapsed() >= Duration::from_millis(16);
                    if due
                        && ((angle - last_angle).abs() > 1.0 || in_center != last_center || !aimed)
                    {
                        send(&serde_json::json!({
                            "input": "pointer",
                            "angle": angle,
                            "in_center": in_center,
                        }))?;
                        last_angle = angle;
                        last_center = in_center;
                        last_send = Instant::now();
                        aimed = true;
                    }
                }
                if tip_armed && tip && !tip_down {
                    tip_down = true;
                    let (angle, in_center) = if let Some((x, y)) = coords(&buf[..n]) {
                        aim(x, y, width, height, transform)
                    } else {
                        (last_angle, true)
                    };
                    eprintln!("quickdraw: touch pick angle {angle:.0} center {in_center}");
                    send(&serde_json::json!({
                        "input": "pick",
                        "angle": angle,
                        "in_center": in_center,
                    }))?;
                }
            }
            Ok(_) => {}
            Err(err)
                if err.kind() == ErrorKind::WouldBlock || err.kind() == ErrorKind::Interrupted =>
            {
                std::thread::sleep(Duration::from_millis(4));
            }
            Err(err) => return Err(format!("{}: {err}", hidraw.display())),
        }
    }
    Ok(())
}

pub(crate) fn send(value: &Value) -> Result<(), String> {
    use std::os::unix::net::UnixDatagram;
    let sock = UnixDatagram::unbound().map_err(|err| err.to_string())?;
    let bytes = value.to_string();
    sock.send_to(bytes.as_bytes(), SOCK_PATH)
        .map_err(|err| format!("quickdraw is not listening on {SOCK_PATH} ({err})"))?;
    Ok(())
}

fn panel() -> (f32, f32, i64) {
    let fallback = (1920.0, 1200.0, 0i64);
    let Ok(out) = Command::new("hyprctl").args(["monitors", "-j"]).output() else {
        return fallback;
    };
    let Ok(list) = serde_json::from_slice::<Vec<Value>>(&out.stdout) else {
        return fallback;
    };
    let Some(mon) = list
        .iter()
        .find(|mon| mon.get("name").and_then(|v| v.as_str()) == Some("eDP-1"))
        .or(list.first())
    else {
        return fallback;
    };
    let width = mon.get("width").and_then(|v| v.as_f64()).unwrap_or(2880.0) as f32;
    let height = mon.get("height").and_then(|v| v.as_f64()).unwrap_or(1800.0) as f32;
    let scale = mon
        .get("scale")
        .and_then(|v| v.as_f64())
        .unwrap_or(1.0)
        .max(0.1) as f32;
    let transform = mon.get("transform").and_then(|v| v.as_i64()).unwrap_or(0);
    (width / scale, height / scale, transform)
}

#[derive(Debug, Deserialize)]
struct ContextFile {
    #[serde(default)]
    context: Vec<ContextRow>,
}

#[derive(Debug, Deserialize)]
struct ContextRow {
    #[serde(default, rename = "match")]
    pattern: String,
    #[serde(default)]
    wheel: String,
}

pub(crate) fn choose_wheel() -> String {
    let hay = focused_window().to_lowercase();
    let path = config::config_dir().join("contexts.toml");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return "pen".to_string();
    };
    let Ok(file) = toml::from_str::<ContextFile>(&text) else {
        return "pen".to_string();
    };
    for row in &file.context {
        let pattern = row.pattern.to_lowercase();
        if row.wheel.is_empty() {
            continue;
        }
        if pattern.is_empty() || hay.contains(&pattern) {
            return row.wheel.clone();
        }
    }
    "pen".to_string()
}

fn focused_window() -> String {
    let Ok(out) = Command::new("hyprctl")
        .args(["activewindow", "-j"])
        .output()
    else {
        return String::new();
    };
    let Ok(value) = serde_json::from_slice::<Value>(&out.stdout) else {
        return String::new();
    };
    let class = value.get("class").and_then(|v| v.as_str()).unwrap_or("");
    let title = value.get("title").and_then(|v| v.as_str()).unwrap_or("");
    format!("{class} {title}")
}

pub(crate) fn ensure_starters() {
    let dir = config::config_dir();
    ensure_file(&dir.join("wheels/draw.toml"), DRAW_WHEEL);
    ensure_file(&dir.join("wheels/pen.toml"), PEN_WHEEL);
    ensure_file(&dir.join("contexts.toml"), CONTEXTS);
}

fn ensure_file(path: &Path, body: &str) {
    if path.exists() {
        return;
    }
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Err(err) = std::fs::write(path, body) {
        eprintln!("quickdraw: could not write {}: {err}", path.display());
    }
}

fn digitizer_hidraw() -> Result<PathBuf, String> {
    let entries = std::fs::read_dir("/sys/class/hidraw")
        .map_err(|err| format!("no hidraw devices: {err}"))?;
    for entry in entries.flatten() {
        let text = std::fs::read_to_string(entry.path().join("device/uevent")).unwrap_or_default();
        let elan = text.contains("ELAN9008") || (text.contains("04F3") && text.contains("4631"));
        if !elan {
            continue;
        }
        let node = PathBuf::from("/dev").join(entry.file_name());
        if node.exists() {
            return Ok(node);
        }
    }
    Err("could not find the ELAN9008 digitizer hidraw node".to_string())
}

fn set_nonblock(file: &File) -> Result<(), String> {
    set_nonblock_fd(file.as_raw_fd())
}

fn set_nonblock_fd(fd: i32) -> Result<(), String> {
    const F_GETFL: i32 = 3;
    const F_SETFL: i32 = 4;
    const O_NONBLOCK: i32 = 0o4000;
    unsafe {
        let flags = fcntl(fd, F_GETFL, 0);
        if flags < 0 {
            return Err(format!("hidraw flags: {}", std::io::Error::last_os_error()));
        }
        if fcntl(fd, F_SETFL, flags | O_NONBLOCK) < 0 {
            return Err(format!(
                "hidraw nonblock: {}",
                std::io::Error::last_os_error()
            ));
        }
    }
    Ok(())
}

unsafe extern "C" {
    fn fcntl(fd: i32, cmd: i32, arg: i32) -> i32;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_top_of_the_panel_is_up_and_the_middle_is_the_hub() {
        let (angle, center) = aim(17664 / 2, 0, 1920.0, 1200.0, 0);
        assert!(!center);
        assert!(angle < 5.0 || angle > 355.0, "angle {angle}");
        let (_, center) = aim(17664 / 2, 10496 / 2, 1920.0, 1200.0, 0);
        assert!(center);
    }

    #[test]
    fn the_right_side_is_clockwise_from_up() {
        let (angle, _) = aim(17664, 10496 / 2, 1920.0, 1200.0, 0);
        assert!((angle - 90.0).abs() < 2.0, "angle {angle}");
    }
}
