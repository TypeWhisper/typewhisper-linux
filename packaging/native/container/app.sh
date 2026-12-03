#!/bin/bash
# Builds the app's package: the .deb in Debian 13, the .rpm in openSUSE Leap
# 16.0. `packaging/native/build.sh deb|rpm` starts it in that container.
#
#   app.sh deb|rpm
#
# Each is built on the oldest distribution of its family that the app supports,
# against the libraries there, and depends on them by soname: the .rpm from
# Leap 16.0 also installs on Fedora. Leap 16.0 has no gtk4-layer-shell, so the
# .rpm brings the version of the Flatpak along in /usr/lib/typewhisper/lib.
set -euo pipefail
format=${1:?usage: app.sh deb|rpm}
# shellcheck source=/dev/null
. /src/packaging/native/container/common.sh

case "$format" in
  deb)
    export DEBIAN_FRONTEND=noninteractive
    apt-get update -qq
    # appstream brings the ITS rules that msgfmt needs to translate the metadata.
    apt-get install -y -qq --no-install-recommends \
      build-essential ca-certificates curl pkg-config gettext appstream dpkg-dev python3 \
      libgtk-4-dev libadwaita-1-dev libgtk4-layer-shell-dev libpulse-dev libgstreamer1.0-dev > /dev/null
    ;;
  rpm)
    zypper --non-interactive --quiet refresh
    zypper --non-interactive --quiet install --no-recommends \
      gcc gcc-c++ curl tar gzip pkg-config gettext-tools AppStream python3 rpm-build \
      gtk4-devel libadwaita-devel libpulse-devel gstreamer-devel meson ninja wayland-devel wayland-protocols-devel
    ;;
  *)
    echo "usage: app.sh deb|rpm" >&2
    exit 1
    ;;
esac
install_rust
install_nfpm

export CARGO_TARGET_DIR=/cache/target
stage=/cache/stage
rm -rf "$stage" /cache/translated
files=$stage/files
mkdir -p "$files" "$stage/licenses"

if [ "$format" = rpm ]; then
  # The gtk4-layer-shell module of the app's Flatpak manifest, installed into /app.
  mkdir -p /app
  python3 /src/packaging/native/flatpak_module.py build \
    /src/packaging/flatpak/com.typewhisper.TypeWhisper.json gtk4-layer-shell --downloads /cache/downloads
  export PKG_CONFIG_PATH=/app/lib/pkgconfig
  export RUSTFLAGS="-C link-arg=-Wl,-rpath,/usr/lib/typewhisper/lib"
  install -d "$files/usr/lib/typewhisper/lib"
  cp -P /app/lib/libgtk4-layer-shell.so.* "$files/usr/lib/typewhisper/lib/"
  cp -r /app/share/licenses/com.typewhisper.TypeWhisper/gtk4-layer-shell "$stage/licenses/"
  # Where the executable finds the library before it is installed.
  export LD_LIBRARY_PATH=/app/lib
fi

cd /src
cargo build --release --locked -p typewhisper
install -Dm755 "$CARGO_TARGET_DIR/release/typewhisper" "$files/usr/bin/typewhisper"
# The command line tool's completions, where each shell looks for them.
if [ "$format" = deb ]; then
  zsh_completions=usr/share/zsh/vendor-completions
else
  zsh_completions=usr/share/zsh/site-functions
fi
for completion in bash:usr/share/bash-completion/completions/typewhisper \
  zsh:$zsh_completions/_typewhisper fish:usr/share/fish/vendor_completions.d/typewhisper.fish; do
  install -d "$files/$(dirname "${completion#*:}")"
  "$files/usr/bin/typewhisper" completions "${completion%%:*}" > "$files/${completion#*:}"
  chmod 644 "$files/${completion#*:}"
done
tools/i18n/build-catalogs.sh "$files/usr/share/locale"
tools/i18n/translate-packaging.sh /cache/translated
install -Dm644 /cache/translated/com.typewhisper.TypeWhisper.desktop \
  "$files/usr/share/applications/com.typewhisper.TypeWhisper.desktop"
install -Dm644 /cache/translated/com.typewhisper.TypeWhisper.metainfo.xml \
  "$files/usr/share/metainfo/com.typewhisper.TypeWhisper.metainfo.xml"
install -Dm644 packaging/com.typewhisper.TypeWhisper.svg \
  "$files/usr/share/icons/hicolor/scalable/apps/com.typewhisper.TypeWhisper.svg"
# GNOME Shell lists it among the system's extensions; the user turns it on.
install -d "$files/usr/share/gnome-shell/extensions"
cp -r gnome-shell-extension/typewhisper@typewhisper.com "$files/usr/share/gnome-shell/extensions/"
# The plugin packages install into it.
install -d "$files/usr/lib/typewhisper/plugins"
install -Dm644 -t "$stage/licenses" LICENSE packaging/licenses/typewhisper-crates.txt

# Loading every library it links is the first thing the app does.
version=$("$files/usr/bin/typewhisper" --version)
echo "Built $version"

python3 packaging/native/packages.py app "$stage" /out --arch "$ARCH" --format "$format"
