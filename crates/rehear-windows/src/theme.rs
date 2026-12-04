//! Taskbar theme: the tray icon is off-white on a dark taskbar and black on a light one.

use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};

use crate::util::w;

/// `SystemUsesLightTheme` = 1 means a light taskbar (Windows 10 1903+ / Windows 11).
pub fn taskbar_is_light() -> bool {
    let key = w(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let name = w("SystemUsesLightTheme");
    let mut value = 0u32;
    let mut size = 4u32;
    let ok = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, key.pcwstr(), name.pcwstr(), RRF_RT_REG_DWORD, None, Some(&mut value as *mut _ as *mut _), Some(&mut size))
            .is_ok()
    };
    ok && value != 0
}
