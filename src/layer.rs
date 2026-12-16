//! Centered overlay. The dial stays click-through. A touch session captures the
//! wheel, and the frame clock runs only while it moves.

use std::io::ErrorKind;
use std::os::unix::net::UnixDatagram;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

use calloop::channel::{self, Sender};

use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState, FrameCallbackData};
use smithay_client_toolkit::output::{OutputHandler, OutputInfo, OutputState};
use smithay_client_toolkit::reexports::calloop::{
    generic::Generic, EventLoop, Interest, LoopSignal, Mode, PostAction,
};
use smithay_client_toolkit::reexports::calloop_wayland_source::WaylandSource;
use smithay_client_toolkit::reexports::client::globals::registry_queue_init;
use smithay_client_toolkit::reexports::client::protocol::{
    wl_output, wl_pointer, wl_region, wl_seat, wl_shm, wl_surface, wl_touch,
};
use smithay_client_toolkit::reexports::client::{Connection, Proxy, QueueHandle};
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::seat::pointer::{
    CursorIcon, PointerEvent, PointerEventKind, PointerHandler, ThemeSpec, ThemedPointer, BTN_LEFT,
};
use smithay_client_toolkit::seat::touch::TouchHandler;
use smithay_client_toolkit::seat::{Capability, SeatHandler, SeatState};
use smithay_client_toolkit::shell::wlr_layer::{
    Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
    LayerSurfaceConfigure,
};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shm::{slot::SlotPool, Shm, ShmHandler};
use smithay_client_toolkit::{delegate_registry, dispatch2::Dispatch2, registry_handlers};
use wayland_protocols::wp::fractional_scale::v1::client::{
    wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
    wp_fractional_scale_v1::{self, WpFractionalScaleV1},
};
use wayland_protocols::wp::viewporter::client::{
    wp_viewport::WpViewport, wp_viewporter::WpViewporter,
};

use crate::model::WheelModel;
use crate::paint::{self, SIZE};
use crate::protocol::{self, DialEvent};

const SOCK_PATH: &str = "/tmp/dialpad.sock";
/// Disk that covers a fully popped slice, inside the 720px surface.
const HIT_RADIUS: f32 = 280.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Contact {
    Pointer,
    Touch(i32),
}

struct Drag {
    contact: Contact,
    angle: f32,
    in_center: bool,
}

pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    let conn = Connection::connect_to_env()?;
    let (globals, mut event_queue) = registry_queue_init(&conn)?;
    let qh = event_queue.handle();
    let mut event_loop: EventLoop<App> = EventLoop::try_new()?;
    let (reading_tx, reading_rx) = channel::channel();
    let (command_tx, command_rx) = channel::channel();
    let mut app = App::new(&globals, qh, reading_tx, command_tx)?;
    event_queue.roundtrip(&mut app)?;
    app.ensure_layer();
    app.signal = Some(event_loop.get_signal());

    let handle = event_loop.handle();
    WaylandSource::new(conn, event_queue)
        .insert(handle.clone())
        .map_err(|err| format!("wayland source: {err}"))?;

    let socket = bind_socket()?;
    app.owns_socket = true;
    handle
        .insert_source(
            Generic::new(socket, Interest::READ, Mode::Level),
            |_readiness, socket, app| {
                app.drain_socket(socket.as_ref());
                Ok(PostAction::Continue)
            },
        )
        .map_err(|err| format!("socket source: {err}"))?;

    handle
        .insert_source(reading_rx, |event, _, app| {
            if let channel::Event::Msg(value) = event {
                app.note_reading(value);
            }
        })
        .map_err(|err| format!("reading source: {err}"))?;
    handle
        .insert_source(command_rx, |event, _, app| {
            if let channel::Event::Msg(()) = event {
                app.command_finished();
            }
        })
        .map_err(|err| format!("command source: {err}"))?;

    eprintln!("quickdraw: listening on {SOCK_PATH}");
    event_loop.run(None, &mut app, |_| {})?;
    Ok(())
}

fn bind_socket() -> std::io::Result<UnixDatagram> {
    let _ = std::fs::remove_file(SOCK_PATH);
    let socket = UnixDatagram::bind(SOCK_PATH)?;
    socket.set_nonblocking(true)?;
    Ok(socket)
}

