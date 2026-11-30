#!/bin/sh
# Builds the Whisper plugin with its CPU variants into a plugin folder.
#
#   whisper-cpp-build.sh                        in flatpak-builder, from
#                                               com.typewhisper.TypeWhisper.Plugin.Whisper.json
#   whisper-cpp-build.sh <plugin-folder> <arch> for the native packages, see packaging/native
#
# Runs from the repository's top folder. The caller sets the build environment:
# GGML_NATIVE=OFF, and WHISPER_DONT_GENERATE_BINDINGS=1 where there is no libclang.
#
# A package cannot tune whisper.cpp for the CPU it later runs on (GGML_NATIVE is
# off), and without that whisper.cpp uses only what every CPU of the
# architecture has: on x86_64 that is SSE2, which leaves its matrix code without
# vector instructions. So the plugin carries two builds, one for any CPU and one
# for CPUs with the instructions whisper.cpp gains most from, and
# whisper-cpp-launcher.sh starts the one this CPU can run.
set -eu

if [ $# -eq 0 ]; then
  dest="$FLATPAK_DEST/com.typewhisper.whisper-cpp"
  arch=$FLATPAK_ARCH
else
  dest=${1:?usage: whisper-cpp-build.sh [<plugin-folder> <arch>]}
  arch=${2:?usage: whisper-cpp-build.sh [<plugin-folder> <arch>]}
fi
target=${CARGO_TARGET_DIR:-target}

# build <variant> [GGML_<option>=<value>...]
build() {
  variant=$1
  shift
  # whisper-rs-sys builds whisper.cpp in its build script, which cargo does not
  # run again when only the GGML options change.
  cargo clean --release -p whisper-rs-sys
  env "$@" cargo build --release --locked -p tw-plugin-whisper-cpp
  install -Dm755 "$target/release/tw-plugin-whisper-cpp" "$dest/libexec/tw-plugin-whisper-cpp-$variant"
}

case "$arch" in
  x86_64)
    build x86-64
    # x86-64-v3, ggml's "haswell" level: Intel Core since Haswell (2013), AMD since
    # Excavator (2015). Many Pentium and Celeron models lack it.
    build x86-64-v3 GGML_SSE42=ON GGML_AVX=ON GGML_AVX2=ON GGML_FMA=ON GGML_F16C=ON GGML_BMI2=ON
    ;;
  aarch64)
    build armv8-a
    # Half-precision arithmetic and dot products, as in Cortex-A55, Cortex-A76 and Apple M1.
    build armv8.2-a GGML_CPU_ARM_ARCH=armv8.2-a+dotprod+fp16
    ;;
  *)
    echo "No Whisper build for $arch" >&2
    exit 1
    ;;
esac

install -Dm755 packaging/flatpak/whisper-cpp-launcher.sh "$dest/bin/tw-plugin-whisper-cpp"
install -Dm644 plugins/whisper-cpp/manifest.json "$dest/manifest.json"
if [ $# -eq 0 ]; then
  # The whisper-rs-sys crate compiles in whisper.cpp, whose MIT notice is not among
  # the crate licenses that cargo-about lists.
  install -Dm644 cargo/vendor/whisper-rs-sys-*/whisper.cpp/LICENSE "$FLATPAK_DEST/share/licenses/$FLATPAK_ID/whisper.cpp/LICENSE"
fi
