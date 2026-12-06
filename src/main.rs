//! Notiq native: a Dynamic Island for Windows with Nova inside.
//! Main thread = Slint event loop + Win32 messages. Worker threads do all blocking I/O and
//! post results back with `slint::invoke_from_event_loop`.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

slint::include_modules!();

mod prefs;
mod mascot;
mod sound;
mod win;

use prefs::Prefs;
use mascot::{hex, Engine, Look, PokeResult};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HWND;

const PANEL_W: f32 = 860.0;

/// The coding agents the island follows: (provider id, agent key, name, colour).
const AGENTS: [(&str, &str, &str, &str); 3] =
    [("claudecode", "claude", "Claude Code", "d97757"), ("codex", "codex", "Codex", "3b82f6"), ("antigravity", "antigravity", "Antigravity", "a78bfa")];

fn agent_info(id_or_key: &str) -> (&'static str, &'static str, &'static str, &'static str) {
    AGENTS.iter().copied().find(|a| a.0 == id_or_key || a.1 == id_or_key).unwrap_or(AGENTS[0])
}

/// The Notiq editor extension (VS Code / Antigravity), installed from Settings → AI.
const VSIX: &[u8] = include_bytes!("../assets/notiq-editor.vsix");

// ---------------------------------------------------------------- app state

#[derive(Clone)]
struct ChatCtx {
    app: String,
    title: String,
    picture: Option<std::path::PathBuf>,
    project: Option<String>,
}

struct App {
    prefs: Prefs,
    engine: Engine,
    t0: Instant,
    hwnd: HWND,
    msg_hwnd: HWND,
    // hover state machine
    inside: bool,
    peek_at: Option<f32>,
    leave_at: Option<f32>,
    hold_closed: bool,
    // timelines (ms since start)
    intro_at: f32,
    hello_at: Option<f32>,
    bye_at: Option<f32>,
    // compact-island message (text, until)
    message: Option<(String, f32)>,
    volume_hud_until: f32,
    volume_quiet_until: f32,
    attention_until: f32,
    // Claude / Codex
    monitor: Option<nq_hooks::Monitor>,
    mon: nq_hooks::MonitorState,
    prev_states: Vec<(String, String)>,
    picks: Vec<Vec<bool>>,
    ai_tab: String,
    // music
    music: nq_spotify::SpotifyState,
    // extras
    clips: nq_extras::Clips,
    volume_seen: bool,
    // chat
    chat: Vec<nq_buddy::ChatMsg>,
    chat_ctx: Option<ChatCtx>,
    fix: Option<(String, Vec<nq_buddy::Edit>, Option<String>)>, // (project dir, edits, editor window it came from)
    word_fix: Option<(String, Vec<nq_word::WordFix>)>, // (FullName of the checked document, its fixes)
    carrying: bool,
    // message popup, mirror, greeting
    toast_until: f32,
    camera: Option<nq_camera::Camera>,
    last_greet: usize,
    // confetti start, Nova's carry picture, audio level (0..1), last memory trim
    confetti_at: Option<f32>,
    overlay: HWND,
    audio_level: f32,
    trimmed_at: f32,
    interval: u64,
    // rendering
    last_look: (f32, f32, &'static str, f32),
    region: Vec<(i32, i32, i32, i32, i32)>,
    fast: bool,
    quitting: bool,
}

struct Ctx {
    ui: Island,
    settings: SettingsWindow,
    app: RefCell<App>,
    frame_timer: slint::Timer,
    note_timer: slint::Timer,
    /// Runs only while music plays (the visualizer and Nova's dance follow the real audio level).
    bars_timer: slint::Timer,
}

thread_local! {
    static CTX: RefCell<Option<Rc<Ctx>>> = const { RefCell::new(None) };
}

fn ctx() -> Rc<Ctx> {
    CTX.with(|c| c.borrow().clone().expect("ctx"))
}

/// Run on the UI thread (from any thread).
fn ui_do(f: impl FnOnce(&Ctx) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(c) = CTX.with(|c| c.borrow().clone()) {
            f(&c);
        }
    });
}

fn now(c: &Ctx) -> f32 {
    c.app.borrow().t0.elapsed().as_secs_f32() * 1000.0
}

fn color(hexs: &str) -> slint::Color {
    let (r, g, b) = hex(hexs);
    slint::Color::from_rgb_u8(r, g, b)
}

fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

fn ss(s: impl AsRef<str>) -> SharedString {
    SharedString::from(s.as_ref())
}

fn mmss(secs: u64) -> String {
    if secs >= 3600 {
        format!("{}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60)
    } else {
        format!("{}:{:02}", secs / 60, secs % 60)
    }
}

// ---------------------------------------------------------------- sounds & notes

fn tone(c: &Ctx, name: &str) {
    let v = c.app.borrow().prefs.sound_volume;
    sound::tone(name, v);
}

fn chime(c: &Ctx, kind: &str) {
    let a = c.app.borrow();
    if a.prefs.chimes && a.prefs.sound_volume > 0.0 {
        sound::chime(kind, &a.prefs.pack);
    }
}

fn notify(c: &Ctx, title: &str, body: &str) {
    let a = c.app.borrow();
    if a.prefs.notify {
        win::notify(a.msg_hwnd, title, body);
    }
}

fn say(c: &Ctx, text: &str, ms: f32) {
    let t = now(c);
    c.app.borrow_mut().message = Some((text.to_string(), t + ms));
    settle(c);
}

// ---------------------------------------------------------------- mode / view

fn mode(c: &Ctx) -> String {
    c.ui.global::<St>().get_mode().to_string()
}

fn set_mode(c: &Ctx, m: &str, sound: bool) {
    let st = c.ui.global::<St>();
    let old = st.get_mode();
    if old == m {
        return;
    }
    let grow = matches!((old.as_str(), m), ("rest", _) | ("compact", "expanded"));
    st.set_mode(ss(m));
    if m != "expanded" {
        st.set_menu_open(false);
        st.set_quit_armed(false);
    }
    if sound {
        tone(c, if grow { "open" } else { "close" });
    }
    {
        let mut a = c.app.borrow_mut();
        a.leave_at = None;
        let t = a.t0.elapsed().as_secs_f32() * 1000.0;
        a.engine.wake(t);
    }
    mirror_sync(c);
    go_fast(c);
}

fn go(c: &Ctx, view: &str) {
    let st = c.ui.global::<St>();
    if view == "settings" {
        open_settings(c, "");
        return;
    }
    let view = if view == "claude" { "monitor" } else { view };
    st.set_view(ss(view));
    st.set_menu_open(false);
    if view == "monitor" {
        if let Some(m) = &c.app.borrow().monitor {
            m.seen();
        }
    }
    if view == "spotify" {
        spotify_poll_now();
    }
    set_mode(c, "expanded", true);
    mirror_sync(c);
    refresh_mascot(c, true);
}

/// Something running that keeps the island at medium size?
fn medium(c: &Ctx) -> bool {
    let a = c.app.borrow();
    let t = a.t0.elapsed().as_secs_f32() * 1000.0;
    a.message.as_ref().is_some_and(|m| m.1 > t)
        || a.volume_hud_until > t
        || a.music.is_playing
        || a.prefs.focus_end > nq_common::now_ms()
        || a.mon.providers.iter().any(|p| p.permission.is_some() || p.ask.is_some() || p.plan.is_some() || matches!(p.state.as_str(), "running" | "sending" | "question"))
        || a.attention_until > t
        || a.toast_until > t
        || a.carrying
}

fn settle(c: &Ctx) {
    update_compact(c);
    let m = mode(c);
    let med = medium(c);
    let inside = c.app.borrow().inside;
    if m == "rest" && med {
        set_mode(c, "compact", false);
    } else if m == "compact" && !med && !inside {
        set_mode(c, "rest", false);
    }
}

fn collapse(c: &Ctx) {
    c.ui.global::<St>().set_view(ss("home"));
    c.app.borrow_mut().hold_closed = true;
    set_mode(c, if medium(c) { "compact" } else { "rest" }, true);
}

// ---------------------------------------------------------------- compact row

fn top_provider(a: &App) -> Option<&nq_hooks::Provider> {
    let rank = |p: &nq_hooks::Provider| -> i32 {
        if p.permission.is_some() || p.ask.is_some() || p.plan.is_some() || p.state == "question" {
            6
        } else {
            match p.state.as_str() {
                "error" => 5,
                "stopped" => 4,
                "running" => 3,
                "sending" => 2,
                "done" => 1,
                _ => 0,
            }
        }
    };
    a.mon.providers.iter().filter(|p| rank(p) > 0).max_by_key(|p| rank(p))
}

fn update_compact(c: &Ctx) {
    let st = c.ui.global::<St>();
    let a = c.app.borrow();
    let t = a.t0.elapsed().as_secs_f32() * 1000.0;
    let (mut kind, mut lead, mut right) = ("eyes", String::new(), String::new());
    let top = top_provider(&a);
    let agent_color = |p: &nq_hooks::Provider| agent_info(&p.agent).3;
    if let Some((msg, until)) = &a.message {
        if *until > t {
            kind = "message";
            lead = msg.clone();
        }
    }
    if kind == "eyes" && a.toast_until > t {
        kind = "toast";
    }
    if kind == "eyes" && a.volume_hud_until > t {
        kind = "volume";
    }
    if kind == "eyes" {
        if let Some(p) = top {
            st.set_compact_color(color(agent_color(p)));
            if let Some(perm) = &p.permission {
                kind = "permission";
                let base = std::path::Path::new(&perm.what).file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                lead = if base.is_empty() || base.len() > 40 { perm.tool.clone() } else { base };
            } else if p.ask.is_some() {
                kind = "ask";
            } else if p.plan.is_some() {
                kind = "plan";
            } else if a.attention_until > t && matches!(p.state.as_str(), "question" | "done" | "error") {
                kind = "attention";
                lead = match p.state.as_str() {
                    "question" => "Question",
                    "done" => "Done",
                    _ => "Error",
                }
                .into();
                if p.state == "done" {
                    right = mmss(p.elapsed_s);
                }
            } else if matches!(p.state.as_str(), "running" | "sending") {
                kind = "working";
                let last = p.steps.iter().rev().map(|s| s.kind.as_str()).find(|k| matches!(*k, "read" | "edit" | "run"));
                lead = match last {
                    Some("edit") => "Editing",
                    Some("run") => "Testing",
                    Some("read") => "Reading",
                    _ => "Thinking",
                }
                .into();
                right = mmss(p.elapsed_s);
            }
        }
    }
    if kind == "eyes" && a.prefs.focus_end > nq_common::now_ms() {
        kind = "focus";
    }
    if kind == "eyes" && a.music.is_playing {
        kind = "music";
    }
    if kind == "eyes" && a.carrying {
        kind = "message";
        lead = "Drop me on a window and I'll look at it".into();
    }
    st.set_compact_kind(ss(kind));
    st.set_compact_lead(ss(lead));
    st.set_compact_right(ss(right));
}

// ---------------------------------------------------------------- Nova rendering

fn status_color(c: &Ctx) -> (Option<mascot::Rgb>, bool, Option<&'static str>) {
    let a = c.app.borrow();
    let (busy, done, err) = a.prefs.lights();
    let Some(p) = top_provider(&a) else { return (None, false, None) };
    let perm = p.permission.is_some();
    let ask = p.ask.is_some() || p.plan.is_some() || p.state == "question";
    let (col, blink) = if perm || ask {
        (busy, false)
    } else {
        match p.state.as_str() {
            "running" | "sending" => (busy, true),
            "done" => (done, false),
            "error" | "stopped" => (err, false),
            _ => return (None, false, None),
        }
    };
    let mood = if a.prefs.faces { mascot::status_mood(if ask { "question" } else { &p.state }, perm) } else { None };
    (Some(hex(col)), blink, mood)
}

fn today() -> (u32, u32) {
    let ms = nq_common::now_ms();
    let (_, mo, d, ..) = nq_extras::local_parts(ms);
    (mo as u32, d as u32)
}

fn current_outfit(p: &Prefs) -> &'static str {
    match p.outfit.as_str() {
        "none" => "",
        "halo" => "halo",
        "shades" => "shades",
        "headset" => "headset",
        "crown" => "crown",
        "party" => "party",
        _ => {
            let (m, d) = today();
            mascot::auto_gear(m, d, p.seasonal)
        }
    }
}