struct App {
    registry_state: RegistryState,
    output_state: OutputState,
    compositor: CompositorState,
    layer_shell: LayerShell,
    shm: Shm,
    pool: SlotPool,
    qh: QueueHandle<App>,
    layer: Option<LayerSurface>,
    output: Option<wl_output::WlOutput>,
    viewporter: Option<WpViewporter>,
    viewport: Option<WpViewport>,
    fractional_manager: Option<WpFractionalScaleManagerV1>,
    fractional: Option<WpFractionalScaleV1>,
    have_fractional: bool,
    scale: f32,
    logical_output: (i32, i32),
    configured: bool,
    first_configure: bool,
    frame_pending: bool,
    last_tick: Option<Instant>,
    model: WheelModel,
    font: ab_glyph::FontVec,
    signal: Option<LoopSignal>,
    owns_socket: bool,
    exit: bool,
    reading_tx: Sender<i32>,
    command_tx: Sender<()>,
    pending_command: Option<String>,
    command_busy: bool,
    seat_state: SeatState,
    pointer: Option<ThemedPointer>,
    touch_seat: Option<wl_touch::WlTouch>,
    /// The bar button opened this wheel. Capture drops when it goes idle.
    touch: bool,
    drag: Option<Drag>,
    /// A contact that started outside the hub. It never selects.
    ignored: Option<Contact>,
    haptics: crate::haptics::Haptics,
    /// Stops the digitizer reader started for a touch wheel.
    pen_aim_stop: Option<Arc<AtomicBool>>,
}

impl App {
    fn new(
        globals: &smithay_client_toolkit::reexports::client::globals::GlobalList,
        qh: QueueHandle<App>,
        reading_tx: Sender<i32>,
        command_tx: Sender<()>,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let compositor = CompositorState::bind(globals, &qh)?;
        let layer_shell = LayerShell::bind(globals, &qh)?;
        let shm = Shm::bind(globals, &qh)?;
        let pool = SlotPool::new(1080 * 1080 * 4 * 2, &shm)?;
        let viewporter: Option<WpViewporter> = globals.bind(&qh, 1..=1, ()).ok();
        let fractional_manager: Option<WpFractionalScaleManagerV1> =
            globals.bind(&qh, 1..=1, ()).ok();
        let seat_state = SeatState::new(globals, &qh);
        Ok(Self {
            registry_state: RegistryState::new(globals),
            output_state: OutputState::new(globals, &qh),
            compositor,
            layer_shell,
            shm,
            pool,
            qh,
            layer: None,
            output: None,
            viewporter,
            viewport: None,
            fractional_manager,
            fractional: None,
            have_fractional: false,
            scale: 1.0,
            logical_output: (1920, 1200),
            configured: false,
            first_configure: true,
            frame_pending: false,
            last_tick: None,
            model: WheelModel::from_config(crate::config::WheelConfig::load()),
            font: paint::load_font().map_err(|err| -> Box<dyn std::error::Error> { err.into() })?,
            signal: None,
            owns_socket: false,
            exit: false,
            reading_tx,
            command_tx,
            pending_command: None,
            command_busy: false,
            seat_state,
            pointer: None,
            touch_seat: None,
            touch: false,
            drag: None,
            ignored: None,
            haptics: crate::haptics::Haptics::spawn(),
            pen_aim_stop: None,
        })
    }

    fn ensure_layer(&mut self) {
        if self.layer.is_some() {
            return;
        }
        let Some(output) = self.pick_output() else {
            return;
        };
        self.output = Some(output.clone());
        self.read_output_size();
        let qh = self.qh.clone();
        let surface = self.compositor.create_surface(&qh);
        clear_input(&self.compositor, &surface, &qh);
        let layer = self.layer_shell.create_layer_surface(
            &qh,
            surface,
            Layer::Overlay,
            Some("quickdraw"),
            Some(&output),
        );
        layer.set_anchor(Anchor::TOP | Anchor::LEFT);
        layer.set_keyboard_interactivity(KeyboardInteractivity::None);
        layer.set_exclusive_zone(-1);
        layer.set_size(SIZE, SIZE);
        self.apply_margin(&layer);
        self.bind_scale(layer.wl_surface());
        layer.commit();
        self.layer = Some(layer);
    }

