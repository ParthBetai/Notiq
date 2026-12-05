//! Notiq extras backend: file tray, clipboard history, note, volume, battery/Bluetooth, weather, calendar.
//! Everything here blocks; call from worker threads.
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Mutex;
use nq_common::{data_dir, load_json, now_ms, save_json};

// ======================= file tray =======================

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TrayFile {
    pub path: String,
    pub name: String,
    pub size: u64,
    /// File modification time (ms); tray.json only stores paths (same format as the Electron app).
    pub added: u64,
}

fn tray_load() -> Vec<String> {
    let v: Vec<serde_json::Value> = load_json(&data_dir().join("tray.json")).unwrap_or_default();
    v.into_iter().filter_map(|x| x.as_str().map(String::from)).filter(|p| Path::new(p).exists()).collect()
}

fn tray_view(list: &[String]) -> Vec<TrayFile> {
    list.iter()
        .map(|p| {
            let md = std::fs::metadata(p).ok();
            let added = md.as_ref().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as u64);
            let name = Path::new(p).file_name().map_or_else(|| p.clone(), |n| n.to_string_lossy().into_owned());
            TrayFile { path: p.clone(), name, size: md.map_or(0, |m| m.len()), added }
        })
        .collect()
}

fn tray_save(list: &[String]) {
    let _ = save_json(&data_dir().join("tray.json"), &list);
}

/// Core of `tray_add` (touches the file system only to check existence).
pub fn tray_insert(list: &mut Vec<String>, paths: &[String]) {
    for p in paths.iter().take(20) {
        if Path::new(p).is_absolute() && Path::new(p).exists() && !list.contains(p) {
            list.insert(0, p.clone());
        }
    }
    list.truncate(24);
}

pub fn tray_get() -> Vec<TrayFile> {
    tray_view(&tray_load())
}
pub fn tray_add(paths: &[String]) -> Vec<TrayFile> {
    let mut l = tray_load();
    tray_insert(&mut l, paths);
    tray_save(&l);
    tray_view(&l)
}
pub fn tray_remove(path: &str) -> Vec<TrayFile> {
    let mut l = tray_load();
    l.retain(|p| p != path);
    tray_save(&l);
    tray_view(&l)
}
pub fn tray_clear() -> Vec<TrayFile> {
    tray_save(&[]);
    Vec::new()
}
pub fn tray_open(path: &str) -> Result<(), String> {
    if !tray_load().iter().any(|p| p == path) {
        return Err("This file is not in the tray.".into());
    }
    use windows::core::{w, HSTRING};
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let r = unsafe { ShellExecuteW(None, w!("open"), &HSTRING::from(path), None, None, SW_SHOWNORMAL) };
    if r.0 as usize > 32 { Ok(()) } else { Err("Could not open this file.".into()) }
}

/// "" / "1 kB" / "1000 kB" / "1.0 MB" / "12 MB".
pub fn size_text(b: u64) -> String {
    if b == 0 {
        String::new()
    } else if b < 1_000_000 {
        format!("{} kB", ((b as f64 / 1e3).round() as u64).max(1))
    } else if b < 10_000_000 {
        format!("{:.1} MB", b as f64 / 1e6)
    } else {
        format!("{:.0} MB", b as f64 / 1e6)
    }
}

// ======================= clipboard history =======================

#[derive(Clone, Debug, Serialize)]
pub struct Clip {
    pub text: String,
    pub at: u64,
    /// "colour" | "mail" | "link" | "code" | "text"
    pub kind: String,
}

impl Clip {
    /// (first 400 chars, was it longer)
    pub fn preview(&self) -> (String, bool) {
        (self.text.chars().take(400).collect(), self.text.chars().count() > 400)
    }
}

#[derive(Default)]
pub struct Clips {
    items: Vec<Clip>,
    last: String,
}

