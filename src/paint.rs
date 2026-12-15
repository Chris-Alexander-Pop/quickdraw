//! The wheel, rasterized with tiny-skia. Coordinates are the 720px design;
//! `pixel_scale` blows that up so fractional scale stays sharp.

use ab_glyph::{point, Font, FontVec, PxScale, ScaleFont};
use tiny_skia::{
    Color, FillRule, GradientStop, LineCap, LineJoin, Paint, Path, PathBuilder, Pixmap, Point,
    RadialGradient, Rect, SpreadMode, Stroke, Transform,
};

use crate::model::{slice_arc, Phase, WheelModel};

pub const SIZE: u32 = 720;
const CX: f32 = 360.0;
const CY: f32 = 360.0;
const INNER: f32 = 122.0;
const OUTER: f32 = 214.0;
const POP_GROW: f32 = 26.0;
const POP_SHIFT: f32 = 16.0;

const IDLE_FILL: [f32; 4] = [0.086, 0.094, 0.122, 0.92];
const ACTIVE_FILL: [f32; 4] = [0.95, 0.957, 0.973, 0.98];
const CONFIRM_FILL: [f32; 4] = [1.0, 1.0, 1.0, 1.0];
const IDLE_INK: [f32; 4] = [0.91, 0.914, 0.933, 1.0];
const ACTIVE_INK: [f32; 4] = [0.086, 0.094, 0.114, 1.0];

const FONT_CANDIDATES: &[&str] = &[
    "/usr/share/fonts/noto/NotoSans-Medium.ttf",
    "/usr/share/fonts/noto/NotoSans-Regular.ttf",
];

pub fn load_font() -> Result<FontVec, String> {
    for path in FONT_CANDIDATES {
        if let Ok(bytes) = std::fs::read(path) {
            if let Ok(font) = FontVec::try_from_vec(bytes) {
                return Ok(font);
            }
        }
    }
    Err("no Noto Sans font found".into())
}

pub fn write_still(path: &str) -> Result<(), String> {
    let font = load_font()?;
    let mut model = WheelModel::new();
    model.phase = Phase::Open;
    model.open.value = 1.0;
    model.open.target = 1.0;
    model.selected = Some(2);
    model.pops[2].value = 1.0;
    model.pops[2].target = 1.0;
    let pixmap = render(&model, &font, 1.0);
    write_png(path, &pixmap)
}

pub fn render(model: &WheelModel, font: &FontVec, pixel_scale: f32) -> Pixmap {
    let pixel_scale = pixel_scale.max(0.5);
    let px = (SIZE as f32 * pixel_scale).round().max(1.0) as u32;
    let mut pixmap = Pixmap::new(px, px).expect("pixmap");
    let raw = model.open.value.max(0.0);
    let opened = if raw <= 1.0 {
        raw
    } else {
        1.0 + (raw - 1.0) * 2.2
    };
    let open_scale = 0.86 + 0.14 * opened;
    let opacity = if matches!(model.phase, Phase::Close) {
        (raw / 0.22).clamp(0.0, 1.0)
    } else {
        (raw / 0.32).clamp(0.0, 1.0)
    };
    if opacity <= 0.001 || matches!(model.phase, Phase::Idle) {
        return pixmap;
    }

    draw_shadow(&mut pixmap, pixel_scale, open_scale);
    let wheel = wheel_transform(open_scale, pixel_scale);
    if let Some((label, shown, fraction)) = model.gauge() {
        draw_slider(
            &mut pixmap,
            font,
            label,
            shown,
            fraction,
            wheel,
            open_scale,
            pixel_scale,
        );
    } else {
        let confirming = matches!(model.phase, Phase::Confirm { .. });
        for index in draw_order(model) {
            draw_slice(
                &mut pixmap,
                model,
                font,
                index,
                confirming,
                wheel,
                open_scale,
                pixel_scale,
            );
        }
    }
    if opacity < 0.999 {
        apply_opacity(&mut pixmap, opacity);
    }
    pixmap
}

fn draw_order(model: &WheelModel) -> Vec<usize> {
    let hot = |index: usize| Some(index) == model.selected || Some(index) == model.confirm_index;
    let mut order: Vec<usize> = (0..model.len()).filter(|index| !hot(*index)).collect();
    if let Some(index) = model.selected {
        order.push(index);
    }
    if let Some(index) = model.confirm_index {
        if Some(index) != model.selected {
            order.push(index);
        }
    }
    order
}

fn draw_shadow(pixmap: &mut Pixmap, pixel_scale: f32, open_scale: f32) {
    let center = SIZE as f32 * pixel_scale / 2.0;
    let radius = (OUTER + 78.0) * pixel_scale * open_scale;
    let Some(shader) = RadialGradient::new(
        Point::from_xy(center, center),
        Point::from_xy(center, center),
        radius,
        vec![
            GradientStop::new(0.0, rgba(0.0, 0.0, 0.0, 0.38)),
            GradientStop::new(0.72, rgba(0.0, 0.0, 0.0, 0.16)),
            GradientStop::new(1.0, rgba(0.0, 0.0, 0.0, 0.0)),
        ],
        SpreadMode::Pad,
        Transform::identity(),
    ) else {
        return;
    };
    let Some(rect) = Rect::from_xywh(0.0, 0.0, pixmap.width() as f32, pixmap.height() as f32)
    else {
        return;
    };
    let paint = Paint {
        shader,
        ..Paint::default()
    };
    pixmap.fill_rect(rect, &paint, Transform::identity(), None);
}

