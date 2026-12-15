//! Springs and which layer of the wheel is showing.

use crate::config::WheelConfig;
use crate::protocol::DialEvent;

pub const GAP_DEG: f32 = 3.4;

#[derive(Debug, Clone, Copy)]
pub struct Spring {
    pub value: f32,
    pub vel: f32,
    pub target: f32,
}

impl Spring {
    fn zero() -> Self {
        Self {
            value: 0.0,
            vel: 0.0,
            target: 0.0,
        }
    }
}

pub fn slice_index(angle: f32, count: usize) -> Option<usize> {
    if count == 0 {
        return None;
    }
    let mut normalized = angle % 360.0;
    if normalized < 0.0 {
        normalized += 360.0;
    }
    let step = 360.0 / count as f32;
    Some(((normalized / step) as usize) % count)
}

/// Start, end, and bisector in dial degrees. 0 is up, clockwise.
pub fn slice_arc(index: usize, count: usize) -> (f32, f32, f32) {
    let step = 360.0 / count.max(1) as f32;
    let gap = GAP_DEG.min(step * 0.35);
    let start = index as f32 * step + gap / 2.0;
    let end = (index as f32 + 1.0) * step - gap / 2.0;
    let bisector = index as f32 * step + step / 2.0;
    (start, end, bisector)
}

fn step_spring(spring: &mut Spring, dt: f32, stiffness: f32, damping: f32) {
    let accel = (spring.target - spring.value) * stiffness - spring.vel * damping;
    spring.vel += accel * dt;
    spring.value += spring.vel * dt;
}

