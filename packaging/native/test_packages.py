"""Tests of packages.py: the check of the repository key and where files land.

    python3 -m unittest discover -s packaging/native -p 'test_*.py'

The key tests make throwaway keys with gpg in a temporary folder and skip
without gpg.
"""
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import packages  # noqa: E402


def gpg(home, *args):
    return ["gpg", "--homedir", home, "--batch", "--pinentry-mode", "loopback", "--passphrase", "", *args]


@unittest.skipUnless(shutil.which("gpg"), "needs gpg")
class Key(unittest.TestCase):
    """gpg writes every export into the key file itself, so no key, and in
    particular no private key, passes through the test as text."""

    def setUp(self):
        # gpg-agent's socket path must stay short.
        self.home = tempfile.mkdtemp(prefix="twk", dir="/tmp")
        self.addCleanup(shutil.rmtree, self.home, ignore_errors=True)
        self.addCleanup(subprocess.run, ["gpgconf", "--homedir", self.home, "--kill", "all"],
                        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        os.chmod(self.home, 0o700)
        self.path = Path(self.home) / "key.asc"

    def key(self, name):
        subprocess.run(gpg(self.home, "--quick-gen-key", f"{name} <{name}@example.invalid>", "ed25519", "sign", "1d"),
                       check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

    def export(self, *what):
        """Exports into the key file, replacing it."""
        subprocess.run(gpg(self.home, "--yes", "--armor", "--output", str(self.path), *what),
                       check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        return self.path

    def append(self, *what):
        """Lets gpg add an export to the end of the key file."""
        with open(self.path, "ab") as file:
            subprocess.run(gpg(self.home, "--armor", *what), check=True, stdout=file, stderr=subprocess.DEVNULL)
        return self.path

    def test_takes_a_public_key_and_names_its_fingerprint(self):
        self.key("one")
        fingerprints = packages.check_key(self.export("--export"))
        self.assertEqual(len(fingerprints), 1)
        self.assertRegex(fingerprints[0], r"^[0-9A-F]{40}$")

    def test_takes_several_keys_in_one_block(self):
        self.key("one")
        self.key("two")
        self.assertEqual(len(packages.check_key(self.export("--export"))), 2)

    def test_refuses_a_file_without_a_key(self):
        self.path.write_text("PLACEHOLDER, NOT A KEY.\n", encoding="utf-8")
        with self.assertRaisesRegex(packages.PackageError, "has not been added yet"):
            packages.check_key(self.path)

    def test_takes_typewhispers_key(self):
        """A changed key needs new repository packages and a new fingerprint on the website."""
        self.assertEqual(packages.check_key(packages.KEY), ["0C5CDC55B4549053CDF952442BBD56B19A31ED05"])

    def test_refuses_a_private_key(self):
        self.key("one")
        with self.assertRaisesRegex(packages.PackageError, "private key"):
            packages.check_key(self.export("--export-secret-keys"))

    def test_refuses_a_private_key_next_to_a_public_one(self):
        self.key("one")
        self.export("--export")
        with self.assertRaisesRegex(packages.PackageError, "private key"):
            packages.check_key(self.append("--export-secret-keys"))

    def test_refuses_anything_around_the_key(self):
        self.key("one")
        self.path.write_text("Our key:\n", encoding="utf-8")
        with self.assertRaisesRegex(packages.PackageError, "nothing else"):
            packages.check_key(self.append("--export"))

    def test_refuses_a_damaged_key(self):
        self.key("one")
        lines = self.export("--export").read_text(encoding="utf-8").splitlines()
        lines[3] = lines[3][::-1]
        self.path.write_text("\n".join(lines) + "\n", encoding="utf-8")
        with self.assertRaisesRegex(packages.PackageError, "cannot read"):
            packages.check_key(self.path)


class Contents(unittest.TestCase):
    def setUp(self):
        self.stage = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.stage)
        plugin = self.stage / "files/usr/lib/typewhisper/plugins/com.example.test"
        (plugin / "bin").mkdir(parents=True)
        (plugin / "bin/tw-plugin-test").write_text("#!/bin/sh\n")
        (plugin / "bin/tw-plugin-test").chmod(0o755)
        (plugin / "manifest.json").write_text("{}")
        (self.stage / "licenses/onnxruntime").mkdir(parents=True)
        (self.stage / "licenses/LICENSE").write_text("GPL")
        (self.stage / "licenses/onnxruntime/LICENSE").write_text("MIT")

    def contents(self, fmt):
        entries = packages.contents("typewhisper-plugin-test", self.stage, fmt,
                                    ["/usr/lib/typewhisper/plugins/com.example.test"])
        self.assertEqual(len({e["dst"] for e in entries}), len(entries), "a path appears twice")
        return {e["dst"]: e for e in entries}

    def test_installs_the_files_with_their_modes(self):
        for fmt in ("deb", "rpm"):
            with self.subTest(fmt=fmt):
                entries = self.contents(fmt)
                folder = "/usr/lib/typewhisper/plugins/com.example.test"
                self.assertEqual(entries[f"{folder}/bin/tw-plugin-test"]["file_info"]["mode"], 0o755)
                self.assertEqual(entries[f"{folder}/manifest.json"]["file_info"]["mode"], 0o644)

    def test_owns_only_its_own_folders(self):
        for fmt in ("deb", "rpm"):
            with self.subTest(fmt=fmt):
                folders = {dst for dst, e in self.contents(fmt).items() if e.get("type") == "dir"}
                self.assertIn("/usr/lib/typewhisper/plugins/com.example.test", folders)
                self.assertIn("/usr/lib/typewhisper/plugins/com.example.test/bin", folders)
                self.assertNotIn("/usr/lib/typewhisper/plugins", folders)
                self.assertNotIn("/usr/lib", folders)

    def test_deb_keeps_the_notices_in_its_doc_folder(self):
        entries = self.contents("deb")
        doc = "/usr/share/doc/typewhisper-plugin-test"
        self.assertIn(f"{doc}/copyright", entries)
        self.assertIn(f"{doc}/licenses/onnxruntime/LICENSE", entries)
        copyright_text = Path(entries[f"{doc}/copyright"]["src"]).read_text()
        self.assertIn("/usr/share/common-licenses/GPL-3", copyright_text)

    def test_rpm_marks_the_notices_as_licenses(self):
        entries = self.contents("rpm")
        notice = entries["/usr/share/licenses/typewhisper-plugin-test/onnxruntime/LICENSE"]
        self.assertEqual(notice["type"], "license")
        self.assertFalse(any(dst.startswith("/usr/share/doc/") for dst in entries))

    def test_marks_configuration_files(self):
        manifest = "/usr/lib/typewhisper/plugins/com.example.test/manifest.json"
        entries = packages.contents("typewhisper-plugin-test", self.stage, "rpm", [], config_files={manifest})
        types = {e["dst"]: e.get("type") for e in entries}
        self.assertEqual(types[manifest], "config|noreplace")
        self.assertIsNone(types["/usr/lib/typewhisper/plugins/com.example.test/bin/tw-plugin-test"])

    def test_needs_files_and_licenses(self):
        shutil.rmtree(self.stage / "licenses")
        with self.assertRaisesRegex(packages.PackageError, "licenses/"):
            self.contents("deb")


class Catalog(unittest.TestCase):
    def test_every_plugin_has_a_package_name(self):
        names = []
        for manifest in sorted((packages.REPO / "plugins").glob("*/manifest.json")):
            slug = manifest.parent.name
            with self.subTest(slug=slug):
                name = packages.plugin_release.Plugin(slug).meta["packageName"]
                self.assertRegex(name, r"^typewhisper-plugin-[a-z0-9]+(-[a-z0-9]+)*$")
                names.append(name)
        self.assertEqual(len(set(names)), len(names))


if __name__ == "__main__":
    unittest.main()