fn draw_slice(
    pixmap: &mut Pixmap,
    model: &WheelModel,
    font: &FontVec,
    index: usize,
    confirming: bool,
    wheel: Transform,
    open_scale: f32,
    pixel_scale: f32,
) {
    let Some((label, kind, folder)) = model.slice(index) else {
        return;
    };
    let pop = model
        .pops
        .get(index)
        .map(|pop| pop.value.max(0.0))
        .unwrap_or(0.0);
    let (start, end, bisector) = slice_arc(index, model.len());
    let outer = OUTER + pop * POP_GROW;
    let shift = pop * POP_SHIFT;
    let rad = bisector.to_radians();
    let dx = rad.sin() * shift;
    let dy = -rad.cos() * shift;
    let confirm = confirming && Some(index) == model.confirm_index;
    let fill_t = if confirm { 1.0 } else { pop.clamp(0.0, 1.0) };
    let fill = mix(
        IDLE_FILL,
        if confirm { CONFIRM_FILL } else { ACTIVE_FILL },
        fill_t,
    );
    let stroke = mix([1.0, 1.0, 1.0, 0.16], [1.0, 1.0, 1.0, 0.78], fill_t);
    let ink = if fill_t > 0.55 { ACTIVE_INK } else { IDLE_INK };

    if let Some(path) = wedge(INNER, outer, start, end, dx, dy) {
        fill_path(pixmap, &path, fill, wheel);
        stroke_path(pixmap, &path, stroke, 1.15 + pop * 0.45, wheel);
    }

    let mid = (INNER + outer) / 2.0 - 6.0;
    let ix = CX + dx + rad.sin() * (mid - 10.0);
    let iy = CY + dy - rad.cos() * (mid - 10.0);
    let icon_scale = 1.0 + pop * 0.16;
    for draw in icon_draws(kind, ix, iy, icon_scale) {
        match draw {
            Draw::Fill(path) => fill_path(pixmap, &path, ink, wheel),
            Draw::Stroke(path, width) => stroke_path(pixmap, &path, ink, width, wheel),
        }
    }
    let lx = CX + dx + rad.sin() * (mid + 16.0);
    let ly = CY + dy - rad.cos() * (mid + 16.0);
    draw_label(
        pixmap,
        font,
        label,
        lx,
        ly,
        ink,
        1.0,
        open_scale,
        pixel_scale,
    );
    if folder {
        let fx = lx + rad.sin() * 11.0;
        let fy = ly - rad.cos() * 11.0;
        if let Some(path) = circle(fx, fy, 2.2) {
            fill_path(pixmap, &path, ink, wheel);
        }
    }
}

fn draw_slider(
    pixmap: &mut Pixmap,
    font: &FontVec,
    label: &str,
    shown: i32,
    fraction: f32,
    wheel: Transform,
    open_scale: f32,
    pixel_scale: f32,
) {
    const TRACK_START: f32 = 185.0;
    const TRACK_SWEEP: f32 = 350.0;
    const TICKS: i32 = 120;
    let fraction = fraction.clamp(0.0, 1.0);
    let lit = (fraction * (TICKS - 1) as f32).round() as i32;
    let mut rest = PathBuilder::new();
    let mut rest_major = PathBuilder::new();
    let mut hot = PathBuilder::new();
    let mut hot_major = PathBuilder::new();
    for index in 0..TICKS {
        let angle = TRACK_START + TRACK_SWEEP * index as f32 / (TICKS - 1) as f32;
        let major = index % 10 == 0;
        let inner = if major { 146.0 } else { 166.0 };
        let (x0, y0) = dial_point(CX, CY, inner, angle);
        let (x1, y1) = dial_point(CX, CY, 208.0, angle);
        let path = match (index <= lit, major) {
            (true, true) => &mut hot_major,
            (true, false) => &mut hot,
            (false, true) => &mut rest_major,
            (false, false) => &mut rest,
        };
        path.move_to(x0, y0);
        path.line_to(x1, y1);
    }
    let idle_tick = [0.62, 0.64, 0.68, 1.0];
    let hot_tick = [0.97, 0.98, 1.0, 1.0];
    stroke_ticks(pixmap, rest, idle_tick, 2.2, 4.4, wheel);
    stroke_ticks(pixmap, rest_major, idle_tick, 2.8, 5.2, wheel);
    stroke_ticks(pixmap, hot, hot_tick, 2.3, 4.6, wheel);
    stroke_ticks(pixmap, hot_major, hot_tick, 2.9, 5.4, wheel);
    let number = shown.to_string();
    draw_label(
        pixmap,
        font,
        label,
        CX,
        CY - 22.0,
        IDLE_INK,
        1.15,
        open_scale,
        pixel_scale,
    );
    draw_label(
        pixmap,
        font,
        &number,
        CX,
        CY + 18.0,
        IDLE_INK,
        2.7,
        open_scale,
        pixel_scale,
    );
}

