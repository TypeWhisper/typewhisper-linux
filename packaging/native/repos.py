#!/usr/bin/env python3
"""Keeps TypeWhisper's APT and RPM repositories in a folder and checks them.

    repos.py names [--app] [--plugin <slug>]... [--tag <tag>]
    repos.py select <artifacts> <out> [--app] [--plugin <slug>]... [--tag <tag>]
    repos.py signer [<public key>]
    repos.py update <tree> <packages> --signer <fingerprint> [--key <public key>]
                    [--passphrase-file <file>] [--keep <n>] [--changes <folder>] [--reindex]
    repos.py verify <tree> [--key <public key>]
    repos.py test-key <folder>

The tree is the repository as packages.typewhisper.com serves it:

    typewhisper.asc                     the public key
    typewhisper-archive-keyring.deb     the newest typewhisper-archive-keyring, to set up apt
    typewhisper-repo.rpm                the newest typewhisper-repo, to set up dnf and zypper
    apt/pool/main/<name>/<file>.deb
    apt/dists/stable/InRelease, Release, Release.gpg
    apt/dists/stable/main/binary-<amd64|arm64>/Packages(.gz, .xz) and by-hash/
    rpm/<x86_64|aarch64|noarch>/<file>.rpm
    rpm/repodata/repomd.xml(.asc, .key) and the files it names

`update` adds the packages of a folder that the tree does not have yet, signs
the new .rpm files, keeps the newest `--keep` versions of each package, writes
the indexes and signs them; container/publish.sh runs it between downloading
the tree and uploading what changed. `verify` checks a tree against the public
key: signatures, and that every index names the files the tree has, with
their sizes and checksums. `update` runs it before and after it changes the
tree, so it never builds on an incomplete download.

`names` lists the packages of one release, a tag v<version> for the app or
plugin-<slug>-v<version> for a plugin, and `select` picks them out of the CI
artifacts. `signer` checks that gpg holds the secret signing key for the
public key and prints its fingerprint. `test-key` makes a throwaway key like
TypeWhisper's for tests.
docs/native-packages.md describes the repositories and how they are published.
"""
import argparse
import gzip
import hashlib
import lzma
import os
import re
import shutil
import subprocess
import sys
import tempfile
import xml.etree.ElementTree as ElementTree
from dataclasses import dataclass
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import packages  # noqa: E402

PackageError = packages.PackageError
plugin_release = packages.plugin_release

KEY = packages.KEY
# How many versions of each package the repositories keep.
KEEP = 3
SUITE = "stable"
COMPONENT = "main"
DEB_ARCHITECTURES = ("amd64", "arm64")
RPM_ARCHITECTURES = ("x86_64", "aarch64", "noarch")
# The packages that set up the repositories: the fixed name the newest of each
# is also served under, and where it installs the key.
SETUP_PACKAGES = {
    ("deb", "typewhisper-archive-keyring"): ("typewhisper-archive-keyring.deb", packages.DEB_KEYRING),
    ("rpm", "typewhisper-repo"): ("typewhisper-repo.rpm", packages.RPM_KEY),
}
NAME = re.compile(r"typewhisper(?:-plugin-[a-z0-9]+(?:-[a-z0-9]+)*)?")
DEB_FILE = re.compile(r"(?P<name>[a-z0-9][a-z0-9+.-]*)_(?P<version>[0-9][A-Za-z0-9.+~]*)-(?P<release>[A-Za-z0-9.+~]+)"
                      r"_(?P<arch>[a-z0-9]+)\.deb")
RPM_FILE = re.compile(r"(?P<name>[A-Za-z0-9][A-Za-z0-9+._-]*)-(?P<version>[0-9][A-Za-z0-9.+~^_]*)"
                      r"-(?P<release>[A-Za-z0-9.+~^_]+)\.(?P<arch>[a-z0-9_]+)\.rpm")
# Files that change with every update and are read first: uploaded last.
SIGNED_INDEXES = {
    f"apt/dists/{SUITE}/Release", f"apt/dists/{SUITE}/InRelease", f"apt/dists/{SUITE}/Release.gpg",
    "rpm/repodata/repomd.xml", "rpm/repodata/repomd.xml.asc", "rpm/repodata/repomd.xml.key",
}
REPO_XML = "{http://linux.duke.edu/metadata/repo}"
COMMON_XML = "{http://linux.duke.edu/metadata/common}"


@dataclass(frozen=True)
class Package:
    """A package file, by the name that nfpm gives it."""
    format: str
    name: str
    version: str
    release: str
    arch: str
    filename: str

    @property
    def path(self):
        """Where the tree keeps it."""
        if self.format == "deb":
            return f"apt/pool/{COMPONENT}/{self.name}/{self.filename}"
        return f"rpm/{self.arch}/{self.filename}"

    @property
    def group(self):
        return (self.format, self.name, self.arch)

    def newer_than(self, other):
        compare = dpkg_compare if self.format == "deb" else rpm_compare
        return (compare(self.version, other.version) or compare(self.release, other.release)) > 0


