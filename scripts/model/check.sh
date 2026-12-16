#!/bin/sh
set -eu
tools=$(cd "$(dirname "$0")" && pwd)
model=$(realpath "$1")
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cd "$work"
mkdir -p src/b4
python3 "$tools/export_b4.py" "$model"
python3 "$tools/reformat.py" src/b4/focused.bin packed.bin
python3 "$tools/quant.py" packed.bin
python3 "$tools/reuse.py"
sha256sum src/b4/focused.bin
cmp src/b4/focused.bin "$tools/../../voice-client/src/b4/focused.bin"