/// Recompute Nova's look and push images to the UI when something visibly changed.
fn refresh_mascot(c: &Ctx, force: bool) {
    let st = c.ui.global::<St>();
    let (status, blink_busy, smood) = status_color(c);
    let scale = c.ui.window().scale_factor().max(1.0);
    let (eye_img, big_img) = {
        let mut a = c.app.borrow_mut();
        let t = a.t0.elapsed().as_secs_f32() * 1000.0;
        // pointer -> look target for the island eyes
        let (cx, cy) = win::cursor();
        let (ox, oy) = win::window_origin(a.hwnd);
        let s = scale;
        let ex = ox as f32 + PANEL_W * s / 2.0;
        let ey = oy as f32 + 16.0 * s;
        let lx = ((cx as f32 - ex) / (320.0 * s)).clamp(-1.0, 1.0) * 2.2;
        let ly = ((cy as f32 - ey) / (200.0 * s)).clamp(-1.0, 1.0) * 0.8;
        let idle_ms = (a.prefs.sleep_min as f32) * 60_000.0;
        let sleeping = a.prefs.sleep && status.is_none() && !a.music.is_playing && a.prefs.focus_end <= nq_common::now_ms() && !a.inside && t - a.engine.last_activity > idle_ms;
        let dance = a.prefs.dance && a.music.is_playing && smood.is_none() && a.audio_level > 0.04;
        a.engine.dance_move = if dance { a.music.track.as_ref().map(|tr| mascot::dance_move(if tr.id.is_empty() { &tr.name } else { &tr.id })) } else { None };
        let mut look = Look {
            body: a.prefs.body.clone(),
            eye: mascot::eye_colour(&a.prefs.eye),
            status,
            outfit: current_outfit(&a.prefs),
            ..Default::default()
        };
        if let Some(sc) = status {
            look.status = Some(sc);
            look.blink_alpha = if blink_busy { 0.3 + 0.7 * (0.5 + 0.5 * (t / 200.0).cos()) } else { 1.0 };
        }
        // goodbye: eyes squash shut
        if let Some(b) = a.bye_at {
            let k = ((t - b) / 260.0).clamp(0.0, 1.0);
            look.lid = (1.0 - k * k).max(0.06);
        }
        // intro: eyes open
        if mode_is_intro(&st) {
            let p = (t - a.intro_at) / 1300.0;
            let open = ((p - 0.45) / 0.3).clamp(0.0, 1.0);
            look.lid = 1.0 - (1.0 - open).powi(3);
        }
        let prefs_blink = a.prefs.blink;
        let dt = 33.0;
        a.engine.frame(t, dt, smood, prefs_blink, sleeping, &mut look, (lx, ly));
        if a.carrying {
            look.mood = "surprised";
        }
        let sig = (look.look_x, look.look_y, look.mood, look.blink_alpha + look.fx.dy + look.fx.tilt + look.fx.scale + look.lid + look.angry);
        let changed = force
            || a.engine.animating(t)
            || blink_busy
            || (sig.0 - a.last_look.0).abs() > 0.04
            || (sig.1 - a.last_look.1).abs() > 0.04
            || sig.2 != a.last_look.2
            || (sig.3 - a.last_look.3).abs() > 0.001;
        if !changed {
            return;
        }
        a.last_look = sig;
        let eyes = mascot::to_image(mascot::render_island_eyes(scale, &look));
        let view = st.get_view();
        let big = if st.get_mode() == "expanded" && view == "chat" {
            look.look_x = lx * 1.8;
            look.look_y = ly * 3.5;
            Some(mascot::to_image(mascot::render_mascot(60.0 * scale, &look)))
        } else {
            None
        };
        (eyes, big)
    };
    st.set_eyes(eye_img.clone());
    st.set_eyes_small(eye_img);
    if let Some(img) = big_img {
        st.set_nova(img);
        st.set_nova_w(mascot::BOX_W * 60.0 / 82.0);
        st.set_nova_h(mascot::BOX_H * 60.0 / 82.0);
    }
    st.set_status_on(status.is_some());
}

fn mode_is_intro(st: &St) -> bool {
    st.get_mode() == "intro"
}

fn settings_preview(c: &Ctx) {
    if !c.settings.window().is_visible() {
        return;
    }
    let a = c.app.borrow();
    let look = Look { body: a.prefs.body.clone(), eye: mascot::eye_colour(&a.prefs.eye), outfit: current_outfit(&a.prefs), ..Default::default() };
    let mut look = look;
    look.mood = a.engine.feel.map(|f| f.0).unwrap_or("");
    look.look_x = a.engine.look_x;
    look.look_y = a.engine.look_y;
    let scale = c.settings.window().scale_factor().max(1.0);
    drop(a);
    c.settings.global::<Cfg>().set_preview(mascot::to_image(mascot::render_mascot(80.0 * scale, &look)));
}

// ---------------------------------------------------------------- frame loop

fn go_fast(c: &Ctx) {
    let mut a = c.app.borrow_mut();
    if !a.fast {
        a.fast = true;
        a.interval = 33;
        c.frame_timer.set_interval(Duration::from_millis(33));
    }
}

fn frame(c: &Ctx) {
    if c.app.borrow().hwnd.is_invalid() && !attach_window(c) {
        return;
    }
    let st = c.ui.global::<St>();
    let t = now(c);
    let m = mode(c);
    let scale = c.ui.window().scale_factor();

    // ---- intro (first 1300 ms) ----
    if m == "intro" {
        let p = ((t - c.app.borrow().intro_at) / 1300.0).clamp(0.0, 1.0);
        let grow = (p / 0.5).clamp(0.0, 1.0);
        let springy = 1.0 + 2.6 * (grow - 1.0).powi(3) + 1.6 * (grow - 1.0).powi(2);
        st.set_intro(springy);
        if p >= 1.0 {
            st.set_mode(ss("rest"));
            tone(c, "intro");
            if c.app.borrow().prefs.startup {
                c.app.borrow_mut().hello_at = Some(t);
            }
        }
    }

    // ---- hello show ----
    let hello = c.app.borrow().hello_at;
    if let Some(h) = hello {
        let k = t - h;
        let mut a = c.app.borrow_mut();
        if k < 30.0 {
            a.message = Some((" ".into(), t + 2700.0));
            a.engine.pop_at = Some(t + 180.0);
        }
        if (380.0..420.0).contains(&k) {
            a.engine.squash_at = Some(t);
        }
        if (700.0..740.0).contains(&k) {
            let v = a.prefs.sound_volume;
            drop(a);
            sound::voice("hi", v);
            let mut a = c.app.borrow_mut();
            a.engine.feel("happy", t, 1100.0);
            a.engine.wave_until = t + 1100.0;
            a.engine.hop_at = t;
            a.engine.hop_len = 450.0;
            a.engine.heart(t + 120.0, 900.0);
        } else if (1300.0..1340.0).contains(&k) {
            a.engine.feel("happy", t, 600.0);
        } else if (2000.0..2040.0).contains(&k) {
            a.engine.feel("wink", t, 450.0);
        } else if k >= 2700.0 {
            a.hello_at = None;
            a.message = None;
        }
        let jelly = if k < 1500.0 { 0.12 * (-5.5 * k / 1000.0).exp() * (std::f32::consts::TAU * 2.6 * k / 1000.0).sin() } else { 0.0 };
        st.set_jelly(jelly);
    }

    // ---- goodbye ----
    let bye = c.app.borrow().bye_at;
    if let Some(b) = bye {
        if t - b > 320.0 && m != "out" {
            st.set_mode(ss("out"));
        }
    }

    // ---- pointer + hover state machine ----
    let hwnd = c.app.borrow().hwnd;
    let (cx, cy) = win::cursor();
    let (ox, oy) = win::window_origin(hwnd);
    let lx = (cx - ox) as f32 / scale;
    let ly = (cy - oy) as f32 / scale;
    let iw = c.ui.get_iw();
    let ih = c.ui.get_ih();
    let x0 = (PANEL_W - iw) / 2.0;
    let mut inside = lx >= x0 - 4.0 && lx <= x0 + iw + 4.0 && ly >= -14.0 && ly <= ih + 4.0;
    if st.get_menu_open() && lx >= x0 + iw - 248.0 && lx <= x0 + iw && ly <= 32.0 + 230.0 {
        inside = true;
    }
    let (peek_ms, home_leave, view_leave, _mon_leave, _) = c.app.borrow().prefs.timings();
    {
        let entered = inside && !c.app.borrow().inside;
        let left = !inside && c.app.borrow().inside;
        c.app.borrow_mut().inside = inside;
        if entered || left {
            st.set_pointer_in(inside);
            go_fast(c);
        }
        if left {
            c.app.borrow_mut().hold_closed = false;
        }
        if entered {
            c.app.borrow_mut().engine.wake(t);
        }
    }
    let busy_ui = m == "intro" || bye.is_some() || hello.is_some();
    if !busy_ui {
        let hold = c.app.borrow().hold_closed;
        match m.as_str() {
            "rest" if inside && !hold => {
                set_mode(c, "compact", false);
                c.app.borrow_mut().peek_at = Some(t);
            }
            "compact" => {
                if inside && !hold {
                    let peek = *c.app.borrow_mut().peek_at.get_or_insert(t);
                    let buttons = matches!(st.get_compact_kind().as_str(), "permission" | "ask" | "plan");
                    if !buttons && t - peek > peek_ms as f32 {
                        set_mode(c, "expanded", true);
                    }
                } else {
                    c.app.borrow_mut().peek_at = None;
                    if !medium(c) {
                        set_mode(c, "rest", false);
                    }
                }
            }
            "expanded" => {
                // a field may vanish while focused, so only trust `typing` on pages that have one
                let typing = st.get_typing() && win::is_foreground(hwnd) && matches!(st.get_view().as_str(), "note" | "chat" | "monitor");
                if inside || typing || c.app.borrow().carrying {
                    c.app.borrow_mut().leave_at = None;
                } else {
                    let since = *c.app.borrow_mut().leave_at.get_or_insert(t);
                    let limit = if st.get_view() == "home" { home_leave } else { view_leave };
                    if t - since > limit as f32 {
                        st.set_view(ss("home"));
                        set_mode(c, if medium(c) { "compact" } else { "rest" }, true);
                    }
                }
            }
            _ => {}
        }
    }

    // ---- buddy: Nova carried out of the island ----
    carry_overlay(c, cx, cy, scale);
    confetti_frame(c, t, scale);
    if c.app.borrow().carrying {
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
        let down = unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) } as u16 & 0x8000 != 0;
        if !down {
            c.app.borrow_mut().carrying = false;
            carry_overlay(c, cx, cy, scale); // closes the carry picture so buddy_drop's screenshot doesn't show it
            if !inside {
                buddy_drop(c, cx, cy);
            }
            settle(c);
        }
    }

    // ---- expire messages ----
    {
        let expired = {
            let a = c.app.borrow();
            a.message.as_ref().is_some_and(|m| m.1 <= t) || (a.volume_hud_until > 0.0 && a.volume_hud_until <= t)
        };
        if expired {
            let mut a = c.app.borrow_mut();
            if a.message.as_ref().is_some_and(|m| m.1 <= t) {
                a.message = None;
            }
            if a.volume_hud_until <= t {
                a.volume_hud_until = 0.0;
            }
            drop(a);
            settle(c);
        }
    }

    refresh_mascot(c, false);
    update_region(c);

    // ---- go idle when nothing moves ----
    let animating = {
        let a = c.app.borrow();
        a.engine.animating(t) || a.hello_at.is_some() || a.bye_at.is_some() || a.carrying || a.confetti_at.is_some() || st.get_status_on() && status_color(c).1
    };
    let settling = (c.ui.get_iw() - c.ui.get_target_w()).abs() > 0.5 || (c.ui.get_ih() - c.ui.get_target_h()).abs() > 0.5;
    let want_fast = animating || settling || m == "intro" || inside;
    // resting with the pointer far away: the eyes only need a slow look now and then
    let far = m == "rest" && (ly > 260.0 || (lx - PANEL_W / 2.0).abs() > 460.0);
    let want = if want_fast { 33 } else if far { 250 } else { 120 };
    let mut a = c.app.borrow_mut();
    a.fast = want_fast;
    if a.interval != want {
        a.interval = want;
        c.frame_timer.set_interval(Duration::from_millis(want));
    }
    if m == "rest" && !want_fast && t - a.trimmed_at > 120_000.0 {
        a.trimmed_at = t;
        win::trim_memory();
    }
}

thread_local! {
    static ICON: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
}

fn app_icon() -> windows::Win32::UI::WindowsAndMessaging::HICON {
    windows::Win32::UI::WindowsAndMessaging::HICON(ICON.with(|i| i.get()) as _)
}

/// First frame after winit created the native window: styles, position, icon, click-through.
fn attach_window(c: &Ctx) -> bool {
    let Some(hwnd) = win::hwnd_of(c.ui.window()) else { return false };
    let scale = c.ui.window().scale_factor();
    c.app.borrow_mut().hwnd = hwnd;
    win::setup_island(hwnd, (PANEL_W * scale) as i32);
    win::set_window_icon(hwnd, app_icon());
    update_region(c);
    true
}

/// Click-through: the window only takes the mouse where the island (and its menu) is.
fn update_region(c: &Ctx) {
    let st = c.ui.global::<St>();
    let s = c.ui.window().scale_factor();
    let w = c.ui.get_iw().max(c.ui.get_target_w());
    let h = c.ui.get_ih().max(c.ui.get_target_h());
    let x = (PANEL_W - w) / 2.0 - 10.0;
    let r = if st.get_mode() == "expanded" { 32.0 } else { (h / 2.0).min(18.0) };
    let mut rects = vec![((x * s) as i32, 0, ((w + 20.0) * s) as i32, ((h + 4.0) * s) as i32, (r * s) as i32)];
    if st.get_menu_open() {
        let mx = (PANEL_W + w) / 2.0 - 12.0 - 236.0;
        rects.push(((mx * s) as i32, (32.0 * s) as i32, (236.0 * s) as i32, (232.0 * s) as i32, 0));
    }
    if st.get_mode() == "out" {
        rects.clear();
        rects.push((0, 0, 1, 1, 0));
    }
    if c.app.borrow().confetti_at.is_some() {
        // just the pieces (as drawn this frame), so the rest of the window stays click-through while confetti falls
        use slint::Model;
        for p in st.get_confetti().iter() {
            rects.push((((p.x - 1.0) * s) as i32, ((p.y - 1.0) * s) as i32, ((p.w + 2.0) * s).ceil() as i32, ((p.h + 2.0) * s).ceil() as i32, 0));
        }
    }
    let mut a = c.app.borrow_mut();
    if a.region != rects {
        win::set_region(a.hwnd, &rects);
        a.region = rects;
    }
}

