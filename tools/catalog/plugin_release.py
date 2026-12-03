#!/usr/bin/env python3
"""Packs a plugin for the catalog and writes its entry into plugins-v1.json.

    plugin_release.py info (--plugin <slug> | --tag plugin-<slug>-v<version>)
    plugin_release.py runtime
    plugin_release.py pack <slug> <build-dir> <out-dir> [--arch x86_64|aarch64]
    plugin_release.py unpack <zip> <dest>
    plugin_release.py feed <slug> <zip-dir> <out> [--published <feed>] [--checker <command>]
    plugin_release.py verify <feed> <slug>

A plugin is a folder under plugins/ (its slug, such as groq) with an entry in
packaging/plugin-catalog.json. `pack` takes the plugin folder and the license
notices of its Flatpak add-on from a flatpak-builder build folder and writes the
ZIP the app downloads. `feed` puts the plugin's entry for the ZIPs in a copy of
the published feed and checks the result with tw-plugin-catalog's check_feed.
The release workflow (.github/workflows/plugin-release.yml) runs these steps;
docs/plugin-releases.md explains them.
"""
import argparse
import hashlib
import json
import os
import re
import shlex
import stat
import subprocess
import sys
import time
import urllib.request
import xml.etree.ElementTree as ElementTree
import zipfile
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
APP_MANIFEST = REPO / "packaging/flatpak/com.typewhisper.TypeWhisper.json"
CATALOG = REPO / "packaging/plugin-catalog.json"
RELEASE_PREFIX = "https://github.com/TypeWhisper/typewhisper-linux/releases/download/"
# Flatpak's names for the architectures, and the feed's.
ARCHITECTURES = {"x86_64": "x64", "aarch64": "arm64"}
MAX_PACKAGE_BYTES = 1024 * 1024 * 1024
# Every entry gets the same date, so the same files give the same ZIP.
ZIP_DATE = (1980, 1, 1, 0, 0, 0)
SLUG = r"[a-z0-9]+(?:-[a-z0-9]+)*"
VERSION = r"(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){0,3}"
DEFAULT_CHECKER = "cargo run --quiet --locked -p tw-plugin-catalog --example check_feed --"


class ReleaseError(Exception):
    pass


class Plugin:
    """A plugin of this repository and what its release is called."""

    def __init__(self, slug):
        if not re.fullmatch(SLUG, slug):
            raise ReleaseError(f"{slug!r} is not a plugin folder name such as groq")
        catalog = json.loads(CATALOG.read_text(encoding="utf-8"))
        if slug not in catalog:
            raise ReleaseError(f"{slug} has no entry in {CATALOG.relative_to(REPO)}")
        manifest_path = REPO / "plugins" / slug / "manifest.json"
        if not manifest_path.is_file():
            raise ReleaseError(f"{manifest_path.relative_to(REPO)} is missing")
        self.slug = slug
        self.meta = catalog[slug]
        self.manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        self.addon = self.meta["addon"]
        self.addon_manifest = Path("packaging/flatpak") / f"{self.addon}.json"
        if not (REPO / self.addon_manifest).is_file():
            raise ReleaseError(f"{self.addon_manifest} is missing")
        if not re.fullmatch(VERSION, self.version):
            raise ReleaseError(f"{slug}: version {self.version!r} is not like 1.2.0")
        package = self.meta.get("package")
        if package is not None and package.get("name") != self.meta.get("packageName"):
            raise ReleaseError(f"{slug}: package.name must be the packageName {self.meta.get('packageName')!r}")

    @property
    def id(self):
        return self.manifest["id"]

    @property
    def version(self):
        return self.manifest["version"]

    @property
    def tag(self):
        return f"plugin-{self.slug}-v{self.version}"

    def asset(self, arch):
        """The ZIP's file name for a feed architecture, such as x64."""
        runtime_id, branch = runtime().split("//")
        # org.gnome.Platform//51 gives gnome51.
        return f"{self.id}-{self.version}-flatpak-{runtime_id.split('.')[1].lower()}{branch}-{arch}.zip"

    def url(self, arch):
        return f"{RELEASE_PREFIX}{self.tag}/{self.asset(arch)}"


def runtime():
    """The runtime the app and so every add-on build runs on, such as org.gnome.Platform//51."""
    app = json.loads(APP_MANIFEST.read_text(encoding="utf-8"))
    return f"{app['runtime']}//{app['runtime-version']}"