    fn pick_output(&self) -> Option<wl_output::WlOutput> {
        let mut fallback = None;
        for output in self.output_state.outputs() {
            let name = self.output_state.info(&output).and_then(|info| info.name);
            if name.as_deref() == Some("eDP-1") {
                return Some(output.clone());
            }
            if fallback.is_none() {
                fallback = Some(output.clone());
            }
        }
        fallback
    }

    fn read_output_size(&mut self) {
        let Some(output) = self.output.clone() else {
            return;
        };
        let Some(info) = self.output_state.info(&output) else {
            return;
        };
        if let Some(size) = logical_size(&info) {
            self.logical_output = size;
        }
        if !self.have_fractional && info.scale_factor > 0 {
            self.scale = info.scale_factor as f32;
        }
    }

    fn apply_margin(&self, layer: &LayerSurface) {
        let (width, height) = self.logical_output;
        let left = ((width - SIZE as i32) / 2).max(0);
        let top = ((height - SIZE as i32) / 2).max(0);
        layer.set_margin(top, 0, 0, left);
    }

    fn bind_scale(&mut self, surface: &wl_surface::WlSurface) {
        let qh = self.qh.clone();
        if let Some(manager) = &self.fractional_manager {
            self.fractional = Some(manager.get_fractional_scale(surface, &qh, ()));
        }
        if let Some(viewporter) = &self.viewporter {
            self.viewport = Some(viewporter.get_viewport(surface, &qh, ()));
        }
    }

    fn reposition(&mut self) {
        if self.layer.is_none() {
            self.ensure_layer();
            return;
        }
        let before = self.logical_output;
        self.read_output_size();
        if self.logical_output == before {
            return;
        }
        let (width, height) = self.logical_output;
        eprintln!(
            "quickdraw: output logical {width}x{height} scale {:.2}",
            self.scale
        );
        if let Some(layer) = &self.layer {
            self.apply_margin(layer);
            if self.configured {
                layer.commit();
            }
        }
    }

    fn note_scale(&mut self, scale: f32) {
        if !scale.is_finite() || scale <= 0.0 || (self.scale - scale).abs() < 0.01 {
            return;
        }
        self.scale = scale;
        eprintln!("quickdraw: scale {scale:.2}");
        if self.configured && !self.frame_pending {
            self.present(false);
        }
    }

