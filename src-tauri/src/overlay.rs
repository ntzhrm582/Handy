use crate::caret::{self, Caret};
use crate::input;
use crate::notices::Notice;
use crate::settings;
use crate::settings::{OverlayPosition, OverlayStyle};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize};

use log::debug;

use tauri::WebviewWindowBuilder;

// Overlay window size (logical points), a little larger than the pill in
// `src/overlay/overlay.css`. On Windows it is also multiplied by the
// accessibility text scale (see windows_text_scale_factor), which WebView2
// applies as a zoom.
const OVERLAY_WIDTH: f64 = 266.0;
const OVERLAY_HEIGHT: f64 = 50.0;
/// Room for two lines of live text.
const LIVE_WIDTH: f64 = 600.0;
const LIVE_HEIGHT: f64 = 84.0;

/// Between the text cursor and the pill, which has 1 more inside the window.
const CARET_GAP: f64 = 6.0;
/// How often to look where the text cursor went.
const FOLLOW: Duration = Duration::from_millis(300);
/// Lookups without a text cursor before the pill goes back to the bottom of
/// the screen.
const LOST_AFTER: u32 = 4;

/// The recording being shown: bumped when one starts, and when its overlay
/// goes away.
static SESSION: AtomicU64 = AtomicU64::new(0);
/// The microphone is delivering audio.
static READY: AtomicBool = AtomicBool::new(false);
/// What the overlay should be showing.
static STATE: Mutex<&'static str> = Mutex::new("");
/// The text cursor to show the pill at; without one it's at the bottom.
static CARET: Mutex<Option<Caret>> = Mutex::new(None);

const NOTICE_STATE: &str = "notice";

/// How long a notice holds before the overlay fades it.
const NOTICE_HOLD: Duration = Duration::from_secs(4);

static LAST_MIC_LEVEL_EMIT: AtomicU64 = AtomicU64::new(0);
const EMIT_THROTTLE_MS: u64 = 33; // ~30 FPS

const OVERLAY_TOP_OFFSET: f64 = 4.0;

const OVERLAY_BOTTOM_OFFSET: f64 = 40.0;