def plugin_for_tag(tag):
    match = re.fullmatch(rf"plugin-({SLUG})-v({VERSION})", tag)
    if not match:
        raise ReleaseError(f"{tag!r} is not a tag like plugin-groq-v0.2.0")
    plugin = Plugin(match.group(1))
    if plugin.version != match.group(2):
        raise ReleaseError(
            f"tag {tag} names version {match.group(2)}, but plugins/{plugin.slug}/manifest.json "
            f"has {plugin.version}")
    return plugin


def info(args):
    plugin = plugin_for_tag(args.tag) if args.tag else Plugin(args.plugin)
    for key, value in [
        ("slug", plugin.slug),
        ("id", plugin.id),
        ("name", plugin.manifest["name"]),
        ("version", plugin.version),
        ("tag", plugin.tag),
        ("addon", plugin.addon),
        ("addon_manifest", plugin.addon_manifest),
        ("runtime", runtime()),
    ]:
        print(f"{key}={value}")


def regular_files(root, prefix):
    """(name in the ZIP, path, executable) for each file below root, sorted by name."""
    found = []
    for directory, subdirs, files in os.walk(root):
        for name in subdirs + files:
            path = Path(directory, name)
            mode = path.lstat().st_mode
            if stat.S_ISLNK(mode):
                raise ReleaseError(f"{path} is a symbolic link; the app does not unpack those")
            if name in files:
                if not stat.S_ISREG(mode):
                    raise ReleaseError(f"{path} is not a regular file")
                arcname = prefix + path.relative_to(root).as_posix()
                found.append((arcname, path, bool(mode & 0o111)))
    return sorted(found)