impl Clips {
    pub fn new() -> Self {
        Self::default()
    }
    /// Returns true when the list changed.
    pub fn push(&mut self, text: String) -> bool {
        if text.is_empty() || text == self.last {
            return false;
        }
        self.last = text.clone();
        if text.trim().is_empty() || text.chars().count() > 20_000 {
            return false;
        }
        self.put_top(text);
        true
    }
    fn put_top(&mut self, text: String) {
        self.items.retain(|c| c.text != text);
        let kind = kind_of(&text).to_string();
        self.items.insert(0, Clip { text, at: now_ms(), kind });
        self.items.truncate(8);
    }
    /// Move item `index` to the top (caller writes it to the clipboard); it will not be re-added by `push`.
    pub fn copy(&mut self, index: usize) -> Result<String, String> {
        let text = self.items.get(index).ok_or("Not found.")?.text.clone();
        self.last = text.clone();
        self.put_top(text.clone());
        Ok(text)
    }
    pub fn items(&self) -> &[Clip] {
        &self.items
    }
    pub fn clear(&mut self) {
        self.items.clear();
    }
}

fn is_w(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}
fn all(s: &str, f: impl Fn(char) -> bool) -> bool {
    !s.is_empty() && s.chars().all(f)
}
fn no_ws(s: &str) -> bool {
    !s.chars().any(char::is_whitespace)
}

/// Classify clipboard text like the original: colour, mail, link, code, text.
pub fn kind_of(text: &str) -> &'static str {
    let t = text.trim();
    let hex = t.strip_prefix('#').unwrap_or(t);
    let lower = t.to_ascii_lowercase();
    if (hex.len() == 6 && hex.chars().all(|c| c.is_ascii_hexdigit())) || lower.starts_with("rgb(") || lower.starts_with("rgba(") {
        return "colour";
    }
    if let Some((l, d)) = t.split_once('@') {
        if all(l, |c| is_w(c) || ".+-".contains(c)) {
            if let Some((a, b)) = d.split_once('.') {
                if all(a, |c| is_w(c) || c == '-') && all(b, |c| is_w(c) || c == '.') {
                    return "mail";
                }
            }
        }
    }
    let url = ["http://", "https://", "www."].iter().find(|p| lower.starts_with(*p)).map_or(false, |p| t.len() > p.len() && no_ws(t));
    let host = t.split('/').next().unwrap_or(t);
    let bare = no_ws(t) && {
        let labels: Vec<&str> = host.split('.').collect();
        labels.len() >= 2 && labels.iter().all(|l| all(l, |c| is_w(c) || c == '-'))
    };
    if url || bare {
        return "link";
    }
    if t.contains("=>") || t.lines().any(is_code_line) {
        return "code";
    }
    "text"
}

fn is_code_line(line: &str) -> bool {
    if line.starts_with("$ ") || line.trim_end().ends_with(['{', '}', ';']) {
        return true;
    }
    let s = line.trim_start();
    if let Some(rest) = s.strip_prefix("let ") {
        // fix: "let me know" is text; require `let <identifier> =`
        let rest = rest.trim_start();
        let id: String = rest.chars().take_while(|&c| is_w(c) || c == '$').collect();
        return !id.is_empty() && !id.starts_with(|c: char| c.is_ascii_digit()) && rest[id.len()..].trim_start().starts_with('=');
    }
    for kw in ["git", "npm", "npx", "cd", "const", "function", "import", "def", "class", "SELECT"] {
        if let Some(rest) = s.strip_prefix(kw) {
            if !rest.starts_with(is_w) {
                return true;
            }
        }
    }
    s.strip_prefix('<').map_or(false, |r| r.starts_with(is_w))
}

/// "" / "now" / "N min" / "N h".
pub fn ago(at: u64, now: u64) -> String {
    if at == 0 {
        return String::new();
    }
    let m = now.saturating_sub(at) / 60_000;
    if m < 1 { "now".into() } else if m < 60 { format!("{m} min") } else { format!("{} h", m / 60) }
}

pub fn clipboard_text() -> Option<String> {
    use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData};
    use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
    open_clipboard()?;
    let out = (|| unsafe {
        let h = GetClipboardData(13).ok()?; // CF_UNICODETEXT
        let hg = windows::Win32::Foundation::HGLOBAL(h.0);
        let p = GlobalLock(hg) as *const u16;
        if p.is_null() {
            return None;
        }
        let mut n = 0;
        while *p.add(n) != 0 {
            n += 1;
        }
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, n));
        let _ = GlobalUnlock(hg);
        Some(s)
    })();
    unsafe {
        let _ = CloseClipboard();
    }
    out
}

