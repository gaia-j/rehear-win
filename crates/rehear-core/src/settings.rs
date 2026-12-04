//! User preferences and their plain-text persistence (`key=value` lines, UTF-8).
//!
//! The format is deliberately trivial so the core needs no serialization crate and the
//! file stays readable and hand-editable.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::constants::{MAXIMUM_BUFFER_SECONDS, MINIMUM_BUFFER_SECONDS};
use crate::export::{ExportContent, ExportFormat, ExportRange};
use crate::segment::StorageMode;

/// Actions that can have a global shortcut.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HotKeyAction {
    Save30,
    Save60,
    Save300,
    SaveAll,
    ToggleCapture,
}

impl HotKeyAction {
    pub const ALL: [HotKeyAction; 5] = [
        HotKeyAction::Save30,
        HotKeyAction::Save60,
        HotKeyAction::Save300,
        HotKeyAction::SaveAll,
        HotKeyAction::ToggleCapture,
    ];

    pub fn id(self) -> &'static str {
        match self {
            HotKeyAction::Save30 => "save30",
            HotKeyAction::Save60 => "save60",
            HotKeyAction::Save300 => "save300",
            HotKeyAction::SaveAll => "saveAll",
            HotKeyAction::ToggleCapture => "toggleCapture",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|a| a.id() == id)
    }

    pub fn title(self) -> &'static str {
        match self {
            HotKeyAction::Save30 => "Salvar últimos 30 s",
            HotKeyAction::Save60 => "Salvar último 1 min",
            HotKeyAction::Save300 => "Salvar últimos 5 min",
            HotKeyAction::SaveAll => "Salvar todo o buffer",
            HotKeyAction::ToggleCapture => "Pausar / retomar captura",
        }
    }

    pub fn export_range(self) -> Option<ExportRange> {
        match self {
            HotKeyAction::Save30 => Some(ExportRange::Last(30.0)),
            HotKeyAction::Save60 => Some(ExportRange::Last(60.0)),
            HotKeyAction::Save300 => Some(ExportRange::Last(300.0)),
            HotKeyAction::SaveAll => Some(ExportRange::All),
            HotKeyAction::ToggleCapture => None,
        }
    }

    /// Stable numeric id (used as the Windows hot key id).
    pub fn number(self) -> i32 {
        Self::ALL.iter().position(|a| *a == self).unwrap() as i32 + 1
    }
}

/// A key plus modifiers. The meaning of both numbers is platform specific
/// (Windows: virtual-key code and `MOD_*` flags).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct KeyCombo {
    pub modifiers: u32,
    pub key: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub capture_enabled: bool,
    pub capture_system: bool,
    pub capture_microphone: bool,
    /// `None` follows the system default input.
    pub microphone_id: Option<String>,
    pub buffer_seconds: f64,
    pub storage_mode: StorageMode,
    /// 0.0 ... 2.0
    pub system_gain: f64,
    pub microphone_gain: f64,
    pub export_format: ExportFormat,
    pub export_content: ExportContent,
    pub export_folder: PathBuf,
    pub reveal_after_export: bool,
    pub hotkeys: BTreeMap<HotKeyAction, KeyCombo>,
    /// Windows: capture every app except rehear. through process loopback instead of
    /// the output device's loopback. Experimental (off by default).
    pub process_loopback: bool,
}

impl Settings {
    pub fn defaults(export_folder: PathBuf, hotkeys: BTreeMap<HotKeyAction, KeyCombo>) -> Self {
        Self {
            capture_enabled: true,
            capture_system: true,
            capture_microphone: true,
            microphone_id: None,
            buffer_seconds: 5.0 * 60.0,
            storage_mode: StorageMode::Automatic,
            system_gain: 1.0,
            microphone_gain: 1.0,
            export_format: ExportFormat::M4a,
            export_content: ExportContent::Mixed,
            export_folder,
            reveal_after_export: false,
            hotkeys,
            process_loopback: false,
        }
    }

    pub fn clamp_buffer(seconds: f64) -> f64 {
        seconds.clamp(MINIMUM_BUFFER_SECONDS, MAXIMUM_BUFFER_SECONDS)
    }