/// Forces a window to be topmost using Win32 API (Windows only)
/// This is more reliable than Tauri's set_always_on_top which can be overridden
fn force_overlay_topmost(overlay_window: &tauri::webview::WebviewWindow) {
    use windows::Win32::UI::WindowsAndMessaging::{
        SetWindowPos, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW,
    };

    // Clone because run_on_main_thread takes 'static
    let overlay_clone = overlay_window.clone();

    // Make sure the Win32 call happens on the UI thread
    let _ = overlay_clone.clone().run_on_main_thread(move || {
        if let Ok(hwnd) = overlay_clone.hwnd() {
            unsafe {
                // Force Z-order: make this window topmost without changing size/pos or stealing focus
                let _ = SetWindowPos(
                    hwnd,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
            }
        }
    });
}

fn get_monitor_with_cursor(app_handle: &AppHandle) -> Option<tauri::Monitor> {
    if let Some(mouse_location) = input::get_cursor_position(app_handle) {
        if let Ok(monitors) = app_handle.available_monitors() {
            for monitor in monitors {
                // On Windows both the cursor (enigo -> GetCursorPos) and the
                // monitor bounds are physical pixels, so compare them directly.
                if is_mouse_within_monitor(mouse_location, monitor.position(), monitor.size()) {
                    return Some(monitor);
                }

                // macOS/Linux: enigo returns logical coords, so scale the bounds down.
            }
        }
    }

    app_handle.primary_monitor().ok().flatten()
}

fn is_mouse_within_monitor(
    mouse_pos: (i32, i32),
    monitor_pos: &PhysicalPosition<i32>,
    monitor_size: &PhysicalSize<u32>,
) -> bool {
    let (mouse_x, mouse_y) = mouse_pos;
    let PhysicalPosition {
        x: monitor_x,
        y: monitor_y,
    } = *monitor_pos;
    let PhysicalSize {
        width: monitor_width,
        height: monitor_height,
    } = *monitor_size;

    mouse_x >= monitor_x
        && mouse_x < (monitor_x + monitor_width as i32)
        && mouse_y >= monitor_y
        && mouse_y < (monitor_y + monitor_height as i32)
}

/// Returns overlay position in logical coordinates (points on macOS).
///
/// The Bottom anchor uses the macOS work area (visibleFrame) so the overlay
/// tracks the Dock — above it when shown, at the screen edge when hidden.
/// This relies on tauri 2.11's work_area.position.y fix (#14655), the same
/// bug that led PR #969 to abandon work_area for full monitor bounds. Top and
/// the other platforms keep full monitor bounds plus the fixed offsets
/// (work_area is unreliable on Wayland; Windows' offset clears the taskbar).
///
/// We must use LogicalPosition (not PhysicalPosition) because Tauri/tao
/// converts PhysicalPosition using the scale factor of the monitor the window
/// is *currently* on, which is wrong when moving cross-monitor. Windows uses
/// `place_windows_overlay` instead (no single logical space across mixed DPI).
fn calculate_overlay_position(
    app_handle: &AppHandle,
    width: f64,
    height: f64,
) -> Option<(f64, f64)> {
    let monitor = get_monitor_with_cursor(app_handle)?;
    let scale = monitor.scale_factor();
    let monitor_x = monitor.position().x as f64 / scale;
    let monitor_y = monitor.position().y as f64 / scale;
    let monitor_width = monitor.size().width as f64 / scale;

    let settings = settings::get_settings(app_handle);

    let x = monitor_x + (monitor_width - width) / 2.0;
    let y = match settings.overlay_position {
        OverlayPosition::Top => monitor_y + OVERLAY_TOP_OFFSET,
        OverlayPosition::Bottom => {
            // work_area.position shares monitor.position's global coordinate
            // space, so no monitor offset is added.
            let bottom = monitor_y + monitor.size().height as f64 / scale;

            bottom - height - OVERLAY_BOTTOM_OFFSET
        }
    };

    Some((x, y))
}

/// Windows accessibility text size (Settings > Accessibility > Text size), a
/// separate axis from display scaling that WebView2 applies as a document zoom.
fn windows_text_scale_factor() -> f64 {
    // Absent until the user moves the slider off 100%; stored as a percentage.
    winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
        .open_subkey(r"Software\Microsoft\Accessibility")
        .and_then(|key| key.get_value::<u32, _>("TextScaleFactor"))
        .map(|percent| (percent as f64 / 100.0).clamp(1.0, 2.25))
        .unwrap_or(1.0)
}

/// Overlay rectangle in the destination monitor's physical pixels, so nothing
/// is converted through the window's previous-monitor DPI.
fn windows_overlay_bounds(
    monitor_position: PhysicalPosition<i32>,
    monitor_size: PhysicalSize<u32>,
    scale: f64,
    text_scale: f64,
    logical_width: f64,
    logical_height: f64,
    overlay_position: OverlayPosition,
) -> (i32, i32, i32, i32) {
    // Grow the window with the text scale; offsets stay DPI-only since the
    // card sits flush against the window's screen-edge side.
    let content_scale = scale * text_scale;
    let width = (logical_width * content_scale).round().max(1.0) as i32;
    let height = (logical_height * content_scale).round().max(1.0) as i32;
    let x = (monitor_position.x as f64 + (monitor_size.width as f64 - width as f64) / 2.0).round()
        as i32;
    let y = match overlay_position {
        OverlayPosition::Top => {
            (monitor_position.y as f64 + OVERLAY_TOP_OFFSET * scale).round() as i32
        }
        OverlayPosition::Bottom => (monitor_position.y as f64 + monitor_size.height as f64
            - height as f64
            - OVERLAY_BOTTOM_OFFSET * scale)
            .round() as i32,
    };

    (x, y, width, height)
}

/// Which corner of its window the pill sits in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Anchor {
    above: bool,
    right: bool,
}

/// Overlay rectangle under the text cursor, or above it where there is no
/// room below, inside `area` (left, top, right, bottom). Physical pixels.
fn caret_overlay_bounds(
    caret: Caret,
    area: (i32, i32, i32, i32),
    (width, height): (i32, i32),
    gap: i32,
) -> ((i32, i32), Anchor) {
    let (left, top, right, bottom) = area;
    let above = caret.bottom + gap + height > bottom && caret.top - gap - height >= top;
    let y = if above {
        caret.top - gap - height
    } else {
        (caret.bottom + gap).min(bottom - height)
    };
    let past = caret.x + width > right;
    let x = if past { right - width } else { caret.x };
    ((x.max(left), y), Anchor { above, right: past })
}

