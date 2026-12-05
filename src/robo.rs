//! Robo: vector drawing (tiny-skia) + expression engine (moods, hops, blinks, dances).
//! Local frame: diameter 82 = scale 1, origin at body centre, +y down.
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

fn stroke(w: f32) -> Stroke {
    Stroke { width: w, line_cap: LineCap::Round, line_join: LineJoin::Round, ..Default::default() }
}

/// Body colour presets: (shell1, shell2, blob style?)
pub fn body_colours(name: &str) -> (Rgb, Rgb, bool) {
    match name {
        "mint" => (hex("f4fff6"), hex("c9f0d6"), true),
        "sky" => (hex("f3f8ff"), hex("cfe0ff"), true),
        "rose" => (hex("fff4f8"), hex("ffd3e4"), true),
        "classic" => (hex("59695d"), hex("344239"), false),
        "night" => (hex("3a3f47"), hex("1c1f24"), false),
        "blue" => (hex("4f6f9e"), hex("2c3f5e"), false),
        "purple" => (hex("6e5a9e"), hex("3b2f5e"), false),
        "pink" => (hex("a5637f"), hex("5e3446"), false),
        "gold" => (hex("9e8a4f"), hex("5e4f2c"), false),
        _ => (hex("ffffff"), hex("e2ece6"), true), // cloud
    }
}

pub fn eye_colour(name: &str) -> Rgb {
    hex(match name {
        "white" => "ffffff",
        "blue" => "8fd3ff",
        "pink" => "ffb3d9",
        "purple" => "c9a7ff",
        "yellow" => "fff3a3",
        _ => "e3ffd4", // mint
    })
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
    pub outfit: &'static str, // "", hat, shades, crown, orange, santa, witch
    pub angry: f32,
    pub dizzy: f32,
    pub look_x: f32,
    pub look_y: f32,
    pub fx: Fx,
    pub t_ms: f32,
    pub zzz: bool,
    pub heart: f32,  // 0 = none, else 0..1 progress of floating heart
    pub wave: bool,  // waving mitten
    pub basket: bool,
    pub focus_ring: Option<f32>, // remaining fraction
    pub lid: f32,    // eye vertical scale (intro / goodbye)
}