fn settled(spring: &Spring) -> bool {
    (spring.target - spring.value).abs() < 0.004 && spring.vel.abs() < 0.004
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Phase {
    Idle,
    Open,
    Confirm {
        left: f32,
    },
    /// Finger is up on a nested layer. The wheel stays until the next press.
    Waiting,
    Close,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Pending {
    None,
    Enter(usize),
    Run(String),
    Dismiss,
}

struct ActiveSlider {
    min: i32,
    max: i32,
    value: f32,
    sent: Option<i32>,
    grab: Option<f32>,
    moved: bool,
    command: String,
    read: Option<String>,
}

pub struct WheelModel {
    config: WheelConfig,
    path: Vec<usize>,
    pub phase: Phase,
    pub open: Spring,
    pub pops: Vec<Spring>,
    pub selected: Option<usize>,
    pub confirm_index: Option<usize>,
    pending: Pending,
    ready_command: Option<String>,
    slider: Option<ActiveSlider>,
}

impl WheelModel {
    pub fn new() -> Self {
        Self::from_config(WheelConfig::builtin())
    }

    pub fn from_config(config: WheelConfig) -> Self {
        let mut model = Self {
            config,
            path: Vec::new(),
            phase: Phase::Idle,
            open: Spring::zero(),
            pops: Vec::new(),
            selected: None,
            confirm_index: None,
            pending: Pending::None,
            ready_command: None,
            slider: None,
        };
        model.sync_pops();
        model
    }

    /// Re-read the wheel file. Only meaningful while nothing is showing.
    pub fn reload(&mut self) {
        if !self.is_idle() {
            return;
        }
        *self = Self::from_config(WheelConfig::load());
    }

    /// Open a named wheel file. Only meaningful while nothing is showing.
    pub fn load_named(&mut self, name: &str) {
        if !self.is_idle() {
            return;
        }
        *self = Self::from_config(WheelConfig::load_named(name));
    }

    pub fn is_idle(&self) -> bool {
        matches!(self.phase, Phase::Idle)
    }

    pub fn wants_frames(&self) -> bool {
        !self.is_idle()
    }

    pub fn len(&self) -> usize {
        self.config.children(&self.path).len()
    }

    pub fn slice(&self, index: usize) -> Option<(&str, &str, bool)> {
        self.config.children(&self.path).get(index).map(|node| {
            (
                node.label.as_str(),
                node.icon.as_str(),
                !node.children.is_empty() || node.slider.is_some(),
            )
        })
    }

    /// Label, shown integer, and fill from 0 to 1 while a slider layer is open.
    pub fn gauge(&self) -> Option<(&str, i32, f32)> {
        let slider = self.slider.as_ref()?;
        let label = self
            .config
            .node(&self.path)
            .map(|node| node.label.as_str())
            .unwrap_or("");
        let shown = slider.value.round() as i32;
        let span = (slider.max - slider.min).max(1) as f32;
        let fraction = ((slider.value - slider.min as f32) / span).clamp(0.0, 1.0);
        Some((label, shown, fraction))
    }

    pub fn take_read(&mut self) -> Option<String> {
        self.slider.as_mut().and_then(|slider| slider.read.take())
    }

    /// A late reading of the real device. Ignored once the finger has moved.
    pub fn set_slider_reading(&mut self, raw: i32) {
        let Some(slider) = self.slider.as_mut() else {
            return;
        };
        if slider.moved {
            return;
        }
        slider.value = raw.clamp(slider.min, slider.max) as f32;
        slider.sent = Some(slider.value.round() as i32);
    }

    pub fn take_command(&mut self) -> Option<String> {
        self.ready_command.take()
    }

    pub fn handle(&mut self, event: DialEvent) {
        match event {
            DialEvent::Ignore | DialEvent::TouchToggle { .. } => {}
            DialEvent::SessionStart | DialEvent::SessionStartNamed(_) => {
                if self.is_idle() {
                    self.path.clear();
                    self.slider = None;
                    self.sync_pops();
                    self.open = Spring::zero();
                }
                self.phase = Phase::Open;
                self.open.target = 1.0;
                self.selected = None;
                self.confirm_index = None;
                self.pending = Pending::None;
                if let Some(slider) = self.slider.as_mut() {
                    slider.grab = None;
                }
            }
            DialEvent::Pointer { angle, in_center } => {
                if self.phase != Phase::Open {
                    return;
                }
                if self.slider.is_some() {
                    if in_center {
                        if let Some(slider) = self.slider.as_mut() {
                            slider.grab = None;
                        }
                    } else {
                        self.drag_slider(angle);
                    }
                    return;
                }
                self.selected = if in_center {
                    None
                } else {
                    slice_index(angle, self.len())
                };
            }
            DialEvent::Pick { .. } => {}
            DialEvent::Center(value) => {
                if self.phase != Phase::Open {
                    return;
                }
                if value == 1 {
                    self.selected = None;
                    if let Some(slider) = self.slider.as_mut() {
                        slider.grab = None;
                    }
                }
            }
            DialEvent::SessionEnd { angle, in_center } => {
                if self.is_idle() || matches!(self.phase, Phase::Close) {
                    return;
                }
                if self.slider.is_some() {
                    if let Some(slider) = self.slider.as_mut() {
                        slider.grab = None;
                    }
                    if in_center || angle.is_none() {
                        self.dismiss();
                    } else {
                        self.phase = Phase::Waiting;
                        self.selected = None;
                        self.confirm_index = None;
                    }
                    return;
                }
                let on_slice = !in_center && angle.is_some();
                let index = angle.and_then(|angle| slice_index(angle, self.len()));
                if on_slice {
                    if let Some(index) = index {
                        self.arm(index);
                        return;
                    }
                }
                self.dismiss();
            }
        }
    }

    /// A pen tap. A nested slice opens and the wheel stays up. A command
    /// runs and the wheel closes. The hub throws the stack away.
    /// `true` means the wheel is still open.
    pub fn pick(&mut self, angle: f32, in_center: bool) -> bool {
        if self.is_idle() || matches!(self.phase, Phase::Close | Phase::Confirm { .. }) {
            return matches!(self.phase, Phase::Confirm { .. });
        }
        if matches!(self.phase, Phase::Waiting) {
            self.phase = Phase::Open;
        }
        if self.slider.is_some() {
            if in_center {
                self.dismiss();
                return false;
            }
            return true;
        }
        if in_center {
            self.dismiss();
            return false;
        }
        let Some(index) = slice_index(angle, self.len()) else {
            self.dismiss();
            return false;
        };
        let Some(node) = self.config.children(&self.path).get(index).cloned() else {
            self.dismiss();
            return false;
        };
        if node.slider.is_some() || !node.children.is_empty() {
            self.path.push(index);
            self.sync_pops();
            self.selected = None;
            self.confirm_index = None;
            self.pending = Pending::None;
            self.phase = Phase::Open;
            self.open.target = 1.0;
            self.arm_slider();
            return true;
        }
        if let Some(command) = node.command {
            self.ready_command = Some(command);
            self.selected = Some(index);
            self.confirm_index = Some(index);
            self.phase = Phase::Close;
            self.open.target = 0.0;
            return false;
        }
        self.dismiss();
        false
    }

    fn arm(&mut self, index: usize) {
        let node = match self.config.children(&self.path).get(index) {
            Some(node) => node,
            None => {
                self.dismiss();
                return;
            }
        };
        self.selected = Some(index);
        self.confirm_index = Some(index);
        if node.slider.is_some() || !node.children.is_empty() {
            self.pending = Pending::Enter(index);
            self.phase = Phase::Confirm { left: 0.12 };
        } else if let Some(command) = node.command.clone() {
            self.pending = Pending::Run(command);
            self.phase = Phase::Confirm { left: 0.12 };
        } else {
            self.pending = Pending::Dismiss;
            self.phase = Phase::Confirm { left: 0.12 };
        }
    }

    fn dismiss(&mut self) {
        self.pending = Pending::Dismiss;
        self.selected = None;
        self.confirm_index = None;
        self.phase = Phase::Close;
        self.open.target = 0.0;
    }

    /// Step the springs. Returns whether another frame is needed.
    pub fn tick(&mut self, dt: f32) -> bool {
        if let Phase::Confirm { left } = &mut self.phase {
            *left -= dt;
            if *left <= 0.0 {
                self.finish_confirm();
            }
        }
        let closing = matches!(self.phase, Phase::Close);
        step_spring(
            &mut self.open,
            dt,
            if closing { 520.0 } else { 240.0 },
            if closing { 32.0 } else { 15.5 },
        );
        let held = match self.phase {
            Phase::Confirm { .. } | Phase::Close => self.confirm_index,
            _ => self.selected,
        };
        for (index, pop) in self.pops.iter_mut().enumerate() {
            pop.target = if Some(index) == held { 1.0 } else { 0.0 };
            step_spring(pop, dt, 340.0, 18.0);
        }
        if matches!(self.phase, Phase::Close)
            && settled(&self.open)
            && self.open.value < 0.02
            && self.pops.iter().all(settled)
        {
            let config = self.config.clone();
            *self = Self::from_config(config);
            return false;
        }
        match self.phase {
            Phase::Idle => false,
            Phase::Confirm { .. } => true,
            Phase::Open | Phase::Waiting | Phase::Close => {
                !settled(&self.open) || self.pops.iter().any(|pop| !settled(pop))
            }
        }
    }

    fn finish_confirm(&mut self) {
        let pending = std::mem::replace(&mut self.pending, Pending::None);
        match pending {
            Pending::Enter(index) => {
                self.path.push(index);
                self.sync_pops();
                self.selected = None;
                self.confirm_index = None;
                self.phase = Phase::Waiting;
                self.open.value = 0.5;
                self.open.vel = 0.0;
                self.open.target = 1.0;
                self.arm_slider();
            }
            Pending::Run(command) => {
                self.ready_command = Some(command);
                self.phase = Phase::Close;
                self.open.target = 0.0;
            }
            Pending::Dismiss | Pending::None => {
                self.selected = None;
                self.confirm_index = None;
                self.phase = Phase::Close;
                self.open.target = 0.0;
            }
        }
    }

    fn sync_pops(&mut self) {
        self.pops = vec![Spring::zero(); self.len()];
    }

    fn arm_slider(&mut self) {
        let Some(spec) = self
            .config
            .node(&self.path)
            .and_then(|node| node.slider.clone())
        else {
            self.slider = None;
            return;
        };
        self.slider = Some(ActiveSlider {
            min: spec.min,
            max: spec.max,
            value: spec.value as f32,
            sent: None,
            grab: None,
            moved: false,
            command: spec.command,
            read: spec.read,
        });
    }

    fn drag_slider(&mut self, angle: f32) {
        let Some(slider) = self.slider.as_mut() else {
            return;
        };
        let Some(previous) = slider.grab else {
            slider.grab = Some(angle);
            return;
        };
        let mut delta = angle - previous;
        if delta > 180.0 {
            delta -= 360.0;
        } else if delta < -180.0 {
            delta += 360.0;
        }
        slider.grab = Some(angle);
        if delta.abs() < 0.05 {
            return;
        }
        let span = (slider.max - slider.min) as f32;
        slider.value =
            (slider.value + delta / 360.0 * span).clamp(slider.min as f32, slider.max as f32);
        slider.moved = true;
        let shown = slider.value.round() as i32;
        if slider.sent == Some(shown) || slider.command.is_empty() {
            return;
        }
        slider.sent = Some(shown);
        self.ready_command = Some(slider.command.replace("{value}", &shown.to_string()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model() -> WheelModel {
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
    fn a_tap_runs_a_command_and_a_nested_slice_stays_open() {
        let mut wheel = model();
        wheel.handle(DialEvent::SessionStart);
        assert!(!wheel.pick(10.0, false), "a command closes");
        assert_eq!(wheel.take_command().as_deref(), Some("echo volume"));
        let mut nested = model();
        nested.handle(DialEvent::SessionStart);
        assert!(nested.pick(200.0, false), "a folder stays open");
        assert!(nested.take_command().is_none());
        assert_eq!(nested.slice(0).map(|slice| slice.0), Some("Example"));
        assert!(!nested.pick(10.0, false), "the nested command closes");
        assert_eq!(nested.take_command().as_deref(), Some("echo example"));
    }

    #[test]
    fn a_tap_in_the_hub_closes() {
        let mut wheel = model();
        wheel.handle(DialEvent::SessionStart);
        assert!(!wheel.pick(10.0, true));
        assert!(wheel.take_command().is_none());
        assert!(wheel.is_idle() || matches!(wheel.phase, Phase::Close));
    }

    #[test]
    fn slice_index_is_clockwise_from_the_top() {
        assert_eq!(slice_index(0.0, 8), Some(0));
        assert_eq!(slice_index(44.9, 8), Some(0));
        assert_eq!(slice_index(45.0, 8), Some(1));
        assert_eq!(slice_index(112.5, 8), Some(2));
        assert_eq!(slice_index(359.0, 8), Some(7));
        assert_eq!(slice_index(-1.0, 8), Some(7));
        assert_eq!(slice_index(10.0, 0), None);
    }

    #[test]
    fn leaving_the_hub_does_not_close() {
        let mut model = model();
        model.handle(DialEvent::SessionStart);
        model.handle(DialEvent::Pointer {
            angle: 10.0,
            in_center: true,
        });
        assert_eq!(model.selected, None);
        model.handle(DialEvent::Center(0));
        assert_eq!(model.phase, Phase::Open);
        assert_eq!(model.open.target, 1.0);
    }

    #[test]
    fn center_tap_resets_and_closes() {
        let mut model = model();
        model.handle(DialEvent::SessionStart);
        model.handle(DialEvent::SessionEnd {
            angle: Some(270.0),
            in_center: false,
        });
        for _ in 0..20 {
            model.tick(1.0 / 60.0);
        }
        assert_eq!(model.phase, Phase::Waiting);
        assert_eq!(model.slice(0).map(|slice| slice.0), Some("Example"));
        model.handle(DialEvent::SessionStart);
        assert_eq!(model.phase, Phase::Open);
        assert_eq!(model.slice(0).map(|slice| slice.0), Some("Example"));
        model.handle(DialEvent::SessionEnd {
            angle: Some(0.0),
            in_center: true,
        });
        assert_eq!(model.phase, Phase::Close);
        for _ in 0..180 {
            if model.is_idle() {
                break;
            }
            model.tick(1.0 / 60.0);
        }
        assert!(model.is_idle());
        assert_eq!(model.slice(0).map(|slice| slice.0), Some("Volume"));
    }

    #[test]
    fn release_on_a_folder_opens_it_and_waits() {
        let mut model = model();
        model.handle(DialEvent::SessionStart);
        model.handle(DialEvent::SessionEnd {
            angle: Some(270.0),
            in_center: false,
        });
        assert!(matches!(model.phase, Phase::Confirm { .. }));
        for _ in 0..20 {
            model.tick(1.0 / 60.0);
        }
        assert_eq!(model.phase, Phase::Waiting);
        assert_eq!(model.len(), 1);
        assert!(model.take_command().is_none());
    }

    #[test]
    fn release_on_a_command_queues_it_and_closes() {
        let mut model = model();
        model.handle(DialEvent::SessionStart);
        model.handle(DialEvent::SessionEnd {
            angle: Some(10.0),
            in_center: false,
        });
        for _ in 0..20 {
            model.tick(1.0 / 60.0);
        }
        assert!(matches!(model.phase, Phase::Close | Phase::Idle));
        assert_eq!(model.take_command().as_deref(), Some("echo volume"));
    }

    #[test]
    fn a_slider_follows_the_finger_and_stays_open() {
        let mut model = WheelModel::from_config(
            WheelConfig::parse(
                r#"
                root = ["light"]
                [light]
                label = "Light"
                slider = true
                min = 0
                max = 100
                value = 10
                command = "echo {value}"
                "#,
            )
            .unwrap(),
        );
        model.handle(DialEvent::SessionStart);
        model.handle(DialEvent::SessionEnd {
            angle: Some(10.0),
            in_center: false,
        });
        for _ in 0..20 {
            model.tick(1.0 / 60.0);
        }
        assert_eq!(model.phase, Phase::Waiting);
        assert_eq!(model.gauge().map(|gauge| gauge.1), Some(10));
        assert!(model.take_command().is_none());
        model.handle(DialEvent::SessionStart);
        model.handle(DialEvent::Pointer {
            angle: 0.0,
            in_center: false,
        });
        model.handle(DialEvent::Pointer {
            angle: 36.0,
            in_center: false,
        });
        assert_eq!(model.gauge().map(|gauge| gauge.1), Some(20));
        assert_eq!(model.take_command().as_deref(), Some("echo 20"));
        model.handle(DialEvent::SessionEnd {
            angle: Some(36.0),
            in_center: false,
        });
        assert_eq!(model.phase, Phase::Waiting);
        model.handle(DialEvent::SessionStart);
        model.handle(DialEvent::SessionEnd {
            angle: Some(0.0),
            in_center: true,
        });
        assert_eq!(model.phase, Phase::Close);
    }
}
