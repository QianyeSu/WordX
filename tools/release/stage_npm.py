#!/usr/bin/env python3
"""Stage the root `wordx` npm package and 5 native binary sub-packages from release archives."""

import sys

sys.dont_write_bytecode = True

import argparse
import json
import pathlib
import shutil
import stat
import tarfile
import zipfile

REPO_URL = "git+https://github.com/QianyeSu/WordX.git"
HOMEPAGE_URL = "https://wordx.readthedocs.io/"
BUGS_URL = "https://github.com/QianyeSu/WordX/issues"
LICENSE_EXPR = "MIT OR Apache-2.0"

PLATFORM_TARGETS = [
    {
        "triple": "aarch64-apple-darwin",
        "archive_ext": "tar.gz",
        "pkg": "wordx-darwin-arm64",
        "os": ["darwin"],
        "cpu": ["arm64"],
        "libc": None,
        "bin_name": "wordx",
    },
    {
        "triple": "x86_64-apple-darwin",
        "archive_ext": "tar.gz",
        "pkg": "wordx-darwin-x64",
        "os": ["darwin"],
        "cpu": ["x64"],
        "libc": None,
        "bin_name": "wordx",
    },
    {
        "triple": "x86_64-unknown-linux-gnu",
        "archive_ext": "tar.gz",
        "pkg": "wordx-linux-x64",
        "os": ["linux"],
        "cpu": ["x64"],
        "libc": ["glibc"],
        "bin_name": "wordx",
    },
    {
        "triple": "aarch64-unknown-linux-gnu",
        "archive_ext": "tar.gz",
        "pkg": "wordx-linux-arm64",
        "os": ["linux"],
        "cpu": ["arm64"],
        "libc": ["glibc"],
        "bin_name": "wordx",
    },
    {
        "triple": "x86_64-pc-windows-msvc",
        "archive_ext": "zip",
        "pkg": "wordx-win32-x64",
        "os": ["win32"],
        "cpu": ["x64"],
        "libc": None,
        "bin_name": "wordx.exe",
    },
]


def extract_binary(archive_path: pathlib.Path, archive_ext: str, bin_name: str, dest: pathlib.Path) -> None:
    """Extract the target binary (`wordx` or `wordx.exe`) from a release archive."""
    if not archive_path.is_file():
        raise FileNotFoundError(f"missing release archive: {archive_path}")

    dest.parent.mkdir(parents=True, exist_ok=True)
    if archive_ext == "tar.gz":
        with tarfile.open(archive_path, "r:gz") as tf:
            members = [m for m in tf.getmembers() if m.isfile() and pathlib.PurePosixPath(m.name).name == bin_name]
            if len(members) != 1:
                raise RuntimeError(f"expected exactly 1 '{bin_name}' in {archive_path}, found {len(members)}")
            extracted = tf.extractfile(members[0])
            if extracted is None:
                raise RuntimeError(f"failed to extract {members[0].name} from {archive_path}")
            with extracted:
                dest.write_bytes(extracted.read())
        dest.chmod(0o755)
    elif archive_ext == "zip":
        with zipfile.ZipFile(archive_path, "r") as zf:
            names = [n for n in zf.namelist() if not n.endswith("/") and pathlib.PurePosixPath(n).name == bin_name]
            if len(names) != 1:
                raise RuntimeError(f"expected exactly 1 '{bin_name}' in {archive_path}, found {len(names)}")
            dest.write_bytes(zf.read(names[0]))
    else:
        raise ValueError(f"unsupported archive extension: {archive_ext}")


def copy_licenses(repo_root: pathlib.Path, pkg_dir: pathlib.Path) -> None:
    """Copy workspace dual-license files into each staged npm package directory."""
    for name in ("LICENSE-MIT", "LICENSE-APACHE"):
        src = repo_root / name
        if not src.is_file():
            raise FileNotFoundError(f"missing license file: {src}")
        shutil.copy2(src, pkg_dir / name)


def stage_platform_package(
    spec: dict,
    version: str,
    dist_dir: pathlib.Path,
    out_dir: pathlib.Path,
    repo_root: pathlib.Path,
) -> pathlib.Path:
    """Create a staged platform binary package under `out_dir/<pkg>`."""
    archive_path = dist_dir / f"wordx-v{version}-{spec['triple']}.{spec['archive_ext']}"
    pkg_dir = out_dir / spec["pkg"]
    bin_dest = pkg_dir / "bin" / spec["bin_name"]
    extract_binary(archive_path, spec["archive_ext"], spec["bin_name"], bin_dest)
    copy_licenses(repo_root, pkg_dir)

    meta = {
        "name": spec["pkg"],
        "version": version,
        "description": f"Prebuilt {spec['triple']} native binary for wordx.",
        "license": LICENSE_EXPR,
        "homepage": HOMEPAGE_URL,
        "repository": {"type": "git", "url": REPO_URL},
        "bugs": {"url": BUGS_URL},
        "os": spec["os"],
        "cpu": spec["cpu"],
        "preferUnplugged": True,
        "files": ["bin/", "LICENSE-MIT", "LICENSE-APACHE"],
    }
    if spec["libc"]:
        meta["libc"] = spec["libc"]

    (pkg_dir / "package.json").write_text(json.dumps(meta, indent=2) + "\n", encoding="utf-8")
    return pkg_dir


def stage_root_package(version: str, out_dir: pathlib.Path, repo_root: pathlib.Path) -> pathlib.Path:
    """Stage the main `wordx` wrapper package under `out_dir/wordx`."""
    src_dir = repo_root / "npm" / "wordx"
    if not src_dir.is_dir():
        raise FileNotFoundError(f"missing npm template directory: {src_dir}")

    pkg_dir = out_dir / "wordx"
    if pkg_dir.exists():
        shutil.rmtree(pkg_dir)
    shutil.copytree(src_dir, pkg_dir)
    copy_licenses(repo_root, pkg_dir)

    pkg_json_path = pkg_dir / "package.json"
    meta = json.loads(pkg_json_path.read_text(encoding="utf-8"))
    meta["version"] = version
    opt_deps = meta.get("optionalDependencies", {})
    for spec in PLATFORM_TARGETS:
        opt_deps[spec["pkg"]] = version
    meta["optionalDependencies"] = opt_deps
    pkg_json_path.write_text(json.dumps(meta, indent=2) + "\n", encoding="utf-8")

    launcher = pkg_dir / "bin" / "wordx.js"
    mode = launcher.stat().st_mode
    launcher.chmod(mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
    return pkg_dir


def main() -> int:
    parser = argparse.ArgumentParser(description="Stage npm packages for WordX release.")
    parser.add_argument("--version", required=True, help="Semver release version without leading v (e.g. 0.1.0)")
    parser.add_argument("--dist-dir", required=True, type=pathlib.Path, help="Directory holding release archives")
    parser.add_argument("--out-dir", required=True, type=pathlib.Path, help="Output directory for staged npm packages")
    parser.add_argument("--repo-root", default=".", type=pathlib.Path, help="Repository root directory")
    args = parser.parse_args()

    repo_root = args.repo_root.resolve()
    dist_dir = args.dist_dir.resolve()
    out_dir = args.out_dir.resolve()
    out_dir.mkdir(parents=True, exist_ok=True)

    staged = []
    for spec in PLATFORM_TARGETS:
        pkg_dir = stage_platform_package(spec, args.version, dist_dir, out_dir, repo_root)
        staged.append(pkg_dir.name)

    root_dir = stage_root_package(args.version, out_dir, repo_root)
    staged.append(root_dir.name)
    print(f"NPM_STAGE_OK version={args.version} packages={','.join(staged)}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