impl Default for Look {
    fn default() -> Self {
        Look {
            body: "cloud".into(),
            eye: eye_colour("mint"),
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
            hex("ff6b6b")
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

/// Arc as a polyline (centre, radius, from..to radians, clockwise in screen space like canvas).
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

fn heart_path(scale_y_top: f32) -> Option<Path> {
    // M(0,6) C(-9,-1 -5,-9 0,-4) C(5,-9 9,-1 0,6)
    let _ = scale_y_top;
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
        for (w, a) in [(9.0, 0.06), (6.0, 0.10), (3.5, 0.16)] {
            self.stroke(p, &paint(c, a * strength), w, t);
        }
    }
}

/// One eye in its own local frame (side -1 left / +1 right).
fn draw_eye(cv: &mut Canvas, t: Transform, side: f32, c: Rgb, alpha: f32, mood: &str, time: f32, glow: f32) {
    let p = paint(c, alpha);
    match mood {
        "focus" => {
            let s = oval(0.0, 1.0, 5.5, 4.0);
            cv.glow(&s, c, glow * alpha, t);
            cv.fill(&s, &p, t);
        }
        "curious" => {
            let s = oval(0.0, 0.0, 6.0, 9.5);
            cv.glow(&s, c, glow * alpha, t);
            cv.fill(&s, &p, t);
        }
        "surprised" => {
            let s = oval(0.0, 0.0, 7.0, 7.0);
            cv.glow(&s, c, glow * alpha, t);
            cv.fill(&s, &p, t);
        }
        "sad" => {
            let s = oval(0.0, 2.0, 4.5, 6.5);
            let t2 = t.pre_rotate_at(side * -0.45 * 180.0 / PI, 0.0, 2.0);
            cv.fill(&s, &p, t2);
        }
        "happy" => {
            let mut pb = PathBuilder::new();
            arc(&mut pb, 0.0, 3.0, 5.0, 1.15 * PI, 1.85 * PI, true);
            cv.stroke(&pb.finish(), &p, 3.0, t);
        }
        "heart" => {
            cv.fill(&heart_path(1.0), &paint(hex("ff5c8a"), alpha), t);
        }
        "dizzy" => {
            let turn = time / 140.0 * side;
            let mut pb = PathBuilder::new();
            let mut a = 0.0f32;
            let mut first = true;
            while a <= 4.0 * PI {
                let r = 0.55 * a;
                let (x, y) = ((a + turn).cos() * r, (a + turn).sin() * r);
                if first {
                    pb.move_to(x, y);
                    first = false;
                } else {
                    pb.line_to(x, y);
                }
                a += 0.3;
            }
            cv.stroke(&pb.finish(), &p, 2.2, t);
        }
        "wink" if side > 0.0 => {
            cv.stroke(&poly(&[(-5.0, 2.0), (5.0, 2.0)], false), &p, 3.0, t);
        }
        "sleep" | "blink" => {
            let mut pb = PathBuilder::new();
            arc(&mut pb, 0.0, -2.0, 5.0, 0.15 * PI, 0.85 * PI, true);
            cv.stroke(&pb.finish(), &p, 3.0, t);
        }
        _ => {
            let s = oval(0.0, 0.0, 5.0, 8.0);
            cv.glow(&s, c, glow * alpha, t);
            cv.fill(&s, &p, t);
        }
    }
}

/// Local-unit box drawn around Robo (room for hats, antenna, Zzz, mitten, basket).
pub const BOX_L: f32 = -70.0;
pub const BOX_T: f32 = -76.0;
pub const BOX_W: f32 = 140.0;
pub const BOX_H: f32 = 154.0;

/// Render the full Robo. Returns (rgba premultiplied, width, height); the body centre sits at
/// (-BOX_L * s, -BOX_T * s) inside the image, with s = diameter / 82.
pub fn render_robo(diameter: f32, look: &Look) -> (Vec<u8>, u32, u32) {
    let s = diameter / 82.0;
    let (w, h) = ((BOX_W * s).ceil() as u32, (BOX_H * s).ceil() as u32);
    let mut data = vec![0u8; (w * h * 4) as usize];
    {
        let mut cv = Canvas { pm: PixmapMut::from_bytes(&mut data, w, h).unwrap() };
        draw_robo(&mut cv, s, look);
    }
    (data, w, h)
}

fn draw_robo(cv: &mut Canvas, s: f32, l: &Look) {
    let fx = l.fx;
    let base = Transform::from_translate(-BOX_L * s, -BOX_T * s)
        .pre_rotate((l.t_ms * 0.006).sin() * 0.08 * l.dizzy * 180.0 / PI)
        .pre_scale(s, s);
    // ground shadow is not affected by hops
    cv.fill(&oval(0.0, 32.0, 30.0, 5.0), &paint((0, 0, 0), 0.35), base);
    let t = base
        .pre_translate(0.0, fx.dy)
        .pre_scale(fx.scale * fx.sx, fx.scale * fx.sy)
        .pre_rotate(fx.tilt * 180.0 / PI);

    let (mut shell1, mut shell2, blob) = body_colours(&l.body);
    let eye = l.eye_col();
    let status = l.status.filter(|_| l.angry < 0.05);
    if l.angry > 0.05 {
        if blob {
            shell2 = hex("ffd9d9");
        } else {
            shell1 = hex("795151");
            shell2 = hex("462929");
        }
    }
    let hatted = matches!(l.outfit, "hat" | "crown" | "orange" | "santa" | "witch");

    if let Some(frac) = l.focus_ring {
        let ring = oval(0.0, 0.0, 50.0, 50.0);
        cv.stroke(&ring, &paint((255, 255, 255), 0.12), 5.0, t);
        let mut pb = PathBuilder::new();
        arc(&mut pb, 0.0, 0.0, 50.0, -PI / 2.0, -PI / 2.0 + 2.0 * PI * frac.clamp(0.001, 1.0), true);
        cv.stroke(&pb.finish(), &paint(hex("ffc93c"), 1.0), 5.0, t);
    }

    if blob {
        let top = if hatted { -56.0 } else { -40.0 };
        let mut pb = PathBuilder::new();
        pb.move_to(0.0, -27.0);
        pb.quad_to(2.0, (top - 27.0) / 2.0 - 2.0, 0.0, top);
        cv.stroke(&pb.finish(), &paint(shell2, 1.0), 3.0, t);
        let bulb = oval(0.0, top - 3.0, 5.0, 5.0);
        let bulb_c = status.unwrap_or(hex("f2f6f3"));
        let bulb_a = if status.is_some() { l.blink_alpha.max(0.55) } else { 1.0 };
        if status.is_some() {
            cv.glow(&bulb, bulb_c, 1.2, t);
        }
        cv.fill(&bulb, &paint(bulb_c, bulb_a), t);
        // body with vertical gradient shell1 -> shell2
        let body = oval(0.0, 2.0, 37.0, 30.0);
        cv.glow(&body, status.unwrap_or((255, 255, 255)), if status.is_some() { 1.0 } else { 0.6 }, t);
        let mut bp = Paint::default();
        bp.anti_alias = true;
        bp.shader = LinearGradient::new(
            Point::from_xy(0.0, -28.0),
            Point::from_xy(0.0, 30.0),
            vec![GradientStop::new(0.0, col(shell1, 1.0)), GradientStop::new(1.0, col(shell2, 1.0))],
            SpreadMode::Pad,
            Transform::identity(),
        )
        .unwrap();
        cv.fill(&body, &bp, t);
        for sx in [-1.0f32, 1.0] {
            cv.fill(&rrect(sx * 37.0 - 4.0, -4.0, 8.0, 14.0, 4.0), &paint(shell2, 1.0), t);
        }
        let mut vp = Paint::default();
        vp.anti_alias = true;
        vp.shader = LinearGradient::new(
            Point::from_xy(0.0, -16.0),
            Point::from_xy(0.0, 18.0),
            vec![GradientStop::new(0.0, col(hex("20242a"), 1.0)), GradientStop::new(1.0, col(hex("0b0d10"), 1.0))],
            SpreadMode::Pad,
            Transform::identity(),
        )
        .unwrap();
        cv.fill(&rrect(-27.0, -14.0, 54.0, 32.0, 14.0), &vp, t);
        cv.fill(&rrect(-22.0, -11.0, 26.0, 4.0, 2.0), &paint((255, 255, 255), 0.18), t);
        for side in [-1.0f32, 1.0] {
            let et = t
                .pre_translate(side * 12.0 + l.look_x * 0.8, 2.0 + l.look_y * 0.8)
                .pre_scale(0.82, 0.82 * l.lid.max(0.06));
            draw_eye(cv, et, side, eye, l.blink_alpha, l.mood, l.t_ms, 1.0);
        }
    } else {
        let mut pb = PathBuilder::new();
        pb.move_to(-8.0, -28.0);
        pb.quad_to(0.0, -42.0, 8.0, -28.0);
        pb.line_to(13.0, -13.0);
        pb.close();
        cv.fill(&pb.finish(), &paint(shell2, 1.0), t);
        let body = oval(0.0, 0.0, 41.0, 32.0);
        if let Some(sc) = status {
            cv.glow(&body, sc, 1.0, t);
        }
        let mut bp = Paint::default();
        bp.anti_alias = true;
        bp.shader = RadialGradient::new(
            Point::from_xy(-13.0, -10.0),
            Point::from_xy(0.0, 0.0),
            43.0,
            vec![GradientStop::new(0.0, col(shell1, 1.0)), GradientStop::new(1.0, col(hex("101511"), 1.0))],
            SpreadMode::Pad,
            Transform::identity(),
        )
        .unwrap();
        cv.fill(&body, &bp, t);
        cv.fill(&oval(0.0, 3.0, 28.0, 22.0), &paint(hex("030504"), 1.0), t);
        for side in [-1.0f32, 1.0] {
            let et = t.pre_translate(side * 15.0 + l.look_x, 3.0 + l.look_y).pre_scale(1.0, l.lid.max(0.06));
            draw_eye(cv, et, side, eye, l.blink_alpha, l.mood, l.t_ms, 1.0);
        }
    }

    draw_outfit(cv, t, l.outfit);
    draw_decor(cv, t, l, shell1);
}

fn draw_outfit(cv: &mut Canvas, t: Transform, outfit: &str) {
    match outfit {
        "hat" => {
            cv.fill(&poly(&[(-15.0, -27.0), (15.0, -27.0), (3.0, -62.0)], true), &paint(hex("f72585"), 1.0), t);
            let y = paint(hex("ffd166"), 1.0);
            cv.stroke(&poly(&[(-9.0, -38.0), (10.0, -40.0)], false), &y, 3.0, t);
            cv.stroke(&poly(&[(-3.0, -50.0), (7.0, -51.0)], false), &y, 3.0, t);
            cv.fill(&oval(3.0, -63.0, 5.0, 5.0), &y, t);
        }
        "shades" => {
            for sx in [-1.0f32, 1.0] {
                let r = rrect(sx * 15.0 - 9.0, -24.0, 18.0, 11.0, 4.0);
                cv.fill(&r, &paint(hex("111111"), 1.0), t);
                cv.stroke(&r, &paint(hex("555555"), 1.0), 2.0, t);
            }
            cv.stroke(&poly(&[(-6.0, -19.0), (6.0, -19.0)], false), &paint(hex("555555"), 1.0), 2.0, t);
        }
        "crown" | "orange" => {
            let (c, gem) = if outfit == "crown" { (hex("ffc93c"), hex("f72585")) } else { (hex("ff7a00"), hex("ffffff")) };
            let p = poly(&[(-20.0, -24.0), (-20.0, -44.0), (-10.0, -34.0), (0.0, -48.0), (10.0, -34.0), (20.0, -44.0), (20.0, -24.0)], true);
            cv.glow(&p, c, 1.0, t);
            cv.fill(&p, &paint(c, 1.0), t);
            cv.fill(&oval(0.0, -32.0, 3.5, 3.5), &paint(gem, 1.0), t);
        }
        "santa" => {
            let mut pb = PathBuilder::new();
            pb.move_to(-24.0, -24.0);
            pb.quad_to(-6.0, -66.0, 26.0, -50.0);
            pb.line_to(20.0, -24.0);
            pb.close();
            cv.fill(&pb.finish(), &paint(hex("e63946"), 1.0), t);
            cv.fill(&rrect(-26.0, -30.0, 50.0, 9.0, 4.5), &paint((255, 255, 255), 1.0), t);
            cv.fill(&oval(27.0, -50.0, 6.0, 6.0), &paint((255, 255, 255), 1.0), t);
        }
        "witch" => {
            let c = paint(hex("2b1d3a"), 1.0);
            cv.fill(&oval(0.0, -26.0, 34.0, 6.0), &c, t);
            cv.fill(&poly(&[(-16.0, -27.0), (16.0, -27.0), (10.0, -54.0), (20.0, -66.0), (2.0, -56.0)], true), &c, t);
            cv.fill(&rrect(-15.0, -33.0, 30.0, 5.0, 0.0), &paint(hex("ff9a1f"), 1.0), t);
        }
        _ => {}
    }
}

fn draw_decor(cv: &mut Canvas, t: Transform, l: &Look, shell1: Rgb) {
    if l.heart > 0.0 && l.heart < 1.0 {
        let k = l.heart;
        let a = if k > 0.7 { (1.0 - k) / 0.3 } else { 1.0 };
        let ht = t.pre_translate(20.0 + 3.0 * (6.0 * k).sin(), -34.0 - 22.0 * k).pre_scale(1.0 + 0.6 * k, 1.0 + 0.6 * k);
        cv.fill(&heart_path(1.0), &paint(hex("ff7eb6"), a), ht);
    }
    if l.zzz {
        // letters drawn as strokes (z, Z, Z)
        let ts = l.t_ms / 1000.0;
        for i in 0..3 {
            let k = (ts * 0.5 + i as f32 / 3.0).fract();
            let size = if i == 0 { 5.0 } else { 7.0 };
            let (x, y) = (30.0 + 18.0 * k, -20.0 - 34.0 * k);
            let z = poly(&[(x - size / 2.0, y - size), (x + size / 2.0, y - size), (x - size / 2.0, y), (x + size / 2.0, y)], false);
            cv.stroke(&z, &paint(hex("c6e994"), 1.0 - k), 2.0, t);
        }
    }
    if l.wave {
        let wt = t.pre_translate(50.0, -14.0).pre_rotate(0.55 * (l.t_ms / 85.0).sin() * 180.0 / PI);
        let m = oval(0.0, 0.0, 8.0, 10.0);
        cv.fill(&m, &paint(shell1, 1.0), wt);
        cv.stroke(&m, &paint((0, 0, 0), 0.35), 1.5, wt);
        let th = oval(0.0, 0.0, 3.5, 4.5);
        let tt = wt.pre_translate(-6.0, 3.0).pre_rotate(-0.6 * 180.0 / PI);
        cv.fill(&th, &paint(shell1, 1.0), tt);
        cv.stroke(&th, &paint((0, 0, 0), 0.35), 1.5, tt);
    }
    if l.basket {
        let bt = t.pre_translate(0.0, 48.0);
        let body = poly(&[(-36.0, -8.0), (36.0, -8.0), (26.0, 24.0), (-26.0, 24.0)], true);
        let mut bp = Paint::default();
        bp.anti_alias = true;
        bp.shader = LinearGradient::new(
            Point::from_xy(0.0, -8.0),
            Point::from_xy(0.0, 24.0),
            vec![GradientStop::new(0.0, col(hex("c98d4a"), 1.0)), GradientStop::new(1.0, col(hex("8a5a2b"), 1.0))],
            SpreadMode::Pad,
            Transform::identity(),
        )
        .unwrap();
        cv.fill(&body, &bp, bt);
        let weave = paint((70, 40, 15), 0.55);
        for y in [2.0f32, 12.0] {
            let half = 36.0 - (y + 8.0) * 10.0 / 32.0;
            cv.stroke(&poly(&[(-half, y), (half, y)], false), &weave, 2.0, bt);
        }
        for x in [-20.0f32, -7.0, 7.0, 20.0] {
            cv.stroke(&poly(&[(x, -8.0), (x * 0.75, 24.0)], false), &weave, 2.0, bt);
        }
        cv.fill(&rrect(-39.0, -13.0, 78.0, 8.0, 4.0), &paint(hex("d9a05c"), 1.0), bt);
    }
}

/// Robo's small "island eyes" (rest island, header). Image of 44×26 px × size, eyes centred.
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
        for side in [-1.0f32, 1.0] {
            let t = base
                .pre_translate(side * 8.5 * size + look.look_x * size, look.look_y * size)
                .pre_scale(0.62 * size, 0.62 * size * look.lid.max(0.06));
            draw_eye(&mut cv, t, side, c, look.blink_alpha, look.mood, look.t_ms, 0.8);
        }
    }
    (data, w, h)
}

