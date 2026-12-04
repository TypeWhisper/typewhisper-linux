"""Tests for plugin_release.py.

The feed tests run tw-plugin-catalog's check_feed. Set TW_CHECK_FEED to its
binary (CI builds it with `cargo build -p tw-plugin-catalog --example check_feed`);
without it they are skipped.
"""
import json
import os
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest
import zipfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[1]
SCRIPT = HERE / "plugin_release.py"
FIXTURE = REPO / "crates/tw-plugin-catalog/tests/fixtures/plugins-v1.json"
CHECKER = os.environ.get("TW_CHECK_FEED")

sys.path.insert(0, str(HERE))
import plugin_release  # noqa: E402


def run(*args):
    return subprocess.run([sys.executable, str(SCRIPT), *args], capture_output=True, text=True)


def fake_build(root, slug):
    """A flatpak-builder build folder of the plugin's add-on, as pack reads it."""
    plugin = plugin_release.Plugin(slug)
    files = Path(root) / "files"
    folder = files / plugin.id
    executable = folder / plugin.manifest["executable"]
    executable.parent.mkdir(parents=True)
    executable.write_text("#!/bin/sh\n")
    executable.chmod(0o755)
    (folder / "manifest.json").write_text(json.dumps(plugin.manifest))
    licenses = files / "share/licenses" / plugin.addon
    (licenses / "crate").mkdir(parents=True)
    (licenses / "LICENSE").write_text("GPL\n")
    (licenses / "crate/LICENSE-MIT").write_text("MIT\n")
    # flatpak-builder writes its own manifest.json one level up; it stays out of the ZIP.
    (files / "manifest.json").write_text("{}")
    return plugin


class Names(unittest.TestCase):
    def test_a_tag_names_a_plugin_and_its_version(self):
        version = plugin_release.Plugin("openai-compatible").version
        result = run("info", "--tag", f"plugin-openai-compatible-v{version}")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("id=com.typewhisper.openai-compatible\n", result.stdout)
        self.assertIn("addon_manifest=packaging/flatpak/com.typewhisper.TypeWhisper.Plugin.OpenAICompatible.json\n",
                      result.stdout)

    def test_a_tag_must_match_the_manifest(self):
        for tag in ["plugin-groq-v9.9.9", "plugin-groq-v0.1", "plugin-groq-0.1.0", "plugin-Groq-v0.1.0",
                    "plugin-nothing-v0.1.0", "plugin-groq-v0.1.0-rc1"]:
            with self.subTest(tag=tag):
                self.assertNotEqual(run("info", "--tag", tag).returncode, 0)

    def test_asset_names_follow_the_catalog_document(self):
        plugin = plugin_release.Plugin("whisper-cpp")
        self.assertEqual(plugin_release.runtime(), "org.gnome.Platform//51")
        self.assertEqual(plugin.asset("x64"), f"com.typewhisper.whisper-cpp-{plugin.version}-flatpak-gnome51-x64.zip")
        self.assertEqual(
            plugin.url("arm64"),
            "https://github.com/TypeWhisper/typewhisper-linux/releases/download/"
            f"plugin-whisper-cpp-v{plugin.version}/com.typewhisper.whisper-cpp-{plugin.version}-flatpak-gnome51-arm64.zip")

    def test_the_workflows_can_run_the_scripts(self):
        # The workflows call them directly, not through sh or python3.
        for script in [SCRIPT, *HERE.glob("*.sh")]:
            with self.subTest(script=script.name):
                self.assertTrue(os.access(script, os.X_OK), f"{script.name} is not executable")

    def test_every_plugin_folder_has_catalog_data(self):
        catalog = json.loads((REPO / "packaging/plugin-catalog.json").read_text())
        folders = sorted(path.parent.name for path in (REPO / "plugins").glob("*/manifest.json"))
        self.assertEqual(sorted(catalog), folders)
        for slug in folders:
            with self.subTest(slug=slug):
                plugin = plugin_release.Plugin(slug)
                addon = json.loads((REPO / plugin.addon_manifest).read_text())
                self.assertEqual(addon["id"], plugin.addon)
                summary, translations, developer = plugin_release.description(plugin)
                self.assertTrue(summary)
                self.assertEqual(developer, "TypeWhisper")
                self.assertEqual(sorted(translations), ["de", "es", "ja", "zh-Hans"])


