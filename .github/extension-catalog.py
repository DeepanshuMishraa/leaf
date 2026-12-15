"""Validate extensions/community without importing, running or downloading extensions.

python3 -I .github/extension-catalog.py [--base PATH_TO_PREVIOUS_CHECKOUT]
On a trusted push, --sign FILE writes the signed catalog for the checked-out commit.
"""

import argparse
import base64
import hashlib
import json
import math
import os
import re
import subprocess
import tempfile
import time
import tomllib
from pathlib import Path
from urllib.parse import urlsplit

REPO = "DeepanshuMishraa/leaf"
COMMUNITY = Path("extensions/community")
UNIX_TARGETS = (
    "x86_64-unknown-linux-gnu",
    "aarch64-unknown-linux-gnu",
    "x86_64-apple-darwin",
    "aarch64-apple-darwin",
)
TARGETS = (*UNIX_TARGETS, "x86_64-pc-windows-msvc")
RESERVED = {
    "reader", "docs", "git", "diff", "review", "plan", "pr", "board", "browser", "design", "sim",
    "audio", "models", "sqlite", "postgres", "sheets", "office", "pictures", "web", "aloud",
    "translate", "agent", "agents", "ask", "hook", "hooks", "comments", "play", "simulator",
    "whiteboard", "voice", "voices", "config", "font", "ui", "open", "help", "rex", "plugin",
    "extension", "version", "upgrade", "sponsor", "sponsors", "update", "skill", "skills", "core",
    "standard", "custom"
}
MAX_ARTIFACT = 64 * 1024 * 1024
WINDOWS_DEVICE = re.compile(r"(?:con|aux|nul|prn|com[1-9]|lpt[1-9])", re.IGNORECASE)


def require(condition, message):
    if not condition:
        raise ValueError(message)


def fields(table, required, optional=()):
    require(isinstance(table, dict), "expected a table")
    missing = set(required) - table.keys()
    extra = table.keys() - set(required) - set(optional)
    require(not missing, f"missing fields: {sorted(missing)}")
    require(not extra, f"unknown fields: {sorted(extra)}")


def text(value, label):
    require(isinstance(value, str) and value.strip() and value.isprintable(),
            f"{label} must be non-empty text without control characters")
    return value


def version(value):
    part = r"(0|[1-9][0-9]{0,9})"
    match = re.fullmatch(rf"{part}\.{part}\.{part}", text(value, "version"))
    require(match, "expected a version like 1.0.0")
    numbers = tuple(map(int, match.groups()))
    require(max(numbers) < 2**32, "version components must fit in 32 bits")
    return numbers


def https(value, label):
    url = urlsplit(text(value, label))
    host = r"(?:[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?\.)+[a-zA-Z]{2,63}"
    require(
        value.startswith("https://") and value.isascii() and len(value) <= 2048
        and re.fullmatch(host, url.netloc)
        and not any(c in value for c in "\\ ?#")
        and not set(url.path.split("/")) & {".", ".."},
        f"{label} must be an HTTPS URL without credentials, a query or a fragment",
    )
    return url


def setting(key, spec):
    require(re.fullmatch(r"[a-z][a-z0-9_-]{0,63}", key), f"invalid setting name {key!r}")
    fields(spec, ("type", "default"), ("description", "choices", "min", "max"))
    if "description" in spec:
        text(spec["description"], f"{key}.description")
    kind, default = spec["type"], spec["default"]
    if kind == "string":
        require(isinstance(default, str) and default.isprintable(), f"{key} needs a string default")
        if "choices" in spec:
            choices = spec["choices"]
            require(isinstance(choices, list) and all(isinstance(c, str) and c.isprintable()
                                                     for c in choices)
                    and default in choices and len(set(choices)) == len(choices),
                    f"{key} needs distinct string choices including its default")
    elif kind == "boolean":
        require(type(default) is bool, f"{key} needs a boolean default")
    elif kind in ("integer", "number"):
        for field in ("default", "min", "max"):
            value = spec.get(field, default)
            require((type(value) is int and -(2**63) <= value < 2**63)
                    or (kind == "number" and type(value) is float and math.isfinite(value)),
                    f"{key}.{field} must be a finite {kind}")
        require(spec.get("min", default) <= default <= spec.get("max", default),
                f"{key} default is outside its range")
    else:
        raise ValueError(f"unknown type for {key}")
    require(kind == "string" or "choices" not in spec, "only strings have choices")
    require(kind in ("integer", "number") or not {"min", "max"} & spec.keys(),
            "only numbers have bounds")


