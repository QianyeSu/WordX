use std::collections::HashMap;
use std::env;
use std::fmt::Write;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, params, params_from_iter};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::backend::{
    BibEntry, CitationBackend, CitationInsertMode, ZoteroLiveBuilder, ZoteroPlaceholderBackend,
};
use crate::CiteError;

/// Result of cross-platform Zotero database path discovery.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ZoteroDbDiscovery {
    pub db_path: PathBuf,
    pub source: String,
    pub searched: Vec<String>,
}

/// Summary metadata reported by `wordx cite db-info`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ZoteroDbInfo {
    pub db_path: PathBuf,
    pub source: String,
    pub user_id: Option<String>,
    pub local_user_key: Option<String>,
    pub schema_version: Option<i64>,
    pub citable_items: usize,
    pub total_items: usize,
    pub immutable_fallback: bool,
}

/// Expands a leading `~/` or `~\` to the current user's home directory.
pub fn expand_tilde(raw: &Path) -> PathBuf {
    let s = raw.to_string_lossy();
    if s == "~" {
        return home_dir().unwrap_or_else(|| raw.to_path_buf());
    }
    if let Some(rest) = s.strip_prefix("~/").or_else(|| s.strip_prefix("~\\")) {
        if let Some(home) = home_dir() {
            return home.join(rest);
        }
    }
    raw.to_path_buf()
}

/// Normalizes a Zotero DB argument that may be either a `zotero.sqlite` file
/// or a Zotero data directory containing `zotero.sqlite`.
pub fn resolve_db_candidate(raw: &Path) -> PathBuf {
    let expanded = expand_tilde(raw);
    if expanded.is_file() {
        return expanded;
    }
    if let Some(ext) = expanded.extension().and_then(|e| e.to_str()) {
        if ext.eq_ignore_ascii_case("sqlite") {
            return expanded;
        }
    }
    expanded.join("zotero.sqlite")
}

fn home_dir() -> Option<PathBuf> {
    env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

fn default_profile_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(home) = home_dir() {
        // macOS
        roots.push(home.join("Library/Application Support/Zotero"));
        // Linux
        roots.push(home.join(".zotero/zotero"));
    }
    if let Some(appdata) = env::var_os("APPDATA") {
        // Windows
        roots.push(PathBuf::from(appdata).join("Zotero/Zotero"));
    }
    roots
}

/// Discovers `zotero.sqlite` across custom paths, environment variables,
/// `config.toml`, Zotero desktop `profiles.ini` + `prefs.js`, and `~/Zotero`.
pub fn discover_zotero_db(
    explicit_db: Option<&Path>,
    config_override: Option<&Path>,
) -> Result<ZoteroDbDiscovery, CiteError> {
    let env_db = env::var_os("WORDX_ZOTERO_DB").map(PathBuf::from);
    let env_dir = env::var_os("ZOTERO_DATA_DIR").map(PathBuf::from);
    let profile_roots = default_profile_roots();
    let default_data_dir = home_dir().map(|h| h.join("Zotero"));

    discover_zotero_db_with_roots(
        explicit_db,
        env_db.as_deref(),
        env_dir.as_deref(),
        config_override,
        &profile_roots,
        default_data_dir.as_deref(),
    )
}

/// Testable implementation of the 6-level Zotero DB discovery cascade.
pub fn discover_zotero_db_with_roots(
    explicit_db: Option<&Path>,
    env_db: Option<&Path>,
    env_data_dir: Option<&Path>,
    config_override: Option<&Path>,
    profile_roots: &[PathBuf],
    default_data_dir: Option<&Path>,
) -> Result<ZoteroDbDiscovery, CiteError> {
    let mut searched = Vec::new();

    if let Some(p) = explicit_db {
        let candidate = resolve_db_candidate(p);
        searched.push(format!("--db: {}", candidate.display()));
        if candidate.is_file() {
            return Ok(ZoteroDbDiscovery {
                db_path: candidate,
                source: "--db".to_string(),
                searched,
            });
        }
        return Err(CiteError::ZoteroDbNotFound(searched.join("; ")));
    }

    if let Some(p) = env_db.filter(|p| !p.as_os_str().is_empty()) {
        let candidate = resolve_db_candidate(p);
        searched.push(format!("WORDX_ZOTERO_DB: {}", candidate.display()));
        if candidate.is_file() {
            return Ok(ZoteroDbDiscovery {
                db_path: candidate,
                source: "WORDX_ZOTERO_DB".to_string(),
                searched,
            });
        }
    }

    if let Some(p) = env_data_dir.filter(|p| !p.as_os_str().is_empty()) {
        let candidate = resolve_db_candidate(p);
        searched.push(format!("ZOTERO_DATA_DIR: {}", candidate.display()));
        if candidate.is_file() {
            return Ok(ZoteroDbDiscovery {
                db_path: candidate,
                source: "ZOTERO_DATA_DIR".to_string(),
                searched,
            });
        }
    }

    if let Some(p) = config_override {
        let candidate = resolve_db_candidate(p);
        searched.push(format!("config.toml: {}", candidate.display()));
        if candidate.is_file() {
            return Ok(ZoteroDbDiscovery {
                db_path: candidate,
                source: "config.toml".to_string(),
                searched,
            });
        }
    }

    for root in profile_roots {
        let ini_path = root.join("profiles.ini");
        if !ini_path.is_file() {
            continue;
        }
        if let Ok(ini_text) = fs::read_to_string(&ini_path) {
            for profile_dir in parse_profiles_ini(root, &ini_text) {
                let prefs_path = profile_dir.join("prefs.js");
                if let Ok(prefs_text) = fs::read_to_string(&prefs_path) {
                    if let Some(custom_dir) = parse_zotero_data_dir_from_prefs(&prefs_text) {
                        let candidate = resolve_db_candidate(&custom_dir);
                        searched.push(format!("prefs.js: {}", candidate.display()));
                        if candidate.is_file() {
                            return Ok(ZoteroDbDiscovery {
                                db_path: candidate,
                                source: format!("prefs.js ({})", prefs_path.display()),
                                searched,
                            });
                        }
                    }
                }
            }
        }
    }

    if let Some(dir) = default_data_dir {
        let candidate = resolve_db_candidate(dir);
        searched.push(format!("default: {}", candidate.display()));
        if candidate.is_file() {
            return Ok(ZoteroDbDiscovery {
                db_path: candidate,
                source: "default (~Zotero)".to_string(),
                searched,
            });
        }
    }

    Err(CiteError::ZoteroDbNotFound(if searched.is_empty() {
        "no candidate Zotero paths available".to_string()
    } else {
        searched.join("; ")
    }))
}