fn stroke_ticks(
    pixmap: &mut Pixmap,
    path: PathBuilder,
    color: [f32; 4],
    width: f32,
    edge: f32,
    transform: Transform,
) {
    let Some(path) = path.finish() else {
        return;
    };
    stroke_path(pixmap, &path, [0.05, 0.05, 0.07, 0.95], edge, transform);
    stroke_path(pixmap, &path, color, width, transform);
}

fn draw_label(
    pixmap: &mut Pixmap,
    font: &FontVec,
    text: &str,
    lx: f32,
    ly: f32,
    color: [f32; 4],
    em: f32,
    open_scale: f32,
    pixel_scale: f32,
) {
    let size = (if text.chars().count() > 10 {
        11.0
    } else {
        13.0
    }) * em
        * open_scale
        * pixel_scale;
    let scale = PxScale::from(size.max(1.0));
    let scaled = font.as_scaled(scale);
    let mut width = 0.0;
    let glyphs: Vec<_> = text
        .chars()
        .map(|ch| {
            let id = scaled.glyph_id(ch);
            let advance = scaled.h_advance(id);
            let placed = (id, width);
            width += advance;
            placed
        })
        .collect();
    let (dx, dy) = map_point(lx, ly, open_scale, pixel_scale);
    let baseline = dy + (scaled.ascent() + scaled.descent()) / 2.0;
    let left = dx - width / 2.0;
    let rgb = [
        (color[0] * 255.0).round() as u8,
        (color[1] * 255.0).round() as u8,
        (color[2] * 255.0).round() as u8,
    ];
    let width_px = pixmap.width();
    let height_px = pixmap.height();
    let data = pixmap.data_mut();
    for (id, gx) in glyphs {
        let glyph = id.with_scale_and_position(scale, point(left + gx, baseline));
        if let Some(outlined) = font.outline_glyph(glyph) {
            let bounds = outlined.px_bounds();
            outlined.draw(|x, y, coverage| {
                let px = bounds.min.x.floor() as i32 + x as i32;
                let py = bounds.min.y.floor() as i32 + y as i32;
                blend(data, width_px, height_px, px, py, rgb, color[3], coverage);
            });
        }
    }
}

fn map_point(lx: f32, ly: f32, open_scale: f32, pixel_scale: f32) -> (f32, f32) {
    (
        pixel_scale * (CX + open_scale * (lx - CX)),
        pixel_scale * (CY + open_scale * (ly - CY)),
    )
}

fn wheel_transform(open_scale: f32, pixel_scale: f32) -> Transform {
    let scale = pixel_scale * open_scale;
    Transform::from_scale(scale, scale).post_translate(
        pixel_scale * CX * (1.0 - open_scale),
        pixel_scale * CY * (1.0 - open_scale),
    )
}

fn fill_path(pixmap: &mut Pixmap, path: &Path, color: [f32; 4], transform: Transform) {
    let mut paint = Paint::default();
    paint.set_color(rgba(color[0], color[1], color[2], color[3]));
    pixmap.fill_path(path, &paint, FillRule::Winding, transform, None);
}

fn stroke_path(
    pixmap: &mut Pixmap,
    path: &Path,
    color: [f32; 4],
    width: f32,
    transform: Transform,
) {
    let mut paint = Paint::default();
    paint.set_color(rgba(color[0], color[1], color[2], color[3]));
    let stroke = Stroke {
        width,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Stroke::default()
    };
    pixmap.stroke_path(path, &paint, &stroke, transform, None);
}

fn apply_opacity(pixmap: &mut Pixmap, opacity: f32) {
    for channel in pixmap.data_mut() {
        *channel = (*channel as f32 * opacity).round() as u8;
    }
}

fn blend(
    data: &mut [u8],
    width: u32,
    height: u32,
    x: i32,
    y: i32,
    rgb: [u8; 3],
    alpha: f32,
    coverage: f32,
) {
    if x < 0 || y < 0 || x >= width as i32 || y >= height as i32 {
        return;
    }
    let a = (alpha * coverage).clamp(0.0, 1.0);
    let i = ((y as u32 * width + x as u32) * 4) as usize;
    let src = [
        rgb[0] as f32 / 255.0 * a,
        rgb[1] as f32 / 255.0 * a,
        rgb[2] as f32 / 255.0 * a,
    ];
    for (offset, src_c) in src.into_iter().enumerate() {
        let dst = data[i + offset] as f32 / 255.0;
        data[i + offset] = ((src_c + dst * (1.0 - a)) * 255.0).round() as u8;
    }
    let dst_a = data[i + 3] as f32 / 255.0;
    data[i + 3] = ((a + dst_a * (1.0 - a)) * 255.0).round() as u8;
}

fn rgba(r: f32, g: f32, b: f32, a: f32) -> Color {
    Color::from_rgba(r, g, b, a).unwrap_or(Color::TRANSPARENT)
}

fn mix(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    let t = t.clamp(0.0, 1.0);
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
        a[3] + (b[3] - a[3]) * t,
    ]
}

