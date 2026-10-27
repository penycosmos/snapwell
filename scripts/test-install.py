#!/usr/bin/env python3
"""Exercise installation in a disposable prefix without changing the desktop."""
import json
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest
import zipfile


class InstallationTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="snapwell-install-test-")
        self.root = Path(self.temporary.name)
        self.source = self.root / "source"
        self.source.mkdir()
        project = Path(__file__).resolve().parents[1]
        shutil.copytree(project / "data", self.source / "data")
        shutil.copyfile(project / "LICENSE", self.source / "LICENSE")
        (self.source / "scripts").mkdir()
        shutil.copyfile(project / "scripts/install.sh", self.source / "scripts/install.sh")
        (self.source / "target/release").mkdir(parents=True)
        (self.source / "target/release/snapwell").write_bytes(b"#!/bin/sh\nexit 0\n")
        extension = self.source / "extension"
        (extension / "schemas").mkdir(parents=True)
        (extension / "extension.js").write_text("export default class Snapwell {}\n")
        (extension / "metadata.json").write_text(json.dumps({"uuid": "snapwell@snapwell.local", "name": "Snapwell", "shell-version": ["50"]}))
        (extension / "schemas/org.snapwell.Snapwell.gschema.xml").write_text('''<schemalist><schema id="org.snapwell.Snapwell" path="/org/snapwell/Snapwell/"><key name="snip-hotkey" type="as"><default>['F1']</default></key></schema></schemalist>''')
        self.prefix = Path("/opt/Snapwell Test $quoted%")
        self.destdir = self.root / "staging"
        self.installed = self.destdir / self.prefix.relative_to("/")

    def tearDown(self):
        self.temporary.cleanup()

    def run_installer(self, action, success=True):
        result = subprocess.run(["sh", str(self.source / "scripts/install.sh"), action, "--prefix", str(self.prefix), "--destdir", str(self.destdir)], capture_output=True, text=True)
        self.assertEqual(result.returncode == 0, success, result.stdout + result.stderr)
        return result

    def test_installs_quoted_paths_and_uninstalls_only_owned_files(self):
        self.run_installer("install")
        desktop = self.installed / "share/applications/org.snapwell.Snapwell.desktop"
        subprocess.run(["desktop-file-validate", str(desktop)], check=True, capture_output=True)
        self.assertIn("%%", desktop.read_text())
        self.assertTrue((self.installed / "bin/snapwell").stat().st_mode & 0o111)
        self.assertIn("GNU GENERAL PUBLIC LICENSE", (self.installed / "share/doc/snapwell/LICENSE").read_text())
        unrelated = self.installed / "share/gnome-shell/extensions/snapwell@snapwell.local/user-note.txt"
        unrelated.write_text("keep me")
        self.run_installer("uninstall")
        self.assertFalse((self.installed / "bin/snapwell").exists())
        self.assertEqual(unrelated.read_text(), "keep me")

    def test_rejects_manifest_paths_before_deleting_any_file(self):
        self.run_installer("install")
        path = self.installed / "share/snapwell/install-manifest.json"
        manifest = json.loads(path.read_text())
        manifest["files"].append("../outside.txt")
        path.write_text(json.dumps(manifest))
        self.run_installer("uninstall", success=False)
        self.assertTrue((self.installed / "bin/snapwell").exists())

    def test_extension_archive_contains_compiled_schema(self):
        self.run_installer("pack")
        with zipfile.ZipFile(self.source / "dist/snapwell@snapwell.local.shell-extension.zip") as archive:
            self.assertIn("metadata.json", archive.namelist())
            self.assertIn("LICENSE", archive.namelist())
            self.assertIn("schemas/gschemas.compiled", archive.namelist())
            self.assertIsNone(archive.testzip())


if __name__ == "__main__":
    unittest.main()
