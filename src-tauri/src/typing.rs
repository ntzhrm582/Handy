//! Types text into the focused app without touching the clipboard.

use std::path::Path;
use std::time::{Duration, Instant};
use windows::core::PWSTR;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, VIRTUAL_KEY, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN,
    VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

/// A few letters at a time: some apps mix up long bursts.
const BURST: usize = 8;
const BURST_GAP: Duration = Duration::from_millis(5);
/// How long to wait for the user to let go of Ctrl and the like.
const RELEASE_WAIT: Duration = Duration::from_millis(1500);

/// Remote desktops and virtual machines pass on real keys only.
const REAL_KEYS_ONLY: [&str; 12] = [
    "mstsc",
    "msrdc",
    "vmconnect",
    "vmware",
    "vmware-view",
    "vmplayer",
    "virtualboxvm",
    "teamviewer",
    "anydesk",
    "rustdesk",
    "parsecd",
    "todesk",
];

/// Whether `text` can be typed into the focused app. A line break would press
/// Enter, which sends a message in chat apps.
pub fn is_possible(text: &str) -> bool {
    !text.chars().any(char::is_control)
        && !focused_app().is_some_and(|app| REAL_KEYS_ONLY.contains(&app.as_str()))
}

/// Types `text`. On failure, returns the part that was not typed.
pub fn type_text(text: &str) -> Result<(), String> {
    wait_for_modifiers();
    let mut rest = text;
    while !rest.is_empty() {
        let end = rest
            .char_indices()
            .nth(BURST)
            .map_or(rest.len(), |(i, _)| i);
        let inputs: Vec<INPUT> = rest[..end].encode_utf16().flat_map(press).collect();
        // SAFETY: plain keyboard inputs, with their real size.
        let sent = unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) };
        if sent == 0 {
            return Err(rest.to_string());
        }
        rest = &rest[end..];
        std::thread::sleep(BURST_GAP);
    }
    Ok(())
}

fn press(unit: u16) -> [INPUT; 2] {
    let key = |flags: KEYBD_EVENT_FLAGS| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(0),
                wScan: unit,
                dwFlags: KEYEVENTF_UNICODE | flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    [key(KEYBD_EVENT_FLAGS(0)), key(KEYEVENTF_KEYUP)]
}

/// Letters typed while the user still holds the shortcut would be shortcuts.
pub fn wait_for_modifiers() {
    let started = Instant::now();
    // SAFETY: only reads the keyboard state.
    let held = || {
        [VK_CONTROL, VK_MENU, VK_SHIFT, VK_LWIN, VK_RWIN]
            .iter()
            .any(|key| unsafe { GetAsyncKeyState(i32::from(key.0)) } < 0)
    };
    while held() && started.elapsed() < RELEASE_WAIT {
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The focused app's program, lowercase and without `.exe`.
fn focused_app() -> Option<String> {
    // SAFETY: the handle is checked and closed, and `size` is the buffer's.
    unsafe {
        let mut process = 0;
        GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut process));
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process).ok()?;
        let mut path = [0u16; 1024];
        let mut size = path.len() as u32;
        let result = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(path.as_mut_ptr()),
            &mut size,
        );
        let _ = CloseHandle(handle);
        result.ok()?;
        let path = String::from_utf16_lossy(&path[..size as usize]);
        Some(Path::new(&path).file_stem()?.to_str()?.to_lowercase())
    }
}

/// Real apps on a real desktop. They take over the screen, so they only run
/// when asked for (and on GitHub before each release).
#[cfg(test)]
mod desktop_tests {
    use super::*;
    use crate::caret;
    use std::process::{Child, Command};

    const TEXT: &str = "这个 PR 我 review 完了，don't merge 𠮷😀 yet。第二句也要一字不少，The quick brown fox jumps over the lazy dog 0123456789!";

    struct App(Child);

    impl Drop for App {
        fn drop(&mut self) {
            let _ = Command::new("taskkill")
                .args(["/F", "/T", "/PID", &self.0.id().to_string()])
                .output();
        }
    }

