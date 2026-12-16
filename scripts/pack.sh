#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/.."
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
git diff --quiet HEAD -- || { echo "Commit changes before packaging" >&2; exit 1; }
python3 scripts/notices.py "$stage/third-party"
version=$(awk -F'"' '/^version = / {print $2; exit}' voice-client/Cargo.toml)
name="open-voice-$version"
out="$PWD/dist"
mkdir -p "$out"
for kind in source linux-x64 windows-x64; do
 folder="$name-$kind"
 d="$stage/$folder"
 mkdir -p "$d"
 if [[ $kind = source ]];then
   git archive --format=tar HEAD | tar -x -C "$d"
   if find "$d" \( -name target -o -name dist -o -name .git -o -name '*.pem' -o -name '*.key' -o -name invite -o -name users.json -o -name '*.wav' \) |grep -q .;then exit 1;fi
 else
   cp -r README.md LICENSE NOTICE.md docs deploy "$stage/third-party" "$d/"
   mkdir "$d/voice-client"
   cp voice-client/Opus-COPYING.txt "$d/voice-client/"
 fi
 if [[ $kind = windows-x64 ]];then
    cp target/x86_64-pc-windows-gnu/release/voice-client.exe "$d/"
    (cd "$stage"; zip -qr "$folder.zip" "$folder")
    mv "$stage/$folder.zip" "$out/"
 else
    if [[ $kind = linux-x64 ]];then cp target/release/voice-server "$d/";fi
    tar -czf "$out/$folder.tar.gz" --owner=0 --group=0 -C "$stage" "$folder"
 fi
done
(cd dist;sha256sum "$name-linux-x64.tar.gz" "$name-source.tar.gz" "$name-windows-x64.zip" >SHA256SUMS;sha256sum -c SHA256SUMS)
