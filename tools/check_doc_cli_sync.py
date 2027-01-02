#!/usr/bin/env python3
"""Verify documented `wordx` CLI commands in onboarding docs against the compiled `wordx` binary."""

from __future__ import annotations

import sys

sys.dont_write_bytecode = True

import argparse
import pathlib
import re
import shlex
import subprocess
import xml.etree.ElementTree as ET
from dataclasses import dataclass

DEFAULT_DOC_TARGETS = (
    "README.md",
    "npm/wordx/README.md",
    "docs/app.js",
    "docs/assets/wordx-readme-hero.svg",
)

FENCE_START_RE = re.compile(r"^```(?P<lang>[A-Za-z0-9_-]*)\s*$")
SHELL_FENCE_LANGS = {"bash", "sh", "shell", "zsh", "console"}

OPTION_LINE_RE = re.compile(
    r"^\s{2,}(?:(?P<short>-[A-Za-z0-9]),\s*)?(?P<long>--[A-Za-z0-9][A-Za-z0-9-]*)?(?P<rest>.*)$"
)
SUBCMD_LINE_RE = re.compile(r"^\s{2}([a-z][a-z0-9-]*)(?:\s|$)")

JS_ARRAY_BLOCK_RE = re.compile(r"code:\s*\[\s*(.*?)\s*\]\.join\(['\"]\\n['\"]\)", re.DOTALL)
JS_CMD_FIELD_RE = re.compile(r"\bcmd:\s*'((?:\\.|[^'\\])*)'")
JS_SINGLE_QUOTED_STR_RE = re.compile(r"'((?:\\.|[^'\\])*)'")


@dataclass(frozen=True)
class DocumentedCommand:
    source: str
    line: int
    raw: str


@dataclass(frozen=True)
class HelpSpec:
    subcommands: frozenset[str]
    long_flags: dict[str, bool]
    short_flags: dict[str, bool]


def _unescape_js_single_quoted(raw: str) -> str:
    out: list[str] = []
    i = 0
    n = len(raw)
    while i < n:
        ch = raw[i]
        if ch == "\\" and i + 1 < n:
            nxt = raw[i + 1]
            if nxt == "n":
                out.append("\n")
            elif nxt == "t":
                out.append("\t")
            elif nxt == "r":
                out.append("\r")
            elif nxt in ("'", '"', "\\"):
                out.append(nxt)
            else:
                out.append("\\" + nxt)
            i += 2
        else:
            out.append(ch)
            i += 1
    return "".join(out)


def _extract_shell_commands_from_lines(
    source: str,
    lines: list[tuple[int, str]],
) -> list[DocumentedCommand]:
    commands: list[DocumentedCommand] = []
    i = 0
    n = len(lines)
    while i < n:
        lineno, text = lines[i]
        stripped = text.strip()
        if not stripped or stripped.startswith("#"):
            i += 1
            continue

        start_line = lineno
        parts = [stripped]
        while parts[-1].endswith("\\") and i + 1 < n:
            parts[-1] = parts[-1][:-1].rstrip()
            i += 1
            parts.append(lines[i][1].strip())
        i += 1

        joined = " ".join(p for p in parts if p)
        if joined.startswith("$ "):
            joined = joined[2:].strip()
        if joined.startswith("npx wordx "):
            joined = joined[4:].strip()
        if joined == "wordx" or joined.startswith("wordx "):
            commands.append(DocumentedCommand(source=source, line=start_line, raw=joined))
    return commands


def extract_markdown_commands(path: pathlib.Path, source_label: str) -> list[DocumentedCommand]:
    """Extract `wordx` commands from shell fenced code blocks in a Markdown file."""
    commands: list[DocumentedCommand] = []
    in_shell_fence = False
    block_lines: list[tuple[int, str]] = []

    for lineno, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
        fence = FENCE_START_RE.match(line.strip())
        if fence:
            if not in_shell_fence:
                if fence.group("lang").lower() in SHELL_FENCE_LANGS:
                    in_shell_fence = True
                    block_lines = []
            else:
                in_shell_fence = False
                commands.extend(_extract_shell_commands_from_lines(source_label, block_lines))
                block_lines = []
            continue
        if in_shell_fence:
            block_lines.append((lineno, line))

    return commands


