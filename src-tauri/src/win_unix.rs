//! macOS and Linux OS integration stubs/equivalents for `win.rs`.

use std::path::Path;

pub fn is_trusted_installer(_path: &Path) -> Option<bool> {
    Some(false)
}

pub fn open_url(url: &str) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    let cmd = "open";
    #[cfg(not(target_os = "macos"))]
    let cmd = "xdg-open";

    std::process::Command::new(cmd)
        .arg(url)
        .spawn()
        .map_err(|e| format!("failed to open URL: {e}"))?;
    Ok(())
}

pub fn load_font(_path: &Path, _private: bool) -> bool {
    true
}

pub fn unload_font(_path: &Path, _private: bool) {}

pub fn broadcast_font_change() {
    #[cfg(target_os = "linux")]
    {
        let _ = std::process::Command::new("fc-cache").arg("-f").spawn();
    }
}

pub fn move_on_reboot(_src: &Path, _dst: Option<&Path>) -> bool {
    false
}

pub fn run_elevated(_args: &str) -> Option<u32> {
    None
}

pub fn stop_hotkey_listener() {}

pub fn start_hotkey_listener(_app: tauri::AppHandle, _shortcut: &str) -> Result<(), String> {
    Ok(())
}

pub fn recycle_file(path: &Path) -> Result<(), String> {
    if path.is_dir() {
        std::fs::remove_dir_all(path).map_err(|e| e.to_string())
    } else {
        std::fs::remove_file(path).map_err(|e| e.to_string())
    }
}
