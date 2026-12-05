//! Windows bits: parent pid, "which window runs this process", bring it to the front, random token bytes.
use std::time::Duration;
use windows::core::BOOL;
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM};
use windows::Win32::Security::Cryptography::{BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG};
use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS};
use windows::Win32::UI::Input::KeyboardAndMouse::{keybd_event, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, VK_MENU};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, EnumWindows, GetForegroundWindow, GetWindow, GetWindowThreadProcessId, IsIconic, IsWindowVisible, SetForegroundWindow,
    ShowWindow, GW_OWNER, SW_MINIMIZE, SW_RESTORE,
};

pub(crate) fn parent_pid(pid: u32) -> Option<u32> {
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut found = None;
        let mut ok = Process32FirstW(snap, &mut e).is_ok();
        while ok {
            if e.th32ProcessID == pid {
                found = Some(e.th32ParentProcessID);
                break;
            }
            ok = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
        found.filter(|p| *p != 0)
    }
}

/// The .NET `MainWindowHandle` rule: a visible, unowned top-level window of this process.
fn main_window(pid: u32) -> Option<HWND> {
    struct Find {
        pid: u32,
        hwnd: Option<HWND>,
    }
    unsafe extern "system" fn each(h: HWND, l: LPARAM) -> BOOL {
        let f = unsafe { &mut *(l.0 as *mut Find) };
        let mut p = 0u32;
        unsafe { GetWindowThreadProcessId(h, Some(&mut p)) };
        if p == f.pid && unsafe { IsWindowVisible(h) }.as_bool() && unsafe { GetWindow(h, GW_OWNER) }.is_err() {
            f.hwnd = Some(h);
            return false.into();
        }
        true.into()
    }
    let mut f = Find { pid, hwnd: None };
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut f as *mut Find as isize));
    }
    f.hwnd
}

/// Walk up from a (short-lived helper) process to the first parent that has a window: the terminal or VS Code.
fn window_of(pid: u32) -> Option<(u32, HWND)> {
    let mut p = pid;
    for _ in 0..12 {
        if let Some(h) = main_window(p) {
            return Some((p, h));
        }
        p = parent_pid(p)?;
    }
    None
}

pub(crate) fn window_pid_of(pid: u32) -> Option<u32> {
    window_of(pid).map(|(p, _)| p)
}

pub(crate) enum Focus {
    Front,
    Blocked,
    Missing,
}

/// Windows blocks background apps from stealing focus. A quick Alt tap unlocks that; if it still fails,
/// minimise + restore (that always activates). Success = it really is in front.
pub(crate) fn focus_window_of(pid: u32) -> Focus {
    let Some((_, h)) = window_of(pid) else { return Focus::Missing };
    let nap = |ms| std::thread::sleep(Duration::from_millis(ms));
    unsafe {
        if IsIconic(h).as_bool() {
            let _ = ShowWindow(h, SW_RESTORE);
        }
        keybd_event(VK_MENU.0 as u8, 0, KEYBD_EVENT_FLAGS(0), 0);
        keybd_event(VK_MENU.0 as u8, 0, KEYEVENTF_KEYUP, 0);
        let _ = SetForegroundWindow(h);
        let _ = BringWindowToTop(h);
        nap(120);
        if GetForegroundWindow() != h {
            let _ = ShowWindow(h, SW_MINIMIZE);
            nap(60);
            let _ = ShowWindow(h, SW_RESTORE);
            let _ = SetForegroundWindow(h);
            nap(120);
        }
        if GetForegroundWindow() == h {
            Focus::Front
        } else {
            Focus::Blocked
        }
    }
}

pub(crate) fn random_hex(n: usize) -> String {
    let mut b = vec![0u8; n];
    if unsafe { BCryptGenRandom(None, &mut b, BCRYPT_USE_SYSTEM_PREFERRED_RNG) }.is_err() {
        // Practically never happens; RandomState is seeded from the OS RNG too.
        use std::hash::{BuildHasher, Hasher};
        for chunk in b.chunks_mut(8) {
            let x = std::collections::hash_map::RandomState::new().build_hasher().finish().to_le_bytes();
            chunk.copy_from_slice(&x[..chunk.len()]);
        }
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn parent_and_random() {
        assert!(super::parent_pid(std::process::id()).is_some());
        let a = super::random_hex(24);
        assert_eq!(a.len(), 48);
        assert_ne!(a, super::random_hex(24));
    }
}