def manifest_fields(manifest):
    fields(manifest, ("id", "version", "author", "description", "api", "executable"), ("settings",))
    name = text(manifest["id"], "id")
    require(re.fullmatch(r"[a-z][a-z0-9-]{0,63}", name) and name not in RESERVED
            and not WINDOWS_DEVICE.fullmatch(name),
            f"invalid or reserved extension id {name!r}")
    version(manifest["version"])
    text(manifest["author"], "author")
    text(manifest["description"], "description")
    require(type(manifest["api"]) is int and manifest["api"] == 1, "expected api = 1")
    executable = text(manifest["executable"], "executable")
    require(re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9_.-]{0,127}", executable)
            and not executable.endswith(".")
            and executable.lower() not in ("extension.toml", "listing.toml")
            and not WINDOWS_DEVICE.fullmatch(executable.split(".")[0]),
            "executable must be a single safe file name")
    settings = manifest.get("settings", {})
    require(isinstance(settings, dict), "settings must be a table")
    for key, spec in settings.items():
        setting(key, spec)


def external_artifacts(artifacts, release):
    require(isinstance(artifacts, dict) and artifacts, "expected at least one artifact")
    pins = {}
    for target, artifact in artifacts.items():
        require(target in TARGETS, f"unsupported target {target!r}")
        fields(artifact, ("url", "sha256", "bytes"))
        digest = text(artifact["sha256"], "sha256")
        require(re.fullmatch(r"[a-f0-9]{64}", digest), "expected a lowercase SHA-256 digest")
        size = artifact["bytes"]
        require(type(size) is int and 0 < size <= MAX_ARTIFACT, "invalid artifact size")
        url = https(artifact["url"], "artifact URL")
        require(pins.setdefault(url, (digest, size)) == (digest, size),
                "one URL cannot have different hashes or sizes")
        parts = url.path.split("/")
        if url.hostname == "raw.githubusercontent.com":
            pinned = len(parts) >= 5 and re.fullmatch("[0-9a-f]{40}", parts[3])
        else:
            pinned = (digest in parts or any(re.fullmatch("[0-9a-f]{40}", p) for p in parts)
                      or re.search(rf"[/_-]v?{re.escape(release)}(?=$|[/_-]|\.[^0-9])", url.path))
        require(pinned and parts[-1] and "%" not in url.path
                and not {"main", "master", "latest", "HEAD"} & set(parts),
                "artifact URL must pin the release version, full commit or digest")


def read_file(path, limit):
    require(not path.is_symlink() and path.is_file(), f"{path.name!r} must be a regular file")
    require(0 < path.stat().st_size <= limit, f"invalid size for {path.name!r}")
    return path.read_bytes()


def read_toml(path):
    return tomllib.loads(read_file(path, 64 * 1024).decode("utf-8"))


def read_record(folder, commit):
    manifest = read_toml(folder / "extension.toml")
    manifest_fields(manifest)
    listing = read_toml(folder / "listing.toml")
    fields(listing, ("source", "support", "license"), ("withdrawn", "deprecated", "artifacts"))
    https(listing["source"], "source")
    https(listing["support"], "support")
    text(listing["license"], "license")
    deprecated = listing.setdefault("deprecated", False)
    require(type(deprecated) is bool, "deprecated must be a boolean")
    withdrawn = listing.setdefault("withdrawn", [])
    require(isinstance(withdrawn, list), "withdrawn must be an array of versions")
    for old in withdrawn:
        require(version(old) <= version(manifest["version"]), "cannot withdraw a future version")
    require(len(set(withdrawn)) == len(withdrawn), "duplicate withdrawal")

    expected = {"extension.toml", "listing.toml"}
    if "artifacts" in listing:
        external_artifacts(listing["artifacts"], manifest["version"])
    else:
        script = folder / manifest["executable"]
        expected.add(script.name)
        data = read_file(script, MAX_ARTIFACT)
        require(data.startswith(b"#!") and b"\x00" not in data and os.access(script, os.X_OK),
                "the script needs a shebang and executable permissions")
        data.decode("utf-8")
        path = COMMUNITY / manifest["id"] / script.name
        artifact = {
            "url": f"https://raw.githubusercontent.com/{REPO}/{commit}/{path.as_posix()}",
            "sha256": hashlib.sha256(data).hexdigest(),
            "bytes": len(data),
        }
        listing["artifacts"] = dict.fromkeys(UNIX_TARGETS, artifact)
    require({p.name for p in folder.iterdir()} == expected, "unexpected files in extension directory")
    return {"manifest": manifest, **listing}


