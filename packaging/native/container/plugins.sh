#!/bin/bash
# Builds the .deb and .rpm packages of the plugins. Runs in a
# manylinux_2_28 container (AlmaLinux 8 with glibc 2.28 and GCC 14), which
# `packaging/native/build.sh plugins` starts.
#
# The plugins are portable: they link libstdc++ statically and need nothing
# from the system but glibc 2.28 or later and libgcc_s. So one build per
# architecture runs on every distribution the packages are for.
set -euo pipefail
# shellcheck source=/dev/null
. /src/packaging/native/container/common.sh

install_rust
install_nfpm
# ONNX Runtime and sherpa-onnx build with Ninja.
command -v ninja > /dev/null || pipx install --quiet ninja==1.13.0

export CARGO_TARGET_DIR=/cache/target
stage=/cache/stage
rm -rf "$stage"

# The crates link libstdc++ by name (-lstdc++), and -static-libstdc++ only
# changes the library that g++ adds by itself. A folder with nothing but the
# static library, searched before the compiler's own, makes that name resolve
# to it.
mkdir -p /cache/static-libstdc++
ln -sf "$(g++ -print-file-name=libstdc++.a)" /cache/static-libstdc++/libstdc++.a
export RUSTFLAGS="-L native=/cache/static-libstdc++"

# ONNX Runtime and sherpa-onnx, from the sources and with the options of the
# Parakeet add-on. That add-on installs into /app/plugins/Parakeet, so the
# build does too, in a cache folder named by the modules it holds.
manifest=/src/packaging/flatpak/com.typewhisper.TypeWhisper.Plugin.Parakeet.json
key=$(python3 /src/packaging/native/flatpak_module.py key "$manifest" onnxruntime sherpa-onnx)
sherpa=/cache/sherpa-onnx-$key
mkdir -p /app/plugins
ln -sfn "$sherpa" /app/plugins/Parakeet
if [ ! -e "$sherpa/.complete" ]; then
  find /cache -maxdepth 1 -name 'sherpa-onnx-*' -exec rm -rf {} +
  mkdir -p "$sherpa"
  for module in onnxruntime sherpa-onnx; do
    python3 /src/packaging/native/flatpak_module.py build "$manifest" "$module" --downloads /cache/downloads
  done
  touch "$sherpa/.complete"
fi

cd /src

# stage_plugin <slug> <id>: the plugin folder's manifest and the license notices.
stage_plugin() {
  local slug=$1 id=$2
  install -Dm644 "plugins/$slug/manifest.json" "$stage/$slug/files/usr/lib/typewhisper/plugins/$id/manifest.json"
  install -Dm644 -t "$stage/$slug/licenses" LICENSE "packaging/licenses/$slug-crates.txt"
}

for entry in assemblyai:com.typewhisper.assemblyai cerebras:com.typewhisper.cerebras \
  claude:com.typewhisper.claude cohere:com.typewhisper.cohere \
  deepgram:com.typewhisper.deepgram elevenlabs:com.typewhisper.elevenlabs gemini:com.typewhisper.gemini \
  gladia:com.typewhisper.gladia groq:com.typewhisper.groq mistral:com.typewhisper.voxtral \
  openai:com.typewhisper.openai openai-compatible:com.typewhisper.openai-compatible \
  openrouter:com.typewhisper.openrouter parakeet:com.typewhisper.parakeet \
  speechmatics:com.typewhisper.speechmatics xai:com.typewhisper.xai; do
  slug=${entry%%:*} id=${entry#*:}
  SHERPA_ONNX_LIB_DIR=/app/plugins/Parakeet/lib cargo build --release --locked -p "tw-plugin-$slug"
  install -Dm755 "$CARGO_TARGET_DIR/release/tw-plugin-$slug" \
    "$stage/$slug/files/usr/lib/typewhisper/plugins/$id/bin/tw-plugin-$slug"
  stage_plugin "$slug" "$id"
done
cp -r /app/plugins/Parakeet/share/licenses/com.typewhisper.TypeWhisper.Plugin.Parakeet/. "$stage/parakeet/licenses/"

whisper=$stage/whisper-cpp/files/usr/lib/typewhisper/plugins/com.typewhisper.whisper-cpp
GGML_NATIVE=OFF GGML_CCACHE=OFF WHISPER_DONT_GENERATE_BINDINGS=1 \
  packaging/flatpak/whisper-cpp-build.sh "$whisper" "$ARCH"
stage_plugin whisper-cpp com.typewhisper.whisper-cpp
# whisper-rs-sys compiles in whisper.cpp, whose MIT notice is not among the
# crate licenses that cargo-about lists.
whisper_sys=$(sed -n '/^name = "whisper-rs-sys"$/{n;s/^version = "\(.*\)"$/\1/p;}' Cargo.lock)
install -Dm644 "$CARGO_HOME"/registry/src/*/"whisper-rs-sys-$whisper_sys/whisper.cpp/LICENSE" \
  "$stage/whisper-cpp/licenses/whisper.cpp/LICENSE"

# Every executable must need nothing from the system but glibc and libgcc_s,
# and every plugin must start here, on glibc 2.28. libmvec is glibc's vector
# math library, which GCC calls for vectorized loops on x86_64.
status=0
while IFS= read -r -d '' file; do
  if ! readelf -h "$file" > /dev/null 2>&1; then
    continue
  fi
  while read -r library; do
    case "$library" in
      libc.so.6 | libm.so.6 | libmvec.so.1 | libgcc_s.so.1 | libpthread.so.0 | libdl.so.2 | librt.so.1 | ld-linux-*) ;;
      *) echo "${file#"$stage"/} needs $library" >&2; status=1 ;;
    esac
  done < <(readelf -d "$file" | sed -n 's/.*(NEEDED).*\[\(.*\)\]$/\1/p')
done < <(find "$stage" -type f -print0)
[ "$status" = 0 ] || exit 1
for folder in "$stage"/*/files/usr/lib/typewhisper/plugins/*/; do
  python3 tools/ci/plugin_smoke.py "$folder"
  for build in "$folder"libexec/*; do
    if [ -f "$build" ]; then
      python3 tools/ci/plugin_smoke.py "$folder" "$build"
    fi
  done
done

for slug in assemblyai cerebras claude cohere deepgram elevenlabs gemini gladia groq mistral openai openai-compatible openrouter parakeet speechmatics whisper-cpp xai; do
  python3 packaging/native/packages.py plugin "$slug" "$stage/$slug" /out --arch "$ARCH"
done
