#!/usr/bin/env python3
"""Builds TypeWhisper's .deb and .rpm packages with nfpm from staged files.

    packages.py plugin <slug> <stage> <out-dir> --arch x86_64|aarch64
    packages.py app <stage> <out-dir> --arch x86_64|aarch64 --format deb|rpm
    packages.py repo <out-dir> [--key <file>]
    packages.py check-key [<file>]

A stage folder holds `files/`, the package's files at their installed paths,
and `licenses/`, its license notices. The scripts in container/ build and
stage the files, then call this; docs/native-packages.md describes the whole
build. nfpm must be on PATH.

`app` takes the dependencies from the executables and libraries in the stage,
as the distributions' own tools do: dpkg-shlibdeps for the .deb (in Debian),
rpm's elfdeps for the .rpm (in openSUSE). Libraries the stage brings along
under /usr/lib/typewhisper/lib satisfy their own part.

`repo` builds the packages that set up TypeWhisper's package repositories:
typewhisper-archive-keyring (.deb) and typewhisper-repo (.rpm). They hold only
fixed files: the public key and the repository definitions from
packaging/repo/. `check-key` refuses a file without a public key, private
keys, and anything but valid public keys, and prints their fingerprints.
"""
import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile
import tomllib
import xml.etree.ElementTree as ElementTree
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO / "tools/catalog"))
import plugin_release  # noqa: E402

MAINTAINER = "TypeWhisper <hello@typewhisper.com>"
VENDOR = "TypeWhisper"
HOMEPAGE = "https://typewhisper.com"
LICENSE = "GPL-3.0-or-later"
APP = "typewhisper"
APP_ID = "com.typewhisper.TypeWhisper"
PLUGIN_DIR = "/usr/lib/typewhisper/plugins"
BUNDLED_LIB_DIR = "/usr/lib/typewhisper/lib"
# The architectures as uname -m names them, and as nfpm does.
ARCHITECTURES = {"x86_64": "amd64", "aarch64": "arm64"}
# The release of each package version. Raise it to rebuild the same version.
RELEASE = os.environ.get("PACKAGE_RELEASE", "1")

KEY = REPO / "packaging/repo/typewhisper-archive-keyring.asc"
# Where the repository packages install the key.
DEB_KEYRING = "/usr/share/keyrings/typewhisper-archive-keyring.asc"
RPM_KEY = "/etc/pki/rpm-gpg/RPM-GPG-KEY-typewhisper"
# Raise it with every change to the key or the repository definitions.
REPO_PACKAGE_VERSION = "1.0.0"
PUBLIC_KEY_BEGIN = "-----BEGIN PGP PUBLIC KEY BLOCK-----"
PUBLIC_KEY_END = "-----END PGP PUBLIC KEY BLOCK-----"

# The oldest GTK and libadwaita the app runs with: its Cargo features v4_18
# and v1_7. Sonames do not say it, so the .rpm names the packages, which
# Fedora and openSUSE call differently. The .deb gets this from dpkg-shlibdeps.
RPM_MINIMUM_VERSIONS = [
    "(gtk4 >= 4.18 or libgtk-4-1 >= 4.18)",
    "(libadwaita >= 1.7 or libadwaita-1-0 >= 1.7)",
]

# File Transcription and the HTTP API read files with GStreamer's plugins,
# which no soname names. Base has the decoding pipeline, Ogg, Vorbis and Opus;
# Good has WAV, FLAC, MP3, MP4 and Matroska; libav adds AAC and WMA. Fedora
# and openSUSE name them differently.
GSTREAMER_DEPENDS = {
    "deb": ["gstreamer1.0-plugins-base", "gstreamer1.0-plugins-good"],
    "rpm": [
        "(gstreamer1-plugins-base or gstreamer-plugins-base)",
        "(gstreamer1-plugins-good or gstreamer-plugins-good)",
    ],
}
# Bad reads W64, NIST, IRCAM, PAF and SDS through libsndfile, AIFF-C with
# float samples and WAV with IMA ADPCM samples.
GSTREAMER_RECOMMENDS = {
    "deb": ["gstreamer1.0-libav", "gstreamer1.0-plugins-bad"],
    "rpm": [
        "(gstreamer1-plugin-libav or gstreamer-plugins-libav)",
        "(gstreamer1-plugins-bad-free or gstreamer-plugins-bad)",
    ],
}


class PackageError(Exception):
    pass