/// Parses Mozilla/Zotero `profiles.ini` and returns profile directories ordered
/// with `Default=1` first.
pub fn parse_profiles_ini(root: &Path, ini: &str) -> Vec<PathBuf> {
    #[derive(Default)]
    struct Section {
        path: Option<String>,
        is_relative: bool,
        is_default: bool,
    }

    let mut sections: Vec<Section> = Vec::new();
    let mut current: Option<Section> = None;

    for raw_line in ini.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            if let Some(sec) = current.take() {
                sections.push(sec);
            }
            let header = &line[1..line.len() - 1];
            if header.starts_with("Profile") {
                current = Some(Section {
                    is_relative: true,
                    ..Default::default()
                });
            }
            continue;
        }
        if let Some(sec) = current.as_mut() {
            if let Some((k, v)) = line.split_once('=') {
                let key = k.trim();
                let val = v.trim();
                if key.eq_ignore_ascii_case("Path") {
                    sec.path = Some(val.to_string());
                } else if key.eq_ignore_ascii_case("IsRelative") {
                    sec.is_relative = val == "1";
                } else if key.eq_ignore_ascii_case("Default") {
                    sec.is_default = val == "1";
                }
            }
        }
    }
    if let Some(sec) = current.take() {
        sections.push(sec);
    }

    sections.sort_by_key(|s| !s.is_default);
    sections
        .into_iter()
        .filter_map(|s| {
            let p = s.path?;
            if s.is_relative {
                Some(root.join(p))
            } else {
                Some(PathBuf::from(p))
            }
        })
        .collect()
}

/// Extracts `extensions.zotero.dataDir` from Zotero `prefs.js`, decoding JS
/// escapes (Windows backslashes `D:\\科研\\Zotero` and `\uXXXX` Unicode).
pub fn parse_zotero_data_dir_from_prefs(prefs_js: &str) -> Option<PathBuf> {
    let mut use_data_dir: Option<bool> = None;
    let mut data_dir: Option<String> = None;

    for line in prefs_js.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with("user_pref(") {
            continue;
        }
        if let Some(val) = extract_js_pref_raw_arg(trimmed, "extensions.zotero.useDataDir") {
            match val.trim() {
                "true" => use_data_dir = Some(true),
                "false" => use_data_dir = Some(false),
                _ => {}
            }
        } else if let Some(val) = extract_js_pref_raw_arg(trimmed, "extensions.zotero.dataDir") {
            let trimmed_val = val.trim();
            if trimmed_val.starts_with('"') && trimmed_val.ends_with('"') {
                if let Ok(decoded) = serde_json::from_str::<String>(trimmed_val) {
                    if !decoded.trim().is_empty() {
                        data_dir = Some(decoded);
                    }
                }
            }
        }
    }

    if use_data_dir == Some(false) {
        return None;
    }
    data_dir.map(PathBuf::from)
}

fn extract_js_pref_raw_arg<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let double_quoted = format!(r#"user_pref("{key}","#);
    let single_quoted = format!("user_pref('{key}',");
    let rest = line
        .strip_prefix(&double_quoted)
        .or_else(|| line.strip_prefix(&single_quoted))?;
    let end = rest.rfind(");").or_else(|| rest.rfind(')'))?;
    Some(rest[..end].trim())
}

/// Builds a SQLite read-only URI (`file:///...?mode=ro` or `&immutable=1`)
/// safely percent-encoding paths with spaces, Unicode, or Windows drive letters.
fn build_sqlite_ro_uri(path: &Path, immutable: bool) -> String {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };

    let raw = abs.to_string_lossy().replace('\\', "/");
    let normalized = if raw.starts_with('/') {
        raw
    } else {
        format!("/{raw}")
    };

    let mut encoded = String::with_capacity(normalized.len() + 24);
    encoded.push_str("file://");
    for byte in normalized.as_bytes() {
        match *byte {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'/'
            | b'-'
            | b'_'
            | b'.'
            | b'~'
            | b':' => encoded.push(*byte as char),
            _ => encoded.push_str(&format!("%{:02X}", byte)),
        }
    }
    encoded.push_str("?mode=ro");
    if immutable {
        encoded.push_str("&immutable=1");
    }
    encoded
}

/// Opens a Zotero SQLite database strictly read-only, falling back to
/// `immutable=1` if Zotero desktop holds a WAL lock or read-only directory.
pub fn open_zotero_readonly(path: &Path) -> Result<(Connection, bool), CiteError> {
    if !path.is_file() {
        return Err(CiteError::ZoteroDbNotFound(path.display().to_string()));
    }

    let flags =
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_NO_MUTEX;

    let uri_ro = build_sqlite_ro_uri(path, false);
    if let Ok(conn) = Connection::open_with_flags(&uri_ro, flags) {
        let _ = conn.busy_timeout(Duration::from_millis(300));
        if conn
            .query_row("SELECT 1 FROM sqlite_master LIMIT 1", [], |_| Ok(()))
            .is_ok()
        {
            return Ok((conn, false));
        }
    }

    let uri_imm = build_sqlite_ro_uri(path, true);
    let conn = Connection::open_with_flags(&uri_imm, flags)?;
    let _ = conn.busy_timeout(Duration::from_millis(300));
    conn.query_row("SELECT 1 FROM sqlite_master LIMIT 1", [], |_| Ok(()))?;
    Ok((conn, true))
}

/// Read-only Zotero SQLite citation backend supporting Zotero 6, 7, and 10 schemas.
pub struct ZoteroSqliteBackend {
    db_path: PathBuf,
    source: String,
    conn: Connection,
    immutable_fallback: bool,
    user_id: Option<String>,
    local_user_key: Option<String>,
}

impl ZoteroSqliteBackend {
    /// Opens a specific `zotero.sqlite` file (or folder containing it) read-only.
    pub fn open(path: &Path, source: impl Into<String>) -> Result<Self, CiteError> {
        let db_path = resolve_db_candidate(path);
        let (conn, immutable_fallback) = open_zotero_readonly(&db_path)?;
        let (user_id, local_user_key) = read_account_settings(&conn);
        Ok(Self {
            db_path,
            source: source.into(),
            conn,
            immutable_fallback,
            user_id,
            local_user_key,
        })
    }