fn open_clipboard() -> Option<()> {
    for _ in 0..5 {
        if unsafe { windows::Win32::System::DataExchange::OpenClipboard(None) }.is_ok() {
            return Some(());
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    None
}

pub fn set_clipboard_text(text: &str) -> bool {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, SetClipboardData};
    use windows::Win32::Foundation::GlobalFree;
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    let wide: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    unsafe {
        let Ok(hg) = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2) else { return false };
        let p = GlobalLock(hg) as *mut u16;
        if p.is_null() {
            let _ = GlobalFree(Some(hg));
            return false;
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), p, wide.len());
        let _ = GlobalUnlock(hg);
        if open_clipboard().is_none() {
            let _ = GlobalFree(Some(hg));
            return false;
        }
        let _ = EmptyClipboard();
        let ok = SetClipboardData(13, Some(HANDLE(hg.0))).is_ok(); // on success the system owns hg
        if !ok {
            let _ = GlobalFree(Some(hg));
        }
        let _ = CloseClipboard();
        ok
    }
}

// ======================= note =======================

pub fn note_get() -> String {
    load_json::<serde_json::Value>(&data_dir().join("note.json")).and_then(|v| v["text"].as_str().map(String::from)).unwrap_or_default()
}
pub fn cap_note(text: &str) -> String {
    text.chars().take(20_000).collect()
}
pub fn note_set(text: &str) -> Result<(), String> {
    save_json(&data_dir().join("note.json"), &serde_json::json!({ "text": cap_note(text) })).map_err(|e| e.to_string())
}

#[derive(Clone, Debug, PartialEq)]
pub enum NoteLine {
    Check { done: bool, text: String },
    Bullet(String),
    Plain(String),
    Blank,
}

/// Body-line parsing: `[ ] x`, `- [x] x`, `- x`, `• x`, plain, blank.
pub fn note_line(line: &str) -> NoteLine {
    let s = line.trim_start();
    let s2 = s.strip_prefix(['-', '*']).unwrap_or(s).trim_start();
    if let Some(r) = s2.strip_prefix('[') {
        let b = r.as_bytes();
        if b.len() >= 2 && matches!(b[0], b' ' | b'x' | b'X') && b[1] == b']' {
            let rest = &r[2..];
            return NoteLine::Check { done: b[0] != b' ', text: rest.strip_prefix(' ').unwrap_or(rest).to_string() };
        }
    }
    if let Some(r) = s.strip_prefix(['-', '•', '*']) {
        if r.starts_with(char::is_whitespace) {
            return NoteLine::Bullet(r.trim_start().to_string());
        }
    }
    if line.trim().is_empty() { NoteLine::Blank } else { NoteLine::Plain(line.to_string()) }
}

/// Toggle the first `[ ]`/`[x]`/`[X]` in the line.
pub fn tick_line(line: &str) -> String {
    for (i, _) in line.match_indices('[') {
        let b = line.as_bytes();
        if let (Some(&c), Some(b']')) = (b.get(i + 1), b.get(i + 2)) {
            if matches!(c, b' ' | b'x' | b'X') {
                let new = if c == b' ' { 'x' } else { ' ' };
                return format!("{}[{}]{}", &line[..i], new, &line[i + 3..]);
            }
        }
    }
    line.to_string()
}

// ======================= volume =======================

mod audio {
    use windows::Win32::Media::Audio::Endpoints::{IAudioEndpointVolume, IAudioMeterInformation};
    use windows::Win32::Media::Audio::{eMultimedia, eRender, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator};
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED};

    /// The default output device (COM is set up for the calling thread on first use).
    pub fn device() -> Option<IMMDevice> {
        thread_local!(static INIT: () = unsafe { let _ = CoInitializeEx(None, COINIT_MULTITHREADED); });
        INIT.with(|_| ());
        unsafe {
            let e: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
            e.GetDefaultAudioEndpoint(eRender, eMultimedia).ok()
        }
    }
    pub fn endpoint() -> Option<IAudioEndpointVolume> {
        unsafe { device()?.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None).ok() }
    }
    pub fn meter() -> Option<IAudioMeterInformation> {
        unsafe { device()?.Activate::<IAudioMeterInformation>(CLSCTX_ALL, None).ok() }
    }
}

pub fn volume_get() -> Option<(u32, bool)> {
    read_volume(&audio::endpoint()?)
}

fn read_volume(ep: &windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume) -> Option<(u32, bool)> {
    unsafe {
        let v = ep.GetMasterVolumeLevelScalar().ok()?;
        let m = ep.GetMute().ok()?.as_bool();
        Some(((v * 100.0).round() as u32, m))
    }
}