fn monitor_at(app_handle: &AppHandle, point: (i32, i32)) -> Option<tauri::Monitor> {
    app_handle
        .available_monitors()
        .ok()?
        .into_iter()
        .find(|monitor| is_mouse_within_monitor(point, monitor.position(), monitor.size()))
}

/// Moves and sizes the overlay in one native SetWindowPos, bypassing tao's
/// current-DPI logical conversion that mislands cross-monitor moves.
fn place_windows_overlay(
    app_handle: &AppHandle,
    overlay_window: &tauri::webview::WebviewWindow,
    logical_width: f64,
    logical_height: f64,
) -> Result<(), String> {
    use windows::Win32::UI::WindowsAndMessaging::{SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER};

    let text_scale = windows_text_scale_factor();
    let caret = *CARET.lock().unwrap();
    let at_caret = caret.and_then(|caret| {
        let monitor = monitor_at(app_handle, (caret.x, caret.top))?;
        let scale = monitor.scale_factor();
        let area = monitor.work_area();
        let (left, top) = (area.position.x, area.position.y);
        let size = |logical: f64| (logical * scale * text_scale).round() as i32;
        let (width, height) = (size(logical_width), size(logical_height));
        let ((x, y), anchor) = caret_overlay_bounds(
            caret,
            (
                left,
                top,
                left + area.size.width as i32,
                top + area.size.height as i32,
            ),
            (width, height),
            (CARET_GAP * scale).round() as i32,
        );
        Some(((x, y, width, height), anchor))
    });
    // Over the user's text the window must not catch clicks.
    let _ = overlay_window.set_ignore_cursor_events(at_caret.is_some());
    let anchor = match at_caret {
        None => "bottom",
        Some((_, anchor)) => match (anchor.above, anchor.right) {
            (false, false) => "caret below left",
            (false, true) => "caret below right",
            (true, false) => "caret above left",
            (true, true) => "caret above right",
        },
    };
    let _ = overlay_window.emit("overlay-anchor", anchor);

    let (x, y, width, height) = match at_caret {
        Some((bounds, _)) => bounds,
        None => {
            let monitor = get_monitor_with_cursor(app_handle).ok_or_else(|| {
                "failed to determine the monitor containing the cursor".to_string()
            })?;
            windows_overlay_bounds(
                *monitor.position(),
                *monitor.size(),
                monitor.scale_factor(),
                text_scale,
                logical_width,
                logical_height,
                settings::get_settings(app_handle).overlay_position,
            )
        }
    };
    let hwnd = overlay_window
        .hwnd()
        .map_err(|error| format!("failed to get overlay window handle: {error}"))?;

    unsafe {
        SetWindowPos(
            hwnd,
            None,
            x,
            y,
            width,
            height,
            SWP_NOACTIVATE | SWP_NOZORDER,
        )
        .map_err(|error| format!("failed to set overlay bounds: {error}"))?;
    }

    Ok(())
}