// ---------------------------------------------------------------- 1 s tick

fn tick(c: &Ctx) {
    let st = c.ui.global::<St>();
    let ms = nq_common::now_ms();
    let (y, mo, d, h, mi, _) = nq_extras::local_parts(ms);
    let weekday = weekday_name(y, mo, d);
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    st.set_date_text(ss(format!("{weekday} {d} {} {y}", MONTHS[(mo as usize).clamp(1, 12) - 1])));
    st.set_time_text(ss(format!("{h:02}:{mi:02}")));

    // focus timer
    let (end, len) = {
        let a = c.app.borrow();
        (a.prefs.focus_end, a.prefs.focus_len)
    };
    if end > 0 {
        if ms >= end {
            focus_finished(c, len);
        } else {
            let left = (end - ms).div_ceil(1000);
            st.set_focus_active(true);
            st.set_focus_label(ss(mmss(left)));
            st.set_focus_left(((end - ms) as f32 / len.max(1) as f32).clamp(0.0, 1.0));
        }
    } else {
        st.set_focus_active(false);
        let sec = c.app.borrow().prefs.focus_sec as u64;
        st.set_focus_label(ss(mmss(sec)));
        st.set_focus_left(1.0);
    }
    // music progress (interpolated between polls)
    {
        let mut a = c.app.borrow_mut();
        if a.music.is_playing {
            a.music.progress_ms = (a.music.progress_ms + 1000).min(a.music.duration_ms);
            let (p, dur) = (a.music.progress_ms, a.music.duration_ms);
            drop(a);
            st.set_music_progress(p as f32 / dur.max(1) as f32);
            st.set_music_pos(ss(mmss(p / 1000)));
        }
    }
    settle(c);
    settings_preview(c);
}

fn weekday_name(y: i64, m: i64, d: i64) -> &'static str {
    // Sakamoto's algorithm
    const T: [i64; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let y = if m < 3 { y - 1 } else { y };
    let w = (y + y / 4 - y / 100 + y / 400 + T[(m as usize).clamp(1, 12) - 1] + d) % 7;
    ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"][w as usize]
}

// ---------------------------------------------------------------- focus

fn focus_start(c: &Ctx, secs: u64) {
    let t = now(c);
    {
        let mut a = c.app.borrow_mut();
        a.prefs.focus_len = secs * 1000;
        a.prefs.focus_end = nq_common::now_ms() + secs * 1000;
        a.prefs.save();
        a.engine.heart(t, 1200.0);
        a.engine.wake(t);
    }
    chime(c, "pop");
    tick(c);
}

fn focus_stop(c: &Ctx) {
    {
        let mut a = c.app.borrow_mut();
        a.prefs.focus_end = 0;
        a.prefs.save();
    }
    chime(c, "error");
    tick(c);
}

fn focus_finished(c: &Ctx, len: u64) {
    let t = now(c);
    let earned = {
        let mut a = c.app.borrow_mut();
        a.prefs.focus_end = 0;
        a.prefs.focus_done += 1;
        let e = a.prefs.focus_done >= 5 && a.prefs.earn("focus");
        a.prefs.save();
        a.engine.hop(t);
        a.engine.feel("happy", t, 2000.0);
        e
    };
    notify(c, "Focus done!", &format!("{} focused. Take a short break.", mmss(len / 1000)));
    chime(c, "party");
    confetti(c);
    if earned {
        badge(c, "focus");
    }
    tick(c);
}

fn badge(c: &Ctx, id: &str) {
    if let Some((_, icon, name, how)) = prefs::BADGES.iter().find(|b| b.0 == id) {
        notify(c, &format!("{icon} Achievement: {name}"), how);
        chime(c, "badge");
        let t = now(c);
        let mut a = c.app.borrow_mut();
        a.engine.hop(t);
        a.engine.heart(t, 1500.0);
    }
    sync_settings(c);
}

// ---------------------------------------------------------------- Claude / Codex

fn on_monitor(c: &Ctx, state: nq_hooks::MonitorState) {
    let t = now(c);
    // state changes -> chimes, hop, notifications, counters
    let changes: Vec<(String, String, String, String, u64)> = {
        let a = c.app.borrow();
        state
            .providers
            .iter()
            .filter_map(|p| {
                let old = a.prev_states.iter().find(|(id, _)| *id == p.provider).map(|(_, s)| s.clone()).unwrap_or_default();
                (old != p.state).then(|| (p.name.clone(), p.state.clone(), p.prompt.clone(), p.result.clone(), p.elapsed_s))
            })
            .collect()
    };
    let old_asks: usize = c.app.borrow().mon.providers.iter().filter(|p| p.permission.is_some()).count();
    {
        let mut a = c.app.borrow_mut();
        a.prev_states = state.providers.iter().map(|p| (p.provider.clone(), p.state.clone())).collect();
        if state.providers.iter().filter(|p| p.permission.is_some()).count() > old_asks {
            a.attention_until = t + 4000.0;
        }
        a.mon = state;
    }
    for (name, st, prompt, result, elapsed) in changes {
        c.app.borrow_mut().engine.wake(t);
        match st.as_str() {
            "done" => {
                chime(c, "done");
                c.app.borrow_mut().attention_until = t + 4000.0;
                task_done(c, elapsed);
                let body = if !result.is_empty() { result } else if !prompt.is_empty() { prompt } else { "Your task is finished.".into() };
                notify(c, &format!("{name} is done"), &body.chars().take(180).collect::<String>());
            }
            "question" => {
                chime(c, "question");
                c.app.borrow_mut().attention_until = t + 4000.0;
                notify(c, &format!("{name} has a question"), "Open the island to answer.");
            }
            "error" => {
                chime(c, "error");
                c.app.borrow_mut().attention_until = t + 4000.0;
            }
            _ => {}
        }
    }
    limit_warning(c);
    push_monitor(c);
    settle(c);
    refresh_mascot(c, true);
    go_fast(c);
}

fn task_done(c: &Ctx, elapsed: u64) {
    let t = now(c);
    let (h, ..) = {
        let (_, _, _, h, mi, _) = nq_extras::local_parts(nq_common::now_ms());
        (h, mi)
    };
    let mut new_badges = vec![];
    {
        let mut a = c.app.borrow_mut();
        a.engine.hop(t);
        a.prefs.done_count += 1;
        let n = a.prefs.done_count;
        for (id, cond) in [("first", true), ("ten", n >= 10), ("fifty", n >= 50), ("owl", h < 5), ("bird", (5..7).contains(&h)), ("marathon", elapsed >= 900)] {
            if cond && a.prefs.earn(id) {
                new_badges.push(id);
            }
        }
        a.prefs.save();
    }
    for b in new_badges {
        badge(c, b);
    }
    if elapsed >= 300 {
        confetti(c); // a long task finished
    }
}

fn limit_warning(c: &Ctx) {
    let (used, resets, warn_at, warned) = {
        let a = c.app.borrow();
        let Some(u) = a.mon.providers.iter().find_map(|p| p.usage.clone()) else { return };
        (u.five_hour_used, u.five_hour_resets_at, a.prefs.warn_at, a.prefs.limit_warned.clone())
    };
    if warn_at == 0 {
        return;
    }
    let level = if used >= 95.0 { 95 } else if used >= warn_at as f32 { warn_at } else { return };
    let key = format!("{resets}:{level}");
    if warned == key {
        return;
    }
    {
        let mut a = c.app.borrow_mut();
        a.prefs.limit_warned = key;
        a.prefs.save();
        let t = a.t0.elapsed().as_secs_f32() * 1000.0;
        a.engine.feel("surprised", t, 1500.0);
    }
    let body = if resets > 0 {
        let (_, _, _, h, mi, _) = nq_extras::local_parts(resets * 1000);
        format!("It's full again at {h:02}:{mi:02}.")
    } else {
        "Take it easy for a bit.".into()
    };
    notify(c, &format!("You've used {}% of your Claude limit", used.round()), &body);
    chime(c, "warn");
}

fn state_word(s: &str) -> (&'static str, &'static str) {
    match s {
        "running" => ("Working", "ff9a1f"),
        "sending" => ("Sending", "ff9a1f"),
        "question" => ("Question", "ff9a1f"),
        "done" => ("Done", "22e05a"),
        "error" => ("Error", "ff3b3b"),
        "stopped" => ("Stopped", "ff3b3b"),
        "unavailable" => ("Unavailable", "ff3b3b"),
        _ => ("Idle", "8e8e93"),
    }
}

fn push_monitor(c: &Ctx) {
    let st = c.ui.global::<St>();
    let a = c.app.borrow();
    // installed state comes from the hook monitor, which caches it (no file reads here)
    let installed = |id: &str| a.mon.providers.iter().any(|p| p.provider == id && p.hooks_installed);
    let mut provs = vec![];
    for (id, _, name, col) in AGENTS {
        let state = a.mon.providers.iter().find(|p| p.provider == id).map(|p| p.state.clone()).unwrap_or_default();
        provs.push(ProvV { id: ss(id), name: ss(name), state: ss(state), installed: installed(id), color: color(col) });
    }
    st.set_providers(model(provs));
    let tab = a.ai_tab.clone();
    let (_, _, name, col) = agent_info(&tab);
    st.set_ai_tab(ss(&tab));
    st.set_ai_name(ss(name));
    st.set_ai_color(color(col));
    st.set_ai_installed(installed(&tab));
    let p = a.mon.providers.iter().find(|p| p.provider == tab).cloned().unwrap_or_default();
    let (word, wcol) = state_word(&p.state);
    let word = if p.permission.is_some() { "Needs your OK" } else if p.ask.is_some() { "Question" } else if p.plan.is_some() { "Plan ready" } else { word };
    st.set_ai_state(ss(&p.state));
    st.set_ai_state_text(ss(word));
    st.set_ai_state_color(color(wcol));
    st.set_ai_detail(ss(&p.detail));
    st.set_ai_prompt(ss(p.prompt.lines().next().unwrap_or("")));
    st.set_ai_project(ss(std::path::Path::new(&p.project).file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()));
    st.set_ai_result(ss(&p.result));
    st.set_ai_elapsed(ss(if matches!(p.state.as_str(), "running" | "sending" | "done" | "question") && p.elapsed_s > 0 { mmss(p.elapsed_s) } else { String::new() }));
    let steps: Vec<StepV> = p.steps.iter().rev().take(6).rev().map(|s| StepV { kind: ss(&s.kind), what: ss(&s.what), state: ss(&s.state) }).collect();
    st.set_ai_steps(model(steps));
    st.set_perm_tool(ss(p.permission.as_ref().map(|x| x.tool.as_str()).unwrap_or("")));
    st.set_perm_what(ss(p.permission.as_ref().map(|x| x.what.as_str()).unwrap_or("")));
    let picks = &a.picks;
    let qs: Vec<QuestionV> = p
        .ask
        .as_ref()
        .map(|ask| {
            ask.questions
                .iter()
                .enumerate()
                .map(|(qi, q)| QuestionV {
                    question: ss(&q.question),
                    header: ss(&q.header),
                    multi: q.multi,
                    options: model(q.options.iter().enumerate().map(|(oi, o)| OptionV { label: ss(&o.label), description: ss(&o.description), picked: picks.get(qi).and_then(|v| v.get(oi)).copied().unwrap_or(false) }).collect()),
                })
                .collect()
        })
        .unwrap_or_default();
    st.set_ask(model(qs));
    st.set_plan(ss(p.plan.as_deref().unwrap_or("")));
    match a.mon.providers.iter().find_map(|p| p.usage.clone()) {
        Some(u) => {
            st.set_usage(u.five_hour_used);
            let reset = if u.five_hour_resets_at > 0 {
                let (_, _, _, h, mi, _) = nq_extras::local_parts(u.five_hour_resets_at * 1000);
                format!("resets {h:02}:{mi:02}")
            } else {
                String::new()
            };
            st.set_usage_reset(ss(reset));
        }
        None => st.set_usage(-1.0),
    }
    let hist: Vec<HistV> = a
        .mon
        .history
        .iter()
        .rev()
        .take(20)
        .map(|h| {
            let proj = std::path::Path::new(&h.project).file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            HistV {
                title: ss(if h.prompt.is_empty() { "Task".to_string() } else { h.prompt.lines().next().unwrap_or("").to_string() }),
                sub: ss(format!("{} · {} · {} · {} file(s)", agent_info(&h.agent).2, proj, mmss(h.seconds), h.files.len())),
                result: ss(&h.result),
            }
        })
        .collect();
    st.set_history(model(hist));
}

