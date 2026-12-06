//! Win32 glue: island window styles + click-through region, a hidden message window
//! (global hotkeys, tray icon + menu, clipboard listener, single-instance wake-up),
//! balloon notifications, start-with-Windows, and a generated icon.
use std::cell::RefCell;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::DataExchange::{AddClipboardFormatListener, COPYDATASTRUCT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// HWND of a Slint window (winit backend).
pub fn hwnd_of(window: &slint::Window) -> Option<HWND> {
    use slint::winit_030::WinitWindowAccessor;
    use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    window.with_winit_window(|w| match w.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(HWND(h.hwnd.get() as _)),
        _ => None,
    })?
}

/// Island: tool window (no taskbar / Alt-Tab), topmost, top-centre of the primary monitor.
pub fn setup_island(hwnd: HWND, width_px: i32) {
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, (ex | WS_EX_TOOLWINDOW.0 as isize) & !(WS_EX_APPWINDOW.0 as isize));
        place_island(hwnd, width_px);
    }
}

pub fn place_island(hwnd: HWND, width_px: i32) {
    unsafe {
        let sw = GetSystemMetrics(SM_CXSCREEN);
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), (sw - width_px) / 2, 0, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
    }
}

pub fn bring_top(hwnd: HWND) {
    unsafe {
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
    }
}

/// Click-through: only these rounded rects (window px) receive the mouse; everything else falls through.
pub fn set_region(hwnd: HWND, rects: &[(i32, i32, i32, i32, i32)]) {
    unsafe {
        let rgn = CreateRectRgn(0, 0, 0, 0);
        for &(x, y, w, h, r) in rects {
            let part = if r > 0 { CreateRoundRectRgn(x, y - r, x + w + 1, y + h + 1, r * 2, r * 2) } else { CreateRectRgn(x, y, x + w, y + h) };
            CombineRgn(Some(rgn), Some(rgn), Some(part), RGN_OR);
            let _ = DeleteObject(part.into());
        }
        // the system owns the region after this call
        SetWindowRgn(hwnd, Some(rgn), true);
    }
}

pub fn cursor() -> (i32, i32) {
    let mut p = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut p);
    }
    (p.x, p.y)
}

pub fn window_origin(hwnd: HWND) -> (i32, i32) {
    let mut r = RECT::default();
    unsafe {
        let _ = GetWindowRect(hwnd, &mut r);
    }
    (r.left, r.top)
}

pub fn focus(hwnd: HWND) {
    unsafe {
        let _ = SetForegroundWindow(hwnd);
    }
}

pub fn is_foreground(hwnd: HWND) -> bool {
    unsafe { GetForegroundWindow() == hwnd }
}

// ---------------- message window ----------------

pub const TRAY_MSG: u32 = WM_APP + 1;

#[derive(Debug, Clone)]
pub enum Event {
    Hotkey(i32),
    TrayClick,
    TrayMenu(u32),
    Clipboard,
    Wake(String),
    /// The user unlocked Windows (or signed back in to this session).
    Unlock,
}

thread_local! {
    static HANDLER: RefCell<Option<Box<dyn Fn(Event)>>> = RefCell::new(None);
    static MSG_HWND: RefCell<HWND> = RefCell::new(HWND::default());
}

fn emit(e: Event) {
    HANDLER.with(|h| {
        if let Some(f) = h.borrow().as_ref() {
            f(e)
        }
    });
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_HOTKEY => emit(Event::Hotkey(wp.0 as i32)),
        WM_CLIPBOARDUPDATE => emit(Event::Clipboard),
        // WM_WTSSESSION_CHANGE: WTS_SESSION_LOGON (5) / WTS_SESSION_UNLOCK (8)
        0x02B1 if matches!(wp.0, 5 | 8) => emit(Event::Unlock),
        WM_COMMAND => emit(Event::TrayMenu((wp.0 & 0xffff) as u32)),
        WM_COPYDATA => {
            let cds = &*(lp.0 as *const COPYDATASTRUCT);
            let bytes = std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize);
            emit(Event::Wake(String::from_utf8_lossy(bytes).into_owned()));
            return LRESULT(1);
        }
        TRAY_MSG => match (lp.0 & 0xffff) as u32 {
            WM_LBUTTONUP => emit(Event::TrayClick),
            WM_RBUTTONUP | WM_CONTEXTMENU => emit(Event::TrayMenu(0)),
            _ => {}
        },
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

