#!/usr/bin/env node
"use strict";

const { spawnSync } = require("node:child_process");
const fs = require("node:fs");
const path = require("node:path");

const PLATFORM_MAP = {
  "darwin-arm64": { pkg: "wordx-darwin-arm64", bin: "bin/wordx" },
  "darwin-x64": { pkg: "wordx-darwin-x64", bin: "bin/wordx" },
  "linux-x64": { pkg: "wordx-linux-x64", bin: "bin/wordx" },
  "linux-arm64": { pkg: "wordx-linux-arm64", bin: "bin/wordx" },
  "win32-x64": { pkg: "wordx-win32-x64", bin: "bin/wordx.exe" }
};

const HOMEBREW_CMD = "brew install QianyeSu/tap/wordx";
const RELEASES_URL = "https://github.com/QianyeSu/WordX/releases";
const CARGO_CMD = "cargo install --git https://github.com/QianyeSu/WordX wordx-cli";

function formatInstallAlternatives() {
  return [
    `  - Homebrew: ${HOMEBREW_CMD}`,
    `  - GitHub Releases: ${RELEASES_URL}`,
    `  - Cargo (from source): ${CARGO_CMD}`
  ].join("\n");
}

function isDevTemplatePackage(packageJsonPath, targetPkg) {
  try {
    const raw = fs.readFileSync(packageJsonPath, "utf8");
    const manifest = JSON.parse(raw);
    if (manifest.version === "0.0.0-dev") {
      return true;
    }
    const optDeps = manifest.optionalDependencies;
    if (optDeps && targetPkg && optDeps[targetPkg] === "0.0.0-dev") {
      return true;
    }
  } catch {
    // Ignore unreadable manifest and fall back to standard missing-package guidance.
  }
  return false;
}

function resolveBinary(options = {}) {
  const platform = options.platform ?? process.platform;
  const arch = options.arch ?? process.arch;
  const resolvePkg = options.resolvePkg ?? ((specifier) => require.resolve(specifier));
  const packageJsonPath =
    options.packageJsonPath ?? path.resolve(__dirname, "..", "package.json");

  const key = `${platform}-${arch}`;
  const target = PLATFORM_MAP[key];
  if (!target) {
    throw new Error(
      `wordx: unsupported platform "${key}". Supported targets: ${Object.keys(PLATFORM_MAP).join(", ")}.\n` +
        "Install via an alternative method:\n" +
        formatInstallAlternatives()
    );
  }

  let pkgJsonPath;
  try {
    pkgJsonPath = resolvePkg(`${target.pkg}/package.json`);
  } catch (err) {
    if (isDevTemplatePackage(packageJsonPath, target.pkg)) {
      throw new Error(
        `wordx: cannot resolve platform binary package "${target.pkg}" from the unstaged 0.0.0-dev template in npm/wordx/package.json.\n` +
          "Contributors developing WordX locally should build from source or run release staging:\n" +
          "  - Build from source: cargo build --release -p wordx-cli (or cargo install --path crates/wordx-cli)\n" +
          "  - Stage npm packages: python3 tools/release/stage_npm.py --version <VERSION> --dist-dir <DIST_DIR> --out-dir <OUT_DIR>\n" +
          "Or install a published release:\n" +
          formatInstallAlternatives() +
          `\nDetails: ${err.message}`
      );
    }

    throw new Error(
      `wordx: missing platform binary package "${target.pkg}" for ${key}.\n` +
        "If you installed with --no-optional / --omit=optional, reinstall without skipping optionalDependencies:\n" +
        "  npm install -g wordx\n" +
        "On Linux musl systems (such as Alpine Linux), npm skips glibc platform packages; use an alternative install method:\n" +
        formatInstallAlternatives() +
        `\nDetails: ${err.message}`
    );
  }

  return path.join(path.dirname(pkgJsonPath), target.bin);
}

function formatSpawnError(binPath, err, platform = process.platform) {
  const code = err && err.code;
  if (code === "ENOENT" && platform === "linux") {
    return (
      `wordx: failed to launch ${binPath} (ENOENT): ${err.message}\n` +
      "On Linux, ENOENT on an existing binary usually indicates a missing glibc dynamic loader on a musl system (such as Alpine Linux). Prebuilt Linux npm packages target glibc.\n" +
      "Install via an alternative method:\n" +
      formatInstallAlternatives()
    );
  }
  if (code === "ENOENT") {
    return (
      `wordx: failed to launch ${binPath} (ENOENT): ${err.message}\n` +
      "The platform binary could not be found. Reinstall with `npm install -g wordx` or install via:\n" +
      formatInstallAlternatives()
    );
  }
  if (code === "EACCES") {
    return (
      `wordx: failed to launch ${binPath} (EACCES): ${err.message}\n` +
      "Permission denied when executing the wordx binary. Check executable permissions:\n" +
      `  chmod +x "${binPath}"\n` +
      "Or reinstall with `npm install -g wordx` or via:\n" +
      formatInstallAlternatives()
    );
  }
  return (
    `wordx: failed to launch ${binPath}: ${err.message}\n` +
    "Install via an alternative method:\n" +
    formatInstallAlternatives()
  );
}

function run(options = {}) {
  const args = options.args ?? process.argv.slice(2);
  const platform = options.platform ?? process.platform;
  const spawn = options.spawnSync ?? spawnSync;
  const stderr = options.stderr ?? ((msg) => console.error(msg));

  let binPath;
  try {
    binPath = resolveBinary(options);
  } catch (err) {
    stderr(err.message);
    return { status: 1 };
  }

  const result = spawn(binPath, args, { stdio: "inherit" });
  if (result.error) {
    stderr(formatSpawnError(binPath, result.error, platform));
    return { status: 1 };
  }

  if (result.signal) {
    return { signal: result.signal };
  }

  return { status: result.status ?? 1 };
}

if (require.main === module) {
  const outcome = run();
  if (outcome.signal) {
    process.kill(process.pid, outcome.signal);
  }
  process.exit(outcome.status ?? 1);
}

module.exports = {
  PLATFORM_MAP,
  HOMEBREW_CMD,
  RELEASES_URL,
  CARGO_CMD,
  formatInstallAlternatives,
  isDevTemplatePackage,
  resolveBinary,
  formatSpawnError,
  run
};
