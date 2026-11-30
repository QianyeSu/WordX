#[cfg(target_os = "macos")]
pub mod macos;
pub mod offline;
#[cfg(target_os = "windows")]
pub mod windows;

use std::path::Path;

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use offline::OfflineWordBridge;

/// Physical page and line number reported by a live Microsoft Word instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageLine {
    pub page: i32,
    pub line: i32,
}

#[derive(Debug, Error)]
pub enum BridgeError {
    #[error("I/O error communicating with Word: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid document path: {0}")]
    InvalidPath(String),
    #[error("Word automation failed: {0}")]
    Automation(String),
    #[error("live Word page/line lookup is unavailable in offline/headless environments")]
    UnsupportedPlatform,
}

/// Cross-platform coordination interface with a live Microsoft Word instance.
pub trait WordBridge {
    fn is_live(&self) -> bool;
    fn save_and_close(&self, doc_path: &Path) -> Result<bool, BridgeError>;
    fn reopen(&self, doc_path: &Path) -> Result<(), BridgeError>;
    fn locate_phrase(&self, doc_path: &Path, phrase: &str) -> Result<Option<PageLine>, BridgeError>;
}

/// Returns the platform-appropriate bridge when `live` is enabled, or `OfflineWordBridge`.
pub fn select_bridge(live: bool) -> Box<dyn WordBridge> {
    if !live {
        return Box::new(OfflineWordBridge);
    }
    #[cfg(target_os = "macos")]
    {
        Box::new(macos::MacOsWordBridge)
    }
    #[cfg(target_os = "windows")]
    {
        Box::new(windows::WindowsWordBridge)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        Box::new(OfflineWordBridge)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_bridge_returns_safe_defaults() {
        let bridge = select_bridge(false);
        assert!(!bridge.is_live());
        let sample = Path::new("sample.docx");
        assert!(!bridge.save_and_close(sample).unwrap());
        bridge.reopen(sample).unwrap();
        assert!(matches!(
            bridge.locate_phrase(sample, "test"),
            Err(BridgeError::UnsupportedPlatform)
        ));
    }
}
