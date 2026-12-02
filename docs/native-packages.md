# Native packages

Besides the Flatpak, TypeWhisper comes as `.deb` and `.rpm` packages for
x86_64 and aarch64: the app, each plugin, and two small packages that set up
TypeWhisper's package repositories. `packaging/native/` builds them in
containers and tests them in containers of each supported distribution. The
repositories themselves and their signatures are not part of this yet; nothing
here publishes a package.

## Distributions

| Distribution | Package | Tested in CI |
| --- | --- | --- |
| Debian 13 | `.deb` | yes |
| Ubuntu 26.04 and newer | `.deb` | 26.04 |
| Fedora 43 and newer | `.rpm` | 45 |
| openSUSE Leap 16.0, Tumbleweed | `.rpm` | Leap 16.0 |

The app needs GTK 4.18 and libadwaita 1.7 (the Cargo features `v4_18` and
`v1_7`). Ubuntu 24.04 and Linux Mint 22 ship libadwaita 1.5 and use the
Flatpak.

## Packages

| Package | Contents | Built in |
| --- | --- | --- |
| `typewhisper` | The app in `/usr/bin`, its desktop file, AppStream metadata, icon and translations, the GNOME Shell extension, and the empty plugin folder `/usr/lib/typewhisper/plugins` | `.deb`: Debian 13; `.rpm`: openSUSE Leap 16.0 |
| `typewhisper-plugin-parakeet`, `-whisper`, `-groq`, `-openai-compatible` | The plugin folder `/usr/lib/typewhisper/plugins/<id>`; requires `typewhisper` at the plugin's `minHostVersion` or later | manylinux_2_28, once per architecture for both formats |
| `typewhisper-archive-keyring` (`.deb`, all architectures) | The repository key in `/usr/share/keyrings/typewhisper-archive-keyring.asc` and the apt source `/etc/apt/sources.list.d/typewhisper.sources` | anywhere |
| `typewhisper-repo` (`.rpm`, noarch) | The repository key in `/etc/pki/rpm-gpg/RPM-GPG-KEY-typewhisper`, `/etc/yum.repos.d/typewhisper.repo` for dnf and `/etc/zypp/repos.d/typewhisper.repo` for zypper | anywhere |

Every package carries its license notices: the `.deb` in
`/usr/share/doc/<package>/` (`copyright` and `licenses/`), the `.rpm` in
`/usr/share/licenses/<package>/`. The package names of the plugins are
`packageName` in `packaging/plugin-catalog.json`.

The app is built once per package family, on the oldest distribution of the
family, and depends on the libraries there by soname, as the distributions'
own tools do: `dpkg-shlibdeps` for the `.deb`, rpm's `elfdeps` for the `.rpm`.
The `.rpm` also names GTK 4.18 and libadwaita 1.7 as minimums, in Fedora's
and openSUSE's package names. Leap 16.0 has no gtk4-layer-shell, so the
`.rpm` brings the version of the Flatpak manifest along in
`/usr/lib/typewhisper/lib`, which the app finds through its run path. The
`.deb` uses Debian's.

The GNOME Shell extension lands in `/usr/share/gnome-shell/extensions/`,
where GNOME Shell lists it among the system's extensions; users turn it on in
Extensions. It runs on GNOME 48 to 51, which covers Debian 13 and Leap 16.0
(GNOME 48), Fedora 43 (GNOME 49) and Ubuntu 26.04 (GNOME 50). Launch at
Login writes `/usr/bin/typewhisper --background` into the user's autostart
file.

The plugins are one build per architecture that runs on every distribution:
they link libstdc++ statically and need only glibc 2.28 or later and
libgcc_s, because they are built in a `manylinux_2_28` container (AlmaLinux 8,
GCC 14). The build stops if an executable needs any other library, and starts
every plugin there before it packs it. Parakeet links ONNX Runtime and
sherpa-onnx, which `packaging/native/flatpak_module.py` builds from the
sources and with the options of the Parakeet add-on's Flatpak manifest, so the
add-on and the package carry the same code. The Whisper plugin carries two
builds and starts the one the CPU runs, as its add-on does
(`packaging/flatpak/whisper-cpp-build.sh`).

## Building and testing

You need podman or docker, and network access for the containers, Rust,
nfpm and the sources. On an x86_64 machine the packages are for x86_64, on
aarch64 for aarch64.

```sh
packaging/native/build.sh            # plugins, deb and rpm
packaging/native/test.sh             # installs them on Debian 13, Ubuntu 26.04, Fedora 45 and Leap 16.0
```

`build.sh plugins`, `build.sh deb` and `build.sh rpm` build one part;
`test.sh fedora-45` tests on one distribution. The packages land in
`target/packages` (`PACKAGES_OUT`); keep one build there for `test.sh`.
Toolchains, downloads and builds stay in `~/.cache/typewhisper-packages`
(`PACKAGES_CACHE`). The first plugin build compiles ONNX Runtime; later builds
take it from the cache until its modules in the Parakeet manifest or
`flatpak_module.py` change. On six aarch64 cores, plugins, `.deb` and `.rpm`
took 12 minutes together with ONNX Runtime. `CONTAINER_ENGINE` picks podman
or docker.

The test installs the app and the four plugins from the packages in
`PACKAGES_OUT` with apt, dnf or zypper, which take their dependencies from the
distribution's own repositories. It runs `typewhisper --version` (the app loads
every library it links before it answers), checks that the desktop file,
metadata, icon, translations and GNOME Shell extension are in place, starts
every plugin and each Whisper build and checks that it answers `initialize`,
then removes the packages and checks that nothing is left. With repository
packages in the folder, it also installs them and checks that apt, dnf or
zypper reads the repository they set up and that rpm imports the key.

The versions come from the workspace's `Cargo.toml` (app) and each plugin's
`manifest.json`; the package release is 1 (`PACKAGE_RELEASE`). The build
pins Rust and nfpm in `packaging/native/container/common.sh`.

CI runs `.github/workflows/packages.yml` on pull requests that touch the
packaging, on `main`, and by hand: it builds every package for both
architectures and runs the test on all four distributions. It keeps the
packages as workflow artifacts for 14 days and publishes nothing.

## The repository packages

`typewhisper-archive-keyring` and `typewhisper-repo` hold only fixed files,
no scripts. They point at:

| Package manager | Repository |
| --- | --- |
| apt | `https://packages.typewhisper.com/apt/`, suite `stable`, component `main`, signed `InRelease` |
| dnf, zypper | `https://packages.typewhisper.com/rpm/`, signed packages and signed `repomd.xml` |

Until TypeWhisper's public key is in the repository,
`packaging/repo/typewhisper-archive-keyring.asc` is a placeholder, and
`build.sh repo` stops with a message. CI then skips these two packages. To
add the key:

```sh
gpg --armor --export <fingerprint> > packaging/repo/typewhisper-archive-keyring.asc
packaging/native/packages.py check-key   # prints the fingerprint; needs gpg
```

`check-key`, and with it every build of these packages, refuses the
placeholder, any private key, and expired or revoked keys. Raise
`REPO_PACKAGE_VERSION` in `packaging/native/packages.py` whenever the key or
the repository definitions in `packaging/repo/` change. To try the packages
with another key, such as a throwaway key for a test, set `REPO_KEY=<file>`
for `build.sh repo`; never publish those packages.
