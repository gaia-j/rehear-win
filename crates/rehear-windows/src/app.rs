//! Application: hidden top-level window (tray callbacks, hot keys, power and theme
//! broadcasts), tray menu and actions (port of `AppModel.swift`).
//!
//! Everything here runs on the UI thread (STA). The app state lives in a thread-local
//! `RefCell`; window procedures borrow it for short, non-reentrant sections and release
//! it before anything that runs a modal loop (menus, dialogs, message boxes).

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rehear_core::export::{ExportContent, ExportFormat, ExportRange, ExportRequest};
use rehear_core::format;
use rehear_core::session::SessionStorage;
use rehear_core::settings::{HotKeyAction, Settings};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS, HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::HBRUSH;
use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Controls::{
    InitCommonControlsEx, ICC_BAR_CLASSES, ICC_HOTKEY_CLASS, ICC_PROGRESS_CLASS, ICC_STANDARD_CLASSES, ICC_TAB_CLASSES, ICC_WIN95_CLASSES,
    INITCOMMONCONTROLSEX,
};
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::controller::{CaptureConfiguration, CaptureController, CaptureSnapshot, ExportOutcome, SourceState, WM_APP_EXPORT_DONE, WM_APP_STATE};
use crate::hotkeys::{self, HotKeys};
use crate::log;
use crate::mf;
use crate::paths;
use crate::resources::{TrayGlyph, IDI_APP};
use crate::settings_window::SettingsWindow;
use crate::theme;
use crate::tray::{Tray, WM_APP_TRAY};
use crate::util::{loword, w as wide, SendHwnd};

const CLASS_NAME: PCWSTR = w!("rehear.hidden-window");
const TIMER_STATUS: usize = 1;
const TIMER_SAVED: usize = 2;

// Menu command ids.
const ID_SAVE_30: u16 = 1001;
const ID_SAVE_60: u16 = 1002;
const ID_SAVE_300: u16 = 1003;
const ID_SAVE_ALL: u16 = 1004;
const ID_TOGGLE: u16 = 1010;
const ID_SETTINGS: u16 = 1011;
const ID_OPEN_FOLDER: u16 = 1012;
const ID_REVEAL_LAST: u16 = 1013;
const ID_QUIT: u16 = 1014;
const ID_FORMAT_M4A: u16 = 1020;
const ID_FORMAT_WAV: u16 = 1021;
const ID_CONTENT_MIXED: u16 = 1030;
const ID_CONTENT_SEPARATE: u16 = 1031;
const ID_CONTENT_BOTH: u16 = 1032;
const ID_MIC_PRIVACY: u16 = 1040;
const ID_INFO: u16 = 1099;

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

/// Runs `f` with the app state, unless it is already borrowed (re-entrant message).
pub fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|cell| match cell.try_borrow_mut() {
        Ok(mut guard) => guard.as_mut().map(f),
        Err(_) => None,
    })
}

pub struct App {
    pub hwnd: HWND,
    pub hinstance: HINSTANCE,
    pub settings: Settings,
    settings_path: PathBuf,
    pub controller: Arc<CaptureController>,
    pub snapshot: CaptureSnapshot,
    tray: Tray,
    pub hotkeys: HotKeys,
    pub light_taskbar: bool,
    pub available_seconds: f64,
    is_exporting: bool,
    just_saved: bool,
    pub last_message: Option<String>,
    pub last_failed: bool,
    last_files: Vec<PathBuf>,
    pub settings_window: Option<SettingsWindow>,
    taskbar_created: u32,
    status_interval: u32,
    last_system_signal: Instant,
    pub system_silent_for_long: bool,
    did_shutdown: bool,
}

impl App {
    fn capture_configuration(&self) -> CaptureConfiguration {
        configuration_from(&self.settings)
    }

    // MARK: Derived state

    fn is_capturing(&self) -> bool {
        self.snapshot.system.is_running() || self.snapshot.microphone.is_running()
    }

    pub fn has_problem(&self) -> bool {
        matches!(self.snapshot.system, SourceState::Unavailable(_))
            || matches!(self.snapshot.microphone, SourceState::Unavailable(_) | SourceState::PermissionDenied)
    }