    pub fn to_text(&self) -> String {
        let mut out = String::from("# rehear. settings\n");
        let mut put = |k: &str, v: String| {
            out.push_str(k);
            out.push('=');
            out.push_str(&v.replace('\n', " "));
            out.push('\n');
        };
        put("captureEnabled", self.capture_enabled.to_string());
        put("captureSystem", self.capture_system.to_string());
        put("captureMicrophone", self.capture_microphone.to_string());
        put("microphoneId", self.microphone_id.clone().unwrap_or_default());
        put("bufferSeconds", self.buffer_seconds.to_string());
        put("storageMode", self.storage_mode.id().into());
        put("systemGain", self.system_gain.to_string());
        put("microphoneGain", self.microphone_gain.to_string());
        put("exportFormat", self.export_format.id().into());
        put("exportContent", self.export_content.id().into());
        put("exportFolder", self.export_folder.to_string_lossy().into_owned());
        put("revealAfterExport", self.reveal_after_export.to_string());
        put("experimentalProcessLoopback", self.process_loopback.to_string());
        for action in HotKeyAction::ALL {
            let v = self.hotkeys.get(&action).map(|c| format!("{},{}", c.modifiers, c.key)).unwrap_or_default();
            put(&format!("hotkey.{}", action.id()), v);
        }
        out
    }

    /// Parses `text` on top of `defaults`; unknown keys and bad values are ignored.
    pub fn from_text(text: &str, defaults: Settings) -> Settings {
        let mut s = defaults;
        let mut seen_hotkeys = false;
        for line in text.lines() {
            let line = line.trim_end_matches('\r');
            if line.starts_with('#') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else { continue };
            let k = k.trim();
            let b = |v: &str| v.trim().parse::<bool>().ok();
            let f = |v: &str| v.trim().parse::<f64>().ok().filter(|x| x.is_finite());
            match k {
                "captureEnabled" => s.capture_enabled = b(v).unwrap_or(s.capture_enabled),
                "captureSystem" => s.capture_system = b(v).unwrap_or(s.capture_system),
                "captureMicrophone" => s.capture_microphone = b(v).unwrap_or(s.capture_microphone),
                "microphoneId" => s.microphone_id = (!v.trim().is_empty()).then(|| v.trim().to_string()),
                "bufferSeconds" => s.buffer_seconds = Self::clamp_buffer(f(v).unwrap_or(s.buffer_seconds)),
                "storageMode" => s.storage_mode = StorageMode::from_id(v.trim()).unwrap_or(s.storage_mode),
                "systemGain" => s.system_gain = f(v).unwrap_or(s.system_gain).clamp(0.0, 2.0),
                "microphoneGain" => s.microphone_gain = f(v).unwrap_or(s.microphone_gain).clamp(0.0, 2.0),
                "exportFormat" => s.export_format = ExportFormat::from_id(v.trim()).unwrap_or(s.export_format),
                "exportContent" => s.export_content = ExportContent::from_id(v.trim()).unwrap_or(s.export_content),
                "exportFolder" => {
                    if !v.trim().is_empty() {
                        s.export_folder = PathBuf::from(v.trim());
                    }
                }
                "revealAfterExport" => s.reveal_after_export = b(v).unwrap_or(s.reveal_after_export),
                "experimentalProcessLoopback" => s.process_loopback = b(v).unwrap_or(s.process_loopback),
                _ => {
                    if let Some(id) = k.strip_prefix("hotkey.") {
                        if let Some(action) = HotKeyAction::from_id(id) {
                            if !seen_hotkeys {
                                // The file is authoritative for shortcuts once it lists any.
                                s.hotkeys.clear();
                                seen_hotkeys = true;
                            }
                            let parts: Vec<_> = v.split(',').map(|p| p.trim().parse::<u32>()).collect();
                            if let [Ok(m), Ok(key)] = parts.as_slice() {
                                if *key != 0 {
                                    s.hotkeys.insert(action, KeyCombo { modifiers: *m, key: *key });
                                }
                            }
                        }
                    }
                }
            }
        }
        s
    }

    pub fn load(path: &Path, defaults: Settings) -> Settings {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::from_text(&text, defaults),
            Err(_) => defaults,
        }
    }

    /// Atomic save (write to a temporary file, then rename).
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, self.to_text())?;
        std::fs::rename(&tmp, path)
    }
}