def parse(filename):
    """The package a file name stands for; refuses anything that is not one of TypeWhisper's packages."""
    for fmt, pattern, architectures in (("deb", DEB_FILE, DEB_ARCHITECTURES + ("all",)),
                                        ("rpm", RPM_FILE, RPM_ARCHITECTURES)):
        match = pattern.fullmatch(filename)
        if match:
            package = Package(fmt, match["name"], match["version"], match["release"], match["arch"], filename)
            if package.arch not in architectures:
                raise PackageError(f"{filename}: no repository takes the architecture {package.arch}")
            if not (NAME.fullmatch(package.name) or (fmt, package.name) in SETUP_PACKAGES):
                raise PackageError(f"{filename} is not one of TypeWhisper's packages")
            return package
    raise PackageError(f"{filename} is not named like a .deb or .rpm package of nfpm")


def _dpkg_order(char):
    if char == "~":
        return -1
    if char.isascii() and char.isalpha():
        return ord(char)
    return ord(char) + 256 if char else 0


def dpkg_compare(a, b):
    """dpkg's comparison of two upstream versions or revisions (verrevcmp)."""
    i = j = 0
    while i < len(a) or j < len(b):
        while (i < len(a) and not a[i].isdigit()) or (j < len(b) and not b[j].isdigit()):
            ac = _dpkg_order(a[i]) if i < len(a) and not a[i].isdigit() else 0
            bc = _dpkg_order(b[j]) if j < len(b) and not b[j].isdigit() else 0
            if ac != bc:
                return -1 if ac < bc else 1
            i += 1
            j += 1
        while i < len(a) and a[i] == "0":
            i += 1
        while j < len(b) and b[j] == "0":
            j += 1
        first = 0
        while i < len(a) and a[i].isdigit() and j < len(b) and b[j].isdigit():
            if not first and a[i] != b[j]:
                first = -1 if a[i] < b[j] else 1
            i += 1
            j += 1
        if i < len(a) and a[i].isdigit():
            return 1
        if j < len(b) and b[j].isdigit():
            return -1
        if first:
            return first
    return 0


def _rpm_segment(text, start):
    end = start
    digits = text[start].isdigit()
    while end < len(text) and text[end].isascii() and (text[end].isdigit() if digits else text[end].isalpha()):
        end += 1
    return text[start:end], end, digits


def rpm_compare(a, b):
    """rpm's comparison of two versions or releases (rpmvercmp)."""
    if a == b:
        return 0
    i = j = 0
    separator = re.compile(r"[^A-Za-z0-9~^]")
    while i < len(a) or j < len(b):
        while i < len(a) and separator.match(a[i]):
            i += 1
        while j < len(b) and separator.match(b[j]):
            j += 1
        a_tilde, b_tilde = a[i:i + 1] == "~", b[j:j + 1] == "~"
        if a_tilde or b_tilde:
            if not a_tilde:
                return 1
            if not b_tilde:
                return -1
            i += 1
            j += 1
            continue
        a_caret, b_caret = a[i:i + 1] == "^", b[j:j + 1] == "^"
        if a_caret or b_caret:
            if i >= len(a):
                return -1
            if j >= len(b):
                return 1
            if not a_caret:
                return 1
            if not b_caret:
                return -1
            i += 1
            j += 1
            continue
        if i >= len(a) or j >= len(b):
            break
        one, i, digits = _rpm_segment(a, i)
        two, j, _ = _rpm_segment(b, j)
        if not two or two[0].isdigit() != digits:
            return 1 if digits else -1
        if digits:
            one, two = one.lstrip("0"), two.lstrip("0")
            if len(one) != len(two):
                return 1 if len(one) > len(two) else -1
        if one != two:
            return 1 if one > two else -1
    if i >= len(a) and j >= len(b):
        return 0
    return -1 if i >= len(a) else 1


def run(*command, **kwargs):
    return subprocess.run(command, check=True, **kwargs)


def output(*command, **kwargs):
    return subprocess.run(command, check=True, stdout=subprocess.PIPE, text=True, **kwargs).stdout