fn with_monitor(c: &Ctx, f: impl FnOnce(&nq_hooks::Monitor, &str) -> Result<(), String>) {
    let (sid, res) = {
        let a = c.app.borrow();
        let Some(m) = &a.monitor else { return };
        let sid = a.mon.providers.iter().find(|p| p.provider == a.ai_tab && !p.session_id.is_empty()).or_else(|| top_provider(&a)).map(|p| p.session_id.clone()).unwrap_or_default();
        let r = f(m, &sid);
        (sid, r)
    };
    let _ = sid;
    if let Err(e) = res {
        say(c, &e, 2600.0);
    }
}

// ---------------------------------------------------------------- music

static SPOTIFY_KICK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static MUSIC_PAGE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

static SPOTIFY: std::sync::OnceLock<std::thread::Thread> = std::sync::OnceLock::new();

fn spotify_poll_now() {
    SPOTIFY_KICK.store(true, std::sync::atomic::Ordering::Relaxed);
    if let Some(t) = SPOTIFY.get() {
        t.unpark();
    }
}

fn spotify_thread() {
    let h = std::thread::spawn(|| loop {
        let connected = nq_spotify::is_connected();
        if connected {
            match nq_spotify::state() {
                Ok(s) => {
                    let cover_url = s.track.as_ref().map(|t| t.image_url.clone()).unwrap_or_default();
                    ui_do(move |c| on_music(c, s));
                    if !cover_url.is_empty() && LAST_COVER.lock().unwrap().as_str() != cover_url {
                        *LAST_COVER.lock().unwrap() = cover_url.clone();
                        if let Some(cv) = nq_spotify::cover(&cover_url) {
                            ui_do(move |c| on_cover(c, cv));
                        }
                    }
                }
                Err(e) => ui_do(move |c| c.ui.global::<St>().set_music_error(ss(e))),
            }
        } else {
            ui_do(|c| on_music(c, nq_spotify::SpotifyState::default()));
        }
        // woken early by spotify_poll_now(); not connected = sleep until you connect
        let fast = MUSIC_PAGE.load(std::sync::atomic::Ordering::Relaxed);
        if !SPOTIFY_KICK.swap(false, std::sync::atomic::Ordering::Relaxed) {
            if connected {
                std::thread::park_timeout(Duration::from_millis(if fast { 2200 } else { 4000 }));
            } else {
                std::thread::park();
            }
        }
        SPOTIFY_KICK.store(false, std::sync::atomic::Ordering::Relaxed);
    });
    let _ = SPOTIFY.set(h.thread().clone());
}

static LAST_COVER: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

fn on_music(c: &Ctx, s: nq_spotify::SpotifyState) {
    let st = c.ui.global::<St>();
    st.set_music_connected(s.connected);
    st.set_music_playing(s.is_playing);
    let (title, artist) = s.track.as_ref().map(|t| (t.name.clone(), t.artist.clone())).unwrap_or_default();
    st.set_music_title(ss(title));
    st.set_music_artist(ss(artist));
    st.set_music_progress(s.progress_ms as f32 / s.duration_ms.max(1) as f32);
    st.set_music_pos(ss(mmss(s.progress_ms / 1000)));
    st.set_music_len(ss(mmss(s.duration_ms / 1000)));
    if s.track.is_none() {
        st.set_music_has_cover(false);
    }
    st.set_music_error(ss(""));
    let playing = s.is_playing;
    c.app.borrow_mut().music = s;
    // compare with the timer, not the old state: music_control's optimistic toggle already flipped is_playing
    if c.bars_timer.running() != playing {
        if playing {
            c.bars_timer.start(slint::TimerMode::Repeated, Duration::from_millis(160), || bars_tick(&ctx()));
        } else {
            c.bars_timer.stop();
            c.app.borrow_mut().audio_level = 0.0;
        }
        settle(c);
        go_fast(c);
    }
    MUSIC_PAGE.store(st.get_view() == "spotify" && st.get_mode() == "expanded", std::sync::atomic::Ordering::Relaxed);
}

fn on_cover(c: &Ctx, cv: nq_spotify::Cover) {
    let st = c.ui.global::<St>();
    let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(&cv.rgba, cv.width, cv.height);
    st.set_music_cover(slint::Image::from_rgba8(buf));
    st.set_music_has_cover(true);
    st.set_music_color(slint::Color::from_rgb_u8(cv.color.0, cv.color.1, cv.color.2));
}

/// While music plays: the visualizer bars and Nova's dance follow the real output level (peak meter, no recording).
fn bars_tick(c: &Ctx) {
    let peak = nq_extras::audio_peak().clamp(0.0, 1.0);
    let level = {
        let mut a = c.app.borrow_mut();
        a.audio_level = a.audio_level * 0.5 + peak.sqrt() * 0.5; // smooth, and lift quiet music
        a.engine.dance_energy = 0.35 + 1.3 * a.audio_level;
        a.audio_level
    };
    let t = now(c) / 1000.0;
    let v: Vec<f32> = (0..6).map(|i| (level * (0.55 + 0.45 * (t * (5.0 + i as f32 * 1.7) + i as f32 * 2.1).sin().abs()) * 1.3).clamp(0.12, 1.0)).collect();
    c.ui.global::<St>().set_bars(model(v));
}

fn music_control(c: &Ctx, action: &str) {
    {
        let mut a = c.app.borrow_mut();
        a.prefs.dj += 1;
        if a.prefs.dj >= 10 && a.prefs.earn("dj") {
            drop(a);
            badge(c, "dj");
        }
    }
    let action = action.to_string();
    // optimistic UI for play/pause
    if action == "toggle" {
        let playing = !c.app.borrow().music.is_playing;
        c.app.borrow_mut().music.is_playing = playing;
        c.ui.global::<St>().set_music_playing(playing);
    }
    std::thread::spawn(move || {
        if let Err(e) = nq_spotify::control(&action) {
            ui_do(move |c| say(c, &e, 2400.0));
        }
        std::thread::sleep(Duration::from_millis(350));
        spotify_poll_now();
    });
}

// ---------------------------------------------------------------- weather / calendar / battery

fn info_thread() {
    std::thread::spawn(|| {
        let mut warn = nq_extras::BatteryWarn::default();
        let mut i: u64 = 0;
        loop {
            let cfg = nq_extras::config_get();
            if i % 10 == 0 {
                let weather = if cfg.city.is_empty() { String::new() } else { nq_extras::weather(&cfg.city).map(|w| format!("{} {}° {}", w.icon, w.temp_c.round(), w.city)).unwrap_or_default() };
                let cal = if cfg.calendar_url.is_empty() {
                    String::new()
                } else {
                    nq_extras::calendar_next(&cfg.calendar_url).ok().flatten().map(|e| format!("📅 {}", nq_extras::event_label(&e, nq_common::now_ms()))).unwrap_or_default()
                };
                ui_do(move |c| {
                    let st = c.ui.global::<St>();
                    st.set_weather(ss(weather));
                    st.set_calendar(ss(cal));
                });
            }
            if let Some(b) = nq_extras::battery() {
                if b.has_battery {
                    let txt = format!("{} {}%", if b.charging { "⚡" } else { "🔋" }, b.percent);
                    let w = warn.check(b.percent, b.charging);
                    ui_do(move |c| {
                        c.ui.global::<St>().set_battery(ss(txt));
                        if let Some(p) = w {
                            if c.app.borrow().prefs.battery_warn {
                                notify(c, "Battery almost empty", &format!("{p}% left. Plug in your charger."));
                                say(c, &format!("🪫 Battery {p}%"), 3000.0);
                            }
                        }
                    });
                }
            }
            if i % 5 == 0 {
                let low: Vec<String> = nq_extras::bluetooth_batteries().into_iter().filter(|d| d.percent <= 15).map(|d| format!("{} {}%", d.name, d.percent)).collect();
                if !low.is_empty() {
                    ui_do(move |c| {
                        let key = low.join(", ");
                        BT_WARNED.with_borrow_mut(|w| {
                            if *w != key && c.app.borrow().prefs.battery_warn {
                                notify(c, "Bluetooth battery low", &key);
                                *w = key;
                            }
                        });
                    });
                }
            }
            i += 1;
            std::thread::sleep(Duration::from_secs(60));
        }
    });
}

thread_local! {
    static BT_WARNED: RefCell<String> = const { RefCell::new(String::new()) };
}

// ---------------------------------------------------------------- extras

fn push_files(c: &Ctx, files: Vec<nq_extras::TrayFile>) {
    let n = files.len();
    let v: Vec<FileV> = files.into_iter().map(|f| FileV { name: ss(&f.name), path: ss(&f.path), size: ss(nq_extras::size_text(f.size)) }).collect();
    c.ui.global::<St>().set_files(model(v));
    if n >= 5 && c.app.borrow_mut().prefs.earn("tray") {
        c.app.borrow().prefs.save();
        badge(c, "tray");
    }
}

fn push_clips(c: &Ctx) {
    let a = c.app.borrow();
    let t = nq_common::now_ms();
    let v: Vec<ClipV> = a.clips.items().iter().map(|cl| ClipV { text: ss(cl.preview().0.replace(['\n', '\r'], " ")), kind: ss(&cl.kind), ago: ss(nq_extras::ago(cl.at, t)) }).collect();
    drop(a);
    c.ui.global::<St>().set_clips(model(v));
}

// ---------------------------------------------------------------- Nova chat + buddy

fn push_chat(c: &Ctx) {
    let a = c.app.borrow();
    let v: Vec<MsgV> = a.chat.iter().map(|m| MsgV { me: m.role == "user", text: ss(&m.text) }).collect();
    let ctx = a.chat_ctx.as_ref().map(|x| x.app.clone()).unwrap_or_default();
    let fix = a.fix.is_some() || a.word_fix.is_some();
    drop(a);
    let st = c.ui.global::<St>();
    st.set_chat(model(v));
    st.set_chat_context(ss(ctx));
    st.set_fix_ready(fix);
}

/// The editor extension's report as chat context: which file, where, and its errors. Project mode.
fn editor_ctx() -> Option<ChatCtx> {
    let e = nq_hooks::editor_state()?;
    let s = |k: &str| e[k].as_str().unwrap_or("").to_string();
    let app = if s("app").contains("antigravity") { "Antigravity" } else { "VS Code" };
    let file = s("file");
    let mut title = if file.is_empty() { "no file open".to_string() } else { format!("{file}, line {}", e["line"].as_u64().unwrap_or(0)) };
    let problems: Vec<String> = e["diagnostics"].as_array().into_iter().flatten().take(8)
        .map(|d| format!("{} line {}: {} ({})", d["file"].as_str().unwrap_or(""), d["line"], d["message"].as_str().unwrap_or(""), d["severity"].as_str().unwrap_or("")))
        .collect();
    if !problems.is_empty() {
        title += &format!("\nProblems:\n{}", problems.join("\n"));
    }
    let sel = s("selection");
    if !sel.is_empty() {
        title += &format!("\nSelected:\n{}", sel.chars().take(1500).collect::<String>());
    }
    let ws = s("workspace");
    Some(ChatCtx { app: app.into(), title, picture: None, project: Some(ws).filter(|w| std::path::Path::new(w).is_dir()) })
}

fn project_dir(c: &Ctx) -> Option<String> {
    let a = c.app.borrow();
    a.chat_ctx.as_ref().and_then(|x| x.project.clone()).or_else(|| a.mon.providers.iter().map(|p| p.project.clone()).find(|p| std::path::Path::new(p).is_dir()))
}

fn chat_send(c: &Ctx, text: String) {
    let text = text.trim().to_string();
    if text.is_empty() || c.ui.global::<St>().get_chat_busy() {
        return;
    }
    chime(c, "send");
    c.app.borrow_mut().chat.push(nq_buddy::ChatMsg { role: "user".into(), text: text.clone() });
    c.ui.global::<St>().set_chat_busy(true);
    push_chat(c);
    let history: Vec<nq_buddy::ChatMsg> = c.app.borrow().chat.iter().rev().skip(1).take(10).rev().cloned().collect();
    // nothing dropped on: the editor you're working in is the context
    let cctx = c.app.borrow().chat_ctx.clone().or_else(editor_ctx);
    let window = nq_hooks::editor_state().and_then(|e| e["window"].as_str().map(String::from)); // a fix goes back to this window
    let wants_fix = {
        let l = text.to_lowercase();
        l.starts_with("fix") || l.contains("fix it") || l.contains("fix this")
    };
    let project = cctx.as_ref().and_then(|x| x.project.clone()).or_else(|| project_dir(c)); // the context's own project first
    std::thread::spawn(move || {
        let ctx = cctx.map(|x| nq_buddy::Context { app: x.app, title: x.title, picture: x.picture, project: x.project });
        if wants_fix {
            if let Some(dir) = project {
                match nq_buddy::propose_fix(&dir, &text, ctx.as_ref()) {
                    Ok((why, edits)) if !edits.is_empty() => {
                        let files: Vec<String> = edits.iter().map(|e| e.file.clone()).collect();
                        let msg = format!("{why}\n\nI'd change: {}. Shall I do it?", files.join(", "));
                        return ui_do(move |c| {
                            let mut a = c.app.borrow_mut();
                            a.fix = Some((dir, edits, window));
                            a.word_fix = None; // one kind of pending fix at a time
                            drop(a);
                            nova_says(c, msg);
                        });
                    }
                    Ok((why, _)) => return ui_do(move |c| nova_says(c, if why.is_empty() { "I couldn't find a safe fix.".into() } else { why })),
                    Err(e) => return ui_do(move |c| nova_says(c, e)),
                }
            }
        }
        let answer = nq_buddy::ask(&text, &history, ctx.as_ref()).unwrap_or_else(|e| e);
        ui_do(move |c| nova_says(c, answer));
    });
}