/// App / tray icon: Robo's two mint eyes on a black rounded square.
pub fn render_icon(size: u32, eye: Rgb) -> (Vec<u8>, u32, u32) {
    let mut data = vec![0u8; (size * size * 4) as usize];
    {
        let mut cv = Canvas { pm: PixmapMut::from_bytes(&mut data, size, size).unwrap() };
        let s = size as f32 / 32.0;
        let t = Transform::from_scale(s, s);
        cv.fill(&rrect(0.5, 3.0, 31.0, 26.0, 13.0), &paint((0, 0, 0), 1.0), t);
        for x in [10.5f32, 21.5] {
            let e = oval(x, 16.0, 3.6, 5.6);
            cv.glow(&e, eye, 0.8, t);
            cv.fill(&e, &paint(eye, 1.0), t);
        }
    }
    (data, size, size)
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

/// Outfit for today (auto mode, all unlocked in the beta).
pub fn auto_outfit(month: u32, day: u32, seasonal: bool) -> &'static str {
    if seasonal {
        match (month, day) {
            (12, 1..=26) => return "santa",
            (12, 31) | (1, 1) => return "hat",
            (10, 24..=31) => return "witch",
            (4, 26..=27) => return "orange",
            _ => {}
        }
    }
    "crown"
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn renders_without_panic() {
        let mut l = Look::default();
        for mood in ["", "focus", "curious", "surprised", "sad", "happy", "heart", "dizzy", "wink", "sleep"] {
            l.mood = mood;
            for outfit in ["", "hat", "shades", "crown", "santa", "witch"] {
                l.outfit = outfit;
                let (d, w, h) = render_robo(60.0, &l);
                assert_eq!(d.len() as u32, w * h * 4);
                assert!(d.iter().any(|&b| b != 0));
            }
        }
        l.body = "classic".into();
        let (d, _, _) = render_island_eyes(1.0, &l);
        assert!(d.iter().any(|&b| b != 0));
    }
    #[test]
    fn dance_hash_is_stable() {
        assert_eq!(dance_move("abc"), dance_move("abc"));
        assert!(dance_move("x") < 4);
    }
    #[test]
    fn seasonal_outfits() {
        assert_eq!(auto_outfit(12, 4, true), "santa");
        assert_eq!(auto_outfit(10, 31, true), "witch");
        assert_eq!(auto_outfit(6, 1, true), "crown");
        assert_eq!(auto_outfit(12, 4, false), "crown");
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
}
