#!/usr/bin/env python3
"""Static CI guardrails for WordX: privacy paths, workflow pinning, PR-diff hygiene, and Rust CPD."""

from __future__ import annotations

import argparse
import concurrent.futures
import os
import pathlib
import re
import subprocess
import sys
import time
import zlib
from bisect import bisect_right
from dataclasses import dataclass

sys.dont_write_bytecode = True
os.environ.setdefault("PYTHONDONTWRITEBYTECODE", "1")

USERS_PREFIX = "/" + "Users/"
VOLUMES_PREFIX = "/" + "Volumes/"
ZOTERO_DB_PATH = "crates/wordx-cite/src/zotero_db.rs"
RAMDISK_SCRIPT_PATH = "tools/with_ramdisk.sh"
VOLUMES_NON_MOCK_RE = re.compile(re.escape(VOLUMES_PREFIX) + r"(?!SSD/)")
VOLUMES_NON_RAMDISK_RE = re.compile(re.escape(VOLUMES_PREFIX) + r"(?!\$\{VOLUME_NAME\})")

PRIVACY_SCAN_ROOTS = ("crates", "docs", "npm", "tools", ".github")
UNCONDITIONAL_DEAD_CODE_RE = re.compile(r"#!?\[\s*allow\([^)]*\bdead_code\b")
ALLOW_SAFETY_CLIPPY_RE = re.compile(
    r"\ballow\([^)]*clippy::(?:"
    r"panic|panic_in_result_fn|unwrap_used|expect_used|"
    r"undocumented_unsafe_blocks|checked_conversions|"
    r"disallowed_methods|todo|unimplemented"
    r")\b"
)
RUST_MILESTONE_TEST_RE = re.compile(r"\bfn\s+test_(?:phase|audit|round)(?:[_\d]|\b)")
TRACKER_FILENAME_RE = re.compile(r"(?:issue_\d+|wave\d+|v\d{3}_)", re.IGNORECASE)
TRACKER_DECL_RE = re.compile(
    r"\b(?:fn|mod)\s+\w*(?:issue_\d+|wave\d+|v\d{3}_)",
    re.IGNORECASE,
)
TRACKER_COMMENT_RE = re.compile(
    r"\b(?:issue\s*#\d+|issue_\d+|wave\s*\d+|pr\s*#\d+)\b",
    re.IGNORECASE,
)
STATIC_ONCELOCK_RE = re.compile(
    r"\bstatic\s+(?:mut\s+)?[A-Za-z_][A-Za-z0-9_]*\s*:\s*(?:(?:std|core)::sync::)?OnceLock\s*<"
)
OVERSIZED_FILE_LINE_THRESHOLD = 3000

WORKFLOW_USES_RE = re.compile(r"^\s*(?:-\s+)?uses\s*:\s*(.+?)\s*$")
YAML_BLOCK_SCALAR_RE = re.compile(r"^(\s*)(?:-\s+)?[^#\s][^:]*:\s*[|>][+-]?\d*(?:\s+#.*)?$")
FULL_COMMIT_SHA_RE = re.compile(r"^[0-9a-f]{40}$")
DOCKER_DIGEST_RE = re.compile(r"^docker://.+@sha256:[0-9a-f]{64}$")

CPD_SKIP_DIRS = {"tests", "target"}
RUST_TOKEN_RE = re.compile(
    r"//[^\n]*"
    r"|/\*[\s\S]*?\*/"
    r"|(?:[bc]?r)(#*)\"[\s\S]*?\"\1"
    r"|(?:[bc])?\"(?:\\.|[^\"\\])*\""
    r"|b?'(?:\\(?:x[0-9a-fA-F]{2}|u\{[0-9a-fA-F_]+\}|.)|[^'\\])'"
    r"|'[A-Za-z_][A-Za-z0-9_]*"
    r"|[A-Za-z_][A-Za-z0-9_]*"
    r"|[0-9][0-9_]*(?:\.[0-9_]+)?(?:[eE][+-]?[0-9_]+)?(?:[iu](?:8|16|32|64|128|size)|f(?:32|64))?"
    r"|::|->|=>|\.\.=|\.\.|&&|\|\||<<=?|>>=?|[+\-*/%&|^!<>]=?|[()\[\]{},.;:?@#~$]"
)
ROLLING_BASE = 1_000_000_007
ROLLING_MASK = (1 << 64) - 1


def _iter_tracked_files(root: pathlib.Path, roots: tuple[str, ...]) -> list[pathlib.Path]:
    """Return tracked files under roots via git ls-files, falling back to rglob."""
    try:
        out = subprocess.check_output(
            ["git", "ls-files", "-z", "--", *roots],
            cwd=root,
            stderr=subprocess.DEVNULL,
        )
        paths = [
            root / item.decode("utf-8", errors="ignore")
            for item in out.split(b"\x00")
            if item
        ]
        return sorted(p for p in paths if p.is_file())
    except (OSError, subprocess.CalledProcessError):
        found: list[pathlib.Path] = []
        for sub in roots:
            base = root / sub
            if base.exists():
                found.extend(p for p in base.rglob("*") if p.is_file())
        return sorted(found)


def check_local_path_line(rel_path: str, lineno: int, line: str) -> str | None:
    """Return an error string if a single line leaks a local machine path."""
    if USERS_PREFIX in line:
        return f"local path leak: {rel_path}:{lineno}: {line.strip()}"
    if VOLUMES_PREFIX in line:
        if rel_path == ZOTERO_DB_PATH and not VOLUMES_NON_MOCK_RE.search(line):
            return None
        if rel_path == RAMDISK_SCRIPT_PATH and not VOLUMES_NON_RAMDISK_RE.search(line):
            return None
        return f"local path leak: {rel_path}:{lineno}: {line.strip()}"
    return None


def scan_local_paths(root: pathlib.Path) -> list[str]:
    """Fail if tracked source, doc, npm, tool, or workflow files leak local paths."""
    errors: list[str] = []
    for path in _iter_tracked_files(root, PRIVACY_SCAN_ROOTS):
        rel = path.relative_to(root).as_posix()
        text = path.read_text(encoding="utf-8", errors="ignore")
        for lineno, line in enumerate(text.splitlines(), 1):
            err = check_local_path_line(rel, lineno, line)
            if err is not None:
                errors.append(err)
    return errors


