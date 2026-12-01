#!/usr/bin/env node
"use strict";

const { spawnSync } = require("node:child_process");
const path = require("node:path");

const PLATFORM_MAP = {
  "darwin-arm64": { pkg: "wordx-darwin-arm64", bin: "bin/wordx" },
  "darwin-x64": { pkg: "wordx-darwin-x64", bin: "bin/wordx" },
  "linux-x64": { pkg: "wordx-linux-x64", bin: "bin/wordx" },
  "linux-arm64": { pkg: "wordx-linux-arm64", bin: "bin/wordx" },
  "win32-x64": { pkg: "wordx-win32-x64", bin: "bin/wordx.exe" }
};

function resolveBinary() {
  const key = `${process.platform}-${process.arch}`;
  const target = PLATFORM_MAP[key];
  if (!target) {
    console.error(
      `wordx: unsupported platform "${key}". Supported targets: ${Object.keys(PLATFORM_MAP).join(", ")}.\n` +
        "Build from source with Cargo: cargo install --git https://github.com/QianyeSu/WordX wordx-cli"
    );
    process.exit(1);
  }

  let pkgJsonPath;
  try {
    pkgJsonPath = require.resolve(`${target.pkg}/package.json`);
  } catch (err) {
    console.error(
      `wordx: missing platform binary package "${target.pkg}" for ${key}.\n` +
        "If you installed with --no-optional / --omit=optional, reinstall without skipping optionalDependencies:\n" +
        "  npm install -g wordx\n" +
        `Details: ${err.message}`
    );
    process.exit(1);
  }

  return path.join(path.dirname(pkgJsonPath), target.bin);
}

const binPath = resolveBinary();
const result = spawnSync(binPath, process.argv.slice(2), { stdio: "inherit" });

if (result.error) {
  console.error(`wordx: failed to launch ${binPath}: ${result.error.message}`);
  process.exit(1);
}

if (result.signal) {
  process.kill(process.pid, result.signal);
}

process.exit(result.status ?? 1);