fn nova_says(c: &Ctx, text: String) {
    let t = now(c);
    c.app.borrow_mut().chat.push(nq_buddy::ChatMsg { role: "nova".into(), text });
    c.app.borrow_mut().engine.hop(t);
    c.ui.global::<St>().set_chat_busy(false);
    chime(c, "reply");
    push_chat(c);
}

fn buddy_drop(c: &Ctx, x: i32, y: i32) {
    let pid = std::process::id();
    say(c, "Let me have a look…", 2000.0);
    std::thread::spawn(move || {
        let Some(info) = nq_buddy::window_at(x, y, pid) else {
            return ui_do(|c| say(c, "There's no window there", 2000.0));
        };
        if info.process == "winword" {
            return ui_do(word_check);
        }
        let _ = unsafe { windows::Win32::Graphics::Dwm::DwmFlush() }; // wait for a frame drawn without the carry picture
        let pic = nq_buddy::screenshot(&info);
        ui_do(move |c| {
            c.app.borrow_mut().chat_ctx = Some(ChatCtx { app: info.app.clone(), title: info.title.clone(), picture: pic, project: None });
            c.app.borrow_mut().chat.clear();
            c.app.borrow_mut().fix = None;
            c.app.borrow_mut().word_fix = None;
            go(c, "chat");
            chat_send(c, format!("What's going on in {}?", info.app));
        });
    });
}

// ---------------------------------------------------------------- settings window

fn chip(id: &str, label: &str, col: Option<&str>, on: bool) -> ChipV {
    ChipV { id: ss(id), label: ss(label), color: col.map(color).unwrap_or(slint::Color::from_argb_u8(0, 0, 0, 0)), on }
}

fn sync_settings(c: &Ctx) {
    let cfg = c.settings.global::<Cfg>();
    let a = c.app.borrow();
    let p = &a.prefs;
    cfg.set_version(ss(env!("CARGO_PKG_VERSION")));
    cfg.set_name(ss(&p.name));
    cfg.set_eye(ss(&p.eye));
    cfg.set_body(ss(&p.body));
    cfg.set_outfit(ss(&p.outfit));
    cfg.set_eyes(model(
        mascot::ACCENTS.iter().map(|(id, h)| chip(id, "", Some(h), p.eye == *id)).collect(),
    ));
    cfg.set_bodies(model(
        mascot::BODIES.iter().map(|(id, top, _)| chip(id, &(id[..1].to_uppercase() + &id[1..]), Some(top), p.body == *id)).collect(),
    ));
    cfg.set_outfits(model([("auto", "Seasonal"), ("none", "None"), ("halo", "Halo"), ("shades", "Visor"), ("headset", "Headset"), ("crown", "Crown"), ("party", "Party")].iter().map(|(id, l)| chip(id, l, None, p.outfit == *id)).collect()));
    cfg.set_moods(model(
        [("happy", "😊 Happy"), ("heart", "😍 In love"), ("surprised", "😮 Surprised"), ("curious", "🤔 Curious"), ("focus", "🧐 Focused"), ("wink", "😉 Wink"), ("sad", "😢 Sad"), ("dizzy", "😵 Dizzy"), ("sleep", "😴 Sleepy")]
            .iter()
            .map(|(id, l)| chip(id, l, None, false))
            .collect(),
    ));
    let (b, d, e) = p.lights();
    cfg.set_light_busy(color(b));
    cfg.set_light_done(color(d));
    cfg.set_light_error(color(e));
    cfg.set_palette(ss(&p.palette));
    cfg.set_seasonal(p.seasonal);
    cfg.set_faces(p.faces);
    cfg.set_blink(p.blink);
    cfg.set_dance(p.dance);
    cfg.set_sleep(p.sleep);
    cfg.set_sleep_min(p.sleep_min as i32);
    cfg.set_startup(p.startup);
    cfg.set_done_count(p.done_count as i32);
    let earned: Vec<String> = prefs::BADGES.iter().filter(|b| p.badges.iter().any(|x| x == b.0)).map(|b| format!("{} {}", b.1, b.2)).collect();
    cfg.set_badges_text(ss(format!("{}/12 earned{}{}", earned.len(), if earned.is_empty() { "" } else { ": " }, earned.join("  "))));
    cfg.set_speed(ss(&p.speed));
    cfg.set_confetti(p.confetti);
    cfg.set_chimes(p.chimes);
    cfg.set_notify(p.notify);
    cfg.set_warn_at(p.warn_at as i32);
    cfg.set_pack(ss(&p.pack));
    cfg.set_volume_hud(p.volume_hud);
    cfg.set_battery_warn(p.battery_warn);
    cfg.set_test_mode(p.test_mode);
    let ec = nq_extras::config_get();
    cfg.set_city(ss(&ec.city));
    cfg.set_calendar_url(ss(&ec.calendar_url));
    cfg.set_city_status(ss(if ec.city.is_empty() { "Type your city to see the weather on the home screen".to_string() } else { format!("Now: {}", ec.city) }));
    cfg.set_calendar_status(ss(if ec.calendar_url.is_empty() {
        "Google Calendar: Settings → your calendar → \"Secret address in iCal format\". Paste that link here."
    } else {
        "Connected: your next event is on the home screen"
    }));
    cfg.set_claude_installed(nq_hooks::is_installed(nq_hooks::Agent::Claude));
    cfg.set_codex_installed(nq_hooks::is_installed(nq_hooks::Agent::Codex));
    cfg.set_antigravity_installed(nq_hooks::is_installed(nq_hooks::Agent::Antigravity));
    let ais = nq_buddy::available_ai();
    cfg.set_claude_cli(ais.contains(&nq_buddy::Ai::Claude));
    cfg.set_codex_cli(ais.contains(&nq_buddy::Ai::Codex));
    let brain = nq_buddy::preferred_ai();
    cfg.set_brain(ss(brain.map(|b| b.id()).unwrap_or("")));
    cfg.set_brain_help(ss(match brain {
        None => "Connect one first: install Claude Code or Codex, or add an API key below.".to_string(),
        Some(nq_buddy::Ai::Api(k)) => format!("{} with your own key ({}). Fixing code still uses Claude Code or Codex.", k.label(), nq_buddy::api_model(k)),
        Some(_) => "Uses the CLI you are already logged in to, same as in your terminal.".to_string(),
    }));
    {
        use nq_buddy::{api::has_key, api_model, Provider};
        cfg.set_chatgpt_key(has_key(Provider::ChatGpt));
        cfg.set_claude_key(has_key(Provider::Claude));
        cfg.set_gemini_key(has_key(Provider::Gemini));
        cfg.set_chatgpt_model(ss(api_model(Provider::ChatGpt)));
        cfg.set_claude_model(ss(api_model(Provider::Claude)));
        cfg.set_gemini_model(ss(api_model(Provider::Gemini)));
    }
    cfg.set_editor_status(ss(match nq_hooks::editor_state() {
        _ if EDITOR_INSTALLING.load(std::sync::atomic::Ordering::Relaxed) => "Installing…".to_string(),
        Some(e) => format!("Connected to {}. {} sees the file you're in and applies fixes you approve, with undo.", if e["app"].as_str().unwrap_or("").contains("antigravity") { "Antigravity" } else { "VS Code" }, p.name),
        None => format!("Lets {} see the file you're working on and apply fixes you approve, with undo.", p.name),
    }));
    cfg.set_home_apps(model(
        [("focus", "Focus"), ("tray", "Tray"), ("clips", "Clipboard"), ("note", "Note"), ("chat", p.name.as_str()), ("spotify", "Music"), ("mirror", "Mirror")]
            .iter()
            .map(|(id, l)| chip(id, l, None, p.home_apps.iter().any(|x| x == id)))
            .collect(),
    ));
    cfg.set_home_info(p.home_info);
    cfg.set_greet(p.greet);
    cfg.set_user_name(ss(&p.user_name));
    cfg.set_msg_whatsapp(p.msg_whatsapp);
    cfg.set_msg_instagram(p.msg_instagram);
    cfg.set_msg_email(p.msg_email);
    cfg.set_msg_chat(p.msg_chat);
    cfg.set_msg_status(ss(if !nq_notify::available() {
        "Can't read Windows notifications on this PC."
    } else if !win::toasts_enabled() {
        "Turn on Windows notifications first (Settings → System → Notifications). You can switch off each app's own banners; the notch still shows them."
    } else {
        "Shown for 5 seconds when a message arrives. Nothing is saved."
    }));
    cfg.set_spotify_connected(nq_spotify::is_connected());
    cfg.set_autostart(win::autostart_get());
    c.ui.global::<St>().set_nova_name(ss(&p.name));
    c.ui.global::<St>().set_home_apps(model(p.home_apps.iter().map(ss).collect()));
    c.ui.global::<St>().set_home_info(p.home_info);
    let (_, _, _, _, f) = p.timings();
    c.ui.global::<St>().set_anim_ms((380.0 * f) as i32);
    c.ui.global::<St>().set_sound_volume(p.sound_volume);
}

fn open_settings(c: &Ctx, page: &str) {
    if !page.is_empty() {
        c.settings.global::<Cfg>().set_page(ss(page));
    }
    sync_settings(c);
    let _ = c.settings.show();
    settings_preview(c);
    if let Some(h) = win::hwnd_of(c.settings.window()) {
        win::set_window_icon(h, app_icon());
        win::focus(h);
    }
}

fn set_pref_bool(c: &Ctx, key: &str, v: bool) {
    if key == "autostart" {
        win::autostart_set(v);
    } else {
        let mut a = c.app.borrow_mut();
        let p = &mut a.prefs;
        match key {
            "seasonal" => p.seasonal = v,
            "faces" => p.faces = v,
            "blink" => p.blink = v,
            "dance" => p.dance = v,
            "sleep" => p.sleep = v,
            "startup" => p.startup = v,
            "confetti" => p.confetti = v,
            "chimes" => p.chimes = v,
            "notify" => p.notify = v,
            "volumeHud" => p.volume_hud = v,
            "batteryWarn" => p.battery_warn = v,
            "testMode" => p.test_mode = v,
            "greet" => p.greet = v,
            "homeInfo" => p.home_info = v,
            "msgWhatsapp" => p.msg_whatsapp = v,
            "msgInstagram" => p.msg_instagram = v,
            "msgEmail" => p.msg_email = v,
            "msgChat" => p.msg_chat = v,
            _ => {}
        }
        p.save();
        messages_sync(p);
    }
    sync_settings(c);
    refresh_mascot(c, true);
}

fn set_pref_str(c: &Ctx, key: &str, v: &str) {
    let t = now(c);
    match key {
        "mood" => {
            let mood: &'static str = match v {
                "happy" => "happy",
                "heart" => "heart",
                "surprised" => "surprised",
                "curious" => "curious",
                "focus" => "focus",
                "wink" => "wink",
                "sad" => "sad",
                "dizzy" => "dizzy",
                _ => "sleep",
            };
            let mut a = c.app.borrow_mut();
            a.engine.feel(mood, t, 2600.0);
            a.engine.hop(t);
        }
        "city" => {
            let _ = nq_extras::config_set(None, Some(v));
        }
        "calendarUrl" => {
            if let Err(e) = nq_extras::config_set(Some(v), None) {
                c.settings.global::<Cfg>().set_calendar_status(ss(e));
                return;
            }
        }
        "brain" => {
            let Some(ai) = nq_buddy::Ai::from_id(v) else { return };
            nq_buddy::set_preferred_ai(ai);
            let msg = match ai {
                nq_buddy::Ai::Api(k) if !nq_buddy::api::has_key(k) => format!("Add your {} key below first.", k.label()),
                nq_buddy::Ai::Claude | nq_buddy::Ai::Codex if !nq_buddy::available_ai().contains(&ai) => {
                    format!("{} isn't installed on this PC.", if ai == nq_buddy::Ai::Codex { "Codex" } else { "Claude Code" })
                }
                _ => String::new(),
            };
            c.settings.global::<Cfg>().set_key_status(ss(msg));
        }
        k if k.starts_with("apiKey:") || k.starts_with("apiKeyRemove:") || k.starts_with("model:") => {
            let (kind, id) = k.split_once(':').unwrap_or_default();
            let Some(prov) = nq_buddy::Provider::from_id(id) else { return };
            let msg = if kind == "model" {
                nq_buddy::set_api_model(prov, v.trim());
                format!("{} will use {}.", prov.label(), nq_buddy::api_model(prov))
            } else if kind == "apiKeyRemove" {
                match nq_buddy::api::set_key(prov, "") {
                    Ok(()) => format!("{} key removed.", prov.label()),
                    Err(e) => e,
                }
            } else if v.trim().is_empty() {
                return; // only Remove deletes a key
            } else {
                match nq_buddy::api::set_key(prov, v) {
                    Ok(()) => {
                        nq_buddy::set_preferred_ai(nq_buddy::Ai::Api(prov)); // you just added it: use it
                        format!("{} key saved. {} now answers with {}.", prov.label(), c.app.borrow().prefs.name, prov.label())
                    }
                    Err(e) => e,
                }
            };
            c.settings.global::<Cfg>().set_key_status(ss(msg));
        }
        _ => {
            let mut a = c.app.borrow_mut();
            let p = &mut a.prefs;
            match key {
                "name" => p.name = v.trim().chars().take(18).collect::<String>(),
                "userName" => p.user_name = v.trim().chars().take(24).collect::<String>(),
                "homeApp" => {
                    if let Some(i) = p.home_apps.iter().position(|x| x == v) {
                        p.home_apps.remove(i);
                    } else if p.home_apps.len() < 5 {
                        p.home_apps.push(v.into());
                    }
                }
                "eye" => p.eye = v.into(),
                "body" => p.body = v.into(),
                "palette" => p.palette = v.into(),
                "outfit" => p.outfit = v.into(),
                "speed" => p.speed = v.into(),
                "pack" => p.pack = v.into(),
                "sleepMin" => p.sleep_min = v.parse().unwrap_or(10),
                "warnAt" => p.warn_at = v.parse().unwrap_or(80),
                _ => {}
            }
            if p.name.is_empty() {
                p.name = "Nova".into();
            }
            p.save();
            a.engine.hop(t);
            a.engine.feel("happy", t, 1400.0);
        }
    }
    if key == "pack" {
        chime(c, "done");
    } else if key != "mood" {
        chime(c, "pop");
    }
    if key == "city" || key == "calendarUrl" {
        info_refresh();
    }
    sync_settings(c);
    refresh_mascot(c, true);
    go_fast(c);
}