def sha256(path):
    digest = hashlib.sha256()
    with open(path, "rb") as file:
        for block in iter(lambda: file.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def snapshot(tree):
    """Every file of the tree by its path, with its SHA-256."""
    tree = Path(tree)
    return {p.relative_to(tree).as_posix(): sha256(p) for p in sorted(tree.rglob("*")) if p.is_file()}


def tree_packages(tree):
    found = []
    for path in sorted(Path(tree).glob("apt/pool/*/*/*.deb")) + sorted(Path(tree).glob("rpm/*/*.rpm")):
        package = parse(path.name)
        if package.path != path.relative_to(tree).as_posix():
            raise PackageError(f"{path.relative_to(tree)} is not where the repository keeps {path.name}")
        found.append(package)
    return found


def check_metadata(path, package):
    """The package's own name, version and architecture must match its file name."""
    if package.format == "deb":
        fields = output("dpkg-deb", "--showformat=${Package} ${Version} ${Architecture}", "--show", str(path)).split()
        expected = [package.name, f"{package.version}-{package.release}", package.arch]
    else:
        fields = output("rpm", "-qp", "--nosignature", "--qf", "%{NAME} %{VERSION} %{RELEASE} %{ARCH}", str(path)).split()
        expected = [package.name, package.version, package.release, package.arch]
    if fields != expected:
        raise PackageError(f"{path.name} says it is {' '.join(fields)}")


def add(tree, folder):
    """Copies the packages of folder into the tree unless it has them. Returns the new and the skipped ones."""
    added, skipped = [], []
    for path in sorted(Path(folder).iterdir()):
        if not path.is_file() or path.suffix not in (".deb", ".rpm"):
            continue
        package = parse(path.name)
        check_metadata(path, package)
        target = Path(tree) / package.path
        if target.exists():
            # A published version never changes; a rebuild of it is left out.
            skipped.append(package)
            continue
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(path, target)
        target.chmod(0o644)
        added.append(package)
    return added, skipped


def prune(tree, keep):
    """Removes all but the newest keep versions of each package. Returns the removed ones."""
    groups = {}
    for package in tree_packages(tree):
        groups.setdefault(package.group, []).append(package)
    removed = []
    for group in groups.values():
        newest_first = []
        for package in group:
            index = next((i for i, other in enumerate(newest_first) if package.newer_than(other)), len(newest_first))
            newest_first.insert(index, package)
        for package in newest_first[keep:]:
            (Path(tree) / package.path).unlink()
            removed.append(package)
    for folder in sorted(Path(tree).glob("apt/pool/*/*"), reverse=True):
        if folder.is_dir() and not any(folder.iterdir()):
            folder.rmdir()
    return removed


def newest(tree, fmt, name):
    candidates = [p for p in tree_packages(tree) if p.format == fmt and p.name == name]
    best = None
    for package in candidates:
        if best is None or package.newer_than(best):
            best = package
    return best


def gpg_sign(signer, passphrase_file, *args):
    command = ["gpg", "--batch", "--yes", "--no-tty", "--local-user", signer, "--digest-algo", "SHA512"]
    if passphrase_file:
        command += ["--pinentry-mode", "loopback", "--passphrase-file", str(passphrase_file)]
    run(*command, *args)


def sign_rpms(tree, added, signer, passphrase_file):
    files = [str(Path(tree) / p.path) for p in added if p.format == "rpm"]
    if not files:
        return
    extra = f"--pinentry-mode loopback --passphrase-file {passphrase_file}" if passphrase_file else ""
    # With GPG_TTY set, rpmsign does not look for a terminal that is not there.
    run("rpmsign", "--addsign", "--define", f"_gpg_name {signer}", "--define", "_gpg_digest_algo sha512",
        "--define", f"_gpg_sign_cmd_extra_args {extra}", *files, stdout=subprocess.DEVNULL,
        env={**os.environ, "GPG_TTY": os.environ.get("GPG_TTY", "/dev/null")})


def write_compressed(path, data):
    """Writes the file plain, as .gz and as .xz; the same text gives the same files."""
    path.write_bytes(data)
    with open(path.with_name(path.name + ".gz"), "wb") as raw, gzip.GzipFile(fileobj=raw, mode="wb", mtime=0) as file:
        file.write(data)
    path.with_name(path.name + ".xz").write_bytes(lzma.compress(data))


def release_hashes(path):
    """The SHA256 entries of a Release file: {path below the suite: (sha256, size)}."""
    entries, section = {}, None
    if not path.exists():
        return entries
    for line in path.read_text(encoding="utf-8").splitlines():
        if line and not line[0].isspace():
            section = line.split(":", 1)[0]
        elif section == "SHA256" and line.strip():
            digest, size, name = line.split()
            entries[name] = (digest, int(size))
    return entries


def index_apt(tree, signer, passphrase_file):
    apt = Path(tree) / "apt"
    suite = apt / "dists" / SUITE
    previous = release_hashes(suite / "Release")
    # SHA256 only: apt fetches by-hash/ under the strongest hash the Release names.
    hash_options = ["-o", "APT::FTPArchive::MD5=false", "-o", "APT::FTPArchive::SHA1=false",
                    "-o", "APT::FTPArchive::SHA512=false"]
    for arch in DEB_ARCHITECTURES:
        folder = suite / COMPONENT / f"binary-{arch}"
        folder.mkdir(parents=True, exist_ok=True)
        (apt / "pool").mkdir(exist_ok=True)
        text = output("apt-ftparchive", *hash_options, "--arch", arch, "packages", "pool", cwd=apt)
        write_compressed(folder / "Packages", text.encode())
    for name in ("Release", "InRelease", "Release.gpg"):
        (suite / name).unlink(missing_ok=True)
    fields = {
        "Origin": "TypeWhisper", "Label": "TypeWhisper", "Suite": SUITE, "Codename": SUITE,
        "Architectures": " ".join(DEB_ARCHITECTURES), "Components": COMPONENT,
        "Description": "TypeWhisper and its plugins",
    }
    options = [*hash_options, "-o", "APT::FTPArchive::DoByHash=true"]
    for field, value in fields.items():
        options += ["-o", f"APT::FTPArchive::Release::{field}={value}"]
    release = output("apt-ftparchive", *options, "release", f"dists/{SUITE}", cwd=apt)
    (suite / "Release").write_text(release, encoding="utf-8")
    # apt-ftparchive adds the new files to by-hash/; keep the ones the
    # previous Release named, for clients that read it just before this one.
    keep = {digest for digest, _ in previous.values()} | {digest for digest, _ in release_hashes(suite / "Release").values()}
    for path in suite.glob(f"{COMPONENT}/binary-*/by-hash/*/*"):
        if path.parent.name != "SHA256" or path.name not in keep:
            path.unlink()
    for path in sorted(suite.glob(f"{COMPONENT}/binary-*/by-hash/*"), reverse=True):
        if path.is_dir() and not any(path.iterdir()):
            path.rmdir()
    gpg_sign(signer, passphrase_file, "--clearsign", "--output", str(suite / "InRelease"), str(suite / "Release"))
    gpg_sign(signer, passphrase_file, "--armor", "--detach-sign", "--output", str(suite / "Release.gpg"),
             str(suite / "Release"))


def index_rpm(tree, key, signer, passphrase_file):
    rpm = Path(tree) / "rpm"
    for arch in RPM_ARCHITECTURES:
        (rpm / arch).mkdir(parents=True, exist_ok=True)
    for name in ("repomd.xml.asc", "repomd.xml.key"):
        (rpm / "repodata" / name).unlink(missing_ok=True)
    # Old metadata stays a day for clients that read the previous repomd.xml.
    run("createrepo_c", "--quiet", "--update", "--general-compress-type", "gz", "--checksum", "sha256",
        "--retain-old-md-by-age", "1d", str(rpm))
    repomd = rpm / "repodata/repomd.xml"
    gpg_sign(signer, passphrase_file, "--armor", "--detach-sign", "--output", str(repomd) + ".asc", str(repomd))
    shutil.copyfile(key, rpm / "repodata/repomd.xml.key")


def place_fixed_files(tree, key):
    """The public key and the newest setup packages under their fixed names."""
    shutil.copyfile(key, Path(tree) / "typewhisper.asc")
    for (fmt, name), (fixed, _) in SETUP_PACKAGES.items():
        package = newest(tree, fmt, name)
        target = Path(tree) / fixed
        if package:
            shutil.copyfile(Path(tree) / package.path, target)
        else:
            target.unlink(missing_ok=True)


def classify(path):
    """Which upload a changed file belongs to: content never changes once
    published, indexes change with each update, and the signed indexes go last."""
    if path in SIGNED_INDEXES:
        return "signed"
    if (path.startswith("apt/pool/") or "/by-hash/" in path or re.fullmatch(r"rpm/[^/]+/[^/]+\.rpm", path)
            or path.startswith("rpm/repodata/")):
        return "content"
    return "indexes"


def changes(before, after, replaceable=()):
    """The uploads and deletions that turn the published tree into the new one.
    Files in replaceable were uploaded but never named by a signed index."""
    result = {"content": [], "indexes": [], "signed": [], "delete": []}
    for path, digest in after.items():
        if before.get(path) == digest:
            continue
        kind = classify(path)
        if kind == "content" and path in before and path not in replaceable:
            raise PackageError(f"{path} is already published with other content; published files never change")
        result[kind].append(path)
    result["delete"] = sorted(set(before) - set(after))
    return result


def write_changes(folder, result, added, skipped, removed, keep, leftovers=()):
    folder = Path(folder)
    folder.mkdir(parents=True, exist_ok=True)
    for kind, paths in result.items():
        (folder / f"{kind}.txt").write_text("".join(f"{p}\n" for p in paths), encoding="utf-8")
    lines = ["| Package | Change |", "| --- | --- |"]
    lines += [f"| `{p.filename}` | added |" for p in added]
    lines += [f"| `{p.filename}` | already published |" for p in skipped]
    lines += [f"| `{p.filename}` | removed, older than the newest {keep} |" for p in removed]
    lines += [f"| `{p.filename}` | left over from an interrupted publication |" for p in leftovers]
    (folder / "summary.md").write_text("\n".join(lines) + "\n", encoding="utf-8")


def update(args):
    tree, key = Path(args.tree), Path(args.key)
    tree.mkdir(parents=True, exist_ok=True)
    packages.check_key(key)
    before = snapshot(tree)
    leftovers, stale = [], False
    published_key = tree / "typewhisper.asc"
    key_changed = published_key.is_file() and published_key.read_bytes() != key.read_bytes()
    if before:
        leftovers, stale = published_state(tree, key)
        for package in leftovers:
            (tree / package.path).unlink()
            print(f"left over from an interrupted publication: {package.filename}")
    old_key = published_key.read_bytes() if key_changed else None
    added, skipped = add(tree, args.packages)
    sign_rpms(tree, added, args.signer, args.passphrase_file)
    removed = prune(tree, args.keep)
    for package in added:
        print(f"added {package.filename}")
    for package in skipped:
        print(f"already published: {package.filename}")
    for package in removed:
        print(f"removed {package.filename}")
    if key_changed:
        print("The public key changed")
    if added or removed or key_changed or leftovers or stale or args.reindex or not before:
        place_fixed_files(tree, key)
        index_apt(tree, args.signer, args.passphrase_file)
        index_rpm(tree, key, args.signer, args.passphrase_file)
    else:
        print("Nothing new to publish")
    verify_tree(tree, key)
    if old_key and not args.key_switch:
        check_published_key_verifies(tree, old_key, added)
    result = changes(before, snapshot(tree), {p.path for p in leftovers})
    if args.changes:
        write_changes(args.changes, result, added, skipped, removed, args.keep, leftovers)


def published_state(tree, key):
    """What the signed indexes of the downloaded tree name, checked against
    the key. Returns the package files that no signed index names, left over
    from a publication that stopped before its indexes went out, and whether
    a plain index is newer than InRelease. Every file the signed indexes name
    must be there; a tree without them, such as an incomplete download, stops
    the update before anything is signed."""
    tree = Path(tree)
    suite = tree / "apt/dists" / SUITE
    repomd = tree / "rpm/repodata/repomd.xml"
    has_apt, has_rpm = (suite / "InRelease").is_file(), repomd.is_file()
    if has_apt != has_rpm:
        raise PackageError("the tree has the signed indexes of only one of the repositories; "
                           "it is incomplete, or a publication stopped while it uploaded them")
    listed, stale = set(), False
    if has_apt:
        with tempfile.TemporaryDirectory(prefix="twr", dir="/tmp") as folder:
            os.chmod(folder, 0o700)
            keys = keyring(key, folder)
            release = Path(folder) / "Release"
            result = subprocess.run(["gpgv", "--keyring", str(keys), "--output", str(release), str(suite / "InRelease")],
                                    stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
            if result.returncode != 0:
                raise PackageError(f"bad signature on {suite / 'InRelease'}:\n{result.stdout.strip()}")
            apt_files, stale = apt_listed(tree, release_hashes(release), by_hash=True)
            listed |= apt_files
            gpgv(keys, Path(str(repomd) + ".asc"), repomd)
            listed |= rpm_listed(tree)
    leftovers = [p for p in tree_packages(tree) if p.path not in listed]
    return leftovers, stale


def check_published_key_verifies(tree, old_key, added):
    """With a changed key, the signatures must still verify with the key that
    machines have now, or they could not update to the new key either."""
    with tempfile.TemporaryDirectory(prefix="twr", dir="/tmp") as folder:
        os.chmod(folder, 0o700)
        old = Path(folder) / "published.asc"
        old.write_bytes(old_key)
        try:
            keys = keyring(old, folder)
            gpgv(keys, Path(tree) / "apt/dists" / SUITE / "InRelease")
            repomd = Path(tree) / "rpm/repodata/repomd.xml"
            gpgv(keys, Path(str(repomd) + ".asc"), repomd)
            check_rpm_signatures(tree, [Path(tree) / p.path for p in added if p.format == "rpm"], old, folder)
        except PackageError as error:
            raise PackageError(
                "the new signatures do not verify with the key that is published now, so machines that have it "
                "could not update to the new one. Sign with a subkey that the published key already has until "
                "users have the new repository packages (docs/native-packages.md, \"The key\"), or pass "
                f"--key-switch if that subkey is lost.\n{error}") from None


def keyring(key, folder):
    """A binary keyring for gpgv from the armored public key."""
    path = Path(folder) / "keyring.gpg"
    run("gpg", "--batch", "--quiet", "--homedir", str(folder), "--dearmor", "--output", str(path), str(key))
    return path


def gpgv(keys, *files):
    result = subprocess.run(["gpgv", "--keyring", str(keys), *map(str, files)],
                            stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    if result.returncode != 0:
        raise PackageError(f"bad signature on {files[0]}:\n{result.stdout.strip()}")


def check_file(path, size, digest, what):
    if not path.is_file():
        raise PackageError(f"{what} names {path}, which is missing")
    if path.stat().st_size != size or sha256(path) != digest:
        raise PackageError(f"{path} does not match its entry in {what}")


def paragraphs(text):
    for block in text.strip().split("\n\n"):
        fields, last = {}, None
        for line in block.splitlines():
            if line[:1].isspace() and last:
                fields[last] += "\n" + line
            elif ":" in line:
                last, value = line.split(":", 1)
                fields[last] = value.strip()
        if fields:
            yield fields


def apt_listed(tree, entries, by_hash=False):
    """The .deb files that the Packages indexes in a Release's entries name,
    each checked for its size and SHA-256. With by_hash, an index may come
    from by-hash/ when the plain file is newer. Returns them and whether a
    plain index differs."""
    apt = Path(tree) / "apt"
    suite = apt / "dists" / SUITE
    listed, stale = set(), False
    for arch in DEB_ARCHITECTURES:
        name = f"{COMPONENT}/binary-{arch}/Packages"
        if name not in entries:
            raise PackageError(f"Release does not name {name}")
        digest, size = entries[name]
        index = suite / name
        if not index.is_file() or index.stat().st_size != size or sha256(index) != digest:
            if not by_hash:
                raise PackageError(f"{index.relative_to(tree)} does not match its entry in Release")
            stale = True
            index = suite / Path(name).parent / "by-hash/SHA256" / digest
            check_file(index, size, digest, "InRelease")
        for fields in paragraphs(index.read_text(encoding="utf-8")):
            check_file(apt / fields["Filename"], int(fields["Size"]), fields["SHA256"], f"binary-{arch}/Packages")
            listed.add(f"apt/{fields['Filename']}")
    return listed, stale


def verify_apt(tree, keys):
    apt = tree / "apt"
    suite = apt / "dists" / SUITE
    gpgv(keys, suite / "InRelease")
    gpgv(keys, suite / "Release.gpg", suite / "Release")
    release = (suite / "Release").read_text(encoding="utf-8")
    if release not in (suite / "InRelease").read_text(encoding="utf-8"):
        raise PackageError("InRelease does not hold the text of Release")
    entries = release_hashes(suite / "Release")
    by_hash = re.search(r"^Acquire-By-Hash: yes$", release, re.MULTILINE)
    for name, (digest, size) in entries.items():
        check_file(suite / name, size, digest, "Release")
        if by_hash:
            check_file(suite / Path(name).parent / "by-hash/SHA256" / digest, size, digest, "Release")
    listed, _ = apt_listed(tree, entries)
    for path in apt.glob("pool/*/*/*.deb"):
        if path.relative_to(tree).as_posix() not in listed:
            raise PackageError(f"no Packages index names {path.relative_to(tree)}")


def rpm_listed(tree):
    """The .rpm files that the metadata of repomd.xml names, each checked for
    its size and SHA-256, like the metadata files themselves."""
    rpm = Path(tree) / "rpm"
    listed = set()
    for data in ElementTree.parse(rpm / "repodata/repomd.xml").getroot().iter(f"{REPO_XML}data"):
        location = data.find(f"{REPO_XML}location").get("href")
        checksum = data.find(f"{REPO_XML}checksum")
        size = data.find(f"{REPO_XML}size")
        path = rpm / location
        if checksum.get("type") != "sha256":
            raise PackageError(f"repomd.xml names {location} with a {checksum.get('type')} checksum")
        if not path.is_file() or sha256(path) != checksum.text or (size is not None and path.stat().st_size != int(size.text)):
            raise PackageError(f"{path.relative_to(tree)} does not match its entry in repomd.xml")
        if data.get("type") == "primary":
            with gzip.open(path) as file:
                for package in ElementTree.parse(file).getroot().iter(f"{COMMON_XML}package"):
                    href = package.find(f"{COMMON_XML}location").get("href")
                    digest = package.find(f"{COMMON_XML}checksum").text
                    size = int(package.find(f"{COMMON_XML}size").get("package"))
                    check_file(rpm / href, size, digest, "primary.xml")
                    listed.add(f"rpm/{href}")
    return listed


def check_rpm_signatures(tree, files, key, folder):
    if not files:
        return
    database = Path(tempfile.mkdtemp(prefix="rpmdb", dir=folder))
    run("rpm", "--dbpath", str(database), "--import", str(key))
    for path in files:
        result = subprocess.run(["rpm", "--dbpath", str(database), "--checksig", str(path)],
                                stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
        if result.returncode != 0 or not result.stdout.rstrip().endswith("digests signatures OK"):
            raise PackageError(f"{Path(path).relative_to(tree)} is not signed with the key: {result.stdout.strip()}")


def verify_rpm(tree, key, keys, folder):
    rpm = tree / "rpm"
    repomd = rpm / "repodata/repomd.xml"
    gpgv(keys, Path(str(repomd) + ".asc"), repomd)
    if (rpm / "repodata/repomd.xml.key").read_bytes() != Path(key).read_bytes():
        raise PackageError("repomd.xml.key is not the public key")
    listed = rpm_listed(tree)
    files = sorted(rpm.glob("*/*.rpm"))
    for path in files:
        if path.relative_to(tree).as_posix() not in listed:
            raise PackageError(f"repomd.xml does not name {path.relative_to(tree)}")
    check_rpm_signatures(tree, files, key, folder)


def package_file(path, installed):
    """The content of one file of a .deb or .rpm package."""
    if path.suffix == ".deb":
        archive = subprocess.run(["dpkg-deb", "--fsys-tarfile", str(path)], check=True, stdout=subprocess.PIPE).stdout
        return subprocess.run(["tar", "-xOf", "-", f".{installed}"], input=archive, check=True,
                              stdout=subprocess.PIPE).stdout
    archive = subprocess.run(["rpm2cpio", str(path)], check=True, stdout=subprocess.PIPE).stdout
    return subprocess.run(["cpio", "-i", "--quiet", "--to-stdout", f".{installed}"], input=archive, check=True,
                          stdout=subprocess.PIPE).stdout


def verify_tree(tree, key):
    """Checks the signatures and indexes against the key, and that
    typewhisper.asc, repomd.xml.key and the newest repository packages hold
    exactly this key."""
    tree = Path(tree)
    if (tree / "typewhisper.asc").read_bytes() != Path(key).read_bytes():
        raise PackageError("typewhisper.asc is not the public key")
    for (fmt, name), (fixed, installed) in SETUP_PACKAGES.items():
        package = newest(tree, fmt, name)
        if not package:
            continue
        if (tree / fixed).read_bytes() != (tree / package.path).read_bytes():
            raise PackageError(f"{fixed} is not the newest {name}")
        if package_file(tree / package.path, installed) != Path(key).read_bytes():
            raise PackageError(f"{package.filename} installs another key than {key}; a changed key needs a new "
                               "version of the repository packages (REPO_PACKAGE_VERSION in packages.py)")
    with tempfile.TemporaryDirectory(prefix="twr", dir="/tmp") as folder:
        os.chmod(folder, 0o700)
        keys = keyring(key, folder)
        verify_apt(tree, keys)
        verify_rpm(tree, key, keys, folder)


def verify(args):
    tree = Path(args.tree)
    if not tree.is_dir() or not any(tree.iterdir()):
        raise PackageError(f"{tree} is empty")
    verify_tree(tree, args.key)
    print(f"{tree}: signatures and indexes match the key and the files")


def signer(args):
    """The key in gpg's keyring that signs for the public key."""
    fingerprints = set(packages.check_key(args.key))
    listing = output("gpg", "--batch", "--with-colons", "--list-secret-keys")
    found, records = None, [line.split(":") for line in listing.splitlines()]
    for index, record in enumerate(records):
        if record[0] != "sec":
            continue
        fingerprint = next(r[9] for r in records[index + 1:] if r[0] == "fpr")
        if fingerprint not in fingerprints:
            continue
        block = [record]
        for other in records[index + 1:]:
            if other[0] == "sec":
                break
            if other[0] == "ssb":
                block.append(other)
        # Field 15 is "#" when gpg has only a stub of that secret key.
        usable = [r for r in block if "s" in r[11] and r[14] != "#" and r[1] not in ("e", "r", "d", "i")]
        if not usable:
            raise PackageError(f"gpg has no usable secret signing key for {fingerprint}")
        if record[14] != "#":
            print("Warning: gpg holds the secret primary key; CI needs only the signing subkey "
                  "(gpg --export-secret-subkeys)", file=sys.stderr)
        found = fingerprint
    if not found:
        raise PackageError(f"gpg has no secret key for {', '.join(sorted(fingerprints))}, the key in {args.key}")
    print(found)


def release_packages(args):
    """The packages of a release, {name: version}: the app or plugins at the
    versions in Cargo.toml and their manifests. A tag must name that version."""
    wanted, plugins = {}, list(args.plugin)
    app = args.app
    if args.tag:
        if args.tag.startswith("plugin-"):
            plugins.append(plugin_release.plugin_for_tag(args.tag).slug)
        elif args.tag == f"v{packages.app_version()}":
            app = True
        else:
            raise PackageError(f"{args.tag} is neither v{packages.app_version()}, the app's version in Cargo.toml, "
                               "nor plugin-<slug>-v<version>")
    if app:
        wanted[packages.APP] = packages.app_version()
    for slug in plugins:
        plugin = plugin_release.Plugin(slug)
        wanted[plugin.meta["packageName"]] = plugin.version
    if not wanted:
        raise PackageError("name the release with --app, --plugin or --tag")
    return wanted


def names(args):
    for name, version in release_packages(args).items():
        print(f"{name} {version}")


def select(args):
    """Copies the packages of a release out of the artifacts."""
    wanted = release_packages(args)
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    found = {}
    for path in sorted(Path(args.artifacts).rglob("*")):
        if path.suffix not in (".deb", ".rpm") or not path.is_file():
            continue
        package = parse(path.name)
        if wanted.get(package.name) == package.version:
            found.setdefault(package.name, []).append(package.filename)
            shutil.copyfile(path, out / path.name)
    for name, version in wanted.items():
        files = found.get(name, [])
        # A .deb and an .rpm for each architecture.
        if len(files) != 4:
            raise PackageError(f"expected the .deb and .rpm of {name} {version} for x86_64 and aarch64, "
                               f"found {', '.join(files) or 'none'}")
        print("\n".join(files))


def test_key(args):
    """A key like TypeWhisper's: an RSA primary key that only certifies, a
    signing subkey with a passphrase, the public key and the secret subkey
    exported. For tests only; it expires the next day."""
    folder = Path(args.folder)
    folder.mkdir(parents=True, exist_ok=True)
    passphrase = folder / "passphrase"
    passphrase.write_text("test passphrase\n", encoding="utf-8")
    passphrase.chmod(0o600)
    with tempfile.TemporaryDirectory(prefix="twk", dir="/tmp") as home:
        base = ["gpg", "--homedir", home, "--batch", "--quiet", "--pinentry-mode", "loopback",
                "--passphrase-file", str(passphrase)]
        run(*base, "--quick-gen-key", "TypeWhisper test packages <test@example.invalid>", "rsa3072", "cert", "1d")
        fingerprint = next(line.split(":")[9] for line in output(*base, "--with-colons", "--list-keys").splitlines()
                           if line.startswith("fpr:"))
        run(*base, "--quick-add-key", fingerprint, "rsa3072", "sign", "1d")
        run(*base, "--yes", "--armor", "--output", str(folder / "public.asc"), "--export", fingerprint)
        run(*base, "--yes", "--armor", "--output", str(folder / "signing.asc"), "--export-secret-subkeys", fingerprint)
        run("gpgconf", "--homedir", home, "--kill", "all")
    (folder / "signing.asc").chmod(0o600)
    print(fingerprint)


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    commands = parser.add_subparsers(dest="command", required=True)
    for name, run_command, text in (("names", names, "print the packages of a release and their versions"),
                                    ("select", select, "copy the packages of a release out of the CI artifacts")):
        command = commands.add_parser(name, help=text)
        if name == "select":
            command.add_argument("artifacts")
            command.add_argument("out")
        command.add_argument("--app", action="store_true", help="the app at the version in Cargo.toml")
        command.add_argument("--plugin", action="append", default=[], help="a plugin at the version in its manifest")
        command.add_argument("--tag", help="v<version> for the app, plugin-<slug>-v<version> for a plugin")
        command.set_defaults(run=run_command)
    command = commands.add_parser("signer", help="print the fingerprint gpg signs with for the public key")
    command.add_argument("key", nargs="?", default=str(KEY))
    command.set_defaults(run=signer)
    command = commands.add_parser("update", help="add packages to the tree and write and sign its indexes")
    command.add_argument("tree")
    command.add_argument("packages")
    command.add_argument("--signer", required=True, help="fingerprint of the key to sign with")
    command.add_argument("--key", default=str(KEY), help="the public key")
    command.add_argument("--passphrase-file")
    command.add_argument("--keep", type=int, default=KEEP, help="versions of each package to keep")
    command.add_argument("--changes", help="folder for the lists of files to upload and delete")
    command.add_argument("--reindex", action="store_true", help="write the indexes even without new packages")
    command.add_argument("--key-switch", action="store_true",
                         help="accept signatures that the published key cannot check, when its signing subkey is lost")
    command.set_defaults(run=update)
    command = commands.add_parser("verify", help="check a tree's signatures and indexes")
    command.add_argument("tree")
    command.add_argument("--key", default=str(KEY))
    command.set_defaults(run=verify)
    command = commands.add_parser("test-key", help="make a throwaway key for tests")
    command.add_argument("folder")
    command.set_defaults(run=test_key)
    args = parser.parse_args()
    if getattr(args, "keep", 1) < 1:
        parser.error("--keep must be 1 or more")
    try:
        args.run(args)
    except (PackageError, plugin_release.ReleaseError, OSError, subprocess.CalledProcessError) as error:
        sys.exit(f"repos.py: {error}")


if __name__ == "__main__":
    main()
