use std::collections::HashMap;
use std::ffi::OsStr;
use std::fmt::Write as _;

use clap::Command;

/// A workflow section shown in top-level `wordx --help`.
pub(crate) struct HelpGroup {
    pub(crate) heading: &'static str,
    pub(crate) commands: &'static [&'static str],
}

/// Authoritative grouping for every top-level `Commands` variant.
pub(crate) const HELP_GROUPS: &[HelpGroup] = &[
    HelpGroup {
        heading: "Reading & Inspection",
        commands: &[
            "inspect", "outline", "read", "search", "stats", "locate", "diff",
        ],
    },
    HelpGroup {
        heading: "Editing & Review",
        commands: &["edit", "batch", "review", "comments", "undo", "template"],
    },
    HelpGroup {
        heading: "Academic Citations, Math & Cross-References",
        commands: &[
            "cite",
            "math",
            "figure",
            "xref",
            "eq",
            "footnote",
            "sync",
            "sync-fields",
            "sync-frontmatter",
        ],
    },
    HelpGroup {
        heading: "Formatting & Layout",
        commands: &["format", "style", "list", "header", "footer", "link"],
    },
    HelpGroup {
        heading: "Tables, Charts & Embedded Elements",
        commands: &["table", "chart", "textbox", "sdt", "bookmark"],
    },
    HelpGroup {
        heading: "Validation, Hygiene & Publishing",
        commands: &[
            "validate",
            "lint",
            "check-dir",
            "sanitize",
            "meta",
            "protect",
            "export",
        ],
    },
    HelpGroup {
        heading: "Document Files & Utilities",
        commands: &[
            "new",
            "merge",
            "split",
            "doctor",
            "completions",
            "mcp",
            "setup",
        ],
    },
];

/// Render top-level `wordx --help` with commands organized by workflow group.
pub(crate) fn render_grouped_root_help(cmd: &Command) -> String {
    let mut out = String::new();

    if let Some(about) = cmd.get_about() {
        let _ = writeln!(out, "{about}\n");
    }

    let _ = writeln!(out, "Usage: {} [OPTIONS] <COMMAND>", cmd.get_name());

    let about_by_name: HashMap<&str, String> = cmd
        .get_subcommands()
        .map(|sub| {
            let desc = sub.get_about().map(ToString::to_string).unwrap_or_default();
            (sub.get_name(), desc)
        })
        .collect();

    for group in HELP_GROUPS {
        let _ = writeln!(out, "\n{}:", group.heading);
        for &name in group.commands {
            let desc = about_by_name.get(name).map(String::as_str).unwrap_or("");
            let _ = writeln!(out, "  {name:<18}{desc}");
        }
    }

    let _ = writeln!(out, "\nOptions:");
    let _ = writeln!(
        out,
        "      --diff           Print diff preview before committing or during --dry-run"
    );
    let _ = writeln!(
        out,
        "      --no-backup      Skip creating or updating the rolling session backup"
    );
    let _ = writeln!(
        out,
        "      --ignore-config  Ignore user config.toml and use built-in defaults"
    );
    let _ = writeln!(
        out,
        "      --json           Emit machine-readable JSON output"
    );
    let _ = writeln!(out, "  -h, --help           Print help");
    let _ = writeln!(out, "  -V, --version        Print version");
    if let Some(after_help) = cmd.get_after_help() {
        let _ = writeln!(out, "\n{after_help}");
    }
    let _ = writeln!(
        out,
        "\nRun `{} <COMMAND> --help` for options and technical OOXML details.",
        cmd.get_name()
    );

    out
}

/// Attach the grouped root help text to the top-level `Command` without altering subcommands.
pub(crate) fn command_with_grouped_help(cmd: Command) -> Command {
    let rendered = render_grouped_root_help(&cmd);
    cmd.override_help(rendered)
}

/// Returns `true` when raw CLI arguments (excluding `argv[0]`) will display
/// top-level help (e.g. `wordx`, `wordx -h`, `wordx --help`, `wordx help`),
/// allowing normal invocations to skip rendering grouped root help.
pub(crate) fn requests_root_help<I, S>(args: I) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut iter = args.into_iter().filter(|arg| {
        !matches!(
            arg.as_ref().to_str(),
            Some("--diff" | "--no-backup" | "--ignore-config" | "--json")
        )
    });
    match iter.next() {
        None => true,
        Some(first) => match first.as_ref().to_str() {
            Some("-h" | "--help") => true,
            Some("help") => iter.next().is_none(),
            _ => false,
        },
    }
}

/// Build the root `Command`, lazily attaching grouped root help only when
/// top-level help is actually requested.
pub(crate) fn command_for_args<I, S>(cmd: Command, args: I) -> Command
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    if requests_root_help(args) {
        command_with_grouped_help(cmd)
    } else {
        cmd
    }
}

#[cfg(test)]
mod tests {
    use super::requests_root_help;

    #[test]
    fn requests_root_help_matches_only_top_level_help_invocations() {
        assert!(requests_root_help::<[&str; 0], _>([]));
        assert!(requests_root_help(["-h"]));
        assert!(requests_root_help(["--help"]));
        assert!(requests_root_help(["help"]));
        assert!(requests_root_help(["--diff", "--help"]));
        assert!(requests_root_help(["--no-backup", "-h"]));
        assert!(requests_root_help(["--ignore-config", "help"]));
        assert!(requests_root_help(["--ignore-config"]));
        assert!(requests_root_help(["--json", "--help"]));
        assert!(requests_root_help(["--json", "help"]));
        assert!(requests_root_help(["--json"]));

        assert!(!requests_root_help(["read", "paper.docx"]));
        assert!(!requests_root_help(["sync", "--help"]));
        assert!(!requests_root_help(["help", "sync"]));
        assert!(!requests_root_help(["help", "table", "widths"]));
        assert!(!requests_root_help(["--version"]));
        assert!(!requests_root_help(["-V"]));
        assert!(!requests_root_help(["--unknown-flag"]));
    }
}
