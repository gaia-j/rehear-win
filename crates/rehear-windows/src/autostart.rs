//! "Iniciar com o Windows": `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.

use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows::Win32::System::Registry::{RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ};

use crate::util::w;

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE: &str = "rehear";
pub const AUTOSTART_ARG: &str = "--autostart";

fn command_line() -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    Some(format!("\"{}\" {AUTOSTART_ARG}", exe.display()))
}

fn read_value() -> Option<String> {
    let key = w(RUN_KEY);
    let name = w(VALUE);
    let mut size = 0u32;
    unsafe {
        if RegGetValueW(HKEY_CURRENT_USER, key.pcwstr(), name.pcwstr(), RRF_RT_REG_SZ, None, None, Some(&mut size)).is_err() {
            return None;
        }
        let mut buf = vec![0u16; (size as usize / 2) + 1];
        let mut size = (buf.len() * 2) as u32;
        if RegGetValueW(HKEY_CURRENT_USER, key.pcwstr(), name.pcwstr(), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut size)).is_err() {
            return None;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..len]))
    }
}

/// Enabled and pointing at this executable.
pub fn is_enabled() -> bool {
    match (read_value(), command_line()) {
        (Some(v), Some(c)) => v.eq_ignore_ascii_case(&c),
        _ => false,
    }
}

/// True when the entry exists but points at another copy of rehear.exe.
pub fn points_elsewhere() -> bool {
    read_value().is_some() && !is_enabled()
}

pub fn set_enabled(enabled: bool) -> Result<(), String> {
    let key = w(RUN_KEY);
    let name = w(VALUE);
    unsafe {
        if enabled {
            let cmd = command_line().ok_or("caminho do executável desconhecido")?;
            let data = w(&cmd);
            let bytes = data.as_slice_with_nul();
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                key.pcwstr(),
                name.pcwstr(),
                REG_SZ.0,
                Some(bytes.as_ptr() as *const _),
                (bytes.len() * 2) as u32,
            )
            .ok()
            .map_err(|e| e.to_string())
        } else {
            let r = RegDeleteKeyValueW(HKEY_CURRENT_USER, key.pcwstr(), name.pcwstr());
            if r.is_ok() || r == ERROR_FILE_NOT_FOUND {
                Ok(())
            } else {
                Err(r.to_hresult().message())
            }
        }
    }
}