pub fn volume_set(level: u32) -> Result<(), String> {
    let level = level.min(100);
    let ep = audio::endpoint().ok_or("Volume not available.")?;
    unsafe {
        ep.SetMasterVolumeLevelScalar(level as f32 / 100.0, std::ptr::null()).map_err(|e| e.to_string())?;
        if level > 0 {
            let _ = ep.SetMute(false, std::ptr::null());
        }
    }
    Ok(())
}

/// Polls every 200 ms; calls `on_change` for every change (and once for the initial value).
/// The device is looked up again every 5 s (or after an error), so a switched output is followed.
pub fn watch_volume(on_change: impl Fn(u32, bool) + Send + 'static) {
    std::thread::spawn(move || {
        let (mut last, mut ep, mut at) = (None, None, std::time::Instant::now());
        loop {
            if ep.is_none() || at.elapsed() > std::time::Duration::from_secs(5) {
                ep = audio::endpoint();
                at = std::time::Instant::now();
            }
            match ep.as_ref().and_then(read_volume) {
                Some(cur) if last != Some(cur) => {
                    last = Some(cur);
                    on_change(cur.0, cur.1);
                }
                Some(_) => {}
                None => ep = None,
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
    });
}

/// The current output level, 0..1 (what is playing right now). The meter is kept per thread, refreshed every 5 s.
pub fn audio_peak() -> f32 {
    use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
    thread_local!(static METER: std::cell::RefCell<Option<(IAudioMeterInformation, std::time::Instant)>> = const { std::cell::RefCell::new(None) });
    METER.with_borrow_mut(|m| {
        if m.as_ref().is_none_or(|(_, at)| at.elapsed() > std::time::Duration::from_secs(5)) {
            *m = audio::meter().map(|x| (x, std::time::Instant::now()));
        }
        m.as_ref().and_then(|(x, _)| unsafe { x.GetPeakValue().ok() }).unwrap_or(0.0)
    })
}

/// Volume HUD text: `🔊 ▮▮▮▮▮▮▯▯▯▯ 62%` or `🔇 Sound off`.
pub fn volume_hud(level: u32, muted: bool) -> String {
    if muted {
        return "🔇 Sound off".into();
    }
    let b = ((level as f32 / 10.0).round() as usize).min(10);
    let icon = if level > 60 { "🔊" } else if level > 20 { "🔉" } else { "🔈" };
    format!("{icon} {}{} {level}%", "▮".repeat(b), "▯".repeat(10 - b))
}

// ======================= battery + Bluetooth =======================

#[derive(Clone, Debug)]
pub struct Battery {
    pub percent: u8,
    pub charging: bool,
    pub has_battery: bool,
}

pub fn battery() -> Option<Battery> {
    use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    let mut s = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut s).ok()? };
    let has = s.BatteryFlag & 128 == 0 && s.BatteryLifePercent <= 100;
    Some(Battery { percent: if has { s.BatteryLifePercent } else { 100 }, charging: s.ACLineStatus == 1 || s.BatteryFlag & 8 != 0, has_battery: has })
}

