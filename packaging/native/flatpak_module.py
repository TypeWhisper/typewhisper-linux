#!/usr/bin/env python3
"""Builds one module of a Flatpak manifest outside flatpak-builder.

    flatpak_module.py build <manifest> <module> --downloads <dir>
    flatpak_module.py key <manifest> <module>...

The native packages build ONNX Runtime and sherpa-onnx (Parakeet plugin) and
gtk4-layer-shell (app on openSUSE) from the sources and with the options of the
Flatpak manifests, so that both kinds of package carry the same code. `build`
does what flatpak-builder does for such a module: it fetches the sources and
checks their SHA-256, configures and builds in /run/build/<module>, installs
into the manifest's prefix (/app, or build-options.prefix), runs the
post-install commands and copies the license files to
<prefix>/share/licenses/<manifest id>/<module>/. So it runs as root in a
throwaway container, where the caller has pointed the prefix at a folder that
it keeps.

`key` prints a hash of the modules' definitions, their local files and this
script, for the cache of a build.

Only what these modules use is understood: archive and file sources, the
cmake-ninja and meson build systems, subdir, builddir, config-opts,
build-options with prefix, env, cflags and cxxflags, no-make-install,
post-install, license-files and cleanup (ignored: the caller takes what it
needs from the prefix).
"""
import argparse
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tarfile
import urllib.request
from pathlib import Path, PurePosixPath

HERE = Path(__file__).resolve()
MODULE_KEYS = {
    "name", "buildsystem", "subdir", "builddir", "config-opts", "build-options",
    "no-make-install", "post-install", "license-files", "cleanup", "sources",
}
BUILD_OPTION_KEYS = {"env", "cflags", "cxxflags"}
SOURCE_KEYS = {"type", "url", "path", "sha256", "dest", "dest-filename", "strip-components"}


class ModuleError(Exception):
    pass


def load(manifest_path, name):
    manifest = json.loads(Path(manifest_path).read_text(encoding="utf-8"))
    for module in manifest.get("modules", []):
        if isinstance(module, dict) and module.get("name") == name:
            break
    else:
        raise ModuleError(f"{manifest_path} has no module {name}")
    unknown = set(module) - MODULE_KEYS
    if unknown:
        raise ModuleError(f"module {name}: cannot build with {', '.join(sorted(unknown))}")
    unknown = set(module.get("build-options", {})) - BUILD_OPTION_KEYS
    if unknown:
        raise ModuleError(f"module {name}: cannot build with build-options {', '.join(sorted(unknown))}")
    if module.get("buildsystem") not in ("cmake-ninja", "meson"):
        raise ModuleError(f"module {name}: cannot build with buildsystem {module.get('buildsystem')}")
    for source in module["sources"]:
        if not isinstance(source, dict) or source.get("type") not in ("archive", "file"):
            raise ModuleError(f"module {name}: cannot fetch the source {source}")
        unknown = set(source) - SOURCE_KEYS
        if unknown:
            raise ModuleError(f"module {name}: cannot fetch a source with {', '.join(sorted(unknown))}")
    return manifest, module


def sha256(path):
    digest = hashlib.sha256()
    with open(path, "rb") as file:
        while chunk := file.read(1 << 20):
            digest.update(chunk)
    return digest.hexdigest()


def download(url, expected, downloads):
    """The file at url, from the downloads folder or the network, checked against expected."""
    path = Path(downloads) / expected / PurePosixPath(url).name
    if path.is_file() and sha256(path) == expected:
        return path
    path.parent.mkdir(parents=True, exist_ok=True)
    partial = path.with_name(path.name + ".part")
    print(f"Downloading {url}", flush=True)
    with urllib.request.urlopen(url, timeout=120) as response, open(partial, "wb") as file:
        shutil.copyfileobj(response, file)
    actual = sha256(partial)
    if actual != expected:
        partial.unlink()
        raise ModuleError(f"{url} has SHA-256 {actual}, the manifest says {expected}")
    partial.rename(path)
    return path


def strip(name, count):
    parts = PurePosixPath(name).parts[count:]
    return str(PurePosixPath(*parts)) if parts else None


def extract(archive, dest, count):
    """Unpacks a tar archive into dest without its first count folder levels, as
    flatpak-builder's strip-components does."""
    with tarfile.open(archive) as tar:
        members = []
        for member in tar.getmembers():
            name = strip(member.name, count)
            if name is None:
                continue
            member.name = name
            if member.islnk():
                member.linkname = strip(member.linkname, count) or ""
            members.append(member)
        tar.extractall(dest, members=members, filter="data")


