//! Wheel layers. A slice opens another layer, runs a command, or becomes a slider.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::Deserialize;

const TEMPLATE: &str = include_str!("../wheel.toml");

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Slider {
    pub min: i32,
    pub max: i32,
    pub value: i32,
    /// `{value}` is replaced with the current integer.
    pub command: String,
    pub read: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub label: String,
    pub icon: String,
    pub command: Option<String>,
    pub slider: Option<Slider>,
    pub children: Vec<Node>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WheelConfig {
    pub root: Node,
}

impl WheelConfig {
    pub fn load() -> Self {
        let path = config_path();
        if !path.exists() {
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            if let Err(err) = std::fs::write(&path, TEMPLATE) {
                eprintln!("quickdraw: could not write {}: {err}", path.display());
            } else {
                eprintln!("quickdraw: wrote {}", path.display());
            }
        }
        match std::fs::read_to_string(&path) {
            Ok(text) => match Self::parse(&text) {
                Ok(config) => config,
                Err(err) => {
                    eprintln!(
                        "quickdraw: {} ({err}), using the built-in wheel",
                        path.display()
                    );
                    Self::builtin()
                }
            },
            Err(err) => {
                eprintln!(
                    "quickdraw: {} ({err}), using the built-in wheel",
                    path.display()
                );
                Self::builtin()
            }
        }
    }

    /// `wheels/<name>.toml` beside the default wheel. A bad name or a
    /// missing file falls back to the default wheel.
    pub fn load_named(name: &str) -> Self {
        let Some(path) = wheel_path(name) else {
            eprintln!("quickdraw: ignoring wheel name {name:?}");
            return Self::load();
        };
        match std::fs::read_to_string(&path) {
            Ok(text) => match Self::parse(&text) {
                Ok(config) => config,
                Err(err) => {
                    eprintln!(
                        "quickdraw: {} ({err}), using the default wheel",
                        path.display()
                    );
                    Self::load()
                }
            },
            Err(err) => {
                eprintln!(
                    "quickdraw: {} ({err}), using the default wheel",
                    path.display()
                );
                Self::load()
            }
        }
    }

    pub fn builtin() -> Self {
        Self::parse(TEMPLATE).expect("built-in wheel")
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        let raw: RawFile = toml::from_str(text).map_err(|err| err.to_string())?;
        let mut stack = Vec::new();
        let children = raw
            .root
            .iter()
            .filter_map(|id| build_node(id, &raw.nodes, &mut stack))
            .collect();
        Ok(Self {
            root: Node {
                label: String::new(),
                icon: String::new(),
                command: None,
                slider: None,
                children,
            },
        })
    }

    pub fn node<'a>(&'a self, path: &[usize]) -> Option<&'a Node> {
        let mut node = &self.root;
        for &index in path {
            node = node.children.get(index)?;
        }
        Some(node)
    }

    pub fn children<'a>(&'a self, path: &[usize]) -> &'a [Node] {
        self.node(path)
            .map(|node| node.children.as_slice())
            .unwrap_or(&[])
    }
}

fn build_node(
    id: &str,
    nodes: &BTreeMap<String, RawNode>,
    stack: &mut Vec<String>,
) -> Option<Node> {
    if stack.iter().any(|seen| seen == id) {
        eprintln!("quickdraw: slice `{id}` refers to itself");
        return None;
    }
    let Some(raw) = nodes.get(id) else {
        eprintln!("quickdraw: missing slice `{id}`");
        return None;
    };
    stack.push(id.to_string());
    let children = raw
        .slices
        .iter()
        .filter_map(|child| build_node(child, nodes, stack))
        .collect::<Vec<_>>();
    stack.pop();
    let label = if raw.label.is_empty() {
        id.to_string()
    } else {
        raw.label.clone()
    };
    let slider = raw.slider.then(|| Slider::from_raw(raw));
    let children = if slider.is_some() {
        Vec::new()
    } else {
        children
    };
    let command = if slider.is_none() && children.is_empty() && !raw.command.trim().is_empty() {
        Some(raw.command.trim().to_string())
    } else {
        None
    };
    Some(Node {
        label,
        icon: raw.icon.clone(),
        command,
        slider,
        children,
    })
}

impl Slider {
    fn from_raw(raw: &RawNode) -> Self {
        let mut min = raw.min.unwrap_or(0);
        let mut max = raw.max.unwrap_or(100);
        if max < min {
            std::mem::swap(&mut min, &mut max);
        }
        if max == min {
            max = min.saturating_add(1);
        }
        let value = raw.value.unwrap_or(min + (max - min) / 2).clamp(min, max);
        let read = {
            let read = raw.read.trim();
            if read.is_empty() {
                None
            } else {
                Some(read.to_string())
            }
        };
        Self {
            min,
            max,
            value,
            command: raw.command.trim().to_string(),
            read,
        }
    }
}

fn wheel_path(name: &str) -> Option<PathBuf> {
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return None;
    }
    Some(config_dir().join("wheels").join(format!("{name}.toml")))
}

pub(crate) fn config_dir() -> PathBuf {
    config_path()
        .parent()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp/quickdraw"))
}

fn config_path() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    base.join("quickdraw").join("wheel.toml")
}

#[derive(Debug, Deserialize)]
struct RawFile {
    root: Vec<String>,
    #[serde(flatten)]
    nodes: BTreeMap<String, RawNode>,
}

#[derive(Debug, Deserialize)]
struct RawNode {
    #[serde(default)]
    label: String,
    #[serde(default)]
    icon: String,
    #[serde(default)]
    command: String,
    #[serde(default)]
    slices: Vec<String>,
    #[serde(default)]
    slider: bool,
    #[serde(default)]
    min: Option<i32>,
    #[serde(default)]
    max: Option<i32>,
    #[serde(default)]
    value: Option<i32>,
    #[serde(default)]
    read: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_nest_and_commands_stay_on_leaves() {
        let config = WheelConfig::parse(
            r#"
            root = ["volume", "more"]
            [volume]
            label = "Volume"
            icon = "volume"
            command = "true"
            [more]
            label = "More"
            icon = "lock"
            slices = ["example"]
            [example]
            label = "Example"
            command = "touch /tmp/x"
            "#,
        )
        .unwrap();
        assert_eq!(config.root.children.len(), 2);
        assert_eq!(config.root.children[0].command.as_deref(), Some("true"));
        assert!(config.root.children[1].command.is_none());
        assert_eq!(config.root.children[1].children[0].label, "Example");
        assert_eq!(config.children(&[]).len(), 2);
        assert_eq!(config.children(&[1]).len(), 1);
    }

    #[test]
    fn a_slider_is_not_a_command_or_a_folder() {
        let config = WheelConfig::parse(
            r#"
            root = ["light"]
            [light]
            label = "Light"
            slider = true
            min = 1
            max = 100
            command = "brightnessctl set {value}%"
            slices = ["nope"]
            "#,
        )
        .unwrap();
        let light = &config.root.children[0];
        assert!(light.command.is_none());
        assert!(light.children.is_empty());
        let slider = light.slider.as_ref().unwrap();
        assert_eq!(slider.min, 1);
        assert_eq!(slider.max, 100);
        assert_eq!(slider.command, "brightnessctl set {value}%");
    }
}
