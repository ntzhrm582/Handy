//! Finds the text cursor of whatever app the user is typing in.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;
use windows::core::Interface;
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::Ole::SafeArrayDestroy;
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    AccessibleObjectFromWindow, CUIAutomation, IAccessible, IUIAutomation, IUIAutomationElement,
    IUIAutomationTextPattern, IUIAutomationTextPattern2, IUIAutomationTextRange,
    TextPatternRangeEndpoint_Start, TextUnit_Character, UIA_TextPattern2Id, UIA_TextPatternId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetGUIThreadInfo, GetWindowRect, GetWindowThreadProcessId, GUITHREADINFO,
    OBJID_CARET,
};

/// Another app has to answer, and may be busy.
const PATIENCE: Duration = Duration::from_millis(250);
/// Taller than this is a whole document, not a line of text.
const TALLEST: i32 = 200;

/// Where the text cursor is, in physical pixels of the whole desktop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Caret {
    pub x: i32,
    pub top: i32,
    pub bottom: i32,
}

/// The text cursor of the focused app, if it tells. Takes up to `PATIENCE`.
pub fn find() -> Option<Caret> {
    static BUSY: AtomicBool = AtomicBool::new(false);
    // An app that hangs keeps its thread; don't pile up more.
    if BUSY.swap(true, Ordering::AcqRel) {
        return None;
    }
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        // SAFETY: COM is initialised on this thread, which only this uses.
        let found = unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            look()
        };
        BUSY.store(false, Ordering::Release);
        let _ = tx.send(found);
    });
    rx.recv_timeout(PATIENCE).ok().flatten()
}

unsafe fn look() -> Option<Caret> {
    let window = GetForegroundWindow();
    if window.is_invalid() {
        return None;
    }
    let mut process = 0;
    let thread = GetWindowThreadProcessId(window, Some(&mut process));
    if process == std::process::id() {
        return None;
    }
    let mut frame = RECT::default();
    GetWindowRect(window, &mut frame).ok()?;

    let mut info = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    let _ = GetGUIThreadInfo(thread, &mut info);
    let focus = if info.hwndFocus.is_invalid() {
        window
    } else {
        info.hwndFocus
    };
    let inside = |caret: &Caret| is_plausible(caret, &frame);
    classic(&info)
        .filter(inside)
        .or_else(|| accessible(focus).filter(inside))
        .or_else(|| automation().filter(inside))
}

fn is_plausible(caret: &Caret, window: &RECT) -> bool {
    let height = caret.bottom - caret.top;
    (1..=TALLEST).contains(&height)
        && (window.left..=window.right).contains(&caret.x)
        && caret.top >= window.top
        && caret.bottom <= window.bottom + height
}

/// Classic Windows apps.
unsafe fn classic(info: &GUITHREADINFO) -> Option<Caret> {
    if info.hwndCaret.is_invalid() {
        return None;
    }
    let mut top = POINT {
        x: info.rcCaret.left,
        y: info.rcCaret.top,
    };
    let mut bottom = POINT {
        x: info.rcCaret.left,
        y: info.rcCaret.bottom,
    };
    (ClientToScreen(info.hwndCaret, &mut top).as_bool()
        && ClientToScreen(info.hwndCaret, &mut bottom).as_bool())
    .then_some(Caret {
        x: top.x,
        top: top.y,
        bottom: bottom.y,
    })
}

/// Browsers, and the many apps built on them.
unsafe fn accessible(window: HWND) -> Option<Caret> {
    let mut object = std::ptr::null_mut();
    AccessibleObjectFromWindow(window, OBJID_CARET.0 as u32, &IAccessible::IID, &mut object)
        .ok()?;
    if object.is_null() {
        return None;
    }
    let caret = IAccessible::from_raw(object);
    let (mut x, mut y, mut width, mut height) = (0, 0, 0, 0);
    caret
        .accLocation(
            &mut x,
            &mut y,
            &mut width,
            &mut height,
            &VARIANT::from(0i32),
        )
        .ok()?;
    Some(Caret {
        x,
        top: y,
        bottom: y + height,
    })
}

/// Newer apps: Office, Notepad, Terminal.
unsafe fn automation() -> Option<Caret> {
    let automation: IUIAutomation =
        CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()?;
    let element = automation.GetFocusedElement().ok()?;
    let range = caret_range(&element)?;
    if let Some(rect) = first_rect(&automation, &range) {
        return Some(rect_start(&rect));
    }
    // An empty range has no place; take the letter after it, or before it.
    let after = range.Clone().ok()?;
    if after.ExpandToEnclosingUnit(TextUnit_Character).is_ok() {
        if let Some(rect) = first_rect(&automation, &after) {
            return Some(rect_start(&rect));
        }
    }
    let moved = range
        .MoveEndpointByUnit(TextPatternRangeEndpoint_Start, TextUnit_Character, -1)
        .ok()?;
    if moved == 0 {
        // Nothing in it: the text box itself, if it's a small one.
        let rect = element.CurrentBoundingRectangle().ok()?;
        return Some(rect_start(&rect));
    }
    first_rect(&automation, &range).map(|rect| Caret {
        x: rect.right,
        ..rect_start(&rect)
    })
}

fn rect_start(rect: &RECT) -> Caret {
    Caret {
        x: rect.left,
        top: rect.top,
        bottom: rect.bottom,
    }
}

unsafe fn caret_range(element: &IUIAutomationElement) -> Option<IUIAutomationTextRange> {
    if let Ok(pattern) =
        element.GetCurrentPatternAs::<IUIAutomationTextPattern2>(UIA_TextPattern2Id)
    {
        let mut active = Default::default();
        if let Ok(range) = pattern.GetCaretRange(&mut active) {
            return Some(range);
        }
    }
    let pattern: IUIAutomationTextPattern = element.GetCurrentPatternAs(UIA_TextPatternId).ok()?;
    let selection = pattern.GetSelection().ok()?;
    (selection.Length().ok()? > 0)
        .then(|| selection.GetElement(0).ok())
        .flatten()
}

unsafe fn first_rect(automation: &IUIAutomation, range: &IUIAutomationTextRange) -> Option<RECT> {
    let array = range.GetBoundingRectangles().ok()?;
    if array.is_null() {
        return None;
    }
    let mut rects = std::ptr::null_mut();
    let count = automation
        .SafeArrayToRectNativeArray(array, &mut rects)
        .unwrap_or(0);
    let first = (count > 0 && !rects.is_null()).then(|| *rects);
    if !rects.is_null() {
        CoTaskMemFree(Some(rects as *const _));
    }
    let _ = SafeArrayDestroy(array);
    first.filter(|rect| rect.bottom > rect.top)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_line_inside_the_window_is_a_caret() {
        let window = RECT {
            left: 100,
            top: 100,
            right: 900,
            bottom: 700,
        };
        let caret = |x, top, bottom| Caret { x, top, bottom };
        assert!(is_plausible(&caret(300, 200, 220), &window));
        assert!(!is_plausible(&caret(0, 0, 0), &window));
        assert!(!is_plausible(&caret(300, 200, 200), &window));
        assert!(!is_plausible(&caret(950, 200, 220), &window));
        assert!(!is_plausible(&caret(300, 100, 650), &window));
    }
}
