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


def gpg(home, *args, stdin=None):
    return subprocess.run(["gpg", "--homedir", home, "--batch", "--pinentry-mode", "loopback",
                           "--passphrase", "", *args], input=stdin, check=True,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True).stdout


@unittest.skipUnless(shutil.which("gpg"), "needs gpg")
class Key(unittest.TestCase):
    def setUp(self):
        # gpg-agent's socket path must stay short.
        self.home = tempfile.mkdtemp(prefix="twk", dir="/tmp")
        self.addCleanup(shutil.rmtree, self.home, ignore_errors=True)
        self.addCleanup(subprocess.run, ["gpgconf", "--homedir", self.home, "--kill", "all"],
                        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        os.chmod(self.home, 0o700)

    def key(self, name):
        gpg(self.home, "--quick-gen-key", f"{name} <{name}@example.invalid>", "ed25519", "sign", "1d")
        return gpg(self.home, "--armor", "--export", f"{name}@example.invalid")

    def write(self, text):
        path = Path(self.home) / "key.asc"
        path.write_text(text, encoding="utf-8")
        return path

    def test_takes_a_public_key_and_names_its_fingerprint(self):
        fingerprints = packages.check_key(self.write(self.key("one")))
        self.assertEqual(len(fingerprints), 1)
        self.assertRegex(fingerprints[0], r"^[0-9A-F]{40}$")

    def test_takes_several_keys_in_one_block(self):
        self.key("one")
        self.key("two")
        self.assertEqual(len(packages.check_key(self.write(gpg(self.home, "--armor", "--export")))), 2)

    def test_refuses_the_placeholder(self):
        with self.assertRaisesRegex(packages.PackageError, "has not been added yet"):
            packages.check_key(packages.KEY)

    def test_refuses_a_private_key(self):
        self.key("one")
        secret = gpg(self.home, "--armor", "--export-secret-keys")
        with self.assertRaisesRegex(packages.PackageError, "private key"):
            packages.check_key(self.write(secret))

    def test_refuses_a_private_key_next_to_a_public_one(self):
        public = self.key("one")
        secret = gpg(self.home, "--armor", "--export-secret-keys")
        with self.assertRaisesRegex(packages.PackageError, "private key"):
            packages.check_key(self.write(public + secret))

    def test_refuses_anything_around_the_key(self):
        with self.assertRaisesRegex(packages.PackageError, "nothing else"):
            packages.check_key(self.write("Our key:\n" + self.key("one")))

    def test_refuses_a_damaged_key(self):
        lines = self.key("one").splitlines()
        lines[3] = lines[3][::-1]
        with self.assertRaisesRegex(packages.PackageError, "cannot read"):
            packages.check_key(self.write("\n".join(lines) + "\n"))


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