/// Low-battery warnings at 20% then 10%, once each until charging resets.
#[derive(Default)]
pub struct BatteryWarn {
    warned: [bool; 2],
}
impl BatteryWarn {
    /// Returns Some(percent) when a warning should be shown now.
    pub fn check(&mut self, pct: u8, charging: bool) -> Option<u8> {
        if charging {
            self.warned = [false; 2];
            return None;
        }
        for (i, t) in [20u8, 10].into_iter().enumerate() {
            if pct <= t && !self.warned[i] {
                self.warned[i] = true;
                return Some(pct);
            }
        }
        None
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct BtDevice {
    pub name: String,
    pub percent: u8,
}

/// Parse `"<battery>|<name>"` lines (original PowerShell output); kept for tests/compat.
pub fn parse_bt_lines(out: &str) -> Vec<BtDevice> {
    out.lines()
        .filter_map(|l| {
            let (b, n) = l.split_once('|')?;
            let n = n.split('|').next().unwrap_or("").trim();
            (!n.is_empty() && !b.is_empty() && b.bytes().all(|c| c.is_ascii_digit())).then(|| BtDevice { name: n.into(), percent: b.parse::<u32>().unwrap_or(100).min(100) as u8 })
        })
        .collect()
}

pub fn bluetooth_batteries() -> Vec<BtDevice> {
    use windows::core::GUID;
    use windows::Win32::Devices::DeviceAndDriverInstallation::*;
    use windows::Win32::Devices::Properties::DEVPROPTYPE;
    use windows::Win32::Foundation::DEVPROPKEY;
    let class = GUID::from_u128(0xe0cbf06c_cd8b_4647_bb8a_263b43f0f974);
    let batt = DEVPROPKEY { fmtid: GUID::from_u128(0x104EA319_6EE2_4701_BD47_8DDBF425BBE5), pid: 2 };
    let fname = DEVPROPKEY { fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0), pid: 14 };
    let mut out = Vec::new();
    unsafe {
        let Ok(set) = SetupDiGetClassDevsW(Some(&class), None, None, DIGCF_PRESENT) else { return out };
        let mut i = 0;
        loop {
            let mut info = SP_DEVINFO_DATA { cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32, ..Default::default() };
            if SetupDiEnumDeviceInfo(set, i, &mut info).is_err() {
                break;
            }
            i += 1;
            let (mut status, mut problem) = (Default::default(), Default::default());
            if CM_Get_DevNode_Status(&mut status, &mut problem, info.DevInst, 0) != CR_SUCCESS || problem.0 != 0 {
                continue;
            }
            let mut ty = DEVPROPTYPE(0);
            let mut b = [0u8; 4];
            if SetupDiGetDevicePropertyW(set, &info, &batt, &mut ty, Some(&mut b), None, 0).is_err() || b[0] > 100 {
                continue;
            }
            let mut nb = [0u8; 512];
            let mut req = 0u32;
            if SetupDiGetDevicePropertyW(set, &info, &fname, &mut ty, Some(&mut nb), Some(&mut req), 0).is_err() {
                continue;
            }
            let w: Vec<u16> = nb[..(req as usize).min(512)].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&c| c != 0).collect();
            let name = String::from_utf16_lossy(&w).trim().to_string();
            if !name.is_empty() {
                out.push(BtDevice { name, percent: b[0] });
            }
        }
        let _ = SetupDiDestroyDeviceInfoList(set);
    }
    out
}

// ======================= config, weather, calendar =======================

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ExtrasConfig {
    pub calendar_url: String,
    pub city: String,
}

pub fn normalize_calendar_url(raw: &str) -> Result<String, String> {
    let t = raw.trim();
    let url = if t.len() >= 7 && t.is_char_boundary(7) && t[..7].eq_ignore_ascii_case("webcal:") { format!("https:{}", &t[7..]) } else { t.to_string() };
    if !url.is_empty() && !(url.len() >= 8 && url.is_char_boundary(8) && url[..8].eq_ignore_ascii_case("https://")) {
        return Err("Paste an https or webcal link to your calendar.".into());
    }
    Ok(url)
}
pub fn normalize_city(raw: &str) -> String {
    raw.trim().chars().take(80).collect()
}

pub fn config_get() -> ExtrasConfig {
    load_json(&data_dir().join("extras.json")).unwrap_or_default()
}
/// Update calendar URL and/or city; clears the matching cache.
pub fn config_set(calendar_url: Option<&str>, city: Option<&str>) -> Result<ExtrasConfig, String> {
    let mut c = config_get();
    if let Some(u) = calendar_url {
        c.calendar_url = normalize_calendar_url(u)?;
        *CAL_CACHE.lock().unwrap() = None;
    }
    if let Some(x) = city {
        c.city = normalize_city(x);
        *WEATHER_CACHE.lock().unwrap() = None;
    }
    save_json(&data_dir().join("extras.json"), &c).map_err(|e| e.to_string())?;
    Ok(c)
}

#[derive(Clone, Debug, Serialize)]
pub struct Weather {
    pub city: String,
    pub temp_c: f32,
    pub code: i32,
    pub text: String,
    pub icon: String,
}

pub fn weather_icon(code: i32, day: bool) -> &'static str {
    match code {
        0 if !day => "🌙",
        0 => "☀",
        1..=3 => "⛅",
        4..=48 => "🌫",
        49..=67 => "🌧",
        68..=77 => "❄",
        78..=82 => "🌦",
        _ => "⛈",
    }
}
pub fn weather_text(code: i32) -> &'static str {
    match code {
        0 => "Clear",
        1..=3 => "Partly cloudy",
        4..=48 => "Fog",
        49..=67 => "Rain",
        68..=77 => "Snow",
        78..=82 => "Showers",
        _ => "Thunderstorm",
    }
}