    fn drain_socket(&mut self, socket: &UnixDatagram) {
        let mut buf = [0u8; 8192];
        let mut any = false;
        loop {
            match socket.recv(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    self.apply_event(protocol::parse(&buf[..n]));
                    any = true;
                }
                Err(err)
                    if err.kind() == ErrorKind::WouldBlock
                        || err.kind() == ErrorKind::Interrupted =>
                {
                    break
                }
                Err(err) => {
                    eprintln!("quickdraw: socket: {err}");
                    break;
                }
            }
        }
        if any {
            self.flush_input();
        }
    }

    fn apply_event(&mut self, event: DialEvent) {
        if let DialEvent::TouchToggle { wheel } = event {
            self.toggle_touch(wheel);
            return;
        }
        if matches!(event, DialEvent::Ignore) && self.model.is_idle() {
            return;
        }
        if let DialEvent::Pick { angle, in_center } = event {
            let stay = self.model.pick(angle, in_center);
            self.haptics.play(if in_center { "click" } else { "success" });
            reply_pen(stay);
            self.flush_input();
            return;
        }
        match &event {
            DialEvent::SessionStart if self.model.is_idle() => self.model.reload(),
            DialEvent::SessionStartNamed(name) if self.model.is_idle() => {
                self.model.load_named(name);
            }
            _ => {}
        }
        let prev_selected = self.model.selected;
        self.model.handle(event);
        if crate::pen::active()
            && self.model.selected.is_some()
            && self.model.selected != prev_selected
        {
            self.haptics.play("click");
        }
    }

    /// One paint and one command for the whole burst, so the ring shows the latest angle.
    fn flush_input(&mut self) {
        self.spawn_ready();
        self.spawn_read();
        if !self.configured || self.frame_pending {
            return;
        }
        if self.model.wants_frames() {
            let moving = self.advance();
            self.present(moving);
        }
    }

    fn spawn_ready(&mut self) {
        if let Some(command) = self.model.take_command() {
            self.pending_command = Some(command);
        }
        self.launch_command();
    }

    fn launch_command(&mut self) {
        if self.command_busy {
            return;
        }
        let Some(command) = self.pending_command.take() else {
            return;
        };
        self.command_busy = true;
        let sender = self.command_tx.clone();
        std::thread::spawn(move || {
            match Command::new("sh")
                .arg("-c")
                .arg(&command)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
            {
                Ok(status) if status.success() => {}
                Ok(status) => eprintln!("quickdraw: {command}: {status}"),
                Err(err) => eprintln!("quickdraw: {command}: {err}"),
            }
            let _ = sender.send(());
        });
    }

    fn command_finished(&mut self) {
        self.command_busy = false;
        self.launch_command();
    }

    fn spawn_read(&mut self) {
        let Some(read) = self.model.take_read() else {
            return;
        };
        let sender = self.reading_tx.clone();
        std::thread::spawn(move || {
            let Ok(output) = Command::new("sh")
                .arg("-c")
                .arg(&read)
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
            else {
                return;
            };
            let text = String::from_utf8_lossy(&output.stdout);
            let digits: String = text
                .chars()
                .skip_while(|ch| !ch.is_ascii_digit())
                .take_while(|ch| ch.is_ascii_digit())
                .collect();
            if let Ok(value) = digits.parse::<i32>() {
                let _ = sender.send(value);
            }
        });
    }

    fn note_reading(&mut self, value: i32) {
        self.model.set_slider_reading(value);
        if self.configured && !self.frame_pending && self.model.wants_frames() {
            self.present(false);
        }
    }

    fn advance(&mut self) -> bool {
        let now = Instant::now();
        let dt = match self.last_tick {
            Some(then) => now.duration_since(then).as_secs_f32().clamp(0.0, 0.05),
            None => 1.0 / 120.0,
        };
        self.last_tick = Some(now);
        let moving = self.model.tick(dt);
        self.spawn_ready();
        self.spawn_read();
        if !moving {
            self.last_tick = None;
        }
        moving
    }

    fn toggle_touch(&mut self, wheel: Option<String>) {
        let showing = self.touch || !self.model.is_idle() || crate::pen::active();
        if showing {
            if crate::pen::active() {
                crate::pen::request_close();
            }
            self.touch = false;
            self.drag = None;
            self.ignored = None;
            if !self.model.is_idle() {
                self.model.handle(DialEvent::SessionEnd {
                    angle: None,
                    in_center: true,
                });
            }
            self.stop_pen_aim();
            eprintln!("quickdraw: touch wheel off");
            return;
        }
        self.touch = true;
        self.drag = None;
        self.ignored = None;
        match wheel {
            Some(name) => {
                self.model.load_named(&name);
                self.model.handle(DialEvent::SessionStartNamed(name));
            }
            None => {
                self.model.reload();
                self.model.handle(DialEvent::SessionStart);
            }
        }
        self.start_pen_aim();
        eprintln!("quickdraw: touch wheel on");
    }

    fn start_pen_aim(&mut self) {
        self.stop_pen_aim();
        if crate::pen::active() {
            return;
        }
        let stop = Arc::new(AtomicBool::new(false));
        crate::pen::spawn_touch_aim(stop.clone());
        self.pen_aim_stop = Some(stop);
    }

    fn stop_pen_aim(&mut self) {
        if let Some(stop) = self.pen_aim_stop.take() {
            stop.store(true, Ordering::Relaxed);
        }
    }

    fn on_layer(&self, surface: &wl_surface::WlSurface) -> bool {
        self.layer
            .as_ref()
            .is_some_and(|layer| layer.wl_surface() == surface)
    }

    fn contact_down(&mut self, contact: Contact, x: f64, y: f64) {
        if !self.touch || self.drag.is_some() || self.ignored.is_some() {
            return;
        }
        let (angle, in_center) = crate::touch::aim(x, y);
        if !in_center || !crate::touch::begin(&mut self.model) {
            if !in_center {
                self.ignored = Some(contact);
            }
            return;
        }
        self.drag = Some(Drag {
            contact,
            angle,
            in_center,
        });
        self.model.handle(DialEvent::Pointer { angle, in_center });
        self.flush_input();
    }

    fn contact_motion(&mut self, contact: Contact, x: f64, y: f64) {
        let armed = self
            .drag
            .as_ref()
            .is_some_and(|drag| drag.contact == contact);
        if !armed {
            return;
        }
        if outside_disk(x, y) {
            self.drag = None;
            self.model.handle(DialEvent::Center(1));
            self.flush_input();
            return;
        }
        let (angle, in_center) = crate::touch::aim(x, y);
        if let Some(drag) = self.drag.as_mut() {
            drag.angle = angle;
            drag.in_center = in_center;
        }
        self.model.handle(DialEvent::Pointer { angle, in_center });
        self.flush_input();
    }

    fn contact_up(&mut self, contact: Contact, pos: Option<(f64, f64)>) {
        if self.ignored == Some(contact) {
            self.ignored = None;
            return;
        }
        let Some(drag) = self.drag.take() else {
            return;
        };
        if drag.contact != contact {
            self.drag = Some(drag);
            return;
        }
        let (angle, in_center) = match pos {
            Some((x, y)) if !outside_disk(x, y) => crate::touch::aim(x, y),
            Some(_) => {
                self.model.handle(DialEvent::Center(1));
                self.flush_input();
                return;
            }
            None => (drag.angle, drag.in_center),
        };
        crate::touch::release(&mut self.model, angle, in_center);
        self.flush_input();
    }

    /// The finger left the surface or the compositor cancelled the touch.
    /// Clear the highlight and leave the wheel up.
    fn contact_cancel(&mut self, contact: Contact) {
        if self.ignored == Some(contact) {
            self.ignored = None;
            return;
        }
        if self
            .drag
            .as_ref()
            .is_some_and(|drag| drag.contact == contact)
        {
            self.drag = None;
            self.model.handle(DialEvent::Center(1));
            self.flush_input();
        }
    }

    /// The pen wheel takes every click on the surface, so a tap on a slice
    /// does not also land in the window underneath. A touch session takes
    /// the wheel disk only. The dial wheel stays click-through.
    fn sync_input(&self) {
        let Some(layer) = &self.layer else {
            return;
        };
        let surface = layer.wl_surface();
        if crate::pen::active() {
            surface.set_input_region(None);
        } else if self.touch {
            set_disk_input(&self.compositor, surface, &self.qh);
        } else {
            clear_input(&self.compositor, surface, &self.qh);
        }
    }

    fn present(&mut self, request_frame: bool) {
        if self.touch && self.model.is_idle() {
            self.touch = false;
            self.drag = None;
            self.ignored = None;
            self.stop_pen_aim();
        }
        self.sync_input();
        let qh = self.qh.clone();
        let Some(surface) = self.layer.as_ref().map(|layer| layer.wl_surface().clone()) else {
            return;
        };
        let pixmap = paint::render(&self.model, &self.font, self.scale);
        let width = pixmap.width() as i32;
        let height = pixmap.height() as i32;
        let stride = width * 4;
        let (buffer, canvas) =
            match self
                .pool
                .create_buffer(width, height, stride, wl_shm::Format::Argb8888)
            {
                Ok(pair) => pair,
                Err(err) => {
                    eprintln!("quickdraw: buffer: {err}");
                    return;
                }
            };
        paint::copy_argb(&pixmap, canvas);
        surface.damage_buffer(0, 0, width, height);
        if self.have_fractional {
            if let Some(viewport) = &self.viewport {
                viewport.set_destination(SIZE as i32, SIZE as i32);
            }
        } else {
            let factor = self.scale.round().max(1.0) as i32;
            surface.set_buffer_scale(factor);
        }
        if request_frame {
            surface.frame(&qh, FrameCallbackData(surface.clone()));
            self.frame_pending = true;
        } else {
            self.frame_pending = false;
        }
        if let Err(err) = buffer.attach_to(&surface) {
            eprintln!("quickdraw: attach: {err}");
            return;
        }
        if let Some(layer) = &self.layer {
            layer.commit();
        }
    }
}

