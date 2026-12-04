//! Global shortcuts with `RegisterHotKey` (no hook, no special permission).

use std::collections::{BTreeMap, BTreeSet};

use rehear_core::settings::{HotKeyAction, KeyCombo};
use windows::Win32::Foundation::{GetLastError, ERROR_HOTKEY_ALREADY_REGISTERED, HWND};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyNameTextW, MapVirtualKeyW, RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MAPVK_VK_TO_VSC, MOD_ALT, MOD_CONTROL,
    MOD_NOREPEAT, MOD_SHIFT, MOD_WIN,
};

/// Ctrl+Alt+Shift+1/2/3/0 (the Mac uses ⌃⌥⌘; Ctrl+Alt alone collides with AltGr).
pub fn defaults() -> BTreeMap<HotKeyAction, KeyCombo> {
    let mods = (MOD_CONTROL | MOD_ALT | MOD_SHIFT).0;
    let mut m = BTreeMap::new();
    m.insert(HotKeyAction::Save30, KeyCombo { modifiers: mods, key: b'1' as u32 });
    m.insert(HotKeyAction::Save60, KeyCombo { modifiers: mods, key: b'2' as u32 });
    m.insert(HotKeyAction::Save300, KeyCombo { modifiers: mods, key: b'3' as u32 });
    m.insert(HotKeyAction::SaveAll, KeyCombo { modifiers: mods, key: b'0' as u32 });
    m
}

/// "Ctrl+Alt+Shift+1".
pub fn display(combo: KeyCombo) -> String {
    let mut s = String::new();
    let m = combo.modifiers;
    if m & MOD_CONTROL.0 != 0 {
        s.push_str("Ctrl+");
    }
    if m & MOD_ALT.0 != 0 {
        s.push_str("Alt+");
    }
    if m & MOD_SHIFT.0 != 0 {
        s.push_str("Shift+");
    }
    if m & MOD_WIN.0 != 0 {
        s.push_str("Win+");
    }
    s.push_str(&key_name(combo.key));
    s
}

fn key_name(vk: u32) -> String {
    match vk {
        0x30..=0x39 | 0x41..=0x5A => char::from(vk as u8).to_string(),
        0x70..=0x87 => format!("F{}", vk - 0x6F),
        _ => unsafe {
            let scan = MapVirtualKeyW(vk, MAPVK_VK_TO_VSC);
            let mut buf = [0u16; 64];
            let n = GetKeyNameTextW((scan << 16) as i32, &mut buf);
            if n > 0 {
                String::from_utf16_lossy(&buf[..n as usize])
            } else {
                format!("0x{vk:02X}")
            }
        },
    }
}

/// Registered shortcuts of one window.
pub struct HotKeys {
    hwnd: HWND,
    registered: BTreeSet<HotKeyAction>,
    /// Shortcuts another application already owns.
    pub failed: BTreeSet<HotKeyAction>,
    bindings: BTreeMap<HotKeyAction, KeyCombo>,
    suspended: bool,
}

impl HotKeys {
    pub fn new(hwnd: HWND) -> Self {
        Self { hwnd, registered: BTreeSet::new(), failed: BTreeSet::new(), bindings: BTreeMap::new(), suspended: false }
    }

    pub fn configure(&mut self, bindings: &BTreeMap<HotKeyAction, KeyCombo>) {
        if &self.bindings == bindings && !self.registered.is_empty() {
            return;
        }
        self.bindings = bindings.clone();
        if !self.suspended {
            self.register_all();
        }
    }

    /// Releases every shortcut (while the user records a new one in Ajustes).
    pub fn suspend(&mut self) {
        self.suspended = true;
        self.unregister_all();
    }

    pub fn resume(&mut self) {
        self.suspended = false;
        self.register_all();
    }

    pub fn action_for_id(id: i32) -> Option<HotKeyAction> {
        HotKeyAction::ALL.into_iter().find(|a| a.number() == id)
    }

    fn register_all(&mut self) {
        self.unregister_all();
        self.failed.clear();
        for (action, combo) in &self.bindings {
            let ok = unsafe {
                RegisterHotKey(Some(self.hwnd), action.number(), HOT_KEY_MODIFIERS(combo.modifiers) | MOD_NOREPEAT, combo.key).is_ok()
            };
            if ok {
                self.registered.insert(*action);
            } else {
                let err = unsafe { GetLastError() };
                crate::log::warning!(
                    "hot key {} ({}) unavailable{}",
                    action.id(),
                    display(*combo),
                    if err == ERROR_HOTKEY_ALREADY_REGISTERED { ": already registered by another app" } else { "" }
                );
                self.failed.insert(*action);
            }
        }
    }

    fn unregister_all(&mut self) {
        for action in std::mem::take(&mut self.registered) {
            unsafe {
                let _ = UnregisterHotKey(Some(self.hwnd), action.number());
            }
        }
    }
}

impl Drop for HotKeys {
    fn drop(&mut self) {
        self.unregister_all();
    }
}
