"""Tests of repos.py: package names, version order, which versions stay, the
lists of changes, picking a release's packages, and the signing key check.

    python3 -m unittest discover -s packaging/native -p 'test_*.py'

The whole flow, with apt-ftparchive, createrepo_c, rpmsign and installs on
each distribution, runs in CI through test-repository.sh and test.sh.
"""
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
import unittest.mock
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import packages  # noqa: E402
import repos  # noqa: E402

mock = unittest.mock
PackageError = packages.PackageError


class Names(unittest.TestCase):
    def test_reads_deb_and_rpm_names(self):
        deb = repos.parse("typewhisper-plugin-openai-compatible_0.1.0-1_arm64.deb")
        self.assertEqual((deb.format, deb.name, deb.version, deb.release, deb.arch),
                         ("deb", "typewhisper-plugin-openai-compatible", "0.1.0", "1", "arm64"))
        self.assertEqual(deb.path, "apt/pool/main/typewhisper-plugin-openai-compatible/"
                                   "typewhisper-plugin-openai-compatible_0.1.0-1_arm64.deb")
        rpm = repos.parse("typewhisper-plugin-openai-compatible-0.1.0-1.x86_64.rpm")
        self.assertEqual((rpm.format, rpm.name, rpm.version, rpm.release, rpm.arch),
                         ("rpm", "typewhisper-plugin-openai-compatible", "0.1.0", "1", "x86_64"))
        self.assertEqual(rpm.path, "rpm/x86_64/typewhisper-plugin-openai-compatible-0.1.0-1.x86_64.rpm")

    def test_reads_prereleases_and_the_setup_packages(self):
        self.assertEqual(repos.parse("typewhisper_1.0.0~rc1-1_amd64.deb").version, "1.0.0~rc1")
        self.assertEqual(repos.parse("typewhisper-1.0.0~rc1-1.aarch64.rpm").version, "1.0.0~rc1")
        self.assertEqual(repos.parse("typewhisper-archive-keyring_1.0.0-1_all.deb").arch, "all")
        self.assertEqual(repos.parse("typewhisper-repo-1.0.0-1.noarch.rpm").path,
                         "rpm/noarch/typewhisper-repo-1.0.0-1.noarch.rpm")

    def test_refuses_other_packages_and_architectures(self):
        for name in ("curl_8.0-1_amd64.deb", "typewhisperx_1.0-1_amd64.deb", "typewhisper-repo_1.0.0-1_all.deb",
                     "typewhisper-archive-keyring-1.0.0-1.noarch.rpm", "typewhisper_0.1.0-1_i386.deb",
                     "typewhisper-0.1.0-1.ppc64le.rpm", "typewhisper_0.1.0_amd64.deb", "typewhisper.deb",
                     "typewhisper-0.1.0-1.x86_64.rpm.sig"):
            with self.subTest(name=name), self.assertRaises(PackageError):
                repos.parse(name)


class Versions(unittest.TestCase):
    def check(self, compare, pairs):
        for lower, higher in pairs:
            with self.subTest(lower=lower, higher=higher):
                self.assertEqual(compare(lower, higher), -1)
                self.assertEqual(compare(higher, lower), 1)
                self.assertEqual(compare(lower, lower), 0)

    def test_orders_like_dpkg(self):
        self.check(repos.dpkg_compare, [
            ("0.9.0", "0.10.0"), ("1.0", "1.0.0"), ("1.0~rc1", "1.0"), ("1.0~rc1", "1.0~rc2"),
            ("1.0~~", "1.0~"), ("1.0", "1.0a"), ("1.0", "1.0+b1"), ("1.0a", "1.0+"), ("9", "10"), ("1.01", "1.2"),
        ])
        self.assertEqual(repos.dpkg_compare("1.01", "1.1"), 0)

    def test_orders_like_rpm(self):
        self.check(repos.rpm_compare, [
            ("0.9.0", "0.10.0"), ("1.0", "1.0.0"), ("1.0~rc1", "1.0"), ("1.0~rc1", "1.0~rc2"),
            ("1.0", "1.0^git1"), ("1.0^git1", "1.0.1"), ("1.0", "1.0a"), ("a", "1"), ("9", "10"), ("1.01", "1.2"),
        ])
        self.assertEqual(repos.rpm_compare("1.01", "1.1"), 0)
        self.assertEqual(repos.rpm_compare("1_0", "1.0"), 0)

    def test_compares_versions_before_releases(self):
        self.assertTrue(repos.parse("typewhisper_0.10.0-1_amd64.deb").newer_than(
            repos.parse("typewhisper_0.9.0-5_amd64.deb")))
        self.assertTrue(repos.parse("typewhisper-0.1.0-2.x86_64.rpm").newer_than(
            repos.parse("typewhisper-0.1.0-1.x86_64.rpm")))


