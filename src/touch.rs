//! Open or close the wheel from the ironbar, and aim it with a finger.
//!
//! `quickdraw --touch` sends one datagram. The overlay then also reads the
//! digitizer: hovering the pen highlights a slice and a tip tap runs it.
//! A finger still drags from the hub. Lifting on a slice commits it.
//! Lifting on the hub leaves the wheel up.

use serde::Deserialize;

use crate::config;
use crate::model::{Phase, WheelModel};
use crate::paint::SIZE;
use crate::pen;
use crate::protocol::DialEvent;

const TEMPLATE: &str = include_str!("../touch.toml");
/// Painted hub radius. Matches `paint`'s inner radius.
const HUB: f32 = 122.0;

pub fn toggle() -> Result<(), String> {
    pen::ensure_starters();
    let wheel = resolve_wheel();
    pen::send(&serde_json::json!({
        "input": "touch",
        "value": "toggle",
        "wheel": wheel,
    }))
}

/// `main` for the dial wheel, `custom` for `contexts.toml`, otherwise `wheels/<name>.toml`.
fn resolve_wheel() -> String {
    let path = config::config_dir().join("touch.toml");
    if !path.exists() {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Err(err) = std::fs::write(&path, TEMPLATE) {
            eprintln!("quickdraw: could not write {}: {err}", path.display());
        } else {
            eprintln!("quickdraw: wrote {}", path.display());
        }
    }
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let wheel = toml::from_str::<TouchFile>(&text)
        .ok()
        .map(|file| file.wheel)
        .unwrap_or_default();
    let wheel = wheel.trim();
    if wheel.eq_ignore_ascii_case("main") {
        "main".to_string()
    } else if wheel.is_empty() || wheel.eq_ignore_ascii_case("custom") {
        pen::choose_wheel()
    } else if wheel
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        wheel.to_string()
    } else {
        eprintln!("quickdraw: unknown touch wheel {wheel:?}, using custom");
        pen::choose_wheel()
    }
}

#[derive(Debug, Deserialize)]
struct TouchFile {
    #[serde(default)]
    wheel: String,
}

/// Dial degrees: 0 is up, clockwise. Coordinates are surface-local, 720px.
pub fn aim(x: f64, y: f64) -> (f32, bool) {
    let center = SIZE as f32 / 2.0;
    let dx = x as f32 - center;
    let dy = y as f32 - center;
    let mut angle = dx.atan2(-dy).to_degrees();
    if angle < 0.0 {
        angle += 360.0;
    }
    let in_center = dx * dx + dy * dy < HUB * HUB;
    (angle, in_center)
}

/// A finger went down in the hub. Nested layers resume the way the next dial press does.
/// `false` while the wheel is idle, confirming, or already closing.
pub fn begin(model: &mut WheelModel) -> bool {
    if model.is_idle() || matches!(model.phase, Phase::Close | Phase::Confirm { .. }) {
        return false;
    }
    model.handle(DialEvent::SessionStart);
    true
}

/// Lift. The hub clears the highlight and stays open. A slice commits.
pub fn release(model: &mut WheelModel, angle: f32, in_center: bool) {
    if in_center {
        model.handle(DialEvent::Center(1));
    } else {
        model.handle(DialEvent::SessionEnd {
            angle: Some(angle),
            in_center: false,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::WheelConfig;

    fn wheel() -> WheelModel {
        WheelModel::from_config(
            WheelConfig::parse(
                r#"
                root = ["volume", "more"]
                [volume]
                label = "Volume"
                icon = "volume"
                command = "echo volume"
                [more]
                label = "More"
                icon = "lock"
                slices = ["example"]
                [example]
                label = "Example"
                icon = "media"
                command = "echo example"
                "#,
            )
            .unwrap(),
        )
    }

    #[test]
    fn aim_is_up_clockwise_from_the_hub() {
        let (_, in_center) = aim(360.0, 360.0);
        assert!(in_center);
        let (up, in_center) = aim(360.0, 160.0);
        assert!(!in_center);
        assert!(up < 1.0 || up > 359.0, "up was {up}");
        let (right, _) = aim(560.0, 360.0);
        assert!((right - 90.0).abs() < 0.1, "right was {right}");
        let (just_inside, in_center) = aim(360.0, 360.0 - 121.0);
        assert!(in_center, "angle {just_inside}");
        let (_, outside) = aim(360.0, 360.0 - 123.0);
        assert!(!outside);
    }

    #[test]
    fn a_lift_on_the_hub_leaves_the_wheel_up() {
        let mut wheel = wheel();
        wheel.handle(DialEvent::SessionStart);
        wheel.handle(DialEvent::Pointer {
            angle: 10.0,
            in_center: false,
        });
        assert!(wheel.selected.is_some());
        release(&mut wheel, 10.0, true);
        assert_eq!(wheel.phase, Phase::Open);
        assert_eq!(wheel.selected, None);
        assert!(wheel.take_command().is_none());
    }

    #[test]
    fn a_lift_on_a_slice_commits_it() {
        let mut wheel = wheel();
        wheel.handle(DialEvent::SessionStart);
        release(&mut wheel, 10.0, false);
        assert!(matches!(wheel.phase, Phase::Confirm { .. }));
        assert!(wheel.take_command().is_none());
    }
}
