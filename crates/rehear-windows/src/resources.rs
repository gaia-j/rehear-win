//! Resource identifiers (must match `resources/rehear.rc`).

/// App icon (monogram R): window, Explorer, "Sobre".
pub const IDI_APP: u16 = 1;

/// Tray icon states. Light variants (off-white glyph) are for a dark taskbar; dark
/// variants (black glyph) for a light taskbar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayGlyph {
    /// Sound Recall symbol: capturing normally.
    Normal,
    Paused,
    Error,
    Exporting,
    Saved,
}

impl TrayGlyph {
    pub fn resource_id(self, light_taskbar: bool) -> u16 {
        let base = if light_taskbar { 110 } else { 100 };
        base + match self {
            TrayGlyph::Normal => 1,
            TrayGlyph::Paused => 2,
            TrayGlyph::Error => 3,
            TrayGlyph::Exporting => 4,
            TrayGlyph::Saved => 5,
        }
    }
}