class Tree(unittest.TestCase):
    def setUp(self):
        self.tree = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.tree)

    def put(self, *names, folder=None):
        for name in names:
            path = (folder or self.tree) / (repos.parse(name).path if folder is None else name)
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(name)

    def files(self):
        return sorted(p.name for p in self.tree.rglob("*") if p.is_file())

    def test_keeps_the_newest_versions_of_each_package_and_architecture(self):
        versions = ("0.1.0", "0.2.0", "0.9.0", "0.10.0")
        self.put(*(f"typewhisper_{v}-1_amd64.deb" for v in versions), *(f"typewhisper-{v}-1.x86_64.rpm" for v in versions),
                 "typewhisper_0.1.0-1_arm64.deb", "typewhisper-plugin-groq_0.1.0-1_amd64.deb")
        removed = repos.prune(self.tree, 3)
        self.assertEqual(sorted(p.filename for p in removed),
                         ["typewhisper-0.1.0-1.x86_64.rpm", "typewhisper_0.1.0-1_amd64.deb"])
        self.assertIn("typewhisper_0.1.0-1_arm64.deb", self.files())
        self.assertIn("typewhisper-plugin-groq_0.1.0-1_amd64.deb", self.files())
        self.assertIn("typewhisper_0.10.0-1_amd64.deb", self.files())

    def test_removes_emptied_pool_folders(self):
        self.put("typewhisper_0.1.0-1_amd64.deb", "typewhisper_0.2.0-1_amd64.deb")
        repos.prune(self.tree, 1)
        self.assertEqual(self.files(), ["typewhisper_0.2.0-1_amd64.deb"])

    def test_refuses_a_package_in_the_wrong_place(self):
        path = self.tree / "rpm/aarch64/typewhisper-0.1.0-1.x86_64.rpm"
        path.parent.mkdir(parents=True)
        path.write_text("")
        with self.assertRaises(PackageError):
            repos.tree_packages(self.tree)

    @mock.patch.object(repos, "check_metadata")
    def test_adds_only_what_the_tree_lacks(self, check_metadata):
        incoming = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, incoming)
        self.put("typewhisper_0.1.0-1_amd64.deb")
        self.put("typewhisper_0.1.0-1_amd64.deb", "typewhisper-0.1.0-1.x86_64.rpm", "notes.txt", folder=incoming)
        (incoming / "typewhisper_0.1.0-1_amd64.deb").write_text("a rebuild")
        added, skipped = repos.add(self.tree, incoming)
        self.assertEqual([p.filename for p in added], ["typewhisper-0.1.0-1.x86_64.rpm"])
        self.assertEqual([p.filename for p in skipped], ["typewhisper_0.1.0-1_amd64.deb"])
        published = self.tree / repos.parse("typewhisper_0.1.0-1_amd64.deb").path
        self.assertEqual(published.read_text(), "typewhisper_0.1.0-1_amd64.deb")
        self.assertEqual(check_metadata.call_count, 2)


class Changes(unittest.TestCase):
    def test_sorts_uploads_and_deletions(self):
        before = {"apt/pool/main/typewhisper/typewhisper_0.1.0-1_amd64.deb": "a",
                  "apt/dists/stable/main/binary-amd64/Packages": "b", "apt/dists/stable/InRelease": "c",
                  "rpm/repodata/old-primary.xml.gz": "d", "typewhisper.asc": "e"}
        after = {"apt/pool/main/typewhisper/typewhisper_0.1.0-1_amd64.deb": "a",
                 "apt/pool/main/typewhisper/typewhisper_0.2.0-1_amd64.deb": "f",
                 "apt/dists/stable/main/binary-amd64/Packages": "g",
                 "apt/dists/stable/main/binary-amd64/by-hash/SHA256/g": "g", "apt/dists/stable/InRelease": "h",
                 "rpm/x86_64/typewhisper-0.2.0-1.x86_64.rpm": "i", "rpm/repodata/new-primary.xml.gz": "j",
                 "rpm/repodata/repomd.xml": "k", "typewhisper.asc": "e", "typewhisper-repo.rpm": "l"}
        self.assertEqual(repos.changes(before, after), {
            "content": ["apt/pool/main/typewhisper/typewhisper_0.2.0-1_amd64.deb",
                        "apt/dists/stable/main/binary-amd64/by-hash/SHA256/g",
                        "rpm/x86_64/typewhisper-0.2.0-1.x86_64.rpm", "rpm/repodata/new-primary.xml.gz"],
            "indexes": ["apt/dists/stable/main/binary-amd64/Packages", "typewhisper-repo.rpm"],
            "signed": ["apt/dists/stable/InRelease", "rpm/repodata/repomd.xml"],
            "delete": ["rpm/repodata/old-primary.xml.gz"],
        })

    def test_refuses_to_change_published_content(self):
        path = "rpm/x86_64/typewhisper-0.1.0-1.x86_64.rpm"
        with self.assertRaises(PackageError):
            repos.changes({path: "a"}, {path: "b"})

    def test_replaces_what_an_interrupted_publication_left_over(self):
        path = "rpm/x86_64/typewhisper-0.1.0-1.x86_64.rpm"
        self.assertEqual(repos.changes({path: "a"}, {path: "b"}, {path})["content"], [path])

    def test_reads_the_sha256_entries_of_a_release_file(self):
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "Release"
            path.write_text("Origin: TypeWhisper\nSHA256:\n 1f01  3476 main/binary-amd64/Packages\n"
                            " d4f3  1096 main/binary-amd64/Packages.gz\nDescription: x\n")
            self.assertEqual(repos.release_hashes(path), {"main/binary-amd64/Packages": ("1f01", 3476),
                                                          "main/binary-amd64/Packages.gz": ("d4f3", 1096)})
            self.assertEqual(repos.release_hashes(Path(folder) / "missing"), {})