def extract_docs_js_commands(path: pathlib.Path, source_label: str) -> list[DocumentedCommand]:
    """Extract `wordx` commands from `CODE_SNIPPETS` and `STAGE_DATA` in `docs/app.js`."""
    text = path.read_text(encoding="utf-8")
    commands: list[DocumentedCommand] = []

    for match in JS_ARRAY_BLOCK_RE.finditer(text):
        block_start_line = text.count("\n", 0, match.start()) + 1
        block_body = match.group(1)
        lines: list[tuple[int, str]] = []
        for str_match in JS_SINGLE_QUOTED_STR_RE.finditer(block_body):
            rel_line = block_body.count("\n", 0, str_match.start())
            decoded = _unescape_js_single_quoted(str_match.group(1))
            lines.append((block_start_line + rel_line, decoded))
        commands.extend(_extract_shell_commands_from_lines(source_label, lines))

    for match in JS_CMD_FIELD_RE.finditer(text):
        start_line = text.count("\n", 0, match.start()) + 1
        decoded = _unescape_js_single_quoted(match.group(1))
        lines = [(start_line + idx, part) for idx, part in enumerate(decoded.splitlines())]
        commands.extend(_extract_shell_commands_from_lines(source_label, lines))

    return commands


def extract_svg_commands(path: pathlib.Path, source_label: str) -> list[DocumentedCommand]:
    """Extract `$ wordx ...` commands from `<text>` elements in an SVG file."""
    tree = ET.parse(path)
    root = tree.getroot()
    text_items: list[tuple[int, str]] = []
    idx = 0
    for elem in root.iter():
        if elem.tag.endswith("}text") or elem.tag == "text":
            idx += 1
            content = "".join(elem.itertext()).strip()
            if content:
                text_items.append((idx, content))

    commands: list[DocumentedCommand] = []
    i = 0
    n = len(text_items)
    while i < n:
        elem_idx, content = text_items[i]
        if content.startswith("$ wordx "):
            parts = [content[2:].strip()]
            while parts[-1].endswith("\\") and i + 1 < n:
                parts[-1] = parts[-1][:-1].rstrip()
                i += 1
                parts.append(text_items[i][1].strip())
            joined = " ".join(p for p in parts if p)
            commands.append(DocumentedCommand(source=source_label, line=elem_idx, raw=joined))
        i += 1
    return commands


def extract_commands_for_file(path: pathlib.Path, source_label: str) -> list[DocumentedCommand]:
    suffix = path.suffix.lower()
    if suffix == ".md":
        return extract_markdown_commands(path, source_label)
    if suffix == ".js":
        return extract_docs_js_commands(path, source_label)
    if suffix == ".svg":
        return extract_svg_commands(path, source_label)
    raise ValueError(f"Unsupported documentation file type: {path}")


def parse_clap_help(help_text: str) -> HelpSpec:
    """Parse subcommands and option flags from `clap --help` output."""
    subcommands: set[str] = set()
    long_flags: dict[str, bool] = {}
    short_flags: dict[str, bool] = {}

    section = ""
    seen_usage = False
    seen_options = False
    for line in help_text.splitlines():
        stripped = line.strip()
        if stripped.startswith("Usage:"):
            section = "Usage"
            seen_usage = True
            continue
        if stripped in ("Commands:", "Options:", "Arguments:"):
            section = stripped[:-1]
            if section == "Options":
                seen_options = True
            continue
        if not stripped:
            continue
        if not line.startswith(" "):
            if seen_usage and not seen_options and stripped.endswith(":"):
                section = "Commands"
            else:
                section = ""
            continue

        if section == "Commands":
            m = SUBCMD_LINE_RE.match(line)
            if m:
                name = m.group(1)
                if name != "help":
                    subcommands.add(name)
        elif section == "Options":
            m = OPTION_LINE_RE.match(line)
            if not m:
                continue
            short = m.group("short")
            long_flag = m.group("long")
            if not short and not long_flag:
                continue
            rest = m.group("rest") or ""
            # clap prints `<VALUE>` immediately after the option name when it takes an argument.
            takes_value = bool(re.match(r"^\s*(?:\[)?<[^>]+>", rest))
            if short:
                short_flags[short] = takes_value
            if long_flag:
                long_flags[long_flag] = takes_value

    return HelpSpec(
        subcommands=frozenset(subcommands),
        long_flags=long_flags,
        short_flags=short_flags,
    )


