#!/bin/sh
# The Whisper plugin's executable in its Flatpak add-on. Starts the build of the
# plugin that this CPU runs fastest, see whisper-cpp-build.sh.
libexec="$(dirname "$0")/../libexec"
case "$(uname -m)" in
  x86_64)
    field=flags base=x86-64 fast=x86-64-v3 needs="avx avx2 fma f16c bmi2"
    ;;
  aarch64)
    field=Features base=armv8-a fast=armv8.2-a needs="asimddp fphp asimdhp"
    ;;
  *)
    echo "No Whisper build for $(uname -m)" >&2
    exit 1
    ;;
esac
features=" $(grep -m 1 "^${field}[[:space:]]*:" /proc/cpuinfo | cut -d : -f 2-) "
variant=$fast
for feature in $needs; do
  case "$features" in
    *" $feature "*) ;;
    *) variant=$base ;;
  esac
done
exec "$libexec/tw-plugin-whisper-cpp-$variant" "$@"
