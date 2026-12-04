use std::collections::BTreeMap;
use std::path::PathBuf;

use rehear_core::export::{ExportContent, ExportFormat};
use rehear_core::format;
use rehear_core::segment::StorageMode;
use rehear_core::settings::{HotKeyAction, KeyCombo, Settings};

fn defaults() -> Settings {
    let mut keys = BTreeMap::new();
    keys.insert(HotKeyAction::Save30, KeyCombo { modifiers: 7, key: 0x31 });
    Settings::defaults(PathBuf::from("C:/Users/x/Music/rehear"), keys)
}

#[test]
fn settings_round_trip() {
    let mut s = defaults();
    s.capture_microphone = false;
    s.microphone_id = Some("{0.0.1.00000000}.{abc}".into());
    s.buffer_seconds = 900.0;
    s.storage_mode = StorageMode::Disk;
    s.system_gain = 1.5;
    s.export_format = ExportFormat::Wav;
    s.export_content = ExportContent::Both;
    s.hotkeys.insert(HotKeyAction::SaveAll, KeyCombo { modifiers: 3, key: 0x30 });
    s.hotkeys.remove(&HotKeyAction::Save30);
    let back = Settings::from_text(&s.to_text(), defaults());
    assert_eq!(back, s);
}

#[test]
fn bad_values_fall_back_and_are_clamped() {
    let text = "bufferSeconds=99999\nsystemGain=abc\nmicrophoneGain=7\nstorageMode=floppy\nunknown=1\n";
    let s = Settings::from_text(text, defaults());
    assert_eq!(s.buffer_seconds, 3600.0);
    assert_eq!(s.system_gain, 1.0);
    assert_eq!(s.microphone_gain, 2.0);
    assert_eq!(s.storage_mode, StorageMode::Automatic);
    assert_eq!(s.hotkeys.len(), 1, "file without hotkeys keeps the defaults");
}

#[test]
fn formatting() {
    assert_eq!(format::duration(272.9), "4:32");
    assert_eq!(format::duration(3723.0), "1:02:03");
    assert_eq!(format::buffer_length(30.0), "30 s");
    assert_eq!(format::buffer_length(300.0), "5 min");
    assert_eq!(format::buffer_length(3600.0), "60 min");
    assert_eq!(format::export_base_name(2026, 12, 4, 11, 23, 45), "rehear 2026-12-04 11-23-45");
    assert_eq!(format::percent(1.5), "150%");
}