    fn wait_until(what: &str, mut ready: impl FnMut() -> bool) {
        for _ in 0..150 {
            if ready() {
                return;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        panic!("timed out: {what}; focused: {:?}", focused_app());
    }

    /// Types into the focused app, checking the caret on the way.
    fn type_and_follow(name: &str) {
        std::thread::sleep(Duration::from_secs(1));
        let mut before = None;
        wait_until("a caret", || {
            before = caret::find();
            before.is_some()
        });
        assert!(is_possible(TEXT));
        type_text(TEXT).unwrap();
        std::thread::sleep(Duration::from_secs(1));
        let after = caret::find();
        println!("{name}: caret {before:?} -> {after:?}");
        let (before, after) = (before.unwrap(), after.expect("a caret after typing"));
        assert!(
            after.x != before.x || after.top != before.top,
            "the caret did not move"
        );
    }

    #[test]
    #[ignore]
    fn classic_text_box() {
        let out = std::env::temp_dir().join("handy-classic.txt");
        let _ = std::fs::remove_file(&out);
        let script = format!(
            "Add-Type -AssemblyName System.Windows.Forms; \
             $f = New-Object Windows.Forms.Form; $f.TopMost = $true; $f.Width = 1000; \
             $t = New-Object Windows.Forms.TextBox; $t.Dock = 'Top'; $f.Controls.Add($t); \
             $f.Add_Shown({{ $f.Activate(); $t.Focus() }}); \
             $t.Add_TextChanged({{ [IO.File]::WriteAllText('{}', $t.Text) }}); \
             [void]$f.ShowDialog()",
            out.display()
        );
        let _app = App(Command::new("powershell")
            .args(["-NoProfile", "-Command", &script])
            .spawn()
            .unwrap());
        wait_until("PowerShell", || {
            focused_app().as_deref() == Some("powershell")
        });
        type_and_follow("classic");
        wait_until("the text", || {
            std::fs::read_to_string(&out).is_ok_and(|text| text == TEXT)
        });
    }

    #[test]
    #[ignore]
    fn browser_text_box() {
        let dir = std::env::temp_dir().join("handy-browser");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // The page reports its text by downloading nothing and calling no
        // one: it asks this test's own server.
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        std::thread::spawn(move || {
            use std::io::{Read, Write};
            for stream in server.incoming() {
                let mut stream = stream.unwrap();
                let mut request = Vec::new();
                let mut buffer = [0; 4096];
                loop {
                    let n = stream.read(&mut buffer).unwrap_or(0);
                    request.extend_from_slice(&buffer[..n]);
                    let text = String::from_utf8_lossy(&request).into_owned();
                    let Some((head, body)) = text.split_once("\r\n\r\n") else {
                        if n == 0 {
                            break;
                        }
                        continue;
                    };
                    let length = head
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().ok())?
                        })
                        .unwrap_or(0);
                    if n == 0 || body.len() >= length {
                        if head.starts_with("POST") {
                            let _ = tx.send(body.to_string());
                        }
                        break;
                    }
                }
                let page = "<!doctype html><meta charset=utf-8><title>t</title>\
                    <textarea autofocus rows=5 cols=60 style='margin:80px' \
                    oninput=\"fetch('/',{method:'POST',body:this.value})\"></textarea>";
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}",
                    page.len()
                );
            }
        });
        let edge = r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe";
        let _app = App(Command::new(edge)
            .arg(format!("--app=http://127.0.0.1:{port}/"))
            .arg(format!("--user-data-dir={}", dir.display()))
            .args(["--no-first-run", "--window-size=900,600"])
            .spawn()
            .unwrap());
        wait_until("Edge", || focused_app().as_deref() == Some("msedge"));
        std::thread::sleep(Duration::from_secs(3));
        type_and_follow("browser");
        let last = std::iter::from_fn(|| rx.recv_timeout(Duration::from_secs(2)).ok());
        assert!(last.into_iter().any(|text| text == TEXT));
    }

    #[test]
    #[ignore]
    fn notepad() {
        let file = std::env::temp_dir().join("handy-notepad.txt");
        std::fs::write(&file, "").unwrap();
        let _app = App(Command::new("notepad").arg(&file).spawn().unwrap());
        wait_until("Notepad", || focused_app().as_deref() == Some("notepad"));
        type_and_follow("notepad");
    }
}