def app_version():
    cargo = tomllib.loads((REPO / "Cargo.toml").read_text(encoding="utf-8"))
    return cargo["workspace"]["package"]["version"]


def app_description():
    """The summary and the first paragraph of the app's AppStream template."""
    root = ElementTree.parse(REPO / "packaging/com.typewhisper.TypeWhisper.metainfo.xml.in").getroot()
    summary = " ".join(root.findtext("summary", "").split())
    paragraph = " ".join(root.findtext("description/p", "").split())
    return f"{summary}\n{paragraph}"


def is_elf(path):
    with open(path, "rb") as file:
        return file.read(4) == b"\x7fELF"


def elf_files(stage):
    files = stage / "files"
    return sorted(p for p in files.rglob("*") if p.is_file() and not p.is_symlink() and is_elf(p))


def deb_depends(elves):
    """The shlibs:Depends that dpkg-shlibdeps finds for the ELF files."""
    with tempfile.TemporaryDirectory() as tmp:
        (Path(tmp) / "debian").mkdir()
        (Path(tmp) / "debian/control").write_text(
            f"Source: {APP}\n\nPackage: {APP}\nArchitecture: any\n", encoding="utf-8")
        output = subprocess.run(["dpkg-shlibdeps", "-O", *(f"-e{path}" for path in elves)],
                                cwd=tmp, check=True, stdout=subprocess.PIPE, text=True).stdout
    for line in output.splitlines():
        if line.startswith("shlibs:Depends="):
            return [item.strip() for item in line.split("=", 1)[1].split(",") if item.strip()]
    raise PackageError("dpkg-shlibdeps found no dependencies")


def elfdeps(flag, paths):
    if not paths:
        return set()
    output = subprocess.run(["/usr/lib/rpm/elfdeps", flag], input="".join(f"{p}\n" for p in paths),
                            check=True, stdout=subprocess.PIPE, text=True).stdout
    return {line.strip() for line in output.splitlines() if line.strip()}


def rpm_requires(stage):
    """What rpmbuild would require for the ELF files, less what the bundled libraries provide."""
    elves = elf_files(stage)
    bundled = [p for p in elves if ("/" + p.relative_to(stage / "files").as_posix()).startswith(BUNDLED_LIB_DIR + "/")]
    return sorted(elfdeps("--requires", elves) - elfdeps("--provides", bundled))


def copyright_file(name, path):
    """/usr/share/doc/<name>/copyright, which every Debian package has."""
    path.write_text(
        f"{name}, part of TypeWhisper for Linux\n"
        "Source: https://github.com/TypeWhisper/typewhisper-linux\n\n"
        f"License: {LICENSE}\n"
        " On Debian systems, the full text of the GNU General Public License version 3\n"
        " is in /usr/share/common-licenses/GPL-3.\n\n"
        f"/usr/share/doc/{name}/licenses/ holds the license texts, with those of\n"
        "the code from other projects that the package carries.\n", encoding="utf-8")


def mode(path):
    return 0o755 if os.access(path, os.X_OK) else 0o644


def tree(root, dest, owned, extra=None):
    """nfpm contents for the files below root, installed below dest. Directories
    at or below one of the owned paths belong to the package."""
    entries = []
    for path in sorted(root.rglob("*")):
        installed = f"{dest.rstrip('/')}/{path.relative_to(root).as_posix()}"
        if path.is_symlink():
            entries.append({"src": os.readlink(path), "dst": installed, "type": "symlink"})
        elif path.is_dir():
            if any(installed == o or installed.startswith(o + "/") for o in owned):
                entries.append({"dst": installed, "type": "dir", "file_info": {"mode": 0o755}})
        else:
            entry = {"src": str(path), "dst": installed, "file_info": {"mode": mode(path)}}
            entry.update(extra or {})
            entries.append(entry)
    return entries