    fn glyph(&self) -> TrayGlyph {
        if self.just_saved {
            TrayGlyph::Saved
        } else if self.is_exporting {
            TrayGlyph::Exporting
        } else if !self.settings.capture_enabled {
            TrayGlyph::Paused
        } else if self.has_problem() {
            TrayGlyph::Error
        } else {
            TrayGlyph::Normal
        }
    }

    fn tooltip(&self) -> String {
        if self.is_exporting {
            return "rehear. — salvando…".into();
        }
        if !self.settings.capture_enabled {
            return "rehear. — pausado".into();
        }
        let mut tip = if self.is_capturing() {
            format!("rehear. — {} disponíveis", format::duration(self.available_seconds))
        } else {
            "rehear. — sem captura".into()
        };
        if self.snapshot.microphone == SourceState::PermissionDenied {
            tip.push_str("\nMicrofone bloqueado pela privacidade");
        } else if let SourceState::Unavailable(m) = &self.snapshot.system {
            tip.push_str(&format!("\nSistema: {m}"));
        } else if let SourceState::Unavailable(m) = &self.snapshot.microphone {
            tip.push_str(&format!("\nMicrofone: {m}"));
        }
        tip
    }

    fn refresh_tray(&mut self) {
        let glyph = self.glyph();
        let tip = self.tooltip();
        self.tray.update(glyph, self.light_taskbar, &tip);
    }

    // MARK: Status

    fn refresh_status(&mut self) {
        self.snapshot = self.controller.snapshot();
        let s = &self.snapshot.system_status;
        let m = &self.snapshot.microphone_status;
        let latest = [s.latest_host, m.latest_host].into_iter().flatten().max();
        let earliest = [s.earliest_host, m.earliest_host].into_iter().flatten().min();
        let mut seconds = 0.0;
        if let (Some(l), Some(e)) = (latest, earliest) {
            seconds = self.settings.buffer_seconds.min(self.controller.clock.interval(l, e).max(0.0));
        }
        self.available_seconds = seconds.floor();
        if s.peak_level > 0.0001 {
            self.last_system_signal = Instant::now();
        }
        self.system_silent_for_long =
            self.snapshot.system.is_running() && self.last_system_signal.elapsed() > Duration::from_secs(120);
        self.refresh_tray();
        if let Some(w) = self.settings_window.as_mut() {
            w.refresh_status(&self.snapshot, self.available_seconds, &self.settings, &self.hotkeys.failed);
        }
        self.schedule_status_timer();
    }

    /// Adaptive status refresh: 1 s while the buffer is filling or a window is visible,
    /// 5 s otherwise (the tooltip does not change once the buffer is full). Coalescable
    /// with a generous tolerance.
    fn schedule_status_timer(&mut self) {
        let filling = self.available_seconds < self.settings.buffer_seconds - 1.0;
        let visible = self.settings_window.is_some();
        let interval = if filling || visible { 1000 } else { 5000 };
        if interval != self.status_interval {
            self.status_interval = interval;
            unsafe {
                SetCoalescableTimer(Some(self.hwnd), TIMER_STATUS, interval, None, interval / 2);
            }
        }
    }

    // MARK: Actions

    pub fn save(&mut self, range: ExportRange) {
        if self.is_exporting || self.controller.is_exporting() {
            return;
        }
        let t = unsafe { GetLocalTime() };
        let base_name = format::export_base_name(t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond);
        let mut request = ExportRequest::new(
            range,
            self.settings.export_format,
            self.settings.export_content,
            self.settings.buffer_seconds,
            self.settings.export_folder.clone(),
            base_name,
        );
        request.system_gain = self.settings.system_gain as f32;
        request.microphone_gain = self.settings.microphone_gain as f32;
        if self.controller.export(request) {
            self.is_exporting = true;
            self.last_failed = false;
            self.last_message = Some(format!("Exportando {}…", range.display_name().to_lowercase()));
            self.refresh_tray();
        }
    }

