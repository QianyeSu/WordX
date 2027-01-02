use std::path::Path;

use serde::Serialize;
use wordx_pkg::DocxPackage;
use wordx_span::{
    DocumentProtectionHash, DocumentProtectionInfo, DocumentProtectionSpec, ProtectionMode,
    clear_document_protection, generate_agile_password_hash, parse_document_protection,
    parse_document_protection_with_hash, set_document_protection, verify_agile_password_hash,
};

use crate::commands::{CommitOptions, commit_package};
use crate::doc_cmds::ensure_settings_part_registered;
use crate::output::emit_write_json;

const SETTINGS_PART: &str = "word/settings.xml";

/// Result of applying `protect set` to an open [`DocxPackage`].
#[derive(Debug, Clone, Serialize)]
pub struct ProtectSetResult {
    pub protected: bool,
    pub mode: ProtectionMode,
    pub enforced: bool,
    pub formatting: bool,
    pub password_protected: bool,
    pub track_revisions_enabled: bool,
    pub settings_part_created: bool,
    pub current_password_verified: bool,
    pub force_bypassed: bool,
}

/// Result of applying `protect clear` to an open [`DocxPackage`].
#[derive(Debug, Clone, Serialize)]
pub struct ProtectClearResult {
    pub cleared: bool,
    pub was_protected: bool,
    pub previous_mode: ProtectionMode,
    pub password_verified: bool,
    pub force_bypassed: bool,
}

#[derive(Debug, Serialize)]
struct ProtectSetCliReport {
    #[serde(flatten)]
    result: ProtectSetResult,
    dry_run: bool,
    destination: Option<String>,
}

#[derive(Debug, Serialize)]
struct ProtectClearCliReport {
    #[serde(flatten)]
    result: ProtectClearResult,
    dry_run: bool,
    destination: Option<String>,
}

/// Verifies permission to modify or clear an existing password-protected `<w:documentProtection>`.
/// Returns `(password_verified, force_bypassed)`.
fn verify_existing_protection(
    info: &DocumentProtectionInfo,
    hash_opt: Option<&DocumentProtectionHash>,
    password: Option<&str>,
    force: bool,
    password_flag_hint: &str,
) -> Result<(bool, bool), String> {
    if !info.password_protected {
        return Ok((false, false));
    }
    if force {
        return Ok((false, true));
    }
    let Some(pw) = password else {
        return Err(format!(
            "document is password-protected; supply {password_flag_hint} to verify, or pass --force (force=true) to bypass password verification"
        ));
    };
    let params = hash_opt
        .ok_or_else(|| "missing password hash metadata on <w:documentProtection>".to_string())?;
    let matched = verify_agile_password_hash(pw, params)?;
    if !matched {
        return Err("incorrect password for document protection".to_string());
    }
    Ok((true, false))
}

/// Inspects `<w:documentProtection>` in `word/settings.xml` of `pkg`.
pub fn apply_protect_get(pkg: &DocxPackage) -> DocumentProtectionInfo {
    let settings_xml = pkg.read_part_string(SETTINGS_PART).ok();
    parse_document_protection(settings_xml.as_deref())
}

/// Sets or updates `<w:documentProtection>` in `word/settings.xml` of `pkg`, registering the
/// settings part when newly created and enabling `<w:trackRevisions/>` for `trackedChanges`.
/// When the document already has a password-protected `<w:documentProtection>`, requires either
/// `current_password` verification or `force == true`.
pub fn apply_protect_set_pkg(
    pkg: &mut DocxPackage,
    mode_raw: &str,
    password: Option<&str>,
    current_password: Option<&str>,
    formatting: bool,
    force: bool,
) -> Result<ProtectSetResult, String> {
    let mode = ProtectionMode::parse_flexible(mode_raw)?;
    if mode == ProtectionMode::None && !formatting {
        return Err(
            "mode 'none' without --formatting leaves document unprotected; use `protect clear` to remove protection"
                .to_string(),
        );
    }

    let existing_settings = pkg.read_part_string(SETTINGS_PART).ok();
    let settings_part_created = existing_settings.is_none();
    let (existing_info, existing_hash_opt) =
        parse_document_protection_with_hash(existing_settings.as_deref());
    let (current_password_verified, force_bypassed) = verify_existing_protection(
        &existing_info,
        existing_hash_opt.as_ref(),
        current_password,
        force,
        "--current-password (or current_password in MCP)",
    )?;

    let password_hash = match password {
        Some(pw) => Some(generate_agile_password_hash(pw)?),
        None => None,
    };

    let spec = DocumentProtectionSpec {
        mode,
        formatting,
        password_hash,
    };
    let updated_xml =
        set_document_protection(existing_settings.as_deref(), &spec).map_err(|e| e.to_string())?;
    pkg.set_part_string(SETTINGS_PART, &updated_xml);
    ensure_settings_part_registered(pkg)?;

    let info = parse_document_protection(Some(&updated_xml));
    let track_revisions_enabled = mode == ProtectionMode::TrackedChanges;
    Ok(ProtectSetResult {
        protected: info.protected,
        mode: info.mode,
        enforced: info.enforced,
        formatting: info.formatting,
        password_protected: info.password_protected,
        track_revisions_enabled,
        settings_part_created,
        current_password_verified,
        force_bypassed,
    })
}

