#!/bin/sh
# Fetches the gh-pages branch, where the plugin feed lives, into a new folder,
# or starts the branch there when the repository has none yet.
#
#   tools/catalog/gh-pages.sh <dir>
#
# Runs in GitHub Actions: needs GITHUB_REPOSITORY, and git set up to sign in
# (`gh auth setup-git`) when the repository is private or the folder is pushed.
set -eu

dir=${1:?usage: gh-pages.sh <dir>}
url="https://github.com/${GITHUB_REPOSITORY:?}.git"
git init -q "$dir"
cd "$dir"
git remote add origin "$url"
# 2 means the branch is missing. Anything else must not pass for a missing
# branch, or the first feed would replace the published one.
status=0
git ls-remote --exit-code --heads origin gh-pages > /dev/null || status=$?
case $status in
  0)
    git fetch -q --depth=1 origin gh-pages
    git checkout -q -b gh-pages FETCH_HEAD
    ;;
  2)
    echo "$url has no gh-pages branch yet; the next push creates it"
    git checkout -q --orphan gh-pages
    ;;
  *)
    echo "Cannot list the branches of $url" >&2
    exit "$status"
    ;;
esac