    fn export_finished(&mut self, outcome: ExportOutcome) {
        self.is_exporting = false;
        match outcome {
            Ok(result) => {
                self.last_message =
                    Some(format!("Salvo {} — {} arquivo(s)", format::duration(result.duration), result.files.len()));
                self.last_failed = false;
                self.last_files = result.files;
                self.just_saved = true;
                unsafe {
                    SetTimer(Some(self.hwnd), TIMER_SAVED, 2000, None);
                }
                if self.settings.reveal_after_export {
                    if let Some(f) = self.last_files.first().cloned() {
                        reveal(&f);
                    }
                }
            }
            Err(message) => {
                self.last_failed = true;
                self.last_message = Some(message.clone());
                unsafe {
                    let _ = MessageBeep(MB_ICONERROR);
                }
                self.tray.notify_error("rehear. — não foi possível salvar", &message);
            }
        }
        self.refresh_status();
    }

    pub fn toggle_capture(&mut self) {
        self.settings.capture_enabled = !self.settings.capture_enabled;
        self.settings_changed();
    }

    pub fn open_export_folder(&self) {
        let _ = std::fs::create_dir_all(&self.settings.export_folder);
        shell_open(&self.settings.export_folder.to_string_lossy());
    }

    fn reveal_last_export(&self) {
        match self.last_files.first() {
            Some(f) => reveal(f),
            None => self.open_export_folder(),
        }
    }

    pub fn clear_buffer(&mut self) {
        self.controller.clear_buffer();
        self.refresh_status();
    }

    /// Persists settings and pushes them to capture and shortcuts.
    pub fn settings_changed(&mut self) {
        if let Err(e) = self.settings.save(&self.settings_path) {
            log::error!("cannot save settings: {e}");
        }
        self.controller.apply(self.capture_configuration());
        self.hotkeys.configure(&self.settings.hotkeys);
        self.refresh_status();
    }

    pub fn set_ui_visible(&self, visible: bool) {
        self.controller.set_ui_visible(visible);
    }

    fn handle_hotkey(&mut self, action: HotKeyAction) {
        match action.export_range() {
            Some(range) => self.save(range),
            None => self.toggle_capture(),
        }
    }

    fn handle_command(&mut self, id: u16) -> Option<Deferred> {
        match id {
            ID_SAVE_30 => self.save(ExportRange::Last(30.0)),
            ID_SAVE_60 => self.save(ExportRange::Last(60.0)),
            ID_SAVE_300 => self.save(ExportRange::Last(300.0)),
            ID_SAVE_ALL => self.save(ExportRange::All),
            ID_TOGGLE => self.toggle_capture(),
            ID_SETTINGS => return Some(Deferred::OpenSettings),
            ID_OPEN_FOLDER => self.open_export_folder(),
            ID_REVEAL_LAST => self.reveal_last_export(),
            ID_QUIT => return Some(Deferred::Quit),
            ID_FORMAT_M4A | ID_FORMAT_WAV => {
                self.settings.export_format = if id == ID_FORMAT_M4A { ExportFormat::M4a } else { ExportFormat::Wav };
                self.settings_changed();
            }
            ID_CONTENT_MIXED | ID_CONTENT_SEPARATE | ID_CONTENT_BOTH => {
                self.settings.export_content = match id {
                    ID_CONTENT_MIXED => ExportContent::Mixed,
                    ID_CONTENT_SEPARATE => ExportContent::Separate,
                    _ => ExportContent::Both,
                };
                self.settings_changed();
            }
            ID_MIC_PRIVACY => open_microphone_privacy(),
            _ => {}
        }
        None
    }

    // MARK: Menu