def check_domain_naming_source(rel_path: str, text: str) -> list[str]:
    """Reject tracker/process artifacts in filenames, fn/mod declarations, and comments."""
    if not (rel_path.startswith("crates/") and rel_path.endswith(".rs")):
        return []
    errors: list[str] = []
    filename = pathlib.PurePosixPath(rel_path).name
    if TRACKER_FILENAME_RE.search(filename):
        errors.append(
            f"tracker artifact in Rust filename (use domain-descriptive name): {rel_path}"
        )

    newlines = [idx for idx, ch in enumerate(text) if ch == "\n"]
    code_chars = list(text)
    for match in RUST_TOKEN_RE.finditer(text):
        lexeme = match.group(0)
        if not lexeme.startswith(("//", "/*")):
            continue
        start, end = match.span()
        for pos in range(start, end):
            if code_chars[pos] != "\n":
                code_chars[pos] = " "
        base_line = bisect_right(newlines, start) + 1
        for offset, cmt_line in enumerate(lexeme.splitlines()):
            if TRACKER_COMMENT_RE.search(cmt_line):
                errors.append(
                    f"tracker artifact in comment (describe domain behavior instead): "
                    f"{rel_path}:{base_line + offset}: {cmt_line.strip()}"
                )

    code_only = "".join(code_chars)
    for lineno, line in enumerate(code_only.splitlines(), 1):
        if TRACKER_DECL_RE.search(line):
            errors.append(
                f"tracker artifact in fn/mod name (use domain-descriptive name): "
                f"{rel_path}:{lineno}: {line.strip()}"
            )
    return errors


def scan_domain_naming(root: pathlib.Path) -> list[str]:
    """Scan all tracked .rs files under crates/ for tracker/process naming artifacts."""
    errors: list[str] = []
    for path in _iter_tracked_files(root, ("crates",)):
        if path.suffix != ".rs":
            continue
        rel = path.relative_to(root).as_posix()
        text = path.read_text(encoding="utf-8", errors="ignore")
        errors.extend(check_domain_naming_source(rel, text))
    return errors


def check_static_oncelock_source(rel_path: str, text: str) -> list[str]:
    """Reject static OnceLock declarations under crates/*/src/ in favor of std::sync::LazyLock."""
    parts = pathlib.PurePosixPath(rel_path).parts
    if not (len(parts) >= 4 and parts[0] == "crates" and parts[2] == "src" and rel_path.endswith(".rs")):
        return []
    newlines = [idx for idx, ch in enumerate(text) if ch == "\n"]
    code_chars = list(text)
    for match in RUST_TOKEN_RE.finditer(text):
        lexeme = match.group(0)
        if lexeme.startswith(
            ("//", "/*", '"', 'b"', 'c"', 'r"', "r#", 'br"', "br#", 'cr"', "cr#")
        ):
            start, end = match.span()
            for pos in range(start, end):
                if code_chars[pos] != "\n":
                    code_chars[pos] = " "
    code_only = "".join(code_chars)
    raw_lines = text.splitlines()
    errors: list[str] = []
    for match in STATIC_ONCELOCK_RE.finditer(code_only):
        lineno = bisect_right(newlines, match.start()) + 1
        snippet = raw_lines[lineno - 1].strip() if lineno - 1 < len(raw_lines) else ""
        errors.append(
            f"static OnceLock declaration (use std::sync::LazyLock instead): "
            f"{rel_path}:{lineno}: {snippet}"
        )
    return errors


def scan_static_oncelock(root: pathlib.Path) -> list[str]:
    """Scan all tracked .rs files under crates/*/src/ for static OnceLock declarations."""
    errors: list[str] = []
    for path in _iter_tracked_files(root, ("crates",)):
        if path.suffix != ".rs":
            continue
        rel = path.relative_to(root).as_posix()
        parts = pathlib.PurePosixPath(rel).parts
        if not (len(parts) >= 4 and parts[0] == "crates" and parts[2] == "src"):
            continue
        text = path.read_text(encoding="utf-8", errors="ignore")
        errors.extend(check_static_oncelock_source(rel, text))
    return errors


def _extract_yaml_scalar_value(raw_value: str) -> str:
    """Extract the unquoted scalar value from a YAML `uses:` RHS, stripping trailing comments."""
    val = raw_value.strip()
    if not val:
        return ""
    if val[0] in ("'", '"'):
        quote = val[0]
        end_idx = val.find(quote, 1)
        if end_idx != -1:
            return val[1:end_idx].strip()
    comment_idx = val.find(" #")
    if comment_idx != -1:
        val = val[:comment_idx]
    elif val.startswith("#"):
        return ""
    return val.strip()


def check_workflow_action_pinning_source(rel_path: str, text: str) -> list[str]:
    """Fail if any third-party `uses:` entry in a workflow does not pin to a 40-char lowercase SHA."""
    errors: list[str] = []
    block_indent: int | None = None

    for lineno, line in enumerate(text.splitlines(), 1):
        stripped = line.strip()
        if not stripped:
            continue
        indent = len(line) - len(line.lstrip(" "))
        if block_indent is not None:
            if indent > block_indent:
                continue
            block_indent = None

        if stripped.startswith("#"):
            continue

        block_match = YAML_BLOCK_SCALAR_RE.match(line)
        if block_match:
            block_indent = len(block_match.group(1))
            continue

        uses_match = WORKFLOW_USES_RE.match(line)
        if not uses_match:
            continue

        target = _extract_yaml_scalar_value(uses_match.group(1))
        if not target:
            continue
        if target.startswith("./"):
            continue
        if target.startswith("docker://"):
            if DOCKER_DIGEST_RE.match(target):
                continue
            errors.append(
                f"unpinned Docker action reference (pin to @sha256:<64-char-digest>): "
                f"{rel_path}:{lineno}: {stripped}"
            )
            continue

        if "@" not in target:
            errors.append(
                f"unpinned GitHub Actions reference (missing 40-char lowercase commit SHA): "
                f"{rel_path}:{lineno}: {stripped}"
            )
            continue

        _, ref = target.rsplit("@", 1)
        if not FULL_COMMIT_SHA_RE.match(ref):
            errors.append(
                f"unpinned GitHub Actions reference (pin to 40-char lowercase commit SHA): "
                f"{rel_path}:{lineno}: {stripped}"
            )
    return errors


def scan_workflow_action_pinning(root: pathlib.Path) -> list[str]:
    """Scan tracked workflow files under .github/workflows/ for unpinned third-party actions."""
    errors: list[str] = []
    for path in _iter_tracked_files(root, (".github/workflows",)):
        if path.suffix not in {".yml", ".yaml"}:
            continue
        rel = path.relative_to(root).as_posix()
        text = path.read_text(encoding="utf-8", errors="ignore")
        errors.extend(check_workflow_action_pinning_source(rel, text))
    return errors


