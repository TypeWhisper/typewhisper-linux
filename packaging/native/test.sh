#!/usr/bin/env bash
# Installs the packages that build.sh wrote in containers of the supported
# distributions, checks that the app starts and every plugin answers
# initialize, and removes them again. See container/test-install.sh.
#
#   packaging/native/test.sh [debian-13] [ubuntu-26.04] [fedora-45] [leap-16]   (default: all)
#
# Takes the packages for this machine's architecture from $PACKAGES_OUT
# (default target/packages); keep only one build there. With REPOSITORY set to
# a folder that test-repository.sh published to, it also installs from there.
# CONTAINER_ENGINE picks podman or docker.
set -euo pipefail

repo=$(cd "$(dirname "$0")/../.." && pwd)
engine=${CONTAINER_ENGINE:-$(command -v podman || command -v docker || true)}
if [ -z "$engine" ]; then
  echo "test.sh needs podman or docker" >&2
  exit 1
fi
out=$(cd "${PACKAGES_OUT:-$repo/target/packages}" && pwd)
mounts=(-v "$repo:/src:ro" -v "$out:/packages:ro")
if [ -n "${REPOSITORY:-}" ]; then
  mounts+=(-v "$(cd "$REPOSITORY" && pwd):/repository:ro")
fi

[ $# -gt 0 ] || set -- debian-13 ubuntu-26.04 fedora-45 leap-16
for distribution in "$@"; do
  case "$distribution" in
    debian-13) image=docker.io/library/debian:trixie ;;
    ubuntu-26.04) image=docker.io/library/ubuntu:26.04 ;;
    fedora-45) image=registry.fedoraproject.org/fedora:45 ;;
    leap-16) image=registry.opensuse.org/opensuse/leap:16.0 ;;
    *)
      echo "test.sh: unknown distribution $distribution; use debian-13, ubuntu-26.04, fedora-45 or leap-16" >&2
      exit 1
      ;;
  esac
  "$engine" run --rm --security-opt label=disable "${mounts[@]}" \
    "$image" bash /src/packaging/native/container/test-install.sh
done