    fn build_menu(&mut self) -> HMENU {
        self.refresh_status();
        unsafe {
            let menu = CreatePopupMenu().unwrap_or_default();
            let add = |flags: MENU_ITEM_FLAGS, id: u16, text: &str| {
                let t = wide(text);
                let _ = AppendMenuW(menu, flags, id as usize, t.pcwstr());
            };
            let sep = || {
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            };

            // Header: state and available duration.
            let header = if !self.settings.capture_enabled {
                "rehear. — captura pausada".to_string()
            } else if self.is_capturing() {
                format!("rehear. — {} disponíveis", format::duration(self.available_seconds))
            } else {
                "rehear. — sem captura".to_string()
            };
            add(MF_STRING | MF_GRAYED, ID_INFO, &header);
            add(
                MF_STRING | MF_GRAYED,
                ID_INFO,
                &source_line("Sistema", &self.snapshot.system, self.snapshot.system_status.peak_level, self.settings.capture_system),
            );
            add(
                MF_STRING | MF_GRAYED,
                ID_INFO,
                &source_line("Microfone", &self.snapshot.microphone, self.snapshot.microphone_status.peak_level, self.settings.capture_microphone),
            );
            if self.system_silent_for_long && self.settings.capture_system {
                add(MF_STRING | MF_GRAYED, ID_INFO, "Sem sinal do sistema há mais de 2 min");
            }
            if self.snapshot.microphone == SourceState::PermissionDenied {
                add(MF_STRING, ID_MIC_PRIVACY, "Permitir acesso ao microfone…");
            }
            if let Some(msg) = &self.last_message {
                add(MF_STRING | MF_GRAYED, ID_INFO, msg);
            }
            sep();

            let can_save = !self.is_exporting && self.available_seconds > 0.0;
            for (id, action) in [
                (ID_SAVE_30, HotKeyAction::Save30),
                (ID_SAVE_60, HotKeyAction::Save60),
                (ID_SAVE_300, HotKeyAction::Save300),
                (ID_SAVE_ALL, HotKeyAction::SaveAll),
            ] {
                let mut text = match action {
                    HotKeyAction::Save30 => "Salvar últimos 30 s".to_string(),
                    HotKeyAction::Save60 => "Salvar último 1 min".to_string(),
                    HotKeyAction::Save300 => "Salvar últimos 5 min".to_string(),
                    _ => format!("Salvar tudo ({})", format::duration(self.available_seconds)),
                };
                if let Some(combo) = self.settings.hotkeys.get(&action) {
                    text.push('\t');
                    text.push_str(&hotkeys::display(*combo));
                    if self.hotkeys.failed.contains(&action) {
                        text.push_str(" (em uso)");
                    }
                }
                add(MF_STRING | if can_save { MF_ENABLED } else { MF_GRAYED }, id, &text);
            }
            sep();

            let format_menu = CreatePopupMenu().unwrap_or_default();
            for f in ExportFormat::ALL {
                let id = if f == ExportFormat::M4a { ID_FORMAT_M4A } else { ID_FORMAT_WAV };
                let t = wide(f.display_name());
                let _ = AppendMenuW(format_menu, MF_STRING, id as usize, t.pcwstr());
            }
            let checked = if self.settings.export_format == ExportFormat::M4a { ID_FORMAT_M4A } else { ID_FORMAT_WAV };
            let _ = CheckMenuRadioItem(format_menu, ID_FORMAT_M4A as u32, ID_FORMAT_WAV as u32, checked as u32, MF_BYCOMMAND.0);
            let content_menu = CreatePopupMenu().unwrap_or_default();
            for c in ExportContent::ALL {
                let id = content_id(c);
                let t = wide(c.display_name());
                let _ = AppendMenuW(content_menu, MF_STRING, id as usize, t.pcwstr());
            }
            let _ = CheckMenuRadioItem(
                content_menu,
                ID_CONTENT_MIXED as u32,
                ID_CONTENT_BOTH as u32,
                content_id(self.settings.export_content) as u32,
                MF_BYCOMMAND.0,
            );
            let t = wide(format!("Formato: {}", self.settings.export_format.display_name()));
            let _ = AppendMenuW(menu, MF_POPUP, format_menu.0 as usize, t.pcwstr());
            let t = wide(format!("Conteúdo: {}", self.settings.export_content.display_name()));
            let _ = AppendMenuW(menu, MF_POPUP, content_menu.0 as usize, t.pcwstr());
            sep();

            add(MF_STRING, ID_TOGGLE, if self.settings.capture_enabled { "Pausar captura" } else { "Retomar captura" });
            add(MF_STRING, ID_SETTINGS, "Ajustes…");
            add(MF_STRING, ID_OPEN_FOLDER, "Abrir pasta de gravações");
            if !self.last_files.is_empty() {
                add(MF_STRING, ID_REVEAL_LAST, "Mostrar último arquivo salvo");
            }
            sep();
            add(MF_STRING, ID_QUIT, "Sair do rehear.");
            let _ = SetMenuDefaultItem(menu, ID_SAVE_30 as u32, 0);
            menu
        }
    }

    // MARK: Shutdown