fn wedge(inner: f32, outer: f32, start: f32, end: f32, dx: f32, dy: f32) -> Option<Path> {
    let mut path = PathBuilder::new();
    let (x, y) = dial_point(CX + dx, CY + dy, outer, start);
    path.move_to(x, y);
    add_dial_arc(&mut path, CX + dx, CY + dy, outer, start, end);
    let (ix, iy) = dial_point(CX + dx, CY + dy, inner, end);
    path.line_to(ix, iy);
    add_dial_arc(&mut path, CX + dx, CY + dy, inner, end, start);
    path.close();
    path.finish()
}

fn circle(cx: f32, cy: f32, radius: f32) -> Option<Path> {
    let mut path = PathBuilder::new();
    let (x, y) = dial_point(cx, cy, radius, 0.0);
    path.move_to(x, y);
    add_dial_arc(&mut path, cx, cy, radius, 0.0, 360.0);
    path.close();
    path.finish()
}

fn dial_point(cx: f32, cy: f32, radius: f32, degrees: f32) -> (f32, f32) {
    let rad = degrees.to_radians() - std::f32::consts::FRAC_PI_2;
    (cx + radius * rad.cos(), cy + radius * rad.sin())
}

fn add_dial_arc(path: &mut PathBuilder, cx: f32, cy: f32, radius: f32, start: f32, end: f32) {
    let sweep = end - start;
    if sweep.abs() < 0.01 {
        return;
    }
    let steps = (sweep.abs() / 90.0).ceil().max(1.0) as i32;
    let step = sweep / steps as f32;
    for i in 0..steps {
        let a0 = start + step * i as f32;
        let a1 = a0 + step;
        cubic(
            path,
            cx,
            cy,
            radius,
            a0.to_radians() - std::f32::consts::FRAC_PI_2,
            a1.to_radians() - std::f32::consts::FRAC_PI_2,
        );
    }
}

fn cubic(path: &mut PathBuilder, cx: f32, cy: f32, radius: f32, a0: f32, a1: f32) {
    let delta = a1 - a0;
    let k = (4.0 / 3.0) * (delta / 4.0).tan();
    let (x0, y0) = (cx + radius * a0.cos(), cy + radius * a0.sin());
    let (x1, y1) = (cx + radius * a1.cos(), cy + radius * a1.sin());
    let (t0x, t0y) = (-a0.sin(), a0.cos());
    let (t1x, t1y) = (-a1.sin(), a1.cos());
    path.cubic_to(
        x0 + k * radius * t0x,
        y0 + k * radius * t0y,
        x1 - k * radius * t1x,
        y1 - k * radius * t1y,
        x1,
        y1,
    );
}

enum Draw {
    Fill(Path),
    Stroke(Path, f32),
}