/// Creates the recording overlay window and keeps it hidden by default
pub fn create_recording_overlay(app_handle: &AppHandle) {
    // On Linux (Wayland), monitor detection often fails, but we don't need exact coordinates
    // for Layer Shell as we use anchors. On other platforms, we require a monitor.
    {
        let position = calculate_overlay_position(app_handle, OVERLAY_WIDTH, OVERLAY_HEIGHT);
        if position.is_none() {
            debug!("Failed to determine overlay position, not creating overlay window");
            return;
        }
    }

    // On X11 the overlay must stay resizable. tao turns resizing off on the
    // first map, and GTK then sizes a non-resizable window to its content's
    // natural size, which WebKitWebView reports as 200px tall. The window
    // grew past the 50px its position was computed for, and the card, anchored
    // to the window's bottom edge, was drawn below the screen (#1950). The
    // window has no decorations, so this offers the user nothing new.
    let resizable = false;

    // Position starts unset — update_overlay_position() sets the correct
    // LogicalPosition before the overlay is shown.
    let mut builder = WebviewWindowBuilder::new(
        app_handle,
        "recording_overlay",
        tauri::WebviewUrl::App("src/overlay/index.html".into()),
    )
    .title("Recording")
    .resizable(resizable)
    .inner_size(OVERLAY_WIDTH, OVERLAY_HEIGHT)
    .shadow(false)
    .maximizable(false)
    .minimizable(false)
    .closable(false)
    .accept_first_mouse(true)
    .decorations(false)
    .always_on_top(true)
    .skip_taskbar(true)
    .transparent(true)
    .focusable(false)
    .focused(false)
    .visible(false);

    if let Some(data_dir) = crate::portable::data_dir() {
        builder = builder.data_directory(data_dir.join("webview"));
    }

    #[allow(unused_variables)]
    match builder.build() {
        Ok(window) => {
            debug!("Recording overlay window created successfully (hidden)");
        }
        Err(e) => {
            debug!("Failed to create recording overlay window: {}", e);
        }
    }
}

fn show_overlay_state(app_handle: &AppHandle, state: &str) {
    // Whether the overlay shows at all is governed by overlay_style; position
    // only chooses Top vs Bottom placement. Checked here (off the main thread)
    // so the common overlay-disabled case never pays for a main-thread hop.
    let settings = settings::get_settings(app_handle);
    if settings.overlay_style == OverlayStyle::None {
        return;
    }

    // The rest queries monitors and the cursor and mutates window geometry. On
    // Linux the monitor/cursor lookups hit GDK/Xlib on the process's shared X11
    // connection, which is only safe from the GTK main thread — running them on
    // a background thread corrupts the connection and hard-crashes the app
    // (issue #227). Hop to the main thread on every platform to keep the
    // geometry path uniform (a no-op cost on Windows, and it also keeps macOS's
    // NSScreen access main-thread-correct). run_on_main_thread runs the closure
    // inline when already on the main thread, so this never deadlocks.
    let handle = app_handle.clone();
    let state = state.to_string();
    let _ = app_handle.run_on_main_thread(move || show_overlay_state_on_main(&handle, &state));
}

fn overlay_size(state: &str) -> (f64, f64) {
    match state {
        "live" | "finishing" => (LIVE_WIDTH, LIVE_HEIGHT),
        _ => (OVERLAY_WIDTH, OVERLAY_HEIGHT),
    }
}

fn show_overlay_state_on_main(app_handle: &AppHandle, state: &str) {
    let (width, height) = overlay_size(state);
    if let Some(overlay_window) = app_handle.get_webview_window("recording_overlay") {
        // Invalidate any delayed hide still in flight from a previous session
        // (see `hide_recording_overlay`).
        OVERLAY_SHOW_GENERATION.fetch_add(1, Ordering::SeqCst);

        let shown_with_layer_shell = false;

        if !shown_with_layer_shell {
            let size_started = std::time::Instant::now();
            let size_elapsed = size_started.elapsed();

            let pos_started = std::time::Instant::now();
            let set_pos_elapsed = {
                let set_pos_started = std::time::Instant::now();
                if let Err(error) =
                    place_windows_overlay(app_handle, &overlay_window, width, height)
                {
                    log::error!("Failed to place recording overlay: {error}");
                }
                set_pos_started.elapsed()
            };
            let pos_calc_elapsed = pos_started.elapsed() - set_pos_elapsed;

            let show_started = std::time::Instant::now();
            let _ = overlay_window.show();
            let show_elapsed = show_started.elapsed();

            // On Windows, aggressively re-assert "topmost" in the native Z-order after showing
            force_overlay_topmost(&overlay_window);

            // Re-assert bounds after show(): the pre-show move crosses the DPI
            // boundary, and tao's WM_DPICHANGED reflow clobbers the first placement.
            if let Err(error) = place_windows_overlay(app_handle, &overlay_window, width, height) {
                log::error!("Failed to re-assert recording overlay position: {error}");
            }

            log::debug!(
                "overlay '{}': set_size={:?} pos_calc={:?} set_pos={:?} show={:?}",
                state,
                size_elapsed,
                pos_calc_elapsed,
                set_pos_elapsed,
                show_elapsed
            );
        }

        let _ = overlay_window.emit("show-overlay", state);
        if READY.load(Ordering::SeqCst) {
            // It came while the text cursor was being looked for.
            let _ = overlay_window.emit("recording-ready", ());
        }
    }
}