    /// Discovers `zotero.sqlite` via the 6-level cascade and opens it read-only.
    pub fn discover_and_open(
        explicit_db: Option<&Path>,
        config_override: Option<&Path>,
    ) -> Result<Self, CiteError> {
        let discovery = discover_zotero_db(explicit_db, config_override)?;
        Self::open(&discovery.db_path, discovery.source)
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    pub fn source(&self) -> &str {
        &self.source
    }

    /// Returns diagnostic information about the discovered Zotero database.
    pub fn db_info(&self) -> Result<ZoteroDbInfo, CiteError> {
        let total_items: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0))
            .unwrap_or(0);
        let citable_items: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM items i
                 JOIN itemTypes it ON i.itemTypeID = it.itemTypeID
                 LEFT JOIN deletedItems di ON i.itemID = di.itemID
                 WHERE di.itemID IS NULL
                   AND it.typeName NOT IN ('attachment', 'note', 'annotation')",
                [],
                |r| r.get(0),
            )
            .unwrap_or(0);
        let schema_version: Option<i64> = self
            .conn
            .query_row(
                "SELECT version FROM version WHERE schema = 'userdata' LIMIT 1",
                [],
                |r| r.get(0),
            )
            .ok();

        Ok(ZoteroDbInfo {
            db_path: self.db_path.clone(),
            source: self.source.clone(),
            user_id: self.user_id.clone(),
            local_user_key: self.local_user_key.clone(),
            schema_version,
            citable_items: citable_items.max(0) as usize,
            total_items: total_items.max(0) as usize,
            immutable_fallback: self.immutable_fallback,
        })
    }

    /// Resolves exact Zotero item keys (e.g., `ABCD1234`) preserving caller order.
    pub fn get_by_keys(&self, keys: &[&str]) -> Result<Vec<BibEntry>, CiteError> {
        let mut entries = Vec::with_capacity(keys.len());
        for &key in keys {
            let trimmed = key.trim();
            if trimmed.is_empty() {
                continue;
            }
            let item_id: Option<i64> = self
                .conn
                .query_row(
                    "SELECT i.itemID FROM items i
                     LEFT JOIN deletedItems di ON i.itemID = di.itemID
                     WHERE i.key = ?1 AND di.itemID IS NULL
                     LIMIT 1",
                    params![trimmed],
                    |r| r.get(0),
                )
                .ok();
            let id = item_id.ok_or_else(|| CiteError::ItemKeyNotFound(trimmed.to_string()))?;
            entries.push(self.load_bib_entry(id)?);
        }
        if entries.is_empty() {
            return Err(CiteError::EmptyEntries);
        }
        Ok(entries)
    }

    /// Returns all non-deleted citable items (excluding attachments, notes, and annotations).
    pub fn all_citable_entries(&self) -> Result<Vec<BibEntry>, CiteError> {
        let mut stmt = self.conn.prepare(
            "SELECT i.itemID
             FROM items i
             JOIN itemTypes it ON i.itemTypeID = it.itemTypeID
             LEFT JOIN deletedItems di ON i.itemID = di.itemID
             WHERE di.itemID IS NULL
               AND it.typeName NOT IN ('attachment', 'note', 'annotation')
             ORDER BY i.dateModified DESC, i.itemID ASC",
        )?;
        let ids: Vec<i64> = stmt
            .query_map([], |r| r.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            out.push(self.load_bib_entry(id)?);
        }
        Ok(out)
    }

    /// Returns all non-deleted citable items belonging to a Zotero collection
    /// (matched by collection key or case-insensitive name, including subcollections).
    pub fn collection_entries(
        &self,
        collection_name_or_key: &str,
    ) -> Result<Vec<BibEntry>, CiteError> {
        let needle = collection_name_or_key.trim();
        if needle.is_empty() {
            return Err(CiteError::BibParse(
                "collection name or key cannot be empty".to_string(),
            ));
        }

        let has_collections: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='collections')
             AND EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='collectionItems')",
            [],
            |r| r.get(0),
        )?;
        if !has_collections {
            return Err(CiteError::BibParse(format!(
                "Zotero database does not contain collections tables (cannot resolve '{needle}')"
            )));
        }

        let has_deleted_cols: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='deletedCollections')",
            [],
            |r| r.get(0),
        )?;

        let deleted_root_clause = if has_deleted_cols {
            " AND NOT EXISTS (SELECT 1 FROM deletedCollections dc WHERE dc.collectionID = c.collectionID)"
        } else {
            ""
        };
        let deleted_child_clause = if has_deleted_cols {
            " WHERE NOT EXISTS (SELECT 1 FROM deletedCollections dc WHERE dc.collectionID = child.collectionID)"
        } else {
            ""
        };

        let root_sql = format!(
            "SELECT c.collectionID
             FROM collections c
             WHERE (c.key = ?1 OR LOWER(c.collectionName) = LOWER(?1)){deleted_root_clause}"
        );
        let mut root_stmt = self.conn.prepare(&root_sql)?;
        let has_match = root_stmt.exists(params![needle])?;
        if !has_match {
            return Err(CiteError::BibParse(format!(
                "Zotero collection not found: {needle}"
            )));
        }

        let items_sql = format!(
            "WITH RECURSIVE target_cols(collectionID) AS (
                 SELECT c.collectionID
                 FROM collections c
                 WHERE (c.key = ?1 OR LOWER(c.collectionName) = LOWER(?1)){deleted_root_clause}
                 UNION
                 SELECT child.collectionID
                 FROM collections child
                 JOIN target_cols parent ON child.parentCollectionID = parent.collectionID{deleted_child_clause}
             )
             SELECT i.itemID
             FROM items i
             JOIN itemTypes it ON i.itemTypeID = it.itemTypeID
             LEFT JOIN deletedItems di ON i.itemID = di.itemID
             WHERE i.itemID IN (
                 SELECT ci.itemID
                 FROM collectionItems ci
                 JOIN target_cols tc ON ci.collectionID = tc.collectionID
             )
               AND di.itemID IS NULL
               AND it.typeName NOT IN ('attachment', 'note', 'annotation')
             ORDER BY i.dateModified DESC, i.itemID ASC"
        );
        let mut stmt = self.conn.prepare(&items_sql)?;
        let ids: Vec<i64> = stmt
            .query_map(params![needle], |r| r.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            out.push(self.load_bib_entry(id)?);
        }
        Ok(out)
    }

    /// Searches Zotero items across key, title, creators, date, journal, and DOI.
    pub fn search_entries(&self, query: &str, limit: usize) -> Result<Vec<BibEntry>, CiteError> {
        let tokens: Vec<String> = query
            .split_whitespace()
            .map(|t| t.to_lowercase())
            .filter(|t| !t.is_empty())
            .collect();
        let effective_limit = limit.max(1);

        let mut sql_tokens: Vec<&str> = Vec::new();
        let mut unicode_tokens: Vec<&str> = Vec::new();
        for tok in &tokens {
            if can_push_sqlite_like(tok) {
                sql_tokens.push(tok.as_str());
            } else {
                unicode_tokens.push(tok.as_str());
            }
        }

        let mut sql = String::from(
            "SELECT i.itemID, i.key
             FROM items i
             JOIN itemTypes it ON i.itemTypeID = it.itemTypeID
             LEFT JOIN deletedItems di ON i.itemID = di.itemID
             WHERE di.itemID IS NULL
               AND it.typeName NOT IN ('attachment', 'note', 'annotation')",
        );
        let mut sql_params: Vec<rusqlite::types::Value> = Vec::with_capacity(sql_tokens.len() + 1);

        for tok in &sql_tokens {
            let pattern = escape_like_pattern(tok);
            let p_idx = sql_params.len() + 1;
            sql_params.push(rusqlite::types::Value::Text(pattern));
            let _ = write!(
                sql,
                " AND (
                    i.key LIKE ?{p_idx} ESCAPE '\\'
                    OR EXISTS (
                        SELECT 1
                        FROM itemData idata
                        JOIN fieldsCombined fc ON idata.fieldID = fc.fieldID
                        JOIN itemDataValues v ON idata.valueID = v.valueID
                        WHERE idata.itemID = i.itemID
                          AND fc.fieldName IN ('title', 'date', 'DOI', 'publicationTitle', 'journalAbbreviation', 'bookTitle')
                          AND CAST(v.value AS TEXT) LIKE ?{p_idx} ESCAPE '\\'
                    )
                    OR EXISTS (
                        SELECT 1
                        FROM itemCreators ic
                        JOIN creators c ON ic.creatorID = c.creatorID
                        WHERE ic.itemID = i.itemID
                          AND (
                              c.firstName LIKE ?{p_idx} ESCAPE '\\'
                              OR c.lastName LIKE ?{p_idx} ESCAPE '\\'
                          )
                    )
                )"
            );
        }

        sql.push_str(" ORDER BY i.dateModified DESC, i.itemID DESC");
        if unicode_tokens.is_empty() {
            let limit_idx = sql_params.len() + 1;
            sql_params.push(rusqlite::types::Value::Integer(effective_limit as i64));
            let _ = write!(sql, " LIMIT ?{limit_idx}");
        }

        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(sql_params.iter()), |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })?;

        let mut matched_ids = Vec::with_capacity(effective_limit.min(64));
        if unicode_tokens.is_empty() {
            for row_res in rows {
                let (id, _) = row_res?;
                matched_ids.push(id);
            }
        } else {
            let mut stmt_fields = self.conn.prepare(
                "SELECT CAST(v.value AS TEXT)
                 FROM itemData idata
                 JOIN fieldsCombined fc ON idata.fieldID = fc.fieldID
                 JOIN itemDataValues v ON idata.valueID = v.valueID
                 WHERE idata.itemID = ?1
                   AND fc.fieldName IN ('title', 'date', 'DOI', 'publicationTitle', 'journalAbbreviation', 'bookTitle')",
            )?;
            let mut stmt_creators = self.conn.prepare(
                "SELECT COALESCE(c.firstName, ''), COALESCE(c.lastName, '')
                 FROM itemCreators ic
                 JOIN creators c ON ic.creatorID = c.creatorID
                 WHERE ic.itemID = ?1",
            )?;

            for row_res in rows {
                let (id, key) = row_res?;
                if item_matches_unicode_tokens(
                    id,
                    &key,
                    &unicode_tokens,
                    &mut stmt_fields,
                    &mut stmt_creators,
                )? {
                    matched_ids.push(id);
                    if matched_ids.len() >= effective_limit {
                        break;
                    }
                }
            }
        }

        let mut out = Vec::with_capacity(matched_ids.len());
        for id in matched_ids {
            out.push(self.load_bib_entry(id)?);
        }
        Ok(out)
    }

    fn load_bib_entry(&self, item_id: i64) -> Result<BibEntry, CiteError> {
        let (key, type_name): (String, String) = self.conn.query_row(
            "SELECT i.key, it.typeName
             FROM items i
             JOIN itemTypes it ON i.itemTypeID = it.itemTypeID
             WHERE i.itemID = ?1",
            params![item_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;

        let mut fields: HashMap<String, String> = HashMap::new();
        {
            let mut stmt = self.conn.prepare(
                "SELECT fc.fieldName, v.value
                 FROM itemData idata
                 JOIN fieldsCombined fc ON idata.fieldID = fc.fieldID
                 JOIN itemDataValues v ON idata.valueID = v.valueID
                 WHERE idata.itemID = ?1",
            )?;
            let rows = stmt.query_map(params![item_id], |r| {
                let name: String = r.get(0)?;
                let val: rusqlite::types::Value = r.get(1)?;
                let val_str = match val {
                    rusqlite::types::Value::Text(s) => s,
                    rusqlite::types::Value::Integer(n) => n.to_string(),
                    rusqlite::types::Value::Real(f) => f.to_string(),
                    _ => String::new(),
                };
                Ok((name, val_str))
            })?;
            for row in rows {
                let (name, val) = row?;
                if !val.is_empty() {
                    fields.insert(name, val);
                }
            }
        }

        let mut authors: Vec<Value> = Vec::new();
        let mut editors: Vec<Value> = Vec::new();
        let mut translators: Vec<Value> = Vec::new();
        let mut first_author = String::new();

        {
            let mut stmt = self.conn.prepare(
                "SELECT ct.creatorType, COALESCE(c.firstName, ''), COALESCE(c.lastName, ''), COALESCE(c.fieldMode, 0)
                 FROM itemCreators ic
                 JOIN creators c ON ic.creatorID = c.creatorID
                 JOIN creatorTypes ct ON ic.creatorTypeID = ct.creatorTypeID
                 WHERE ic.itemID = ?1
                 ORDER BY ic.orderIndex ASC",
            )?;
            let rows = stmt.query_map(params![item_id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            })?;
            for row in rows {
                let (ctype, given, family, field_mode) = row?;
                let csl_person = if field_mode == 1 || (given.trim().is_empty() && !family.trim().is_empty()) {
                    if given.trim().is_empty() && field_mode == 0 {
                        json!({ "family": family.trim() })
                    } else {
                        json!({ "literal": family.trim() })
                    }
                } else {
                    json!({ "family": family.trim(), "given": given.trim() })
                };

                match ctype.as_str() {
                    "author" => {
                        if first_author.is_empty() {
                            first_author = family.trim().to_string();
                        }
                        authors.push(csl_person);
                    }
                    "editor" => editors.push(csl_person),
                    "translator" => translators.push(csl_person),
                    _ => {
                        if first_author.is_empty() {
                            first_author = family.trim().to_string();
                        }
                        authors.push(csl_person);
                    }
                }
            }
        }

        let title = fields.get("title").cloned().unwrap_or_default();
        let raw_date = fields.get("date").cloned().unwrap_or_default();
        let year = extract_year(&raw_date).unwrap_or_default();
        if first_author.is_empty() {
            first_author = "Unknown".to_string();
        }

        let mut csl = Map::new();
        csl.insert("id".to_string(), json!(item_id));
        csl.insert("type".to_string(), json!(zotero_type_to_csl(&type_name)));
        if !title.is_empty() {
            csl.insert("title".to_string(), json!(title));
        }
        insert_opt_str(&mut csl, "container-title", fields.get("publicationTitle").or_else(|| fields.get("bookTitle")));
        insert_opt_str(&mut csl, "container-title-short", fields.get("journalAbbreviation"));
        insert_opt_str(&mut csl, "volume", fields.get("volume"));
        insert_opt_str(&mut csl, "issue", fields.get("issue"));
        insert_opt_str(&mut csl, "page", fields.get("pages"));
        insert_opt_str(&mut csl, "DOI", fields.get("DOI"));
        insert_opt_str(&mut csl, "URL", fields.get("url").or_else(|| fields.get("URL")));
        insert_opt_str(&mut csl, "publisher", fields.get("publisher"));
        insert_opt_str(&mut csl, "publisher-place", fields.get("place"));
        insert_opt_str(&mut csl, "ISBN", fields.get("ISBN"));
        insert_opt_str(&mut csl, "ISSN", fields.get("ISSN"));

        if !authors.is_empty() {
            csl.insert("author".to_string(), Value::Array(authors));
        }
        if !editors.is_empty() {
            csl.insert("editor".to_string(), Value::Array(editors));
        }
        if !translators.is_empty() {
            csl.insert("translator".to_string(), Value::Array(translators));
        }
        if let Ok(year_num) = year.parse::<i64>() {
            csl.insert("issued".to_string(), json!({ "date-parts": [[year_num]] }));
        } else if !raw_date.is_empty() {
            csl.insert("issued".to_string(), json!({ "literal": raw_date }));
        }

        let uri = format!(
            "http://zotero.org/users/{}/items/{key}",
            self.uri_account_segment()
        );

        Ok(BibEntry {
            key,
            uri,
            title,
            first_author,
            year,
            csl_json: Value::Object(csl),
        })
    }

    fn uri_account_segment(&self) -> String {
        if let Some(uid) = self.user_id.as_deref().filter(|s| !s.is_empty()) {
            uid.to_string()
        } else if let Some(local) = self.local_user_key.as_deref().filter(|s| !s.is_empty()) {
            format!("local/{local}")
        } else {
            "0".to_string()
        }
    }
}

impl CitationBackend for ZoteroSqliteBackend {
    fn name(&self) -> &'static str {
        "zotero-sqlite"
    }

    fn search(&self, query: &str, limit: usize) -> Result<Vec<BibEntry>, CiteError> {
        self.search_entries(query, limit)
    }

    fn render_citation_xml(
        &self,
        entries: &[BibEntry],
        display_label: &str,
        mode: CitationInsertMode,
    ) -> Result<String, CiteError> {
        match mode {
            CitationInsertMode::Live => {
                let cid = crate::backend::generate_citation_id();
                let label = if !display_label.trim().is_empty() {
                    display_label.to_string()
                } else {
                    format!(
                        "[{}]",
                        entries
                            .iter()
                            .map(|e| format!("{} {}", e.first_author, e.year))
                            .collect::<Vec<_>>()
                            .join("; ")
                    )
                };
                ZoteroLiveBuilder::build_field_xml(&cid, entries, &label, true)
            }
            CitationInsertMode::Placeholder => {
                ZoteroPlaceholderBackend.render_citation_xml(entries, display_label, mode)
            }
            CitationInsertMode::EndnoteTemp => crate::backend::EndnoteTempBuilder::build_temp_xml_styled(
                entries,
                &wordx_span::RunStyle::default(),
            ),
        }
    }
}