    pub fn shutdown(&mut self) {
        if self.did_shutdown {
            return;
        }
        self.did_shutdown = true;
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_STATUS);
        }
        if let Some(w) = self.settings_window.take() {
            w.destroy();
        }
        self.tray.remove();
        self.controller.shutdown();
        self.controller.storage.remove_current();
        log::info!("shut down");
    }
}

enum Deferred {
    OpenSettings,
    Quit,
}

fn content_id(c: ExportContent) -> u16 {
    match c {
        ExportContent::Mixed => ID_CONTENT_MIXED,
        ExportContent::Separate => ID_CONTENT_SEPARATE,
        ExportContent::Both => ID_CONTENT_BOTH,
    }
}

/// "Sistema — Gravando  ▮▮▮▮▯▯▯▯".
fn source_line(name: &str, state: &SourceState, peak: f32, enabled: bool) -> String {
    if !enabled {
        return format!("{name} — desligado");
    }
    match state {
        SourceState::Running => format!("{name} — gravando   {}", level_bar(peak)),
        other => format!("{name} — {}", other.label().to_lowercase()),
    }
}

pub fn level_fraction(peak: f32) -> f32 {
    if peak <= 0.0 {
        return 0.0;
    }
    let db = 20.0 * peak.log10();
    ((db + 60.0) / 60.0).clamp(0.0, 1.0)
}

fn level_bar(peak: f32) -> String {
    let n = (level_fraction(peak) * 8.0).round() as usize;
    format!("{}{}", "▮".repeat(n), "▯".repeat(8 - n))
}

pub fn configuration_from(s: &Settings) -> CaptureConfiguration {
    CaptureConfiguration {
        enabled: s.capture_enabled,
        capture_system: s.capture_system,
        capture_microphone: s.capture_microphone,
        microphone_id: s.microphone_id.clone(),
        buffer_seconds: s.buffer_seconds,
        storage_mode: s.storage_mode,
        process_loopback: s.process_loopback,
    }
}

pub fn shell_open(target: &str) {
    let t = wide(target);
    unsafe {
        ShellExecuteW(None, w!("open"), t.pcwstr(), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
    }
}

pub fn open_microphone_privacy() {
    shell_open("ms-settings:privacy-microphone");
}

/// Opens Explorer with the file selected.
fn reveal(path: &std::path::Path) {
    let args = wide(format!("/select,\"{}\"", path.display()));
    unsafe {
        ShellExecuteW(None, w!("open"), w!("explorer.exe"), args.pcwstr(), PCWSTR::null(), SW_SHOWNORMAL);
    }
}

// MARK: - Entry point

pub fn run() -> i32 {
    log::init(paths::log_file());
    log::info!("rehear. {} starting", env!("CARGO_PKG_VERSION"));
    // Any panic (on any thread) goes to the log with its location.
    std::panic::set_hook(Box::new(|info| {
        let thread = std::thread::current();
        log::write("panic", &format!("thread '{}': {info}", thread.name().unwrap_or("?")));
    }));

    unsafe {
        // Single instance per user session.
        let _mutex = CreateMutexW(None, true, w!("Local\\rehear.single-instance"));
        if GetLastError() == ERROR_ALREADY_EXISTS {
            // Ask the running instance to show its menu, then leave.
            if let Ok(other) = FindWindowW(CLASS_NAME, PCWSTR::null()) {
                let _ = PostMessageW(Some(other), WM_APP_TRAY, WPARAM(0), LPARAM(NIN_SELECT_LPARAM));
            }
            return 0;
        }

        // Also declared in the manifest; this is a fallback for unusual launchers.
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        let icc = INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_STANDARD_CLASSES | ICC_TAB_CLASSES | ICC_BAR_CLASSES | ICC_HOTKEY_CLASS | ICC_PROGRESS_CLASS | ICC_WIN95_CLASSES,
        };
        let _ = InitCommonControlsEx(&icc);
        if let Err(e) = mf::startup() {
            fatal(&format!("Não foi possível iniciar o Media Foundation ({e}).\n\nNas edições N do Windows, instale o Media Feature Pack."));
            return 1;
        }

        let hinstance: HINSTANCE = GetModuleHandleW(None).map(|h| h.into()).unwrap_or_default();
        let class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: hinstance,
            hIcon: LoadIconW(Some(hinstance), PCWSTR(IDI_APP as usize as *const u16)).unwrap_or_default(),
            lpszClassName: CLASS_NAME,
            hbrBackground: HBRUSH::default(),
            ..Default::default()
        };
        RegisterClassExW(&class);
        // A real (never shown) top-level window: message-only windows do not receive
        // WM_POWERBROADCAST, WM_SETTINGCHANGE or TaskbarCreated.
        let hwnd = match CreateWindowExW(
            WS_EX_TOOLWINDOW,
            CLASS_NAME,
            w!("rehear."),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinstance),
            None,
        ) {
            Ok(h) => h,
            Err(e) => {
                fatal(&format!("Não foi possível criar a janela: {e}"));
                return 1;
            }
        };

        match build_app(hwnd, hinstance) {
            Ok(app) => APP.with(|c| *c.borrow_mut() = Some(app)),
            Err(e) => {
                fatal(&e);
                let _ = DestroyWindow(hwnd);
                return 1;
            }
        }
        with_app(|app| {
            app.tray.add();
            app.hotkeys.configure(&app.settings.hotkeys.clone());
            app.refresh_status();
        });

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let dialog = APP.with(|c| c.try_borrow().ok().and_then(|g| g.as_ref().and_then(|a| a.settings_window.as_ref().map(|w| w.hwnd))));
            if let Some(d) = dialog {
                if IsDialogMessageW(d, &msg).as_bool() {
                    continue;
                }
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        with_app(|app| app.shutdown());
        APP.with(|c| c.borrow_mut().take());
        mf::shutdown();
        CoUninitialize();
    }
    0
}

