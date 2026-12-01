#!/usr/bin/env python3
"""Render Homebrew Formula/wordx.rb from release SHA256SUMS.txt."""

import sys

sys.dont_write_bytecode = True

import argparse
import pathlib
import re

FORMULA_TEMPLATE = """class Wordx < Formula
  desc "Pure-Rust, zero-dependency, surgical OOXML (.docx) engine for AI agents"
  homepage "https://wordx.readthedocs.io/"
  version "{version}"
  license any_of: ["MIT", "Apache-2.0"]

  on_macos do
    on_arm do
      url "https://github.com/QianyeSu/WordX/releases/download/v#{{version}}/wordx-v#{{version}}-aarch64-apple-darwin.tar.gz"
      sha256 "{sha_darwin_arm64}"
    end
    on_intel do
      url "https://github.com/QianyeSu/WordX/releases/download/v#{{version}}/wordx-v#{{version}}-x86_64-apple-darwin.tar.gz"
      sha256 "{sha_darwin_x64}"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/QianyeSu/WordX/releases/download/v#{{version}}/wordx-v#{{version}}-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "{sha_linux_arm64}"
    end
    on_intel do
      url "https://github.com/QianyeSu/WordX/releases/download/v#{{version}}/wordx-v#{{version}}-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "{sha_linux_x64}"
    end
  end

  def install
    bin.install "wordx"
  end

  test do
    assert_match "wordx #{{version}}", shell_output("#{{bin}}/wordx --version")
  end
end
"""


def parse_checksums(checksums_path: pathlib.Path) -> dict[str, str]:
    """Parse `<64-hex>  <filename>` lines into `{filename: sha256}`."""
    mapping: dict[str, str] = {}
    for raw in checksums_path.read_text(encoding="utf-8").splitlines():
        line = raw.strip()
        if not line:
            continue
        match = re.match(r"^([0-9a-fA-F]{64})\s+\*?(.+)$", line)
        if not match:
            raise ValueError(f"invalid sha256 line in {checksums_path}: {raw!r}")
        digest, name = match.group(1).lower(), pathlib.PurePosixPath(match.group(2).strip()).name
        mapping[name] = digest
    return mapping


def main() -> int:
    parser = argparse.ArgumentParser(description="Render Homebrew Formula/wordx.rb from SHA256SUMS.txt.")
    parser.add_argument("--version", required=True, help="Release version without leading v (e.g. 0.1.0)")
    parser.add_argument("--checksums", required=True, type=pathlib.Path, help="Path to SHA256SUMS.txt")
    parser.add_argument("--out", required=True, type=pathlib.Path, help="Output path for Formula/wordx.rb")
    args = parser.parse_args()

    sums = parse_checksums(args.checksums)
    expected = {
        "sha_darwin_arm64": f"wordx-v{args.version}-aarch64-apple-darwin.tar.gz",
        "sha_darwin_x64": f"wordx-v{args.version}-x86_64-apple-darwin.tar.gz",
        "sha_linux_arm64": f"wordx-v{args.version}-aarch64-unknown-linux-gnu.tar.gz",
        "sha_linux_x64": f"wordx-v{args.version}-x86_64-unknown-linux-gnu.tar.gz",
    }

    resolved = {}
    for key, filename in expected.items():
        if filename not in sums:
            raise KeyError(f"missing checksum for {filename} in {args.checksums}")
        resolved[key] = sums[filename]

    rendered = FORMULA_TEMPLATE.format(version=args.version, **resolved)
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(rendered, encoding="utf-8")
    print(f"FORMULA_RENDER_OK version={args.version} out={args.out}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
