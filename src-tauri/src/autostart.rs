//! Starts the app with Windows, hidden in the tray.

use log::error;
use winreg::enums::HKEY_CURRENT_USER;
use winreg::RegKey;

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
/// The uninstaller removes the entry by this name.
const NAME: &str = "Handy Cloud";

/// Makes Windows' list match the setting. Development builds and portable
/// copies stay out of it.
pub fn apply(enabled: bool) {
    if cfg!(debug_assertions) || crate::portable::data_dir().is_some() {
        return;
    }
    if let Err(e) = write(NAME, enabled) {
        error!("Failed to change whether the app starts with Windows: {e}");
    }
}

fn write(name: &str, enabled: bool) -> std::io::Result<()> {
    let (run, _) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(RUN)?;
    if enabled {
        let app = std::env::current_exe()?;
        return run.set_value(name, &format!("\"{}\" --start-hidden", app.display()));
    }
    match run.delete_value(name) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_entry_comes_and_goes() {
        let name = "Handy Cloud test";
        let read = || {
            RegKey::predef(HKEY_CURRENT_USER)
                .open_subkey(RUN)
                .and_then(|run| run.get_value::<String, _>(name))
        };
        write(name, true).unwrap();
        assert!(read().unwrap().ends_with("\" --start-hidden"));
        write(name, false).unwrap();
        write(name, false).unwrap();
        assert!(read().is_err());
    }
}
