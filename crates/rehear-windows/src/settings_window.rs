//! "Ajustes" window.
//!
//! Plain Win32 with Common Controls v6 (tab, trackbar, hot-key and progress controls),
//! created only when opened and destroyed when closed, so nothing of it stays in memory
//! while only the tray icon is active. Chosen over a UI toolkit because it adds no
//! dependency and no runtime, looks native on Windows 10 and 11, follows per-monitor
//! DPI and costs a few hundred KB. A Linux port needs its own front end anyway
//! (tray/indicator integration is per-desktop), and the shared logic already lives in
//! `rehear-core`.

use std::collections::BTreeSet;

use rehear_core::constants::AUTOMATIC_RAM_LIMIT_SECONDS;
use rehear_core::export::{ExportContent, ExportFormat};
use rehear_core::format;
use rehear_core::segment::StorageMode;
use rehear_core::settings::{HotKeyAction, KeyCombo, Settings};
use windows::core::{w, Interface, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateFontIndirectW, CreateFontW, DeleteObject, GetSysColor, GetSysColorBrush, SetBkColor, COLOR_WINDOW, COLOR_WINDOWTEXT,
    HDC, HFONT, HGDIOBJ, SetTextColor, FW_SEMIBOLD, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY,
    DEFAULT_PITCH, FF_SWISS,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::System::SystemServices::{SS_CENTER, SS_ICON};
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow, SystemParametersInfoForDpi};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, MOD_ALT, MOD_CONTROL, MOD_SHIFT};
use windows::Win32::UI::Shell::{FileOpenDialog, IFileOpenDialog, IShellItem, SHCreateItemFromParsingName, FOS_PICKFOLDERS, SIGDN_FILESYSPATH};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::app::{self, with_app, App};
use crate::autostart;
use crate::controller::{CaptureSnapshot, SourceState};
use crate::hotkeys;
use crate::log;
use crate::resources::IDI_APP;
use crate::util::{take_co_path, w as wide};

const CLASS_NAME: PCWSTR = w!("rehear.settings");
const TIMER_LEVELS: usize = 1;
const TBM_GETPOS: u32 = WM_USER;

/// Buffer lengths offered by the slider (30 s ... 60 min).
const BUFFER_STEPS: [f64; 10] = [30.0, 60.0, 120.0, 300.0, 600.0, 900.0, 1200.0, 1800.0, 2700.0, 3600.0];

// Control ids.
const ID_TAB: i32 = 100;
const ID_BUFFER: i32 = 110;
const ID_BUFFER_LABEL: i32 = 111;
const ID_STORAGE: i32 = 112;
const ID_STORAGE_INFO: i32 = 113;
const ID_ENABLED: i32 = 114;
const ID_AUTOSTART: i32 = 115;
const ID_AUTOSTART_INFO: i32 = 116;
const ID_AVAILABLE: i32 = 117;
const ID_CLEAR: i32 = 118;
const ID_CAPTURE_SYSTEM: i32 = 120;
const ID_SYSTEM_STATUS: i32 = 121;
const ID_SYSTEM_LEVEL: i32 = 122;
const ID_SYSTEM_GAIN: i32 = 123;
const ID_SYSTEM_GAIN_LABEL: i32 = 124;
const ID_CAPTURE_MIC: i32 = 125;
const ID_MIC_DEVICE: i32 = 126;
const ID_MIC_STATUS: i32 = 127;
const ID_MIC_LEVEL: i32 = 128;
const ID_MIC_PRIVACY: i32 = 129;
const ID_MIC_GAIN: i32 = 130;
const ID_MIC_GAIN_LABEL: i32 = 131;
const ID_FORMAT: i32 = 140;
const ID_CONTENT: i32 = 141;
const ID_FOLDER: i32 = 142;
const ID_FOLDER_CHOOSE: i32 = 143;
const ID_FOLDER_OPEN: i32 = 144;
const ID_REVEAL: i32 = 145;
const ID_HK_BASE: i32 = 150; // + action index
const ID_HK_WARN_BASE: i32 = 160; // + action index
const ID_HK_APPLY: i32 = 170;
const ID_HK_DEFAULTS: i32 = 171;
const ID_HK_INFO: i32 = 172;
const ID_ABOUT_ICON: i32 = 180;
const ID_ABOUT_NAME: i32 = 181;
const ID_STATIC: i32 = -1;

const PAGES: [&str; 5] = ["Geral", "Áudio", "Exportação", "Atalhos", "Sobre"];
const PAGE_SHORTCUTS: usize = 3;
/// Client size in DIPs.
const WIDTH: i32 = 560;
const HEIGHT: i32 = 470;

struct Control {
    hwnd: HWND,
    id: i32,
    page: Option<usize>,
    rect: (i32, i32, i32, i32), // DIPs
    title_font: bool,
}

pub struct SettingsWindow {
    pub hwnd: HWND,
    controls: Vec<Control>,
    page: usize,
    dpi: u32,
    font: HFONT,
    title_font: HFONT,
    mic_ids: Vec<Option<String>>,
    cached_text: std::collections::HashMap<i32, String>,
    icon: HICON,
}