fn info_refresh() {
    std::thread::spawn(|| {
        let cfg = nq_extras::config_get();
        let weather = if cfg.city.is_empty() { String::new() } else { nq_extras::weather(&cfg.city).map(|w| format!("{} {}° {}", w.icon, w.temp_c.round(), w.city)).unwrap_or_else(|e| e) };
        let cal = if cfg.calendar_url.is_empty() {
            String::new()
        } else {
            match nq_extras::calendar_next(&cfg.calendar_url) {
                Ok(Some(e)) => format!("📅 {}", nq_extras::event_label(&e, nq_common::now_ms())),
                Ok(None) => String::new(),
                Err(e) => e,
            }
        };
        ui_do(move |c| {
            c.ui.global::<St>().set_weather(ss(weather));
            c.ui.global::<St>().set_calendar(ss(cal));
        });
    });
}

fn settings_action(c: &Ctx, action: &str) {
    let t = now(c);
    match action {
        "editor:install" => {
            // one install at a time (they share the temp file); sync_settings shows "Installing…" meanwhile
            if !EDITOR_INSTALLING.swap(true, std::sync::atomic::Ordering::Relaxed) {
                std::thread::spawn(|| {
                    let msg = install_editor_extension();
                    EDITOR_INSTALLING.store(false, std::sync::atomic::Ordering::Relaxed);
                    ui_do(move |c| c.settings.global::<Cfg>().set_editor_status(ss(msg)));
                });
            }
        }
        a if a.ends_with(":install") || a.ends_with(":uninstall") => {
            let (key, what) = a.split_once(':').unwrap_or_default();
            let Some(agent) = nq_hooks::Agent::from_key(key) else { return };
            let install = what == "install";
            let res = if install { nq_hooks::install(agent) } else { nq_hooks::uninstall(agent) };
            let msg = match (res, install) {
                (Ok(()), true) if agent == nq_hooks::Agent::Antigravity => "Connected. Start a new conversation in Antigravity to see it here.".to_string(),
                (Ok(()), true) => "Connected. Start a new session in your terminal to see it here.".to_string(),
                (Ok(()), false) => "Disconnected.".to_string(),
                (Err(e), _) => e,
            };
            c.settings.global::<Cfg>().set_ai_status(ss(msg));
            push_monitor(c);
        }
        "spotify:connect" => spotify_connect(c),
        "spotify:disconnect" => {
            nq_spotify::disconnect();
            on_music(c, nq_spotify::SpotifyState::default());
        }
        "restart" => {
            win::restart();
            quit_now(c);
        }
        "quit" => quit(c),
        "reset" => {
            c.app.borrow_mut().prefs.reset();
            c.app.borrow().prefs.save();
            messages_sync(&c.app.borrow().prefs);
        }
        "test:hello" => c.app.borrow_mut().hello_at = Some(t),
        "test:bye" => {
            c.app.borrow_mut().bye_at = Some(t);
            slint::Timer::single_shot(Duration::from_millis(1600), || {
                let c = ctx();
                c.app.borrow_mut().bye_at = None;
                c.ui.global::<St>().set_mode(ss("rest"));
            });
        }
        "test:busy" | "test:question" | "test:done" | "test:error" | "test:clear" => {
            if let Some(m) = &c.app.borrow().monitor {
                m.test(action.trim_start_matches("test:").replace("question", "question").as_str());
            }
            if action == "test:clear" {
                focus_stop(c);
            }
        }
        "test:focus" => focus_start(c, 60),
        "test:party" => {
            chime(c, "party");
            {
                let mut a = c.app.borrow_mut();
                a.engine.hop(t);
                a.engine.heart(t, 1500.0);
            }
            confetti(c);
        }
        _ => {}
    }
    sync_settings(c);
    go_fast(c);
}

fn spotify_connect(c: &Ctx) {
    c.settings.global::<Cfg>().set_spotify_status(ss("Finish logging in in your browser…"));
    say(c, "Log in to Spotify in your browser", 3000.0);
    std::thread::spawn(|| {
        let r = nq_spotify::connect();
        ui_do(move |c| {
            let msg = match r {
                Ok(()) => "Connected.".to_string(),
                Err(e) => e,
            };
            c.settings.global::<Cfg>().set_spotify_status(ss(&msg));
            c.ui.global::<St>().set_music_error(ss(if msg == "Connected." { "" } else { &msg }));
            sync_settings(c);
            spotify_poll_now();
        });
    });
}

// ---------------------------------------------------------------- quit

fn quit(c: &Ctx) {
    if c.app.borrow().quitting {
        return;
    }
    let t = now(c);
    {
        let mut a = c.app.borrow_mut();
        a.quitting = true;
        a.bye_at = Some(t);
        let v = a.prefs.sound_volume;
        drop(a);
        sound::voice("bye", v);
    }
    let _ = c.settings.hide();
    set_mode(c, "rest", false);
    go_fast(c);
    slint::Timer::single_shot(Duration::from_millis(1000), || quit_now(&ctx()));
}

fn quit_now(c: &Ctx) {
    win::tray_remove(c.app.borrow().msg_hwnd);
    let _ = slint::quit_event_loop();
}

// ---------------------------------------------------------------- win32 events

fn on_win_event(e: win::Event) {
    let c = ctx();
    match e {
        win::Event::Hotkey(100) => {
            win::bring_top(c.app.borrow().hwnd);
            let v = c.ui.global::<St>().get_view().to_string();
            go(&c, &v);
        }
        win::Event::Hotkey(i) => {
            let view = ["home", "spotify", "monitor", "focus", "clips", "note"].get((i - 1) as usize).copied().unwrap_or("home");
            go(&c, view);
        }
        win::Event::TrayClick => go(&c, "home"),
        win::Event::TrayMenu(0) => {
            let hwnd = c.app.borrow().msg_hwnd;
            let auto = win::autostart_get();
            let id = win::popup_menu(hwnd, &[(1, "Open the island\tCtrl+Alt+1", false), (2, "Settings", false), (0, "", false), (3, "Start with Windows", auto), (4, "Restart", false), (0, "", false), (5, "Quit Notiq", false)]);
            match id {
                1 => go(&c, "home"),
                2 => open_settings(&c, ""),
                3 => {
                    win::autostart_set(!auto);
                    sync_settings(&c);
                }
                4 => settings_action(&c, "restart"),
                5 => quit(&c),
                _ => {}
            }
        }
        win::Event::TrayMenu(_) => {}
        win::Event::Clipboard => {
            if let Some(text) = nq_extras::clipboard_text() {
                if c.app.borrow_mut().clips.push(text) {
                    push_clips(&c);
                }
            }
        }
        win::Event::Unlock => greet(&c),
        win::Event::Wake(args) => {
            if args.contains("--settings") {
                open_settings(&c, "");
            } else {
                go(&c, "home");
            }
        }
    }
}

// ---------------------------------------------------------------- wiring

