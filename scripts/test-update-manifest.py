#!/usr/bin/env python3
"""Integration test of the feed producer with a locally installed NSH CLI and disposable keys."""
import hashlib
import io
import json
import os
from pathlib import Path
import random
import shutil
import subprocess
import sys
import tarfile
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
NSH = shutil.which("nsh")


@unittest.skipUnless(NSH, "Requires the official nsh CLI")
class UpdateManifestTest(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.root = Path(self.directory.name)
        self.key = self.root / "update"
        subprocess.run([NSH, "keygen", str(self.key)], check=True, capture_output=True)
        self.env = dict(os.environ, BYOK_UPDATE_FEED_URL="https://fixture.invalid/boki/latest.json",
                        BYOK_UPDATE_PUBLIC_KEY=self.key.with_suffix(".pub").read_text().strip())
        app = json.loads((ROOT / "nsh.json").read_bytes())
        self.old_version = "0.0.0"
        self.current_version = app["version"]
        self.assertNotEqual(self.old_version, self.current_version)
        self.old = self.root / "old.tar.gz"
        self.current = self.root / "current.tar.gz"
        payload = random.Random(17).randbytes(1024 * 1024)
        for archive, version in ((self.old, self.old_version), (self.current, self.current_version)):
            with tarfile.open(archive, "w:gz") as tar:
                for name, body in (
                    ("nsh/app.json", json.dumps({"id": app["id"], "version": version}).encode()),
                    ("Boki", f"launcher {version}".encode()),
                    ("boki-worker", f"worker {version}".encode()),
                    ("pi-runtime", b"runtime"),
                    ("messenger/node", payload),
                ):
                    member = tarfile.TarInfo("Boki/" + name)
                    member.size = len(body)
                    member.mode = 0o644 if name == "nsh/app.json" else 0o755
                    tar.addfile(member, io.BytesIO(body))

    def run_feed(self, name, *extra, key=None):
        out = self.root / name
        cmd = [sys.executable, str(ROOT / "scripts/update-manifest.py"),
               "--key", str(key or self.key.with_suffix(".secret")), "--out", str(out),
               *extra, f"linux-x86_64={self.current}"]
        result = subprocess.run(cmd, env=self.env, capture_output=True, text=True)
        return result, out

    def test_full_archive_and_real_incremental_patch(self):
        result, full = self.run_feed("full")
        self.assertEqual(result.returncode, 0, result.stderr)
        asset = json.loads((full / "latest.json").read_bytes())["platforms"]["linux-x86_64"]
        self.assertFalse(asset.get("deltas"))

        result, feed = self.run_feed("patch", "--previous",
                                    f"linux-x86_64={self.old_version}={self.old}")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue((feed / "latest.json.sig").is_file())
        asset = json.loads((feed / "latest.json").read_bytes())["platforms"]["linux-x86_64"]
        delta, = asset["deltas"]
        self.assertEqual(delta["from"], self.old_version)
        self.assertLess(delta["size"], asset["size"])
        for entry in (asset, delta):
            data = (feed / entry["url"]).read_bytes()
            self.assertEqual(len(data), entry["size"])
            self.assertEqual(hashlib.sha256(data).hexdigest(), entry["sha256"])

    def test_invalid_previous_and_wrong_key_leave_no_feed(self):
        prior = f"linux-x86_64={self.old_version}={self.old}"
        for name, args in (
            ("duplicate", ["--previous", prior, "--previous", prior]),
            ("target", ["--previous", f"linux-x86_64={self.current_version}={self.current}"]),
            ("unselected", ["--previous", f"windows-x86_64={self.old_version}={self.old}"]),
        ):
            result, out = self.run_feed(name, *args)
            self.assertNotEqual(result.returncode, 0)
            self.assertFalse(out.exists())

        wrong = self.root / "wrong"
        subprocess.run([NSH, "keygen", str(wrong)], check=True, capture_output=True)
        result, out = self.run_feed("wrong", key=wrong.with_suffix(".secret"))
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse(out.exists())


if __name__ == "__main__":
    unittest.main()
