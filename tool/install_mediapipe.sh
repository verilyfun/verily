#!/usr/bin/env bash
set -euo pipefail

# Installs the MediaPipe library that replays on-device checks on the server,
# into <directory>. The release image is built with this script, and a
# developer can run it to replay checks locally:
#
#   export MEDIAPIPE_LIBRARY_PATH="$(tool/install_mediapipe.sh .devlogs/mediapipe)"
#
# It prints nothing but the library's path.
#
# The archives and their SHA-256 are the ones `mediapipe_core` publishes for
# its own version; `verily_verification/tests/release_image.rs` fails when the
# two differ.

if [ "$#" -ne 1 ]; then
	echo "usage: $0 <directory>" >&2
	exit 64
fi

release="https://github.com/ifiokjr/mediapipe/releases/download/native-v1.0.0-1"
case "$(uname -s)-$(uname -m)" in
Linux-x86_64)
	archive="mediapipe-v1.0.0-linux-x64.zip"
	checksum="4dc233fed2d307daf7ab4d220c081bfb588c4fd794fbf0f05ebe82ef84865917"
	library="libmediapipe.so"
	;;
Darwin-arm64)
	archive="mediapipe-v1.0.0-macos-arm64.zip"
	checksum="49c24e9f0f32c9028cfa77da271453fb16d9bd3ad6c8d7d86a471567dfaf3c5a"
	library="libmediapipe.dylib"
	;;
*)
	echo "MediaPipe has no library for $(uname -s) on $(uname -m)." >&2
	exit 69
	;;
esac

mkdir -p "$1"
destination="$(cd "$1" && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
curl --fail --silent --show-error --location --retry 5 --retry-all-errors \
	--output "$work/$archive" "$release/$archive"
if command -v sha256sum >/dev/null 2>&1; then
	echo "$checksum  $work/$archive" | sha256sum --check --strict --quiet
else
	echo "$checksum  $work/$archive" | shasum -a 256 -c - >&2
fi

# The library finds the OpenCV libraries beside it, so they stay together.
unzip -q -o "$work/$archive" -d "$destination"
if [ ! -f "$destination/$library" ]; then
	echo "$archive holds no $library." >&2
	exit 1
fi
echo "$destination/$library"
