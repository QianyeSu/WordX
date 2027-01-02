"use strict";

const assert = require("node:assert/strict");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const test = require("node:test");

const launcher = require("../bin/wordx.js");

function withTempManifest(manifestObj, fn) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "wordx-npm-test-"));
  const manifestPath = path.join(dir, "package.json");
  fs.writeFileSync(manifestPath, JSON.stringify(manifestObj, null, 2), "utf8");
  try {
    return fn(manifestPath);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
}

test("unsupported platform lists Homebrew, GitHub Releases, and Cargo alternatives", () => {
  assert.throws(
    () =>
      launcher.resolveBinary({
        platform: "freebsd",
        arch: "x64"
      }),
    (err) => {
      assert.match(err.message, /unsupported platform "freebsd-x64"/);
      assert.match(err.message, /brew install QianyeSu\/tap\/wordx/);
      assert.match(err.message, /https:\/\/github\.com\/QianyeSu\/WordX\/releases/);
      assert.match(err.message, /cargo install --git https:\/\/github\.com\/QianyeSu\/WordX wordx-cli/);
      return true;
    }
  );
});

test("missing optional package on published release lists reinstall and install alternatives", () => {
  withTempManifest(
    {
      name: "wordx",
      version: "0.2.0",
      optionalDependencies: { "wordx-linux-x64": "0.2.0" }
    },
    (manifestPath) => {
      assert.throws(
        () =>
          launcher.resolveBinary({
            platform: "linux",
            arch: "x64",
            packageJsonPath: manifestPath,
            resolvePkg: () => {
              throw new Error("Cannot find module 'wordx-linux-x64/package.json'");
            }
          }),
        (err) => {
          assert.match(err.message, /missing platform binary package "wordx-linux-x64"/);
          assert.match(err.message, /--no-optional/);
          assert.match(err.message, /npm install -g wordx/);
          assert.match(err.message, /brew install QianyeSu\/tap\/wordx/);
          assert.match(err.message, /https:\/\/github\.com\/QianyeSu\/WordX\/releases/);
          assert.match(err.message, /cargo install --git https:\/\/github\.com\/QianyeSu\/WordX wordx-cli/);
          assert.doesNotMatch(err.message, /0\.0\.0-dev/);
          return true;
        }
      );
    }
  );
});

test("0.0.0-dev source template directs contributors to build from source or run release staging", () => {
  const realManifestPath = path.resolve(__dirname, "..", "package.json");
  assert.equal(launcher.isDevTemplatePackage(realManifestPath, "wordx-linux-x64"), true);

  assert.throws(
    () =>
      launcher.resolveBinary({
        platform: "linux",
        arch: "x64",
        packageJsonPath: realManifestPath,
        resolvePkg: () => {
          throw new Error("Cannot find module 'wordx-linux-x64/package.json'");
        }
      }),
    (err) => {
      assert.match(err.message, /0\.0\.0-dev/);
      assert.match(err.message, /cargo build --release -p wordx-cli/);
      assert.match(err.message, /stage_npm\.py/);
      assert.match(err.message, /brew install QianyeSu\/tap\/wordx/);
      assert.match(err.message, /https:\/\/github\.com\/QianyeSu\/WordX\/releases/);
      return true;
    }
  );
});

test("spawnSync ENOENT on Linux mentions musl/Alpine glibc incompatibility", () => {
  const messages = [];
  const enoent = Object.assign(new Error("spawnSync /fake/wordx ENOENT"), { code: "ENOENT" });
  const outcome = launcher.run({
    platform: "linux",
    arch: "x64",
    args: ["--version"],
    resolvePkg: () => "/fake/node_modules/wordx-linux-x64/package.json",
    spawnSync: () => ({ error: enoent }),
    stderr: (msg) => messages.push(msg)
  });

  assert.equal(outcome.status, 1);
  assert.equal(messages.length, 1);
  assert.match(messages[0], /ENOENT/);
  assert.match(messages[0], /musl/i);
  assert.match(messages[0], /Alpine/i);
  assert.match(messages[0], /glibc/i);
  assert.match(messages[0], /cargo install --git https:\/\/github\.com\/QianyeSu\/WordX wordx-cli/);
});

test("spawnSync EACCES suggests checking executable permissions", () => {
  const messages = [];
  const eacces = Object.assign(new Error("spawnSync /fake/wordx EACCES"), { code: "EACCES" });
  const outcome = launcher.run({
    platform: "darwin",
    arch: "arm64",
    args: ["--version"],
    resolvePkg: () => "/fake/node_modules/wordx-darwin-arm64/package.json",
    spawnSync: () => ({ error: eacces }),
    stderr: (msg) => messages.push(msg)
  });

  assert.equal(outcome.status, 1);
  assert.equal(messages.length, 1);
  assert.match(messages[0], /EACCES/);
  assert.match(messages[0], /chmod \+x/);
  assert.match(messages[0], /executable permissions/i);
});

test("run forwards arguments and exit status when binary executes cleanly", () => {
  let captured = null;
  const outcome = launcher.run({
    platform: "darwin",
    arch: "arm64",
    args: ["validate", "paper.docx", "--json"],
    resolvePkg: () => "/fake/node_modules/wordx-darwin-arm64/package.json",
    spawnSync: (binPath, args, opts) => {
      captured = { binPath, args, opts };
      return { status: 0 };
    },
    stderr: () => {
      throw new Error("unexpected stderr output");
    }
  });

  assert.equal(outcome.status, 0);
  assert.deepEqual(captured, {
    binPath: path.join("/fake/node_modules/wordx-darwin-arm64", "bin/wordx"),
    args: ["validate", "paper.docx", "--json"],
    opts: { stdio: "inherit" }
  });
});
