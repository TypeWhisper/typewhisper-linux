#!/bin/bash
# Installs the app and the plugins from /packages with the distribution's
# package manager, checks that the app starts and every plugin answers
# initialize, and removes them again. With typewhisper-archive-keyring or
# typewhisper-repo in /packages, it then checks that the package manager reads
# the repository they set up. With a repository in /repository, as
# test-repository.sh publishes it, it serves that over HTTP in place of
# packages.typewhisper.com and installs from it the way the setup guide in
# docs/native-packages.md does, with every signature checked.
# `packaging/native/test.sh` starts it in a container of each distribution.
set -euo pipefail

arch=$(uname -m)
# shellcheck source=/dev/null
. /etc/os-release
cd /packages
shopt -s nullglob
case " $ID ${ID_LIKE:-} " in
  *" debian "* | *" ubuntu "*)
    family=deb
    deb_arch=$(dpkg --print-architecture)
    packages=(./typewhisper_*_"$deb_arch".deb ./typewhisper-plugin-*_"$deb_arch".deb)
    repo_packages=(./typewhisper-archive-keyring_*_all.deb)
    export DEBIAN_FRONTEND=noninteractive
    # Ubuntu's container image leaves out translations and documentation.
    rm -f /etc/dpkg/dpkg.cfg.d/excludes
    apt-get update -qq
    pm_install() { apt-get install -y -qq --no-install-recommends "$@" > /dev/null; }
    pm_remove() { apt-get purge -y -qq "$@" > /dev/null; }
    installed() { dpkg-query -W -f '${Package}\n' 'typewhisper*' 2> /dev/null || true; }
    ;;
  *" fedora "*)
    family=rpm
    packages=(./typewhisper-[0-9]*."$arch".rpm ./typewhisper-plugin-*."$arch".rpm)
    repo_packages=(./typewhisper-repo-*.noarch.rpm)
    pm_install() { dnf install -y -q "$@"; }
    pm_remove() { dnf remove -y -q "$@"; }
    installed() { rpm -qa --qf '%{NAME}\n' 'typewhisper*'; }
    ;;
  *" suse "* | *" opensuse "*)
    family=rpm
    packages=(./typewhisper-[0-9]*."$arch".rpm ./typewhisper-plugin-*."$arch".rpm)
    repo_packages=(./typewhisper-repo-*.noarch.rpm)
    zypper --non-interactive --quiet refresh
    pm_install() { zypper --non-interactive --quiet install --allow-unsigned-rpm "$@"; }
    pm_remove() { zypper --non-interactive --quiet remove "$@"; }
    installed() { rpm -qa --qf '%{NAME}\n' 'typewhisper*'; }
    ;;
  *)
    echo "No packages for $PRETTY_NAME" >&2
    exit 1
    ;;
esac
if [ "${#packages[@]}" -lt 2 ]; then
  echo "/packages needs the app's and the plugins' packages for $arch" >&2
  exit 1
fi

echo "== $PRETTY_NAME ($arch): installing ${packages[*]}"
pm_install python3 "${packages[@]}"

if [ "$family" = deb ]; then
  version=$(dpkg-query -W -f '${Version}' typewhisper)
  version=${version%-*}
else
  version=$(rpm -q --qf '%{VERSION}' typewhisper)
fi
output=$(typewhisper --version)
echo "typewhisper --version: $output"
case "$output" in
  *"$version"*) ;;
  *) echo "Expected version $version" >&2; exit 1 ;;
esac
for file in /usr/share/applications/com.typewhisper.TypeWhisper.desktop \
  /usr/share/metainfo/com.typewhisper.TypeWhisper.metainfo.xml \
  /usr/share/icons/hicolor/scalable/apps/com.typewhisper.TypeWhisper.svg \
  /usr/share/locale/de/LC_MESSAGES/typewhisper.mo \
  /usr/share/gnome-shell/extensions/typewhisper@typewhisper.com/metadata.json \
  /usr/share/bash-completion/completions/typewhisper \
  /usr/share/fish/vendor_completions.d/typewhisper.fish; do
  test -f "$file" || { echo "$file is missing" >&2; exit 1; }
done
if [ "$family" = deb ]; then
  test -f /usr/share/zsh/vendor-completions/_typewhisper
else
  test -f /usr/share/zsh/site-functions/_typewhisper
fi
# The command line tool runs without the app, and says that nothing listens.
cli_status=0
typewhisper status > /dev/null 2>&1 || cli_status=$?
if [ "$cli_status" != 2 ]; then
  echo "typewhisper status exited with $cli_status, expected 2 without the app" >&2
  exit 1
fi