fn icon_draws(kind: &str, ix: f32, iy: f32, scale: f32) -> Vec<Draw> {
    let p = |u: f32, v: f32| (ix + u * scale, iy + v * scale);
    match kind {
        "volume" => vec![
            Draw::Fill(polygon(
                &[
                    p(-8.0, -2.0),
                    p(-4.0, -2.0),
                    p(1.0, -7.0),
                    p(1.0, 7.0),
                    p(-4.0, 2.0),
                    p(-8.0, 2.0),
                ],
                true,
            )),
            Draw::Stroke(std_arc(p(3.0, 0.0), 4.2 * scale, -0.9, 0.9), 1.7 * scale),
            Draw::Stroke(std_arc(p(3.0, 0.0), 7.2 * scale, -0.85, 0.85), 1.7 * scale),
        ],
        "brightness" => {
            let mut rays = PathBuilder::new();
            for i in 0..8 {
                let ang = i as f32 * std::f32::consts::TAU / 8.0;
                let (x0, y0) = p(ang.cos() * 6.2, ang.sin() * 6.2);
                let (x1, y1) = p(ang.cos() * 9.2, ang.sin() * 9.2);
                rays.move_to(x0, y0);
                rays.line_to(x1, y1);
            }
            vec![
                Draw::Stroke(
                    std_arc(p(0.0, 0.0), 3.6 * scale, 0.0, std::f32::consts::TAU),
                    1.7 * scale,
                ),
                Draw::Stroke(rays.finish().unwrap_or_else(empty_path), 1.7 * scale),
            ]
        }
        "mic" => vec![
            Draw::Stroke(capsule(p(0.0, -2.2), p(0.0, 0.6), 3.1 * scale), 1.7 * scale),
            Draw::Stroke(
                std_arc(
                    p(0.0, 0.2),
                    6.2 * scale,
                    0.15 * std::f32::consts::PI,
                    0.85 * std::f32::consts::PI,
                ),
                1.7 * scale,
            ),
            Draw::Stroke(
                lines(
                    &[p(0.0, 6.2), p(0.0, 9.0), p(-3.2, 9.0), p(3.2, 9.0)],
                    &[(0, 1), (2, 3)],
                ),
                1.7 * scale,
            ),
        ],
        "screenshot" => vec![Draw::Stroke(screenshot(ix, iy, scale), 1.7 * scale)],
        "notifications" => vec![
            Draw::Stroke(bell(ix, iy, scale), 1.7 * scale),
            Draw::Stroke(
                std_arc(
                    p(0.0, 5.4),
                    1.7 * scale,
                    0.15 * std::f32::consts::PI,
                    0.85 * std::f32::consts::PI,
                ),
                1.7 * scale,
            ),
        ],
        "media" => vec![Draw::Fill(polygon(
            &[p(-4.2, -6.4), p(6.4, 0.0), p(-4.2, 6.4)],
            true,
        ))],
        "display" => vec![Draw::Stroke(display(ix, iy, scale), 1.7 * scale)],
        "lock" => vec![
            Draw::Stroke(
                std_arc(
                    p(0.0, -2.4),
                    3.8 * scale,
                    std::f32::consts::PI,
                    std::f32::consts::TAU,
                ),
                1.7 * scale,
            ),
            Draw::Stroke(
                polygon(
                    &[p(-5.4, -1.2), p(5.4, -1.2), p(5.4, 7.2), p(-5.4, 7.2)],
                    true,
                ),
                1.7 * scale,
            ),
        ],
        "keyboard" => vec![
            Draw::Stroke(
                polygon(
                    &[p(-8.5, -5.0), p(8.5, -5.0), p(8.5, 5.0), p(-8.5, 5.0)],
                    true,
                ),
                1.6 * scale,
            ),
            Draw::Stroke(
                lines(
                    &[
                        p(-5.5, -2.0),
                        p(-3.0, -2.0),
                        p(-1.0, -2.0),
                        p(1.5, -2.0),
                        p(3.5, -2.0),
                        p(6.0, -2.0),
                        p(-4.5, 2.0),
                        p(4.5, 2.0),
                    ],
                    &[(0, 1), (2, 3), (4, 5), (6, 7)],
                ),
                1.6 * scale,
            ),
        ],
        "rotate" | "refresh" => vec![
            Draw::Stroke(
                std_arc(p(0.0, 0.0), 6.8 * scale, -0.4, 1.35 * std::f32::consts::PI),
                1.7 * scale,
            ),
            Draw::Stroke(
                lines(
                    &[p(5.8, -5.5), p(6.4, -2.0), p(2.8, -2.4)],
                    &[(0, 1), (1, 2)],
                ),
                1.7 * scale,
            ),
        ],
        "clipboard" | "paste" => vec![
            Draw::Stroke(
                polygon(
                    &[p(-6.0, -5.5), p(6.0, -5.5), p(6.0, 7.5), p(-6.0, 7.5)],
                    true,
                ),
                1.6 * scale,
            ),
            Draw::Stroke(
                polygon(
                    &[p(-2.8, -7.8), p(2.8, -7.8), p(2.8, -4.4), p(-2.8, -4.4)],
                    true,
                ),
                1.6 * scale,
            ),
            Draw::Stroke(
                lines(
                    &[p(-3.0, 0.0), p(3.0, 0.0), p(-3.0, 3.5), p(3.0, 3.5)],
                    &[(0, 1), (2, 3)],
                ),
                1.5 * scale,
            ),
        ],
        "copy" => vec![
            Draw::Stroke(
                polygon(
                    &[p(-2.5, -6.5), p(6.5, -6.5), p(6.5, 3.5), p(-2.5, 3.5)],
                    true,
                ),
                1.6 * scale,
            ),
            Draw::Stroke(
                polygon(
                    &[p(-6.5, -2.5), p(2.5, -2.5), p(2.5, 7.5), p(-6.5, 7.5)],
                    true,
                ),
                1.6 * scale,
            ),
        ],
        "window" => vec![
            Draw::Stroke(
                polygon(
                    &[p(-8.0, -6.5), p(8.0, -6.5), p(8.0, 6.5), p(-8.0, 6.5)],
                    true,
                ),
                1.6 * scale,
            ),
            Draw::Stroke(lines(&[p(-8.0, -2.5), p(8.0, -2.5)], &[(0, 1)]), 1.5 * scale),
        ],
        "close" | "esc" => vec![Draw::Stroke(
            lines(
                &[p(-6.0, -6.0), p(6.0, 6.0), p(6.0, -6.0), p(-6.0, 6.0)],
                &[(0, 1), (2, 3)],
            ),
            1.9 * scale,
        )],
        "float" => vec![
            Draw::Stroke(
                polygon(
                    &[p(-7.0, -5.0), p(2.0, -5.0), p(2.0, 4.0), p(-7.0, 4.0)],
                    true,
                ),
                1.6 * scale,
            ),
            Draw::Stroke(
                polygon(
                    &[p(-1.5, -1.0), p(7.0, -1.0), p(7.0, 6.5), p(-1.5, 6.5)],
                    true,
                ),
                1.6 * scale,
            ),
        ],
        "fullscreen" => {
            let mut path = PathBuilder::new();
            for (sx, sy) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
                let (x0, y0) = p(sx * 7.5, sy * 3.0);
                let (x1, y1) = p(sx * 7.5, sy * 7.5);
                let (x2, y2) = p(sx * 3.0, sy * 7.5);
                path.move_to(x0, y0);
                path.line_to(x1, y1);
                path.line_to(x2, y2);
            }
            vec![Draw::Stroke(path.finish().unwrap_or_else(empty_path), 1.7 * scale)]
        }
        "overview" => vec![
            Draw::Stroke(
                polygon(
                    &[p(-7.0, -7.0), p(-1.5, -7.0), p(-1.5, -1.5), p(-7.0, -1.5)],
                    true,
                ),
                1.5 * scale,
            ),
            Draw::Stroke(
                polygon(
                    &[p(1.5, -7.0), p(7.0, -7.0), p(7.0, -1.5), p(1.5, -1.5)],
                    true,
                ),
                1.5 * scale,
            ),
            Draw::Stroke(
                polygon(
                    &[p(-7.0, 1.5), p(-1.5, 1.5), p(-1.5, 7.0), p(-7.0, 7.0)],
                    true,
                ),
                1.5 * scale,
            ),
            Draw::Stroke(
                polygon(
                    &[p(1.5, 1.5), p(7.0, 1.5), p(7.0, 7.0), p(1.5, 7.0)],
                    true,
                ),
                1.5 * scale,
            ),
        ],
        "magic" => vec![Draw::Stroke(
            polygon(
                &[
                    p(0.0, -8.5),
                    p(2.2, -2.2),
                    p(8.5, 0.0),
                    p(2.2, 2.2),
                    p(0.0, 8.5),
                    p(-2.2, 2.2),
                    p(-8.5, 0.0),
                    p(-2.2, -2.2),
                ],
                true,
            ),
            1.6 * scale,
        )],
        "accents" => vec![
            Draw::Stroke(
                lines(
                    &[
                        p(-5.0, 7.0),
                        p(0.0, -3.5),
                        p(5.0, 7.0),
                        p(-3.2, 3.0),
                        p(3.2, 3.0),
                    ],
                    &[(0, 1), (1, 2), (3, 4)],
                ),
                1.7 * scale,
            ),
            Draw::Stroke(
                std_arc(p(0.0, -7.8), 3.2 * scale, 0.15 * std::f32::consts::PI, 0.85 * std::f32::consts::PI),
                1.7 * scale,
            ),
        ],
        "keys" => vec![
            Draw::Stroke(
                polygon(
                    &[p(-7.5, -6.5), p(7.5, -6.5), p(7.5, 6.5), p(-7.5, 6.5)],
                    true,
                ),
                1.6 * scale,
            ),
            Draw::Stroke(
                lines(&[p(-3.5, -2.0), p(3.5, -2.0), p(0.0, -2.0), p(0.0, 3.5)], &[(0, 1), (2, 3)]),
                1.6 * scale,
            ),
        ],
        "undo" => vec![
            Draw::Stroke(
                std_arc(p(1.0, 1.5), 6.2 * scale, std::f32::consts::PI, 1.9 * std::f32::consts::PI),
                1.7 * scale,
            ),
            Draw::Stroke(
                lines(&[p(-5.2, 1.5), p(-7.5, -2.0), p(-2.2, -1.8)], &[(0, 1), (0, 2)]),
                1.7 * scale,
            ),
        ],
        "redo" => vec![
            Draw::Stroke(
                std_arc(p(-1.0, 1.5), 6.2 * scale, 1.1 * std::f32::consts::PI, 0.0),
                1.7 * scale,
            ),
            Draw::Stroke(
                lines(&[p(5.2, 1.5), p(7.5, -2.0), p(2.2, -1.8)], &[(0, 1), (0, 2)]),
                1.7 * scale,
            ),
        ],
        "pen" => vec![Draw::Stroke(
            polygon(
                &[p(-6.5, 6.5), p(-5.5, 2.5), p(3.5, -6.5), p(6.5, -3.5), p(-2.5, 5.5)],
                true,
            ),
            1.6 * scale,
        )],
        "eraser" => vec![
            Draw::Stroke(
                polygon(
                    &[p(-6.5, 2.0), p(1.5, -6.0), p(6.5, -1.0), p(-1.5, 7.0)],
                    true,
                ),
                1.6 * scale,
            ),
            Draw::Stroke(lines(&[p(-3.2, -1.2), p(1.8, 3.8)], &[(0, 1)]), 1.5 * scale),
        ],
        "select" => vec![Draw::Fill(polygon(
            &[p(-4.5, -7.0), p(5.5, 1.0), p(0.5, 2.0), p(-1.5, 7.0)],
            true,
        ))],
        "up" => vec![Draw::Stroke(
            lines(
                &[p(0.0, 7.0), p(0.0, -7.0), p(-5.0, -2.0), p(5.0, -2.0)],
                &[(0, 1), (2, 1), (3, 1)],
            ),
            1.8 * scale,
        )],
        "down" => vec![Draw::Stroke(
            lines(
                &[p(0.0, -7.0), p(0.0, 7.0), p(-5.0, 2.0), p(5.0, 2.0)],
                &[(0, 1), (2, 1), (3, 1)],
            ),
            1.8 * scale,
        )],
        "left" | "back" => vec![Draw::Stroke(
            lines(
                &[p(7.0, 0.0), p(-7.0, 0.0), p(-2.0, -5.0), p(-2.0, 5.0)],
                &[(0, 1), (2, 1), (3, 1)],
            ),
            1.8 * scale,
        )],
        "right" | "forward" => vec![Draw::Stroke(
            lines(
                &[p(-7.0, 0.0), p(7.0, 0.0), p(2.0, -5.0), p(2.0, 5.0)],
                &[(0, 1), (2, 1), (3, 1)],
            ),
            1.8 * scale,
        )],
        "tab" => vec![Draw::Stroke(
            lines(
                &[
                    p(-7.0, 0.0),
                    p(4.0, 0.0),
                    p(0.0, -4.0),
                    p(0.0, 4.0),
                    p(6.5, -5.5),
                    p(6.5, 5.5),
                ],
                &[(0, 1), (2, 1), (3, 1), (4, 5)],
            ),
            1.7 * scale,
        )],
        "enter" => vec![Draw::Stroke(
            lines(
                &[
                    p(6.5, -5.5),
                    p(6.5, 2.0),
                    p(-6.5, 2.0),
                    p(-2.5, -2.0),
                    p(-2.5, 6.0),
                ],
                &[(0, 1), (1, 2), (3, 2), (4, 2)],
            ),
            1.7 * scale,
        )],
        "terminal" => vec![Draw::Stroke(
            lines(
                &[
                    p(-6.5, -4.5),
                    p(-1.5, 0.0),
                    p(-6.5, 4.5),
                    p(0.5, 4.5),
                    p(7.0, 4.5),
                ],
                &[(0, 1), (1, 2), (3, 4)],
            ),
            1.8 * scale,
        )],
        "tablet" => vec![
            Draw::Stroke(
                polygon(
                    &[p(-7.5, -5.5), p(7.5, -5.5), p(7.5, 5.5), p(-7.5, 5.5)],
                    true,
                ),
                1.6 * scale,
            ),
            Draw::Fill(circle(ix, iy + 3.2 * scale, 1.2 * scale).unwrap_or_else(empty_path)),
        ],
        "help" => vec![
            Draw::Stroke(
                std_arc(p(0.0, 0.0), 7.5 * scale, 0.0, std::f32::consts::TAU),
                1.6 * scale,
            ),
            Draw::Stroke(
                lines(&[p(0.0, -1.0), p(0.0, 4.0)], &[(0, 1)]),
                1.7 * scale,
            ),
            Draw::Fill(circle(ix, iy - 3.6 * scale, 1.1 * scale).unwrap_or_else(empty_path)),
        ],
        _ => vec![Draw::Fill(
            circle(ix, iy, 3.2 * scale).unwrap_or_else(empty_path),
        )],
    }
}