static WEATHER_CACHE: Mutex<Option<(String, u64, Weather)>> = Mutex::new(None);

fn get_json(url: &str, secs: u64) -> Result<serde_json::Value, String> {
    let mut r = nq_common::http().get(url).config().timeout_global(Some(std::time::Duration::from_secs(secs))).build().call().map_err(|e| e.to_string())?;
    if !r.status().is_success() {
        return Err(format!("Weather unavailable ({}).", r.status().as_u16()));
    }
    r.body_mut().read_json().map_err(|e| e.to_string())
}

fn url_encode(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

pub fn weather(city: &str) -> Result<Weather, String> {
    let city = normalize_city(city);
    if city.is_empty() {
        return Err("City not found.".into());
    }
    if let Some((c, at, w)) = &*WEATHER_CACHE.lock().unwrap() {
        if *c == city && now_ms().saturating_sub(*at) < 15 * 60_000 {
            return Ok(w.clone());
        }
    }
    let geo = get_json(&format!("https://geocoding-api.open-meteo.com/v1/search?count=1&language=en&name={}", url_encode(&city)), 8)?;
    let place = geo["results"].get(0).ok_or("City not found.")?;
    let (lat, lon) = (place["latitude"].as_f64().ok_or("City not found.")?, place["longitude"].as_f64().ok_or("City not found.")?);
    let data = get_json(&format!("https://api.open-meteo.com/v1/forecast?latitude={lat}&longitude={lon}&current=temperature_2m,weather_code,is_day"), 8)?;
    let cur = &data["current"];
    let code = cur["weather_code"].as_i64().ok_or("Weather unavailable.")? as i32;
    let w = Weather {
        city: place["name"].as_str().unwrap_or(&city).to_string(),
        temp_c: cur["temperature_2m"].as_f64().ok_or("Weather unavailable.")?.round() as f32,
        code,
        text: weather_text(code).into(),
        icon: weather_icon(code, cur["is_day"].as_i64() == Some(1)).into(),
    };
    *WEATHER_CACHE.lock().unwrap() = Some((city, now_ms(), w.clone()));
    Ok(w)
}

// ---- local time via Win32 (no chrono) ----

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    era * 146097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719468
}
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + (m <= 2) as i64, m, d)
}

/// UTC civil time to epoch ms.
pub fn utc_ms(y: i64, mo: i64, d: i64, h: i64, mi: i64, s: i64) -> u64 {
    ((days_from_civil(y, mo, d) * 86400 + h * 3600 + mi * 60 + s) * 1000).max(0) as u64
}

use windows::Win32::Foundation::SYSTEMTIME;
fn st_to_ms(t: &SYSTEMTIME) -> u64 {
    utc_ms(t.wYear as i64, t.wMonth as i64, t.wDay as i64, t.wHour as i64, t.wMinute as i64, t.wSecond as i64)
}

/// Local civil time (machine time zone) to epoch ms.
pub fn local_ms(y: i64, mo: i64, d: i64, h: i64, mi: i64, s: i64) -> u64 {
    use windows::Win32::System::Time::TzSpecificLocalTimeToSystemTime;
    let lt = SYSTEMTIME { wYear: y as u16, wMonth: mo as u16, wDay: d as u16, wHour: h as u16, wMinute: mi as u16, wSecond: s as u16, ..Default::default() };
    let mut ut = SYSTEMTIME::default();
    if unsafe { TzSpecificLocalTimeToSystemTime(None, &lt, &mut ut) }.is_ok() { st_to_ms(&ut) } else { utc_ms(y, mo, d, h, mi, s) }
}

