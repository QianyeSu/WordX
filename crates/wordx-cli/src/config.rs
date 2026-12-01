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

    pub fn load_from_path(path: &std::path::Path) -> Self {
        let Ok(raw) = wordx_span::read_text_file_bom_aware(path) else {
            return Self::default();
        };
        toml::from_str(&raw).unwrap_or_default()
    }

    pub fn load() -> Self {
        let Some(path) = Self::config_file_path() else {
            return Self::default();
        };
        Self::load_from_path(&path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_config_with_utf8_and_utf16le_boms() {
        let dir = std::env::temp_dir().join(format!("wordx_cfg_bom_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let toml_text = "author = \"Dr. Lin\"\nsession_backup = false\n";
        let mut utf8_bom = vec![0xEF, 0xBB, 0xBF];
        utf8_bom.extend_from_slice(toml_text.as_bytes());
        let p_u8 = dir.join("u8.toml");
        std::fs::write(&p_u8, &utf8_bom).unwrap();
        let cfg_u8 = WordxConfig::load_from_path(&p_u8);
        assert_eq!(cfg_u8.author, "Dr. Lin");
        assert!(!cfg_u8.session_backup);

        let mut utf16_le = vec![0xFF, 0xFE];
        for unit in toml_text.encode_utf16() {
            utf16_le.extend_from_slice(&unit.to_le_bytes());
        }
        let p_le = dir.join("le.toml");
        std::fs::write(&p_le, &utf16_le).unwrap();
        let cfg_le = WordxConfig::load_from_path(&p_le);
        assert_eq!(cfg_le.author, "Dr. Lin");
        assert!(!cfg_le.session_backup);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