/// `LPARAM` meaning "left click" for a version-4 tray callback.
const NIN_SELECT_LPARAM: isize = 0x400;

fn build_app(hwnd: HWND, hinstance: HINSTANCE) -> Result<App, String> {
    let storage = SessionStorage::make(&paths::sessions_root());
    let removed = storage.remove_stale_sessions();
    if removed > 0 {
        log::info!("removed {removed} stale session folder(s)");
    }
    let settings_path = paths::settings_file();
    let defaults = Settings::defaults(paths::default_export_folder(), hotkeys::defaults());
    let settings = Settings::load(&settings_path, defaults);
    let controller = CaptureController::new(storage, configuration_from(&settings), SendHwnd::new(hwnd)).map_err(|e| {
        format!("O codificador AAC do Windows (Media Foundation) não está disponível:\n{e}\n\nNas edições N do Windows, instale o Media Feature Pack.")
    })?;
    let light = theme::taskbar_is_light();
    let taskbar_created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    Ok(App {
        hwnd,
        hinstance,
        settings,
        settings_path,
        snapshot: controller.snapshot(),
        controller,
        tray: Tray::new(hwnd, hinstance, light),
        hotkeys: HotKeys::new(hwnd),
        light_taskbar: light,
        available_seconds: 0.0,
        is_exporting: false,
        just_saved: false,
        last_message: None,
        last_failed: false,
        last_files: Vec::new(),
        settings_window: None,
        taskbar_created,
        status_interval: 0,
        last_system_signal: Instant::now(),
        system_silent_for_long: false,
        did_shutdown: false,
    })
}

fn fatal(message: &str) {
    log::error!("{message}");
    let text = wide(message);
    unsafe {
        MessageBoxW(None, text.pcwstr(), w!("rehear."), MB_ICONERROR | MB_OK);
    }
}

fn show_menu(hwnd: HWND, anchor: Option<POINT>) {
    let Some(menu) = with_app(|app| {
        app.set_ui_visible(true);
        app.controller.refresh_permissions();
        app.build_menu()
    }) else {
        return;
    };
    let mut pt = anchor.unwrap_or_default();
    unsafe {
        if anchor.is_none() {
            let _ = GetCursorPos(&mut pt);
        }
        // Required so the menu closes when the user clicks elsewhere.
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenuEx(menu, (TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY).0, pt.x, pt.y, hwnd, None);
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        with_app(|app| app.set_ui_visible(app.settings_window.is_some()));
        let id = cmd.0 as u16;
        if id != 0 {
            run_command(hwnd, id);
        }
    }
}

