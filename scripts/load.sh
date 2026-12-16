#!/bin/bash
set -eu
root=$(mktemp -d)
bin=target/release/voice-server
pid=''
cleanup() {
 if [ -n "$pid" ];then kill "$pid" 2>/dev/null || true;wait "$pid" || true;fi
 rm -rf "$root"
}
trap cleanup EXIT
"$bin" setup "$root/data" 127.0.0.1:47443 200 0 100 > "$root/link"
for i in {1..32};do printf 'example123\n' | "$bin" admin "$root/data" add "load$i";done
for n in 32 20;do
 taskset -c "${CPUS:-0,1}" prlimit --as=2147483648 "$bin" start "$root/data" 127.0.0.1:47443 >"$root/log" &
 pid=$!
 sleep 0.5
 kill -0 "$pid"
 target/release/examples/load "$n" <"$root/link"
 grep -E 'VmHWM|VmPeak|Cpus_allowed_list' "/proc/$pid/status"
 kill "$pid"; wait "$pid" || true
 pid=''
done
