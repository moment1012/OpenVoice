#!/usr/bin/env bash
# Run after building the Windows release with the matching Cargo.toml.
set -euo pipefail
cd "$(dirname "$0")/.."
key="${OPEN_VOICE_RELEASE_KEY:?Set OPEN_VOICE_RELEASE_KEY to a separate Ed25519 PEM path}"
version=$(awk -F'"' '/^version = / {print $2; exit}' voice-client/Cargo.toml)
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]
out=dist/updates
mkdir -p "$out"
tmp=$(mktemp -d)
trap 'rm -f "$tmp/message" "$tmp/sig" "$tmp/pub"; rmdir "$tmp"' EXIT
openssl pkey -in "$key" -pubout -outform DER | tail -c 32 > "$tmp/pub"
cmp voice-client/src/release.pub "$tmp/pub"
exe="$out/voice-client-$version.exe"
cp target/x86_64-pc-windows-gnu/release/voice-client.exe "$exe"
size=$(stat -c %s "$exe")
sha=$(sha256sum "$exe" | cut -d' ' -f1)
printf 'open-voice/windows-x64/v1\n%s\n%s\n%s\n' "$version" "$size" "$sha" > "$tmp/message"
openssl pkeyutl -sign -rawin -inkey "$key" -in "$tmp/message" -out "$tmp/sig"
signature=$(od -An -tx1 -v "$tmp/sig" | tr -d ' \n')
printf '{"version":"%s","size":%s,"sha256":"%s","signature":"%s"}\n' "$version" "$size" "$sha" "$signature" > "$out/latest.json"
VOICE_RELEASE_CHECK="$PWD/$out" cargo test --offline --release --locked --bin voice-client update::tests::released_package
