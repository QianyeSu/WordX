use std::path::Path;

use crate::{BridgeError, PageLine, WordBridge};

/// Headless / Linux / offline fallback bridge.
pub struct OfflineWordBridge;

impl WordBridge for OfflineWordBridge {
    fn is_live(&self) -> bool {
        false
    }

    fn save_and_close(&self, _doc_path: &Path) -> Result<bool, BridgeError> {
        Ok(false)
    }

    fn reopen(&self, _doc_path: &Path) -> Result<(), BridgeError> {
        Ok(())
    }

    fn locate_phrase(&self, _doc_path: &Path, _phrase: &str) -> Result<Option<PageLine>, BridgeError> {
        Err(BridgeError::UnsupportedPlatform)
    }
}