def fetch(source, src, manifest_dir, downloads):
    dest = src / source.get("dest", "")
    dest.mkdir(parents=True, exist_ok=True)
    if source["type"] == "archive":
        if not str(source["url"]).endswith((".tar.gz", ".tar.xz", ".tar.bz2", ".tgz")):
            raise ModuleError(f"cannot unpack {source['url']}: only tar archives are supported")
        extract(download(source["url"], source["sha256"], downloads), dest, source.get("strip-components", 1))
    elif "url" in source:
        path = download(source["url"], source["sha256"], downloads)
        shutil.copyfile(path, dest / source.get("dest-filename", PurePosixPath(source["url"]).name))
    else:
        path = manifest_dir / source["path"]
        shutil.copyfile(path, dest / source.get("dest-filename", path.name))


def run(command, **kwargs):
    print("+", " ".join(command), flush=True)
    subprocess.run(command, check=True, **kwargs)


def build(args):
    manifest_path = Path(args.manifest).resolve()
    manifest, module = load(manifest_path, args.module)
    prefix = Path(manifest.get("build-options", {}).get("prefix", "/app"))
    if not prefix.is_dir():
        raise ModuleError(f"the prefix {prefix} does not exist; point it at the folder to install into")
    name = module["name"]
    src = Path("/run/build") / name
    shutil.rmtree(src, ignore_errors=True)
    src.mkdir(parents=True)
    for source in module["sources"]:
        fetch(source, src, manifest_path.parent, args.downloads)

    options = module.get("build-options", {})
    env = dict(os.environ, FLATPAK_DEST=str(prefix), FLATPAK_ID=manifest["id"])
    env.update(options.get("env", {}))
    for variable, key in (("CFLAGS", "cflags"), ("CXXFLAGS", "cxxflags")):
        if key in options:
            env[variable] = f"{env.get(variable, '')} {options[key]}".strip()
    source_dir = src / module.get("subdir", "")
    # Meson always builds in a folder of its own.
    separate = module.get("builddir") or module["buildsystem"] == "meson"
    build_dir = source_dir / "_flatpak_build" if separate else source_dir
    build_dir.mkdir(exist_ok=True)
    config_opts = module.get("config-opts", [])
    if module["buildsystem"] == "cmake-ninja":
        run(["cmake", "-G", "Ninja", "-S", str(source_dir), "-B", str(build_dir),
             f"-DCMAKE_INSTALL_PREFIX:PATH={prefix}", "-DCMAKE_INSTALL_LIBDIR:PATH=lib",
             "-DCMAKE_BUILD_TYPE=RelWithDebInfo", *config_opts], env=env)
    else:
        run(["meson", "setup", f"--prefix={prefix}", "--libdir=lib", "--buildtype=release",
             *config_opts, str(build_dir), str(source_dir)], env=env)
    run(["ninja", "-C", str(build_dir)], env=env)
    if not module.get("no-make-install"):
        run(["ninja", "-C", str(build_dir), "install"], env=env)
    for command in module.get("post-install", []):
        run(["sh", "-c", command], cwd=build_dir, env=env)

    licenses = prefix / "share/licenses" / manifest["id"] / name
    if "license-files" in module:
        files = [src / path for path in module["license-files"]]
    else:
        # flatpak-builder records the license files at the top of a module by itself.
        files = sorted(path for path in src.iterdir() if path.is_file() and
                       path.name.upper().startswith(("COPYING", "LICENSE", "LICENCE")))
    if not files:
        raise ModuleError(f"module {name} has no license file")
    for path in files:
        licenses.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(path, licenses / path.name)


def key(args):
    manifest_path = Path(args.manifest).resolve()
    digest = hashlib.sha256(HERE.read_bytes())
    for name in args.modules:
        _, module = load(manifest_path, name)
        digest.update(json.dumps(module, sort_keys=True).encode())
        for source in module["sources"]:
            if "path" in source:
                digest.update((manifest_path.parent / source["path"]).read_bytes())
    print(digest.hexdigest()[:16])


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    commands = parser.add_subparsers(dest="command", required=True)
    command = commands.add_parser("build", help="fetch, build and install one module")
    command.add_argument("manifest")
    command.add_argument("module")
    command.add_argument("--downloads", required=True, help="folder that keeps the downloaded sources")
    command.set_defaults(run=build)
    command = commands.add_parser("key", help="print a hash of the modules for a cache key")
    command.add_argument("manifest")
    command.add_argument("modules", nargs="+")
    command.set_defaults(run=key)
    args = parser.parse_args()
    try:
        args.run(args)
    except (ModuleError, OSError, subprocess.CalledProcessError) as error:
        sys.exit(f"flatpak_module.py: {error}")


if __name__ == "__main__":
    main()
