use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use wordx_cite::CitationInsertMode;
use wordx_review::LintProfile;

/// User configuration loaded optionally from `~/.config/wordx/config.toml`
/// (or `$APPDATA/wordx/config.toml` on Windows).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct WordxConfig {
    pub author: String,
    pub default_profile: LintProfile,
    pub citation_mode: CitationInsertMode,
    pub zotero_db_path: Option<PathBuf>,
    pub session_backup: bool,
}

impl Default for WordxConfig {
    fn default() -> Self {
        Self {
            author: "wordx".to_string(),
            default_profile: LintProfile::Academic,
            citation_mode: CitationInsertMode::Live,
            zotero_db_path: None,
            session_backup: true,
        }
    }
}

impl WordxConfig {
    pub fn config_file_path() -> Option<PathBuf> {
        #[cfg(windows)]
        {
            std::env::var_os("APPDATA").map(|p| PathBuf::from(p).join("wordx").join("config.toml"))
        }
        #[cfg(not(windows))]
        {
            std::env::var_os("HOME").map(|p| {
                PathBuf::from(p)
                    .join(".config")
                    .join("wordx")
                    .join("config.toml")
            })
        }
    }

    pub fn load() -> Self {
        let Some(path) = Self::config_file_path() else {
            return Self::default();
        };
        let Ok(raw) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        toml::from_str(&raw).unwrap_or_default()
    }
}
