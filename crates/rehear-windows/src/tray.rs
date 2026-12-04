//! Notification-area icon (`Shell_NotifyIconW`, version 4).

use std::collections::HashMap;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HINSTANCE, HWND};
use windows::Win32::UI::Controls::{LoadIconMetric, LIM_SMALL};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIIF_ERROR, NIIF_NOSOUND, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NIM_SETVERSION, NOTIFYICONDATAW, NOTIFYICONDATAW_0, NOTIFYICON_VERSION_4,
};
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, HICON, WM_APP};

use crate::resources::TrayGlyph;
use crate::util::copy_to_wide_buf;

/// Callback message of the tray icon.
pub const WM_APP_TRAY: u32 = WM_APP + 1;
const TRAY_UID: u32 = 1;

pub struct Tray {
    hwnd: HWND,
    hinstance: HINSTANCE,
    added: bool,
    glyph: TrayGlyph,
    light_taskbar: bool,
    tip: String,
    icons: HashMap<u16, HICON>,
}

impl Tray {
    pub fn new(hwnd: HWND, hinstance: HINSTANCE, light_taskbar: bool) -> Self {
        Self { hwnd, hinstance, added: false, glyph: TrayGlyph::Normal, light_taskbar, tip: "rehear.".into(), icons: HashMap::new() }
    }

    fn icon(&mut self) -> HICON {
        let id = self.glyph.resource_id(self.light_taskbar);
        if let Some(i) = self.icons.get(&id) {
            return *i;
        }
        // LoadIconMetric picks the right size for the current DPI (needs Common
        // Controls v6, declared in the manifest).
        let icon = unsafe { LoadIconMetric(Some(self.hinstance), PCWSTR(id as usize as *const u16), LIM_SMALL) }.unwrap_or_default();
        self.icons.insert(id, icon);
        icon
    }

    fn data(&mut self) -> NOTIFYICONDATAW {
        let mut d = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: TRAY_UID,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP,
            uCallbackMessage: WM_APP_TRAY,
            hIcon: self.icon(),
            ..Default::default()
        };
        copy_to_wide_buf(&self.tip, &mut d.szTip);
        d
    }

    /// Adds the icon (also after Explorer restarts: `TaskbarCreated`).
    pub fn add(&mut self) {
        let mut d = self.data();
        unsafe {
            if !Shell_NotifyIconW(NIM_ADD, &d).as_bool() {
                // Left over from a previous Explorer instance: modify instead.
                let _ = Shell_NotifyIconW(NIM_MODIFY, &d);
            }
            d.Anonymous = NOTIFYICONDATAW_0 { uVersion: NOTIFYICON_VERSION_4 };
            let _ = Shell_NotifyIconW(NIM_SETVERSION, &d);
        }
        self.added = true;
    }

    pub fn taskbar_recreated(&mut self) {
        self.added = false;
        self.add();
    }

    /// Updates glyph, theme and tooltip; only calls the shell when something changed.
    pub fn update(&mut self, glyph: TrayGlyph, light_taskbar: bool, tip: &str) {
        if glyph == self.glyph && light_taskbar == self.light_taskbar && tip == self.tip && self.added {
            return;
        }
        self.glyph = glyph;
        self.light_taskbar = light_taskbar;
        self.tip = tip.chars().take(127).collect();
        if !self.added {
            self.add();
            return;
        }
        let d = self.data();
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &d);
        }
    }

    /// Drops cached icons (DPI change).
    pub fn reload_icons(&mut self) {
        for (_, i) in self.icons.drain() {
            unsafe {
                let _ = DestroyIcon(i);
            }
        }
        if self.added {
            let d = self.data();
            unsafe {
                let _ = Shell_NotifyIconW(NIM_MODIFY, &d);
            }
        }
    }

    /// Shows a balloon / toast (used for failures, which may come from a shortcut while
    /// the menu is closed).
    pub fn notify_error(&mut self, title: &str, message: &str) {
        let mut d = self.data();
        d.uFlags = NIF_INFO;
        copy_to_wide_buf(title, &mut d.szInfoTitle);
        copy_to_wide_buf(message, &mut d.szInfo);
        d.dwInfoFlags = NIIF_ERROR | NIIF_NOSOUND;
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &d);
        }
    }

    pub fn remove(&mut self) {
        if self.added {
            let d = self.data();
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &d);
            }
            self.added = false;
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        self.remove();
        for (_, i) in self.icons.drain() {
            unsafe {
                let _ = DestroyIcon(i);
            }
        }
    }
}
