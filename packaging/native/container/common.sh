# Sourced by the build scripts in this folder, which run inside a container
# that packaging/native/build.sh starts: /src is the repository (read-only),
# /cache keeps toolchains, downloads and builds between runs, and /out takes
# the packages.
# shellcheck shell=bash

# The Rust toolchain of the packages. The workspace needs 1.95 or later.
RUST_TOOLCHAIN=1.100.0
NFPM_VERSION=2.49.0
# SHA-256 of nfpm_<version>_Linux_<arch>.tar.gz, from the release's checksums.txt.
declare -A NFPM_SHA256=(
  [x86_64]=2afaa5ffb5e3493402e31e7c67a5a1fb42133e3f66fc315ca0051934125561c7
  [arm64]=d4eee71839e92c68cbd3b101640bad32d2856fc551acae0635be9118e48c9d9c
)
RCLONE_VERSION=1.75.2
# SHA-256 of rclone-v<version>-linux-<arch>.zip, from the release's SHA256SUMS.
declare -A RCLONE_SHA256=(
  [amd64]=349ac8fba6ff65d6247043f1750cdcb518ec5d500ef91463a10d37c0ccdf3702
  [arm64]=7e1e8d69654941b7b7df84ee74c5f7fb09cce7d5496947fb7bf16b55ff427d10
)

ARCH=$(uname -m)
# Packages ship executables without symbols, as distributions and the Flatpak do.
export CARGO_PROFILE_RELEASE_STRIP=symbols

# Docker runs the container as root: hand what it writes back to the caller.
give_back() {
  local folder
  for folder in /out /cache /work; do
    if [ -d "$folder" ]; then
      chown -R "$OWNER" "$folder"
    fi
  done
}
if [ -n "${OWNER:-}" ]; then
  trap give_back EXIT
fi

install_rust() {
  export RUSTUP_HOME=/cache/rustup CARGO_HOME=/cache/cargo
  export PATH="$CARGO_HOME/bin:$PATH"
  if ! rustup run "$RUST_TOOLCHAIN" cargo --version > /dev/null 2>&1; then
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs |
      sh -s -- -y --no-modify-path --profile minimal --default-toolchain "$RUST_TOOLCHAIN"
  fi
  rustup default "$RUST_TOOLCHAIN"
}

install_nfpm() {
  local arch dir=/cache/nfpm-$NFPM_VERSION
  case "$ARCH" in
    x86_64) arch=x86_64 ;;
    aarch64) arch=arm64 ;;
    *) echo "No nfpm for $ARCH" >&2; return 1 ;;
  esac
  if [ ! -x "$dir/nfpm" ]; then
    local archive=/tmp/nfpm.tar.gz
    curl --proto '=https' -sSfL -o "$archive" \
      "https://github.com/goreleaser/nfpm/releases/download/v$NFPM_VERSION/nfpm_${NFPM_VERSION}_Linux_$arch.tar.gz"
    echo "${NFPM_SHA256[$arch]}  $archive" | sha256sum -c --quiet -
    mkdir -p "$dir"
    tar -xzf "$archive" -C "$dir" nfpm
    rm "$archive"
  fi
  export PATH="$dir:$PATH"
}

install_rclone() {
  local arch dir=/cache/rclone-$RCLONE_VERSION
  case "$ARCH" in
    x86_64) arch=amd64 ;;
    aarch64) arch=arm64 ;;
    *) echo "No rclone for $ARCH" >&2; return 1 ;;
  esac
  if [ ! -x "$dir/rclone" ]; then
    local archive=/tmp/rclone.zip name=rclone-v$RCLONE_VERSION-linux-$arch
    curl --proto '=https' -sSfL -o "$archive" \
      "https://github.com/rclone/rclone/releases/download/v$RCLONE_VERSION/$name.zip"
    echo "${RCLONE_SHA256[$arch]}  $archive" | sha256sum -c --quiet -
    mkdir -p "$dir"
    unzip -q -j -o "$archive" "$name/rclone" -d "$dir"
    rm "$archive"
  fi
  export PATH="$dir:$PATH"
}