impl SettingsWindow {
    pub fn create(app: &App) -> Result<Self, String> {
        unsafe {
            let class = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(wndproc),
                hInstance: app.hinstance,
                hIcon: LoadIconW(Some(app.hinstance), PCWSTR(IDI_APP as usize as *const u16)).unwrap_or_default(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                hbrBackground: GetSysColorBrush(COLOR_WINDOW),
                lpszClassName: CLASS_NAME,
                ..Default::default()
            };
            RegisterClassExW(&class); // fails harmlessly when already registered
            let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
            let ex = WS_EX_CONTROLPARENT;
            let hwnd = CreateWindowExW(
                ex,
                CLASS_NAME,
                w!("Ajustes do rehear."),
                style,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                WIDTH,
                HEIGHT,
                None,
                None,
                Some(app.hinstance),
                None,
            )
            .map_err(|e| e.to_string())?;
            let dpi = GetDpiForWindow(hwnd).max(96);
            let mut win = SettingsWindow {
                hwnd,
                controls: Vec::new(),
                page: 0,
                dpi,
                font: HFONT::default(),
                title_font: HFONT::default(),
                mic_ids: Vec::new(),
                cached_text: Default::default(),
                icon: HICON::default(),
            };
            win.create_fonts();
            win.build(app);
            win.resize_to_dpi(None);
            win.layout();
            win.load_values(app);
            win.show_page(0);
            center_on_screen(hwnd);
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
            SetTimer(Some(hwnd), TIMER_LEVELS, 100, None);
            Ok(win)
        }
    }

    pub fn destroy(self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }

    fn scale(&self, v: i32) -> i32 {
        (v as i64 * self.dpi as i64 / 96) as i32
    }