/// Notify the visible recording overlay that the input stream has delivered its
/// first sample chunk. Audio feedback uses the same backend readiness signal,
/// but this targeted event is skipped when overlays are disabled.
pub fn emit_recording_ready(app_handle: &AppHandle) {
    READY.store(true, Ordering::SeqCst);
    if !OVERLAY_ENABLED.load(Ordering::Relaxed) {
        return;
    }

    // Showing the overlay is also queued onto the main thread. Queue readiness
    // there as well so a very fast always-on stream cannot overtake show-overlay
    // and then get reset back to the arming state by the frontend.
    let handle = app_handle.clone();
    let _ = app_handle.run_on_main_thread(move || {
        let _ = handle.emit_to("recording_overlay", "recording-ready", ());
    });
}

/// Shows the recording overlay at the text cursor and keeps it there; wide
/// enough for text if `live`. Returns at once: finding the text cursor takes a
/// moment, and must not hold up the recording.
pub fn show_recording_overlay(app_handle: &AppHandle, live: bool) {
    let state = if live { "live" } else { "recording" };
    READY.store(false, Ordering::SeqCst);
    *STATE.lock().unwrap() = state;
    let session = SESSION.fetch_add(1, Ordering::SeqCst) + 1;
    let app = app_handle.clone();
    std::thread::spawn(move || {
        let current = || SESSION.load(Ordering::SeqCst) == session;
        let found = caret::find();
        if !current() {
            return;
        }
        *CARET.lock().unwrap() = found;
        // The recording may have ended meanwhile.
        if *STATE.lock().unwrap() == state {
            show_overlay_state(&app, state);
        }
        let mut lost = 0;
        loop {
            std::thread::sleep(FOLLOW);
            if !current() {
                return;
            }
            let found = caret::find();
            lost = if found.is_some() { 0 } else { lost + 1 };
            if !current() || (1..LOST_AFTER).contains(&lost) {
                continue;
            }
            let moved = std::mem::replace(&mut *CARET.lock().unwrap(), found) != found;
            if moved {
                let app_on_main = app.clone();
                let _ = app.run_on_main_thread(move || {
                    if SESSION.load(Ordering::SeqCst) != session {
                        return;
                    }
                    let Some(window) = app_on_main.get_webview_window("recording_overlay") else {
                        return;
                    };
                    let (width, height) = overlay_size(*STATE.lock().unwrap());
                    if let Err(e) = place_windows_overlay(&app_on_main, &window, width, height) {
                        log::error!("Failed to move the recording overlay: {e}");
                    }
                });
            }
        }
    });
}

/// Shows that the last text is on its way.
pub fn show_transcribing_overlay(app_handle: &AppHandle, live: bool) {
    let state = if live { "finishing" } else { "transcribing" };
    *STATE.lock().unwrap() = state;
    show_overlay_state(app_handle, state);
}

/// Shows `notice` in place of the session's overlay and fades it after
/// [`NOTICE_HOLD`] unless something newer has shown. With the overlay off, it
/// still hides the session's overlay in case the setting changed mid-session.
pub fn show_overlay_notice(app_handle: &AppHandle, notice: &Notice) {
    if !OVERLAY_ENABLED.load(Ordering::Relaxed) {
        hide_recording_overlay(app_handle);
        return;
    }

    // Notices stay in one place, where they can be clicked.
    SESSION.fetch_add(1, Ordering::SeqCst);
    *CARET.lock().unwrap() = None;
    let handle = app_handle.clone();
    let notice = notice.clone();
    // On the main thread for the same reason as show_overlay_state.
    let _ = app_handle.run_on_main_thread(move || {
        let _ = handle.emit_to("recording_overlay", "overlay-notice", notice);
        show_overlay_state_on_main(&handle, NOTICE_STATE);

        let generation = OVERLAY_SHOW_GENERATION.load(Ordering::SeqCst);
        OVERLAY_NOTICE_GENERATION.store(generation, Ordering::SeqCst);
        std::thread::spawn(move || {
            std::thread::sleep(NOTICE_HOLD);
            if OVERLAY_SHOW_GENERATION.load(Ordering::SeqCst) == generation {
                hide_recording_overlay(&handle);
            }
        });
    });
}