impl Drop for App {
    fn drop(&mut self) {
        if self.owns_socket {
            let _ = std::fs::remove_file(SOCK_PATH);
        }
    }
}

fn reply_pen(stay: bool) {
    let Ok(sock) = UnixDatagram::unbound() else {
        return;
    };
    let msg: &[u8] = if stay { b"open" } else { b"closed" };
    let _ = sock.send_to(msg, "/tmp/quickdraw-pen.reply");
}

fn outside_disk(x: f64, y: f64) -> bool {
    let center = SIZE as f32 / 2.0;
    let dx = x as f32 - center;
    let dy = y as f32 - center;
    dx * dx + dy * dy > HIT_RADIUS * HIT_RADIUS
}

fn set_disk_input(
    compositor: &CompositorState,
    surface: &wl_surface::WlSurface,
    qh: &QueueHandle<App>,
) {
    let region = compositor.wl_compositor().create_region(qh, ());
    let center = SIZE as f32 / 2.0;
    let step = 4i32;
    let top = (center - HIT_RADIUS).floor() as i32;
    let bottom = (center + HIT_RADIUS).ceil() as i32;
    let mut y = top;
    while y < bottom {
        let mid = y as f32 + step as f32 * 0.5 - center;
        let reach = (HIT_RADIUS * HIT_RADIUS - mid * mid).max(0.0).sqrt();
        let width = (reach * 2.0).ceil() as i32;
        if width > 0 {
            let x = (center - reach).floor() as i32;
            region.add(x, y, width, step);
        }
        y += step;
    }
    surface.set_input_region(Some(&region));
    region.destroy();
}

