#!/bin/bash
# Build a private, ad-hoc signed component on the target Mac.
set -euo pipefail
cd "$(dirname "$0")/voice-filter"
[[ $(uname -s) == Darwin && $(uname -m) == arm64 ]] || { echo "Requires Apple Silicon macOS" >&2; exit 1; }
umask 077
mkdir -p target
work=$(mktemp -d "$PWD/target/au.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
manifest="$work/manifest.txt"
echo 'Voice Filter 0.0.4 | Apple Silicon | assets verified 2026-12-17' > "$manifest"

verify() {
    local actual
    actual=$(shasum -a 256 "$1" | cut -d ' ' -f 1)
    [[ "$actual" == "$2" ]] || { echo "Hash mismatch: ${1##*/}" >&2; exit 1; }
}

fetch() {
    local name="$1" hash="$2" url="$3"
    if [[ -n "${VOICE_ARCHIVES:-}" ]]; then
        cp "$VOICE_ARCHIVES/$name" "$work/$name"
    else
        curl -qfsSL --proto '=https' --proto-redir '=https' --retry 2 "$url" -o "$work/$name"
    fi
    verify "$work/$name" "$hash"
    printf '%s  %s  %s\n' "$hash" "$name" "$url" >> "$manifest"
}

base=https://github.com/k2-fsa/sherpa-onnx/releases/download
native=sherpa-onnx-v2.0.4-osx-arm64-static-lib
models=sherpa-onnx-voxlock-int8
fetch "$native.tar.bz2" 9ad41dac6b0dec78a6750a494eb596c9eadce91e0f232bfe1b361b1ced7cd25e "$base/v2.0.4/$native.tar.bz2"
fetch "$models.tar.bz2" bcb947f9e8676d3e963f6048b0088505c84f0843bfdc88cb26dde3264d81570b "$base/speech-enhancement-models/$models.tar.bz2"
fetch Apache-2.0.txt cfc7749b96f63bd31c3c42b5c471bf756814053e847c10f3eb003417bc523d30 https://raw.githubusercontent.com/k2-fsa/sherpa-onnx/v2.0.4/LICENSE
ort=https://raw.githubusercontent.com/microsoft/onnxruntime/v1.28.2
fetch ONNX-Runtime.txt 2f07c72751aed99790b8a4869cf2311df85a860b22ded05fa22803587a48922c "$ort/LICENSE"
fetch ThirdPartyNotices.txt 0e07b95f3a8d6230037707c5c4a2b554d12c4cb67369669ac255635528ffcee2 "$ort/ThirdPartyNotices.txt"

tar -xjf "$work/$native.tar.bz2" -C "$work"
tar -xjf "$work/$models.tar.bz2" -C "$work" "$models/enroll.onnx" "$models/chunk_int8.onnx"
verify "$work/$models/enroll.onnx" 5d06048c156bb8cd422d29848e6d38fb26a7b39f6f7fd92eccf2a6ed1ce003c6
verify "$work/$models/chunk_int8.onnx" df61a9d0062b0adbcf1182302b1eb8b815f15ac47ea4923e8e164c1aff64121d

export SHERPA_ONNX_LIB_DIR="$work/$native/lib"
export CLANG_MODULE_CACHE_PATH="$PWD/target/clang-cache"
export RUSTFLAGS="--remap-path-prefix=$HOME=/local --remap-path-prefix=$PWD=/build"
export CFLAGS="-ffile-prefix-map=$HOME=/local -ffile-prefix-map=$PWD=/build"
cargo fetch --locked --target aarch64-apple-darwin
export CARGO_NET_OFFLINE=true
cargo build --locked --release --no-default-features --features au
cargo truce build --au2

bundle="$work/Voice Filter.component"
src="target/bundles/Voice Filter.component/Contents"
res="$bundle/Contents/Resources"
bin="$bundle/Contents/MacOS/Voice Filter"
mkdir -p "$res/Models" "$res/Licenses" "$bundle/Contents/MacOS"
cp "$src/Info.plist" "$bundle/Contents/"
cp "$src/MacOS/Voice Filter" "$bin"
cp "$work/$models/enroll.onnx" "$work/$models/chunk_int8.onnx" "$res/Models/"
cp "$work/Apache-2.0.txt" "$work/ONNX-Runtime.txt" "$work/ThirdPartyNotices.txt" THIRD-PARTY.txt "$res/Licenses/"
(cd "$res/Models" && shasum -a 256 enroll.onnx chunk_int8.onnx) >> "$manifest"
cp "$manifest" "$res/"
codesign --force --sign - --timestamp=none "$bundle"
codesign --verify --strict "$bundle"
file "$bin" | grep -q arm64
otool -L "$bin" | tail -n +2 | awk '$1 !~ /^(\/System\/Library\/|\/usr\/lib\/|@rpath\/VoiceFilter$)/ {exit 1}'
if grep -aFq "$HOME/" "$bin"; then echo 'Build path present' >&2; exit 1; fi
out=$(mktemp -d "$PWD/target/local.XXXXXXXX")
mv "$bundle" "$out/"
echo "Local component: $out/Voice Filter.component"