def contents(name, stage, fmt, owned, config_files=()):
    """The files of the stage, its license notices where the format keeps them,
    and the folders the package owns. The installed paths in config_files are
    configuration that an update leaves alone once the user changed it."""
    stage = Path(stage)
    if not (stage / "files").is_dir() or not (stage / "licenses").is_dir():
        raise PackageError(f"{stage} needs the folders files/ and licenses/")
    entries = tree(stage / "files", "/", owned)
    for entry in entries:
        if entry["dst"] in config_files:
            entry["type"] = "config|noreplace"
    for path in owned:
        if not (stage / "files" / path.lstrip("/")).is_dir():
            raise PackageError(f"{stage}/files has no {path}")
        entries.append({"dst": path, "type": "dir", "file_info": {"mode": 0o755}})
    if fmt == "deb":
        doc = f"/usr/share/doc/{name}"
        copyright_path = stage / "debian-copyright"
        copyright_file(name, copyright_path)
        entries.append({"dst": doc, "type": "dir", "file_info": {"mode": 0o755}})
        entries.append({"src": str(copyright_path), "dst": f"{doc}/copyright", "file_info": {"mode": 0o644}})
        entries += tree(stage / "licenses", f"{doc}/licenses", [f"{doc}/licenses"])
        entries.append({"dst": f"{doc}/licenses", "type": "dir", "file_info": {"mode": 0o755}})
    else:
        licenses = f"/usr/share/licenses/{name}"
        entries.append({"dst": licenses, "type": "dir", "file_info": {"mode": 0o755}})
        entries += tree(stage / "licenses", licenses, [licenses], {"type": "license"})
    # nfpm wants each path once; a folder can come from the stage and the owned list.
    unique = {}
    for entry in entries:
        unique.setdefault(entry["dst"], entry)
    return list(unique.values())


def config(name, version, arch, description, depends, entries, section="utils", recommends=()):
    return {
        "name": name,
        "arch": arch,
        "platform": "linux",
        "version": version,
        "release": RELEASE,
        "section": section,
        "priority": "optional",
        "maintainer": MAINTAINER,
        "vendor": VENDOR,
        "homepage": HOMEPAGE,
        "license": LICENSE,
        "description": description,
        "depends": depends,
        "recommends": list(recommends),
        "contents": entries,
    }


def nfpm(package, fmt, out):
    """Writes the nfpm configuration and builds the package into out."""
    out = Path(out)
    out.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory() as tmp:
        # nfpm reads YAML, and JSON is YAML.
        path = Path(tmp) / f"{package['name']}.{fmt}.yaml"
        path.write_text(json.dumps(package, indent=2), encoding="utf-8")
        subprocess.run(["nfpm", "package", "--config", str(path), "--packager", fmt,
                        "--target", f"{out}/"], check=True)


def nfpm_arch(arch):
    if arch not in ARCHITECTURES:
        raise PackageError(f"no packages for {arch}; only for {', '.join(ARCHITECTURES)}")
    return ARCHITECTURES[arch]


def plugin(args):
    meta = plugin_release.Plugin(args.slug)
    name = meta.meta.get("packageName")
    if not name:
        raise PackageError(f"packaging/plugin-catalog.json gives {args.slug} no packageName")
    summary, _, _ = plugin_release.description(meta)
    description = f"{meta.manifest['name']} plugin for TypeWhisper\n{summary}."
    folder = f"{PLUGIN_DIR}/{meta.id}"
    host = meta.manifest["minHostVersion"]
    for fmt, depends in (("deb", [f"{APP} (>= {host})"]), ("rpm", [f"{APP} >= {host}"])):
        entries = contents(name, args.stage, fmt, [folder])
        nfpm(config(name, meta.version, nfpm_arch(args.arch), description, depends, entries), fmt, args.out)


def app(args):
    stage = Path(args.stage)
    if args.format == "deb":
        depends = deb_depends(elf_files(stage))
    else:
        depends = RPM_MINIMUM_VERSIONS + rpm_requires(stage)
    depends += GSTREAMER_DEPENDS[args.format]
    owned = ["/usr/lib/typewhisper", "/usr/share/gnome-shell/extensions/typewhisper@typewhisper.com"]
    entries = contents(APP, stage, args.format, owned)
    package = config(APP, app_version(), nfpm_arch(args.arch), app_description(), depends, entries,
                     recommends=GSTREAMER_RECOMMENDS[args.format])
    nfpm(package, args.format, args.out)


