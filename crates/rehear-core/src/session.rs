//! Temporary storage for disk-backed segments.
//!
//! Every launch uses a fresh `Sessions/<uuid>` folder (on Windows under
//! `%LOCALAPPDATA%\rehear\Sessions`). Folders left behind by previous sessions (crash,
//! forced shutdown) are removed at startup, the current one on quit.

use std::path::{Path, PathBuf};

use crate::constants::SourceKind;
use crate::util::random_uuid;

#[derive(Debug, Clone)]
pub struct SessionStorage {
    pub root: PathBuf,
    pub current: PathBuf,
}

impl SessionStorage {
    pub fn make(root: &Path) -> SessionStorage {
        let current = root.join(random_uuid());
        let _ = std::fs::create_dir_all(&current);
        SessionStorage { root: root.to_path_buf(), current }
    }

    /// Deletes every session folder except the current one. Returns the number removed.
    pub fn remove_stale_sessions(&self) -> usize {
        let Ok(entries) = std::fs::read_dir(&self.root) else { return 0 };
        let mut removed = 0;
        for entry in entries.flatten() {
            let path = entry.path();
            if path == self.current {
                continue;
            }
            let ok = if path.is_dir() { std::fs::remove_dir_all(&path).is_ok() } else { std::fs::remove_file(&path).is_ok() };
            if ok {
                removed += 1;
            }
        }
        removed
    }

    /// Removes the current session folder (on quit).
    pub fn remove_current(&self) {
        let _ = std::fs::remove_dir_all(&self.current);
    }

    pub fn directory(&self, kind: SourceKind) -> PathBuf {
        self.current.join(kind.id)
    }
}
