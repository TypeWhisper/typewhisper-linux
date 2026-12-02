#!/bin/bash
# Adds packages to TypeWhisper's APT and RPM repositories and uploads what
# changed. Runs in a Debian 13 container that packaging/native/publish.sh
# starts:
#
#   /packages  the packages to add
#   /key.asc   the repositories' public key
#   /secrets   signing.asc, the secret signing subkey, and passphrase, if it has one
#   /work      the downloaded repositories and the lists of changes
#
# PUBLISH_REMOTE is the rclone path of the published repositories, set up by
# RCLONE_CONFIG_* variables or a local folder. PUBLISH_DRY_RUN=1 stops before
# the upload, PUBLISH_URL names the address that serves them, REPO_KEEP the
# versions of each package to keep, PUBLISH_REINDEX=1 rewrites the indexes
# without new packages, and PUBLISH_KEY_SWITCH=1 accepts signatures that the
# published key cannot check. docs/native-packages.md describes the whole flow.
set -euo pipefail
# shellcheck source=/dev/null
. /src/packaging/native/container/common.sh
: "${PUBLISH_REMOTE:?publish.sh needs PUBLISH_REMOTE}"

export DEBIAN_FRONTEND=noninteractive
apt-get update -qq
apt-get install -y -qq --no-install-recommends apt-utils ca-certificates cpio createrepo-c curl gnupg gpgv \
  python3 rpm rpm2cpio unzip > /dev/null
install_rclone
repos=/src/packaging/native/repos.py

GNUPGHOME=$(mktemp -d)
export GNUPGHOME
trap 'gpgconf --kill all; rm -rf "$GNUPGHOME"; if [ -n "${OWNER:-}" ]; then give_back; fi' EXIT
gpg --batch --quiet --import /secrets/signing.asc
signer=$(python3 "$repos" signer /key.asc)
echo "Signing with the key $signer"
options=(--key /key.asc --signer "$signer" --keep "${REPO_KEEP:-3}" --changes /work/changes)
if [ -f /secrets/passphrase ]; then
  options+=(--passphrase-file /secrets/passphrase)
fi
if [ "${PUBLISH_REINDEX:-}" = 1 ]; then
  options+=(--reindex)
fi
if [ "${PUBLISH_KEY_SWITCH:-}" = 1 ]; then
  options+=(--key-switch)
fi

tree=/work/tree
rm -rf "$tree" /work/changes
mkdir -p "$tree"
echo "== Downloading the repositories from $PUBLISH_REMOTE"
rclone copy "$PUBLISH_REMOTE" "$tree"
echo "== Adding the packages"
python3 "$repos" update "$tree" /packages "${options[@]}"

for list in content indexes signed delete; do
  echo "== $list: $(wc -l < "/work/changes/$list.txt") files"
  sed 's/^/  /' "/work/changes/$list.txt"
done
if [ "${PUBLISH_DRY_RUN:-}" = 1 ]; then
  echo "Dry run: nothing uploaded"
  exit 0
fi

# upload <list> <Cache-Control>: uploads the files of a list of changes.
upload() {
  if [ -s "/work/changes/$1.txt" ]; then
    rclone copy "$tree" "$PUBLISH_REMOTE" --files-from-raw "/work/changes/$1.txt" --no-traverse \
      --header-upload "Cache-Control: $2" --log-level INFO
  fi
}
# Packages and the files the indexes name first, then the indexes, then the
# signed files that name them: a client never reads an index whose files are
# not there yet. Content never changes, so caches may keep it.
upload content "public, max-age=31536000, immutable"
upload indexes no-cache
upload signed no-cache
if [ -s /work/changes/delete.txt ]; then
  rclone delete "$PUBLISH_REMOTE" --files-from-raw /work/changes/delete.txt --log-level INFO
fi
echo "== Comparing the published repositories with the local ones"
rclone check "$tree" "$PUBLISH_REMOTE"
if [ -n "${PUBLISH_URL:-}" ]; then
  for file in apt/dists/stable/InRelease rpm/repodata/repomd.xml; do
    curl --proto '=https,http' -sSf "${PUBLISH_URL%/}/$file" | cmp - "$tree/$file"
  done
  echo "${PUBLISH_URL%/} serves the new indexes"
fi