const CLASS: PCWSTR = w!("NotiqNativeMsg");

/// Create the hidden window that receives hotkeys, tray and clipboard messages (main thread).
pub fn create_message_window(handler: impl Fn(Event) + 'static) -> HWND {
    HANDLER.with(|h| *h.borrow_mut() = Some(Box::new(handler)));
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: hinst.into(), lpszClassName: CLASS, ..Default::default() };
        RegisterClassW(&wc);
        // a real (hidden) top-level window rather than HWND_MESSAGE so FindWindow + tray menus work
        let hwnd = CreateWindowExW(WS_EX_TOOLWINDOW, CLASS, w!("Notiq"), WS_POPUP, 0, 0, 0, 0, None, None, Some(hinst.into()), None).unwrap_or_default();
        let _ = AddClipboardFormatListener(hwnd);
        let _ = windows::Win32::System::RemoteDesktop::WTSRegisterSessionNotification(hwnd, windows::Win32::System::RemoteDesktop::NOTIFY_FOR_THIS_SESSION);
        MSG_HWND.with(|m| *m.borrow_mut() = hwnd);
        hwnd
    }
}

/// Ctrl+Alt+T (id 100) and Ctrl+Alt+1..6 (ids 1..6).
pub fn register_hotkeys(hwnd: HWND) {
    unsafe {
        let mods = MOD_CONTROL | MOD_ALT | MOD_NOREPEAT;
        let _ = RegisterHotKey(Some(hwnd), 100, mods, 'T' as u32);
        for i in 1..=6 {
            let _ = RegisterHotKey(Some(hwnd), i, mods, '0' as u32 + i as u32);
        }
    }
}

/// Single instance: returns false (after waking the running copy) if Notiq already runs.
pub fn single_instance(args: &str) -> bool {
    unsafe {
        let _m = CreateMutexW(None, false, w!("Local\\NotiqNative.SingleInstance"));
        if GetLastError() == ERROR_ALREADY_EXISTS {
            if let Ok(other) = FindWindowW(CLASS, None) {
                let cds = COPYDATASTRUCT { dwData: 1, cbData: args.len() as u32, lpData: args.as_ptr() as *mut _ };
                SendMessageW(other, WM_COPYDATA, Some(WPARAM(0)), Some(LPARAM(&cds as *const _ as isize)));
            }
            return false;
        }
        std::mem::forget(_m); // hold the mutex for the life of the process
        true
    }
}

// ---------------- tray icon ----------------

fn tray_data(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW { cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32, hWnd: hwnd, uID: 1, ..Default::default() }
}

fn copy_str(dst: &mut [u16], s: &str) {
    for (d, c) in dst.iter_mut().zip(s.encode_utf16().chain(Some(0))) {
        *d = c;
    }
    if let Some(last) = dst.last_mut() {
        *last = 0;
    }
}

pub fn tray_add(hwnd: HWND, icon: HICON) {
    let mut d = tray_data(hwnd);
    d.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
    d.uCallbackMessage = TRAY_MSG;
    d.hIcon = icon;
    copy_str(&mut d.szTip, "Notiq");
    unsafe {
        let _ = Shell_NotifyIconW(NIM_ADD, &d);
    }
}

pub fn tray_remove(hwnd: HWND) {
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &tray_data(hwnd));
    }
}

/// Windows notification (shown as a toast on Windows 10/11), from the tray icon.
pub fn notify(hwnd: HWND, title: &str, body: &str) {
    let mut d = tray_data(hwnd);
    d.uFlags = NIF_INFO;
    d.dwInfoFlags = NIIF_USER | NIIF_NOSOUND | NIIF_LARGE_ICON;
    copy_str(&mut d.szInfoTitle, title);
    copy_str(&mut d.szInfo, body);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &d);
    }
}