def pack(args):
    plugin = Plugin(args.slug)
    arch = ARCHITECTURES.get(args.arch)
    if arch is None:
        raise ReleaseError(f"no catalog name for the architecture {args.arch}")
    files = Path(args.build_dir) / "files"
    folder = files / plugin.id
    licenses = files / "share" / "licenses" / plugin.addon
    built = json.loads((folder / "manifest.json").read_text(encoding="utf-8"))
    if built != plugin.manifest:
        raise ReleaseError(f"{folder}/manifest.json differs from plugins/{plugin.slug}/manifest.json")
    if arch not in built["architectures"]:
        raise ReleaseError(f"the manifest of {plugin.id} leaves out {arch}")
    if not licenses.is_dir():
        raise ReleaseError(f"{licenses} is missing; the ZIP must carry the add-on's license notices")
    entries = regular_files(folder, "") + regular_files(licenses, "licenses/")
    names = [name for name, _, _ in entries]
    if len(set(names)) != len(names):
        raise ReleaseError(f"{folder} has its own licenses folder")
    if (built["executable"], True) not in {(name, executable) for name, _, executable in entries}:
        raise ReleaseError(f"{built['executable']} is missing or not executable in {folder}")

    out_dir = Path(args.out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    target = out_dir / plugin.asset(arch)
    # A broken run must not leave a ZIP under the final name.
    partial = target.with_name(target.name + ".part")
    try:
        with zipfile.ZipFile(partial, "w", compresslevel=9) as archive:
            for name, path, executable in entries:
                entry = zipfile.ZipInfo(name, ZIP_DATE)
                entry.create_system = 3  # Unix, so unzip and the app read the mode below.
                entry.external_attr = (stat.S_IFREG | (0o755 if executable else 0o644)) << 16
                entry.compress_type = zipfile.ZIP_DEFLATED
                with path.open("rb") as source, archive.open(entry, "w") as sink:
                    while chunk := source.read(1 << 20):
                        sink.write(chunk)
        size = partial.stat().st_size
        if not 1 <= size <= MAX_PACKAGE_BYTES:
            raise ReleaseError(f"the ZIP has {size} bytes, more than the catalog allows")
        os.replace(partial, target)
    except BaseException:
        partial.unlink(missing_ok=True)
        raise
    print(target)


def unpack(args):
    """Unpacks a ZIP as the app should: plain files only, nothing outside the
    folder, and the executable bit from the ZIP."""
    dest = Path(args.dest)
    dest.mkdir(parents=True, exist_ok=True)
    if any(dest.iterdir()):
        raise ReleaseError(f"{dest} is not empty")
    seen = set()
    with zipfile.ZipFile(args.zip) as archive:
        for entry in archive.infolist():
            name = entry.filename
            parts = name.rstrip("/").split("/")
            if (name.startswith("/") or "\\" in name or name in seen
                    or any(part in ("", ".", "..") for part in parts)):
                raise ReleaseError(f"unsafe or repeated path in the ZIP: {name!r}")
            seen.add(name)
            mode = entry.external_attr >> 16
            if entry.is_dir():
                dest.joinpath(*parts).mkdir(parents=True, exist_ok=True)
                continue
            if stat.S_IFMT(mode) not in (0, stat.S_IFREG):
                raise ReleaseError(f"{name} is not a regular file")
            target = dest.joinpath(*parts)
            target.parent.mkdir(parents=True, exist_ok=True)
            with archive.open(entry) as source, open(target, "xb") as sink:
                while chunk := source.read(1 << 20):
                    sink.write(chunk)
            target.chmod(0o755 if mode & 0o111 else 0o644)
    if not (dest / "manifest.json").is_file():
        raise ReleaseError("the ZIP has no manifest.json at its top")
    print(f"unpacked {len(seen)} entries into {dest}")


def unquote(text):
    """A quoted string of a .po file, without its quotes and escapes."""
    escapes = {"n": "\n", "t": "\t", '"': '"', "\\": "\\"}
    return re.sub(r'\\(.)', lambda m: escapes.get(m.group(1), m.group(0)), text[1:-1])


def read_po(path):
    """msgid to msgstr for each translated message without context or plural.
    Fuzzy translations count as untranslated, as msgfmt treats them."""
    messages = {}
    for block in re.split(r"\n[ \t]*\n", path.read_text(encoding="utf-8")):
        fields, current, fuzzy = {}, None, False
        for line in block.splitlines():
            line = line.strip()
            if line.startswith("#,") and "fuzzy" in line:
                fuzzy = True
            if not line or line.startswith("#"):
                continue
            keyword = re.fullmatch(r'(msgctxt|msgid|msgid_plural|msgstr(?:\[[0-9]+\])?)\s+(".*")', line)
            if keyword:
                current = keyword.group(1)
                fields[current] = unquote(keyword.group(2))
            elif line.startswith('"') and current:
                fields[current] += unquote(line)
            else:
                raise ReleaseError(f"{path}: cannot read the line {line!r}")
        if fuzzy or "msgctxt" in fields or "msgid_plural" in fields:
            continue
        if fields.get("msgid") and fields.get("msgstr"):
            messages[fields["msgid"]] = fields["msgstr"]
    return messages


def feed_language(catalog_name):
    """The feed's key for a gettext catalog: de, pt-BR, and for Chinese the
    script as on macOS: zh_CN gives zh-Hans, zh_TW gives zh-Hant."""
    base = catalog_name.split("@")[0]
    language, _, region = base.partition("_")
    if language == "zh" and region:
        return "zh-Hant" if region in ("TW", "HK", "MO") else "zh-Hans"
    return base.replace("_", "-")


def description(plugin):
    """The add-on's AppStream summary, its translations from po/, and its developer."""
    template = REPO / "packaging/flatpak" / f"{plugin.addon}.metainfo.xml.in"
    root = ElementTree.parse(template).getroot()
    summary = " ".join(root.findtext("summary", "").split())
    developer = " ".join(root.findtext("developer/name", "").split())
    if not summary or not developer:
        raise ReleaseError(f"{template.relative_to(REPO)} needs a summary and a developer name")
    translations = {}
    for line in (REPO / "po/LINGUAS").read_text(encoding="utf-8").splitlines():
        catalog_name = line.split("#")[0].strip()
        if catalog_name:
            text = read_po(REPO / "po" / f"{catalog_name}.po").get(summary)
            if text:
                translations[feed_language(catalog_name)] = text
    return summary, dict(sorted(translations.items())), developer


def sha256_and_size(path):
    digest = hashlib.sha256()
    with open(path, "rb") as file:
        while chunk := file.read(1 << 20):
            digest.update(chunk)
    return digest.hexdigest(), os.path.getsize(path)


def entry(plugin, zip_dir):
    """The plugin's feed entry for the ZIPs in zip_dir."""
    manifest = plugin.manifest
    downloads = {}
    for arch in manifest["architectures"]:
        path = Path(zip_dir) / plugin.asset(arch)
        if not path.is_file():
            raise ReleaseError(f"{path} is missing; every architecture of the manifest needs its ZIP")
        with zipfile.ZipFile(path) as archive:
            if json.loads(archive.read("manifest.json")) != manifest:
                raise ReleaseError(f"{path.name} holds another manifest.json than plugins/{plugin.slug}")
        sha256, size = sha256_and_size(path)
        downloads[arch] = {"url": plugin.url(arch), "sha256": sha256, "size": size}
    summary, translations, developer = description(plugin)
    result = {
        "id": plugin.id,
        "name": manifest["name"],
        "version": plugin.version,
        "minHostVersion": manifest["minHostVersion"],
        "protocolVersion": manifest["protocolVersion"],
        "author": developer,
        "description": summary,
    }
    if translations:
        result["descriptions"] = translations
    result["categories"] = manifest["categories"]
    result["locality"] = manifest["locality"]
    for key in ("iconURL", "detailsURL"):
        if key in plugin.meta:
            result[key] = plugin.meta[key]
    result["platforms"] = ["linux"]
    result["supportedArchitectures"] = manifest["architectures"]
    flatpak = {}
    # Only an add-on that users can install belongs in the feed.
    if plugin.meta.get("addonPublished", False):
        flatpak["extension"] = plugin.addon
    flatpak["runtime"] = runtime()
    flatpak["downloads"] = downloads
    result["flatpak"] = flatpak
    if "package" in plugin.meta:
        result["package"] = plugin.meta["package"]
    return result


def feed(args):
    plugin = Plugin(args.slug)
    new_entry = entry(plugin, args.zip_dir)
    if args.published:
        published = json.loads(Path(args.published).read_text(encoding="utf-8"))
    else:
        published = {"schemaVersion": 1, "plugins": []}
    plugins = published.get("plugins")
    if not isinstance(plugins, list):
        raise ReleaseError("the published feed has no plugins list")
    ids = [item.get("id") if isinstance(item, dict) else None for item in plugins]
    if plugin.id in ids:
        plugins[ids.index(plugin.id)] = new_entry
    else:
        plugins.append(new_entry)

    out = Path(args.out)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(published, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    command = shlex.split(args.checker) + [str(out)] + ([args.published] if args.published else [])
    if subprocess.run(command, cwd=REPO).returncode != 0:
        raise ReleaseError("check_feed refused the feed; nothing may be published")
    print(json.dumps(new_entry, indent=2, ensure_ascii=False))


def verify(args):
    """Downloads every ZIP of the plugin's entry and compares it with the feed."""
    plugin = Plugin(args.slug)
    published = json.loads(Path(args.feed).read_text(encoding="utf-8"))
    found = [item for item in published["plugins"] if item.get("id") == plugin.id]
    if len(found) != 1:
        raise ReleaseError(f"the feed has no entry for {plugin.id}")
    for arch, download in found[0]["flatpak"]["downloads"].items():
        for attempt in range(1, 6):
            try:
                digest, size = hashlib.sha256(), 0
                with urllib.request.urlopen(download["url"], timeout=60) as response:
                    if not response.geturl().startswith("https://"):
                        raise ReleaseError(f"{download['url']} leaves HTTPS")
                    while chunk := response.read(1 << 20):
                        digest.update(chunk)
                        size += len(chunk)
                break
            except OSError as error:
                if attempt == 5:
                    raise ReleaseError(f"{download['url']}: {error}") from error
                time.sleep(10)
        if (digest.hexdigest(), size) != (download["sha256"], download["size"]):
            raise ReleaseError(f"{download['url']} does not match the feed")
        print(f"{arch}: {download['url']} matches the feed ({size} bytes)")


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    commands = parser.add_subparsers(dest="command", required=True)
    command = commands.add_parser("info", help="print what a release of the plugin is called")
    which = command.add_mutually_exclusive_group(required=True)
    which.add_argument("--plugin", help="folder under plugins/, such as groq")
    which.add_argument("--tag", help="release tag, such as plugin-groq-v0.2.0")
    command.set_defaults(run=info)
    command = commands.add_parser("runtime", help="print the runtime the ZIPs are built for")
    command.set_defaults(run=lambda _: print(runtime()))
    command = commands.add_parser("pack", help="write the ZIP from an add-on build folder")
    command.add_argument("slug")
    command.add_argument("build_dir")
    command.add_argument("out_dir")
    command.add_argument("--arch", default=os.uname().machine)
    command.set_defaults(run=pack)
    command = commands.add_parser("unpack", help="unpack a ZIP as the app does")
    command.add_argument("zip")
    command.add_argument("dest")
    command.set_defaults(run=unpack)
    command = commands.add_parser("feed", help="put the plugin's entry into the feed and check it")
    command.add_argument("slug")
    command.add_argument("zip_dir")
    command.add_argument("out")
    command.add_argument("--published", help="the feed online now; leave out for the first release")
    command.add_argument("--checker", default=DEFAULT_CHECKER, help="command that runs check_feed")
    command.set_defaults(run=feed)
    command = commands.add_parser("verify", help="download the plugin's ZIPs and compare them with the feed")
    command.add_argument("feed")
    command.add_argument("slug")
    command.set_defaults(run=verify)
    args = parser.parse_args()
    try:
        args.run(args)
    except (ReleaseError, OSError, KeyError, ValueError, zipfile.BadZipFile) as error:
        sys.exit(f"{args.command}: {error}")


if __name__ == "__main__":
    main()
