//! Best-effort pen haptics via px13pend's D-Bus Haptics1 interface.
//!
//! Runs on one background worker so `busctl` never blocks the Wayland loop.
//! Stale hover ticks are dropped if the pen sweeps faster than the bus.

use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Sender};

const BUS_NAME: &str = "io.github.gonzalezerik.Px13Pen.Daemon1";
const DAEMON_PATH: &str = "/io/github/gonzalezerik/Px13Pen/Daemon";
const DAEMON_IFACE: &str = "io.github.gonzalezerik.Px13Pen.Daemon1";
const HAPTICS_IFACE: &str = "io.github.gonzalezerik.Px13Pen.Haptics1";

pub struct Haptics {
    tx: Sender<&'static str>,
}

impl Haptics {
    pub fn spawn() -> Self {
        let (tx, rx) = mpsc::channel::<&'static str>();
        std::thread::spawn(move || {
            let mut cached_path: Option<String> = None;
            while let Ok(mut effect) = rx.recv() {
                // Keep the latest effect in a burst, prioritizing commit ("success") over hover.
                while let Ok(next) = rx.try_recv() {
                    if effect != "success" || next == "success" {
                        effect = next;
                    }
                }
                if cached_path.is_none() {
                    cached_path = discover_pen_path();
                }
                let Some(path) = cached_path.as_deref() else {
                    continue;
                };
                if !play_effect(path, effect) {
                    cached_path = discover_pen_path();
                    if let Some(fresh) = cached_path.as_deref() {
                        let _ = play_effect(fresh, effect);
                    }
                }
            }
        });
        Self { tx }
    }

    pub fn play(&self, effect: &'static str) {
        let _ = self.tx.send(effect);
    }
}

fn discover_pen_path() -> Option<String> {
    let out = Command::new("busctl")
        .args(["--user", "call", BUS_NAME, DAEMON_PATH, DAEMON_IFACE, "ListPens"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_first_quoted(&String::from_utf8_lossy(&out.stdout))
}

fn parse_first_quoted(text: &str) -> Option<String> {
    let start = text.find('"')? + 1;
    let rest = &text[start..];
    let end = rest.find('"')?;
    let path = &rest[..end];
    if path.starts_with('/') {
        Some(path.to_string())
    } else {
        None
    }
}

fn play_effect(pen_path: &str, effect: &str) -> bool {
    Command::new("busctl")
        .args([
            "--user",
            "call",
            BUS_NAME,
            pen_path,
            HAPTICS_IFACE,
            "PlayEffect",
            "syyqq",
            effect,
            "255",
            "1",
            "0",
            "0",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pen_path_from_busctl_output() {
        let sample = "ao 1 \"/io/github/gonzalezerik/Px13Pen/pen/dev_f2_3b_57_2c_68_c0\"\n";
        assert_eq!(
            parse_first_quoted(sample).as_deref(),
            Some("/io/github/gonzalezerik/Px13Pen/pen/dev_f2_3b_57_2c_68_c0")
        );
        assert_eq!(parse_first_quoted("ao 0\n"), None);
    }
}