/// Pop up a menu at the cursor; returns the chosen id (0 = none). Items: (id, label, checked); id 0 = separator.
pub fn popup_menu(hwnd: HWND, items: &[(u32, &str, bool)]) -> u32 {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return 0 };
        for &(id, label, checked) in items {
            if id == 0 {
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
            } else {
                let text = wide(label);
                let flags = if checked { MF_STRING | MF_CHECKED } else { MF_STRING };
                let _ = AppendMenuW(menu, flags, id as usize, PCWSTR(text.as_ptr()));
            }
        }
        let (x, y) = cursor();
        let _ = SetForegroundWindow(hwnd);
        let id = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, x, y, None, hwnd, None);
        let _ = DestroyMenu(menu);
        id.0 as u32
    }
}

// ---------------- icon from pixels ----------------

/// Build an HICON from premultiplied RGBA pixels (e.g. Nova rendered with tiny-skia).
pub fn icon_from_rgba(rgba: &[u8], w: u32, h: u32) -> HICON {
    unsafe {
        let mut bgra = Vec::with_capacity(rgba.len());
        for px in rgba.chunks_exact(4) {
            bgra.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
        }
        let color = CreateBitmap(w as i32, h as i32, 1, 32, Some(bgra.as_ptr() as _));
        let mask = CreateBitmap(w as i32, h as i32, 1, 1, None);
        let info = ICONINFO { fIcon: true.into(), hbmMask: mask, hbmColor: color, ..Default::default() };
        let icon = CreateIconIndirect(&info).unwrap_or_default();
        let _ = DeleteObject(color.into());
        let _ = DeleteObject(mask.into());
        icon
    }
}

pub fn set_window_icon(hwnd: HWND, icon: HICON) {
    unsafe {
        SendMessageW(hwnd, WM_SETICON, Some(WPARAM(ICON_BIG as usize)), Some(LPARAM(icon.0 as isize)));
        SendMessageW(hwnd, WM_SETICON, Some(WPARAM(ICON_SMALL as usize)), Some(LPARAM(icon.0 as isize)));
    }
}

// ---------------- start with Windows ----------------

const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");

pub fn autostart_get() -> bool {
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, RUN_KEY, None, KEY_READ, &mut key).is_err() {
            return false;
        }
        let ok = RegQueryValueExW(key, w!("Notiq"), None, None, None, None).is_ok();
        let _ = RegCloseKey(key);
        ok
    }
}

pub fn autostart_set(on: bool) {
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, RUN_KEY, None, KEY_WRITE, &mut key).is_err() {
            return;
        }
        if on {
            let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default();
            let val = wide(&format!("\"{exe}\""));
            let bytes = std::slice::from_raw_parts(val.as_ptr() as *const u8, val.len() * 2);
            let _ = RegSetValueExW(key, w!("Notiq"), None, REG_SZ, Some(bytes));
        } else {
            let _ = RegDeleteValueW(key, w!("Notiq"));
        }
        let _ = RegCloseKey(key);
    }
}

/// Start a fresh copy of ourselves (used by Restart), then the caller quits.
pub fn restart() {
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(exe).arg("--restarted").spawn();
    }
}




static FIRST_NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Looks the display name up once, on a worker: for domain accounts it can wait on a domain controller.
pub fn first_name_init() {
    std::thread::spawn(|| {
        use windows::Win32::Security::Authentication::Identity::{GetUserNameExW, NameDisplay};
        let mut buf = [0u16; 256];
        let mut len = buf.len() as u32;
        let ok = unsafe { GetUserNameExW(NameDisplay, Some(windows::core::PWSTR(buf.as_mut_ptr())), &mut len) };
        let display = if ok && len > 0 { String::from_utf16_lossy(&buf[..len as usize]) } else { String::new() };
        let name = first_of(&display);
        let _ = FIRST_NAME.set(if name.is_empty() { first_of(&std::env::var("USERNAME").unwrap_or_default()) } else { name });
    });
}

/// The user's first name for greetings: the Windows display name, else (or until it's looked up) the login name.
pub fn first_name() -> String {
    FIRST_NAME.get().cloned().unwrap_or_else(|| first_of(&std::env::var("USERNAME").unwrap_or_default()))
}