    fn create_fonts(&mut self) {
        unsafe {
            if !self.font.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(self.font.0));
            }
            if !self.title_font.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(self.title_font.0));
            }
            let mut ncm = NONCLIENTMETRICSW { cbSize: std::mem::size_of::<NONCLIENTMETRICSW>() as u32, ..Default::default() };
            let ok = SystemParametersInfoForDpi(
                SPI_GETNONCLIENTMETRICS.0,
                ncm.cbSize,
                Some(&mut ncm as *mut _ as *mut _),
                0,
                self.dpi,
            )
            .is_ok();
            self.font = if ok { CreateFontIndirectW(&ncm.lfMessageFont) } else { HFONT::default() };
            self.title_font = CreateFontW(
                -self.scale(30),
                0,
                0,
                0,
                FW_SEMIBOLD.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
                w!("Segoe UI"),
            );
        }
    }

    fn add(&mut self, page: Option<usize>, class: PCWSTR, text: &str, style: WINDOW_STYLE, id: i32, rect: (i32, i32, i32, i32)) -> HWND {
        let t = wide(text);
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                t.pcwstr(),
                WS_CHILD | style,
                0,
                0,
                0,
                0,
                Some(self.hwnd),
                Some(HMENU(id as isize as *mut _)),
                None,
                None,
            )
            .unwrap_or_default()
        };
        self.controls.push(Control { hwnd, id, page, rect, title_font: false });
        hwnd
    }

    fn label(&mut self, page: usize, text: &str, id: i32, rect: (i32, i32, i32, i32)) -> HWND {
        self.add(Some(page), w!("STATIC"), text, WINDOW_STYLE(0), id, rect)
    }

    fn checkbox(&mut self, page: usize, text: &str, id: i32, rect: (i32, i32, i32, i32)) -> HWND {
        self.add(Some(page), w!("BUTTON"), text, WS_TABSTOP | WINDOW_STYLE(BS_AUTOCHECKBOX as u32), id, rect)
    }

    fn button(&mut self, page: usize, text: &str, id: i32, rect: (i32, i32, i32, i32)) -> HWND {
        self.add(Some(page), w!("BUTTON"), text, WS_TABSTOP | WINDOW_STYLE(BS_PUSHBUTTON as u32), id, rect)
    }

    fn combo(&mut self, page: usize, id: i32, rect: (i32, i32, i32, i32), items: &[&str]) -> HWND {
        let h = self.add(Some(page), WC_COMBOBOXW, "", WS_TABSTOP | WS_VSCROLL | WINDOW_STYLE(CBS_DROPDOWNLIST as u32), id, rect);
        for item in items {
            let t = wide(item);
            unsafe {
                SendMessageW(h, CB_ADDSTRING, Some(WPARAM(0)), Some(LPARAM(t.pcwstr().0 as isize)));
            }
        }
        h
    }

    fn slider(&mut self, page: usize, id: i32, rect: (i32, i32, i32, i32), min: i32, max: i32) -> HWND {
        let h = self.add(Some(page), TRACKBAR_CLASSW, "", WS_TABSTOP | WINDOW_STYLE(TBS_NOTICKS), id, rect);
        unsafe {
            SendMessageW(h, TBM_SETRANGEMIN, Some(WPARAM(0)), Some(LPARAM(min as isize)));
            SendMessageW(h, TBM_SETRANGEMAX, Some(WPARAM(1)), Some(LPARAM(max as isize)));
        }
        h
    }

    fn meter(&mut self, page: usize, id: i32, rect: (i32, i32, i32, i32)) -> HWND {
        let h = self.add(Some(page), PROGRESS_CLASSW, "", WINDOW_STYLE(PBS_SMOOTH), id, rect);
        unsafe {
            SendMessageW(h, PBM_SETRANGE32, Some(WPARAM(0)), Some(LPARAM(1000)));
        }
        h
    }

    fn build(&mut self, app: &App) {
        let tab = self.add(None, WC_TABCONTROLW, "", WS_TABSTOP | WS_CLIPSIBLINGS, ID_TAB, (12, 12, WIDTH - 24, HEIGHT - 24));
        for (i, name) in PAGES.iter().enumerate() {
            let mut text = wide(name).as_slice_with_nul().to_vec();
            let item = TCITEMW { mask: TCIF_TEXT, pszText: windows::core::PWSTR(text.as_mut_ptr()), ..Default::default() };
            unsafe {
                SendMessageW(tab, TCM_INSERTITEMW, Some(WPARAM(i)), Some(LPARAM(&item as *const _ as isize)));
            }
        }
        let x = 32;
        let y = 52;
        let full = WIDTH - 64;

        // Geral
        self.label(0, "Duração do buffer", ID_STATIC, (x, y, full, 20));
        self.slider(0, ID_BUFFER, (x - 4, y + 22, 380, 30), 0, BUFFER_STEPS.len() as i32 - 1);
        self.label(0, "", ID_BUFFER_LABEL, (x + 390, y + 28, 100, 20));
        self.label(0, "Armazenamento", ID_STATIC, (x, y + 66, full, 20));
        let modes: Vec<&str> = StorageMode::ALL.iter().map(|m| m.display_name()).collect();
        self.combo(0, ID_STORAGE, (x, y + 88, 280, 200), &modes);
        self.label(0, "", ID_STORAGE_INFO, (x, y + 120, full, 36));
        self.checkbox(0, "Captura ativada", ID_ENABLED, (x, y + 166, full, 22));
        self.checkbox(0, "Iniciar com o Windows", ID_AUTOSTART, (x, y + 192, full, 22));
        self.label(0, "", ID_AUTOSTART_INFO, (x + 20, y + 216, full - 20, 20));
        self.label(0, "", ID_AVAILABLE, (x, y + 252, full, 20));
        self.button(0, "Limpar buffer", ID_CLEAR, (x, y + 280, 140, 28));

        // Áudio
        self.checkbox(1, "Capturar o áudio do sistema", ID_CAPTURE_SYSTEM, (x, y, full, 22));
        self.label(1, "", ID_SYSTEM_STATUS, (x + 20, y + 26, 300, 36));
        self.meter(1, ID_SYSTEM_LEVEL, (x + 330, y + 28, 150, 12));
        self.label(1, "Volume do sistema na exportação", ID_STATIC, (x + 20, y + 64, 300, 20));
        self.slider(1, ID_SYSTEM_GAIN, (x + 16, y + 84, 360, 30), 0, 200);
        self.label(1, "", ID_SYSTEM_GAIN_LABEL, (x + 390, y + 90, 80, 20));
        self.checkbox(1, "Capturar o microfone", ID_CAPTURE_MIC, (x, y + 130, full, 22));
        self.combo(1, ID_MIC_DEVICE, (x + 20, y + 156, 400, 240), &[]);
        self.label(1, "", ID_MIC_STATUS, (x + 20, y + 188, 300, 36));
        self.meter(1, ID_MIC_LEVEL, (x + 330, y + 190, 150, 12));
        self.button(1, "Abrir configurações de privacidade…", ID_MIC_PRIVACY, (x + 20, y + 226, 270, 28));
        self.label(1, "Volume do microfone na exportação", ID_STATIC, (x + 20, y + 264, 300, 20));
        self.slider(1, ID_MIC_GAIN, (x + 16, y + 284, 360, 30), 0, 200);
        self.label(1, "", ID_MIC_GAIN_LABEL, (x + 390, y + 290, 80, 20));

        // Exportação
        self.label(2, "Formato", ID_STATIC, (x, y, full, 20));
        let formats: Vec<&str> = ExportFormat::ALL.iter().map(|f| f.display_name()).collect();
        self.combo(2, ID_FORMAT, (x, y + 22, 280, 200), &formats);
        self.label(2, "Conteúdo", ID_STATIC, (x, y + 60, full, 20));
        let contents: Vec<&str> = ExportContent::ALL.iter().map(|c| c.display_name()).collect();
        self.combo(2, ID_CONTENT, (x, y + 82, 280, 200), &contents);
        self.label(2, "Pasta das gravações", ID_STATIC, (x, y + 122, full, 20));
        self.add(Some(2), w!("EDIT"), "", WS_TABSTOP | WS_BORDER | WINDOW_STYLE((ES_READONLY | ES_AUTOHSCROLL) as u32), ID_FOLDER, (x, y + 144, 370, 24));
        self.button(2, "Escolher…", ID_FOLDER_CHOOSE, (x + 380, y + 142, 110, 28));
        self.button(2, "Abrir pasta", ID_FOLDER_OPEN, (x, y + 176, 140, 28));
        self.checkbox(2, "Mostrar no Explorador depois de salvar", ID_REVEAL, (x, y + 218, full, 22));
        self.label(
            2,
            "Nomes: rehear AAAA-MM-DD HH-mm-ss - Mix / - Sistema / - Microfone.\nO volume por fonte e o limitador (-1 dBFS) são aplicados ao exportar.",
            ID_STATIC,
            (x, y + 254, full, 40),
        );

        // Atalhos
        self.label(
            PAGE_SHORTCUTS,
            "Atalhos globais. Clique no campo e pressione a combinação (Ctrl, Alt ou Shift + tecla). Os atalhos ficam pausados enquanto esta aba está aberta.",
            ID_STATIC,
            (x, y, full, 36),
        );
        for (i, action) in HotKeyAction::ALL.iter().enumerate() {
            let row = y + 48 + i as i32 * 34;
            self.label(PAGE_SHORTCUTS, action.title(), ID_STATIC, (x, row + 4, 190, 20));
            let h = self.add(Some(PAGE_SHORTCUTS), HOTKEY_CLASSW, "", WS_TABSTOP | WS_BORDER, ID_HK_BASE + i as i32, (x + 196, row, 180, 24));
            unsafe {
                // Invalid combinations (no modifier, Shift only) become Ctrl+Alt+key.
                SendMessageW(
                    h,
                    HKM_SETRULES,
                    Some(WPARAM((HKCOMB_NONE | HKCOMB_S) as usize)),
                    Some(LPARAM((HOTKEYF_CONTROL | HOTKEYF_ALT) as isize)),
                );
            }
            self.label(PAGE_SHORTCUTS, "", ID_HK_WARN_BASE + i as i32, (x + 386, row + 4, 110, 20));
        }
        self.button(PAGE_SHORTCUTS, "Aplicar", ID_HK_APPLY, (x, y + 228, 110, 28));
        self.button(PAGE_SHORTCUTS, "Restaurar padrões", ID_HK_DEFAULTS, (x + 120, y + 228, 150, 28));
        self.label(PAGE_SHORTCUTS, "Para remover um atalho, apague o campo com Backspace.", ID_HK_INFO, (x, y + 268, full, 20));

        // Sobre
        let icon_hwnd = self.add(Some(4), w!("STATIC"), "", WINDOW_STYLE(SS_ICON.0 | SS_CENTER.0), ID_ABOUT_ICON, (WIDTH / 2 - 40, y + 8, 80, 80));
        let name = self.add(Some(4), w!("STATIC"), "rehear.", WINDOW_STYLE(SS_CENTER.0), ID_ABOUT_NAME, (x, y + 96, full, 44));
        let _ = name;
        if let Some(c) = self.controls.last_mut() {
            c.title_font = true;
        }
        self.add(Some(4), w!("STATIC"), "Hear what just happened.", WINDOW_STYLE(SS_CENTER.0), ID_STATIC, (x, y + 142, full, 20));
        self.add(
            Some(4),
            w!("STATIC"),
            &format!("Versão {}", env!("CARGO_PKG_VERSION")),
            WINDOW_STYLE(SS_CENTER.0),
            ID_STATIC,
            (x, y + 168, full, 20),
        );
        self.add(
            Some(4),
            w!("STATIC"),
            "Tudo local: sem rede, sem conta, sem telemetria.\nGuarda os últimos minutos do áudio do sistema e do microfone;\no que não é salvo expira.",
            WINDOW_STYLE(SS_CENTER.0),
            ID_STATIC,
            (x, y + 204, full, 60),
        );
        self.icon_control_set(icon_hwnd, app);
    }

    fn icon_control_set(&mut self, h: HWND, app: &App) {
        unsafe {
            let size = self.scale(64);
            if let Ok(icon) = LoadImageW(Some(app.hinstance), PCWSTR(IDI_APP as usize as *const u16), IMAGE_ICON, size, size, LR_DEFAULTCOLOR) {
                if !self.icon.is_invalid() {
                    let _ = DestroyIcon(self.icon);
                }
                self.icon = HICON(icon.0);
                SendMessageW(h, STM_SETICON, Some(WPARAM(self.icon.0 as usize)), Some(LPARAM(0)));
            }
        }
    }

    fn resize_to_dpi(&self, suggested: Option<&RECT>) {
        unsafe {
            if let Some(r) = suggested {
                let _ = SetWindowPos(self.hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                return;
            }
            let mut r = RECT { left: 0, top: 0, right: self.scale(WIDTH), bottom: self.scale(HEIGHT) };
            let _ = AdjustWindowRectExForDpi(&mut r, WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX, false, WS_EX_CONTROLPARENT, self.dpi);
            let _ = SetWindowPos(self.hwnd, None, 0, 0, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOMOVE | SWP_NOACTIVATE);
        }
    }

    fn layout(&self) {
        unsafe {
            for c in &self.controls {
                let (x, y, w, h) = c.rect;
                let _ = SetWindowPos(c.hwnd, None, self.scale(x), self.scale(y), self.scale(w), self.scale(h), SWP_NOZORDER | SWP_NOACTIVATE);
                let font = if c.title_font { self.title_font } else { self.font };
                SendMessageW(c.hwnd, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
            }
            // The tab control must stay behind the page controls.
            if let Some(tab) = self.control(ID_TAB) {
                let _ = SetWindowPos(tab, Some(HWND_BOTTOM), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
        }
    }

    fn control(&self, id: i32) -> Option<HWND> {
        self.controls.iter().find(|c| c.id == id).map(|c| c.hwnd)
    }

    fn show_page(&mut self, page: usize) {
        self.page = page;
        unsafe {
            for c in &self.controls {
                if let Some(p) = c.page {
                    let _ = ShowWindow(c.hwnd, if p == page { SW_SHOW } else { SW_HIDE });
                } else {
                    let _ = ShowWindow(c.hwnd, SW_SHOW);
                }
            }
        }
    }

    fn set_text(&mut self, id: i32, text: &str) {
        if self.cached_text.get(&id).map(|t| t == text).unwrap_or(false) {
            return;
        }
        self.cached_text.insert(id, text.to_string());
        if let Some(h) = self.control(id) {
            let t = wide(text);
            unsafe {
                let _ = SetWindowTextW(h, t.pcwstr());
            }
        }
    }

    fn set_check(&self, id: i32, on: bool) {
        if let Some(h) = self.control(id) {
            unsafe {
                SendMessageW(h, BM_SETCHECK, Some(WPARAM(if on { BST_CHECKED.0 as usize } else { 0 })), Some(LPARAM(0)));
            }
        }
    }

    fn set_combo(&self, id: i32, index: usize) {
        if let Some(h) = self.control(id) {
            unsafe {
                SendMessageW(h, CB_SETCURSEL, Some(WPARAM(index)), Some(LPARAM(0)));
            }
        }
    }

    fn set_slider(&self, id: i32, value: i32) {
        if let Some(h) = self.control(id) {
            unsafe {
                SendMessageW(h, TBM_SETPOS, Some(WPARAM(1)), Some(LPARAM(value as isize)));
            }
        }
    }

    fn set_enabled(&self, id: i32, enabled: bool) {
        if let Some(h) = self.control(id) {
            unsafe {
                let _ = EnableWindow(h, enabled);
            }
        }
    }

    fn set_visible(&self, id: i32, visible: bool) {
        if let Some(c) = self.controls.iter().find(|c| c.id == id) {
            let on_page = c.page.map_or(true, |p| p == self.page);
            unsafe {
                let _ = ShowWindow(c.hwnd, if visible && on_page { SW_SHOW } else { SW_HIDE });
            }
        }
    }

    fn set_hotkey(&self, index: usize, combo: Option<KeyCombo>) {
        let Some(h) = self.control(ID_HK_BASE + index as i32) else { return };
        let value = combo.map_or(0, |c| {
            let mut f = 0u32;
            if c.modifiers & MOD_SHIFT.0 != 0 {
                f |= HOTKEYF_SHIFT;
            }
            if c.modifiers & MOD_CONTROL.0 != 0 {
                f |= HOTKEYF_CONTROL;
            }
            if c.modifiers & MOD_ALT.0 != 0 {
                f |= HOTKEYF_ALT;
            }
            (c.key & 0xFF) | (f << 8)
        });
        unsafe {
            SendMessageW(h, HKM_SETHOTKEY, Some(WPARAM(value as usize)), Some(LPARAM(0)));
        }
    }

    fn get_hotkey(&self, index: usize) -> Option<KeyCombo> {
        let h = self.control(ID_HK_BASE + index as i32)?;
        let v = unsafe { SendMessageW(h, HKM_GETHOTKEY, Some(WPARAM(0)), Some(LPARAM(0))) }.0 as u32;
        let key = v & 0xFF;
        if key == 0 {
            return None;
        }
        let f = (v >> 8) & 0xFF;
        let mut m = 0u32;
        if f & HOTKEYF_SHIFT != 0 {
            m |= MOD_SHIFT.0;
        }
        if f & HOTKEYF_CONTROL != 0 {
            m |= MOD_CONTROL.0;
        }
        if f & HOTKEYF_ALT != 0 {
            m |= MOD_ALT.0;
        }
        Some(KeyCombo { modifiers: m, key })
    }

    /// Fills every control from the settings.
    fn load_values(&mut self, app: &App) {
        let s = &app.settings;
        let step = BUFFER_STEPS
            .iter()
            .enumerate()
            .min_by(|a, b| (a.1 - s.buffer_seconds).abs().partial_cmp(&(b.1 - s.buffer_seconds).abs()).unwrap())
            .map(|(i, _)| i)
            .unwrap_or(3);
        self.set_slider(ID_BUFFER, step as i32);
        self.set_text(ID_BUFFER_LABEL, &format::buffer_length(s.buffer_seconds));
        self.set_combo(ID_STORAGE, StorageMode::ALL.iter().position(|m| *m == s.storage_mode).unwrap_or(0));
        self.set_check(ID_ENABLED, s.capture_enabled);
        self.set_check(ID_AUTOSTART, autostart::is_enabled());
        self.set_check(ID_CAPTURE_SYSTEM, s.capture_system);
        self.set_check(ID_CAPTURE_MIC, s.capture_microphone);
        self.set_slider(ID_SYSTEM_GAIN, (s.system_gain * 100.0).round() as i32);
        self.set_slider(ID_MIC_GAIN, (s.microphone_gain * 100.0).round() as i32);
        self.set_text(ID_SYSTEM_GAIN_LABEL, &format::percent(s.system_gain));
        self.set_text(ID_MIC_GAIN_LABEL, &format::percent(s.microphone_gain));
        self.set_combo(ID_FORMAT, ExportFormat::ALL.iter().position(|f| *f == s.export_format).unwrap_or(0));
        self.set_combo(ID_CONTENT, ExportContent::ALL.iter().position(|c| *c == s.export_content).unwrap_or(0));
        self.set_text(ID_FOLDER, &s.export_folder.to_string_lossy());
        self.set_check(ID_REVEAL, s.reveal_after_export);
        for (i, action) in HotKeyAction::ALL.iter().enumerate() {
            self.set_hotkey(i, s.hotkeys.get(action).copied());
        }
        self.mic_ids.clear(); // forces the device list to be rebuilt
        self.refresh_status(&app.snapshot, app.available_seconds, &app.settings, &app.hotkeys.failed);
    }

    fn rebuild_mic_list(&mut self, snapshot: &CaptureSnapshot, selected: &Option<String>) {
        let mut ids: Vec<Option<String>> = vec![None];
        let mut names: Vec<String> = vec!["Padrão do sistema".into()];
        for d in &snapshot.input_devices {
            ids.push(Some(d.id.clone()));
            names.push(d.name.clone());
        }
        if let Some(sel) = selected {
            if !ids.iter().any(|i| i.as_deref() == Some(sel.as_str())) {
                ids.push(Some(sel.clone()));
                names.push("Microfone selecionado (desconectado)".into());
            }
        }
        if ids == self.mic_ids {
            return;
        }
        let Some(h) = self.control(ID_MIC_DEVICE) else { return };
        unsafe {
            SendMessageW(h, CB_RESETCONTENT, Some(WPARAM(0)), Some(LPARAM(0)));
            for n in &names {
                let t = wide(n);
                SendMessageW(h, CB_ADDSTRING, Some(WPARAM(0)), Some(LPARAM(t.pcwstr().0 as isize)));
            }
        }
        let index = ids.iter().position(|i| i == selected).unwrap_or(0);
        self.mic_ids = ids;
        self.set_combo(ID_MIC_DEVICE, index);
    }

    /// Dynamic parts: states, levels, device list, storage use, conflicts.
    pub fn refresh_status(&mut self, snapshot: &CaptureSnapshot, available: f64, settings: &Settings, failed: &BTreeSet<HotKeyAction>) {
        let system = match &snapshot.system {
            SourceState::Running => {
                if snapshot.process_loopback {
                    "Gravando (todos os apps, exceto o rehear.)".to_string()
                } else {
                    "Gravando (saída padrão)".to_string()
                }
            }
            other => other.label(),
        };
        self.set_text(ID_SYSTEM_STATUS, &system);
        let mic = match &snapshot.microphone {
            SourceState::Running => {
                let name = snapshot
                    .active_microphone_id
                    .as_ref()
                    .and_then(|id| snapshot.input_devices.iter().find(|d| &d.id == id))
                    .map(|d| d.name.clone())
                    .unwrap_or_default();
                if name.is_empty() {
                    "Gravando".to_string()
                } else {
                    format!("Gravando: {name}")
                }
            }
            other => other.label(),
        };
        self.set_text(ID_MIC_STATUS, &mic);
        self.set_visible(ID_MIC_PRIVACY, snapshot.microphone == SourceState::PermissionDenied);
        self.rebuild_mic_list(snapshot, &settings.microphone_id);
        self.set_enabled(ID_MIC_DEVICE, settings.capture_microphone);

        let bytes = snapshot.system_status.stored_bytes + snapshot.microphone_status.stored_bytes;
        let resolved = settings.storage_mode.resolved(settings.buffer_seconds);
        let place = if resolved == StorageMode::Disk { "disco" } else { "RAM" };
        let mut info = format!("Em uso: {} ({place})", format::bytes(bytes));
        if settings.storage_mode == StorageMode::Automatic {
            info.push_str(&format!(" · automático: RAM até {} min, disco acima disso", (AUTOMATIC_RAM_LIMIT_SECONDS / 60.0) as i64));
        }
        self.set_text(ID_STORAGE_INFO, &info);
        self.set_text(ID_AVAILABLE, &format!("Disponível no buffer: {}", format::duration(available)));
        let elsewhere = autostart::points_elsewhere();
        self.set_text(ID_AUTOSTART_INFO, if elsewhere { "A entrada atual aponta para outra cópia do rehear.exe." } else { "" });
        for (i, action) in HotKeyAction::ALL.iter().enumerate() {
            let text = if failed.contains(action) { "⚠ em uso por outro app" } else { "" };
            self.set_text(ID_HK_WARN_BASE + i as i32, text);
        }
        self.update_levels(snapshot);
    }

    fn update_levels(&self, snapshot: &CaptureSnapshot) {
        let set = |id: i32, peak: f32, running: bool| {
            if let Some(h) = self.control(id) {
                let v = if running { (app::level_fraction(peak) * 1000.0) as usize } else { 0 };
                unsafe {
                    SendMessageW(h, PBM_SETPOS, Some(WPARAM(v)), Some(LPARAM(0)));
                }
            }
        };
        set(ID_SYSTEM_LEVEL, snapshot.system_status.peak_level, snapshot.system.is_running());
        set(ID_MIC_LEVEL, snapshot.microphone_status.peak_level, snapshot.microphone.is_running());
    }

    fn dpi_changed(&mut self, dpi: u32, suggested: &RECT, app: &App) {
        self.dpi = dpi.max(96);
        self.create_fonts();
        self.resize_to_dpi(Some(suggested));
        self.layout();
        if let Some(h) = self.control(ID_ABOUT_ICON) {
            self.icon_control_set(h, app);
        }
    }
}

impl Drop for SettingsWindow {
    fn drop(&mut self) {
        unsafe {
            if !self.font.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(self.font.0));
            }
            if !self.title_font.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(self.title_font.0));
            }
            if !self.icon.is_invalid() {
                let _ = DestroyIcon(self.icon);
            }
        }
    }
}

