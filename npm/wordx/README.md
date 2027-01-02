# WordX

**Pure-Rust, zero-dependency, surgical OOXML (`.docx`) engine built for AI agents and academic manuscripts.**

In-place UTF-8 byte-span XML patching that preserves `mc:Ignorable` namespaces, native OMML equations, Track Changes revisions, comments, and live offline Zotero/EndNote citation fields intact.

* **Documentation:** <https://wordx.readthedocs.io/>
* **GitHub Repository:** <https://github.com/QianyeSu/WordX>

## Install

```bash
# Global CLI via npm (macOS arm64/x64, Linux x64/arm64, Windows x64)
npm install -g wordx

# Or run directly without global install
npx wordx --help

# Or via Homebrew on macOS / Linux
brew install QianyeSu/tap/wordx
```

## Quick Start

```bash
# Inspect structure, outline, and paginated paragraphs
wordx outline paper.docx --json
wordx read paper.docx --limit 40 --offset 0

# Surgical Track Changes edit with native OMML math & italic p-value
wordx edit replace-text paper.docx --para id:1A2B3C4D \
  --old "weak trend" --new 'rate $\alpha_k$ (*p* < 0.01)' --track

# Offline Zotero citation injection, OOXML validation & Nature rule linting
wordx cite inject paper.docx --anchor "adaptive solver" --keys ABCD1234 --style nature --track
wordx validate paper.docx --json
wordx lint paper.docx --profile nature --json
```

## Sandboxed MCP Server

WordX ships a built-in zero-dependency stdio MCP server exposing 50 tools for Antigravity, Claude Code, and Cursor:

```json
{
  "mcpServers": {
    "wordx": {
      "command": "wordx",
      "args": [
        "mcp",
        "--allow-dir", "/path/to/manuscripts",
        "--toolset", "core,cite,xref,review,layout",
        "--untrusted-fence"
      ]
    }
  }
}
```

## License

Dual-licensed under MIT OR Apache-2.0.