/// Hides the notice early, unless a new session has replaced it.
pub fn dismiss_overlay_notice(app_handle: &AppHandle) {
    let shown = OVERLAY_SHOW_GENERATION.load(Ordering::SeqCst);
    if OVERLAY_NOTICE_GENERATION.load(Ordering::SeqCst) == shown {
        hide_recording_overlay(app_handle);
    }
}

/// Generation counter bumped every time the overlay is shown. The delayed
/// `hide()` below only unmaps the window if no show happened after it was
/// scheduled, so a hide left over from a finished transcription can never
/// take down the overlay of a session that started in the meantime — e.g. a
/// press the coordinator remembered while the pipeline was busy and started
/// the instant it drained, well inside the 300 ms hide delay.
static OVERLAY_SHOW_GENERATION: AtomicU64 = AtomicU64::new(0);

/// The show generation of the latest notice; it's on screen while this matches
/// `OVERLAY_SHOW_GENERATION`.
static OVERLAY_NOTICE_GENERATION: AtomicU64 = AtomicU64::new(u64::MAX);

/// Hides the recording overlay window with fade-out animation
pub fn hide_recording_overlay(app_handle: &AppHandle) {
    SESSION.fetch_add(1, Ordering::SeqCst);
    // Always hide the overlay regardless of settings - if setting was changed while recording,
    // we still want to hide it properly
    if let Some(overlay_window) = app_handle.get_webview_window("recording_overlay") {
        // Snapshot before doing anything observable, so any show that lands
        // after this point invalidates the delayed hide below.
        let scheduled_at = OVERLAY_SHOW_GENERATION.load(Ordering::SeqCst);
        // Emit event to trigger fade-out animation
        let _ = overlay_window.emit("hide-overlay", ());
        // Hide the window after a short delay to allow animation to complete,
        // unless a newer session has shown the overlay again by then.
        let window_clone = overlay_window.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            if OVERLAY_SHOW_GENERATION.load(Ordering::SeqCst) != scheduled_at {
                log::debug!("Skipping stale overlay hide: a newer session is showing the overlay");
                return;
            }
            let _ = window_clone.hide();
        });
    }
}

// Cached "overlay is enabled" flag, kept in sync with overlay_style. Avoids
// reading the Tauri store on every audio callback (~24 Hz during recording).
// Defaults to false so the audio path doesn't emit until lib.rs::setup
// populates the cache from initial settings.
static OVERLAY_ENABLED: AtomicBool = AtomicBool::new(false);

/// Update the cached overlay-enabled flag. Called from `lib.rs` at
/// startup after settings load, and from `change_overlay_style_setting`
/// whenever the user changes whether the overlay is shown.
pub fn update_overlay_enabled_cache(enabled: bool) {
    OVERLAY_ENABLED.store(enabled, Ordering::Relaxed);
}

