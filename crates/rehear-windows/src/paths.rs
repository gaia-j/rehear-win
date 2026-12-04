//! Known folders.

use std::path::PathBuf;

use windows::core::GUID;
use windows::Win32::UI::Shell::{FOLDERID_LocalAppData, FOLDERID_Music, FOLDERID_RoamingAppData, SHGetKnownFolderPath, KF_FLAG_DEFAULT};

use crate::util::take_co_path;

fn known_folder(id: &GUID) -> Option<PathBuf> {
    unsafe { SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok().map(|p| take_co_path(p)) }
}

fn home() -> PathBuf {
    std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("C:\\"))
}

/// `%USERPROFILE%\Music\rehear` (follows a relocated Music folder).
pub fn default_export_folder() -> PathBuf {
    known_folder(&FOLDERID_Music).unwrap_or_else(|| home().join("Music")).join("rehear")
}

/// `%LOCALAPPDATA%\rehear`
pub fn local_data() -> PathBuf {
    known_folder(&FOLDERID_LocalAppData)
        .or_else(|| std::env::var_os("LOCALAPPDATA").map(PathBuf::from))
        .unwrap_or_else(|| home().join("AppData").join("Local"))
        .join("rehear")
}

/// `%LOCALAPPDATA%\rehear\Sessions`
pub fn sessions_root() -> PathBuf {
    local_data().join("Sessions")
}

/// `%APPDATA%\rehear\settings.ini`
pub fn settings_file() -> PathBuf {
    known_folder(&FOLDERID_RoamingAppData)
        .or_else(|| std::env::var_os("APPDATA").map(PathBuf::from))
        .unwrap_or_else(|| home().join("AppData").join("Roaming"))
        .join("rehear")
        .join("settings.ini")
}

pub fn log_file() -> PathBuf {
    local_data().join("rehear.log")
}
