#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/.."
python3 scripts/notices.py
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
version=$(awk -F'"' '/^version = / {print $2; exit}' voice-client/Cargo.toml)
name="open-voice-$version"
out="$PWD/dist"
for kind in source linux-x64 windows-x64; do
 folder="$name-$kind"
 d="$stage/$folder"
 mkdir -p "$d"
 cp -r README.md NOTICE.md docs deploy "$d/"
 if [[ $kind = source ]];then
   cp -r .gitignore Cargo.lock Cargo.toml scripts voice-client voice-server "$d/"
   if find "$d" \( -name target -o -name dist -o -name .git -o -name '*.pem' -o -name '*.key' -o -name invite -o -name users.json -o -name '*.wav' \) |grep -q .;then exit 1;fi
 else
   cp -r dist/third-party "$d/"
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
(cd dist;sha256sum "$name"-*.tar.gz "$name"-*.zip >SHA256SUMS;sha256sum -c SHA256SUMS)