def records(root, commit):
    directory = root / COMMUNITY
    require(not directory.parent.is_symlink() and not directory.is_symlink(),
            "extensions/community cannot contain symlinks")
    entries = {}
    if not directory.exists():
        return entries
    for folder in sorted(directory.iterdir()):
        try:
            require(not folder.is_symlink() and folder.is_dir(), "expected an extension directory")
            entry = read_record(folder, commit)
            name = entry["manifest"]["id"]
            require(name not in entries, "duplicate extension id")
            require(name == folder.name, "extension id must match its directory")
            entries[name] = entry
        except ValueError as error:
            raise ValueError(f"{folder.name!r}: {error}") from error
    return entries


def check_updates(previous, current):
    for name, old in previous.items():
        require(name in current, f"{name}: deprecate or withdraw instead of removing the listing")
        new = current[name]
        before, after = old["manifest"], new["manifest"]
        require(before["author"] == after["author"] and old["source"] == new["source"],
                f"{name}: author and source cannot change")
        require(set(old["withdrawn"]) <= set(new["withdrawn"]), f"{name}: withdrawals are permanent")
        require(version(before["version"]) <= version(after["version"]), f"{name}: version decreased")
        if before["version"] == after["version"]:
            require(all(old[key] == new[key] for key in ("manifest", "artifacts", "license")),
                    f"{name}: bump the version before changing this release")


def encode(value):
    return json.dumps(value, ensure_ascii=False, allow_nan=False, separators=(",", ":")).encode()


def sign(payload, key, public):
    der = subprocess.run(
        ["openssl", "pkey", "-pubout", "-outform", "DER"], input=key, capture_output=True, check=True,
    ).stdout
    ed25519_spki = bytes.fromhex("302a300506032b6570032100")
    require(len(public) == 32 and der == ed25519_spki + public,
            "signing key does not match LEAF_EXTENSION_PUBLIC_KEY")
    with tempfile.NamedTemporaryFile() as message:
        message.write(payload)
        message.flush()
        signature = subprocess.run(
            ["openssl", "pkeyutl", "-sign", "-rawin", "-inkey", "/dev/stdin", "-in", message.name],
            input=key, capture_output=True, check=True,
        ).stdout
    require(len(signature) == 64, "expected an Ed25519 signing key")
    return encode({
        "payload": base64.b64encode(payload).decode("ascii"),
        "signature": base64.b64encode(signature).decode("ascii"),
    })


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=Path("."))
    parser.add_argument("--base", type=Path, help="previous checkout, to check release history")
    parser.add_argument("--sign", type=Path, help="write the signed index to this file")
    args = parser.parse_args()
    commit = os.environ.get("GITHUB_SHA", "")
    current = records(args.root, commit)
    if args.base:
        require(args.base.is_dir(), "previous checkout is missing")
        check_updates(records(args.base, commit), current)
    require(current, "no extensions found")
    payload = encode({
        "schema": 1, "revision": int(os.environ.get("GITHUB_RUN_NUMBER", "1")),
        "published": int(time.time()), "extensions": list(current.values()),
    })
    require(len(base64.b64encode(payload)) + 128 <= 4 * 1024 * 1024, "catalog exceeds 4 MiB")
    if args.sign:
        require(os.environ.get("GITHUB_EVENT_NAME") in ("push", "workflow_dispatch")
                and os.environ.get("GITHUB_REF") == "refs/heads/main"
                and os.environ.get("GITHUB_REPOSITORY", "").lower() == REPO.lower()
                and re.fullmatch(r"[0-9a-f]{40}", commit), "sign only from the main branch")
        revision = int(os.environ.get("GITHUB_RUN_NUMBER", "0"))
        require(revision > 0, "expected a positive workflow run number")
        key = os.environ.pop("LEAF_EXTENSION_SIGNING_KEY", "")
        require(key, "missing LEAF_EXTENSION_SIGNING_KEY")
        public = base64.b64decode(os.environ.get("LEAF_EXTENSION_PUBLIC_KEY", ""), validate=True)
        args.sign.write_bytes(sign(payload, key.encode(), public))
    print(f"Checked {len(current)} extension{'s' if len(current) != 1 else ''}.")


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        raise SystemExit(f"leaf: extension catalog: {error}")
