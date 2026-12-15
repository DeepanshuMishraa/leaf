"""Run with python3 -IB .github/test-extension-catalog.py. No network or persistent keys."""

import base64
import importlib.util
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
import tomllib
import unittest
from hashlib import sha256
from pathlib import Path

TOOL = Path(__file__).with_name("extension-catalog.py")
SPEC = importlib.util.spec_from_file_location("catalog", TOOL)
catalog = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(catalog)
COMMIT = "2a" * 20
MANIFEST = """\
id = "sample"
version = "1.2.3"
author = "Example"
description = "A test of café hours"
api = 1
executable = "sample.py"
"""
LISTING = """\
source = "https://example.org/sample"
support = "https://example.org/sample/issues"
license = "MIT"
"""
TARGET = "x86_64-pc-windows-msvc"
ARTIFACT = f"""\
[artifacts.{TARGET}]
url = "https://example.org/releases/v1.2.3/sample.exe"
bytes = 1234
sha256 = "{'a' * 64}"
"""


class CatalogTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.folder = self.root / catalog.COMMUNITY / "sample"
        self.folder.mkdir(parents=True)
        self.manifest = self.folder / "extension.toml"
        self.manifest.write_text(MANIFEST)
        self.listing = self.folder / "listing.toml"
        self.listing.write_text(LISTING)
        self.script = self.folder / "sample.py"
        self.script.write_text("#!/bin/sh\nexit 1\n")
        self.script.chmod(0o755)

    def records(self):
        return catalog.records(self.root, COMMIT)

    def test_catalog_reserves_every_builtin_id_and_command(self):
        registry = TOOL.parents[1] / "extensions/builtin/mod.rs"
        entries = registry.read_text().split("registry! {", 1)[1].split("}", 1)[0]
        names = set(re.findall(r'"([a-z][a-z0-9-]*)"', entries))
        self.assertIn("reader", names)
        self.assertIn("whiteboard", names)
        self.assertFalse(names - catalog.RESERVED, names - catalog.RESERVED)

    def test_settings_round_trip_without_running_a_script(self):
        marker = self.root / "executed"
        self.script.write_text(f"#!/bin/sh\ntouch '{marker}'\n")
        self.manifest.write_text(MANIFEST + """
[settings.offset]
type = "integer"
default = -3
min = -3
max = 0
[settings.scale]
type = "number"
default = 1.25
min = 0
""")
        entry = self.records()["sample"]
        self.assertEqual(entry["manifest"]["settings"]["scale"]["default"], 1.25)
        self.assertFalse(marker.exists())
        self.assertEqual(set(entry["artifacts"]), set(catalog.UNIX_TARGETS))
        for artifact in entry["artifacts"].values():
            self.assertIn(f"/{COMMIT}/extensions/community/sample/sample.py", artifact["url"])
            self.assertEqual(artifact["bytes"], self.script.stat().st_size)
            self.assertEqual(artifact["sha256"], sha256(self.script.read_bytes()).hexdigest())

    def test_manifests_reject_invalid_ids_paths_types_and_settings(self):
        catalog.manifest_fields(tomllib.loads(MANIFEST.replace("sample", "x" * 64, 1)))
        for old, values in (
            ("sample", ["docs", "custom", "nul", "com1", "3d", "a-b.c", "Upper", "x" * 65]),
            ("sample.py", ["../file", "a/b", r"a\\b", "extension.toml", "LPT1.exe", "x."]),
            ("1.2.3", ["0.2", "1.02.3", "1.2.3-beta"]),
            ("api = 1", ["api = true", "api = 2", "api = 1.0", "unknown = 1"]),
        ):
            for value in values:
                with self.subTest(value=value), self.assertRaises(ValueError):
                    catalog.manifest_fields(tomllib.loads(MANIFEST.replace(old, value, 1)))
        for spec in (
            'type="bool"\ndefault=true',
            'type="boolean"\ndefault=1',
            'type="boolean"\ndefault=true\nchoices=["yes"]',
            'type="string"\ndefault="a"\nchoices=["b"]',
            'type="string"\ndefault="a"\nmax=2',
            'type="number"\ndefault=nan',
            'type="number"\ndefault=1\nmin=2',
            'type="integer"\ndefault=1.5',
            'type="integer"\ndefault=1\nmax=false',
        ):
            self.manifest.write_text(MANIFEST + "\n[settings.value]\n" + spec)
            with self.subTest(spec=spec), self.assertRaises(ValueError):
                self.records()

    def test_folders_cannot_impersonate_other_ids_or_hide_extra_files(self):
        other = self.folder.with_name("second")
        shutil.copytree(self.folder, other)
        with self.assertRaisesRegex(ValueError, "duplicate"):
            self.records()
        shutil.rmtree(other)
        self.manifest.write_text(MANIFEST.replace("sample", "other", 1))
        with self.assertRaisesRegex(ValueError, "match its directory"):
            self.records()
        self.manifest.write_text(MANIFEST)
        (self.folder / "extra.py").touch()
        with self.assertRaisesRegex(ValueError, "unexpected files"):
            self.records()

    def test_symlinks_are_never_followed(self):
        for path in (self.script, self.manifest, self.listing, self.folder, self.folder.parent):
            target = self.root / path.name
            path.rename(target)
            path.symlink_to(target)
            with self.subTest(path=path), self.assertRaises(ValueError):
                self.records()
            path.unlink()
            target.rename(path)

    def test_pinned_external_artifacts_are_validated_offline(self):
        self.listing.write_text(LISTING + ARTIFACT)
        with self.assertRaisesRegex(ValueError, "unexpected files"):
            self.records()
        self.script.unlink()
        entry = self.records()["sample"]
        self.assertEqual(list(entry["artifacts"]), [TARGET])
        self.assertEqual(entry["artifacts"][TARGET]["bytes"], 1234)
        for old, new in (
            ("https://", "http://"),
            ("https://", "https://user@"),
            ("example.org", "127.0.0.1"),
            ("v1.2.3", "latest"),
            ("v1.2.3", "v1.2.30"),
            (TARGET, "x86_64"),
            ("1234", "0"),
            ("1234", "true"),
            ("a" * 64, "a" * 63),
            ("a" * 64, "z" * 64),
        ):
            self.listing.write_text(LISTING + ARTIFACT.replace(old, new))
            with self.subTest(new=new), self.assertRaises(ValueError):
                self.records()

    def test_withdrawals_dont_require_a_replacement_release(self):
        before = self.records()
        self.listing.write_text(LISTING + 'withdrawn = ["1.2.3"]\ndeprecated = true\n')
        catalog.check_updates(before, self.records())

    def test_versions_and_ownership_are_immutable_and_withdrawals_are_permanent(self):
        self.listing.write_text(LISTING + 'withdrawn = ["1.0.0"]\n')
        before = self.records()
        with self.assertRaisesRegex(ValueError, "removing"):
            catalog.check_updates(before, {})
        self.script.write_text("#!/bin/sh\nexit 0\n")
        with self.assertRaisesRegex(ValueError, "bump"):
            catalog.check_updates(before, self.records())
        self.manifest.write_text(MANIFEST.replace("1.2.3", "1.1.0"))
        with self.assertRaisesRegex(ValueError, "decreased"):
            catalog.check_updates(before, self.records())
        self.manifest.write_text(MANIFEST.replace("1.2.3", "1.3.0"))
        catalog.check_updates(before, self.records())
        self.manifest.write_text(MANIFEST.replace("1.2.3", "1.3.0").replace("Example", "Other"))
        with self.assertRaisesRegex(ValueError, "author"):
            catalog.check_updates(before, self.records())
        self.manifest.write_text(MANIFEST.replace("1.2.3", "1.3.0"))
        self.listing.write_text(LISTING.replace("example.org", "other.org"))
        with self.assertRaisesRegex(ValueError, "source"):
            catalog.check_updates(before, self.records())
        self.listing.write_text(LISTING)
        with self.assertRaisesRegex(ValueError, "permanent"):
            catalog.check_updates(before, self.records())
        for values in ('["1.0.0", "1.0.0"]', '["2.0.0"]', '["1.x"]'):
            self.listing.write_text(LISTING + f"withdrawn = {values}\n")
            with self.subTest(values=values), self.assertRaises(ValueError):
                self.records()
        self.listing.write_text(LISTING + 'withdrawn = ["1.0.0", "1.3.0"]\ndeprecated = true\n')
        catalog.check_updates(before, self.records())

    def test_an_external_release_cannot_be_repinned(self):
        self.script.unlink()
        self.listing.write_text(LISTING + ARTIFACT)
        before = self.records()
        self.listing.write_text(LISTING + ARTIFACT.replace("a" * 64, "b" * 64))
        with self.assertRaisesRegex(ValueError, "bump"):
            catalog.check_updates(before, self.records())

    def test_only_trusted_main_runs_sign_and_the_exact_payload_verifies(self):
        key = subprocess.check_output(["openssl", "genpkey", "-algorithm", "ED25519"])
        public = subprocess.check_output(["openssl", "pkey", "-pubout", "-outform", "DER"], input=key)
        env = dict(os.environ, GITHUB_EVENT_NAME="push", GITHUB_REF="refs/heads/main",
                   GITHUB_REPOSITORY=catalog.REPO, GITHUB_SHA=COMMIT, GITHUB_RUN_NUMBER="47",
                   LEAF_EXTENSION_SIGNING_KEY=key.decode(),
                   LEAF_EXTENSION_PUBLIC_KEY=base64.b64encode(public[-32:]).decode())
        index = self.root / "index.json"
        command = [sys.executable, "-I", TOOL, "--root", self.root, "--sign", index]
        for change in ({"GITHUB_EVENT_NAME": "pull_request"}, {"GITHUB_REF": "refs/heads/other"},
                       {"GITHUB_EVENT_NAME": "workflow_dispatch", "GITHUB_REF": "refs/heads/other"},
                       {"GITHUB_REPOSITORY": "fork/leaf"},
                       {"LEAF_EXTENSION_PUBLIC_KEY": base64.b64encode(bytes(32)).decode()}):
            result = subprocess.run(command, env=env | change, capture_output=True, check=False)
            self.assertNotEqual(result.returncode, 0)
            self.assertFalse(index.exists())
            self.assertNotIn(key.splitlines()[1], result.stdout + result.stderr)
        subprocess.run(command, env=env | {"GITHUB_EVENT_NAME": "workflow_dispatch"}, capture_output=True, check=True)
        index.unlink()
        start = int(time.time())
        result = subprocess.run(command, env=env, capture_output=True, check=True)
        self.assertNotIn(key.splitlines()[1], result.stdout + result.stderr)
        envelope = json.loads(index.read_bytes())
        self.assertEqual(set(envelope), {"payload", "signature"})
        payload = base64.b64decode(envelope["payload"], validate=True)
        data = json.loads(payload)
        self.assertEqual((data["schema"], data["revision"]), (1, 47))
        self.assertTrue(start <= data["published"] <= int(time.time()))
        (sample,) = data["extensions"]
        self.assertEqual(sample["withdrawn"], [])
        self.assertIs(sample["deprecated"], False)
        self.assertEqual(sample["manifest"], tomllib.loads(MANIFEST))
        (self.root / "public.der").write_bytes(public)
        (self.root / "signature").write_bytes(base64.b64decode(envelope["signature"], validate=True))
        for message, valid in ((payload, True), (payload + b" ", False)):
            (self.root / "payload").write_bytes(message)
            check = subprocess.run(
                ["openssl", "pkeyutl", "-verify", "-rawin", "-pubin", "-keyform", "DER",
                 "-inkey", "public.der", "-sigfile", "signature", "-in", "payload"],
                cwd=self.root, capture_output=True, check=False,
            )
            self.assertEqual(check.returncode == 0, valid)


if __name__ == "__main__":
    unittest.main()
