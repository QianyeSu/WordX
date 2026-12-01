use std::path::Path;

use crate::{BridgeError, FieldSyncBridgeReport, PageLine, WordBridge};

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

    fn locate_phrase(
        &self,
        _doc_path: &Path,
        _phrase: &str,
    ) -> Result<Option<PageLine>, BridgeError> {
        Err(BridgeError::UnsupportedPlatform)
    }

    fn export_pdf(&self, doc_path: &Path, out_pdf: &Path) -> Result<(), BridgeError> {
        crate::export_pdf_libreoffice(doc_path, out_pdf)
    }

    fn sync_fields(&self, _doc_path: &Path) -> Result<FieldSyncBridgeReport, BridgeError> {
        Err(BridgeError::NotAvailable(
            "live Microsoft Word field refresh is unavailable in offline/headless mode".to_string(),
        ))
    }
}
