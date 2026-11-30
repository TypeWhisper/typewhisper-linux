#!/usr/bin/env bash
# Builds TypeWhisper's .deb and .rpm packages in containers, for the
# architecture of this machine, with podman or docker.
#
#   packaging/native/build.sh [plugins] [deb] [rpm] [repo]   (default: plugins deb rpm)
#
#   plugins  the four plugins as .deb and .rpm, built once in manylinux_2_28
#   deb      the app as .deb, built in Debian 13
#   rpm      the app as .rpm, built in openSUSE Leap 16.0
#   repo     typewhisper-archive-keyring.deb and typewhisper-repo.rpm; needs
#            the real key in packaging/repo/ (REPO_KEY=<file> to try another)
#
# The packages land in $PACKAGES_OUT (default target/packages), toolchains,
# downloads and builds stay in $PACKAGES_CACHE (default
# ~/.cache/typewhisper-packages). PACKAGE_RELEASE sets the packages' release
# (default 1). CONTAINER_ENGINE picks podman or docker.
# docs/native-packages.md describes the packages.
set -euo pipefail

repo=$(cd "$(dirname "$0")/../.." && pwd)
engine=${CONTAINER_ENGINE:-$(command -v podman || command -v docker || true)}
if [ -z "$engine" ]; then
  echo "build.sh needs podman or docker" >&2
  exit 1
fi
out=${PACKAGES_OUT:-$repo/target/packages}
cache=${PACKAGES_CACHE:-${XDG_CACHE_HOME:-$HOME/.cache}/typewhisper-packages}
arch=$(uname -m)
mkdir -p "$out"
out=$(cd "$out" && pwd)

# run <cache folder> <image> <script> [<argument>...]: runs a script of
# container/ in the image. Further engine options go in $extra.
extra=()
run() {
  local folder=$cache/$1-$arch image=$2 script=$3
  shift 3
  mkdir -p "$folder"
  local options=(--rm --security-opt label=disable -v "$repo:/src:ro" -v "$out:/out" -v "$folder:/cache"
    -e "PACKAGE_RELEASE=${PACKAGE_RELEASE:-1}" "${extra[@]}")
  # Rootless podman maps the container's root to the caller; docker does not.
  if [ "$(basename "$engine")" = docker ]; then
    options+=(-e "OWNER=$(id -u):$(id -g)")
  fi
  "$engine" run "${options[@]}" "$image" bash "/src/packaging/native/container/$script" "$@"
}

[ $# -gt 0 ] || set -- plugins deb rpm
for what in "$@"; do
  case "$what" in
    plugins) run plugins "quay.io/pypa/manylinux_2_28_$arch" plugins.sh ;;
    deb) run debian-13 docker.io/library/debian:trixie app.sh deb ;;
    rpm) run leap-16 registry.opensuse.org/opensuse/leap:16.0 app.sh rpm ;;
    repo)
      key=$(realpath "${REPO_KEY:-$repo/packaging/repo/typewhisper-archive-keyring.asc}")
      extra=(-v "$key:/key.asc:ro")
      run repo docker.io/library/debian:trixie repo.sh /key.asc
      extra=()
      ;;
    *)
      echo "build.sh: unknown package set $what; use plugins, deb, rpm or repo" >&2
      exit 1
      ;;
  esac
done
ls -l "$out"
