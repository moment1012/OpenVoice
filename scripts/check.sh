#!/bin/sh
set -eu
root=$(mktemp -d)
bin=target/release/voice-server
pid=''
stop_server(){
 if [ -n "$pid" ];then kill "$pid" 2>/dev/null || true; wait "$pid" || true;pid='';fi
}
trap 'stop_server; rm -rf "$root"' EXIT
start_server(){
 "$bin" start "$data" 127.0.0.1:47443 > "$root/log" &
 pid=$!
 sleep 0.4
 kill -0 "$pid"
}
for mode in normal low;do
 data="$root/$mode"
 speed=200
 if [ "$mode" = low ];then speed=4;fi
 "$bin" setup "$data" 127.0.0.1:47443 "$speed" 0 4 > "$root/link"
 printf '%s\n' '[{"name":"大厅","capacity":2,"height":720,"fps":30},{"name":"游戏","capacity":32,"height":1080,"fps":60}]' > "$data/channels.json"
 start_server
 target/release/examples/verify "$mode" < "$root/link"
 sleep 1.1
 stop_server
 grep -Eq '^\[[0-9]{6},[1-9][0-9]*\]$' "$data/traffic.json"
done
sed -i 's/monthly_traffic_gb = 0/monthly_traffic_gb = 1/' "$data/config.toml"
sed -i 's/,[0-9]*]/,1000000000]/' "$data/traffic.json"
start_server
target/release/examples/verify quota < "$root/link"
