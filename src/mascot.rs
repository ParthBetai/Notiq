//! Nova, Notiq's mascot: a small hovering drone with a glass visor and LED eyes.
//! Vector drawing (tiny-skia) + expression engine (moods, hops, blinks, dances).
//! Local frame: head width 82 = scale 1, origin at the head centre, +y down.
use std::f32::consts::PI;
use tiny_skia::*;

pub type Rgb = (u8, u8, u8);

pub fn hex(s: &str) -> Rgb {
    let s = s.trim_start_matches('#');
    let v = u32::from_str_radix(s, 16).unwrap_or(0xffffff);
    ((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

fn col(c: Rgb, a: f32) -> Color {
    Color::from_rgba8(c.0, c.1, c.2, (a.clamp(0.0, 1.0) * 255.0) as u8)
}

fn paint(c: Rgb, a: f32) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color(col(c, a));
    p.anti_alias = true;
    p
}

fn gradient(c1: Rgb, c2: Rgb, y1: f32, y2: f32) -> Paint<'static> {
    let mut p = Paint::default();
    p.anti_alias = true;
    if let Some(sh) = LinearGradient::new(
        Point::from_xy(0.0, y1),
        Point::from_xy(0.0, y2),
        vec![GradientStop::new(0.0, col(c1, 1.0)), GradientStop::new(1.0, col(c2, 1.0))],
        SpreadMode::Pad,
        Transform::identity(),
    ) {
        p.shader = sh;
    }
    p
}

fn stroke(w: f32) -> Stroke {
    Stroke { width: w, line_cap: LineCap::Round, line_join: LineJoin::Round, ..Default::default() }
}

/// Shell presets: (top, bottom). Ten of them, shown as two rows of five in Settings.
pub const BODIES: [(&str, &str, &str); 10] = [
    ("graphite", "2c313b", "11141a"),
    ("carbon", "1b1b1f", "050506"),
    ("midnight", "22325a", "0a1022"),
    ("aurora", "4d3f94", "1a1540"),
    ("jade", "2f7d66", "0e3127"),
    ("arctic", "f3f6fb", "aab6c8"),
    ("chrome", "cfd3db", "666d7a"),
    ("ember", "93402f", "3b150f"),
    ("rose", "a65f7d", "482133"),
    ("gold", "b5944a", "4d3b13"),
];

/// LED accent presets (eyes, rim light, hover glow).
pub const ACCENTS: [(&str, &str); 6] = [("cyan", "5ef2ff"), ("mint", "7dffb2"), ("violet", "b48cff"), ("amber", "ffc35e"), ("rose", "ff7eb8"), ("white", "eef3ff")];

pub fn body_colours(name: &str) -> (Rgb, Rgb) {
    let b = BODIES.iter().find(|b| b.0 == name).unwrap_or(&BODIES[0]);
    (hex(b.1), hex(b.2))
}

pub fn eye_colour(name: &str) -> Rgb {
    hex(ACCENTS.iter().find(|a| a.0 == name).unwrap_or(&ACCENTS[0]).1)
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Fx {
    pub dy: f32,
    pub tilt: f32,
    pub scale: f32,
    pub sx: f32,
    pub sy: f32,
}

#[derive(Clone, Debug)]
pub struct Look {
    pub body: String,
    pub eye: Rgb,
    pub status: Option<Rgb>,
    pub blink_alpha: f32,
    pub mood: &'static str,
    pub outfit: &'static str, // "", halo, shades, headset, crown, santa, party, horns
    pub angry: f32,
    pub dizzy: f32,
    pub look_x: f32,
    pub look_y: f32,
    pub fx: Fx,
    pub t_ms: f32,
    pub zzz: bool,
    pub heart: f32, // 0 = none, else 0..1 progress of the floating heart
    pub wave: bool, // greeting sparkle
    pub basket: bool,
    pub focus_ring: Option<f32>, // remaining fraction
    pub lid: f32,                // eye vertical scale (intro / goodbye)
}

impl Default for Look {
    fn default() -> Self {
        Look {
            body: "graphite".into(),
            eye: eye_colour("cyan"),
            status: None,
            blink_alpha: 1.0,
            mood: "",
            outfit: "",
            angry: 0.0,
            dizzy: 0.0,
            look_x: 0.0,
            look_y: 0.0,
            fx: Fx { scale: 1.0, sx: 1.0, sy: 1.0, ..Default::default() },
            t_ms: 0.0,
            zzz: false,
            heart: 0.0,
            wave: false,
            basket: false,
            focus_ring: None,
            lid: 1.0,
        }
    }
}

impl Look {
    fn eye_col(&self) -> Rgb {
        if self.angry > 0.05 {
            hex("ff5a5a")
        } else {
            self.status.unwrap_or(self.eye)
        }
    }
}

// ---------- path helpers ----------

fn oval(cx: f32, cy: f32, rx: f32, ry: f32) -> Option<Path> {
    PathBuilder::from_oval(Rect::from_xywh(cx - rx, cy - ry, rx * 2.0, ry * 2.0)?)
}

fn rrect(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<Path> {
    let r = r.min(w / 2.0).min(h / 2.0);
    let k = 0.4477 * r; // (1 - 0.5523) * r: cubic circle approximation
    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.cubic_to(x + w - k, y, x + w, y + k, x + w, y + r);
    pb.line_to(x + w, y + h - r);
    pb.cubic_to(x + w, y + h - k, x + w - k, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.cubic_to(x + k, y + h, x, y + h - k, x, y + h - r);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + k, x + k, y, x + r, y);
    pb.close();
    pb.finish()
}

/// Arc as a polyline (centre, radius, from..to radians, clockwise in screen space).
fn arc(pb: &mut PathBuilder, cx: f32, cy: f32, r: f32, a0: f32, a1: f32, start: bool) {
    let n = (((a1 - a0).abs() * r) / 2.0).ceil().max(6.0) as usize;
    for i in 0..=n {
        let a = a0 + (a1 - a0) * i as f32 / n as f32;
        let (x, y) = (cx + a.cos() * r, cy + a.sin() * r);
        if i == 0 && start {
            pb.move_to(x, y);
        } else {
            pb.line_to(x, y);
        }
    }
}

fn arc_path(cx: f32, cy: f32, r: f32, a0: f32, a1: f32) -> Option<Path> {
    let mut pb = PathBuilder::new();
    arc(&mut pb, cx, cy, r, a0, a1, true);
    pb.finish()
}

fn poly(pts: &[(f32, f32)], close: bool) -> Option<Path> {
    let mut pb = PathBuilder::new();
    pb.move_to(pts[0].0, pts[0].1);
    for p in &pts[1..] {
        pb.line_to(p.0, p.1);
    }
    if close {
        pb.close();
    }
    pb.finish()
}

fn heart_path() -> Option<Path> {
    let mut pb = PathBuilder::new();
    pb.move_to(0.0, 6.0);
    pb.cubic_to(-9.0, -1.0, -5.0, -9.0, 0.0, -4.0);
    pb.cubic_to(5.0, -9.0, 9.0, -1.0, 0.0, 6.0);
    pb.close();
    pb.finish()
}

struct Canvas<'a> {
    pm: PixmapMut<'a>,
}

impl Canvas<'_> {
    fn fill(&mut self, p: &Option<Path>, paint: &Paint, t: Transform) {
        if let Some(p) = p {
            self.pm.fill_path(p, paint, FillRule::Winding, t, None);
        }
    }
    fn stroke(&mut self, p: &Option<Path>, paint: &Paint, w: f32, t: Transform) {
        if let Some(p) = p {
            self.pm.stroke_path(p, paint, &stroke(w), t, None);
        }
    }
    /// Cheap glow: a few wide translucent strokes under the shape.
    fn glow(&mut self, p: &Option<Path>, c: Rgb, strength: f32, t: Transform) {
        for (w, a) in [(8.0, 0.05), (5.0, 0.09), (2.8, 0.16)] {
            self.stroke(p, &paint(c, a * strength), w, t);
        }
    }
    fn led(&mut self, p: &Option<Path>, c: Rgb, alpha: f32, glow: f32, t: Transform) {
        self.glow(p, c, glow * alpha, t);
        self.fill(p, &paint(c, alpha), t);
    }
}

/// One LED eye in its own frame (side -1 left / +1 right), about 13 units tall.
fn draw_eye(cv: &mut Canvas, t: Transform, side: f32, c: Rgb, alpha: f32, mood: &str, time: f32, glow: f32) {
    let p = paint(c, alpha);
    match mood {
        "focus" => {
            // scanner bar with a travelling bright spot
            cv.led(&rrect(-6.0, -1.7, 12.0, 3.4, 1.7), c, alpha, glow, t);
            let x = (time / 260.0).sin() * 4.0;
            cv.fill(&oval(x, 0.0, 1.6, 1.2), &paint((255, 255, 255), 0.7 * alpha), t);
        }
        "curious" => {
            let r = if side > 0.0 { rrect(-4.2, -8.5, 8.4, 17.0, 4.2) } else { rrect(-3.0, -5.0, 6.0, 10.0, 3.0) };
            cv.led(&r, c, alpha, glow, t);
        }
        "surprised" => {
            let ring = oval(0.0, 0.0, 5.5, 5.5);
            cv.glow(&ring, c, glow * alpha, t);
            cv.stroke(&ring, &p, 2.6, t);
            cv.fill(&oval(0.0, 0.0, 1.4, 1.4), &p, t);
        }
        "sad" => {
            let t2 = t.pre_rotate_at(side * -24.0, 0.0, 2.5);
            cv.led(&rrect(-5.0, 1.0, 10.0, 3.2, 1.6), c, alpha, glow * 0.6, t2);
        }
        "happy" => {
            let ch = poly(&[(-5.0, 2.5), (0.0, -3.0), (5.0, 2.5)], false);
            cv.glow(&ch, c, glow * alpha, t);
            cv.stroke(&ch, &p, 3.0, t);
        }
        "heart" => {
            let h = heart_path();
            let pink = hex("ff5c9a");
            cv.glow(&h, pink, alpha, t);
            cv.fill(&h, &paint(pink, alpha), t);
        }
        "dizzy" => {
            let turn = time / 160.0 * side;
            for i in 0..3 {
                let a0 = turn + i as f32 * 2.0 * PI / 3.0;
                cv.stroke(&arc_path(0.0, 0.0, 5.0, a0, a0 + 1.3), &p, 2.2, t);
            }
        }
        "wink" if side > 0.0 => {
            let ch = poly(&[(-5.0, -1.5), (0.0, 1.5), (5.0, -1.5)], false);
            cv.stroke(&ch, &p, 2.8, t);
        }
        "sleep" | "blink" => {
            cv.led(&rrect(-5.0, -1.1, 10.0, 2.2, 1.1), c, alpha, glow * 0.5, t);
        }
        _ => {
            cv.led(&rrect(-3.3, -6.5, 6.6, 13.0, 3.3), c, alpha, glow, t);
            cv.fill(&rrect(-1.6, -5.0, 3.2, 3.0, 1.5), &paint((255, 255, 255), 0.45 * alpha), t);
        }
    }
}

/// Local-unit box drawn around Nova (room for accessories, the halo, Zzz and the hover glow).
pub const BOX_L: f32 = -70.0;
pub const BOX_T: f32 = -76.0;
pub const BOX_W: f32 = 140.0;
pub const BOX_H: f32 = 154.0;

/// Render the full Nova. Returns (rgba premultiplied, width, height); the head centre sits at
/// (-BOX_L * s, -BOX_T * s) inside the image, with s = diameter / 82.
pub fn render_mascot(diameter: f32, look: &Look) -> (Vec<u8>, u32, u32) {
    let s = diameter / 82.0;
    let (w, h) = ((BOX_W * s).ceil() as u32, (BOX_H * s).ceil() as u32);
    let mut data = vec![0u8; (w * h * 4) as usize];
    {
        let mut cv = Canvas { pm: PixmapMut::from_bytes(&mut data, w, h).unwrap() };
        draw_nova(&mut cv, s, look);
    }
    (data, w, h)
}

/// Half-width of the visor (x -30..30, y -14..16, radius 14) at height y, for clipping scanlines.
fn visor_half_width(y: f32) -> f32 {
    let d = if y < 0.0 { -y } else if y > 2.0 { y - 2.0 } else { 0.0 };
    if d >= 14.0 {
        0.0
    } else {
        16.0 + (14.0f32 * 14.0 - d * d).sqrt()
    }
}

fn draw_nova(cv: &mut Canvas, s: f32, l: &Look) {
    let fx = l.fx;
    let base = Transform::from_translate(-BOX_L * s, -BOX_T * s)
        .pre_rotate((l.t_ms * 0.006).sin() * 0.08 * l.dizzy * 180.0 / PI)
        .pre_scale(s, s);
    let accent = l.eye;
    let eye = l.eye_col();
    let status = l.status.filter(|_| l.angry < 0.05);
    let (mut top, mut bottom) = body_colours(&l.body);
    if l.angry > 0.05 {
        top = hex("7a3434");
        bottom = hex("2a0d0d");
    }

    // hover glow: stays on the "ground" while the head bobs
    let pulse = 0.5 + 0.5 * (l.t_ms / 420.0).sin();
    let hover = oval(0.0, 42.0, 20.0 - 3.0 * fx.dy.abs() / 11.0, 3.6);
    cv.glow(&hover, accent, 0.9 + 0.5 * pulse, base);
    cv.fill(&hover, &paint(accent, 0.22 + 0.12 * pulse), base);

    let t = base
        .pre_translate(0.0, fx.dy)
        .pre_scale(fx.scale * fx.sx, fx.scale * fx.sy)
        .pre_rotate(fx.tilt * 180.0 / PI);

    if let Some(frac) = l.focus_ring {
        let ring = oval(0.0, 0.0, 52.0, 52.0);
        cv.stroke(&ring, &paint((255, 255, 255), 0.10), 4.0, t);
        let a = arc_path(0.0, 0.0, 52.0, -PI / 2.0, -PI / 2.0 + 2.0 * PI * frac.clamp(0.001, 1.0));
        cv.glow(&a, accent, 0.8, t);
        cv.stroke(&a, &paint(accent, 1.0), 4.0, t);
    }

    // status halo floating above the head (busy / done / error colour)
    if let Some(sc) = status {
        let halo = oval(0.0, -43.0, 15.0, 3.6);
        let a = l.blink_alpha.max(0.5);
        cv.glow(&halo, sc, 1.3 * a, t);
        cv.stroke(&halo, &paint(sc, a), 2.2, t);
    }

    // side pods with LED arcs
    for side in [-1.0f32, 1.0] {
        let pod = rrect(side * 40.0 - 5.0, -9.0, 10.0, 20.0, 5.0);
        cv.fill(&pod, &gradient(top, bottom, -9.0, 11.0), t);
        let a = if side < 0.0 { arc_path(side * 40.0, 1.0, 7.0, 0.65 * PI, 1.35 * PI) } else { arc_path(side * 40.0, 1.0, 7.0, -0.35 * PI, 0.35 * PI) };
        cv.glow(&a, accent, 0.6, t);
        cv.stroke(&a, &paint(accent, 0.85), 1.6, t);
    }

    // head shell with a rim light
    let head = rrect(-38.0, -31.0, 76.0, 63.0, 27.0);
    cv.glow(&head, status.unwrap_or(accent), if status.is_some() { 0.9 } else { 0.35 }, t);
    cv.fill(&head, &gradient(top, bottom, -31.0, 32.0), t);
    cv.stroke(&head, &paint(accent, 0.28), 1.2, t);
    cv.fill(&rrect(-22.0, -27.5, 30.0, 3.5, 1.75), &paint((255, 255, 255), 0.16), t);
    // crest light on top
    let crest = rrect(-7.0, -34.5, 14.0, 3.0, 1.5);
    cv.led(&crest, status.unwrap_or(accent), 0.9, 0.7, t);

    // glass visor
    let visor = rrect(-30.0, -14.0, 60.0, 30.0, 14.0);
    cv.fill(&visor, &gradient(hex("03050a"), hex("0f1729"), -14.0, 16.0), t);
    cv.stroke(&visor, &paint(accent, 0.30), 1.0, t);
    let line = paint((255, 255, 255), 0.045);
    let mut y = -11.0f32;
    while y < 15.0 {
        let hw = visor_half_width(y) - 2.0;
        if hw > 0.0 {
            cv.stroke(&poly(&[(-hw, y), (hw, y)], false), &line, 0.8, t);
        }
        y += 3.0;
    }
    cv.fill(&poly(&[(-24.0, -11.0), (-12.0, -11.0), (-20.0, 12.0), (-28.0, 4.0)], true), &paint((255, 255, 255), 0.06), t);

    for side in [-1.0f32, 1.0] {
        let et = t
            .pre_translate(side * 12.0 + l.look_x * 0.8, 1.0 + l.look_y * 0.8)
            .pre_scale(0.92, 0.92 * l.lid.max(0.06));
        draw_eye(cv, et, side, eye, l.blink_alpha, l.mood, l.t_ms, 1.0);
    }

    draw_gear(cv, t, l.outfit, accent);
    draw_decor(cv, t, l, accent);
}

fn draw_gear(cv: &mut Canvas, t: Transform, gear: &str, accent: Rgb) {
    match gear {
        "halo" => {
            let h = oval(0.0, -46.0, 17.0, 4.0);
            cv.glow(&h, hex("ffd36b"), 1.2, t);
            cv.stroke(&h, &paint(hex("ffd36b"), 1.0), 2.4, t);
        }
        "shades" => {
            let bar = rrect(-31.0, -15.0, 62.0, 14.0, 7.0);
            cv.fill(&bar, &gradient(hex("1a1d25"), hex("05060a"), -15.0, -1.0), t);
            cv.stroke(&bar, &paint(accent, 0.7), 1.2, t);
            cv.stroke(&poly(&[(-24.0, -10.0), (-8.0, -10.0)], false), &paint((255, 255, 255), 0.25), 1.2, t);
        }
        "headset" => {
            let band = arc_path(0.0, 0.0, 41.0, 1.08 * PI, 1.92 * PI);
            cv.stroke(&band, &paint(hex("1c1f27"), 1.0), 5.0, t);
            cv.stroke(&band, &paint(accent, 0.55), 1.2, t);
            for side in [-1.0f32, 1.0] {
                let cup = rrect(side * 42.0 - 6.0, -12.0, 12.0, 24.0, 6.0);
                cv.fill(&cup, &paint(hex("15171d"), 1.0), t);
                cv.stroke(&cup, &paint(accent, 0.8), 1.4, t);
            }
            let mic = poly(&[(-42.0, 8.0), (-34.0, 22.0), (-18.0, 25.0)], false);
            cv.stroke(&mic, &paint(hex("1c1f27"), 1.0), 2.4, t);
            cv.led(&oval(-17.0, 25.0, 2.4, 2.4), accent, 1.0, 0.8, t);
        }
        "crown" => {
            let c = hex("ffd36b");
            let p = poly(&[(-18.0, -30.0), (-18.0, -48.0), (-9.0, -39.0), (0.0, -52.0), (9.0, -39.0), (18.0, -48.0), (18.0, -30.0)], true);
            cv.glow(&p, c, 0.9, t);
            cv.fill(&p, &paint(c, 0.18), t);
            cv.stroke(&p, &paint(c, 1.0), 1.8, t);
            cv.led(&oval(0.0, -37.0, 2.6, 2.6), accent, 1.0, 0.8, t);
        }
        "santa" => {
            let mut pb = PathBuilder::new();
            pb.move_to(-26.0, -26.0);
            pb.quad_to(-6.0, -68.0, 28.0, -52.0);
            pb.line_to(22.0, -26.0);
            pb.close();
            cv.fill(&pb.finish(), &paint(hex("e63946"), 1.0), t);
            cv.fill(&rrect(-28.0, -32.0, 54.0, 9.0, 4.5), &paint((255, 255, 255), 1.0), t);
            cv.fill(&oval(29.0, -52.0, 6.0, 6.0), &paint((255, 255, 255), 1.0), t);
        }
        "party" => {
            let cone = poly(&[(-14.0, -29.0), (14.0, -29.0), (2.0, -64.0)], true);
            cv.fill(&cone, &gradient(hex("7b5cff"), hex("ff4fd8"), -64.0, -29.0), t);
            let y = paint(hex("5ef2ff"), 1.0);
            cv.stroke(&poly(&[(-9.0, -38.0), (10.0, -40.0)], false), &y, 2.4, t);
            cv.stroke(&poly(&[(-4.0, -50.0), (7.0, -51.0)], false), &y, 2.4, t);
            cv.led(&oval(2.0, -65.0, 4.0, 4.0), hex("ffd36b"), 1.0, 0.9, t);
        }
        "horns" => {
            let red = hex("ff3b5c");
            for side in [-1.0f32, 1.0] {
                let h = poly(&[(side * 14.0, -28.0), (side * 26.0, -50.0), (side * 24.0, -27.0)], true);
                cv.glow(&h, red, 1.0, t);
                cv.fill(&h, &paint(red, 0.9), t);
            }
        }
        _ => {}
    }
}

fn draw_decor(cv: &mut Canvas, t: Transform, l: &Look, accent: Rgb) {
    if l.heart > 0.0 && l.heart < 1.0 {
        let k = l.heart;
        let a = if k > 0.7 { (1.0 - k) / 0.3 } else { 1.0 };
        let ht = t.pre_translate(22.0 + 3.0 * (6.0 * k).sin(), -36.0 - 22.0 * k).pre_scale(1.0 + 0.6 * k, 1.0 + 0.6 * k);
        let pink = hex("ff5c9a");
        cv.glow(&heart_path(), pink, a, ht);
        cv.fill(&heart_path(), &paint(pink, a), ht);
    }
    if l.zzz {
        let ts = l.t_ms / 1000.0;
        for i in 0..3 {
            let k = (ts * 0.5 + i as f32 / 3.0).fract();
            let size = if i == 0 { 5.0 } else { 7.0 };
            let (x, y) = (32.0 + 18.0 * k, -22.0 - 34.0 * k);
            let z = poly(&[(x - size / 2.0, y - size), (x + size / 2.0, y - size), (x - size / 2.0, y), (x + size / 2.0, y)], false);
            cv.stroke(&z, &paint(accent, 1.0 - k), 2.0, t);
        }
    }
    if l.wave {
        // greeting: a spinning four-point spark next to the head
        let st = t.pre_translate(50.0, -18.0).pre_rotate(l.t_ms / 6.0).pre_scale(1.0 + 0.2 * (l.t_ms / 90.0).sin(), 1.0 + 0.2 * (l.t_ms / 90.0).sin());
        let star = poly(&[(0.0, -9.0), (2.2, -2.2), (9.0, 0.0), (2.2, 2.2), (0.0, 9.0), (-2.2, 2.2), (-9.0, 0.0), (-2.2, -2.2)], true);
        cv.led(&star, accent, 1.0, 1.0, st);
    }
    if l.basket {
        // holographic carry crate under Nova
        let bt = t.pre_translate(0.0, 52.0);
        let front = rrect(-26.0, -8.0, 52.0, 26.0, 4.0);
        cv.fill(&front, &paint(accent, 0.12), bt);
        cv.glow(&front, accent, 0.7, bt);
        cv.stroke(&front, &paint(accent, 0.9), 1.4, bt);
        for x in [-13.0f32, 0.0, 13.0] {
            cv.stroke(&poly(&[(x, -6.0), (x, 16.0)], false), &paint(accent, 0.35), 1.0, bt);
        }
    }
}

/// Nova's small LED eyes for the rest island and header. Image of 44×26 px × size.
pub fn render_island_eyes(size: f32, look: &Look) -> (Vec<u8>, u32, u32) {
    let (w, h) = ((44.0 * size).ceil() as u32, (26.0 * size).ceil() as u32);
    let mut data = vec![0u8; (w * h * 4) as usize];
    {
        let mut cv = Canvas { pm: PixmapMut::from_bytes(&mut data, w, h).unwrap() };
        let fx = look.fx;
        let base = Transform::from_translate(w as f32 / 2.0, h as f32 / 2.0 + fx.dy * 0.18 * size)
            .pre_rotate(((look.t_ms * 0.006).sin() * 0.08 * look.dizzy + fx.tilt * 0.5) * 180.0 / PI)
            .pre_scale(fx.scale * fx.sx, fx.scale / fx.sy.max(0.2));
        let c = look.eye_col();
        // faint visor behind the eyes
        let vs = base.pre_scale(size, size * look.lid.max(0.3));
        let visor = rrect(-18.0, -8.0, 36.0, 16.0, 8.0);
        cv.fill(&visor, &paint(hex("0c1424"), 0.9), vs);
        cv.stroke(&visor, &paint(c, 0.22), 0.8, vs);
        for side in [-1.0f32, 1.0] {
            let t = base
                .pre_translate(side * 8.5 * size + look.look_x * size, look.look_y * size)
                .pre_scale(0.6 * size, 0.6 * size * look.lid.max(0.06));
            draw_eye(&mut cv, t, side, c, look.blink_alpha, look.mood, look.t_ms, 0.8);
        }
    }
    (data, w, h)
}

/// App / tray icon: Nova's visor with two LED eyes on a dark rounded square.
pub fn render_icon(size: u32, eye: Rgb) -> (Vec<u8>, u32, u32) {
    let mut data = vec![0u8; (size * size * 4) as usize];
    {
        let mut cv = Canvas { pm: PixmapMut::from_bytes(&mut data, size, size).unwrap() };
        let s = size as f32 / 32.0;
        let t = Transform::from_scale(s, s);
        let head = rrect(1.0, 3.0, 30.0, 26.0, 11.0);
        cv.fill(&head, &gradient(hex("2c313b"), hex("0b0d12"), 3.0, 29.0), t);
        cv.stroke(&head, &paint(eye, 0.35), 0.8, t);
        cv.fill(&rrect(4.5, 9.5, 23.0, 13.0, 6.5), &paint(hex("03050a"), 1.0), t);
        for x in [11.5f32, 20.5] {
            cv.led(&rrect(x - 1.7, 12.0, 3.4, 8.0, 1.7), eye, 1.0, 0.5, t);
        }
    }
    (data, size, size)
}

/// A Windows .ico with Nova's icon at the usual sizes (32-bit BMP entries), for the exe resource.
/// 256 px is left out: as a BMP it alone would add 256 KB to the exe; Windows scales the 128 px one.
#[cfg(test)]
pub fn ico_bytes() -> Vec<u8> {
    let sizes = [16u32, 24, 32, 48, 64, 128];
    let images: Vec<Vec<u8>> = sizes
        .iter()
        .map(|&n| {
            let (px, w, h) = render_icon(n, eye_colour("cyan"));
            let mut b = Vec::new();
            for v in [40u32, w, h * 2] {
                b.extend(v.to_le_bytes()); // BITMAPINFOHEADER: size, width, height (x2: colour + mask)
            }
            b.extend(1u16.to_le_bytes());
            b.extend(32u16.to_le_bytes());
            b.extend([0u8; 24]);
            for row in px.chunks_exact(w as usize * 4).rev() {
                for p in row.chunks_exact(4) {
                    // premultiplied RGBA -> straight BGRA
                    let a = p[3] as u32;
                    let un = |c: u8| if a == 0 { 0 } else { ((c as u32 * 255 + a / 2) / a).min(255) as u8 };
                    b.extend([un(p[2]), un(p[1]), un(p[0]), p[3]]);
                }
            }
            b.extend(vec![0u8; (w.div_ceil(32) * 4 * h) as usize]); // AND mask (unused with alpha)
            b
        })
        .collect();
    let mut out = Vec::new();
    out.extend([0u8, 0, 1, 0]);
    out.extend((sizes.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * sizes.len() as u32;
    for (n, img) in sizes.iter().zip(&images) {
        let d = if *n >= 256 { 0 } else { *n as u8 };
        out.extend([d, d, 0, 0]);
        out.extend(1u16.to_le_bytes());
        out.extend(32u16.to_le_bytes());
        out.extend((img.len() as u32).to_le_bytes());
        out.extend(offset.to_le_bytes());
        offset += img.len() as u32;
    }
    for img in images {
        out.extend(img);
    }
    out
}

pub fn to_image((data, w, h): (Vec<u8>, u32, u32)) -> slint::Image {
    let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(&data, w, h);
    slint::Image::from_rgba8_premultiplied(buf)
}

// ---------- expression engine ----------

/// Timed state that drives `Look`.
pub struct Engine {
    pub hop_at: f32,
    pub hop_len: f32,
    pub feel: Option<(&'static str, f32)>, // (mood, until)
    pub angry: f32,
    pub dizzy_until: f32,
    pub pokes: Vec<f32>,
    pub next_blink: f32,
    pub blink_until: f32,
    pub wink: bool,
    pub heart_at: Option<(f32, f32)>, // (start, duration)
    pub wave_until: f32,
    pub pop_at: Option<f32>,
    pub squash_at: Option<f32>,
    pub dance_move: Option<u32>,
    /// How hard Nova dances: follows the real audio level (1.0 = normal).
    pub dance_energy: f32,
    pub last_activity: f32,
    pub look_x: f32,
    pub look_y: f32,
    seed: u32,
}

impl Default for Engine {
    fn default() -> Self {
        Engine {
            hop_at: -1e9,
            hop_len: 700.0,
            feel: None,
            angry: 0.0,
            dizzy_until: 0.0,
            pokes: vec![],
            next_blink: 3000.0,
            blink_until: 0.0,
            wink: false,
            heart_at: None,
            wave_until: 0.0,
            pop_at: None,
            squash_at: None,
            dance_move: None,
            dance_energy: 1.0,
            last_activity: 0.0,
            look_x: 0.0,
            look_y: 0.0,
            seed: 0x9e3779b9,
        }
    }
}

pub enum PokeResult {
    Normal,
    Angry,
    Dizzy,
}

impl Engine {
    fn rand(&mut self) -> f32 {
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 17;
        self.seed ^= self.seed << 5;
        (self.seed % 10000) as f32 / 10000.0
    }
    pub fn hop(&mut self, now: f32) {
        self.hop_at = now;
        self.hop_len = 700.0;
    }
    pub fn feel(&mut self, mood: &'static str, now: f32, ms: f32) {
        self.feel = Some((mood, now + ms.min(120_000.0)));
    }
    pub fn heart(&mut self, now: f32, ms: f32) {
        self.heart_at = Some((now, ms));
    }
    pub fn wake(&mut self, now: f32) {
        self.last_activity = now;
    }
    pub fn poke(&mut self, now: f32) -> PokeResult {
        self.wake(now);
        self.pokes.retain(|&t| now - t < 1600.0);
        self.pokes.push(now);
        self.hop(now);
        let n = self.pokes.len();
        if n >= 6 {
            self.pokes.clear();
            self.dizzy_until = now + 2600.0;
            PokeResult::Dizzy
        } else if n >= 3 {
            self.angry = 1.0;
            self.feel("surprised", now, 900.0);
            PokeResult::Angry
        } else {
            self.feel("surprised", now, 400.0);
            PokeResult::Normal
        }
    }
    /// Is anything moving that needs ~30 fps redraws?
    pub fn animating(&self, now: f32) -> bool {
        now - self.hop_at < self.hop_len
            || self.angry > 0.0
            || now < self.dizzy_until
            || now < self.blink_until
            || now < self.wave_until
            || self.heart_at.map_or(false, |(s, d)| now - s < d)
            || self.pop_at.map_or(false, |s| now - s < 420.0)
            || self.squash_at.map_or(false, |s| now - s < 900.0)
            || self.dance_move.is_some()
    }

    /// Compute this frame's look. `status_mood` is the face for the Claude state (if Faces on).
    pub fn frame(&mut self, now: f32, dt: f32, status_mood: Option<&'static str>, blink_on: bool, sleeping: bool, look: &mut Look, target_look: (f32, f32)) {
        let mut fx = Fx { scale: 1.0, sx: 1.0, sy: 1.0, ..Default::default() };
        let mut mood: &'static str = "";
        // look follow
        let k = 1.0 - (-10.0 * dt / 1000.0).exp();
        self.look_x += (target_look.0 - self.look_x) * k;
        self.look_y += (target_look.1 - self.look_y) * k;
        look.look_x = self.look_x;
        look.look_y = self.look_y;
        // angry decays -0.12 per 100 ms
        if self.angry > 0.0 {
            self.angry = (self.angry - 0.0012 * dt).max(0.0);
        }
        let dizzy = if now < self.dizzy_until { 1.0 } else { ((self.dizzy_until + 667.0 - now) / 667.0).clamp(0.0, 1.0) };
        if let Some(m) = status_mood {
            mood = m;
        }
        if let Some((m, until)) = self.feel {
            if now < until {
                mood = m;
            } else {
                self.feel = None;
            }
        }
        if dizzy > 0.0 {
            mood = "dizzy";
        }
        let hk = (now - self.hop_at) / self.hop_len;
        if (0.0..1.0).contains(&hk) {
            fx.dy -= (PI * hk).sin().abs() * 11.0 * (1.0 - hk / 2.0);
            fx.scale = 1.0 + 0.06 * (PI * hk).sin();
        }
        if let Some(start) = self.pop_at {
            let k = ((now - start) / 420.0).clamp(0.0, 1.0);
            let e = 1.0 + 2.70158 * (k - 1.0).powi(3) + 1.70158 * (k - 1.0).powi(2);
            fx.scale *= e.max(0.0);
            if k >= 1.0 {
                self.pop_at = None;
            }
        }
        if let Some(start) = self.squash_at {
            let t = (now - start) / 1000.0;
            let sq = 0.3 * (-7.0 * t).exp() * (2.0 * PI * 3.2 * t).sin();
            fx.sx += sq;
            fx.sy -= sq;
            if t > 0.9 {
                self.squash_at = None;
            }
        }
        if mood.is_empty() {
            if let Some(m) = self.dance_move {
                let t = now;
                let (dy0, tilt0) = (fx.dy, fx.tilt);
                match m {
                    0 => {
                        fx.dy -= (t / 250.0).sin().abs() * 3.0;
                        fx.tilt = 0.07 * (t / 500.0).sin();
                    }
                    1 => {
                        fx.tilt = 0.16 * (t / 380.0).sin();
                        fx.dy -= 1.5 * (t / 380.0).sin().abs();
                    }
                    2 => {
                        fx.dy -= 4.0 * (t / 180.0).sin().abs();
                        fx.scale *= 1.0 + 0.04 * (t / 180.0).sin().abs();
                    }
                    _ => {
                        fx.tilt = 0.08 * (t / 120.0).sin();
                        fx.dy -= 2.0 * (t / 240.0).sin().abs();
                    }
                }
                fx.dy = dy0 + (fx.dy - dy0) * self.dance_energy;
                fx.tilt = tilt0 + (fx.tilt - tilt0) * self.dance_energy;
            } else if sleeping {
                mood = "sleep";
                fx.dy += 1.5 * (now / 900.0).sin();
            }
        }
        if mood == "sad" {
            fx.dy += 2.0;
        }
        // idle blinks
        if mood.is_empty() && blink_on {
            if now >= self.next_blink && now >= self.blink_until {
                self.wink = self.rand() < 0.15;
                self.blink_until = now + if self.wink { 450.0 } else { 140.0 };
                self.next_blink = now + 2500.0 + self.rand() * 3500.0;
            }
            if now < self.blink_until {
                mood = if self.wink { "wink" } else { "blink" };
            }
        }
        look.fx = fx;
        look.mood = mood;
        look.angry = self.angry;
        look.dizzy = dizzy;
        look.zzz = mood == "sleep";
        look.wave = now < self.wave_until;
        look.heart = match self.heart_at {
            Some((s, d)) if now - s < d => (now - s) / d,
            _ => 0.0,
        };
        look.t_ms = now;
    }
}

/// Dance move picked from the track (hash % 4), as the original.
pub fn dance_move(track: &str) -> u32 {
    let mut h: u32 = 7;
    for c in track.encode_utf16() {
        h = h.wrapping_mul(31).wrapping_add(c as u32);
    }
    h % 4
}

/// Face for a Claude state (Faces pref on).
pub fn status_mood(state: &str, permission: bool) -> Option<&'static str> {
    match state {
        _ if permission => Some("surprised"),
        "running" | "sending" => Some("focus"),
        "question" => Some("curious"),
        "done" => Some("happy"),
        _ => None,
    }
}

/// Accessory for today in "auto" mode: seasonal gear, otherwise none.
pub fn auto_gear(month: u32, day: u32, seasonal: bool) -> &'static str {
    if seasonal {
        match (month, day) {
            (12, 1..=26) => return "santa",
            (12, 31) | (1, 1) => return "party",
            (10, 24..=31) => return "horns",
            _ => {}
        }
    }
    ""
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn renders_without_panic() {
        let mut l = Look::default();
        for mood in ["", "focus", "curious", "surprised", "sad", "happy", "heart", "dizzy", "wink", "sleep"] {
            l.mood = mood;
            for gear in ["", "halo", "shades", "headset", "crown", "santa", "party", "horns"] {
                l.outfit = gear;
                let (d, w, h) = render_mascot(60.0, &l);
                assert_eq!(d.len() as u32, w * h * 4);
                assert!(d.iter().any(|&b| b != 0));
            }
        }
        l.body = "arctic".into();
        l.status = Some(hex("ff9a1f"));
        l.basket = true;
        l.wave = true;
        l.focus_ring = Some(0.4);
        assert!(render_mascot(60.0, &l).0.iter().any(|&b| b != 0));
        assert!(render_island_eyes(1.0, &l).0.iter().any(|&b| b != 0));
        assert!(render_icon(32, eye_colour("cyan")).0.iter().any(|&b| b != 0));
    }
    #[test]
    fn unknown_presets_fall_back() {
        assert_eq!(body_colours("cloud"), body_colours("graphite"));
        assert_eq!(eye_colour("nope"), eye_colour("cyan"));
        assert!(visor_half_width(1.0) > 29.0 && visor_half_width(-14.0) < 17.0);
    }
    #[test]
    fn dance_hash_is_stable() {
        assert_eq!(dance_move("abc"), dance_move("abc"));
        let ico = ico_bytes();
        assert_eq!((&ico[..4], ico[4]), (&[0u8, 0, 1, 0][..], 6));
        assert!(dance_move("x") < 4);
    }
    #[test]
    fn seasonal_gear() {
        assert_eq!(auto_gear(12, 4, true), "santa");
        assert_eq!(auto_gear(10, 31, true), "horns");
        assert_eq!(auto_gear(6, 1, true), "");
        assert_eq!(auto_gear(12, 4, false), "");
    }
    #[test]
    fn pokes_escalate() {
        let mut e = Engine::default();
        assert!(matches!(e.poke(0.0), PokeResult::Normal));
        e.poke(100.0);
        assert!(matches!(e.poke(200.0), PokeResult::Angry));
        e.poke(300.0);
        e.poke(400.0);
        assert!(matches!(e.poke(500.0), PokeResult::Dizzy));
    }

    /// Regenerates assets/notiq.ico (embedded into notiq.exe by build.rs): `cargo test write_icon -- --ignored`.
    #[test]
    #[ignore]
    fn write_icon() {
        std::fs::write(concat!(env!("CARGO_MANIFEST_DIR"), "/assets/notiq.ico"), ico_bytes()).unwrap();
    }
}