class Translations(unittest.TestCase):
    def test_po_reader_skips_fuzzy_and_context(self):
        with tempfile.TemporaryDirectory() as tmp:
            po = Path(tmp, "de.po")
            po.write_text('msgid ""\nmsgstr "Content-Type: text/plain\\n"\n\n'
                          '#: a\nmsgid "Hello"\nmsgstr ""\n"Hal"\n"lo \\"du\\""\n\n'
                          '#, fuzzy\nmsgid "Fuzzy"\nmsgstr "Unscharf"\n\n'
                          'msgctxt "menu"\nmsgid "Open"\nmsgstr "Öffnen"\n\n'
                          'msgid "Empty"\nmsgstr ""\n', encoding="utf-8")
            self.assertEqual(plugin_release.read_po(po), {"Hello": 'Hallo "du"'})

    def test_feed_languages_name_the_chinese_script(self):
        self.assertEqual(
            [plugin_release.feed_language(name) for name in ["de", "pt_BR", "zh_CN", "zh_TW", "zh_HK", "sr@latin"]],
            ["de", "pt-BR", "zh-Hans", "zh-Hant", "zh-Hant", "sr"])


class Zip(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.tmp)
        self.plugin = fake_build(self.tmp / "build", "groq")

    def pack(self, arch="aarch64"):
        return run("pack", "groq", str(self.tmp / "build"), str(self.tmp / "out"), "--arch", arch)

    def test_the_zip_holds_the_plugin_folder_and_the_license_notices(self):
        result = self.pack()
        self.assertEqual(result.returncode, 0, result.stderr)
        path = Path(result.stdout.strip())
        self.assertEqual(path.name, self.plugin.asset("arm64"))
        with zipfile.ZipFile(path) as archive:
            entries = {entry.filename: entry.external_attr >> 16 for entry in archive.infolist()}
        self.assertEqual(entries, {
            "bin/tw-plugin-groq": stat.S_IFREG | 0o755,
            "licenses/LICENSE": stat.S_IFREG | 0o644,
            "licenses/crate/LICENSE-MIT": stat.S_IFREG | 0o644,
            "manifest.json": stat.S_IFREG | 0o644,
        })
        first = path.read_bytes()
        path.unlink()
        self.assertEqual(self.pack().returncode, 0)
        self.assertEqual(path.read_bytes(), first, "the same files must give the same ZIP")

        result = run("unpack", str(path), str(self.tmp / "unpacked"))
        self.assertEqual(result.returncode, 0, result.stderr)
        executable = self.tmp / "unpacked/bin/tw-plugin-groq"
        self.assertEqual(stat.S_IMODE(executable.stat().st_mode), 0o755)
        self.assertEqual(stat.S_IMODE((self.tmp / "unpacked/manifest.json").stat().st_mode), 0o644)

    def test_pack_refuses_links_other_manifests_and_missing_notices(self):
        folder = self.tmp / "build/files" / self.plugin.id
        (folder / "bin/link").symlink_to("tw-plugin-groq")
        self.assertIn("symbolic link", self.pack().stderr)
        (folder / "bin/link").unlink()

        (folder / "manifest.json").write_text(json.dumps({**self.plugin.manifest, "version": "9.0.0"}))
        self.assertIn("differs", self.pack().stderr)
        (folder / "manifest.json").write_text(json.dumps(self.plugin.manifest))

        (folder / "bin/tw-plugin-groq").chmod(0o644)
        self.assertIn("not executable", self.pack().stderr)
        (folder / "bin/tw-plugin-groq").chmod(0o755)

        self.assertIn("no catalog name", self.pack("riscv64").stderr)
        shutil.rmtree(self.tmp / "build/files/share")
        self.assertIn("license notices", self.pack().stderr)
        self.assertFalse((self.tmp / "out").exists() and any((self.tmp / "out").iterdir()))

    def test_unpack_refuses_what_could_leave_the_folder(self):
        cases = {
            "../evil": stat.S_IFREG | 0o644,
            "/etc/evil": stat.S_IFREG | 0o644,
            "bin/../../evil": stat.S_IFREG | 0o644,
            "bin\\evil": stat.S_IFREG | 0o644,
            "bin/link": stat.S_IFLNK | 0o777,
        }
        for name, mode in cases.items():
            with self.subTest(name=name):
                path = self.tmp / "bad.zip"
                with zipfile.ZipFile(path, "w") as archive:
                    archive.writestr("manifest.json", "{}")
                    entry = zipfile.ZipInfo(name)
                    entry.create_system = 3
                    entry.external_attr = mode << 16
                    archive.writestr(entry, "x")
                dest = self.tmp / f"dest-{len(os.listdir(self.tmp))}"
                result = run("unpack", str(path), str(dest))
                self.assertNotEqual(result.returncode, 0)
                self.assertFalse((self.tmp / "evil").exists())