fn can_push_sqlite_like(tok_lower: &str) -> bool {
    tok_lower.chars().all(|c| {
        c.is_ascii()
            || (c.to_uppercase().count() == 1
                && c.to_uppercase().next() == Some(c)
                && c.to_lowercase().count() == 1
                && c.to_lowercase().next() == Some(c))
    })
}

fn escape_like_pattern(tok: &str) -> String {
    let mut out = String::with_capacity(tok.len() + 4);
    out.push('%');
    for ch in tok.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out.push('%');
    out
}

fn contains_ci(haystack: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    if haystack.is_ascii() && needle_lower.is_ascii() {
        let nb = needle_lower.as_bytes();
        return haystack
            .as_bytes()
            .windows(nb.len())
            .any(|w| w.eq_ignore_ascii_case(nb));
    }
    'outer: for (start, _) in haystack.char_indices() {
        let mut h_chars = haystack[start..].chars().flat_map(|c| c.to_lowercase());
        for n_ch in needle_lower.chars() {
            match h_chars.next() {
                Some(h_ch) if h_ch == n_ch => {}
                _ => continue 'outer,
            }
        }
        return true;
    }
    false
}

fn item_matches_unicode_tokens(
    item_id: i64,
    key: &str,
    tokens: &[&str],
    stmt_fields: &mut rusqlite::Statement<'_>,
    stmt_creators: &mut rusqlite::Statement<'_>,
) -> Result<bool, CiteError> {
    let mut matched = vec![false; tokens.len()];
    for (idx, tok) in tokens.iter().enumerate() {
        if contains_ci(key, tok) {
            matched[idx] = true;
        }
    }
    if matched.iter().all(|&m| m) {
        return Ok(true);
    }

    {
        let mut rows = stmt_fields.query(params![item_id])?;
        while let Some(row) = rows.next()? {
            let val: Option<String> = row.get(0)?;
            if let Some(ref s) = val {
                for (idx, tok) in tokens.iter().enumerate() {
                    if !matched[idx] && contains_ci(s, tok) {
                        matched[idx] = true;
                    }
                }
                if matched.iter().all(|&m| m) {
                    return Ok(true);
                }
            }
        }
    }

    {
        let mut rows = stmt_creators.query(params![item_id])?;
        while let Some(row) = rows.next()? {
            let first: String = row.get(0)?;
            let last: String = row.get(1)?;
            for (idx, tok) in tokens.iter().enumerate() {
                if !matched[idx] && (contains_ci(&first, tok) || contains_ci(&last, tok)) {
                    matched[idx] = true;
                }
            }
            if matched.iter().all(|&m| m) {
                return Ok(true);
            }
        }
    }

    Ok(matched.iter().all(|&m| m))
}

