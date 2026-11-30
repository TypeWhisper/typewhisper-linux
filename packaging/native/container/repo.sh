#!/bin/bash
# Builds typewhisper-archive-keyring (.deb) and typewhisper-repo (.rpm), the
# packages that set up TypeWhisper's package repositories. Runs in a Debian
# container, which `packaging/native/build.sh repo` starts.
#
#   repo.sh <public key file>
#
# Stops while the key is the placeholder of packaging/repo/, and for anything
# but valid public keys.
set -euo pipefail
key=${1:?usage: repo.sh <public key file>}
# shellcheck source=/dev/null
. /src/packaging/native/container/common.sh

export DEBIAN_FRONTEND=noninteractive
apt-get update -qq
apt-get install -y -qq --no-install-recommends ca-certificates curl gpg python3 > /dev/null
install_nfpm
python3 /src/packaging/native/packages.py repo /out --key "$key"