fn wire(c: &Rc<Ctx>) {
    let st = c.ui.global::<St>();
    st.on_island_clicked(|| {
        let c = ctx();
        if mode(&c) != "expanded" && mode(&c) != "intro" && !c.app.borrow().hold_closed {
            let compact_buttons = matches!(c.ui.global::<St>().get_compact_kind().as_str(), "permission" | "ask" | "plan");
            if !compact_buttons {
                set_mode(&c, "expanded", true);
            }
        }
    });
    st.on_go(|v| go(&ctx(), &v));
    st.on_escape(|| {
        let c = ctx();
        let st = c.ui.global::<St>();
        if st.get_menu_open() {
            st.set_menu_open(false);
        } else {
            collapse(&c);
        }
    });
    st.on_collapse(|| collapse(&ctx()));
    st.on_quit(|| quit(&ctx()));
    st.on_open_settings(|p| open_settings(&ctx(), &p));
    st.on_sound(|n| tone(&ctx(), &n));
    st.on_set_sound_volume(|v| {
        let c = ctx();
        c.app.borrow_mut().prefs.sound_volume = v;
        c.app.borrow().prefs.save();
        c.ui.global::<St>().set_sound_volume(v);
    });
    st.on_set_sys_volume(|v| {
        let c = ctx();
        let t = now(&c);
        c.app.borrow_mut().volume_quiet_until = t + 1500.0;
        c.ui.global::<St>().set_sys_volume(v);
        std::thread::spawn(move || {
            let _ = nq_extras::volume_set(v.clamp(0, 100) as u32);
        });
    });
    st.on_poke(|| {
        let c = ctx();
        let t = now(&c);
        let r = c.app.borrow_mut().engine.poke(t);
        match r {
            PokeResult::Dizzy => {
                chime(&c, "error");
                tone(&c, "dizzy");
                say(&c, "Ouch! Too many taps… need a sec 😵", 2600.0);
            }
            PokeResult::Angry => tone(&c, "angry"),
            PokeResult::Normal => chime(&c, "pop"),
        }
        go_fast(&c);
    });
    st.on_nova_drag_start(|| {
        let c = ctx();
        c.app.borrow_mut().carrying = true;
        go_fast(&c);
        update_compact(&c);
    });
    st.on_ai_select(|id| {
        let c = ctx();
        c.app.borrow_mut().ai_tab = id.to_string();
        c.ui.global::<St>().set_show_history(false);
        push_monitor(&c);
    });
    st.on_ai_install(|| {
        let c = ctx();
        let tab = c.app.borrow().ai_tab.clone();
        settings_action(&c, &format!("{}:install", agent_info(&tab).1));
        let msg = c.settings.global::<Cfg>().get_ai_status().to_string();
        say(&c, &msg, 3000.0);
    });
    st.on_decide(|allow| {
        let c = ctx();
        with_monitor(&c, |m, sid| m.decide(sid, allow));
        helped(&c);
    });
    st.on_pick_option(|qi, oi| {
        let c = ctx();
        {
            let mut a = c.app.borrow_mut();
            let multi = a.mon.providers.iter().find_map(|p| p.ask.as_ref()).and_then(|ask| ask.questions.get(qi as usize)).map(|q| (q.multi, q.options.len()));
            if let Some((multi, n)) = multi {
                while a.picks.len() <= qi as usize {
                    a.picks.push(vec![]);
                }
                let row = &mut a.picks[qi as usize];
                row.resize(n, false);
                if !multi {
                    row.iter_mut().for_each(|x| *x = false);
                }
                if let Some(x) = row.get_mut(oi as usize) {
                    *x = !*x || !multi;
                }
            }
        }
        push_monitor(&c);
    });
    st.on_send_answers(|| {
        let c = ctx();
        let answers: Vec<(String, String)> = {
            let a = c.app.borrow();
            let Some(ask) = a.mon.providers.iter().find_map(|p| p.ask.as_ref()) else { return };
            ask.questions
                .iter()
                .enumerate()
                .map(|(qi, q)| {
                    let picked: Vec<String> = q.options.iter().enumerate().filter(|(oi, _)| a.picks.get(qi).and_then(|r| r.get(*oi)).copied().unwrap_or(false)).map(|(_, o)| o.label.clone()).collect();
                    (q.question.clone(), picked.join(", "))
                })
                .collect()
        };
        if answers.iter().any(|(_, a)| a.is_empty()) {
            say(&c, "Pick an answer for every question first", 2200.0);
            return;
        }
        with_monitor(&c, |m, sid| m.answer(sid, answers));
        c.app.borrow_mut().picks.clear();
        helped(&c);
    });
    st.on_plan_answer(|approve, fb| {
        let c = ctx();
        with_monitor(&c, |m, sid| m.plan(sid, approve, &fb));
        helped(&c);
    });
    st.on_reply(|text| {
        let c = ctx();
        if text.trim().is_empty() {
            return;
        }
        with_monitor(&c, |m, sid| m.reply(sid, &text));
        chime(&c, "send");
        say(&c, "Your answer was sent", 1800.0);
    });
    st.on_jump(|| {
        let c = ctx();
        with_monitor(&c, |m, sid| m.jump(sid));
    });
    st.on_music_connect(|| spotify_connect(&ctx()));
    st.on_music_control(|a| music_control(&ctx(), &a));
    st.on_music_seek(|f| {
        let c = ctx();
        let dur = c.app.borrow().music.duration_ms;
        let ms = (dur as f32 * f) as u64;
        c.app.borrow_mut().music.progress_ms = ms;
        c.ui.global::<St>().set_music_progress(f);
        std::thread::spawn(move || {
            let _ = nq_spotify::seek(ms);
        });
    });
    st.on_music_show_devices(|| {
        let c = ctx();
        c.ui.global::<St>().set_music_devices_open(true);
        std::thread::spawn(|| {
            let list = nq_spotify::devices().unwrap_or_default();
            ui_do(move |c| {
                let v: Vec<DeviceV> = list.into_iter().map(|d| DeviceV { id: ss(&d.id), name: ss(&d.name), kind: ss(&d.kind), active: d.active }).collect();
                c.ui.global::<St>().set_music_devices(model(v));
            });
        });
    });
    st.on_music_transfer(|id| {
        let c = ctx();
        c.ui.global::<St>().set_music_devices_open(false);
        let id = id.to_string();
        std::thread::spawn(move || {
            if let Err(e) = nq_spotify::transfer(&id) {
                ui_do(move |c| say(c, &e, 2600.0));
            }
            spotify_poll_now();
        });
    });
    st.on_focus_choose(|secs| {
        let c = ctx();
        c.app.borrow_mut().prefs.focus_sec = secs.max(60) as u32;
        c.app.borrow().prefs.save();
        c.ui.global::<St>().set_focus_chosen_min(secs / 60);
        tick(&c);
    });
    st.on_focus_toggle(|| {
        let c = ctx();
        if c.app.borrow().prefs.focus_end > nq_common::now_ms() {
            focus_stop(&c);
        } else {
            let secs = c.app.borrow().prefs.focus_sec as u64;
            focus_start(&c, secs);
        }
    });
    st.on_focus_add(|d| {
        let c = ctx();
        {
            let mut a = c.app.borrow_mut();
            let nowms = nq_common::now_ms();
            if a.prefs.focus_end > nowms {
                let end = (a.prefs.focus_end as i64 + d as i64 * 1000).max(nowms as i64 + 60_000) as u64;
                a.prefs.focus_len = (a.prefs.focus_len as i64 + (end as i64 - a.prefs.focus_end as i64)).max(60_000) as u64;
                a.prefs.focus_end = end;
            } else {
                a.prefs.focus_sec = (a.prefs.focus_sec as i64 + d as i64).clamp(60, 86_399) as u32;
            }
            a.prefs.save();
        }
        let m = c.app.borrow().prefs.focus_sec / 60;
        c.ui.global::<St>().set_focus_chosen_min(m as i32);
        tick(&c);
    });
    st.on_tray_open(|p| {
        let p = p.to_string();
        std::thread::spawn(move || {
            if let Err(e) = nq_extras::tray_open(&p) {
                ui_do(move |c| say(c, &e, 2000.0));
            }
        });
    });
    st.on_tray_remove(|p| push_files(&ctx(), nq_extras::tray_remove(&p)));
    st.on_tray_clear(|| push_files(&ctx(), nq_extras::tray_clear()));
    st.on_clip_copy(|i| {
        let c = ctx();
        let r = c.app.borrow_mut().clips.copy(i as usize);
        match r {
            Ok(text) => {
                nq_extras::set_clipboard_text(&text);
                say(&c, "Copied ✓", 1200.0);
            }
            Err(e) => say(&c, &e, 1500.0),
        }
        push_clips(&c);
    });
    st.on_clips_clear(|| {
        let c = ctx();
        c.app.borrow_mut().clips.clear();
        push_clips(&c);
    });
    st.on_note_edited(|_| {
        let c = ctx();
        c.note_timer.start(slint::TimerMode::SingleShot, Duration::from_millis(500), || {
            let c = ctx();
            let text = c.ui.global::<St>().get_note().to_string();
            let _ = nq_extras::note_set(&text);
        });
    });
    st.on_chat_send(|t| chat_send(&ctx(), t.to_string()));
    st.on_chat_forget(|| {
        let c = ctx();
        {
            let mut a = c.app.borrow_mut();
            a.chat.clear();
            a.chat_ctx = None;
            a.fix = None;
            a.word_fix = None;
        }
        push_chat(&c);
    });
    st.on_fix_apply(|| {
        let c = ctx();
        let word = c.app.borrow_mut().word_fix.take();
        if let Some((doc, fixes)) = word {
            push_chat(&c);
            nova_says(&c, "Fixing it in Word…".into());
            c.ui.global::<St>().set_chat_busy(true);
            std::thread::spawn(move || {
                let r = nq_word::apply_fixes(&doc, &fixes);
                ui_do(move |c| {
                    let msg = match r {
                        Ok((done, all)) => {
                            chime(c, "fix");
                            format!("Done: {done} of {all} fixed, as tracked changes so you can review them in Word.")
                        }
                        Err(e) => {
                            if e.ends_with(nq_word::NOT_ACTIVE) {
                                c.app.borrow_mut().word_fix = Some((doc, fixes)); // nothing changed: Apply stays for when you switch back
                            }
                            e
                        }
                    };
                    nova_says(c, msg);
                });
            });
            return;
        }
        let Some((dir, edits, window)) = c.app.borrow_mut().fix.take() else { return };
        push_chat(&c);
        nova_says(&c, "On it! Watch the file…".into());
        c.ui.global::<St>().set_chat_busy(true);
        std::thread::spawn(move || {
            // with the editor extension connected the change lands in the editor (one undo step per change)
            let editor = nq_hooks::editor_state().is_some();
            let r = if editor { editor_apply(&dir, &edits, window.as_deref()) } else { nq_buddy::apply_fix(&dir, &edits, |_| {}) };
            ui_do(move |c| {
                let msg = match r {
                    Ok(()) if editor => {
                        chime(c, "fix");
                        "Done! It's in your editor: Ctrl+Z undoes it.".to_string()
                    }
                    Ok(()) => {
                        chime(c, "fix");
                        "Done! I kept a .notiq-bak copy of every file I changed.".to_string()
                    }
                    Err(e) => e,
                };
                nova_says(c, msg);
            });
        });
    });
    st.on_fix_cancel(|| {
        let c = ctx();
        c.app.borrow_mut().fix = None;
        c.app.borrow_mut().word_fix = None;
        nq_buddy::cancel();
        nova_says(&c, "Okay, I won't touch anything.".into());
    });

    let cfg = c.settings.global::<Cfg>();
    cfg.on_set_bool(|k, v| set_pref_bool(&ctx(), &k, v));
    cfg.on_set_str(|k, v| set_pref_str(&ctx(), &k, &v));
    cfg.on_action(|a| settings_action(&ctx(), &a));
}

// ---------------------------------------------------------------- confetti & carry picture

const CONFETTI_MS: f32 = 2600.0;

fn confetti(c: &Ctx) {
    if !c.app.borrow().prefs.confetti {
        return;
    }
    let t = now(c);
    c.app.borrow_mut().confetti_at = Some(t);
    go_fast(c);
}

/// Pieces burst from the island and fall: positions are a pure function of time, so nothing is stored.
fn confetti_pieces(k: f32) -> Vec<(f32, f32, f32, f32, usize)> {
    (0..48u32)
        .map(|i| {
            let r = |n: u32| ((i.wrapping_mul(2_654_435_761) ^ n.wrapping_mul(40_503)) % 1000) as f32 / 1000.0;
            let (vx, vy) = ((r(1) - 0.5) * 520.0, -120.0 * r(2));
            let x = PANEL_W / 2.0 + (r(3) - 0.5) * 120.0 + vx * k;
            let y = 34.0 + vy * k + 130.0 * k * k;
            let flutter = (k * (6.0 + 6.0 * r(4)) + i as f32).cos().abs();
            (x, y, 2.0 + 6.0 * flutter, 4.0 + 2.0 * r(5), i as usize)
        })
        .collect()
}

fn confetti_frame(c: &Ctx, t: f32, _scale: f32) {
    let Some(start) = c.app.borrow().confetti_at else { return };
    let st = c.ui.global::<St>();
    if t - start > CONFETTI_MS {
        c.app.borrow_mut().confetti_at = None;
        st.set_confetti(model(vec![]));
        return;
    }
    const COLS: [&str; 7] = ["ff375f", "ffd60a", "30d158", "0a84ff", "bf5af2", "ff9f0a", "64d2ff"];
    let fade = (1.0 - (t - start - (CONFETTI_MS - 600.0)) / 600.0).clamp(0.0, 1.0);
    let v = confetti_pieces((t - start) / 1000.0)
        .into_iter()
        .map(|(x, y, w, h, i)| ConfettiV { x, y, w, h, c: color(COLS[i % COLS.len()]).with_alpha(fade) })
        .collect();
    st.set_confetti(model(v));
}

/// While you carry Nova out of the island, a small Nova follows the cursor (a click-through layered window).
fn carry_overlay(c: &Ctx, cx: i32, cy: i32, scale: f32) {
    let (carrying, overlay) = {
        let a = c.app.borrow();
        (a.carrying, a.overlay)
    };
    if !carrying {
        if !overlay.is_invalid() {
            win::overlay_close(overlay);
            c.app.borrow_mut().overlay = HWND::default();
        }
        return;
    }
    let size = (64.0 * scale) as i32;
    let (x, y) = (cx - size / 2, cy - size / 3);
    if overlay.is_invalid() {
        let look = {
            let a = c.app.borrow();
            Look { body: a.prefs.body.clone(), eye: mascot::eye_colour(&a.prefs.eye), outfit: current_outfit(&a.prefs), mood: "surprised", ..Default::default() }
        };
        let (px, w, h) = mascot::render_mascot(size as f32, &look);
        let hwnd = win::overlay_show(HWND::default(), &px, w as i32, h as i32, x, y);
        c.app.borrow_mut().overlay = hwnd;
    } else {
        win::overlay_move(overlay, x, y);
    }
}

// ---------------------------------------------------------------- greeting

/// A different line each time, suited to the time of day; never the same one twice in a row.
fn greeting(hour: i64, name: &str, last: &mut usize, seed: u64) -> String {
    let n = if name.is_empty() { String::new() } else { format!(", {name}") };
    let timed = match hour {
        5..=11 => "Good morning",
        12..=17 => "Good afternoon",
        18..=22 => "Good evening",
        _ => "Burning the midnight oil",
    };
    let lines = [
        format!("Welcome back{n}"),
        format!("{timed}{n}"),
        format!("Hey{n}, good to see you"),
        format!("There you are{n}"),
        format!("Nice to have you back{n}"),
        format!("Hi{n}! Ready when you are"),
        format!("Look who's back{n}"),
        format!("{timed}{n}. Let's go"),
        format!("Missed you{n}"),
        format!("Back at it{n}?"),
    ];
    let mut i = (seed % lines.len() as u64) as usize;
    if i == *last {
        i = (i + 1) % lines.len();
    }
    *last = i;
    lines[i].clone()
}

fn greet(c: &Ctx) {
    let (on, name) = {
        let p = &c.app.borrow().prefs;
        (p.greet, if p.user_name.trim().is_empty() { win::first_name() } else { p.user_name.trim().to_string() })
    };
    if !on {
        return;
    }
    let ms = nq_common::now_ms();
    let (_, _, _, h, _, _) = nq_extras::local_parts(ms);
    let line = greeting(h, &name, &mut c.app.borrow_mut().last_greet, ms / 7);
    let t = now(c);
    let v = {
        let mut a = c.app.borrow_mut();
        a.engine.feel("happy", t, 1600.0);
        a.engine.wave_until = t + 1400.0;
        a.engine.hop(t);
        a.prefs.sound_volume
    };
    sound::voice("hi", v);
    say(c, &line, 3800.0);
    go_fast(c);
}

// ---------------------------------------------------------------- message popups

static MSG_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static MSG_THREAD: std::sync::OnceLock<std::thread::Thread> = std::sync::OnceLock::new();

/// The poll thread starts the first time a source is switched on; while all are off it holds nothing open and is parked.
fn messages_sync(p: &Prefs) {
    let on = p.msg_whatsapp || p.msg_instagram || p.msg_email || p.msg_chat;
    MSG_ON.store(on, std::sync::atomic::Ordering::Relaxed);
    if on {
        MSG_THREAD
            .get_or_init(|| {
                std::thread::spawn(|| {
                    let mut w: Option<nq_notify::Watcher> = None;
                    loop {
                        std::thread::sleep(Duration::from_secs(2)); // toasts are deleted when dismissed: poll often (an idle poll is two file stats)
                        while !MSG_ON.load(std::sync::atomic::Ordering::Relaxed) {
                            w = None;
                            std::thread::park(); // no wake-ups until messages_sync switches a source back on
                        }
                        let watcher = w.get_or_insert_with(nq_notify::Watcher::new);
                        for t in watcher.poll().unwrap_or_default() {
                            ui_do(move |c| on_toast(c, t));
                        }
                    }
                })
                .thread()
                .clone()
            })
            .unpark();
    }
}