class Select(unittest.TestCase):
    def setUp(self):
        self.artifacts = Path(tempfile.mkdtemp())
        self.out = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.artifacts)
        self.addCleanup(shutil.rmtree, self.out)
        app = packages.app_version()
        groq = repos.plugin_release.Plugin("groq").version
        for name in (f"typewhisper_{app}-1_amd64.deb", f"typewhisper_{app}-1_arm64.deb",
                     f"typewhisper-{app}-1.x86_64.rpm", f"typewhisper-{app}-1.aarch64.rpm",
                     f"typewhisper-plugin-groq_{groq}-1_amd64.deb", f"typewhisper-plugin-groq_{groq}-1_arm64.deb",
                     f"typewhisper-plugin-groq-{groq}-1.x86_64.rpm", f"typewhisper-plugin-groq-{groq}-1.aarch64.rpm",
                     "typewhisper-plugin-whisper_0.0.1-1_amd64.deb"):
            folder = self.artifacts / ("app" if "plugin" not in name else "plugins")
            folder.mkdir(exist_ok=True)
            (folder / name).write_text(name)

    def select(self, **options):
        args = mock.Mock(artifacts=str(self.artifacts), out=str(self.out), app=False, plugin=[], tag=None)
        for key, value in options.items():
            setattr(args, key, value)
        with mock.patch("builtins.print"):
            repos.select(args)
        return sorted(p.name for p in self.out.iterdir())

    def test_picks_the_app_for_its_tag(self):
        files = self.select(tag=f"v{packages.app_version()}")
        self.assertEqual(len(files), 4)
        self.assertTrue(all(name.startswith("typewhisper") and "plugin" not in name for name in files))

    def test_picks_a_plugin_for_its_tag(self):
        files = self.select(tag=f"plugin-groq-v{repos.plugin_release.Plugin('groq').version}")
        self.assertEqual(len(files), 4)
        self.assertTrue(all(name.startswith("typewhisper-plugin-groq") for name in files))

    def test_refuses_other_tags_and_missing_packages(self):
        with self.assertRaises(PackageError):
            self.select(tag="v0.0.0-other")
        with self.assertRaises(repos.plugin_release.ReleaseError):
            self.select(tag="plugin-groq-v99.0.0")
        with self.assertRaises(PackageError):
            self.select(plugin=["whisper-cpp"])
        with self.assertRaises(PackageError):
            self.select()


@unittest.skipUnless(shutil.which("gpg") and shutil.which("gpgconf"), "needs gpg")
class Signer(unittest.TestCase):
    """The throwaway key of test-key, and the check that gpg can sign for it."""

    def setUp(self):
        self.folder = Path(tempfile.mkdtemp(prefix="twt", dir="/tmp"))
        self.addCleanup(shutil.rmtree, self.folder, ignore_errors=True)
        self.home = self.folder / "home"
        self.home.mkdir(mode=0o700)
        self.addCleanup(subprocess.run, ["gpgconf", "--homedir", str(self.home), "--kill", "all"],
                        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        with mock.patch("builtins.print") as printed:
            repos.test_key(mock.Mock(folder=str(self.folder / "key")))
        self.fingerprint = printed.call_args.args[0]

    def signer(self):
        with mock.patch.dict(os.environ, {"GNUPGHOME": str(self.home)}), mock.patch("builtins.print") as printed:
            repos.signer(mock.Mock(key=str(self.folder / "key/public.asc")))
        return printed.call_args.args[0]

    def test_exports_only_the_signing_subkey(self):
        self.assertEqual(packages.check_key(self.folder / "key/public.asc"), [self.fingerprint])
        subprocess.run(["gpg", "--homedir", str(self.home), "--batch", "--quiet", "--import",
                        str(self.folder / "key/signing.asc")], check=True, stderr=subprocess.DEVNULL)
        self.assertEqual(self.signer(), self.fingerprint)

    def test_refuses_a_keyring_without_the_secret_key(self):
        subprocess.run(["gpg", "--homedir", str(self.home), "--batch", "--quiet", "--import",
                        str(self.folder / "key/public.asc")], check=True, stderr=subprocess.DEVNULL)
        with self.assertRaises(PackageError):
            self.signer()


if __name__ == "__main__":
    unittest.main()