/// Clears `<w:documentProtection>` from `word/settings.xml` of `pkg`, verifying `password`
/// against the stored Agile hash when password-protected unless `force` is `true`.
pub fn apply_protect_clear_pkg(
    pkg: &mut DocxPackage,
    password: Option<&str>,
    force: bool,
) -> Result<ProtectClearResult, String> {
    let existing_settings = pkg.read_part_string(SETTINGS_PART).ok();
    let (info, hash_opt) = parse_document_protection_with_hash(existing_settings.as_deref());

    if hash_opt.is_none() {
        return Ok(ProtectClearResult {
            cleared: false,
            was_protected: false,
            previous_mode: ProtectionMode::None,
            password_verified: false,
            force_bypassed: false,
        });
    }

    let (password_verified, force_bypassed) = verify_existing_protection(
        &info,
        hash_opt.as_ref(),
        password,
        force,
        "--password (or password in MCP)",
    )?;

    let cleared_xml =
        clear_document_protection(existing_settings.as_deref()).map_err(|e| e.to_string())?;
    let cleared = if let Some(updated_xml) = cleared_xml {
        pkg.set_part_string(SETTINGS_PART, &updated_xml);
        true
    } else {
        false
    };

    Ok(ProtectClearResult {
        cleared,
        was_protected: info.protected,
        previous_mode: info.mode,
        password_verified,
        force_bypassed,
    })
}

pub fn cmd_protect_get(path: &Path, json_out: bool) -> Result<(), String> {
    let pkg = DocxPackage::open(path).map_err(|e| e.to_string())?;
    let info = apply_protect_get(&pkg);
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&info).map_err(|e| e.to_string())?
        );
    } else {
        println!(
            "protected={}, mode={}, enforced={}, formatting={}, password_protected={}",
            info.protected,
            info.mode.as_ooxml_str(),
            info.enforced,
            info.formatting,
            info.password_protected,
        );
    }
    Ok(())
}

pub fn cmd_protect_set(
    input: &Path,
    output: Option<&Path>,
    mode: &str,
    password: Option<&str>,
    current_password: Option<&str>,
    formatting: bool,
    force: bool,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let res = apply_protect_set_pkg(
        &mut pkg,
        mode,
        password,
        current_password,
        formatting,
        force,
    )?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;
    let out = ProtectSetCliReport {
        result: res,
        dry_run: save_rep.is_none(),
        destination: save_rep
            .as_ref()
            .map(|s| s.destination.display().to_string()),
    };
    if json_out {
        emit_write_json(&out, dest, dry_run, save_rep.as_ref())?;
    } else {
        let prefix = if out.dry_run { "[DRY-RUN]" } else { "[OK]" };
        println!(
            "{prefix} Set document protection (mode={}, formatting={}, password_protected={}, track_revisions_enabled={}){}",
            out.result.mode.as_ooxml_str(),
            out.result.formatting,
            out.result.password_protected,
            out.result.track_revisions_enabled,
            out.destination
                .as_deref()
                .map(|d| format!(" -> {d}"))
                .unwrap_or_default(),
        );
    }
    Ok(())
}

pub fn cmd_protect_clear(
    input: &Path,
    output: Option<&Path>,
    password: Option<&str>,
    force: bool,
    commit: CommitOptions,
    json_out: bool,
) -> Result<(), String> {
    let dest = output.unwrap_or(input);
    let dry_run = commit.dry_run;
    let mut pkg = DocxPackage::open(input).map_err(|e| e.to_string())?;
    let res = apply_protect_clear_pkg(&mut pkg, password, force)?;
    let save_rep = commit_package(&mut pkg, input, dest, false, commit)?;
    let out = ProtectClearCliReport {
        result: res,
        dry_run: save_rep.is_none(),
        destination: save_rep
            .as_ref()
            .map(|s| s.destination.display().to_string()),
    };
    if json_out {
        emit_write_json(&out, dest, dry_run, save_rep.as_ref())?;
    } else {
        let prefix = if out.dry_run { "[DRY-RUN]" } else { "[OK]" };
        if out.result.cleared {
            let bypass = if out.result.force_bypassed {
                " (password verification bypassed via --force)"
            } else if out.result.password_verified {
                " (password verified)"
            } else {
                ""
            };
            println!(
                "{prefix} Cleared document protection (previous_mode={}){bypass}{}",
                out.result.previous_mode.as_ooxml_str(),
                out.destination
                    .as_deref()
                    .map(|d| format!(" -> {d}"))
                    .unwrap_or_default(),
            );
        } else {
            println!("{prefix} Document is not protected; nothing to clear.");
        }
    }
    Ok(())
}
