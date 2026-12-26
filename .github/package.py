"""Build and smoke-test one target's release files, or verify the merged release."""

import hashlib
import json
import os
import shlex
import shutil
import subprocess
import sys
import tarfile
import tempfile
import zipfile
from pathlib import Path


DIST = Path("dist")
COMPLETIONS = Path("completions")
TARGETS = (
    "aarch64-apple-darwin",
    "x86_64-apple-darwin",
    "aarch64-unknown-linux-gnu",
    "x86_64-unknown-linux-gnu",
    "x86_64-pc-windows-msvc",
)
PROVIDERS = (
    "reader", "office", "board", "git", "diff", "review", "plan", "pr",
    "browser", "design", "audio", "sheets", "sqlite", "postgres", "agents", "sponsors",
)


def profiles(target):
    standard = PROVIDERS
    if "windows" not in target:
        standard += ("models",)
    if target.endswith("-apple-darwin"):
        standard += ("sim",)
    return {"core": (), "reader": ("reader",), "standard": standard}


def archive(target, kind):
    suffix = "zip" if "windows" in target else "tar.gz"
    prefix = f"leaf-{kind}" if kind else "leaf"
    return DIST / f"{prefix}-{target}.{suffix}"


def extension(target, name):
    suffix = ".exe" if "windows" in target else ""
    return DIST / f"leaf-extension-{name}-{target}{suffix}"


def checksum(path):
    sha = hashlib.sha256()
    with path.open("rb") as file:
        for block in iter(lambda: file.read(1024 * 1024), b""):
            sha.update(block)
    return f"{sha.hexdigest()}  {path.name}\n".encode("ascii")


def package(target):
    DIST.mkdir(exist_ok=True)
    release = Path("target") / target / "release"
    suffix = ".exe" if "windows" in target else ""
    binary = "leaf" + suffix
    docs = {name: Path(name) for name in ("README.md", "LICENSE", "LICENSE.assimp")}
    docs |= {path.as_posix(): path for path in sorted(COMPLETIONS.iterdir())}
    for name in profiles(target)["standard"]:
        source = release / f"leaf-{name}{suffix}"
        if source.is_symlink() or not source.is_file():
            sys.exit(f"Missing regular provider executable: {source}")
        path = extension(target, name)
        shutil.copy(source, path)
        Path(f"{path}.sha256").write_bytes(checksum(path))

    for kind, providers in {"": (), **profiles(target)}.items():
        host = release / f"leaf-core{suffix}" if kind else Path("stage") / binary
        files = {binary: host, **docs}
        for name in providers:
            files[f"extensions/{name}{suffix}"] = extension(target, name)
        path = archive(target, kind)
        if suffix:
            with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as out:
                for name, source in files.items():
                    out.write(source, name)
        else:
            with tarfile.open(path, "w:gz", dereference=True, compresslevel=6) as out:
                for name, source in files.items():
                    out.add(source, name, recursive=False)
        Path(f"{path}.sha256").write_bytes(checksum(path))


def check_completions(target):
    for kind in ("", *profiles(target)):
        path = archive(target, kind)
        with tempfile.TemporaryDirectory() as root:
            shutil.unpack_archive(path, root)
            for source in COMPLETIONS.iterdir():
                if not Path(root, source).is_file():
                    sys.exit(f"{path}: missing {source}")


def smoke(target, version):
    for kind, providers in profiles(target).items():
        path = archive(target, kind)
        print(f"Checking {path}", flush=True)
        with tempfile.TemporaryDirectory() as work:
            home = Path(work).resolve()
            env = dict(
                os.environ,
                HOME=str(home),
                USERPROFILE=str(home),
                APPDATA=str(home / "roaming"),
                LOCALAPPDATA=str(home / "local"),
                XDG_DATA_HOME=str(home / "data"),
                XDG_CONFIG_HOME=str(home / "config"),
            )
            root = home / "package"
            shutil.unpack_archive(path, root)
            binary = root / ("leaf.exe" if "windows" in target else "leaf")
            command = [*shlex.split(env.get("RUN", "")), binary]

            def run(*args):
                return subprocess.check_output(
                    [*command, *args], cwd=home, env=env, text=True,
                    stdin=subprocess.DEVNULL, timeout=60,
                ).strip()

            if run("version") != f"leaf {version}":
                sys.exit(f"Expected leaf {version} in {path}")
            profile = "custom" if kind == "core" else kind
            directory = root / "extensions"
            directory.mkdir(exist_ok=True)
            run("extension", "provision", directory, profile)
            shutil.rmtree(directory)
            installed = json.loads(run("extension", "list", "--installed", "--json"))
            found = {item["provider"] for item in installed}
            if found != set(providers):
                sys.exit(f"{path}: expected providers {providers}, got {installed}")
            if kind == "standard":
                supported = json.loads(run("extension", "list", "--offline", "--json"))
                expected = {item["id"] for item in supported if item["status"] != "unsupported"}
            else:
                expected = set(providers)
            if {item["id"] for item in installed if item["enabled"]} != expected:
                sys.exit(f"{path}: expected enabled features {expected}, got {installed}")


def verify():
    assets = set()
    for target in TARGETS:
        for kind in ("", *profiles(target)):
            assets.add(archive(target, kind))
        for name in profiles(target)["standard"]:
            assets.add(extension(target, name))
    expected = assets | {Path(f"{path}.sha256") for path in assets}
    actual = set(DIST.iterdir())
    if expected != actual:
        sys.exit(f"Missing: {expected - actual}. Unexpected: {actual - expected}.")
    sums = bytearray()
    for path in sorted(assets):
        digest = checksum(path)
        if Path(f"{path}.sha256").read_bytes() != digest:
            sys.exit(f"Wrong checksum or file name for {path}")
        sums.extend(digest)
        print(f"{path.name}: {path.stat().st_size:,} bytes")
    (DIST / "SHA256SUMS").write_bytes(sums)


if __name__ == "__main__":
    if sys.argv[1:] == ["verify"]:
        verify()
    elif sys.argv[1:] == ["build"]:
        target = os.environ["TARGET"]
        package(target)
        check_completions(target)
        smoke(target, os.environ["VERSION"])
    else:
        sys.exit("Usage: python3 .github/package.py build|verify")