/// Epoch ms to local (year, month, day, hour, minute, weekday 0=Sunday).
pub fn local_parts(ms: u64) -> (i64, i64, i64, i64, i64, i64) {
    use windows::Win32::System::Time::SystemTimeToTzSpecificLocalTime;
    let secs = (ms / 1000) as i64;
    let (y, m, d) = civil_from_days(secs.div_euclid(86400));
    let r = secs.rem_euclid(86400);
    let ut = SYSTEMTIME { wYear: y as u16, wMonth: m as u16, wDay: d as u16, wHour: (r / 3600) as u16, wMinute: (r % 3600 / 60) as u16, wSecond: (r % 60) as u16, ..Default::default() };
    let mut lt = SYSTEMTIME::default();
    if unsafe { SystemTimeToTzSpecificLocalTime(None, &ut, &mut lt) }.is_err() {
        lt = ut;
    }
    (lt.wYear as i64, lt.wMonth as i64, lt.wDay as i64, lt.wHour as i64, lt.wMinute as i64, lt.wDayOfWeek as i64)
}

// ---- ICS ----

#[derive(Clone, Debug, Default)]
pub struct IcsEvent {
    pub title: String,
    pub start: u64,
    pub end: Option<u64>,
    pub duration: i64,
    pub all_day: bool,
    pub rrule: Option<String>,
}

/// `YYYYMMDD[THHMMSS[Z]]`; without Z it is local time. None if it does not match.
pub fn ics_date(v: &str) -> Option<u64> {
    let b = v.as_bytes();
    let num = |a: usize, n: usize| -> Option<i64> { b.get(a..a + n).filter(|s| s.iter().all(u8::is_ascii_digit)).and_then(|s| std::str::from_utf8(s).ok()?.parse().ok()) };
    let (y, mo, d) = (num(0, 4)?, num(4, 2)?, num(6, 2)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) {
        return None;
    }
    let time = if b.get(8) == Some(&b'T') { num(9, 2).zip(num(11, 2)).zip(num(13, 2)).map(|((h, m), s)| (h, m, s)) } else { None };
    let (h, mi, s) = time.unwrap_or((0, 0, 0));
    Some(if time.is_some() && b.get(15) == Some(&b'Z') { utc_ms(y, mo, d, h, mi, s) } else { local_ms(y, mo, d, h, mi, s) })
}

fn ics_unescape(v: &str) -> String {
    let mut o = String::new();
    let mut it = v.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\\' && matches!(it.peek(), Some(',' | ';' | '\\')) {
            o.push(it.next().unwrap());
        } else {
            o.push(c);
        }
    }
    o.replace("\\n", " ").replace("\\N", " ").chars().take(120).collect()
}

pub fn parse_ics(text: &str) -> Vec<IcsEvent> {
    let unfolded = text.replace("\r\n ", "").replace("\r\n\t", "").replace("\n ", "").replace("\n\t", "");
    let mut events = Vec::new();
    let mut cur: Option<(IcsEvent, bool)> = None; // (event, has start)
    for line in unfolded.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)) {
        if line == "BEGIN:VEVENT" {
            cur = Some((IcsEvent::default(), false));
        } else if line == "END:VEVENT" {
            if let Some((e, true)) = cur.take() {
                events.push(e);
            }
            cur = None;
        } else if let (Some((e, has)), Some(colon)) = (cur.as_mut(), line.find(':')) {
            let (head, value) = (&line[..colon], &line[colon + 1..]);
            match head.split(';').next().unwrap_or("") {
                "SUMMARY" => e.title = ics_unescape(value),
                "DTSTART" => {
                    match ics_date(value) {
                        Some(s) => {
                            e.start = s;
                            *has = true;
                        }
                        None => *has = false,
                    }
                    e.all_day = head.match_indices("VALUE=DATE").any(|(i, m)| head.as_bytes().get(i + m.len()) != Some(&b'-')) || (value.len() == 8 && value.bytes().all(|c| c.is_ascii_digit()));
                }
                "DTEND" => e.end = ics_date(value),
                "RRULE" => e.rrule = Some(value.to_string()),
                _ => {}
            }
        }
    }
    for e in &mut events {
        e.duration = e.end.map_or(0, |end| (end as i64 - e.start as i64).max(0));
    }
    events.truncate(5000);
    events
}

fn rrule_param<'a>(r: &'a str, key: &str) -> Option<&'a str> {
    let i = r.find(key)? + key.len();
    let rest = &r[i..];
    Some(&rest[..rest.find(|c: char| !is_w(c)).unwrap_or(rest.len())])
}