fn read_account_settings(conn: &Connection) -> (Option<String>, Option<String>) {
    let user_id = conn
        .query_row(
            "SELECT value FROM settings WHERE setting = 'account' AND key = 'userID' LIMIT 1",
            [],
            |r| r.get::<_, rusqlite::types::Value>(0),
        )
        .ok()
        .and_then(sqlite_val_to_nonempty_string);

    let local_user_key = conn
        .query_row(
            "SELECT value FROM settings WHERE setting = 'account' AND key = 'localUserKey' LIMIT 1",
            [],
            |r| r.get::<_, rusqlite::types::Value>(0),
        )
        .ok()
        .and_then(sqlite_val_to_nonempty_string);

    (user_id, local_user_key)
}

fn sqlite_val_to_nonempty_string(val: rusqlite::types::Value) -> Option<String> {
    let s = match val {
        rusqlite::types::Value::Text(s) => s,
        rusqlite::types::Value::Integer(n) => n.to_string(),
        rusqlite::types::Value::Real(f) => f.to_string(),
        _ => return None,
    };
    if s.trim().is_empty() {
        None
    } else {
        Some(s)
    }
}

fn insert_opt_str(map: &mut Map<String, Value>, key: &str, val: Option<&String>) {
    if let Some(v) = val {
        if !v.trim().is_empty() {
            map.insert(key.to_string(), json!(v));
        }
    }
}

