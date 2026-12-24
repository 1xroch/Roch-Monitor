//! The few things the window asks of Windows directly: title bars that follow the theme, window
//! opacity (Roch GPU's `apply_opacity`), and showing a file in Explorer. Only this process's own
//! windows are touched, found by their titles on the UI thread.

use std::path::Path;

pub fn drag_title(ui: &mut eframe::egui::Ui, title: eframe::egui::RichText) -> eframe::egui::Response {
    use eframe::egui::{Label, PointerButton, Sense, ViewportCommand};
    let label = Label::new(title).truncate();
    if cfg!(target_os = "linux") {
        let response = ui.add(label.sense(Sense::drag()));
        if response.drag_started_by(PointerButton::Primary) {
            ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
        }
        response
    } else {
        ui.add(label)
    }
}

/// This thread's top-level windows whose title starts with `prefix`.
#[cfg(windows)]
fn own_windows(prefix: &str) -> Vec<windows_sys::Win32::Foundation::HWND> {
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::WindowsAndMessaging::{EnumThreadWindows, GetWindowTextW};

    struct Search<'a> {
        prefix: &'a str,
        found: Vec<HWND>,
    }

    unsafe extern "system" fn visit(hwnd: HWND, lparam: LPARAM) -> i32 {
        // SAFETY: lparam is the caller's Search, alive for the whole enumeration.
        let search = unsafe { &mut *(lparam as *mut Search) };
        let mut title = [0u16; 96];
        // SAFETY: bounded read of a window title into our buffer.
        let n = unsafe { GetWindowTextW(hwnd, title.as_mut_ptr(), title.len() as i32) };
        if n > 0 && String::from_utf16_lossy(&title[..n as usize]).starts_with(search.prefix) {
            search.found.push(hwnd);
        }
        1
    }

    let mut search = Search { prefix, found: Vec::new() };
    // SAFETY: the callback only writes through the pointer we pass, which outlives the call.
    unsafe {
        EnumThreadWindows(GetCurrentThreadId(), Some(visit), &mut search as *mut Search as LPARAM);
    }
    search.found
}

/// Switch every Roch Monitor window's title bar to the dark or light frame. Returns how many windows
/// were set, so the caller can try again once a window it expects has opened.
#[cfg(windows)]
pub fn set_title_bars_dark(dark: bool) -> usize {
    use windows_sys::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
    let windows = own_windows("Roch Monitor");
    let value: i32 = dark as i32;
    for hwnd in &windows {
        // SAFETY: a documented attribute with a BOOL-sized value, on our own window.
        unsafe {
            DwmSetWindowAttribute(*hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE as u32, (&value as *const i32).cast(), 4);
        }
    }
    windows.len()
}

#[cfg(not(windows))]
pub fn set_title_bars_dark(_dark: bool) -> usize {
    1
}

/// Make the main window translucent (Roch GPU's `apply_opacity`). Fully opaque takes the layered
/// style off again rather than leaving a layered window at 255.
#[cfg(windows)]
pub fn apply_opacity(opacity: f32) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GetWindowLongPtrW, LWA_ALPHA, SetLayeredWindowAttributes, SetWindowLongPtrW, WS_EX_LAYERED,
    };
    // The exact title: the Settings window stays opaque so its controls stay readable.
    let Some(&window) = own_windows("Roch Monitor").iter().find(|&&h| title_of(h) == "Roch Monitor") else {
        return false;
    };
    let alpha = (opacity.clamp(0.3, 1.0) * 255.0).round() as u8;
    // SAFETY: style and alpha changes on a window owned by this process.
    unsafe {
        let style = GetWindowLongPtrW(window, GWL_EXSTYLE);
        let layered = style & WS_EX_LAYERED as isize != 0;
        if alpha == 255 {
            if layered {
                SetWindowLongPtrW(window, GWL_EXSTYLE, style & !(WS_EX_LAYERED as isize));
            }
            return true;
        }
        if !layered {
            SetWindowLongPtrW(window, GWL_EXSTYLE, style | WS_EX_LAYERED as isize);
        }
        SetLayeredWindowAttributes(window, 0, alpha, LWA_ALPHA);
    }
    true
}