found=()
for folder in /usr/lib/typewhisper/plugins/*/; do
  python3 /src/tools/ci/plugin_smoke.py "$folder"
  for build in "$folder"libexec/*; do
    python3 /src/tools/ci/plugin_smoke.py "$folder" "$build"
  done
  found+=("$(basename "$folder")")
done
# The plugins that container/plugins.sh packages.
expected=(com.typewhisper.assemblyai com.typewhisper.cerebras com.typewhisper.claude
  com.typewhisper.cohere com.typewhisper.deepgram com.typewhisper.elevenlabs com.typewhisper.gemini
  com.typewhisper.gladia com.typewhisper.groq com.typewhisper.openai com.typewhisper.openai-compatible
  com.typewhisper.openrouter com.typewhisper.parakeet com.typewhisper.speechmatics
  com.typewhisper.voxtral com.typewhisper.whisper-cpp com.typewhisper.xai)
mapfile -t found < <(printf '%s\n' "${found[@]}" | LC_ALL=C sort)
mapfile -t expected < <(printf '%s\n' "${expected[@]}" | LC_ALL=C sort)
if [ "${found[*]}" != "${expected[*]}" ]; then
  echo "Expected the plugins ${expected[*]} in /usr/lib/typewhisper/plugins, found ${found[*]}" >&2
  exit 1
fi

mapfile -t names < <(installed)
echo "== removing ${names[*]}"
pm_remove "${names[@]}"
for path in /usr/bin/typewhisper /usr/lib/typewhisper /usr/share/gnome-shell/extensions/typewhisper@typewhisper.com; do
  if [ -e "$path" ]; then
    echo "$path is still there after removing the packages" >&2
    exit 1
  fi
done

if [ "${#repo_packages[@]}" -gt 0 ]; then
  echo "== installing ${repo_packages[*]}"
  pm_install "${repo_packages[@]}"
  if [ "$family" = deb ]; then
    test -f /usr/share/keyrings/typewhisper-archive-keyring.asc
    # Lists what an update would download, without downloading it.
    apt-get --print-uris update | grep -q "'https://packages.typewhisper.com/apt/dists/stable/InRelease'"
    pm_remove typewhisper-archive-keyring
    test ! -e /etc/apt/sources.list.d/typewhisper.sources
  else
    rpm --import /etc/pki/rpm-gpg/RPM-GPG-KEY-typewhisper
    if [ "$ID" = fedora ]; then
      dnf repo list --all | grep -q '^typewhisper '
    else
      zypper --non-interactive repos typewhisper | grep -q 'packages.typewhisper.com/rpm'
    fi
    pm_remove typewhisper-repo
  fi
  echo "The repository package sets up the repository"
fi

if [ -d /repository ]; then
  echo "== installing from the repository in /repository"
  python3 -m http.server 8080 --bind 127.0.0.1 --directory /repository > /tmp/http.log 2>&1 &
  python3 -c 'import time, urllib.request
for _ in range(100):
    try:
        urllib.request.urlopen("http://127.0.0.1:8080/typewhisper.asc", timeout=1)
        break
    except OSError:
        time.sleep(0.1)
else:
    raise SystemExit("the HTTP server for /repository did not start")'
  served=http://127.0.0.1:8080/
  mapfile -t plugins < <(python3 -c 'import json
for entry in json.load(open("/src/packaging/plugin-catalog.json")).values():
    print(entry["packageName"])')
  # point <file>...: the repository definitions name the local server.
  point() { sed -i "s#https://packages.typewhisper.com/#$served#" "$@"; }
  if [ "$family" = deb ]; then
    pm_install /repository/typewhisper-archive-keyring.deb
    point /etc/apt/sources.list.d/typewhisper.sources
    # Any warning, such as a signature problem, fails the update.
    apt-get update -qq --error-on=any
    pm_install typewhisper "${plugins[@]}"
    apt-cache policy typewhisper > /tmp/policy
    grep -q "${served}apt stable/main" /tmp/policy
    pm_remove typewhisper "${plugins[@]}" typewhisper-archive-keyring
  else
    rpm --import /repository/typewhisper.asc
    if [ "$ID" = fedora ]; then
      dnf install -y -q /repository/typewhisper-repo.rpm
      point /etc/yum.repos.d/typewhisper.repo
      dnf install -y -q typewhisper "${plugins[@]}"
    else
      zypper --non-interactive --quiet install /repository/typewhisper-repo.rpm
      point /etc/zypp/repos.d/typewhisper.repo
      zypper --non-interactive --quiet refresh typewhisper
      zypper --non-interactive --quiet install typewhisper "${plugins[@]}"
    fi
    for name in typewhisper "${plugins[@]}" typewhisper-repo; do
      signature=$(rpm -q --qf '%{RSAHEADER:pgpsig}' "$name")
      case "$signature" in
        *"Key ID"*) echo "$name: $signature" ;;
        *) echo "$name is not signed: $signature" >&2; exit 1 ;;
      esac
    done
    pm_remove typewhisper "${plugins[@]}" typewhisper-repo
  fi
  if [ -n "$(installed)" ]; then
    echo "Still installed: $(installed)" >&2
    exit 1
  fi
  echo "Installed the app and the plugins from the repository"
fi
echo "== $PRETTY_NAME ($arch): all checks passed"