fn on_toast(c: &Ctx, t: nq_notify::Toast) {
    let source = {
        let p = &c.app.borrow().prefs;
        match t.source.as_str() {
            "whatsapp" if p.msg_whatsapp => "whatsapp",
            "instagram" if p.msg_instagram => "instagram",
            "email" if p.msg_email => "email",
            "telegram" | "messenger" | "discord" | "slack" | "teams" if p.msg_chat => "chat",
            _ => return,
        }
    };
    if nq_common::now_ms().saturating_sub(t.at_ms) > 120_000 {
        return; // an old one (e.g. delivered while the PC slept)
    }
    let st = c.ui.global::<St>();
    st.set_toast_source(ss(source));
    st.set_toast_app(ss(&t.app));
    st.set_toast_title(ss(if t.title.is_empty() { &t.app } else { &t.title }));
    st.set_toast_body(ss(&t.body));
    let now = now(c);
    {
        let mut a = c.app.borrow_mut();
        a.toast_until = now + 5000.0;
        a.engine.feel("curious", now, 1200.0);
        a.engine.hop(now);
    }
    chime(c, "pop");
    settle(c);
    go_fast(c);
}

// ---------------------------------------------------------------- mirror

/// The camera runs only while the mirror page is open; leaving stops it at once.
fn mirror_sync(c: &Ctx) {
    let st = c.ui.global::<St>();
    let want = st.get_mode() == "expanded" && st.get_view() == "mirror";
    let has = c.app.borrow().camera.is_some();
    if want && !has {
        st.set_mirror_live(false);
        st.set_mirror_error(ss(""));
        let cam = nq_camera::Camera::start(|e| match e {
            nq_camera::Event::Frame { width, height, rgba } => ui_do(move |c| on_mirror_frame(c, width, height, rgba)),
            nq_camera::Event::Error(msg) => ui_do(move |c| {
                let st = c.ui.global::<St>();
                st.set_mirror_live(false);
                st.set_mirror_error(ss(msg));
            }),
        });
        c.app.borrow_mut().camera = Some(cam);
    } else if !want && has {
        if let Some(mut cam) = c.app.borrow_mut().camera.take() {
            cam.stop();
        }
        st.set_mirror_live(false);
        st.set_mirror(slint::Image::default());
    }
}

fn on_mirror_frame(c: &Ctx, w: u32, h: u32, rgba: Vec<u8>) {
    if c.app.borrow().camera.is_none() || rgba.len() != (w * h * 4) as usize {
        return; // a frame that was already on its way when the camera stopped
    }
    // nq_camera already mirrors each frame
    let st = c.ui.global::<St>();
    st.set_mirror(slint::Image::from_rgba8(slint::SharedPixelBuffer::clone_from_slice(&rgba, w, h)));
    st.set_mirror_live(true);
}

// ---------------------------------------------------------------- Word & editor fixes

/// Nova dropped on Word: read the open document, ask for spelling/grammar fixes, offer to apply them.
fn word_check(c: &Ctx) {
    {
        let mut a = c.app.borrow_mut();
        a.chat_ctx = Some(ChatCtx { app: "Word".into(), title: String::new(), picture: None, project: None });
        a.chat.clear();
        a.fix = None;
        a.word_fix = None;
        a.chat.push(nq_buddy::ChatMsg { role: "user".into(), text: "Check my document for mistakes".into() });
    }
    go(c, "chat");
    c.ui.global::<St>().set_chat_busy(true);
    push_chat(c);
    std::thread::spawn(|| {
        let res = nq_word::read_active(12_000).and_then(|doc| {
            let reply = nq_buddy::ask_with(nq_word::FIX_RULES, &nq_word::fix_prompt(&doc))?;
            Ok((doc.name, doc.full_name, nq_word::parse_fixes(&reply)))
        });
        ui_do(move |c| match res {
            Ok((name, _, None)) => nova_says(c, format!("The check of {name} failed. Please try again.")),
            Ok((name, _, Some(fixes))) if fixes.is_empty() => nova_says(c, format!("I read {name} and found no spelling or grammar mistakes.")),
            Ok((name, full_name, Some(fixes))) => {
                let list: Vec<String> = fixes.iter().take(5).map(|f| format!("- {} → {}", f.find, f.replace)).collect();
                let more = if fixes.len() > 5 { format!("\n…and {} more.", fixes.len() - 5) } else { String::new() };
                let msg = format!("I found {} fix(es) in {name}:\n{}{more}\n\nShall I apply them? They show up as tracked changes.", fixes.len(), list.join("\n"));
                c.app.borrow_mut().word_fix = Some((full_name, fixes));
                nova_says(c, msg);
            }
            Err(e) => nova_says(c, e),
        });
    });
}

/// Apply a proposed fix through the editor extension (each change is one undo step there).
fn editor_apply(dir: &str, edits: &[nq_buddy::Edit], window: Option<&str>) -> Result<(), String> {
    for e in edits {
        let file = std::path::Path::new(dir).join(&e.file);
        nq_hooks::editor_edit(window, &file.display().to_string(), &e.find, &e.replace, "Nova's fix")?;
    }
    Ok(())
}

static EDITOR_INSTALLING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Write the bundled extension to a temp file and hand it to each editor CLI that's installed.
fn install_editor_extension() -> String {
    use std::os::windows::process::CommandExt;
    let file = std::env::temp_dir().join("notiq-editor.vsix");
    if let Err(e) = std::fs::write(&file, VSIX) {
        return format!("Couldn't write the extension: {e}");
    }
    let mut done = vec![];
    for (cli, name) in [("code", "VS Code"), ("antigravity", "Antigravity")] {
        // the editor CLIs are .cmd scripts on PATH, so they run through cmd
        let out = std::process::Command::new("cmd").args(["/c", cli, "--install-extension"]).arg(&file).arg("--force").creation_flags(0x0800_0000).output();
        if out.is_ok_and(|o| o.status.success()) {
            done.push(name);
        }
    }
    let _ = std::fs::remove_file(&file);
    if done.is_empty() {
        "Couldn't find VS Code or Antigravity. Install one (with its command-line tool), then try again.".into()
    } else {
        format!("Installed in {}. Reload the editor window to start it.", done.join(" and "))
    }
}

fn helped(c: &Ctx) {
    let t = now(c);
    let earned = {
        let mut a = c.app.borrow_mut();
        a.prefs.helped += 1;
        a.engine.heart(t, 1400.0);
        let e = a.prefs.helped >= 10 && a.prefs.earn("helper");
        a.prefs.save();
        e
    };
    chime(c, "pop");
    if earned {
        badge(c, "helper");
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if let Some(code) = nq_hooks::run_subcommand(&args) {
        std::process::exit(code);
    }
    if !win::single_instance(&args[1..].join(" ")) {
        return;
    }

    let ui = Island::new().expect("island window");
    let settings = SettingsWindow::new().expect("settings window");
    let prefs = Prefs::load();
    let c = Rc::new(Ctx {
        ui,
        settings,
        app: RefCell::new(App {
            prefs,
            engine: Engine::default(),
            t0: Instant::now(),
            hwnd: HWND::default(),
            msg_hwnd: HWND::default(),
            inside: false,
            peek_at: None,
            leave_at: None,
            hold_closed: false,
            intro_at: 0.0,
            hello_at: None,
            bye_at: None,
            message: None,
            volume_hud_until: 0.0,
            volume_quiet_until: 0.0,
            attention_until: 0.0,
            monitor: None,
            mon: Default::default(),
            prev_states: vec![],
            picks: vec![],
            ai_tab: "claudecode".into(),
            music: Default::default(),
            clips: nq_extras::Clips::new(),
            volume_seen: false,
            chat: vec![],
            chat_ctx: None,
            fix: None,
            word_fix: None,
            carrying: false,
            toast_until: 0.0,
            camera: None,
            last_greet: usize::MAX,
            confetti_at: None,
            overlay: HWND::default(),
            audio_level: 0.0,
            trimmed_at: -115_000.0, // first trim ~5 s after start
            interval: 33,
            last_look: (9.0, 9.0, "-", 0.0),
            region: vec![],
            fast: true,
            quitting: false,
        }),
        frame_timer: slint::Timer::default(),
        note_timer: slint::Timer::default(),
        bars_timer: slint::Timer::default(),
    });
    CTX.with(|x| *x.borrow_mut() = Some(c.clone()));

    wire(&c);
    sync_settings(&c);
    messages_sync(&c.app.borrow().prefs);
    win::first_name_init();
    c.ui.global::<St>().set_note(ss(nq_extras::note_get()));
    c.ui.global::<St>().set_focus_chosen_min((c.app.borrow().prefs.focus_sec / 60) as i32);
    push_files(&c, nq_extras::tray_get());
    tick(&c);
    refresh_mascot(&c, true);

    // window setup happens once the native window exists
    c.ui.show().expect("show island");

    // app icon + tray + hotkeys + clipboard
    let (icon_px, iw, ih) = mascot::render_icon(32, mascot::eye_colour("cyan"));
    let icon = win::icon_from_rgba(&icon_px, iw, ih);
    ICON.with(|i| i.set(icon.0 as isize));
    let msg_hwnd = win::create_message_window(on_win_event);
    c.app.borrow_mut().msg_hwnd = msg_hwnd;
    win::tray_add(msg_hwnd, icon);
    win::register_hotkeys(msg_hwnd);

    // drag files onto the island -> tray; hovering shows Nova's carry crate
    {
        use slint::winit_030::{winit::event::WindowEvent, EventResult, WinitWindowAccessor};
        let pending: Rc<RefCell<Vec<String>>> = Rc::default();
        c.ui.window().on_winit_window_event(move |_w, ev| {
            match ev {
                WindowEvent::HoveredFile(_) => {
                    let c = ctx();
                    c.ui.global::<St>().set_dragging_file(true);
                    if mode(&c) == "rest" {
                        set_mode(&c, "compact", false);
                    }
                }
                WindowEvent::HoveredFileCancelled => ctx().ui.global::<St>().set_dragging_file(false),
                WindowEvent::DroppedFile(p) => {
                    let first = pending.borrow().is_empty();
                    pending.borrow_mut().push(p.display().to_string());
                    if first {
                        let pending = pending.clone();
                        slint::Timer::single_shot(Duration::from_millis(120), move || {
                            let c = ctx();
                            let paths: Vec<String> = pending.borrow_mut().drain(..).collect();
                            c.ui.global::<St>().set_dragging_file(false);
                            push_files(&c, nq_extras::tray_add(&paths));
                            chime(&c, "yum");
                            go(&c, "tray");
                        });
                    }
                }
                _ => {}
            }
            EventResult::Propagate
        });
    }

    // timers
    c.app.borrow_mut().intro_at = 0.0;
    c.frame_timer.start(slint::TimerMode::Repeated, Duration::from_millis(33), || frame(&ctx()));
    let sec = slint::Timer::default();
    sec.start(slint::TimerMode::Repeated, Duration::from_secs(1), || {
        let c = ctx();
        tick(&c);
    });
    let keep_top = slint::Timer::default();
    keep_top.start(slint::TimerMode::Repeated, Duration::from_secs(5), || {
        let c = ctx();
        win::place_island(c.app.borrow().hwnd, (PANEL_W * c.ui.window().scale_factor()) as i32);
    });

    // backends
    let monitor = nq_hooks::start(|s| ui_do(move |c| on_monitor(c, s)));
    c.app.borrow_mut().mon = monitor.state();
    c.app.borrow_mut().monitor = Some(monitor);
    push_monitor(&c);
    spotify_thread();
    info_thread();
    nq_extras::watch_volume(|level, muted| {
        ui_do(move |c| {
            let st = c.ui.global::<St>();
            st.set_sys_volume(level as i32);
            st.set_sys_muted(muted);
            let t = now(c);
            let show = {
                let mut a = c.app.borrow_mut();
                let first = !a.volume_seen;
                a.volume_seen = true;
                !first && a.prefs.volume_hud && a.volume_quiet_until < t && st.get_mode() != "expanded"
            };
            if show {
                c.app.borrow_mut().volume_hud_until = t + 1500.0;
                settle(c);
            }
        });
    });

    if args.iter().any(|a| a == "--settings") {
        open_settings(&c, "");
    }
    slint::run_event_loop_until_quit().expect("event loop");
}

#[cfg(test)]
mod tests {
    use super::greeting;

    #[test]
    fn confetti_falls_out_of_sight() {
        let start = super::confetti_pieces(0.0);
        assert_eq!(start.len(), 48);
        assert!(start.iter().all(|p| p.1 == 34.0));
        // after the burst every piece is lower than where it started
        assert!(super::confetti_pieces(2.6).iter().all(|p| p.1 > 34.0));
    }

    #[test]
    fn greetings_vary_and_fit_the_time() {
        let mut last = usize::MAX;
        let a = greeting(9, "Sam", &mut last, 1);
        let b = greeting(9, "Sam", &mut last, 1); // same seed: still a different line
        assert_ne!(a, b);
        assert_eq!(greeting(9, "Sam", &mut usize::MAX.clone(), 1), "Good morning, Sam");
        assert_eq!(greeting(23, "", &mut usize::MAX.clone(), 1), "Burning the midnight oil");
        assert_eq!(greeting(14, "Sam", &mut usize::MAX.clone(), 0), "Welcome back, Sam");
    }
}
