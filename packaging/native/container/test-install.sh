#!/bin/bash
# Installs the app and the plugins from /packages with the distribution's
# package manager, checks that the app starts and every plugin answers
# initialize, and removes them again. With typewhisper-archive-keyring or
# typewhisper-repo in /packages, it then checks that the package manager reads
# the repository they set up. `packaging/native/test.sh` starts it in a
# container of each distribution.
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
  /usr/share/gnome-shell/extensions/typewhisper@typewhisper.com/metadata.json; do
  test -f "$file" || { echo "$file is missing" >&2; exit 1; }
done

count=0
for folder in /usr/lib/typewhisper/plugins/*/; do
  python3 /src/tools/ci/plugin_smoke.py "$folder"
  for build in "$folder"libexec/*; do
    python3 /src/tools/ci/plugin_smoke.py "$folder" "$build"
  done
  count=$((count + 1))
done
if [ "$count" != 4 ]; then
  echo "Expected 4 plugins in /usr/lib/typewhisper/plugins, found $count" >&2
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
echo "== $PRETTY_NAME ($arch): all checks passed"
