use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use wordx_cite::{CitationInsertMode, CslSourceOverride};
use wordx_review::LintProfile;

/// Named remote CSL repository/index endpoints configured under `[csl_sources.<name>]`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CslSourceConfig {
    pub repo_url: Option<String>,
    pub index_url: Option<String>,
}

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
    #[serde(default)]
    pub csl_sources: BTreeMap<String, CslSourceConfig>,
}

impl Default for WordxConfig {
    fn default() -> Self {
        Self {
            author: "wordx".to_string(),
            default_profile: LintProfile::Academic,
            citation_mode: CitationInsertMode::Live,
            zotero_db_path: None,
            session_backup: true,
            csl_sources: BTreeMap::new(),
        }
    }
}

impl WordxConfig {
    pub fn to_csl_source_overrides(&self) -> BTreeMap<String, CslSourceOverride> {
        self.csl_sources
            .iter()
            .map(|(k, v)| {
                (
                    k.clone(),
                    CslSourceOverride {
                        repo_url: v.repo_url.clone(),
                        index_url: v.index_url.clone(),
                    },
                )
            })
            .collect()
    }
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
pub(crate) struct TempDirGuard(PathBuf);

#[cfg(test)]
impl TempDirGuard {
    pub(crate) fn create_unique(prefix: &str) -> Self {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir =
            std::env::temp_dir().join(format!("{prefix}_{}_{nanos}_{seq}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    pub(crate) fn path(&self) -> &std::path::Path {
        &self.0
    }
}

#[cfg(test)]
impl std::ops::Deref for TempDirGuard {
    type Target = std::path::Path;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

#[cfg(test)]
impl AsRef<std::path::Path> for TempDirGuard {
    fn as_ref(&self) -> &std::path::Path {
        &self.0
    }
}

#[cfg(test)]
impl Drop for TempDirGuard {
    #[expect(
        clippy::disallowed_methods,
        reason = "test fixture directory cleanup on drop"
    )]
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_config_with_utf8_and_utf16le_boms() {
        let _dir_guard = TempDirGuard::create_unique("wordx_cfg_bom");
        let dir = _dir_guard.path();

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
    }

    #[test]
    fn parses_csl_sources_from_toml() {
        let _dir_guard = TempDirGuard::create_unique("wordx_cfg_csl_sources");
        let dir = _dir_guard.path();
        let cfg_path = dir.join("config.toml");
        let toml_text = r#"
[csl_sources.zotero]
repo_url = "https://mirror.example.org/styles/{slug}.csl"
index_url = "https://mirror.example.org/styles.json"

[csl_sources.lab]
repo_url = "https://lab.example.org/csl/{slug}.csl"
"#;
        std::fs::write(&cfg_path, toml_text).unwrap();
        let cfg = WordxConfig::load_from_path(&cfg_path);
        assert_eq!(cfg.csl_sources.len(), 2);
        assert_eq!(
            cfg.csl_sources["zotero"].repo_url.as_deref(),
            Some("https://mirror.example.org/styles/{slug}.csl")
        );
        assert_eq!(
            cfg.csl_sources["zotero"].index_url.as_deref(),
            Some("https://mirror.example.org/styles.json")
        );
        let overrides = cfg.to_csl_source_overrides();
        assert_eq!(
            overrides["lab"].repo_url.as_deref(),
            Some("https://lab.example.org/csl/{slug}.csl")
        );
    }
}