fn clear_input(
    compositor: &CompositorState,
    surface: &wl_surface::WlSurface,
    qh: &QueueHandle<App>,
) {
    let region = compositor.wl_compositor().create_region(qh, ());
    surface.set_input_region(Some(&region));
    region.destroy();
}

fn logical_size(info: &OutputInfo) -> Option<(i32, i32)> {
    if let Some(size) = info.logical_size {
        if size.0 > 0 && size.1 > 0 {
            return Some(size);
        }
    }
    let mode = info.modes.iter().find(|mode| mode.current)?;
    let scale = info.scale_factor.max(1);
    Some((mode.dimensions.0 / scale, mode.dimensions.1 / scale))
}

impl CompositorHandler for App {
    fn scale_factor_changed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        new_factor: i32,
    ) {
        if !self.have_fractional && new_factor > 0 {
            self.note_scale(new_factor as f32);
        }
    }

    fn transform_changed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _new_transform: wl_output::Transform,
    ) {
    }

    fn frame(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _time: u32,
    ) {
        self.frame_pending = false;
        if self.exit {
            return;
        }
        let moving = self.advance();
        self.present(moving);
    }

    fn surface_enter(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _output: &wl_output::WlOutput,
    ) {
    }

    fn surface_leave(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _output: &wl_output::WlOutput,
    ) {
    }
}

impl OutputHandler for App {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }

    fn new_output(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _output: wl_output::WlOutput,
    ) {
        self.reposition();
    }

    fn update_output(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _output: wl_output::WlOutput,
    ) {
        self.reposition();
    }

    fn output_destroyed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _output: wl_output::WlOutput,
    ) {
    }
}

impl LayerShellHandler for App {
    fn closed(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _layer: &LayerSurface) {
        self.exit = true;
        if let Some(signal) = &self.signal {
            signal.stop();
        }
    }

    fn configure(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _layer: &LayerSurface,
        _configure: LayerSurfaceConfigure,
        _serial: u32,
    ) {
        self.configured = true;
        if !self.first_configure {
            return;
        }
        self.first_configure = false;
        let (width, height) = self.logical_output;
        eprintln!(
            "quickdraw: layer up, logical output {width}x{height}, scale {:.2}",
            self.scale
        );
        if self.model.wants_frames() {
            let moving = self.advance();
            self.present(moving);
        } else {
            self.present(false);
        }
    }
}

