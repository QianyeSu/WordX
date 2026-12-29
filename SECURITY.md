# Security Policy

## Supported Versions

Security fixes and vulnerability patches are applied to the latest minor release series on `main`.

| Version | Supported |
| --- | --- |
| `0.2.x` | Yes |
| `< 0.2.0` | No |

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

## Verifying Release Provenance

Official WordX release binaries (`.tar.gz` and `.zip` archives) and `SHA256SUMS.txt` are signed with GitHub Artifact Attestations (SLSA build provenance) during the GitHub Actions release workflow.

### GitHub Releases

After downloading a release archive or `SHA256SUMS.txt` from [GitHub Releases](https://github.com/QianyeSu/WordX/releases), verify its build provenance with the [GitHub CLI](https://cli.github.com/):

```bash
gh attestation verify wordx-v<VERSION>-<TARGET>.tar.gz --repo QianyeSu/WordX
gh attestation verify SHA256SUMS.txt --repo QianyeSu/WordX
```

(On Windows, pass the downloaded `.zip` archive filename instead of `.tar.gz`.)

### Homebrew

Homebrew formulas in `QianyeSu/homebrew-tap` download the official GitHub Release tarballs. You can verify the cached tarball directly against `QianyeSu/WordX`:

```bash
gh attestation verify "$(brew --cache QianyeSu/tap/wordx)" --repo QianyeSu/WordX
```

### npm

Packages published to npm (`wordx` and its platform packages) include npm OIDC provenance statements and can be audited with `npm audit signatures`.