/// Next occurrence (start) that is not over yet; non-repeating events return their start (even if past).
pub fn next_start(e: &IcsEvent, now: u64) -> Option<u64> {
    let Some(r) = &e.rrule else { return Some(e.start) };
    let day = match rrule_param(r, "FREQ=") {
        Some("DAILY") => 1,
        Some("WEEKLY") => 7,
        _ => return Some(e.start),
    };
    let end = match rrule_param(r, "UNTIL=") {
        Some(u) => ics_date(u)? as i64,
        None => i64::MAX,
    };
    let interval: i64 = rrule_param(r, "INTERVAL=").and_then(|s| s.parse().ok()).unwrap_or(1);
    let step = day * 86_400_000 * interval;
    if step <= 0 {
        return None;
    }
    if e.start as i64 + e.duration > now as i64 {
        return Some(e.start);
    }
    let diff = now as i64 - e.duration - e.start as i64;
    let next = e.start as i64 + (diff + step - 1).div_euclid(step) * step;
    (next <= end).then_some(next as u64)
}

#[derive(Clone, Debug, Serialize)]
pub struct CalEvent {
    pub title: String,
    pub start_ms: u64,
    pub end_ms: u64,
    pub all_day: bool,
}

fn next_of(events: &[IcsEvent], now: u64) -> Option<CalEvent> {
    events
        .iter()
        .filter_map(|e| next_start(e, now).filter(|s| *s as i64 + e.duration > now as i64).map(|s| (s, e)))
        .min_by_key(|(s, _)| *s)
        .map(|(s, e)| CalEvent { title: e.title.clone(), start_ms: s, end_ms: s + e.duration as u64, all_day: e.all_day })
}

pub fn parse_ics_next(ics: &str, now_ms: u64) -> Option<CalEvent> {
    next_of(&parse_ics(ics), now_ms)
}

static CAL_CACHE: Mutex<Option<(String, u64, Vec<IcsEvent>)>> = Mutex::new(None);

pub fn calendar_next(ics_url: &str) -> Result<Option<CalEvent>, String> {
    let url = normalize_calendar_url(ics_url)?;
    if url.is_empty() {
        return Ok(None);
    }
    if let Some((u, at, ev)) = &*CAL_CACHE.lock().unwrap() {
        if *u == url && now_ms().saturating_sub(*at) < 10 * 60_000 {
            return Ok(next_of(ev, now_ms()));
        }
    }
    let mut r = nq_common::http().get(&url).config().timeout_global(Some(std::time::Duration::from_secs(10))).build().call().map_err(|e| e.to_string())?;
    if !r.status().is_success() {
        return Err(format!("Calendar unreachable ({}).", r.status().as_u16()));
    }
    let events = parse_ics(&r.body_mut().read_to_string().map_err(|e| e.to_string())?);
    let next = next_of(&events, now_ms());
    *CAL_CACHE.lock().unwrap() = Some((url, now_ms(), events));
    Ok(next)
}

/// "today" (all-day) | "now" | "in N min" | "HH:MM".
pub fn when_text(all_day: bool, mins: i64, start_ms: u64) -> String {
    if all_day {
        "today".into()
    } else if mins <= 0 {
        "now".into()
    } else if mins < 60 {
        format!("in {mins} min")
    } else {
        let (_, _, _, h, m, _) = local_parts(start_ms);
        format!("{h:02}:{m:02}")
    }
}

/// "Standup · 14:30", "Tomorrow 09:00 · Dentist", "Mon 09:00 · Trip" (all-day: "Birthday · today", "Tomorrow · Birthday").
pub fn event_label(ev: &CalEvent, now_ms: u64) -> String {
    let title = if ev.title.is_empty() { "Appointment" } else { &ev.title };
    let (sy, sm, sd, h, mi, wd) = local_parts(ev.start_ms);
    let (ny, nm, nd, ..) = local_parts(now_ms);
    let diff = days_from_civil(sy, sm, sd) - days_from_civil(ny, nm, nd);
    let day = match diff {
        d if d <= 0 => None,
        1 => Some("Tomorrow"),
        _ => Some(["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"][wd as usize % 7]),
    };
    match (day, ev.all_day) {
        (None, true) => format!("{title} · today"),
        (None, false) => format!("{title} · {}", when_text(false, (ev.start_ms as i64 - now_ms as i64 + 30_000).div_euclid(60_000), ev.start_ms)),
        (Some(d), true) => format!("{d} · {title}"),
        (Some(d), false) => format!("{d} {h:02}:{mi:02} · {title}"),
    }
}

#[cfg(test)]
mod tests;
