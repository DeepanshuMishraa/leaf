"""Exercise the release layout and both installers offline on an Ubuntu runner."""

import contextlib
import io
import json
import os
import shutil
import subprocess
import tarfile
import tempfile
import zipfile
from pathlib import Path

import package


ROOT = Path(__file__).resolve().parents[1]
LINUX = "x86_64-unknown-linux-gnu"
WINDOWS = "x86_64-pc-windows-msvc"

LINKED = """#!/bin/sh
[ "$1" = version ] || exit 2
echo "leaf 1.0.0"
"""
CORE = """#!/usr/bin/env python3
import json, os, sys
from pathlib import Path

args = sys.argv[1:]
state = Path(os.environ["HOME"]) / "profile"
if args == ["version"]:
    print("leaf 1.0.0")
elif args == ["extension", "profile"]:
    if os.getenv("BROKEN_PROFILE"):
        sys.exit(1)
    print(json.loads(state.read_text())[0])
elif args == ["extension", "--help"]:
    print("Usage: leaf extension list")
elif args[:2] == ["extension", "provision"]:
    directory = Path(args[2])
    assert directory.is_absolute() and directory.parent == Path(sys.argv[0]).parent
    if os.getenv("FAIL_PROVISION"):
        sys.exit(1)
    names = sorted(p.stem for p in directory.iterdir())
    state.write_text(json.dumps([args[3], names]))
elif args[:2] == ["extension", "list"]:
    print(json.dumps([{"id": name, "provider": name, "status": "enabled", "enabled": True}
                      for name in json.loads(state.read_text())[1]]))
else:
    sys.exit(2)
"""
CURL = """#!/bin/sh
set -eu
while [ "$1" != "-o" ]; do shift; done
cp "$RELEASE/${3##*/}" "$2"
"""
POWERSHELL = r"""
$ErrorActionPreference = 'Stop'
function Invoke-WebRequest($Uri, $OutFile, [switch]$UseBasicParsing) {
    $path = Join-Path $env:RELEASE ([IO.Path]::GetFileName($Uri))
    if ($OutFile) { Copy-Item -LiteralPath $path -Destination $OutFile }
    else { [pscustomobject]@{ Content = [IO.File]::ReadAllBytes($path) } }
}
function Expand-Archive($LiteralPath, $DestinationPath, [switch]$Force) {
    Microsoft.PowerShell.Archive\Expand-Archive @PSBoundParameters
    chmod +x "$DestinationPath/leaf.exe"
}
Get-Content -Raw -LiteralPath $env:INSTALLER | Invoke-Expression
"""


def executable(path, text):
    path.write_text(text)
    path.chmod(0o755)


def fixtures():
    for name in ("README.md", "LICENSE", "LICENSE.assimp"):
        Path(name).touch()
    Path("stage").mkdir()
    for target in package.TARGETS:
        release = Path("target") / target / "release"
        release.mkdir(parents=True)
        suffix = ".exe" if target == WINDOWS else ""
        executable(Path("stage") / f"leaf{suffix}", LINKED)
        executable(release / f"leaf-core{suffix}", CORE)
        for name in (*package.PROVIDERS, "models", "sim", "unrelated", "board-abcdef"):
            executable(release / f"leaf-{name}{suffix}", name)
        package.package(target)
        path = package.archive(target, "standard")
        if target == WINDOWS:
            with zipfile.ZipFile(path) as archive:
                names = archive.namelist()
        else:
            with tarfile.open(path) as archive:
                assert all(member.isfile() for member in archive)
                names = archive.getnames()
        expected = set(package.PROVIDERS)
        if target != WINDOWS:
            expected.add("models")
        if target.endswith("darwin"):
            expected.add("sim")
        assert sorted(names) == sorted([
            f"leaf{suffix}", "README.md", "LICENSE", "LICENSE.assimp",
            *(f"extensions/{name}{suffix}" for name in expected),
        ])
    provider = package.extension(LINUX, "reader")
    original = provider.read_bytes()
    provider.write_bytes(b"wrong provider")
    with contextlib.redirect_stdout(io.StringIO()):
        try:
            package.verify()
        except SystemExit as error:
            assert provider.name in str(error)
        else:
            raise AssertionError("accepted a corrupted extension")
        provider.write_bytes(original)
        package.verify()
    subprocess.run(["sha256sum", "--quiet", "-c", "SHA256SUMS"], cwd="dist", check=True)
    formula = subprocess.check_output(
        ["sh", ROOT / ".github/homebrew-formula.sh", "1.0.0", "dist/SHA256SUMS"], text=True
    )
    for target in package.TARGETS:
        if target != WINDOWS:
            linked = package.archive(target, "")
            assert linked.name in formula and package.checksum(linked).decode()[:64] in formula
    package.smoke(LINUX, "1.0.0")


def installers(target):
    home = Path.cwd() / f"home {target}"
    home.mkdir()
    env = dict(os.environ, HOME=str(home), RELEASE=str(Path.cwd() / "dist"),
               LEAF_VERSION="1.0.0", LEAF_INSTALL_DIR=str(home / "bin"))
    if target == WINDOWS:
        env.update(PROCESSOR_ARCHITECTURE="AMD64", INSTALLER=str(ROOT / "site/public/install.ps1"))
        command = ["pwsh", "-NoProfile", "-Command", POWERSHELL]
        dest = home / "bin/leaf.exe"
    else:
        executable(home / "curl", CURL)
        env["PATH"] = f"{home}:{env['PATH']}"
        command = ["sh", ROOT / "site/public/install.sh"]
        dest = home / "bin/leaf"

    def install(profile="", error=None, **extra):
        result = subprocess.run(command, env=dict(env, LEAF_PROFILE=profile, **extra),
                                text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        assert (result.returncode != 0) == bool(error), result.stdout
        if error:
            assert error in result.stdout, result.stdout
        assert not list(dest.parent.glob(".leaf-install-*"))

    state = home / "profile"
    install()
    assert json.loads(state.read_text()) == ["standard", sorted(package.profiles(target)["standard"])]
    install("reader")
    assert json.loads(state.read_text()) == ["reader", ["reader"]]
    install("custom")
    install()
    assert json.loads(state.read_text()) == ["custom", []]
    install(error="couldn't read the profile", BROKEN_PROFILE="1")
    assert dest.read_text() == CORE
    executable(dest, LINKED)
    install("invalid", error="LEAF_PROFILE")
    install("reader", error="couldn't install", FAIL_PROVISION="1")
    archive = package.archive(target, "standard")
    archive.write_bytes(b"broken download")
    install("standard", error="doesn't match its published checksum")
    assert dest.read_text() == LINKED
    install()
    assert dest.read_text() == LINKED
    dest.unlink()
    old = home / "old"
    old.mkdir()
    linked = package.archive(target, "")
    shutil.copy(linked, old)
    shutil.copy(f"{linked}.sha256", old / "SHA256SUMS")
    install(RELEASE=str(old))
    assert dest.read_text() == LINKED


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as work:
        os.chdir(work)
        fixtures()
        installers(LINUX)
        installers(WINDOWS)
