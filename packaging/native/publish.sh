#!/usr/bin/env bash
# Publishes the packages of a folder to TypeWhisper's APT and RPM
# repositories, in a container with podman or docker: downloads the
# repositories, adds the packages they do not have yet, signs them and the
# indexes, and uploads what changed. See container/publish.sh and
# docs/native-packages.md.
#
#   packaging/native/publish.sh <packages folder>
#
# PUBLISH_REMOTE      the repositories as an rclone path: a remote that
#                     RCLONE_CONFIG_<NAME>_* variables set up, such as
#                     r2:typewhisper-packages, or a local folder for tests
# REPO_SIGNING_KEY    file with the secret signing subkey (gpg --armor --export-secret-subkeys)
# REPO_SIGNING_PASSPHRASE_FILE  file with its passphrase, if it has one
# REPO_KEY            the public key (default packaging/repo/typewhisper-archive-keyring.asc)
# PUBLISH_DRY_RUN=1   update and check the repositories, upload nothing
# PUBLISH_URL         address that serves the repositories; checked after the upload
# PUBLISH_WORK        folder for the downloaded repositories and the lists of
#                     changes (default: a new temporary folder)
# REPO_KEEP           versions of each package to keep (default 3)
# PUBLISH_REINDEX=1   rewrite the indexes even without new packages
# PUBLISH_KEY_SWITCH=1  sign although the published key cannot check the new
#                     signatures; only when its signing subkey is lost
set -euo pipefail

repo=$(cd "$(dirname "$0")/../.." && pwd)
engine=${CONTAINER_ENGINE:-$(command -v podman || command -v docker || true)}
if [ -z "$engine" ]; then
  echo "publish.sh needs podman or docker" >&2
  exit 1
fi
if [ $# -ne 1 ] || [ ! -d "$1" ]; then
  echo "usage: publish.sh <packages folder>" >&2
  exit 1
fi
: "${PUBLISH_REMOTE:?publish.sh needs PUBLISH_REMOTE}"
: "${REPO_SIGNING_KEY:?publish.sh needs REPO_SIGNING_KEY}"
packages=$(cd "$1" && pwd)
key=$(realpath "${REPO_KEY:-$repo/packaging/repo/typewhisper-archive-keyring.asc}")
work=${PUBLISH_WORK:-$(mktemp -d)}
mkdir -p "$work"
work=$(cd "$work" && pwd)
cache=${PACKAGES_CACHE:-${XDG_CACHE_HOME:-$HOME/.cache}/typewhisper-packages}/publish-$(uname -m)
mkdir -p "$cache"

options=(--rm --network host --security-opt label=disable -v "$repo:/src:ro" -v "$packages:/packages:ro"
  -v "$work:/work" -v "$cache:/cache" -v "$key:/key.asc:ro"
  -v "$(realpath "$REPO_SIGNING_KEY"):/secrets/signing.asc:ro"
  -e PUBLISH_REMOTE -e PUBLISH_DRY_RUN -e PUBLISH_URL -e REPO_KEEP -e PUBLISH_REINDEX -e PUBLISH_KEY_SWITCH)
if [ -n "${REPO_SIGNING_PASSPHRASE_FILE:-}" ]; then
  options+=(-v "$(realpath "$REPO_SIGNING_PASSPHRASE_FILE"):/secrets/passphrase:ro")
fi
# A local folder as the remote appears at the same path in the container.
case "$PUBLISH_REMOTE" in
  /*)
    mkdir -p "$PUBLISH_REMOTE"
    options+=(-v "$PUBLISH_REMOTE:$PUBLISH_REMOTE")
    ;;
esac
# The remote's settings and credentials go by name, not on the command line.
while IFS= read -r name; do
  options+=(-e "$name")
done < <(compgen -e | grep '^RCLONE_' || true)
# Rootless podman maps the container's root to the caller; docker does not.
if [ "$(basename "$engine")" = docker ]; then
  options+=(-e "OWNER=$(id -u):$(id -g)")
fi
"$engine" run "${options[@]}" docker.io/library/debian:trixie bash /src/packaging/native/container/publish.sh
