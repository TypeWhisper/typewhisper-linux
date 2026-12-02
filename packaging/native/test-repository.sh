#!/usr/bin/env bash
# Publishes the packages that build.sh wrote into a local folder, the way the
# release workflow publishes to packages.typewhisper.com, with a throwaway key:
# builds the repository packages with that key, runs publish.sh twice and
# checks that the second run changes nothing. test.sh then installs from the
# folder when REPOSITORY names it.
#
#   packaging/native/test-repository.sh <repository folder>
#
# Takes the packages from $PACKAGES_OUT (default target/packages) and adds the
# repository packages there. Needs gpg here, and podman or docker. The key
# and the repository packages are for tests only; never publish them.
set -euo pipefail

repo=$(cd "$(dirname "$0")/../.." && pwd)
if [ $# -ne 1 ]; then
  echo "usage: test-repository.sh <repository folder>" >&2
  exit 1
fi
out=${PACKAGES_OUT:-$repo/target/packages}
mkdir -p "$1"
served=$(cd "$1" && pwd)
if [ -n "$(ls -A "$served")" ]; then
  echo "$served must be empty" >&2
  exit 1
fi
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

python3 "$repo/packaging/native/repos.py" test-key "$work/key"
REPO_KEY=$work/key/public.asc "$repo/packaging/native/build.sh" repo

export PUBLISH_REMOTE=$served REPO_KEY=$work/key/public.asc REPO_SIGNING_KEY=$work/key/signing.asc \
  REPO_SIGNING_PASSPHRASE_FILE=$work/key/passphrase
PUBLISH_WORK=$work/first "$repo/packaging/native/publish.sh" "$out"
PUBLISH_WORK=$work/second "$repo/packaging/native/publish.sh" "$out"
for list in content indexes signed delete; do
  if [ -s "$work/second/changes/$list.txt" ]; then
    echo "Publishing the same packages again changed files ($list):" >&2
    cat "$work/second/changes/$list.txt" >&2
    exit 1
  fi
done
echo "Published to $served; publishing the same packages again changed nothing"
