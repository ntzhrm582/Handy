use crate::managers::audio::AudioRecordingManager;
use crate::managers::transcription::TranscriptionManager;
use crate::shortcut;
use crate::TranscriptionCoordinator;
use log::info;
use std::sync::Arc;
use tauri::{AppHandle, Manager};

// Re-export all utility modules for easy access
// pub use crate::audio_feedback::*;
pub use crate::clipboard::*;
pub use crate::overlay::*;
pub use crate::tray::*;

/// Preserve diagnostic text in development builds, but redact it in releases.
/// Do not use for secrets such as API keys, which must always be redacted.
pub fn redact_text(text: &str) -> &str {
    if cfg!(debug_assertions) {
        text
    } else {
        "[REDACTED]"
    }
}

/// Main window's opening and minimum page size, in logical pixels.
pub const MAIN_WINDOW_SIZE: (f64, f64) = (500.0, 680.0);

/// What Windows said about the integrity level of the focused window's process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ForegroundIntegrity {
    Level(u32),
    /// Windows refused the query. It does that for a process that is elevated
    /// under another account, which Handy can't send input to either.
    Denied,
    /// No focused window, or the query failed for another reason.
    Unknown,
}

/// Fail-open: when either level is unknown, Handy pastes as usual.
fn integrity_blocks_input(foreground: ForegroundIntegrity, ours: Option<u32>) -> bool {
    match foreground {
        ForegroundIntegrity::Level(theirs) => ours.is_some_and(|ours| theirs > ours),
        ForegroundIntegrity::Denied => true,
        ForegroundIntegrity::Unknown => false,
    }
}

/// Whether the focused window drops the keystrokes Handy sends it.
///
/// Windows blocks input sent to a process at a higher integrity level, such as
/// an app started with "Run as administrator", and `SendInput` isn't documented
/// to report it. Always `false` on other platforms. See issue #434.
pub fn foreground_window_is_elevated() -> bool {
    {
        use windows::Win32::System::Threading::GetCurrentProcess;

        // SAFETY: the pseudo-handle from GetCurrentProcess is always valid and
        // needs no closing.
        let ours = unsafe { process_integrity_level(GetCurrentProcess()) }.ok();
        let foreground = foreground_integrity();
        log::debug!("Integrity levels: foreground {foreground:?}, Handy {ours:?}");
        integrity_blocks_input(foreground, ours)
    }
}

fn foreground_integrity() -> ForegroundIntegrity {
    use windows::Win32::Foundation::{CloseHandle, E_ACCESSDENIED};
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

    // SAFETY: every handle is checked before use, and the process handle is
    // closed before returning.
    let level = unsafe {
        let window = GetForegroundWindow();
        if window.is_invalid() {
            return ForegroundIntegrity::Unknown;
        }
        let mut process_id = 0u32;
        if GetWindowThreadProcessId(window, Some(&mut process_id)) == 0 {
            return ForegroundIntegrity::Unknown;
        }
        OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process_id).and_then(|process| {
            let level = process_integrity_level(process);
            let _ = CloseHandle(process);
            level
        })
    };

    match level {
        Ok(level) => ForegroundIntegrity::Level(level),
        Err(e) if e.code() == E_ACCESSDENIED => ForegroundIntegrity::Denied,
        Err(e) => {
            log::debug!("Couldn't read the focused window's integrity level: {e}");
            ForegroundIntegrity::Unknown
        }
    }
}

/// The integrity level of `process`, e.g. `0x2000` for a normal app and
/// `0x3000` for one run as administrator.
///
/// # Safety
/// `process` must be a valid handle with `PROCESS_QUERY_LIMITED_INFORMATION`.
unsafe fn process_integrity_level(
    process: windows::Win32::Foundation::HANDLE,
) -> windows::core::Result<u32> {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::{
        GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TokenIntegrityLevel,
        TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
    };
    use windows::Win32::System::Threading::OpenProcessToken;

    let mut token = HANDLE::default();
    OpenProcessToken(process, TOKEN_QUERY, &mut token)?;

    // A TOKEN_MANDATORY_LABEL followed by the SID it points to; a SID is at
    // most 68 bytes. u64 elements keep the buffer aligned for the struct.
    let mut buffer = [0u64; 16];
    let mut written = 0u32;
    let queried = GetTokenInformation(
        token,
        TokenIntegrityLevel,
        Some(buffer.as_mut_ptr().cast()),
        std::mem::size_of_val(&buffer) as u32,
        &mut written,
    );
    let _ = CloseHandle(token);
    queried?;

    // The level is the SID's last sub-authority.
    let sid = (*buffer.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()).Label.Sid;
    let count = u32::from(*GetSidSubAuthorityCount(sid));
    Ok(*GetSidSubAuthority(sid, count.saturating_sub(1)))
}

/// Centralized cancellation function that can be called from anywhere in the app.
/// Handles cancelling both recording and transcription operations and updates UI state.
pub fn cancel_current_operation(app: &AppHandle) {
    info!("Initiating operation cancellation...");

    // Unregister the cancel shortcut asynchronously
    shortcut::unregister_cancel_shortcut(app);

    // Cancel any ongoing recording
    let audio_manager = app.state::<Arc<AudioRecordingManager>>();
    let recording_was_active = audio_manager.is_recording();
    audio_manager.cancel_recording();

    // Stop a transcription already in progress
    let tm = app.state::<Arc<TranscriptionManager>>();
    tm.cancel_transcription();

    // Update tray icon and hide overlay
    set_tray_state(app, crate::tray::TrayIconState::Idle);
    hide_recording_overlay(app);

    // Notify coordinator so it can keep lifecycle state coherent.
    if let Some(coordinator) = app.try_state::<TranscriptionCoordinator>() {
        coordinator.notify_cancel(recording_was_active);
    }

    info!("Operation cancellation completed - returned to idle state");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_higher_integrity_level_blocks_input() {
        const MEDIUM: u32 = 0x2000;
        const HIGH: u32 = 0x3000;
        use ForegroundIntegrity::*;

        assert!(integrity_blocks_input(Level(HIGH), Some(MEDIUM)));
        assert!(!integrity_blocks_input(Level(MEDIUM), Some(MEDIUM)));
        // Handy itself running as administrator can paste anywhere.
        assert!(!integrity_blocks_input(Level(HIGH), Some(HIGH)));
        assert!(!integrity_blocks_input(Level(MEDIUM), Some(HIGH)));
        assert!(integrity_blocks_input(Denied, Some(MEDIUM)));
        assert!(!integrity_blocks_input(Unknown, Some(MEDIUM)));
        assert!(!integrity_blocks_input(Level(HIGH), None));
    }
}
