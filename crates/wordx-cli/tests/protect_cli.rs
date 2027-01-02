mod common;

use std::process::Command;

use serde_json::Value;
use wordx_pkg::{DocxPackage, NewDocOptions, SaveOptions, create_new_docx, sha256_file_hex};

fn wordx_bin() -> &'static str {
    env!("CARGO_BIN_EXE_wordx")
}

#[test]
fn cli_protect_get_set_clear_modes_password_force_dry_run_if_match_and_validate() {
    let tmp = common::TempDirGuard::create_unique("protect_cli_e2e");
    let doc = tmp.join("draft.docx");
    create_new_docx(&doc, &NewDocOptions::default()).expect("create minimal docx");

    // 1. Remove word/settings.xml explicitly to test creating & registering it from scratch
    let mut pkg_no_settings = DocxPackage::open(&doc).expect("open docx");
    pkg_no_settings.remove_part("word/settings.xml");
    pkg_no_settings
        .save_atomic(&doc, SaveOptions::default())
        .expect("save without settings");

    // 2. Initial `wordx protect get --json`
    let get_out = Command::new(wordx_bin())
        .args(["protect", "get", doc.to_str().unwrap(), "--json"])
        .output()
        .expect("run protect get");
    assert!(
        get_out.status.success(),
        "{:?}",
        String::from_utf8_lossy(&get_out.stderr)
    );
    let get_json: Value = serde_json::from_slice(&get_out.stdout).expect("parse get json");
    assert_eq!(get_json["protected"], false);
    assert_eq!(get_json["mode"], "none");
    assert_eq!(get_json["enforced"], false);
    assert_eq!(get_json["formatting"], false);
    assert_eq!(get_json["password_protected"], false);

    // 3. Test all 4 modes + password + formatting + CT_SETTINGS_ORDER + trackRevisions
    let secret = "Manuscript-Lock-2027!";
    let wrong_secret = "Wrong-Lock-0000!";
    for (cli_mode, ooxml_mode) in [
        ("read-only", "readOnly"),
        ("comments", "comments"),
        ("forms", "forms"),
        ("tracked-changes", "trackedChanges"),
    ] {
        let out_file = tmp.join(format!("out_{cli_mode}.docx"));
        let mut args = vec![
            "protect",
            "set",
            doc.to_str().unwrap(),
            "--mode",
            cli_mode,
            "-o",
            out_file.to_str().unwrap(),
            "--json",
        ];
        if cli_mode == "tracked-changes" {
            args.extend(["--password", secret, "--formatting"]);
        }
        let set_out = Command::new(wordx_bin())
            .args(&args)
            .output()
            .expect("run protect set");
        assert!(
            set_out.status.success(),
            "mode {cli_mode} failed: {}",
            String::from_utf8_lossy(&set_out.stderr)
        );
        let stdout_s = String::from_utf8_lossy(&set_out.stdout);
        let stderr_s = String::from_utf8_lossy(&set_out.stderr);
        assert!(!stdout_s.contains(secret), "password leaked in stdout");
        assert!(!stderr_s.contains(secret), "password leaked in stderr");

        let set_json: Value = serde_json::from_str(&stdout_s).expect("parse set json");
        assert_eq!(set_json["protected"], true);
        assert_eq!(set_json["mode"], ooxml_mode);
        assert_eq!(set_json["enforced"], true);
        assert_eq!(set_json["formatting"], cli_mode == "tracked-changes");
        assert_eq!(
            set_json["password_protected"],
            cli_mode == "tracked-changes"
        );
        assert_eq!(
            set_json["track_revisions_enabled"],
            cli_mode == "tracked-changes"
        );

        // Validate resulting package with `wordx validate`
        let val_out = Command::new(wordx_bin())
            .args(["validate", out_file.to_str().unwrap(), "--json"])
            .output()
            .expect("run validate");
        assert!(
            val_out.status.success(),
            "validate failed for {cli_mode}: {}",
            String::from_utf8_lossy(&val_out.stderr)
        );

        // Verify word/settings.xml was registered in [Content_Types].xml and document.xml.rels
        let saved = DocxPackage::open(&out_file).expect("reopen protected docx");
        let ct = saved.read_part_string("[Content_Types].xml").unwrap();
        assert!(ct.contains("/word/settings.xml"));
        let rels = saved
            .read_part_string("word/_rels/document.xml.rels")
            .unwrap();
        assert!(rels.contains("settings.xml"));
        let settings = saved.read_part_string("word/settings.xml").unwrap();
        assert!(settings.contains(&format!(r#"w:edit="{ooxml_mode}""#)));
        if cli_mode == "tracked-changes" {
            assert!(
                settings.find("<w:trackRevisions/>").unwrap()
                    < settings.find("<w:documentProtection ").unwrap()
            );
            assert!(settings.contains(r#"w:cryptAlgorithmSid="14""#));
            assert!(settings.contains(r#"w:cryptSpinCount="100000""#));
        }
    }

    // 4. Guard overwriting an existing password-protected document:
    //    missing current password -> fails; wrong current password -> fails (never echoed);
    //    matching --current-password -> succeeds; --force -> succeeds.
    let locked = tmp.join("out_tracked-changes.docx");
    let overwrite_no_pw = Command::new(wordx_bin())
        .args([
            "protect",
            "set",
            locked.to_str().unwrap(),
            "--mode",
            "comments",
            "--json",
        ])
        .output()
        .expect("run set overwrite without current password");
    assert!(!overwrite_no_pw.status.success());

    let overwrite_wrong_pw = Command::new(wordx_bin())
        .args([
            "protect",
            "set",
            locked.to_str().unwrap(),
            "--mode",
            "comments",
            "--current-password",
            wrong_secret,
            "--json",
        ])
        .output()
        .expect("run set overwrite wrong current password");
    assert!(!overwrite_wrong_pw.status.success());
    assert!(!String::from_utf8_lossy(&overwrite_wrong_pw.stderr).contains(wrong_secret));
    assert!(!String::from_utf8_lossy(&overwrite_wrong_pw.stdout).contains(wrong_secret));

    let rotated_secret = "Rotated-Lock-2027!";
    let rotated_out = tmp.join("rotated.docx");
    let overwrite_with_pw = Command::new(wordx_bin())
        .args([
            "protect",
            "set",
            locked.to_str().unwrap(),
            "--mode",
            "comments",
            "--current-password",
            secret,
            "--password",
            rotated_secret,
            "-o",
            rotated_out.to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("run set overwrite with matching current password");
    assert!(
        overwrite_with_pw.status.success(),
        "{}",
        String::from_utf8_lossy(&overwrite_with_pw.stderr)
    );
    let ow_json: Value =
        serde_json::from_slice(&overwrite_with_pw.stdout).expect("parse overwrite json");
    assert_eq!(ow_json["mode"], "comments");
    assert_eq!(ow_json["current_password_verified"], true);
    assert_eq!(ow_json["force_bypassed"], false);
    assert_eq!(ow_json["password_protected"], true);

    let overwrite_with_force = Command::new(wordx_bin())
        .args([
            "protect",
            "set",
            rotated_out.to_str().unwrap(),
            "--mode",
            "read-only",
            "--force",
            "--json",
        ])
        .output()
        .expect("run set overwrite with force");
    assert!(
        overwrite_with_force.status.success(),
        "{}",
        String::from_utf8_lossy(&overwrite_with_force.stderr)
    );
    let ow_force_json: Value =
        serde_json::from_slice(&overwrite_with_force.stdout).expect("parse force overwrite json");
    assert_eq!(ow_force_json["mode"], "readOnly");
    assert_eq!(ow_force_json["current_password_verified"], false);
    assert_eq!(ow_force_json["force_bypassed"], true);
    assert_eq!(ow_force_json["password_protected"], false);

    // 5. Password verification on clear: missing -> fails; wrong -> fails (never echoed); matching -> ok
    let clear_no_pw = Command::new(wordx_bin())
        .args(["protect", "clear", locked.to_str().unwrap(), "--json"])
        .output()
        .expect("run clear without pw");
    assert!(!clear_no_pw.status.success());

    let clear_wrong = Command::new(wordx_bin())
        .args([
            "protect",
            "clear",
            locked.to_str().unwrap(),
            "--password",
            wrong_secret,
            "--json",
        ])
        .output()
        .expect("run clear wrong pw");
    assert!(!clear_wrong.status.success());
    assert!(!String::from_utf8_lossy(&clear_wrong.stderr).contains(wrong_secret));
    assert!(!String::from_utf8_lossy(&clear_wrong.stdout).contains(wrong_secret));

    // Dry-run with matching password does not modify file on disk
    let clear_dry = Command::new(wordx_bin())
        .args([
            "protect",
            "clear",
            locked.to_str().unwrap(),
            "--password",
            secret,
            "--dry-run",
            "--json",
        ])
        .output()
        .expect("run clear dry-run");
    assert!(clear_dry.status.success());
    let dry_json: Value = serde_json::from_slice(&clear_dry.stdout).expect("parse dry json");
    assert_eq!(dry_json["dry_run"], true);
    assert_eq!(dry_json["password_verified"], true);
    assert_eq!(dry_json["cleared"], true);

    // Still protected on disk after dry-run
    let still_locked = DocxPackage::open(&locked).unwrap();
    assert!(
        wordx_span::parse_document_protection(
            still_locked
                .read_part_string("word/settings.xml")
                .ok()
                .as_deref()
        )
        .protected
    );

    // --if-match mismatch fails; matching --if-match + --force clears cleanly
    let bad_if_match = Command::new(wordx_bin())
        .args([
            "protect",
            "clear",
            locked.to_str().unwrap(),
            "--force",
            "--if-match",
            "0000000000000000000000000000000000000000000000000000000000000000",
            "--json",
        ])
        .output()
        .expect("run bad if-match");
    assert!(!bad_if_match.status.success());

    let sha = sha256_file_hex(&locked).unwrap();
    let forced_out = Command::new(wordx_bin())
        .args([
            "protect",
            "clear",
            locked.to_str().unwrap(),
            "--force",
            "--if-match",
            &sha,
            "--json",
        ])
        .output()
        .expect("run force clear");
    assert!(
        forced_out.status.success(),
        "{}",
        String::from_utf8_lossy(&forced_out.stderr)
    );
    let forced_json: Value = serde_json::from_slice(&forced_out.stdout).expect("parse force json");
    assert_eq!(forced_json["cleared"], true);
    assert_eq!(forced_json["force_bypassed"], true);
    assert_eq!(forced_json["password_verified"], false);

    // Final get confirms unprotected (also exercises global --json before the subcommand)
    let final_get = Command::new(wordx_bin())
        .args(["--json", "protect", "get", locked.to_str().unwrap()])
        .output()
        .expect("run final get");
    assert!(final_get.status.success());
    let final_json: Value = serde_json::from_slice(&final_get.stdout).expect("parse final json");
    assert_eq!(final_json["protected"], false);
    assert_eq!(final_json["mode"], "none");
}