impl SeatHandler for App {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }

    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}

    fn new_capability(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Pointer && self.pointer.is_none() {
            let surface = self.compositor.create_surface(qh);
            match self.seat_state.get_pointer_with_theme::<App, ()>(
                qh,
                &seat,
                self.shm.wl_shm(),
                surface,
                ThemeSpec::System,
            ) {
                Ok(pointer) => self.pointer = Some(pointer),
                Err(err) => eprintln!("quickdraw: pointer: {err}"),
            }
        }
        if capability == Capability::Touch && self.touch_seat.is_none() {
            match self.seat_state.get_touch(qh, &seat) {
                Ok(touch) => self.touch_seat = Some(touch),
                Err(err) => eprintln!("quickdraw: touch: {err}"),
            }
        }
    }

    fn remove_capability(
        &mut self,
        _conn: &Connection,
        _: &QueueHandle<Self>,
        _: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Pointer {
            self.pointer.take();
        }
        if capability == Capability::Touch {
            if let Some(touch) = self.touch_seat.take() {
                if touch.version() >= 3 {
                    touch.release();
                }
            }
        }
    }

    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl PointerHandler for App {
    fn pointer_frame(
        &mut self,
        conn: &Connection,
        _qh: &QueueHandle<Self>,
        _pointer: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        for event in events {
            if !self.on_layer(&event.surface) {
                continue;
            }
            match event.kind {
                PointerEventKind::Enter { .. } => {
                    if let Some(pointer) = &self.pointer {
                        let _ = pointer.set_cursor(conn, CursorIcon::Default);
                    }
                }
                PointerEventKind::Leave { .. } => self.contact_cancel(Contact::Pointer),
                PointerEventKind::Motion { .. } => {
                    let (x, y) = event.position;
                    self.contact_motion(Contact::Pointer, x, y);
                }
                PointerEventKind::Press { button, .. } if button == BTN_LEFT => {
                    let (x, y) = event.position;
                    self.contact_down(Contact::Pointer, x, y);
                }
                PointerEventKind::Release { button, .. } if button == BTN_LEFT => {
                    self.contact_up(Contact::Pointer, Some(event.position));
                }
                PointerEventKind::Press { .. }
                | PointerEventKind::Release { .. }
                | PointerEventKind::Axis { .. } => {}
            }
        }
    }
}

impl TouchHandler for App {
    fn down(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _touch: &wl_touch::WlTouch,
        _serial: u32,
        _time: u32,
        surface: wl_surface::WlSurface,
        id: i32,
        position: (f64, f64),
    ) {
        if !self.on_layer(&surface) {
            return;
        }
        self.contact_down(Contact::Touch(id), position.0, position.1);
    }

    fn up(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _touch: &wl_touch::WlTouch,
        _serial: u32,
        _time: u32,
        id: i32,
    ) {
        self.contact_up(Contact::Touch(id), None);
    }

    fn motion(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _touch: &wl_touch::WlTouch,
        _time: u32,
        id: i32,
        position: (f64, f64),
    ) {
        self.contact_motion(Contact::Touch(id), position.0, position.1);
    }

    fn shape(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _touch: &wl_touch::WlTouch,
        _id: i32,
        _major: f64,
        _minor: f64,
    ) {
    }

    fn orientation(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _touch: &wl_touch::WlTouch,
        _id: i32,
        _orientation: f64,
    ) {
    }

    fn cancel(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _touch: &wl_touch::WlTouch) {
        let contact = self
            .drag
            .as_ref()
            .map(|drag| drag.contact)
            .or(self.ignored)
            .filter(|contact| matches!(contact, Contact::Touch(_)));
        if let Some(contact) = contact {
            self.contact_cancel(contact);
        }
    }
}

impl ShmHandler for App {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

delegate_registry!(App);

impl ProvidesRegistryState for App {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}

smithay_client_toolkit::delegate_dispatch2!(App);

impl Dispatch2<wl_region::WlRegion, App> for () {
    fn event(
        &self,
        _: &mut App,
        _: &wl_region::WlRegion,
        _: wl_region::Event,
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
    }
}

impl Dispatch2<WpViewporter, App> for () {
    fn event(
        &self,
        _: &mut App,
        _: &WpViewporter,
        _: wayland_protocols::wp::viewporter::client::wp_viewporter::Event,
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
    }
}

impl Dispatch2<WpViewport, App> for () {
    fn event(
        &self,
        _: &mut App,
        _: &WpViewport,
        _: wayland_protocols::wp::viewporter::client::wp_viewport::Event,
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
    }
}

impl Dispatch2<WpFractionalScaleManagerV1, App> for () {
    fn event(
        &self,
        _: &mut App,
        _: &WpFractionalScaleManagerV1,
        _: wayland_protocols::wp::fractional_scale::v1::client::wp_fractional_scale_manager_v1::Event,
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
    }
}

impl Dispatch2<WpFractionalScaleV1, App> for () {
    fn event(
        &self,
        state: &mut App,
        _: &WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            if scale > 0 {
                state.have_fractional = true;
                state.note_scale(scale as f32 / 120.0);
            }
        }
    }
}