pub fn emit_levels(app_handle: &AppHandle, levels: &[f32]) {
    // Skip emission when the overlay is disabled. The recording_overlay
    // window is created at boot regardless of overlay_style, so without this
    // guard a hidden overlay's WebKit subprocess still
    // processes every event. Each event drives some kind of WebKit
    // C++ allocation that accumulates without bound (mechanism not
    // directly characterized; see issue #1279 for the investigation).
    // For users with `overlay_style: none` (the Linux default) this skip
    // eliminates the upstream driver of that accumulation.
    if !OVERLAY_ENABLED.load(Ordering::Relaxed) {
        return;
    }

    // Throttle to ~30 FPS. Even with the overlay enabled, the raw audio
    // callback fires far faster than the UI needs; capping emission rate
    // cuts the per-frame `eval_script`/IPC volume that drives the wry
    // memory growth in issue #1279 (upstream tauri-apps/wry#1489).
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let last = LAST_MIC_LEVEL_EMIT.load(Ordering::Relaxed);
    if now.saturating_sub(last) < EMIT_THROTTLE_MS {
        return;
    }
    LAST_MIC_LEVEL_EMIT.store(now, Ordering::Relaxed);

    // Target only the overlay window. In Tauri 2 both `AppHandle::emit`
    // and `WebviewWindow::emit` broadcast to all webviews; Tauri's
    // listener filter then skips webviews with no registered listener
    // for the event, so the settings webview never received `mic-level`.
    // But the previous dual-call pattern still produced two `eval_script`
    // calls to the overlay per audio callback (one from each .emit()).
    // `emit_to` with the overlay's window label produces a single
    // eval_script call per callback, cutting the per-callback WebKit
    // dispatch work in half.
    let _ = app_handle.emit_to("recording_overlay", "mic-level", levels);
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_SIZE: (f64, f64) = (400.0, 120.0);

    #[test]
    fn monitor_hit_test_uses_half_open_physical_bounds() {
        let position = PhysicalPosition::new(-2560, -200);
        let size = PhysicalSize::new(2560, 1440);

        assert!(is_mouse_within_monitor((-2560, -200), &position, &size));
        assert!(is_mouse_within_monitor((-1, 1239), &position, &size));
        assert!(!is_mouse_within_monitor((0, 0), &position, &size));
        assert!(!is_mouse_within_monitor((-1, 1240), &position, &size));
    }

    #[test]
    fn windows_cursor_hit_test_does_not_scale_physical_monitor_bounds() {
        let position = PhysicalPosition::new(1920, 0);
        let size = PhysicalSize::new(3840, 2160);
        let cursor = (5000, 1000);

        assert!(is_mouse_within_monitor(cursor, &position, &size));

        // This is the old mixed-coordinate comparison. It excludes a cursor
        // that is visibly inside a secondary display running at 150%.
        let scale = 1.5;
        let logical_position = PhysicalPosition::new(
            (position.x as f64 / scale) as i32,
            (position.y as f64 / scale) as i32,
        );
        let logical_size = PhysicalSize::new(
            (size.width as f64 / scale) as u32,
            (size.height as f64 / scale) as u32,
        );
        assert!(!is_mouse_within_monitor(
            cursor,
            &logical_position,
            &logical_size
        ));
    }

    #[test]
    fn the_pill_stays_on_screen_next_to_the_text_cursor() {
        let area = (0, 0, 1920, 1040);
        let caret = |x, top| Caret {
            x,
            top,
            bottom: top + 20,
        };
        let bounds = |caret| caret_overlay_bounds(caret, area, (600, 84), 6);
        let anchor = |above, right| Anchor { above, right };
        assert_eq!(bounds(caret(300, 200)), ((300, 226), anchor(false, false)));
        // No room below, or to the right.
        assert_eq!(bounds(caret(300, 980)), ((300, 890), anchor(true, false)));
        assert_eq!(bounds(caret(1800, 200)), ((1320, 226), anchor(false, true)));
    }

    #[test]
    fn windows_overlay_bounds_use_destination_monitor_scale() {
        let monitor_position = PhysicalPosition::new(1920, 0);
        let monitor_size = PhysicalSize::new(3840, 2160);

        assert_eq!(
            windows_overlay_bounds(
                monitor_position,
                monitor_size,
                1.5,
                1.0,
                OVERLAY_WIDTH,
                OVERLAY_HEIGHT,
                OverlayPosition::Bottom,
            ),
            (3641, 2025, 399, 75)
        );
        assert_eq!(
            windows_overlay_bounds(
                monitor_position,
                monitor_size,
                1.5,
                1.0,
                OVERLAY_WIDTH,
                OVERLAY_HEIGHT,
                OverlayPosition::Top,
            ),
            (3641, 6, 399, 75)
        );
    }

    #[test]
    fn windows_overlay_bounds_support_negative_monitor_origins() {
        assert_eq!(
            windows_overlay_bounds(
                PhysicalPosition::new(-2560, -200),
                PhysicalSize::new(2560, 1440),
                1.25,
                1.0,
                TEST_SIZE.0,
                TEST_SIZE.1,
                OverlayPosition::Bottom,
            ),
            (-1530, 1040, 500, 150)
        );
    }

    #[test]
    fn windows_overlay_bounds_grow_with_text_scale_without_moving_the_anchored_edge() {
        let monitor_position = PhysicalPosition::new(-2560, -200);
        let monitor_size = PhysicalSize::new(2560, 1440);

        let (x, y, width, height) = windows_overlay_bounds(
            monitor_position,
            monitor_size,
            1.25,
            1.1,
            TEST_SIZE.0,
            TEST_SIZE.1,
            OverlayPosition::Bottom,
        );
        // 400x120 logical at 1.25 DPI x 1.1 text, still centered horizontally.
        assert_eq!((x, y, width, height), (-1555, 1025, 550, 165));
        // Bottom edge unchanged from the 1.0 case above (1040 + 150).
        assert_eq!(y + height, 1190);

        let (_, top_y, _, _) = windows_overlay_bounds(
            monitor_position,
            monitor_size,
            1.25,
            1.1,
            TEST_SIZE.0,
            TEST_SIZE.1,
            OverlayPosition::Top,
        );
        // Top offset rides the DPI scale alone, so the top edge doesn't move.
        assert_eq!(top_y, -195);
    }
}

