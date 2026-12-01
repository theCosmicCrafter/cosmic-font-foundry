//! Windows Font Registry helpers (`HKLM` system-wide, `HKCU` per-user),
//! with no-op stubs on macOS/Linux where font directories are watched directly.

#[cfg(windows)]
use winreg::{enums::*, RegKey, HKEY};

#[cfg(not(windows))]
pub type HKEY = usize;

pub const FONTS_KEY: &str = r"Software\Microsoft\Windows NT\CurrentVersion\Fonts";

#[cfg(windows)]
pub fn hklm() -> HKEY {
    HKEY_LOCAL_MACHINE
}

#[cfg(not(windows))]
pub fn hklm() -> HKEY {
    0
}

#[cfg(windows)]
pub fn hkcu() -> HKEY {
    HKEY_CURRENT_USER
}

#[cfg(not(windows))]
pub fn hkcu() -> HKEY {
    0
}

#[cfg(windows)]
pub fn read_values(root: HKEY, key: &str) -> Vec<(String, String)> {
    let Ok(k) = RegKey::predef(root).open_subkey_with_flags(key, KEY_READ) else {
        return vec![];
    };
    k.enum_values()
        .filter_map(Result::ok)
        .filter_map(|(name, val)| {
            let data: String = winreg::types::FromRegValue::from_reg_value(&val).ok()?;
            Some((name, data))
        })
        .collect()
}

#[cfg(not(windows))]
pub fn read_values(_root: HKEY, _key: &str) -> Vec<(String, String)> {
    vec![]
}

#[cfg(windows)]
pub fn set_value(root: HKEY, key: &str, name: &str, data: &str) -> Result<(), String> {
    let (k, _) = RegKey::predef(root)
        .create_subkey_with_flags(key, KEY_SET_VALUE)
        .map_err(|e| e.to_string())?;
    k.set_value(name, &data).map_err(|e| e.to_string())
}

#[cfg(not(windows))]
pub fn set_value(_root: HKEY, _key: &str, _name: &str, _data: &str) -> Result<(), String> {
    Ok(())
}

#[cfg(windows)]
pub fn delete_value(root: HKEY, key: &str, name: &str) -> Result<(), String> {
    let k = RegKey::predef(root)
        .open_subkey_with_flags(key, KEY_SET_VALUE)
        .map_err(|e| e.to_string())?;
    match k.delete_value(name) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

#[cfg(not(windows))]
pub fn delete_value(_root: HKEY, _key: &str, _name: &str) -> Result<(), String> {
    Ok(())
}

pub fn format_value_name(full_names: &[String], is_cff: bool) -> String {
    let mut unique: Vec<&str> = Vec::new();
    for name in full_names {
        if !unique.contains(&name.as_str()) {
            unique.push(name);
        }
    }
    format!(
        "{} ({})",
        unique.join(" & "),
        if is_cff { "OpenType" } else { "TrueType" }
    )
}