/// "Parth Betai", "Betai, Parth" (directory style), "Parth Betai, Jr." and "parth.betai" all give "Parth".
fn first_of(name: &str) -> String {
    const SUFFIXES: [&str; 11] = ["jr", "sr", "ii", "iii", "iv", "phd", "md", "esq", "mba", "dds", "cpa"];
    let word = |s: &str| s.split([' ', '.', '_', ',']).find(|w| !w.is_empty()).unwrap_or("").to_string();
    let first = match name.split_once(',') {
        // after the comma: the first name ("Last, First"), unless it's a suffix ("Jane Doe, PhD")
        Some((last, rest)) => {
            let w = word(rest);
            if w.is_empty() || SUFFIXES.contains(&w.to_lowercase().as_str()) { word(last) } else { w }
        }
        None => word(name),
    };
    let mut cs = first.chars();
    cs.next().map(|c| c.to_uppercase().chain(cs).collect()).unwrap_or_default()
}

/// Windows notifications switched on (Settings → System → Notifications)? Message popups need them.
pub fn toasts_enabled() -> bool {
    use windows::Win32::System::Registry::{RegGetValueW, RRF_RT_REG_DWORD};
    let mut v = 1u32;
    let mut len = 4u32;
    let r = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, w!("Software\\Microsoft\\Windows\\CurrentVersion\\PushNotifications"), w!("ToastEnabled"), RRF_RT_REG_DWORD, None, Some(&mut v as *mut u32 as *mut _), Some(&mut len))
    };
    r.is_err() || v != 0
}

/// Give unused memory back to Windows (pages come back on demand). Called when the island is idle.
pub fn trim_memory() {
    unsafe {
        let _ = windows::Win32::System::ProcessStatus::EmptyWorkingSet(windows::Win32::System::Threading::GetCurrentProcess());
    }
}

unsafe extern "system" fn overlay_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    DefWindowProcW(hwnd, msg, wp, lp)
}

/// A click-through, always-on-top picture at (x, y): Nova following the cursor while you carry it.
/// `rgba` is premultiplied. Creates the window on first use; pass the returned handle back next time.
pub fn overlay_show(hwnd: HWND, rgba: &[u8], w: i32, h: i32, x: i32, y: i32) -> HWND {
    use windows::Win32::Graphics::Gdi::*;
    unsafe {
        let hwnd = if hwnd.is_invalid() {
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            let wc = WNDCLASSW { lpfnWndProc: Some(overlay_proc), hInstance: hinst.into(), lpszClassName: w!("NotiqOverlay"), ..Default::default() };
            RegisterClassW(&wc); // fails harmlessly once registered
            let ex = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
            CreateWindowExW(ex, w!("NotiqOverlay"), w!(""), WS_POPUP, x, y, w, h, None, None, Some(hinst.into()), None).unwrap_or_default()
        } else {
            hwnd
        };
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..Default::default() },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        if let Ok(bmp) = CreateDIBSection(Some(mem), &bi, DIB_RGB_COLORS, &mut bits, None, 0) {
            let dst = std::slice::from_raw_parts_mut(bits as *mut u8, (w * h * 4) as usize);
            for (d, s) in dst.chunks_exact_mut(4).zip(rgba.chunks_exact(4)) {
                d.copy_from_slice(&[s[2], s[1], s[0], s[3]]);
            }
            let old = SelectObject(mem, bmp.into());
            let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
            let (pos, size, src) = (POINT { x, y }, SIZE { cx: w, cy: h }, POINT::default());
            let _ = UpdateLayeredWindow(hwnd, Some(screen), Some(&pos), Some(&size), Some(mem), Some(&src), COLORREF(0), Some(&blend), ULW_ALPHA);
            SelectObject(mem, old);
            let _ = DeleteObject(bmp.into());
        }
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        hwnd
    }
}

pub fn overlay_move(hwnd: HWND, x: i32, y: i32) {
    unsafe {
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE);
    }
}

pub fn overlay_close(hwnd: HWND) {
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn first_of_names() {
        let names = [("Parth Betai", "Parth"), ("Betai, Parth", "Parth"), ("parth.betai", "Parth"), ("Betai,", "Betai"), ("", ""),
            ("Parth Betai, Jr.", "Parth"), ("Jane Doe, PhD", "Jane"), ("Smith, John, Jr.", "John")];
        for (full, want) in names {
            assert_eq!(super::first_of(full), want, "{full}");
        }
    }
}
