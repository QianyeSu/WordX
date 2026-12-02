# Security Policy

## Supported Versions

Security fixes and vulnerability patches are applied to the latest minor release series on `main`.

| Version | Supported |
| --- | --- |
| `0.1.x` | Yes |
| `< 0.1.0` | No |

## Reporting a Vulnerability

Please **do not** report security vulnerabilities through public GitHub issues, discussions, or pull requests.

Instead, report vulnerabilities privately through [GitHub Security Advisories](https://github.com/QianyeSu/WordX/security/advisories/new) so we can investigate and prepare a coordinated fix before public disclosure.

When submitting a report, please include as much of the following information as possible:

- Affected `wordx` version (`wordx --version`) and installation method (`cargo`, `npm`, `brew`, or GitHub Release binary)
- Operating system and architecture
- Minimal reproduction steps or sample `.docx` / MCP payload demonstrating the issue
- Expected vs. actual behavior and potential security impact (for example, path traversal, ZIP bomb / resource exhaustion, XML external entity / parser abuse, or unintended process execution)

## Disclosure Process

1. Maintainers acknowledge receipt and evaluate severity and affected versions.
2. A fix is developed and validated in private alongside a regression test.
3. A patched release is published and an advisory is disclosed with credit to the reporter if desired.