@unittest.skipUnless(CHECKER, "set TW_CHECK_FEED to the check_feed binary")
class Feed(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.tmp)
        self.zips = self.tmp / "zips"

    def zip_for(self, slug):
        """Packs a stand-in of the plugin for both architectures."""
        build = self.tmp / f"build-{slug}"
        plugin = fake_build(build, slug)
        for arch in ("x86_64", "aarch64"):
            result = run("pack", slug, str(build), str(self.zips), "--arch", arch)
            self.assertEqual(result.returncode, 0, result.stderr)
        return plugin

    def feed(self, slug, published=None):
        args = ["feed", slug, str(self.zips), str(self.tmp / "plugins-v1.json"), "--checker", CHECKER]
        if published is not None:
            path = self.tmp / "published.json"
            path.write_text(json.dumps(published))
            args += ["--published", str(path)]
        return run(*args)

    def fixture(self, leave_out=(), versions=None):
        feed = json.loads(FIXTURE.read_text())
        feed["plugins"] = [entry for entry in feed["plugins"] if entry["id"] not in leave_out]
        for entry in feed["plugins"]:
            entry["version"] = (versions or {}).get(entry["id"], entry["version"])
        return feed

    def test_the_first_release_of_every_plugin_makes_a_valid_feed(self):
        published = None
        for slug in ("groq", "assemblyai", "cerebras", "claude", "cohere", "deepgram", "elevenlabs", "gemini", "gladia",
                     "mistral", "openai", "openai-compatible", "openrouter", "parakeet", "speechmatics", "whisper-cpp",
                     "xai"):
            self.zip_for(slug)
            result = self.feed(slug, published)
            self.assertEqual(result.returncode, 0, result.stderr)
            published = json.loads((self.tmp / "plugins-v1.json").read_text())
        self.assertEqual([entry["id"] for entry in published["plugins"]],
                         ["com.typewhisper.groq", "com.typewhisper.assemblyai", "com.typewhisper.cerebras",
                          "com.typewhisper.claude", "com.typewhisper.cohere",
                          "com.typewhisper.deepgram", "com.typewhisper.elevenlabs", "com.typewhisper.gemini",
                          "com.typewhisper.gladia", "com.typewhisper.voxtral", "com.typewhisper.openai",
                          "com.typewhisper.openai-compatible", "com.typewhisper.openrouter",
                          "com.typewhisper.parakeet", "com.typewhisper.speechmatics",
                          "com.typewhisper.whisper-cpp", "com.typewhisper.xai"])
        groq = published["plugins"][0]
        self.assertEqual(groq["description"], "Cloud speech recognition and language models on Groq")
        self.assertEqual(groq["descriptions"]["de"], "Cloud-Spracherkennung und Sprachmodelle auf Groq")
        self.assertEqual(groq["flatpak"]["runtime"], "org.gnome.Platform//51")
        self.assertNotIn("extension", groq["flatpak"])
        self.assertEqual(groq["package"], {"name": "typewhisper-plugin-groq", "formats": ["deb", "rpm"]})
        zip_path = self.zips / plugin_release.Plugin("groq").asset("x64")
        download = groq["flatpak"]["downloads"]["x64"]
        self.assertEqual(download["size"], zip_path.stat().st_size)
        self.assertEqual(download["sha256"], plugin_release.sha256_and_size(zip_path)[0])

    def test_a_new_plugin_joins_the_published_feed(self):
        self.zip_for("groq")
        result = self.feed("groq", self.fixture(leave_out={"com.typewhisper.groq"}))
        self.assertEqual(result.returncode, 0, result.stderr)
        ids = [entry["id"] for entry in json.loads((self.tmp / "plugins-v1.json").read_text())["plugins"]]
        self.assertEqual(ids[-1], "com.typewhisper.groq")
        self.assertEqual(len(ids), len(self.fixture()["plugins"]))

    def test_a_lower_version_is_refused(self):
        plugin = self.zip_for("whisper-cpp")
        result = self.feed("whisper-cpp", self.fixture(versions={plugin.id: "99.0.0"}))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("would go down from version 99.0.0", result.stderr)

    def test_a_published_version_cannot_change(self):
        # The fixture's checksums are not those of the ZIP built here.
        plugin = self.zip_for("groq")
        result = self.feed("groq", self.fixture(versions={plugin.id: plugin.manifest["version"]}))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("is published with other contents", result.stderr)

    def test_a_rejected_entry_stops_the_feed(self):
        self.zip_for("groq")
        published = self.fixture(leave_out={"com.typewhisper.groq"})
        published["plugins"][0]["locality"] = "somewhere"
        result = self.feed("groq", published)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("plugin 0 (com.typewhisper.parakeet)", result.stderr)


if __name__ == "__main__":
    unittest.main()