fn polygon(points: &[(f32, f32)], closed: bool) -> Path {
    let mut path = PathBuilder::new();
    if let Some((first, rest)) = points.split_first() {
        path.move_to(first.0, first.1);
        for point in rest {
            path.line_to(point.0, point.1);
        }
        if closed {
            path.close();
        }
    }
    path.finish().unwrap_or_else(empty_path)
}

fn lines(points: &[(f32, f32)], pairs: &[(usize, usize)]) -> Path {
    let mut path = PathBuilder::new();
    for (a, b) in pairs {
        path.move_to(points[*a].0, points[*a].1);
        path.line_to(points[*b].0, points[*b].1);
    }
    path.finish().unwrap_or_else(empty_path)
}

fn std_arc(center: (f32, f32), radius: f32, a0: f32, a1: f32) -> Path {
    let mut path = PathBuilder::new();
    let (x, y) = (center.0 + radius * a0.cos(), center.1 + radius * a0.sin());
    path.move_to(x, y);
    let mut end = a1;
    if end < a0 {
        end += std::f32::consts::TAU;
    }
    let sweep = end - a0;
    let steps = (sweep / std::f32::consts::FRAC_PI_2).ceil().max(1.0) as i32;
    let step = sweep / steps as f32;
    for i in 0..steps {
        let s0 = a0 + step * i as f32;
        let s1 = s0 + step;
        cubic(&mut path, center.0, center.1, radius, s0, s1);
    }
    path.finish().unwrap_or_else(empty_path)
}