def check_diff_added_line(path_str: str, lineno: str, line: str) -> list[str]:
    """Validate one newly added PR-diff line against path, dead_code, and test-name rules."""
    errors: list[str] = []
    top_dir = path_str.split("/", 1)[0]
    if top_dir in PRIVACY_SCAN_ROOTS:
        path_err = check_local_path_line(path_str, int(lineno), line)
        if path_err is not None:
            errors.append(path_err)

    if path_str.startswith("crates/") and path_str.endswith(".rs"):
        code = line.split("//", 1)[0]
        if UNCONDITIONAL_DEAD_CODE_RE.search(code):
            errors.append(
                f"new unconditional #[allow(dead_code)] in PR diff: {path_str}:{lineno}: {line.strip()}"
            )
        if ALLOW_SAFETY_CLIPPY_RE.search(code):
            errors.append(
                f"new bare #[allow(clippy::...)] safety suppression in PR diff "
                f"(fix the site or use #[expect(clippy::..., reason = \"...\")]): "
                f"{path_str}:{lineno}: {line.strip()}"
            )
        if RUST_MILESTONE_TEST_RE.search(code):
            errors.append(
                f"milestone test name in PR diff: {path_str}:{lineno}: {line.strip()}"
            )
    return errors


def scan_diff_text(diff: str) -> list[str]:
    """Scan added lines in a unified=0 git diff for guardrail regressions."""
    errors: list[str] = []
    current_file: str | None = None
    line_num = 0
    hunk_re = re.compile(r"^@@ -\d+(?:,\d+)? \+(\d+)(?:,\d+)? @@")
    for raw in diff.splitlines():
        if raw.startswith("+++ b/"):
            current_file = raw[6:]
            continue
        if raw.startswith("+++ "):
            current_file = None
            continue
        m = hunk_re.match(raw)
        if m:
            line_num = int(m.group(1))
            continue
        if raw.startswith("+") and current_file is not None:
            added = raw[1:]
            errors.extend(check_diff_added_line(current_file, str(line_num), added))
            line_num += 1
    return errors