def check_key(path):
    """Refuses the placeholder, private keys and anything but valid public keys.
    Returns the fingerprints of the keys."""
    text = Path(path).read_text(encoding="utf-8")
    if "PRIVATE KEY" in text or "SECRET KEY" in text:
        raise PackageError(f"{path} holds a private key. Never commit it; the file takes only the public key.")
    if PUBLIC_KEY_BEGIN not in text:
        raise PackageError(
            f"{path} holds no public key: TypeWhisper's key for the package repositories "
            "has not been added yet. docs/native-packages.md says how to add it.")
    stripped = text.strip()
    if not stripped.startswith(PUBLIC_KEY_BEGIN) or not stripped.endswith(PUBLIC_KEY_END):
        raise PackageError(f"{path} must hold exactly one ASCII-armored public key block and nothing else")
    if not shutil.which("gpg"):
        raise PackageError("checking the key needs gpg")
    with tempfile.TemporaryDirectory() as home:
        result = subprocess.run(["gpg", "--homedir", home, "--batch", "--with-colons", "--show-keys", str(path)],
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    records = [line.split(":") for line in result.stdout.splitlines()]
    keys = [r for r in records if r[0] == "pub"]
    if result.returncode != 0 or not keys:
        raise PackageError(f"gpg cannot read {path}: {result.stderr.strip()}")
    if any(r[0] in ("sec", "ssb") for r in records):
        raise PackageError(f"{path} holds a private key. Never commit it; the file takes only the public key.")
    fingerprints, primary = [], False
    for record in records:
        if record[0] == "pub":
            if record[1] in ("e", "r"):
                raise PackageError(f"a key in {path} is {'expired' if record[1] == 'e' else 'revoked'}")
            primary = True
        elif record[0] == "fpr" and primary:
            fingerprints.append(record[9])
            primary = False
    return fingerprints


def repo_package(name, fmt, key, files, description, out):
    """A package of fixed files: the key at each of its paths, and the
    repository definitions of packaging/repo/ as configuration."""
    with tempfile.TemporaryDirectory() as tmp:
        stage = Path(tmp)
        for installed, source in [*((path, key) for path in files["key"]), *files["config"].items()]:
            path = stage / "files" / installed.lstrip("/")
            path.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(source, path)
            path.chmod(0o644)
        (stage / "licenses").mkdir()
        shutil.copyfile(REPO / "LICENSE", stage / "licenses/LICENSE")
        entries = contents(name, stage, fmt, [], config_files=set(files["config"]))
        nfpm(config(name, REPO_PACKAGE_VERSION, "all", description, [], entries, section="misc"), fmt, out)


def repo(args):
    key = Path(args.key)
    fingerprints = check_key(key)
    print(f"Repository key: {', '.join(fingerprints)}")
    definitions = REPO / "packaging/repo"
    repo_package(
        "typewhisper-archive-keyring", "deb", key, {
            "key": [DEB_KEYRING],
            "config": {"/etc/apt/sources.list.d/typewhisper.sources": definitions / "typewhisper.sources"},
        },
        "TypeWhisper's package repository for apt\n"
        "Sets up apt to install TypeWhisper and its plugins from packages.typewhisper.com "
        "and to check them with TypeWhisper's OpenPGP key.", args.out)
    repo_package(
        "typewhisper-repo", "rpm", key, {
            "key": [RPM_KEY],
            "config": {
                "/etc/yum.repos.d/typewhisper.repo": definitions / "dnf/typewhisper.repo",
                "/etc/zypp/repos.d/typewhisper.repo": definitions / "zypp/typewhisper.repo",
            },
        },
        "TypeWhisper's package repository for dnf and zypper\n"
        "Sets up dnf and zypper to install TypeWhisper and its plugins from packages.typewhisper.com "
        "and to check them with TypeWhisper's OpenPGP key.", args.out)


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    commands = parser.add_subparsers(dest="command", required=True)
    command = commands.add_parser("plugin", help="build a plugin's .deb and .rpm")
    command.add_argument("slug", help="the plugin's folder under plugins/, such as groq")
    command.add_argument("stage")
    command.add_argument("out")
    command.add_argument("--arch", required=True, choices=sorted(ARCHITECTURES))
    command.set_defaults(run=plugin)
    command = commands.add_parser("app", help="build the app's .deb or .rpm")
    command.add_argument("stage")
    command.add_argument("out")
    command.add_argument("--arch", required=True, choices=sorted(ARCHITECTURES))
    command.add_argument("--format", required=True, choices=["deb", "rpm"])
    command.set_defaults(run=app)
    command = commands.add_parser("repo", help="build typewhisper-archive-keyring and typewhisper-repo")
    command.add_argument("out")
    command.add_argument("--key", default=str(KEY))
    command.set_defaults(run=repo)
    command = commands.add_parser("check-key", help="check the repository key")
    command.add_argument("key", nargs="?", default=str(KEY))
    command.set_defaults(run=lambda args: print("\n".join(check_key(args.key))))
    args = parser.parse_args()
    try:
        args.run(args)
    except (PackageError, plugin_release.ReleaseError, OSError, subprocess.CalledProcessError) as error:
        sys.exit(f"packages.py: {error}")


if __name__ == "__main__":
    main()