fn capsule(top: (f32, f32), bottom: (f32, f32), radius: f32) -> Path {
    let mut path = PathBuilder::new();
    let (x, y) = (
        top.0 + radius * std::f32::consts::PI.cos(),
        top.1 + radius * std::f32::consts::PI.sin(),
    );
    path.move_to(x, y);
    add_std_sweep(
        &mut path,
        top,
        radius,
        std::f32::consts::PI,
        std::f32::consts::TAU,
    );
    add_std_sweep(&mut path, bottom, radius, 0.0, std::f32::consts::PI);
    path.close();
    path.finish().unwrap_or_else(empty_path)
}

fn add_std_sweep(path: &mut PathBuilder, center: (f32, f32), radius: f32, a0: f32, a1: f32) {
    let mut end = a1;
    if end < a0 {
        end += std::f32::consts::TAU;
    }
    let sweep = end - a0;
    let steps = (sweep / std::f32::consts::FRAC_PI_2).ceil().max(1.0) as i32;
    let step = sweep / steps as f32;
    for i in 0..steps {
        let s0 = a0 + step * i as f32;
        cubic(path, center.0, center.1, radius, s0, s0 + step);
    }
}

fn screenshot(ix: f32, iy: f32, scale: f32) -> Path {
    let p = |u: f32, v: f32| (ix + u * scale, iy + v * scale);
    let mut path = PathBuilder::new();
    for (sx, sy) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
        let (x0, y0) = p(sx * 8.0, sy * 3.5);
        let (x1, y1) = p(sx * 8.0, sy * 8.0);
        let (x2, y2) = p(sx * 3.5, sy * 8.0);
        path.move_to(x0, y0);
        path.line_to(x1, y1);
        path.line_to(x2, y2);
    }
    let rect = [p(-4.5, -3.2), p(4.5, -3.2), p(4.5, 3.2), p(-4.5, 3.2)];
    path.move_to(rect[0].0, rect[0].1);
    for point in &rect[1..] {
        path.line_to(point.0, point.1);
    }
    path.close();
    path.finish().unwrap_or_else(empty_path)
}

