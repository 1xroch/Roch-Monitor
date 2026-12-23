//! The window half.
//!
//! * [`app`] — the eframe App: header, the sensor list, graphs, footer, sources window
//! * [`rows`] — the list's rows, flattened with folding and search; toolkit-free and tested
//! * [`graph`] — the graph panel
//! * [`settings_window`] — the Settings window: colours, font, sizes, layout, window, sensors
//! * [`appearance`] — the appearance choices and Roch GPU's colour presets
//! * [`theme`] — the palette, fonts and sizes built from those choices
//! * [`fonts`] — the fonts installed on the machine
//! * [`settings`] — what the window remembers
//! * [`tray`] — the notification-area icon and HWiNFO-style value icons
//! * [`startup`] — Start with Windows, as a logon task
//! * [`native`] — title bars, opacity and Explorer

mod app;
mod appearance;
mod fonts;
mod graph;
mod native;
mod rows;
mod settings;
mod settings_window;
mod startup;
mod theme;
mod tray;

use std::sync::Arc;

use eframe::egui;

#[cfg(not(windows))]
const ICON_PNG: &[u8] = include_bytes!("../../../../assets/icon.png");
#[cfg(windows)]
pub(crate) const ICO: &[u8] = include_bytes!("../../../../assets/RochMonitor.ico");

/// Decode a PNG to (rgba, width, height) directly via `png` (avoiding pulling in the full `image` crate).
fn png_rgba(bytes: &[u8]) -> Option<(Vec<u8>, u32, u32)> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0u8; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    let pixels = &buf[..info.buffer_size()];
    let rgba = match info.color_type {
        png::ColorType::Rgba => pixels.to_vec(),
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for &[r, g, b] in pixels.as_chunks::<3>().0 {
                out.extend_from_slice(&[r, g, b, 255]);
            }
            out
        }
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for &[g, a] in pixels.as_chunks::<2>().0 {
                out.extend_from_slice(&[g, g, g, a]);
            }
            out
        }
        png::ColorType::Grayscale => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for &g in pixels {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
        png::ColorType::Indexed => return None,
    };
    Some((rgba, info.width, info.height))
}

/// The frame of an .ico closest to `size` px, decoded (Roch GPU's `ico_frame_rgba`). Only
/// PNG-compressed frames are read, which is how the shipped icon stores every frame.
#[cfg(windows)]
pub(crate) fn ico_frame_rgba(ico: &[u8], size: u32) -> Option<(Vec<u8>, u32, u32)> {
    let u16_at = |o: usize| ico.get(o..o + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    let u32_at = |o: usize| ico.get(o..o + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    if u16_at(2)? != 1 {
        return None;
    }
    let count = u16_at(4)? as usize;
    let mut best: Option<(u32, usize, usize)> = None;
    for i in 0..count {
        let e = 6 + i * 16;
        let w = match *ico.get(e)? {
            0 => 256,
            w => w as u32,
        };
        let len = u32_at(e + 8)? as usize;
        let off = u32_at(e + 12)? as usize;
        let diff = w.abs_diff(size);
        if best.is_none_or(|(d, _, _)| diff < d) {
            best = Some((diff, off, len));
        }
    }
    let (_, off, len) = best?;
    let data = ico.get(off..off.checked_add(len)?)?;
    if !data.starts_with(b"\x89PNG") {
        return None;
    }
    png_rgba(data)
}

fn window_icon() -> Arc<egui::IconData> {
    #[cfg(windows)]
    let decoded = ico_frame_rgba(ICO, 48);
    #[cfg(not(windows))]
    let decoded = png_rgba(ICON_PNG);
    Arc::new(decoded.map_or_else(egui::IconData::default, |(rgba, width, height)| egui::IconData {
        rgba,
        width,
        height,
    }))
}

pub fn run(args: &[String]) -> i32 {
    let settings = settings::Settings::load();
    let sys = roch_sensors::system::SystemInfo::detect();
    let options = crate::cli::options(args);
    // `--settings` opens the Settings window with the window; `--settings colours` at that page.
    let open_settings = args
        .iter()
        .position(|a| a == "--settings")
        .map(|i| args.get(i + 1).and_then(|name| settings_window::Page::from_name(name)));
    // `--minimized`: start in the tray, which is how Start with Windows launches it.
    let minimized = cfg!(windows) && args.iter().any(|a| a == "--minimized") && open_settings.is_none();
    let size = settings.window_size.unwrap_or([1060.0, 920.0]);
    // Start sensor threads, font disk reads and driver probes BEFORE eframe creates the
    // Win32/OpenGL window so they overlap with GL context creation.
    let preboot = app::PreBoot::start(&sys, &settings, options);
    let icon = window_icon();
    let native = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Roch Monitor")
            .with_app_id("RochMonitor")
            .with_decorations(!cfg!(target_os = "linux"))
            .with_inner_size([size[0].max(780.0), size[1].max(480.0)])
            .with_min_inner_size([780.0, 480.0])
            .with_visible(!minimized)
            .with_icon(icon.clone())
            .with_window_level(if settings.appearance.always_on_top {
                egui::WindowLevel::AlwaysOnTop
            } else {
                egui::WindowLevel::Normal
            }),
        renderer: eframe::Renderer::Glow,
        centered: true,
        persist_window: false,
        ..Default::default()
    };
    let result = eframe::run_native(
        "Roch Monitor",
        native,
        Box::new(move |cc| {
            // The first frame draws with these; the app re-applies only when Settings changes them.
            let mut preboot = preboot;
            preboot.wait_fonts();
            let a = &settings.appearance;
            let sys_dark = appearance::system_dark();
            let dark = a.theme.is_dark(sys_dark);
            theme::install_fonts(&cc.egui_ctx, &a.font_family);
            theme::apply(&cc.egui_ctx, a, dark);
            cc.egui_ctx.set_zoom_factor(a.ui_scale);
            if let Some(at) = settings.window_position.filter(|_| settings.remember_position) {
                native::place_window(at);
            }
            let mut app = app::MonitorApp::from_preboot(&cc.egui_ctx, sys, settings, options, preboot, dark, sys_dark);
            app.set_icon(icon);
            if let Some(page) = open_settings {
                app.open_settings(&cc.egui_ctx, page);
            }
            if minimized {
                app.start_in_tray();
            }
            Ok(Box::new(app))
        }),
    );
    match result {
        Ok(()) => 0,
        Err(e) => {
            message_box(&format!("Roch Monitor could not open its window:\n\n{e}"));
            1
        }
    }
}

#[cfg(windows)]
fn message_box(text: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
    let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
    let (t, c) = (wide(text), wide("Roch Monitor"));
    // SAFETY: both strings are NUL-terminated and outlive the call.
    unsafe {
        MessageBoxW(std::ptr::null_mut(), t.as_ptr(), c.as_ptr(), MB_OK | MB_ICONERROR);
    }
}

#[cfg(not(windows))]
fn message_box(text: &str) {
    eprintln!("{text}");
}