#[cfg(windows)]
fn title_of(hwnd: windows_sys::Win32::Foundation::HWND) -> String {
    use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowTextW;
    let mut title = [0u16; 96];
    // SAFETY: bounded read into our buffer.
    let n = unsafe { GetWindowTextW(hwnd, title.as_mut_ptr(), title.len() as i32) };
    String::from_utf16_lossy(&title[..n.max(0) as usize])
}

#[cfg(not(windows))]
pub fn apply_opacity(_opacity: f32) -> bool {
    true
}

/// The main window's top-left corner in screen pixels, while it is an ordinary visible window: a
/// minimised or maximised one is not where the user put it.
#[cfg(windows)]
pub fn window_position() -> Option<(i32, i32)> {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsIconic, IsWindowVisible, IsZoomed};
    let window = own_windows("Roch Monitor").into_iter().find(|&h| title_of(h) == "Roch Monitor")?;
    let mut rect = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    // SAFETY: queries on a window owned by this process, into our own RECT.
    unsafe {
        if IsWindowVisible(window) == 0 || IsIconic(window) != 0 || IsZoomed(window) != 0 {
            return None;
        }
        (GetWindowRect(window, &mut rect) != 0).then_some((rect.left, rect.top))
    }
}

#[cfg(not(windows))]
pub fn window_position() -> Option<(i32, i32)> {
    None
}

/// Whether a window with its corner at `at`, in screen pixels, would have its title bar on a
/// monitor. A position saved on one since unplugged must not open it out of reach.
#[cfg(windows)]
fn on_screen(at: (i32, i32)) -> bool {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONULL, MonitorFromPoint};
    let probe = POINT { x: at.0.saturating_add(40), y: at.1.saturating_add(10) };
    // SAFETY: a pure query.
    !unsafe { MonitorFromPoint(probe, MONITOR_DEFAULTTONULL) }.is_null()
}

/// Put the main window back at a saved corner, before it is first shown. In screen pixels, on the
/// window itself: a position given in points is scaled by whichever monitor the window happens to be
/// created on, which is not always the one it belongs on.
#[cfg(windows)]
pub fn place_window(at: (i32, i32)) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos};
    if !on_screen(at) {
        return;
    }
    if let Some(window) = own_windows("Roch Monitor").into_iter().find(|&h| title_of(h) == "Roch Monitor") {
        // SAFETY: moves a window owned by this process.
        unsafe {
            SetWindowPos(window, std::ptr::null_mut(), at.0, at.1, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }
}

#[cfg(not(windows))]
pub fn place_window(_at: (i32, i32)) {}

/// Ask Windows to trim cold startup pages out of this process's working set once the window has
/// settled or hidden to the tray. Zero impact on live polling or responsiveness.
#[cfg(windows)]
pub fn trim_working_set() {
    use windows_sys::Win32::System::ProcessStatus::K32EmptyWorkingSet;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: safe hint on our own current process pseudo-handle.
    unsafe {
        K32EmptyWorkingSet(GetCurrentProcess());
    }
}

#[cfg(not(windows))]
pub fn trim_working_set() {}

/// Open Explorer with the file selected (or the folder, for a folder).
#[cfg(windows)]
pub fn reveal(path: &Path) {
    let arg = if path.is_dir() { path.display().to_string() } else { format!("/select,{}", path.display()) };
    let _ = std::process::Command::new("explorer.exe").arg(arg).spawn();
}

#[cfg(not(windows))]
pub fn reveal(path: &Path) {
    let folder = if path.is_dir() {
        path
    } else {
        path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."))
    };
    if let Ok(mut opener) = std::process::Command::new("xdg-open").arg(folder).spawn() {
        // Waited for, or it stays in the process list as a zombie until this window closes.
        std::thread::spawn(move || opener.wait());
    }
}

/// Whether winit opens its windows on Wayland, by the variables it goes by.
#[cfg(not(windows))]
pub fn on_wayland() -> bool {
    ["WAYLAND_DISPLAY", "WAYLAND_SOCKET"].iter().any(|v| std::env::var_os(v).is_some_and(|v| !v.is_empty()))
}

#[cfg(all(test, windows))]
mod tests {
    use super::on_screen;

    #[test]
    fn a_position_on_no_monitor_is_not_restored() {
        assert!(!on_screen((-200_000, -200_000)));
        assert!(!on_screen((i32::MAX, i32::MAX)));
    }
}