fn run_command(hwnd: HWND, id: u16) {
    match with_app(|app| app.handle_command(id)).flatten() {
        Some(Deferred::OpenSettings) => open_settings(),
        Some(Deferred::Quit) => unsafe {
            with_app(|app| app.shutdown());
            let _ = DestroyWindow(hwnd);
        },
        None => {}
    }
}

pub fn open_settings() {
    let existing = with_app(|app| app.settings_window.as_ref().map(|w| w.hwnd)).flatten();
    if let Some(h) = existing {
        unsafe {
            let _ = ShowWindow(h, SW_SHOWNORMAL);
            let _ = SetForegroundWindow(h);
        }
        return;
    }
    with_app(|app| {
        match SettingsWindow::create(app) {
            Ok(w) => {
                app.settings_window = Some(w);
                app.set_ui_visible(true);
                app.controller.refresh_permissions();
            }
            Err(e) => log::error!("cannot open settings: {e}"),
        }
        app.refresh_status();
    });
}

/// Called by the settings window when it is destroyed.
pub fn settings_closed() {
    with_app(|app| {
        app.settings_window = None;
        app.hotkeys.resume();
        app.set_ui_visible(false);
        app.refresh_status();
    });
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match std::panic::catch_unwind(|| wndproc_inner(hwnd, msg, wparam, lparam)) {
        Ok(r) => r,
        Err(_) => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn wndproc_inner(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_APP_TRAY => {
            // Version 4: LOWORD(lParam) = event, wParam = anchor point.
            let event = loword(lparam.0 as u32) as u32;
            if event == NIN_SELECT_LPARAM as u32 || event == 0x401 /* NIN_KEYSELECT */ || event == WM_CONTEXTMENU {
                let anchor = if event == 0x401 || event == WM_CONTEXTMENU {
                    Some(POINT { x: (wparam.0 & 0xFFFF) as i16 as i32, y: ((wparam.0 >> 16) & 0xFFFF) as i16 as i32 })
                } else {
                    None
                };
                show_menu(hwnd, anchor);
            }
            LRESULT(0)
        }
        WM_HOTKEY => {
            if let Some(action) = HotKeys::action_for_id(wparam.0 as i32) {
                with_app(|app| app.handle_hotkey(action));
            }
            LRESULT(0)
        }
        WM_APP_STATE => {
            with_app(|app| app.refresh_status());
            LRESULT(0)
        }
        WM_APP_EXPORT_DONE => {
            let outcome = *Box::from_raw(lparam.0 as *mut ExportOutcome);
            with_app(|app| app.export_finished(outcome));
            LRESULT(0)
        }
        WM_TIMER => {
            match wparam.0 {
                TIMER_STATUS => {
                    with_app(|app| app.refresh_status());
                }
                TIMER_SAVED => {
                    let _ = KillTimer(Some(hwnd), TIMER_SAVED);
                    with_app(|app| {
                        app.just_saved = false;
                        app.refresh_tray();
                    });
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_POWERBROADCAST => {
            match wparam.0 as u32 {
                PBT_APMSUSPEND => {
                    with_app(|app| app.controller.suspend());
                }
                PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND => {
                    with_app(|app| app.controller.resume());
                }
                _ => {}
            }
            LRESULT(1)
        }
        WM_SETTINGCHANGE => {
            // "ImmersiveColorSet": light/dark theme switched.
            let area = if lparam.0 != 0 { PCWSTR(lparam.0 as *const u16).to_string().unwrap_or_default() } else { String::new() };
            if area == "ImmersiveColorSet" {
                with_app(|app| {
                    app.light_taskbar = theme::taskbar_is_light();
                    app.refresh_tray();
                });
            }
            LRESULT(0)
        }
        WM_DISPLAYCHANGE | WM_DPICHANGED => {
            with_app(|app| app.tray.reload_icons());
            LRESULT(0)
        }
        WM_QUERYENDSESSION => LRESULT(1),
        WM_ENDSESSION => {
            if wparam.0 != 0 {
                // Logging off / shutting down: the process may be terminated after this.
                with_app(|app| app.shutdown());
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => {
            let taskbar_created = with_app(|app| app.taskbar_created).unwrap_or(0);
            if taskbar_created != 0 && msg == taskbar_created {
                with_app(|app| app.tray.taskbar_recreated());
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
    }
}