/// Checks the real overlay on a real screen, for `--check-overlay` in
/// development builds (GitHub runs it before each release).
#[cfg(debug_assertions)]
pub mod screen_check {
    use super::*;
    use tauri::webview::WebviewWindow;
    use windows::Win32::Foundation::{POINT, RECT};
    use windows::Win32::Graphics::Gdi::{GetDC, GetPixel, ReleaseDC};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetAncestor, GetWindowRect, IsWindowVisible, WindowFromPoint, GA_ROOT,
    };

    fn pixel(x: i32, y: i32) -> u32 {
        unsafe {
            let screen = GetDC(None);
            let color = GetPixel(screen, x, y);
            ReleaseDC(None, screen);
            color.0
        }
    }

    /// Whether a click there would reach the overlay.
    fn catches_clicks(window: &WebviewWindow, x: i32, y: i32) -> bool {
        unsafe { GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT) == window.hwnd().unwrap() }
    }

    fn check(app: &AppHandle) {
        let wait = || std::thread::sleep(Duration::from_secs(2));
        std::thread::sleep(Duration::from_secs(6));
        let window = app.get_webview_window("recording_overlay").unwrap();
        let caret = Caret {
            x: 200,
            top: 300,
            bottom: 320,
        };
        let inside = |rect: &RECT| (rect.left + 40, rect.top + 8);

        let before = pixel(240, 334);
        *CARET.lock().unwrap() = Some(caret);
        show_overlay_state(app, "live");
        wait();
        let mut rect = RECT::default();
        unsafe { GetWindowRect(window.hwnd().unwrap(), &mut rect).unwrap() };
        let (x, y) = inside(&rect);
        let after = pixel(x, y);
        let blocked = catches_clicks(&window, x, y);
        println!("at the caret: {rect:?}, pixel {before:06x} -> {after:06x}, blocks {blocked}");
        assert!(unsafe { IsWindowVisible(window.hwnd().unwrap()) }.as_bool());
        assert_eq!((rect.left, rect.top), (200, 326));
        assert_ne!(before, after, "the pill can't be seen");
        assert!(!blocked, "the pill is in the way of the mouse");

        // Back at the bottom, its button has to work.
        *CARET.lock().unwrap() = None;
        show_overlay_state(app, "live");
        wait();
        unsafe { GetWindowRect(window.hwnd().unwrap(), &mut rect).unwrap() };
        let middle = ((rect.left + rect.right) / 2, rect.bottom - 20);
        println!(
            "at the bottom: {rect:?}, pixel {:06x}",
            pixel(middle.0, middle.1)
        );
        assert!(rect.top > 400);
        assert!(catches_clicks(&window, middle.0, middle.1));
    }

    /// Ends the app: with success if the overlay behaves.
    pub fn run(app: &AppHandle) {
        let app = app.clone();
        std::thread::spawn(move || {
            let passed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| check(&app)));
            std::process::exit(if passed.is_ok() { 0 } else { 101 });
        });
    }
}