fn extract_year(raw_date: &str) -> Option<String> {
    let bytes = raw_date.as_bytes();
    for win in bytes.windows(4) {
        if win.iter().all(|b| b.is_ascii_digit()) {
            let s = std::str::from_utf8(win).ok()?;
            if let Ok(y) = s.parse::<u16>() {
                if (1800..=2100).contains(&y) {
                    return Some(s.to_string());
                }
            }
        }
    }
    None
}

fn zotero_type_to_csl(type_name: &str) -> &'static str {
    match type_name {
        "journalArticle" => "article-journal",
        "book" => "book",
        "bookSection" => "chapter",
        "conferencePaper" => "paper-conference",
        "thesis" => "thesis",
        "report" => "report",
        "webpage" => "webpage",
        "preprint" => "article",
        "manuscript" => "manuscript",
        _ => "article-journal",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = env::temp_dir().join(format!("wordx_cite_{label}_{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn create_sample_zotero_db(path: &Path) {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(
            "
            CREATE TABLE version (schema TEXT PRIMARY KEY, version INT NOT NULL);
            INSERT INTO version VALUES ('userdata', 120);
            CREATE TABLE settings (setting TEXT NOT NULL, key TEXT NOT NULL, value);
            INSERT INTO settings VALUES ('account', 'userID', 12345678);
            INSERT INTO settings VALUES ('account', 'localUserKey', 'LOCALKEY1');

            CREATE TABLE itemTypes (itemTypeID INTEGER PRIMARY KEY, typeName TEXT);
            INSERT INTO itemTypes VALUES (1, 'journalArticle'), (2, 'attachment');

            CREATE TABLE items (
                itemID INTEGER PRIMARY KEY,
                itemTypeID INT NOT NULL,
                dateAdded TEXT,
                dateModified TEXT,
                key TEXT NOT NULL
            );
            INSERT INTO items VALUES
                (10, 1, '2025-01-01', '2026-01-02', 'ABCD1234'),
                (11, 1, '2025-02-01', '2026-02-02', 'DELETED1'),
                (12, 2, '2025-02-01', '2026-02-02', 'ATTACH01');

            CREATE TABLE deletedItems (itemID INTEGER PRIMARY KEY);
            INSERT INTO deletedItems VALUES (11);

            CREATE TABLE fieldsCombined (fieldID INTEGER PRIMARY KEY, fieldName TEXT);
            INSERT INTO fieldsCombined VALUES
                (1, 'title'), (2, 'date'), (3, 'DOI'),
                (4, 'publicationTitle'), (5, 'volume'), (6, 'pages'), (7, 'journalAbbreviation');

            CREATE TABLE itemDataValues (valueID INTEGER PRIMARY KEY, value);
            INSERT INTO itemDataValues VALUES
                (101, 'A mechanism for cross-equatorial heat transport'),
                (102, '2013-09-00 Sep 2013'),
                (103, '10.1038/ngeo1924'),
                (104, 'Nature Geoscience'),
                (105, '6'),
                (106, '705-710'),
                (107, 'Nat. Geosci.');

            CREATE TABLE itemData (itemID INT, fieldID INT, valueID INT);
            INSERT INTO itemData VALUES
                (10, 1, 101), (10, 2, 102), (10, 3, 103),
                (10, 4, 104), (10, 5, 105), (10, 6, 106), (10, 7, 107);

            CREATE TABLE creatorTypes (creatorTypeID INTEGER PRIMARY KEY, creatorType TEXT);
            INSERT INTO creatorTypes VALUES (1, 'author');

            CREATE TABLE creators (creatorID INTEGER PRIMARY KEY, firstName TEXT, lastName TEXT, fieldMode INT);
            INSERT INTO creators VALUES (201, 'Dargan M. W.', 'Frierson', 0);

            CREATE TABLE itemCreators (itemID INT, creatorID INT, creatorTypeID INT, orderIndex INT);
            INSERT INTO itemCreators VALUES (10, 201, 1, 0);
            ",
        )
        .unwrap();
    }

    #[test]
    fn parses_windows_and_unicode_prefs_js() {
        let prefs = r#"
user_pref("extensions.zotero.useDataDir", true);
user_pref("extensions.zotero.dataDir", "D:\\\u79d1\u7814\\ZoteroLibrary");
"#;
        let parsed = parse_zotero_data_dir_from_prefs(prefs).unwrap();
        assert_eq!(parsed, PathBuf::from(r"D:\科研\ZoteroLibrary"));

        let disabled = r#"
user_pref("extensions.zotero.useDataDir", false);
user_pref("extensions.zotero.dataDir", "/Volumes/SSD/Zotero");
"#;
        assert!(parse_zotero_data_dir_from_prefs(disabled).is_none());
    }

    #[test]
    fn discovers_db_from_profiles_ini_and_prefs_js() {
        let dir = make_temp_dir("discover");
        let profile_root = dir.join("AppSupport/Zotero");
        let profile_dir = profile_root.join("Profiles/abc.default");
        let custom_data = dir.join("ExternalSSD/MyZotero");
        fs::create_dir_all(&profile_dir).unwrap();
        fs::create_dir_all(&custom_data).unwrap();

        let db_file = custom_data.join("zotero.sqlite");
        create_sample_zotero_db(&db_file);

        fs::write(
            profile_root.join("profiles.ini"),
            "[Profile0]\nName=default\nIsRelative=1\nPath=Profiles/abc.default\nDefault=1\n",
        )
        .unwrap();
        let json_dir = serde_json::to_string(&custom_data.to_string_lossy().to_string()).unwrap();
        fs::write(
            profile_dir.join("prefs.js"),
            format!(
                "user_pref(\"extensions.zotero.useDataDir\", true);\nuser_pref(\"extensions.zotero.dataDir\", {json_dir});\n"
            ),
        )
        .unwrap();

        let found = discover_zotero_db_with_roots(
            None,
            None,
            None,
            None,
            &[profile_root],
            Some(&dir.join("MissingDefault")),
        )
        .unwrap();
        assert_eq!(found.db_path, db_file);
        assert!(found.source.starts_with("prefs.js"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn searches_and_maps_csl_json_readonly() {
        let dir = make_temp_dir("query");
        let db_file = dir.join("zotero.sqlite");
        create_sample_zotero_db(&db_file);

        let backend = ZoteroSqliteBackend::open(&db_file, "test").unwrap();
        let info = backend.db_info().unwrap();
        assert_eq!(info.user_id.as_deref(), Some("12345678"));
        assert_eq!(info.citable_items, 1);
        assert_eq!(info.total_items, 3);

        let hits = backend.search_entries("Frierson 2013", 5).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].key, "ABCD1234");
        assert_eq!(
            hits[0].uri,
            "http://zotero.org/users/12345678/items/ABCD1234"
        );
        assert_eq!(hits[0].csl_json["type"], "article-journal");
        assert_eq!(hits[0].csl_json["DOI"], "10.1038/ngeo1924");
        assert_eq!(hits[0].csl_json["issued"]["date-parts"][0][0], 2013);

        let exact = backend.get_by_keys(&["ABCD1234"]).unwrap();
        assert_eq!(exact[0].first_author, "Frierson");

        drop(backend);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn search_escapes_sqlite_wildcards_and_handles_unicode_ci_and_large_db() {
        let dir = make_temp_dir("perf_search");
        let db_file = dir.join("zotero.sqlite");
        {
            let conn = Connection::open(&db_file).unwrap();
            conn.execute_batch(
                "
                CREATE TABLE version (schema TEXT PRIMARY KEY, version INT NOT NULL);
                INSERT INTO version VALUES ('userdata', 120);
                CREATE TABLE settings (setting TEXT NOT NULL, key TEXT NOT NULL, value);
                CREATE TABLE itemTypes (itemTypeID INTEGER PRIMARY KEY, typeName TEXT);
                INSERT INTO itemTypes VALUES (1, 'journalArticle'), (2, 'attachment');
                CREATE TABLE items (
                    itemID INTEGER PRIMARY KEY,
                    itemTypeID INT NOT NULL,
                    dateAdded TEXT,
                    dateModified TEXT,
                    key TEXT NOT NULL
                );
                CREATE TABLE deletedItems (itemID INTEGER PRIMARY KEY);
                CREATE TABLE fieldsCombined (fieldID INTEGER PRIMARY KEY, fieldName TEXT);
                INSERT INTO fieldsCombined VALUES
                    (1, 'title'), (2, 'date'), (3, 'DOI'), (4, 'publicationTitle');
                CREATE TABLE itemDataValues (valueID INTEGER PRIMARY KEY, value);
                CREATE TABLE itemData (itemID INT, fieldID INT, valueID INT);
                CREATE TABLE creatorTypes (creatorTypeID INTEGER PRIMARY KEY, creatorType TEXT);
                INSERT INTO creatorTypes VALUES (1, 'author');
                CREATE TABLE creators (creatorID INTEGER PRIMARY KEY, firstName TEXT, lastName TEXT, fieldMode INT);
                CREATE TABLE itemCreators (itemID INT, creatorID INT, creatorTypeID INT, orderIndex INT);
                ",
            )
            .unwrap();

            let tx = conn.unchecked_transaction().unwrap();
            {
                let mut ins_item = tx
                    .prepare("INSERT INTO items VALUES (?1, ?2, '2025-01-01', ?3, ?4)")
                    .unwrap();
                let mut ins_val = tx
                    .prepare("INSERT INTO itemDataValues VALUES (?1, ?2)")
                    .unwrap();
                let mut ins_data = tx
                    .prepare("INSERT INTO itemData VALUES (?1, ?2, ?3)")
                    .unwrap();
                let mut ins_creator = tx
                    .prepare("INSERT INTO creators VALUES (?1, ?2, ?3, 0)")
                    .unwrap();
                let mut ins_ic = tx
                    .prepare("INSERT INTO itemCreators VALUES (?1, ?2, 1, 0)")
                    .unwrap();

                // Populate 2,000 bulk items + 1 attachment + 1 deleted
                for idx in 1..=2000i64 {
                    let key = format!("BULK{idx:04}");
                    let mdate = format!("2025-01-{:02}T00:{:02}:00Z", (idx % 28) + 1, idx % 60);
                    ins_item.execute(params![idx, 1, mdate, key]).unwrap();
                    let v_base = idx * 10;
                    ins_val
                        .execute(params![v_base + 1, format!("Background paper number {idx}")])
                        .unwrap();
                    ins_val.execute(params![v_base + 2, "2022"]).unwrap();
                    ins_data.execute(params![idx, 1, v_base + 1]).unwrap();
                    ins_data.execute(params![idx, 2, v_base + 2]).unwrap();
                    ins_creator
                        .execute(params![idx, "Alex", format!("Author{idx}")])
                        .unwrap();
                    ins_ic.execute(params![idx, idx]).unwrap();
                }

                // Special wildcard-trap items
                // 2001: literal "50%_growth" and backslash "a\b"
                ins_item
                    .execute(params![2001, 1, "2026-03-01T00:00:00Z", "WILD0001"])
                    .unwrap();
                ins_val
                    .execute(params![30001, r"Hadley 50%_growth in a\b basin"])
                    .unwrap();
                ins_val.execute(params![30002, "2024"]).unwrap();
                ins_data.execute(params![2001, 1, 30001]).unwrap();
                ins_data.execute(params![2001, 2, 30002]).unwrap();
                ins_creator.execute(params![2001, "Hans", "Müller"]).unwrap();
                ins_ic.execute(params![2001, 2001]).unwrap();

                // 2002: decoy without literal % or _ ("500Xgrowth", "axb")
                ins_item
                    .execute(params![2002, 1, "2026-03-02T00:00:00Z", "DECOY002"])
                    .unwrap();
                ins_val
                    .execute(params![30003, "Hadley 500Xgrowth in axb basin"])
                    .unwrap();
                ins_val.execute(params![30004, "2024"]).unwrap();
                ins_data.execute(params![2002, 1, 30003]).unwrap();
                ins_data.execute(params![2002, 2, 30004]).unwrap();

                // 2003: CJK + accented Unicode
                ins_item
                    .execute(params![2003, 1, "2026-03-03T00:00:00Z", "CJK00003"])
                    .unwrap();
                ins_val
                    .execute(params![30005, "气候变化与热带环流 Électricité"])
                    .unwrap();
                ins_val.execute(params![30006, "2025"]).unwrap();
                ins_data.execute(params![2003, 1, 30005]).unwrap();
                ins_data.execute(params![2003, 2, 30006]).unwrap();
            }
            tx.commit().unwrap();
        }

        let backend = ZoteroSqliteBackend::open(&db_file, "perf").unwrap();

        // Empty query obeys limit and dateModified DESC ordering
        let latest = backend.search_entries("", 2).unwrap();
        assert_eq!(latest.len(), 2);
        assert_eq!(latest[0].key, "CJK00003");
        assert_eq!(latest[1].key, "DECOY002");

        // Literal wildcard characters % _ \ must NOT act as SQLite wildcards
        let pct_hits = backend.search_entries("50% 2024", 10).unwrap();
        assert_eq!(pct_hits.len(), 1);
        assert_eq!(pct_hits[0].key, "WILD0001");

        let underscore_hits = backend.search_entries("50%_growth", 10).unwrap();
        assert_eq!(underscore_hits.len(), 1);
        assert_eq!(underscore_hits[0].key, "WILD0001");

        let slash_hits = backend.search_entries(r"a\b", 10).unwrap();
        assert_eq!(slash_hits.len(), 1);
        assert_eq!(slash_hits[0].key, "WILD0001");

        // Non-ASCII accented Unicode case-insensitive search + multi-token AND
        let umlaut_hits = backend.search_entries("müller 2024", 10).unwrap();
        assert_eq!(umlaut_hits.len(), 1);
        assert_eq!(umlaut_hits[0].key, "WILD0001");

        let accent_hits = backend.search_entries("électricité 气候", 10).unwrap();
        assert_eq!(accent_hits.len(), 1);
        assert_eq!(accent_hits[0].key, "CJK00003");

        // 2,000-entry multi-token exact lookup
        let bulk_hit = backend.search_entries("Author1777 2022", 10).unwrap();
        assert_eq!(bulk_hit.len(), 1);
        assert_eq!(bulk_hit[0].key, "BULK1777");

        drop(backend);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn all_citable_and_collection_entries_filter_deleted_and_resolve_subcollections() {
        let dir = env::temp_dir().join(format!("wordx_zotero_cols_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let db_file = dir.join("zotero.sqlite");
        create_sample_zotero_db(&db_file);

        {
            let conn = Connection::open(&db_file).unwrap();
            conn.execute_batch(
                "
                CREATE TABLE collections (
                    collectionID INTEGER PRIMARY KEY,
                    collectionName TEXT NOT NULL,
                    parentCollectionID INTEGER,
                    key TEXT NOT NULL
                );
                CREATE TABLE deletedCollections (
                    collectionID INTEGER PRIMARY KEY
                );
                CREATE TABLE collectionItems (
                    collectionID INTEGER NOT NULL,
                    itemID INTEGER NOT NULL
                );
                INSERT INTO items VALUES (13, 1, '2026-03-04T00:00:00Z', '2026-03-04T00:00:00Z', 'SUBCOL13');
                INSERT INTO itemDataValues VALUES (90, 'Subcollection Paper'), (91, '2025');
                INSERT INTO itemData VALUES (13, 1, 90), (13, 2, 91);

                INSERT INTO collections VALUES
                    (1, 'Hadley Paper', NULL, 'COLROOT1'),
                    (2, 'Subfigures', 1, 'COLSUB02'),
                    (3, 'Trashed Col', NULL, 'COLDEL03');
                INSERT INTO deletedCollections VALUES (3);
                INSERT INTO collectionItems VALUES (1, 10), (2, 13), (3, 11);
                ",
            )
            .unwrap();
        }

        let backend = ZoteroSqliteBackend::open(&db_file, "cols").unwrap();

        let all = backend.all_citable_entries().unwrap();
        let all_keys: Vec<&str> = all.iter().map(|e| e.key.as_str()).collect();
        // 10 (ABCD1234), 13 (SUBCOL13) — excludes 12 (ATTACH01) and 11 (DELETED1)
        assert_eq!(all_keys, vec!["SUBCOL13", "ABCD1234"]);

        let by_name = backend.collection_entries("hadley paper").unwrap();
        let col_keys: Vec<&str> = by_name.iter().map(|e| e.key.as_str()).collect();
        assert_eq!(col_keys, vec!["SUBCOL13", "ABCD1234"]);

        let by_key = backend.collection_entries("COLSUB02").unwrap();
        assert_eq!(by_key.len(), 1);
        assert_eq!(by_key[0].key, "SUBCOL13");

        let err = backend.collection_entries("Trashed Col").unwrap_err();
        assert!(err.to_string().contains("not found"));

        drop(backend);
        let _ = fs::remove_dir_all(&dir);
    }
}
