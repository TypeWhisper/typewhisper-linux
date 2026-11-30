#!/bin/sh
# Unpacks a plugin ZIP inside the bare GNOME runtime, as the app's download will
# outside /app, and checks that the plugin answers initialize. Every build in
# libexec/ (the Whisper plugin's CPU variants) must start as well.
#
#   tools/catalog/test-plugin-zip.sh <plugin.zip>
#
# Needs flatpak with the runtime of packaging/flatpak/com.typewhisper.TypeWhisper.json.
set -eu

zip=$(realpath "${1:?usage: test-plugin-zip.sh <plugin.zip>}")
repo=$(cd "$(dirname "$0")/../.." && pwd)
runtime=$(python3 "$repo/tools/catalog/plugin_release.py" runtime)

# The runtime has no /app, so the plugin finds nothing of the app's or an add-on's.
# shellcheck disable=SC2016 # The script expands its arguments inside the sandbox.
flatpak run --filesystem="$repo:ro" --filesystem="$(dirname "$zip"):ro" \
  --command=sh "$runtime" -c '
    set -eu
    repo=$1 zip=$2
    dest=$(mktemp -d)
    python3 "$repo/tools/catalog/plugin_release.py" unpack "$zip" "$dest/plugin"
    python3 "$repo/tools/ci/plugin_smoke.py" "$dest/plugin"
    for build in "$dest"/plugin/libexec/*; do
      if [ -f "$build" ]; then
        python3 "$repo/tools/ci/plugin_smoke.py" "$dest/plugin" "$build"
      fi
    done
    rm -rf "$dest"
  ' sh "$repo" "$zip"