def scan_pr_diff(root: pathlib.Path, base_ref: str) -> list[str]:
    """Scan added lines in git diff <base_ref>...HEAD for guardrail regressions."""
    diff = subprocess.check_output(
        ["git", "diff", "--unified=0", "--no-color", f"{base_ref}...HEAD"],
        cwd=root,
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    return scan_diff_text(diff)


def scan_staged_diff(root: pathlib.Path) -> list[str]:
    """Scan added lines in git diff --cached for guardrail regressions."""
    diff = subprocess.check_output(
        ["git", "diff", "--cached", "--unified=0", "--no-color"],
        cwd=root,
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    return scan_diff_text(diff)


def check_oversized_file_growth(
    rel_path: str,
    base_lines: int,
    current_lines: int,
    threshold: int = OVERSIZED_FILE_LINE_THRESHOLD,
) -> str | None:
    """Return a non-blocking advisory when a PR grows a file past the LOC threshold."""
    if current_lines > threshold and current_lines > base_lines:
        return (
            f"oversized file grew beyond {threshold} lines: "
            f"{rel_path} ({base_lines} -> {current_lines} lines)"
        )
    return None


def collect_oversized_file_advisories(
    root: pathlib.Path,
    base_ref: str,
    threshold: int = OVERSIZED_FILE_LINE_THRESHOLD,
) -> list[str]:
    """Check modified Rust files under crates/ in PR diff for >threshold growth."""
    diff = subprocess.run(
        ["git", "diff", "--name-only", f"{base_ref}...HEAD"],
        cwd=root,
        text=True,
        capture_output=True,
        check=False,
    )
    if diff.returncode != 0:
        return []
    advisories: list[str] = []
    for raw in diff.stdout.splitlines():
        rel = raw.strip()
        if not (rel.startswith("crates/") and rel.endswith(".rs")):
            continue
        cur_path = root / rel
        if not cur_path.is_file():
            continue
        current_lines = len(cur_path.read_text(encoding="utf-8", errors="ignore").splitlines())
        base_proc = subprocess.run(
            ["git", "show", f"{base_ref}:{rel}"],
            cwd=root,
            text=True,
            capture_output=True,
            check=False,
        )
        base_lines = len(base_proc.stdout.splitlines()) if base_proc.returncode == 0 else 0
        adv = check_oversized_file_growth(
            rel, base_lines, current_lines, threshold=threshold
        )
        if adv is not None:
            advisories.append(adv)
    return advisories


@dataclass(frozen=True)
class TokenizedFile:
    """Production token stream and rolling-window digests for one Rust source file."""

    rel_path: str
    lang: str
    line_count: int
    tokens: tuple[str, ...]
    lines: tuple[int, ...]
    window_hashes: tuple[int, ...]


@dataclass(frozen=True)
class CloneMatch:
    """One verified duplicated block pair exceeding line and token thresholds."""

    lang: str
    file_a: str
    start_a: int
    end_a: int
    file_b: str
    start_b: int
    end_b: int
    tok_start_b: int
    token_count: int


@dataclass(frozen=True)
class LangCpdSummary:
    """Per-language copy-paste duplication summary metrics."""

    label: str
    files: int
    lines: int
    tokens: int
    clones: int
    dup_lines: int
    dup_tokens: int

    @property
    def lines_pct(self) -> float:
        return 100.0 * self.dup_lines / max(self.lines, 1)

    @property
    def tokens_pct(self) -> float:
        return 100.0 * self.dup_tokens / max(self.tokens, 1)


def _collect_cpd_targets(root: pathlib.Path) -> list[tuple[pathlib.Path, str]]:
    """Collect all tracked non-test Rust source files under crates/ with zero size caps."""
    targets: list[tuple[pathlib.Path, str]] = []
    for path in _iter_tracked_files(root, ("crates",)):
        rel = path.relative_to(root)
        if set(rel.parts) & CPD_SKIP_DIRS:
            continue
        if path.suffix == ".rs" and path.name != "tests.rs":
            targets.append((path, rel.as_posix()))
    return targets


def _is_test_only_cfg(inner_lexemes: list[str]) -> bool:
    """Return True for #[cfg(test)] or #[cfg(all(..., test, ...))], False for cfg(any(...))."""
    if inner_lexemes == ["cfg", "(", "test", ")"]:
        return True
    if (
        len(inner_lexemes) >= 6
        and inner_lexemes[:4] == ["cfg", "(", "all", "("]
        and inner_lexemes[-2:] == [")", ")"]
    ):
        depth = 0
        arg: list[str] = []
        for tok in inner_lexemes[4:-2]:
            if tok in ("(", "[", "{"):
                depth += 1
                arg.append(tok)
            elif tok in (")", "]", "}"):
                depth -= 1
                arg.append(tok)
            elif tok == "," and depth == 0:
                if arg == ["test"]:
                    return True
                arg.clear()
            else:
                arg.append(tok)
        if arg == ["test"]:
            return True
    return False


def _match_outer_attribute(raw_tokens: list[tuple[str, int]], idx: int) -> tuple[int, list[str]] | None:
    """If idx starts an outer attribute `#[...]`, return (after_bracket_idx, inner_lexemes)."""
    if idx + 1 >= len(raw_tokens):
        return None
    if raw_tokens[idx][0] != "#" or raw_tokens[idx + 1][0] != "[":
        return None
    depth = 1
    pos = idx + 2
    inner: list[str] = []
    while pos < len(raw_tokens) and depth > 0:
        tok = raw_tokens[pos][0]
        if tok == "[":
            depth += 1
        elif tok == "]":
            depth -= 1
            if depth == 0:
                return pos + 1, inner
        inner.append(tok)
        pos += 1
    return None


def _strip_cfg_test_items(
    raw_tokens: list[tuple[str, int]],
    total_lines: int,
) -> tuple[list[str], list[int], int]:
    """Strip #[cfg(test)] modules, helpers, and statements while keeping exact line numbers."""
    kept_tokens: list[str] = []
    kept_lines: list[int] = []
    kept_line_set: set[int] = set()
    stripped_line_set: set[int] = set()

    idx = 0
    n = len(raw_tokens)
    while idx < n:
        attr = _match_outer_attribute(raw_tokens, idx)
        if attr is not None and _is_test_only_cfg(attr[1]):
            start_line = raw_tokens[idx][1]
            cur = attr[0]
            while cur < n:
                next_attr = _match_outer_attribute(raw_tokens, cur)
                if next_attr is None:
                    break
                cur = next_attr[0]

            brace_depth = 0
            paren_depth = 0
            bracket_depth = 0
            while cur < n:
                tok = raw_tokens[cur][0]
                if tok == "(":
                    paren_depth += 1
                elif tok == ")":
                    paren_depth = max(0, paren_depth - 1)
                elif tok == "[":
                    bracket_depth += 1
                elif tok == "]":
                    bracket_depth = max(0, bracket_depth - 1)
                elif tok == "{":
                    brace_depth += 1
                elif tok == "}":
                    if brace_depth > 0:
                        brace_depth -= 1
                        if brace_depth == 0 and paren_depth == 0 and bracket_depth == 0:
                            if cur + 1 < n and raw_tokens[cur + 1][0] == ";":
                                cur += 2
                                break
                            if cur + 1 < n and raw_tokens[cur + 1][0] == "else":
                                cur += 1
                                continue
                            cur += 1
                            break
                    else:
                        break
                elif tok == ";" and brace_depth == 0 and paren_depth == 0 and bracket_depth == 0:
                    cur += 1
                    break
                cur += 1

            end_line = raw_tokens[min(cur - 1, n - 1)][1]
            stripped_line_set.update(range(start_line, end_line + 1))
            idx = cur
            continue

        lexeme, line_no = raw_tokens[idx]
        kept_tokens.append(lexeme)
        kept_lines.append(line_no)
        kept_line_set.add(line_no)
        idx += 1

    test_only_lines = len(stripped_line_set - kept_line_set)
    prod_lines = max(0, total_lines - test_only_lines)
    return kept_tokens, kept_lines, prod_lines


def _tokenize_rust_source(text: str, rel_path: str, min_tokens: int) -> TokenizedFile:
    """Lex a Rust file, strip #[cfg(test)] items, and compute rolling W-token digests."""
    total_lines = len(text.splitlines())
    newlines = [idx for idx, ch in enumerate(text) if ch == "\n"]

    raw_tokens: list[tuple[str, int]] = []
    for match in RUST_TOKEN_RE.finditer(text):
        lexeme = match.group(0)
        if lexeme.startswith(("//", "/*")):
            continue
        line_no = bisect_right(newlines, match.start()) + 1
        raw_tokens.append((lexeme, line_no))

    toks, tok_lines, prod_lines = _strip_cfg_test_items(raw_tokens, total_lines)

    digests: list[int] = []
    for lexeme in toks:
        raw = lexeme.encode("utf-8")
        digests.append(((zlib.crc32(raw) & 0xFFFFFFFF) << 32) | (zlib.adler32(raw) & 0xFFFFFFFF))

    window_hashes: list[int] = []
    if len(digests) >= min_tokens:
        pow_base = pow(ROLLING_BASE, min_tokens - 1, 1 << 64)
        rolling = 0
        for d in digests[:min_tokens]:
            rolling = (rolling * ROLLING_BASE + d) & ROLLING_MASK
        window_hashes.append(rolling)
        for idx in range(min_tokens, len(digests)):
            rolling = (
                (rolling - digests[idx - min_tokens] * pow_base) * ROLLING_BASE + digests[idx]
            ) & ROLLING_MASK
            window_hashes.append(rolling)

    return TokenizedFile(
        rel_path=rel_path,
        lang="rust",
        line_count=prod_lines,
        tokens=tuple(toks),
        lines=tuple(tok_lines),
        window_hashes=tuple(window_hashes),
    )


def _tokenize_and_hash_worker(task: tuple[str, str, int]) -> TokenizedFile:
    """Worker entrypoint: read one Rust source file and compute production rolling hashes."""
    abs_path, rel_path, min_tokens = task
    text = pathlib.Path(abs_path).read_text(encoding="utf-8", errors="ignore")
    return _tokenize_rust_source(text, rel_path, min_tokens)


def _tokenize_parallel(
    tasks: list[tuple[str, str, int]],
    workers: int,
    t0: float,
) -> list[TokenizedFile]:
    """Run file tokenization across worker processes with sequential fallback."""
    if workers <= 1 or len(tasks) < 4:
        return [_tokenize_and_hash_worker(t) for t in tasks]
    try:
        results: list[TokenizedFile | None] = [None] * len(tasks)
        step = max(1, len(tasks) // 4)
        with concurrent.futures.ProcessPoolExecutor(max_workers=workers) as pool:
            future_to_idx = {
                pool.submit(_tokenize_and_hash_worker, task): idx
                for idx, task in enumerate(tasks)
            }
            for done_count, fut in enumerate(concurrent.futures.as_completed(future_to_idx), 1):
                idx = future_to_idx[fut]
                results[idx] = fut.result()
                if done_count % step == 0 or done_count == len(tasks):
                    print(
                        f"[cpd]   tokenized {done_count}/{len(tasks)} files ({time.perf_counter() - t0:.2f}s)",
                        flush=True,
                    )
        return [item for item in results if item is not None]
    except (OSError, PermissionError):
        return [_tokenize_and_hash_worker(t) for t in tasks]


def _find_language_clones(
    files: list[TokenizedFile],
    min_lines: int,
    min_tokens: int,
) -> list[CloneMatch]:
    """Find maximal verified clones among tokenized Rust files."""
    index: dict[int, list[tuple[int, int]]] = {}
    for file_idx, tf in enumerate(files):
        for pos, hval in enumerate(tf.window_hashes):
            index.setdefault(hval, []).append((file_idx, pos))

    seen_spans: set[tuple[int, int, int, int, int]] = set()
    matches: list[CloneMatch] = []
    for postings in index.values():
        if len(postings) < 2 or len(postings) > 64:
            continue
        for i, (fa_idx, pa) in enumerate(postings):
            for fb_idx, pb in postings[i + 1 :]:
                if fa_idx == fb_idx and abs(pb - pa) < min_tokens:
                    continue
                if fa_idx > fb_idx or (fa_idx == fb_idx and pa > pb):
                    fa_i, pa_i, fb_i, pb_i = fb_idx, pb, fa_idx, pa
                else:
                    fa_i, pa_i, fb_i, pb_i = fa_idx, pa, fb_idx, pb
                t_a = files[fa_i]
                t_b = files[fb_i]
                if pa_i > 0 and pb_i > 0 and t_a.tokens[pa_i - 1] == t_b.tokens[pb_i - 1]:
                    continue
                if t_a.tokens[pa_i : pa_i + min_tokens] != t_b.tokens[pb_i : pb_i + min_tokens]:
                    continue
                length = min_tokens
                max_len = min(len(t_a.tokens) - pa_i, len(t_b.tokens) - pb_i)
                if fa_i == fb_i:
                    max_len = min(max_len, pb_i - pa_i)
                while length < max_len and t_a.tokens[pa_i + length] == t_b.tokens[pb_i + length]:
                    length += 1
                span_key = (fa_i, pa_i, fb_i, pb_i, length)
                if span_key in seen_spans:
                    continue
                sa, ea = t_a.lines[pa_i], t_a.lines[pa_i + length - 1]
                sb, eb = t_b.lines[pb_i], t_b.lines[pb_i + length - 1]
                if (ea - sa + 1) < min_lines or (eb - sb + 1) < min_lines:
                    continue
                seen_spans.add(span_key)
                matches.append(
                    CloneMatch(
                        lang=t_a.lang,
                        file_a=t_a.rel_path,
                        start_a=sa,
                        end_a=ea,
                        file_b=t_b.rel_path,
                        start_b=sb,
                        end_b=eb,
                        tok_start_b=pb_i,
                        token_count=length,
                    )
                )
    return matches


def _count_duplication_coverage(
    matches: list[CloneMatch],
) -> tuple[dict[str, set[int]], dict[str, set[int]]]:
    """Count duplicated lines and tokens by marking each N-1 duplicate span."""
    covered_lines: dict[str, set[int]] = {}
    covered_tokens: dict[str, set[int]] = {}
    for m in matches:
        covered_lines.setdefault(m.file_b, set()).update(range(m.start_b, m.end_b + 1))
        covered_tokens.setdefault(m.file_b, set()).update(
            range(m.tok_start_b, m.tok_start_b + m.token_count)
        )
    return covered_lines, covered_tokens


def _format_cpd_console_table(
    rows: list[LangCpdSummary],
    total: LangCpdSummary,
) -> list[str]:
    """Render 7-column Unicode CPD summary table."""
    headers = (
        "Format",
        "Files analyzed",
        "Total lines",
        "Total tokens",
        "Clones found",
        "Duplicated lines",
        "Duplicated tokens",
    )
    table_rows = [
        (
            r.label,
            str(r.files),
            str(r.lines),
            str(r.tokens),
            str(r.clones),
            f"{r.dup_lines} ({r.lines_pct:.2f}%)",
            f"{r.dup_tokens} ({r.tokens_pct:.2f}%)",
        )
        for r in (*rows, total)
    ]
    widths = [max(len(headers[c]), *(len(row[c]) for row in table_rows)) for c in range(7)]

    def _rule(left: str, mid: str, right: str) -> str:
        return left + mid.join("─" * (w + 2) for w in widths) + right

    def _fmt(row: tuple[str, ...]) -> str:
        return "│" + "│".join(f" {row[c].ljust(widths[c])} " for c in range(7)) + "│"

    sep = _rule("├", "┼", "┤")
    out = [_rule("┌", "┬", "┐"), _fmt(headers)]
    for r in table_rows:
        out.append(sep)
        out.append(_fmt(r))
    out.append(_rule("└", "┴", "┘"))
    return out


def _write_cpd_markdown_summary(
    summary_path: str,
    rows: list[LangCpdSummary],
    total: LangCpdSummary,
    top_matches: list[CloneMatch],
    *,
    total_clones: int,
    threshold: float,
    elapsed: float,
) -> None:
    """Append a Markdown summary table and <details> clone table to GITHUB_STEP_SUMMARY."""
    passed = total.lines_pct <= threshold
    status = "PASS" if passed else "FAIL"
    cmp_op = "<=" if passed else ">"
    lines = [
        f"### Copy-Paste Duplication Guard ({status}: {total.lines_pct:.2f}% {cmp_op} {threshold:.2f}% in {elapsed:.3f}s)",
        "",
        "| Format | Files analyzed | Total lines | Total tokens | Clones found | Duplicated lines | Duplicated tokens |",
        "| --- | ---: | ---: | ---: | ---: | ---: | ---: |",
    ]
    for r in (*rows, total):
        name = f"**{r.label}**" if r is total else r.label
        lines.append(
            f"| {name} | {r.files} | {r.lines} | {r.tokens} | {r.clones} "
            f"| {r.dup_lines} ({r.lines_pct:.2f}%) | {r.dup_tokens} ({r.tokens_pct:.2f}%) |"
        )
    if top_matches:
        lines.extend(
            [
                "",
                f"<details><summary>Duplicate clone report (top {len(top_matches)} of {total_clones})</summary>",
                "",
                "| # | Format | Lines | Tokens | Location A | Location B |",
                "| ---: | --- | ---: | ---: | --- | --- |",
            ]
        )
        for idx, m in enumerate(top_matches, 1):
            span_lines = max(m.end_a - m.start_a + 1, m.end_b - m.start_b + 1)
            lines.append(
                f"| {idx} | {m.lang} | {span_lines} | {m.token_count} "
                f"| `{m.file_a}:{m.start_a}-{m.end_a}` | `{m.file_b}:{m.start_b}-{m.end_b}` |"
            )
        lines.extend(["", "</details>", ""])
    with pathlib.Path(summary_path).open("a", encoding="utf-8") as fh:
        fh.write("\n".join(lines) + "\n")


def run_cpd(
    root: pathlib.Path,
    *,
    min_lines: int = 30,
    min_tokens: int = 120,
    threshold: float = 0.5,
    workers: int | None = None,
    summary_path: str | None = None,
) -> tuple[bool, list[str]]:
    """Run multiprocess rolling-hash copy-paste detection across crates/."""
    t0 = time.perf_counter()
    targets = _collect_cpd_targets(root)
    n_workers = workers if workers and workers > 0 else min(os.cpu_count() or 2, 8)
    print(
        f"[cpd] Stage 1/3: tokenizing {len(targets)} rust file(s) with {n_workers} worker(s)...",
        flush=True,
    )

    tasks = [(str(path), rel, min_tokens) for path, rel in targets]
    tokenized = _tokenize_parallel(tasks, n_workers, t0)

    print(
        f"[cpd] Stage 2/3: matching {min_tokens}-token windows (min {min_lines} lines)...",
        flush=True,
    )
    matches = _find_language_clones(tokenized, min_lines=min_lines, min_tokens=min_tokens)
    cov_lines, cov_tokens = _count_duplication_coverage(matches)

    rust_row = LangCpdSummary(
        label="rust",
        files=len(tokenized),
        lines=sum(tf.line_count for tf in tokenized),
        tokens=sum(len(tf.tokens) for tf in tokenized),
        clones=len(matches),
        dup_lines=sum(len(s) for s in cov_lines.values()),
        dup_tokens=sum(len(s) for s in cov_tokens.values()),
    )
    rows = [rust_row]
    total = LangCpdSummary(
        label="Total:",
        files=rust_row.files,
        lines=rust_row.lines,
        tokens=rust_row.tokens,
        clones=rust_row.clones,
        dup_lines=rust_row.dup_lines,
        dup_tokens=rust_row.dup_tokens,
    )

    elapsed = time.perf_counter() - t0
    sorted_matches = sorted(matches, key=lambda m: (-m.token_count, m.file_a, m.start_a))
    console_clones = sorted_matches[:20]
    summary_clones = sorted_matches[:25]

    print(
        f"[cpd] Stage 3/3: clone report (showing top {len(console_clones)} of {total.clones}):",
        flush=True,
    )
    for m in console_clones:
        span_lines = max(m.end_a - m.start_a + 1, m.end_b - m.start_b + 1)
        print(f"Clone found ({m.lang}):", flush=True)
        print(
            f" - {m.file_a} [{m.start_a} - {m.end_a}] ({span_lines} lines, {m.token_count} tokens)",
            flush=True,
        )
        print(f"   {m.file_b} [{m.start_b} - {m.end_b}]", flush=True)
    if total.clones > len(console_clones):
        print(
            f"... ({total.clones - len(console_clones)} additional smaller clones omitted)",
            flush=True,
        )

    for table_line in _format_cpd_console_table(rows, total):
        print(table_line, flush=True)
    print(f"Found {total.clones} clones.", flush=True)
    print(
        f"Detection time:: {elapsed:.3f}s (threshold <= {threshold:.2f}%)",
        flush=True,
    )

    if summary_path:
        _write_cpd_markdown_summary(
            summary_path,
            rows,
            total,
            summary_clones,
            total_clones=total.clones,
            threshold=threshold,
            elapsed=elapsed,
        )

    if total.lines_pct > threshold:
        return False, [
            (
                f"CPD duplication {total.lines_pct:.2f}% exceeds threshold {threshold:.2f}% "
                f"({total.dup_lines}/{total.lines} lines across {total.clones} clones)"
            )
        ]
    return True, []


def run_all(root: pathlib.Path, base_ref: str | None = None, staged: bool = False) -> list[str]:
    """Run privacy path scan, domain-naming hygiene, static OnceLock, workflow pinning, and optional diff checks."""
    errors: list[str] = []
    errors.extend(scan_local_paths(root))
    errors.extend(scan_domain_naming(root))
    errors.extend(scan_static_oncelock(root))
    errors.extend(scan_workflow_action_pinning(root))
    if base_ref:
        errors.extend(scan_pr_diff(root, base_ref))
    if staged:
        errors.extend(scan_staged_diff(root))
    return errors


def run_self_test() -> None:
    """Run purely in-memory unit tests for all WordX guardrails."""
    # 1. Diff hygiene: unconditional #[allow(dead_code)] blocked vs #[cfg_attr(..., allow(dead_code))] allowed
    assert check_diff_added_line("crates/wordx-cli/src/mcp.rs", "10", "    #[allow(dead_code)]")
    assert check_diff_added_line(
        "crates/wordx-cli/src/mcp.rs",
        "11",
        "#[allow(clippy::too_many_arguments, dead_code)]",
    )
    assert check_diff_added_line("crates/wordx-pkg/src/lib.rs", "1", "#![allow(dead_code)]")
    assert (
        check_diff_added_line(
            "crates/wordx-bridge/src/lib.rs",
            "365",
            '#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]',
        )
        == []
    )
    assert (
        check_diff_added_line(
            "crates/wordx-bridge/src/lib.rs",
            "126",
            "    allow(dead_code)",
        )
        == []
    )
    assert (
        check_diff_added_line(
            "crates/wordx-cli/src/mcp.rs",
            "12",
            "    // Do not use #[allow(dead_code)] here",
        )
        == []
    )
    for bad_allow in (
        "    #[allow(clippy::unwrap_used)]",
        "#[allow(clippy::panic, clippy::expect_used)]",
        "#![allow(clippy::undocumented_unsafe_blocks)]",
        "#[allow(clippy::checked_conversions)]",
        "#[allow(clippy::disallowed_methods)]",
        "#[allow(clippy::panic_in_result_fn)]",
    ):
        errs = check_diff_added_line("crates/wordx-pkg/src/atomic.rs", "42", bad_allow)
        assert errs, f"expected bare safety Clippy allow rejection for {bad_allow}"
    assert (
        check_diff_added_line(
            "crates/wordx-pkg/src/atomic.rs",
            "43",
            '#[expect(clippy::disallowed_methods, reason = "test fixture cleanup")]',
        )
        == []
    )
    assert (
        check_diff_added_line(
            "crates/wordx-pkg/src/atomic.rs",
            "44",
            "    // Do not use #[allow(clippy::unwrap_used)] here",
        )
        == []
    )

    # 2. Milestone test blocker
    for bad_fn in ("fn test_phase_3() {}", "fn test_audit_fix() {}", "fn test_round_2() {}"):
        errs = check_diff_added_line("crates/wordx-cli/tests/foo.rs", "20", bad_fn)
        assert errs, f"expected milestone test rejection for {bad_fn}"
    assert (
        check_diff_added_line(
            "crates/wordx-cli/tests/foo.rs",
            "25",
            "fn test_replace_text_preserves_omml() {}",
        )
        == []
    )
    assert (
        check_diff_added_line(
            "crates/wordx-cli/tests/foo.rs",
            "26",
            "fn test_roundtrip_xml() {}",
        )
        == []
    )

    # 3. Privacy path scanner (in-memory)
    mock_zotero_line = f'user_pref("extensions.zotero.dataDir", "{VOLUMES_PREFIX}SSD/Zotero");'
    bad_zotero_line = f'user_pref("extensions.zotero.dataDir", "{VOLUMES_PREFIX}Other/Zotero");'
    bad_users_line = f'let p = "{USERS_PREFIX}alice/work.docx";'
    assert check_local_path_line(ZOTERO_DB_PATH, 2987, mock_zotero_line) is None
    assert check_local_path_line(ZOTERO_DB_PATH, 2988, bad_zotero_line) is not None
    assert check_local_path_line("docs/app.js", 10, mock_zotero_line) is not None
    assert check_local_path_line("crates/wordx-pkg/src/lib.rs", 5, bad_users_line) is not None
    assert check_diff_added_line("docs/index.html", "42", bad_users_line)

    # 4. Oversized file growth advisory
    assert check_oversized_file_growth("crates/wordx-cli/src/small.rs", 100, 500) is None
    assert check_oversized_file_growth("crates/wordx-cli/src/shrink.rs", 3500, 3200) is None
    assert check_oversized_file_growth("crates/wordx-cli/src/same.rs", 3500, 3500) is None
    adv = check_oversized_file_growth("crates/wordx-cli/src/mcp.rs", 3500, 3540)
    assert adv is not None and "3500 -> 3540" in adv

    # 5. In-memory Rust CPD: synthetic >120 tokens / >30 lines clone + #[cfg(test)] stripping + >1500-line file
    shared_body = "\n".join(
        [
            "pub fn shared_logic(vals: &[u64]) -> u64 {",
            "    let mut total: u64 = 0;",
        ]
        + [
            f"    total = total.wrapping_add(vals[{i % 4}] * {i + 3});"
            for i in range(34)
        ]
        + [
            "    total",
            "}",
        ]
    )
    tf_a = _tokenize_rust_source(shared_body, "crates/wordx-a/src/lib.rs", min_tokens=120)
    tf_b = _tokenize_rust_source(shared_body, "crates/wordx-b/src/lib.rs", min_tokens=120)
    assert len(tf_a.tokens) > 120
    matches_ab = _find_language_clones([tf_a, tf_b], min_lines=30, min_tokens=120)
    assert len(matches_ab) == 1, matches_ab
    assert matches_ab[0].token_count > 120
    assert (matches_ab[0].end_a - matches_ab[0].start_a + 1) >= 30

    # Verify #[cfg(test)] stripping removes both inline test helpers and trailing mod tests
    test_only_src = (
        "pub fn prod_only() -> u64 { 42 }\n"
        "#[cfg(test)]\n"
        "pub fn inline_test_helper(vals: &[u64]) -> u64 {\n"
        + "\n".join(shared_body.splitlines()[1:])
        + "\n#[cfg(test)]\nmod tests {\n"
        + shared_body
        + "\n}\n"
    )
    tf_stripped = _tokenize_rust_source(test_only_src, "crates/wordx-c/src/lib.rs", min_tokens=120)
    assert len(tf_stripped.tokens) < 20, tf_stripped.tokens
    assert tf_stripped.line_count == 1, tf_stripped.line_count
    assert _find_language_clones([tf_a, tf_stripped], min_lines=30, min_tokens=120) == []

    # Verify #[cfg(any(target_os = "windows", test))] is NOT stripped
    win_or_test_src = '#[cfg(any(target_os = "windows", test))]\n' + shared_body
    tf_win = _tokenize_rust_source(win_or_test_src, "crates/wordx-d/src/lib.rs", min_tokens=120)
    assert len(_find_language_clones([tf_a, tf_win], min_lines=30, min_tokens=120)) == 1

    # Verify simulated >1500-line file (>100 KB when expanded) has ZERO truncation
    unique_filler = "\n".join(
        f"pub fn filler_fn_{i}(x_{i}: u64) -> u64 {{ x_{i}.wrapping_mul({i + 101}).wrapping_add({i + 7}) }}"
        for i in range(1520)
    )
    large_src = unique_filler + "\n" + shared_body + "\n"
    assert len(large_src.splitlines()) > 1550
    assert len(large_src.encode("utf-8")) > 100_000
    tf_large = _tokenize_rust_source(large_src, "crates/wordx-large/src/lib.rs", min_tokens=120)
    large_matches = _find_language_clones([tf_a, tf_large], min_lines=30, min_tokens=120)
    assert len(large_matches) == 1, large_matches
    assert large_matches[0].start_b > 1500, large_matches[0]

    # Verify raw strings with inner quotes do not break lexing
    raw_str_src = 'const X: &str = r#"hello "world" #[cfg(test)]"#;\n' + shared_body
    tf_raw = _tokenize_rust_source(raw_str_src, "crates/wordx-raw/src/lib.rs", min_tokens=120)
    assert len(_find_language_clones([tf_a, tf_raw], min_lines=30, min_tokens=120)) == 1

    # 6. Domain-naming hygiene guardrail (filenames, fn/mod declarations, comments)
    for bad_file in (
        "crates/wordx-pkg/tests/issue_420.rs",
        "crates/wordx-cli/tests/wave2_smoke.rs",
        "crates/wordx-cli/tests/v016_cli_wiring.rs",
    ):
        assert check_domain_naming_source(bad_file, "fn ok_test() {}\n"), bad_file
    for bad_decl in (
        "fn issue_420_test() {}\n",
        "mod wave2_helpers {}\n",
        "pub fn v016_compat_check() {}\n",
    ):
        assert check_domain_naming_source("crates/wordx-pkg/src/lib.rs", bad_decl), bad_decl
    for bad_cmt in (
        "// Regression for Issue #420\n",
        "/// Added in Wave 2\n",
        "/* See PR #123 */\n",
        "//! Covers issue_429 edge case\n",
    ):
        assert check_domain_naming_source("crates/wordx-pkg/src/lib.rs", bad_cmt), bad_cmt
    clean_domain_src = (
        "pub struct BookmarkIssue;\n"
        "pub struct CitationIssue;\n"
        "pub struct LintIssue;\n"
        "pub fn integrity_issue_count() -> usize { 0 }\n"
        "/// Handles BibTeX `issue` fields, `include_doc_issues`, and `CitationIssue`.\n"
        "fn valid_domain_behavior() {}\n"
    )
    assert check_domain_naming_source("crates/wordx-cite/src/audit.rs", clean_domain_src) == []

    # 7. Workflow action commit-SHA pinning guardrail
    pinned_workflow = (
        "jobs:\n"
        "  ci:\n"
        "    steps:\n"
        "      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7\n"
        "      - name: Setup Rust\n"
        '        uses: "dtolnay/rust-toolchain@e3de266d830a87de7ef0d2a8fd0427848d6e58f1" # stable\n'
        "      - uses: ./.github/actions/local-helper\n"
        "      - uses: docker://alpine@sha256:" + ("a" * 64) + "\n"
        "      # - uses: actions/checkout@v7\n"
        "      - name: Print example\n"
        "        run: |\n"
        "          echo 'uses: actions/checkout@v7'\n"
    )
    assert check_workflow_action_pinning_source(".github/workflows/ci.yml", pinned_workflow) == []

    for bad_uses in (
        "      - uses: actions/checkout@v7\n",
        "      - uses: dtolnay/rust-toolchain@master\n",
        "      - uses: dtolnay/rust-toolchain@stable\n",
        "      - uses: Swatinem/rust-cache@v2\n",
        "      - uses: actions/checkout@3d3c42e\n",
        "      - uses: actions/checkout@3D3C42E5AAC5BA805825DA76410C181273BA90B1\n",
        "      - uses: actions/checkout\n",
        "      - uses: docker://alpine:3.20\n",
    ):
        errs = check_workflow_action_pinning_source(".github/workflows/ci.yml", bad_uses)
        assert len(errs) == 1, (bad_uses, errs)
        assert ".github/workflows/ci.yml:1:" in errs[0], errs[0]

    # 8. Unified diff and --staged diff parsing (in-memory)
    from unittest.mock import patch

    sample_staged_diff = "\n".join(
        [
            "diff --git a/crates/wordx-cli/src/mcp.rs b/crates/wordx-cli/src/mcp.rs",
            "--- a/crates/wordx-cli/src/mcp.rs",
            "+++ b/crates/wordx-cli/src/mcp.rs",
            "@@ -10,0 +11,3 @@",
            "+    #[allow(dead_code)]",
            "+    #[allow(clippy::unwrap_used)]",
            "+    fn test_phase_2() {}",
            "diff --git a/crates/wordx-cli/src/deleted.rs b/crates/wordx-cli/src/deleted.rs",
            "--- a/crates/wordx-cli/src/deleted.rs",
            "+++ /dev/null",
            "@@ -1 +0,0 @@",
            "-#[allow(dead_code)]",
            "diff --git a/docs/app.js b/docs/app.js",
            "--- a/docs/app.js",
            "+++ b/docs/app.js",
            "@@ -5,0 +6 @@",
            f'+const p = "{USERS_PREFIX}alice/secret.docx";',
        ]
    )
    diff_errs = scan_diff_text(sample_staged_diff)
    assert len(diff_errs) == 4, diff_errs
    assert any("crates/wordx-cli/src/mcp.rs:11:" in e and "dead_code" in e for e in diff_errs), diff_errs
    assert any("crates/wordx-cli/src/mcp.rs:12:" in e and "clippy::" in e for e in diff_errs), diff_errs
    assert any("crates/wordx-cli/src/mcp.rs:13:" in e and "milestone test name" in e for e in diff_errs), diff_errs
    assert any("docs/app.js:6:" in e and "local path leak" in e for e in diff_errs), diff_errs

    clean_staged_diff = "\n".join(
        [
            "diff --git a/crates/wordx-cli/src/mcp.rs b/crates/wordx-cli/src/mcp.rs",
            "--- a/crates/wordx-cli/src/mcp.rs",
            "+++ b/crates/wordx-cli/src/mcp.rs",
            "@@ -1,0 +2,2 @@",
            '+    #[expect(clippy::disallowed_methods, reason = "verified fixture")]',
            "+    fn test_preserves_footnotes() {}",
        ]
    )
    assert scan_diff_text(clean_staged_diff) == []

    fake_root = pathlib.Path("/tmp/wordx-self-test-nonexistent")
    with patch.object(subprocess, "check_output", return_value=sample_staged_diff) as mock_git:
        staged_errs = scan_staged_diff(fake_root)
    assert len(staged_errs) == 4, staged_errs
    mock_git.assert_called_once_with(
        ["git", "diff", "--cached", "--unified=0", "--no-color"],
        cwd=fake_root,
        text=True,
        encoding="utf-8",
        errors="replace",
    )

    # 9. Static OnceLock guardrail (reject static OnceLock under crates/*/src/, allow struct fields)
    for bad_static in (
        "static FOO: OnceLock<i32> = OnceLock::new();\n",
        "pub(crate) static BAR: std::sync::OnceLock<Option<Regex>> = OnceLock::new();\n",
        "static BAZ: core::sync::OnceLock<Vec<String>> = OnceLock::new();\n",
        "static MULTI:\n    OnceLock<u32> = OnceLock::new();\n",
    ):
        errs = check_static_oncelock_source("crates/wordx-review/src/xref.rs", bad_static)
        assert len(errs) == 1, (bad_static, errs)
        assert "LazyLock" in errs[0], errs[0]

    allowed_oncelock_src = (
        "use std::sync::{LazyLock, OnceLock};\n"
        "struct CachedDoc {\n"
        "    inspect_report: OnceLock<Value>,\n"
        "    validate_report: OnceLock<Value>,\n"
        "}\n"
        "static OK: LazyLock<i32> = LazyLock::new(|| 42);\n"
        "// Do not declare static FOO: OnceLock<i32> here\n"
        'const DOC: &str = "static FOO: OnceLock<i32> = OnceLock::new();";\n'
    )
    assert check_static_oncelock_source("crates/wordx-cli/src/mcp.rs", allowed_oncelock_src) == []
    assert (
        check_static_oncelock_source(
            "crates/wordx-cli/tests/integration.rs",
            "static FOO: OnceLock<i32> = OnceLock::new();\n",
        )
        == []
    )

    print("SELF_TEST_OK")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run purely in-memory self-tests for all guardrails and exit.",
    )
    parser.add_argument(
        "--base-ref",
        default=None,
        help="Optional git base ref (e.g. origin/main) for PR-diff added-line checks.",
    )
    parser.add_argument(
        "--staged",
        action="store_true",
        help="Scan staged diff (git diff --cached) added lines for guardrail regressions.",
    )
    parser.add_argument(
        "--cpd",
        action="store_true",
        help="Run multiprocess rolling-hash copy-paste duplication check on crates/.",
    )
    parser.add_argument("--cpd-threshold", type=float, default=0.5, help="Max allowed duplication %%.")
    parser.add_argument("--cpd-min-lines", type=int, default=30, help="Minimum lines per clone.")
    parser.add_argument("--cpd-min-tokens", type=int, default=120, help="Minimum tokens per clone.")
    parser.add_argument("--cpd-workers", type=int, default=0, help="Worker processes (0 = auto).")
    parser.add_argument("--cpd-summary", default=None, help="Optional Markdown summary output file.")
    args = parser.parse_args(argv)

    if args.self_test:
        run_self_test()
        return 0

    root = pathlib.Path(__file__).resolve().parent.parent
    errors = run_all(root, base_ref=args.base_ref, staged=args.staged)
    if args.base_ref:
        for advisory in collect_oversized_file_advisories(root, args.base_ref):
            print(f"ADVISORY: {advisory}")
    if args.cpd:
        _, cpd_errors = run_cpd(
            root,
            min_lines=args.cpd_min_lines,
            min_tokens=args.cpd_min_tokens,
            threshold=args.cpd_threshold,
            workers=args.cpd_workers or None,
            summary_path=args.cpd_summary,
        )
        errors.extend(cpd_errors)
    if errors:
        for err in errors:
            print(f"ERROR: {err}", file=sys.stderr)
        return 1
    modes: list[str] = []
    if args.base_ref:
        modes.append(f"diff base={args.base_ref}")
    if args.staged:
        modes.append("staged")
    suffix = f" ({', '.join(modes)})" if modes else ""
    print(f"CI_GUARDRAILS_OK{suffix}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
