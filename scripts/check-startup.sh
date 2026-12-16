#!/bin/sh
# A missing optional screen component must never prevent the login window.
set -eu
exe=${1:-target/x86_64-pc-windows-gnu/release/voice-client.exe}
imports=$(x86_64-w64-mingw32-objdump -p "$exe" | awk '/DLL Name:/ {print tolower($3)}')
echo "$imports" | grep -qx 'user32.dll' || { echo "Invalid Windows import table" >&2; exit 1; }
if echo "$imports" | grep -Ex '(mfplat|mf|mfreadwrite|d3d11|dxgi)\.dll'; then
    echo "Unexpected startup dependency on screen DLLs" >&2
    exit 1
fi
# Importing any of these statically breaks 1507/1511 or 1607 at load time.
if x86_64-w64-mingw32-objdump -p "$exe" | grep -E '[[:space:]](GetDpiForSystem|GetDpiForWindow|SetProcessDpiAwarenessContext|SetThreadDpiAwarenessContext|AdjustWindowRectExForDpi|GetSystemMetricsForDpi)$'; then
    echo "Unexpected dependency on a newer Windows DPI API" >&2
    exit 1
fi