fn bell(ix: f32, iy: f32, scale: f32) -> Path {
    let p = |u: f32, v: f32| (ix + u * scale, iy + v * scale);
    let mut path = PathBuilder::new();
    let (x, y) = p(-6.2, 5.0);
    path.move_to(x, y);
    let (x, y) = p(-5.2, 3.6);
    path.line_to(x, y);
    add_std_sweep(
        &mut path,
        p(0.0, -1.2),
        5.2 * scale,
        0.85 * std::f32::consts::PI,
        0.15 * std::f32::consts::PI + std::f32::consts::TAU,
    );
    let (x, y) = p(6.2, 5.0);
    path.line_to(x, y);
    path.close();
    path.finish().unwrap_or_else(empty_path)
}

fn display(ix: f32, iy: f32, scale: f32) -> Path {
    let p = |u: f32, v: f32| (ix + u * scale, iy + v * scale);
    let mut path = PathBuilder::new();
    let rect = [p(-8.0, -7.0), p(8.0, -7.0), p(8.0, 3.5), p(-8.0, 3.5)];
    path.move_to(rect[0].0, rect[0].1);
    for point in &rect[1..] {
        path.line_to(point.0, point.1);
    }
    path.close();
    let stand = [p(-3.2, 7.2), p(3.2, 7.2), p(0.0, 3.5), p(0.0, 7.2)];
    path.move_to(stand[0].0, stand[0].1);
    path.line_to(stand[1].0, stand[1].1);
    path.move_to(stand[2].0, stand[2].1);
    path.line_to(stand[3].0, stand[3].1);
    path.finish().unwrap_or_else(empty_path)
}

fn empty_path() -> Path {
    let mut path = PathBuilder::new();
    path.move_to(0.0, 0.0);
    path.line_to(0.01, 0.0);
    path.finish().expect("stub path")
}

fn write_png(path: &str, pixmap: &Pixmap) -> Result<(), String> {
    let file = std::fs::File::create(path).map_err(|err| err.to_string())?;
    let mut encoder = png::Encoder::new(file, pixmap.width(), pixmap.height());
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(|err| err.to_string())?;
    writer
        .write_image_data(&straight_alpha(pixmap.data()))
        .map_err(|err| err.to_string())
}

fn straight_alpha(premul: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(premul.len());
    for pixel in premul.chunks_exact(4) {
        let alpha = pixel[3] as u16;
        if alpha == 0 {
            out.extend_from_slice(&[0, 0, 0, 0]);
        } else {
            out.push((pixel[0] as u16 * 255 / alpha) as u8);
            out.push((pixel[1] as u16 * 255 / alpha) as u8);
            out.push((pixel[2] as u16 * 255 / alpha) as u8);
            out.push(pixel[3]);
        }
    }
    out
}

/// Copy premultiplied RGBA into a Wayland ARGB8888 buffer (B, G, R, A).
pub fn copy_argb(pixmap: &Pixmap, canvas: &mut [u8]) {
    for (src, dst) in pixmap
        .data()
        .chunks_exact(4)
        .zip(canvas.chunks_exact_mut(4))
    {
        dst[0] = src[2];
        dst[1] = src[1];
        dst[2] = src[0];
        dst[3] = src[3];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn still_frame_is_transparent_at_the_corners_and_pops_mic() {
        let font = load_font().expect("font");
        let mut model = WheelModel::new();
        model.phase = Phase::Open;
        model.open.value = 1.0;
        model.selected = Some(2);
        model.pops[2].value = 1.0;
        let pixmap = render(&model, &font, 1.0);
        let corner = pixmap.pixel(0, 0).unwrap();
        assert_eq!(corner.alpha(), 0, "corner should be empty");
        let hole = pixmap.pixel(360, 360).unwrap();
        assert!(
            hole.alpha() < 180,
            "center should be open, alpha {}",
            hole.alpha()
        );

        let bisector = 112.5_f32.to_radians();
        let x = (360.0 + bisector.sin() * 216.0).round() as u32;
        let y = (360.0 - bisector.cos() * 216.0).round() as u32;
        let popped = pixmap.pixel(x, y).expect("popped pixel");
        assert!(
            popped.red() > 180,
            "mic slice at ({x},{y}) red {}",
            popped.red()
        );
        assert!(popped.alpha() > 180, "mic slice alpha {}", popped.alpha());
    }
}
