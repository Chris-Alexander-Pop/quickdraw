//! Datagrams from the dial driver. One JSON object, optional trailing newline.

use serde_json::Value;

#[derive(Debug, Clone, PartialEq)]
pub enum DialEvent {
    SessionStart,
    /// Open a named wheel (`~/.config/quickdraw/wheels/<name>.toml`).
    SessionStartNamed(String),
    SessionEnd {
        angle: Option<f32>,
        in_center: bool,
    },
    Pointer {
        angle: f32,
        in_center: bool,
    },
    /// Pen tip on the wheel: run the slice, or open its nested layer.
    Pick {
        angle: f32,
        in_center: bool,
    },
    /// Ironbar button. `None` is the dial wheel; a name is `wheels/<name>.toml`.
    TouchToggle {
        wheel: Option<String>,
    },
    Center(i64),
    Ignore,
}

pub fn parse(bytes: &[u8]) -> DialEvent {
    let text = std::str::from_utf8(bytes).unwrap_or("").trim();
    if text.is_empty() {
        return DialEvent::Ignore;
    }
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return DialEvent::Ignore;
    };
    match value.get("input").and_then(|v| v.as_str()) {
        Some("session") => match value.get("value").and_then(|v| v.as_str()) {
            Some("start") => match value
                .get("wheel")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|name| !name.is_empty())
            {
                Some(name) => DialEvent::SessionStartNamed(name.to_string()),
                None => DialEvent::SessionStart,
            },
            Some("end") => DialEvent::SessionEnd {
                angle: number(value.get("angle")),
                in_center: value
                    .get("in_center")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true),
            },
            _ => DialEvent::Ignore,
        },
        Some("pick") => match number(value.get("angle")) {
            Some(angle) => DialEvent::Pick {
                angle,
                in_center: value
                    .get("in_center")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
            },
            None => DialEvent::Ignore,
        },
        Some("pointer") => match number(value.get("angle")) {
            Some(angle) => DialEvent::Pointer {
                angle,
                in_center: value
                    .get("in_center")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true),
            },
            None => DialEvent::Ignore,
        },
        Some("center") => integer(value.get("value"))
            .map(DialEvent::Center)
            .unwrap_or(DialEvent::Ignore),
        Some("touch") => match value.get("value").and_then(|v| v.as_str()) {
            Some("toggle") => DialEvent::TouchToggle {
                wheel: match value
                    .get("wheel")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                {
                    None | Some("main") => None,
                    Some(name) => Some(name.to_string()),
                },
            },
            _ => DialEvent::Ignore,
        },
        _ => DialEvent::Ignore,
    }
}

fn number(value: Option<&Value>) -> Option<f32> {
    value.and_then(|v| v.as_f64()).map(|n| n as f32)
}

fn integer(value: Option<&Value>) -> Option<i64> {
    let value = value?;
    value
        .as_i64()
        .or_else(|| value.as_u64().map(|n| n as i64))
        .or_else(|| value.as_f64().map(|n| n as i64))
        .or_else(|| value.as_bool().map(|b| i64::from(b)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignores_enable_and_titles() {
        assert_eq!(parse(br#"{"enabled":true}"#), DialEvent::Ignore);
        assert_eq!(
            parse(br#"{"titles":["a"],"title":null}"#),
            DialEvent::Ignore
        );
        assert_eq!(
            parse(br#"{"value":12,"unit":"%","title":"Volume"}"#),
            DialEvent::Ignore
        );
    }

    #[test]
    fn parses_the_gesture() {
        assert_eq!(
            parse(b"{\"input\":\"session\",\"value\":\"start\"}\n"),
            DialEvent::SessionStart
        );
        assert_eq!(
            parse(br#"{"input":"session","value":"start","wheel":"draw","source":"pen"}"#),
            DialEvent::SessionStartNamed("draw".into())
        );
        assert_eq!(
            parse(br#"{"input":"pointer","angle":112.5,"in_center":false}"#),
            DialEvent::Pointer {
                angle: 112.5,
                in_center: false
            }
        );
        assert_eq!(
            parse(br#"{"input":"center","value":0}"#),
            DialEvent::Center(0)
        );
        assert_eq!(
            parse(br#"{"input":"pick","angle":20,"in_center":false}"#),
            DialEvent::Pick {
                angle: 20.0,
                in_center: false
            }
        );
        assert_eq!(
            parse(br#"{"input":"session","value":"end","angle":112.5,"in_center":false}"#),
            DialEvent::SessionEnd {
                angle: Some(112.5),
                in_center: false
            }
        );
        assert_eq!(
            parse(br#"{"input":"session","value":"end","in_center":true}"#),
            DialEvent::SessionEnd {
                angle: None,
                in_center: true
            }
        );
        assert_eq!(
            parse(br#"{"input":"touch","value":"toggle","wheel":"main"}"#),
            DialEvent::TouchToggle { wheel: None }
        );
        assert_eq!(
            parse(br#"{"input":"touch","value":"toggle","wheel":"pen"}"#),
            DialEvent::TouchToggle {
                wheel: Some("pen".into())
            }
        );
        assert_eq!(
            parse(br#"{"input":"touch","value":"nope"}"#),
            DialEvent::Ignore
        );
    }
}