fn center_on_screen(hwnd: HWND) {
    unsafe {
        let mut r = RECT::default();
        let _ = GetWindowRect(hwnd, &mut r);
        let mut work = RECT::default();
        let _ = SystemParametersInfoW(SPI_GETWORKAREA, 0, Some(&mut work as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
        let w = r.right - r.left;
        let h = r.bottom - r.top;
        let x = work.left + ((work.right - work.left) - w) / 2;
        let y = work.top + ((work.bottom - work.top) - h) / 2;
        let _ = SetWindowPos(hwnd, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER);
    }
}

// MARK: - Events

fn combo_index(hwnd: HWND) -> usize {
    unsafe { SendMessageW(hwnd, CB_GETCURSEL, Some(WPARAM(0)), Some(LPARAM(0))).0.max(0) as usize }
}

fn checked(hwnd: HWND) -> bool {
    unsafe { SendMessageW(hwnd, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 as u32 == BST_CHECKED.0 }
}

fn slider_pos(hwnd: HWND) -> i32 {
    unsafe { SendMessageW(hwnd, TBM_GETPOS, Some(WPARAM(0)), Some(LPARAM(0))).0 as i32 }
}

fn apply_hotkeys(app: &mut App) {
    let Some(win) = app.settings_window.as_ref() else { return };
    let mut map = std::collections::BTreeMap::new();
    for (i, action) in HotKeyAction::ALL.iter().enumerate() {
        if let Some(c) = win.get_hotkey(i) {
            map.insert(*action, c);
        }
    }
    if map != app.settings.hotkeys {
        app.settings.hotkeys = map;
        app.settings_changed();
    }
}

fn on_command(app: &mut App, id: i32, code: u32, control: HWND) -> Option<Pending> {
    match (id, code) {
        (ID_STORAGE, CBN_SELCHANGE) => {
            app.settings.storage_mode = StorageMode::ALL[combo_index(control).min(2)];
            app.settings_changed();
        }
        (ID_ENABLED, BN_CLICKED) => {
            app.settings.capture_enabled = checked(control);
            app.settings_changed();
        }
        (ID_AUTOSTART, BN_CLICKED) => {
            if let Err(e) = autostart::set_enabled(checked(control)) {
                log::error!("autostart: {e}");
            }
            if let Some(w) = app.settings_window.as_ref() {
                w.set_check(ID_AUTOSTART, autostart::is_enabled());
            }
        }
        (ID_CLEAR, BN_CLICKED) => app.clear_buffer(),
        (ID_CAPTURE_SYSTEM, BN_CLICKED) => {
            app.settings.capture_system = checked(control);
            app.settings_changed();
        }
        (ID_CAPTURE_MIC, BN_CLICKED) => {
            app.settings.capture_microphone = checked(control);
            app.settings_changed();
        }
        (ID_MIC_DEVICE, CBN_SELCHANGE) => {
            let index = combo_index(control);
            let id = app.settings_window.as_ref().and_then(|w| w.mic_ids.get(index).cloned()).flatten();
            if id != app.settings.microphone_id {
                app.settings.microphone_id = id;
                app.settings_changed();
            }
        }
        (ID_MIC_PRIVACY, BN_CLICKED) => app::open_microphone_privacy(),
        (ID_FORMAT, CBN_SELCHANGE) => {
            app.settings.export_format = ExportFormat::ALL[combo_index(control).min(1)];
            app.settings_changed();
        }
        (ID_CONTENT, CBN_SELCHANGE) => {
            app.settings.export_content = ExportContent::ALL[combo_index(control).min(2)];
            app.settings_changed();
        }
        (ID_FOLDER_CHOOSE, BN_CLICKED) => return Some(Pending::ChooseFolder(app.settings.export_folder.clone())),
        (ID_FOLDER_OPEN, BN_CLICKED) => app.open_export_folder(),
        (ID_REVEAL, BN_CLICKED) => {
            app.settings.reveal_after_export = checked(control);
            app.settings_changed();
        }
        (ID_HK_APPLY, BN_CLICKED) => apply_hotkeys(app),
        (ID_HK_DEFAULTS, BN_CLICKED) => {
            app.settings.hotkeys = hotkeys::defaults();
            if let Some(w) = app.settings_window.as_ref() {
                for (i, action) in HotKeyAction::ALL.iter().enumerate() {
                    w.set_hotkey(i, app.settings.hotkeys.get(action).copied());
                }
            }
            app.settings_changed();
        }
        _ => {}
    }
    None
}

/// Trackbar notification code sent while the thumb is dragged.
const TB_THUMBTRACK: u32 = 5;

fn on_scroll(app: &mut App, control: HWND, code: u32) {
    // While dragging only the label follows; settings are applied when the drag ends.
    let dragging = code == TB_THUMBTRACK;
    let Some(win) = app.settings_window.as_ref() else { return };
    let id = win.controls.iter().find(|c| c.hwnd == control).map(|c| c.id);
    let pos = slider_pos(control);
    match id {
        Some(ID_BUFFER) => {
            let seconds = BUFFER_STEPS[pos.clamp(0, BUFFER_STEPS.len() as i32 - 1) as usize];
            if seconds != app.settings.buffer_seconds {
                app.settings.buffer_seconds = seconds;
                if let Some(w) = app.settings_window.as_mut() {
                    w.set_text(ID_BUFFER_LABEL, &format::buffer_length(seconds));
                }
            }
            if !dragging {
                app.settings_changed();
            }
        }
        Some(ID_SYSTEM_GAIN) => {
            app.settings.system_gain = pos as f64 / 100.0;
            if let Some(w) = app.settings_window.as_mut() {
                w.set_text(ID_SYSTEM_GAIN_LABEL, &format::percent(app.settings.system_gain));
            }
            if !dragging {
                app.settings_changed();
            }
        }
        Some(ID_MIC_GAIN) => {
            app.settings.microphone_gain = pos as f64 / 100.0;
            if let Some(w) = app.settings_window.as_mut() {
                w.set_text(ID_MIC_GAIN_LABEL, &format::percent(app.settings.microphone_gain));
            }
            if !dragging {
                app.settings_changed();
            }
        }
        _ => {}
    }
}

fn on_tab_change(app: &mut App) {
    let Some(win) = app.settings_window.as_ref() else { return };
    let Some(tab) = win.control(ID_TAB) else { return };
    let page = unsafe { SendMessageW(tab, TCM_GETCURSEL, Some(WPARAM(0)), Some(LPARAM(0))) }.0.max(0) as usize;
    let previous = win.page;
    if previous == PAGE_SHORTCUTS && page != PAGE_SHORTCUTS {
        apply_hotkeys(app);
        app.hotkeys.resume();
        let failed = app.hotkeys.failed.clone();
        let (snapshot, available, settings) = (app.snapshot.clone(), app.available_seconds, app.settings.clone());
        if let Some(w) = app.settings_window.as_mut() {
            w.refresh_status(&snapshot, available, &settings, &failed);
        }
    }
    if page == PAGE_SHORTCUTS {
        // Release the shortcuts so the hot-key fields can record them.
        app.hotkeys.suspend();
    }
    if let Some(w) = app.settings_window.as_mut() {
        w.show_page(page);
        // Re-apply visibility of conditional controls on the new page.
        let denied = app.snapshot.microphone == SourceState::PermissionDenied;
        w.set_visible(ID_MIC_PRIVACY, denied);
    }
}

enum Pending {
    ChooseFolder(std::path::PathBuf),
}

/// Folder picker (`IFileOpenDialog` with `FOS_PICKFOLDERS`). Runs a modal loop, so it is
/// called without holding the app state.
fn choose_folder(owner: HWND, current: &std::path::Path) -> Option<std::path::PathBuf> {
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let options = dialog.GetOptions().ok()?;
        dialog.SetOptions(options | FOS_PICKFOLDERS).ok()?;
        let _ = dialog.SetTitle(w!("Pasta das gravações do rehear."));
        let _ = std::fs::create_dir_all(current);
        let path = wide(current.as_os_str());
        if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(path.pcwstr(), None) {
            let _ = dialog.SetFolder(&item);
        }
        dialog.Show(Some(owner)).ok()?;
        let item = dialog.GetResult().ok()?;
        let p = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = take_co_path(p);
        let _ = item.cast::<IShellItem>();
        Some(path)
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match std::panic::catch_unwind(|| wndproc_inner(hwnd, msg, wparam, lparam)) {
        Ok(r) => r,
        Err(_) => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn wndproc_inner(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as i32;
            let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
            let control = HWND(lparam.0 as *mut _);
            if let Some(Some(Pending::ChooseFolder(current))) = with_app(|app| on_command(app, id, code, control)) {
                if let Some(folder) = choose_folder(hwnd, &current) {
                    with_app(|app| {
                        app.settings.export_folder = folder;
                        if let Some(w) = app.settings_window.as_mut() {
                            w.set_text(ID_FOLDER, &app.settings.export_folder.to_string_lossy());
                        }
                        app.settings_changed();
                    });
                }
            }
            LRESULT(0)
        }
        WM_HSCROLL => {
            let control = HWND(lparam.0 as *mut _);
            let code = (wparam.0 & 0xFFFF) as u32;
            with_app(|app| on_scroll(app, control, code));
            LRESULT(0)
        }
        WM_NOTIFY => {
            let header = &*(lparam.0 as *const NMHDR);
            if header.idFrom == ID_TAB as usize && header.code == TCN_SELCHANGE {
                with_app(on_tab_change);
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_LEVELS => {
            with_app(|app| {
                let snapshot = app.controller.snapshot();
                if let Some(w) = app.settings_window.as_ref() {
                    w.update_levels(&snapshot);
                }
            });
            LRESULT(0)
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
            // Page controls sit on the white tab body: paint them with the window colour.
            let hdc = HDC(wparam.0 as *mut _);
            SetBkColor(hdc, COLORREF(GetSysColor(COLOR_WINDOW)));
            SetTextColor(hdc, COLORREF(GetSysColor(COLOR_WINDOWTEXT)));
            LRESULT(GetSysColorBrush(COLOR_WINDOW).0 as isize)
        }
        WM_DPICHANGED => {
            let dpi = (wparam.0 & 0xFFFF) as u32;
            let suggested = *(lparam.0 as *const RECT);
            with_app(|app| {
                if let Some(mut w) = app.settings_window.take() {
                    w.dpi_changed(dpi, &suggested, app);
                    app.settings_window = Some(w);
                }
            });
            LRESULT(0)
        }
        WM_CLOSE => {
            with_app(|app| {
                if app.settings_window.as_ref().is_some_and(|w| w.page == PAGE_SHORTCUTS) {
                    apply_hotkeys(app);
                }
            });
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = KillTimer(Some(hwnd), TIMER_LEVELS);
            app::settings_closed();
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

