# Native packages

Besides the Flatpak, TypeWhisper comes as `.deb` and `.rpm` packages for
x86_64 and aarch64: the app, each plugin, and two small packages that set up
TypeWhisper's package repositories. `packaging/native/` builds them in
containers and tests them in containers of each supported distribution. The
workflow `.github/workflows/repositories.yml` publishes a release to the APT
and RPM repositories at `https://packages.typewhisper.com`; [Installing from
the repositories](#installing-from-the-repositories) is the setup guide for
users.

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
| `typewhisper` | The app in `/usr/bin`, which is also the command line tool, with completions for bash, zsh and fish, its desktop file, AppStream metadata, icon and translations, the GNOME Shell extension, and the empty plugin folder `/usr/lib/typewhisper/plugins` | `.deb`: Debian 13; `.rpm`: openSUSE Leap 16.0 |
| `typewhisper-plugin-parakeet`, `-whisper`, `-assemblyai`, `-cerebras`, `-claude`, `-cohere`, `-deepgram`, `-elevenlabs`, `-gemini`, `-gladia`, `-groq`, `-mistral`, `-openai`, `-openai-compatible`, `-openrouter`, `-speechmatics`, `-xai` | The plugin folder `/usr/lib/typewhisper/plugins/<id>`; requires `typewhisper` at the plugin's `minHostVersion` or later | manylinux_2_28, once per architecture for both formats |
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
`.deb` uses Debian's. File Transcription and the HTTP API read files through
GStreamer's plugins, which no soname names: both packages depend on its base
and good plugins and recommend libav, for AAC and WMA.

Both packages also recommend GStreamer's bad plugins
(`gstreamer1.0-plugins-bad` on Debian and Ubuntu, `gstreamer1-plugins-bad-free`
on Fedora, `gstreamer-plugins-bad` on openSUSE). They read W64, NIST, IRCAM,
PAF and SDS files, AIFF-C with float samples and WAV with IMA ADPCM samples.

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

`test-repository.sh` publishes the packages in `PACKAGES_OUT` into a folder
the way the release workflow publishes to packages.typewhisper.com, with a
throwaway key that `repos.py test-key` makes: it builds the repository
packages with that key, runs `publish.sh` with the folder as the remote, and
runs it again to check that the same packages change nothing. With
`REPOSITORY` naming that folder, `test.sh` then also serves it over HTTP in
each container, sets the distribution up from it as the guide below does, and
installs the app and the plugins from it with every signature checked. It
needs gpg on the machine.

```sh
packaging/native/test-repository.sh target/repository
REPOSITORY=target/repository packaging/native/test.sh
```

The versions come from the workspace's `Cargo.toml` (app) and each plugin's
`manifest.json`; the package release is 1 (`PACKAGE_RELEASE`). The build
pins Rust and nfpm in `packaging/native/container/common.sh`.

CI runs `.github/workflows/packages.yml` on pull requests that touch the
packaging, on `main`, and by hand: it builds every package for both
architectures, publishes them into a folder with `test-repository.sh`, and
runs the test with that folder on all four distributions. It keeps the
packages as workflow artifacts for 14 days and publishes nothing.

## Installing from the repositories

The setup guide for users, for the website. Each distribution first gets the
package that sets up the repository and its key; after that the app and the
plugins come with the system's updates.

Debian 13, Ubuntu 26.04 and newer:

```sh
curl -fsSLO https://packages.typewhisper.com/typewhisper-archive-keyring.deb
sudo apt install ./typewhisper-archive-keyring.deb
sudo apt update
sudo apt install typewhisper
```

Fedora 43 and newer:

```sh
sudo rpm --import https://packages.typewhisper.com/typewhisper.asc
sudo dnf install https://packages.typewhisper.com/typewhisper-repo.rpm
sudo dnf install typewhisper
```

openSUSE Leap 16.0 and Tumbleweed:

```sh
sudo rpm --import https://packages.typewhisper.com/typewhisper.asc
sudo zypper install https://packages.typewhisper.com/typewhisper-repo.rpm
sudo zypper refresh
sudo zypper install typewhisper
```

The plugins are `typewhisper-plugin-parakeet`, `-whisper`, `-assemblyai`, `-cerebras`, `-claude`, `-cohere`,
`-deepgram`, `-elevenlabs`, `-gemini`, `-gladia`, `-groq`, `-mistral`, `-openai`, `-openai-compatible`,
`-openrouter`, `-speechmatics` and `-xai`. "Discover Plugins" installs them through PackageKit
once the repository is set up; without PackageKit, install them the same way. The key's fingerprint
belongs on the website next to the commands, so that users can compare it
with what dnf and zypper show:

```
0C5C DC55 B454 9053 CDF9  5244 2BBD 56B1 9A31 ED05
```

## The repository packages

`typewhisper-archive-keyring` and `typewhisper-repo` hold only fixed files,
no scripts. They point at:

| Package manager | Repository |
| --- | --- |
| apt | `https://packages.typewhisper.com/apt/`, suite `stable`, component `main`, signed `InRelease` |
| dnf, zypper | `https://packages.typewhisper.com/rpm/`, signed packages and signed `repomd.xml` |

`packaging/repo/typewhisper-archive-keyring.asc` is TypeWhisper's public key,
"TypeWhisper Linux Packages", with the fingerprint above. CI builds these two
packages with a throwaway key instead, only for its tests. To replace the key
file:

```sh
gpg --armor --export <fingerprint> > packaging/repo/typewhisper-archive-keyring.asc
packaging/native/packages.py check-key   # prints the fingerprint; needs gpg
```

`check-key`, and with it every build of these packages, refuses the
placeholder, any private key, and expired or revoked keys. Raise
`REPO_PACKAGE_VERSION` in `packaging/native/packages.py` whenever the key or
the repository definitions in `packaging/repo/` change; publishing stops
while the newest repository packages hold another key than
`packaging/repo/`. To try the packages with another key, such as a throwaway
key for a test, set `REPO_KEY=<file>` for `build.sh repo`; never publish those
packages.

## The repositories

packages.typewhisper.com serves a Cloudflare R2 bucket with this layout:

| Path | Holds |
| --- | --- |
| `typewhisper.asc` | The public key |
| `typewhisper-archive-keyring.deb`, `typewhisper-repo.rpm` | The newest repository packages, under fixed names for the guide |
| `apt/pool/main/<package>/` | The `.deb` files |
| `apt/dists/stable/` | `InRelease`, `Release` and `Release.gpg`, signed with the key; `main/binary-amd64/` and `main/binary-arm64/` with `Packages`, `.gz` and `.xz`, also under `by-hash/SHA256/` |
| `rpm/x86_64/`, `rpm/aarch64/`, `rpm/noarch/` | The `.rpm` files, each signed with the key |
| `rpm/repodata/` | The metadata of `createrepo_c`, `repomd.xml` with its signature `repomd.xml.asc` and the key as `repomd.xml.key` |

`packaging/native/repos.py update` keeps this tree. It runs in a Debian 13
container (`container/publish.sh`), which `packaging/native/publish.sh`
starts:

1. It downloads the whole bucket with rclone and checks it against the key:
   the signatures of `InRelease` and `repomd.xml.asc`, and that every file the
   signed indexes name is there, with its size and SHA-256. Packages that no
   signed index names are left over from a publication that stopped before
   its indexes went out; the run drops them and adds them again if they are
   part of this release. A tree that fails, such as an incomplete download or
   indexes signed by another key, stops the run before anything is signed.
2. It adds the packages that the bucket does not have. A version, by name,
   version, release and architecture, is published once: a rebuild of a
   published version is left out, and published files never change. It signs
   the new `.rpm` files.
3. It keeps the newest three versions of each package and architecture
   (`REPO_KEEP`) and removes the older ones.
4. It writes and signs the indexes: `Packages` and `Release` with
   `apt-ftparchive`, the RPM metadata with `createrepo_c`. `by-hash/` keeps the
   indexes of the previous `Release`, and `repodata/` keeps old metadata for a
   day, for clients that read the previous index just before.
5. It checks the result again: every signature, `Release` against
   `InRelease`, every `.rpm` against the key, and that `typewhisper.asc`,
   `repomd.xml.key` and the newest repository packages hold the key. When the
   key changed, the new signatures must also verify with the key that is
   published now. Then it lists what changed.

`publish.sh` then uploads in this order: the packages and every file the
indexes name, cached for a year as immutable; the indexes; the signed files,
`InRelease` and `repomd.xml` among them. Clients never see an index whose
files are not there yet. The indexes and signed files go out with
`Cache-Control: no-cache`. Last it deletes the removed files, compares the
bucket with the tree and checks that the address serves the new indexes.
Without new packages it uploads nothing.

## Publishing

`repositories.yml` publishes a release:

- a tag `v<version>`, with the version in `Cargo.toml`, publishes the app;
- a tag `plugin-<slug>-v<version>`, the tag of
  [plugin-releases.md](plugin-releases.md), publishes that plugin;
- by hand, Actions › Package repositories › Run workflow with the app or a
  plugin. "Build and test everything, but publish nothing" is on by default;
  publishing by hand needs `main` or a release tag. On a tag, the tag names
  the release and the input is ignored. A plugin release run by hand starts
  the workflow this way on the tag it created, since that tag starts no
  workflow by itself.

Each run also publishes the repository packages when their version is new.

| Job | Does |
| --- | --- |
| Name the release | Reads the release from the tag or the input and lists its packages. A tag whose version differs from `Cargo.toml` or the plugin's manifest stops here. |
| Packages | `packages.yml`: builds every package, publishes into a folder with a throwaway key and installs on all four distributions. |
| Publish | Only for a tag or a run by hand without dry run, in the environment `release`. Stops unless the environment has a required reviewer. Picks the release's eight files (a `.deb` and an `.rpm` for each architecture, or four of each for the app with its plugins), builds the repository packages with the key in `packaging/repo/`, and runs `publish.sh` against the bucket. Its summary lists what was added and removed. |

`publish.sh` takes the bucket as an rclone remote and the secret signing key
as a file. To publish by hand, which should not be needed:

```sh
export RCLONE_CONFIG_R2_TYPE=s3 RCLONE_CONFIG_R2_PROVIDER=Cloudflare \
  RCLONE_CONFIG_R2_ENDPOINT=https://<account id>.r2.cloudflarestorage.com \
  RCLONE_CONFIG_R2_ACCESS_KEY_ID=<key id> RCLONE_CONFIG_R2_SECRET_ACCESS_KEY=<secret> \
  RCLONE_CONFIG_R2_NO_CHECK_BUCKET=true
PUBLISH_REMOTE=r2:typewhisper-packages REPO_SIGNING_KEY=<file> REPO_SIGNING_PASSPHRASE_FILE=<file> \
  PUBLISH_DRY_RUN=1 packaging/native/publish.sh <folder with the packages>
```

`PUBLISH_DRY_RUN=1` downloads, updates and checks everything and lists the
changes, but uploads nothing. The script's header lists its other settings.

## Before the first publication

These belong to the repository's admin and to whoever holds the key.

1. **The key.** An OpenPGP key "TypeWhisper Linux Packages" whose primary key
   only certifies and stays offline, with an RSA 4096 subkey that signs.
   Give the subkey no expiry date: GnuPG replaces a subkey's binding
   signature when the date moves, and rpm then rejects every package signed
   before that, so all published `.rpm` files would fail. Replacing the whole
   key is not covered: publishing stops while the bucket holds indexes signed
   by another key.

   A new signing subkey goes out in two releases, because machines know only
   the key of their installed repository package. First add the subkey, raise
   `REPO_PACKAGE_VERSION` and publish with the old subkey still in
   `REPO_GPG_PRIVATE_KEY` (`gpg --armor --export-secret-subkeys <old subkey
   fingerprint>!`); that ships the new key under a signature everyone can
   check. In a later release, put the new subkey into the secret. Publishing
   stops when the new signatures do not verify with the published key. If the
   old subkey is lost, `PUBLISH_KEY_SWITCH=1` publishes anyway, and users
   install the repository package again by hand, as in the setup guide.

   ```sh
   gpg --quick-gen-key "TypeWhisper Linux Packages <hello@typewhisper.com>" rsa4096 cert never
   gpg --quick-add-key <fingerprint> rsa4096 sign never
   gpg --armor --export <fingerprint> > packaging/repo/typewhisper-archive-keyring.asc
   gpg --armor --export-secret-subkeys <fingerprint> > signing-subkey.asc
   ```

   Commit the public key. `signing-subkey.asc` goes into the secret below and
   is deleted afterwards.
2. **The bucket.** A Cloudflare R2 bucket `typewhisper-packages` with the
   custom domain `packages.typewhisper.com`, and an R2 API token with "Object
   Read & Write" for this bucket only. Another bucket name goes into the
   repository variable `R2_BUCKET`.
3. **The environment `release`**, which [plugin-releases.md](plugin-releases.md)
   sets up, with these secrets:

   | Secret | Value |
   | --- | --- |
   | `R2_ACCOUNT_ID` | The Cloudflare account ID |
   | `R2_ACCESS_KEY_ID`, `R2_SECRET_ACCESS_KEY` | The token's S3 credentials |
   | `REPO_GPG_PRIVATE_KEY` | `signing-subkey.asc`, the secret signing subkey without the primary key |
   | `REPO_GPG_PASSPHRASE` | Its passphrase, if it has one |

   Its deployment tags need `v*` next to `plugin-*`.

The first run that publishes creates the tree in the empty bucket.