class HelpCache:
    """Lazily queries and caches `wordx [subcommand...] --help` specs."""

    def __init__(self, wordx_bin: pathlib.Path) -> None:
        self.wordx_bin = wordx_bin
        self._cache: dict[tuple[str, ...], HelpSpec] = {}

    def get(self, subcommand_path: tuple[str, ...]) -> HelpSpec:
        if subcommand_path not in self._cache:
            proc = subprocess.run(
                [str(self.wordx_bin), *subcommand_path, "--help"],
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                check=False,
            )
            if proc.returncode != 0:
                raise RuntimeError(
                    f"Failed to query help for `wordx {' '.join(subcommand_path)} --help`: "
                    f"{proc.stderr.strip() or proc.stdout.strip()}"
                )
            self._cache[subcommand_path] = parse_clap_help(proc.stdout)
        return self._cache[subcommand_path]


def validate_command(cmd: DocumentedCommand, cache: HelpCache) -> list[str]:
    """Validate a single documented `wordx` command against compiled CLI help specs."""
    try:
        tokens = shlex.split(cmd.raw)
    except ValueError as exc:
        return [f"{cmd.source}:{cmd.line}: shell parse error ({exc}) in `{cmd.raw}`"]

    if not tokens or tokens[0] != "wordx":
        return [f"{cmd.source}:{cmd.line}: expected command starting with `wordx`: `{cmd.raw}`"]

    args = tokens[1:]
    root_spec = cache.get(())
    errors: list[str] = []

    idx = 0
    skip_next = False
    while idx < len(args):
        tok = args[idx]
        if skip_next:
            skip_next = False
            idx += 1
            continue
        if not tok.startswith("-"):
            break
        if tok in ("-h", "--help", "-V", "--version"):
            return []
        if tok.startswith("--"):
            flag_name, has_eq = (tok.split("=", 1)[0], "=" in tok)
            if flag_name not in root_spec.long_flags:
                errors.append(
                    f"{cmd.source}:{cmd.line}: unknown global flag `{flag_name}` in `{cmd.raw}`"
                )
                return errors
            if not has_eq and root_spec.long_flags[flag_name]:
                skip_next = True
        else:
            short = tok[:2]
            if short not in root_spec.short_flags:
                errors.append(
                    f"{cmd.source}:{cmd.line}: unknown global flag `{short}` in `{cmd.raw}`"
                )
                return errors
            if len(tok) == 2 and root_spec.short_flags[short]:
                skip_next = True
        idx += 1

    subcommand_path: list[str] = []
    current_spec = root_spec
    while idx < len(args) and not args[idx].startswith("-"):
        candidate = args[idx]
        if candidate in current_spec.subcommands:
            subcommand_path.append(candidate)
            current_spec = cache.get(tuple(subcommand_path))
            idx += 1
        else:
            break

    if not subcommand_path:
        bad = args[idx] if idx < len(args) else "<missing>"
        errors.append(
            f"{cmd.source}:{cmd.line}: unknown subcommand `{bad}` in `{cmd.raw}`"
        )
        return errors

    if current_spec.subcommands:
        # Subcommand group (e.g. `edit`, `cite`, `format`, `table`, `figure`, `review`)
        # requires a nested subcommand unless `--help` is passed.
        rest = args[idx:]
        if not any(t in ("-h", "--help") for t in rest):
            bad = rest[0] if rest else "<missing>"
            errors.append(
                f"{cmd.source}:{cmd.line}: unknown nested subcommand `{bad}` for "
                f"`wordx {' '.join(subcommand_path)}` in `{cmd.raw}`"
            )
            return errors

    skip_next = False
    while idx < len(args):
        tok = args[idx]
        idx += 1
        if skip_next:
            skip_next = False
            continue
        if tok == "--":
            break
        if tok.startswith("--"):
            flag_name, has_eq = (tok.split("=", 1)[0], "=" in tok)
            if flag_name not in current_spec.long_flags:
                errors.append(
                    f"{cmd.source}:{cmd.line}: unknown flag `{flag_name}` for "
                    f"`wordx {' '.join(subcommand_path)}` in `{cmd.raw}`"
                )
            elif not has_eq and current_spec.long_flags[flag_name]:
                skip_next = True
        elif tok.startswith("-") and len(tok) >= 2 and not tok[1].isdigit():
            short = tok[:2]
            if short not in current_spec.short_flags:
                errors.append(
                    f"{cmd.source}:{cmd.line}: unknown flag `{short}` for "
                    f"`wordx {' '.join(subcommand_path)}` in `{cmd.raw}`"
                )
            elif len(tok) == 2 and current_spec.short_flags[short]:
                skip_next = True

    return errors


def run_self_test(cache: HelpCache) -> None:
    """Verify that valid quick start commands pass and invalid flags fail."""
    valid_cmds = [
        DocumentedCommand("self-test", 1, "wordx validate paper.docx --json"),
        DocumentedCommand("self-test", 2, "wordx lint paper.docx --profile nature --json"),
        DocumentedCommand(
            "self-test",
            3,
            'wordx --no-backup edit replace-text paper.docx --para id:1A2B3C4D --old "a" --new "b" --track',
        ),
        DocumentedCommand(
            "self-test",
            4,
            'wordx format text paper.docx --replace-font "Arial=Times New Roman"',
        ),
    ]
    for cmd in valid_cmds:
        errs = validate_command(cmd, cache)
        assert not errs, f"Expected valid command to pass, got: {errs}"

    invalid_flag_cmd = DocumentedCommand(
        "self-test", 5, "wordx validate paper.docx --profile nature"
    )
    errs = validate_command(invalid_flag_cmd, cache)
    assert errs and any("--profile" in e for e in errs), (
        f"Expected `--profile` on `wordx validate` to fail, got: {errs}"
    )

    invalid_subcmd = DocumentedCommand("self-test", 6, "wordx does-not-exist paper.docx")
    errs = validate_command(invalid_subcmd, cache)
    assert errs and any("unknown subcommand" in e for e in errs), (
        f"Expected unknown subcommand to fail, got: {errs}"
    )
    print("DOC_CLI_SYNC_SELF_TEST_OK")


def main() -> int:
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    if hasattr(sys.stderr, "reconfigure"):
        sys.stderr.reconfigure(encoding="utf-8", errors="replace")

    parser = argparse.ArgumentParser(
        description="Verify documented wordx CLI commands against the compiled wordx binary."
    )
    parser.add_argument(
        "--wordx",
        required=True,
        type=pathlib.Path,
        help="Path to the compiled wordx executable",
    )
    parser.add_argument(
        "--repo-root",
        default=".",
        type=pathlib.Path,
        help="Repository root directory",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run built-in positive and negative validation self-tests",
    )
    parser.add_argument(
        "files",
        nargs="*",
        help="Optional list of documentation files relative to --repo-root",
    )
    args = parser.parse_args()

    wordx_bin = args.wordx.resolve()
    if not wordx_bin.is_file():
        print(f"Error: wordx binary not found at {wordx_bin}", file=sys.stderr)
        return 1

    cache = HelpCache(wordx_bin)

    if args.self_test:
        run_self_test(cache)

    repo_root = args.repo_root.resolve()
    targets = tuple(args.files) if args.files else DEFAULT_DOC_TARGETS

    all_commands: list[DocumentedCommand] = []
    for rel in targets:
        path = repo_root / rel
        if not path.is_file():
            print(f"Error: documentation file not found: {path}", file=sys.stderr)
            return 1
        all_commands.extend(extract_commands_for_file(path, rel))

    if not all_commands:
        print("Error: no `wordx` commands extracted from documentation files", file=sys.stderr)
        return 1

    errors: list[str] = []
    for cmd in all_commands:
        errors.extend(validate_command(cmd, cache))

    if errors:
        print("Documented CLI command validation failed:", file=sys.stderr)
        for err in errors:
            print(f"  - {err}", file=sys.stderr)
        return 1

    print(f"DOC_CLI_SYNC_OK files={len(targets)} commands={len(all_commands)}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
