#!/bin/sh
# Offline first install, using the binary shipped alongside deploy/.
set -eu
umask 077
cd "$(dirname "$0")/.."
bin=$PWD/voice-server
unit=$PWD/deploy/open-voice.service
test -x "$bin" && test -r "$unit" || { echo '请从 Linux 发布包运行此脚本。' >&2; exit 1; }
check=false
if [ "${1:-}" = --check ];then check=true;shift;fi
addr=${1:-}
if [ -z "$addr" ];then
 addr=$(hostname -I | awk '{for(i=1;i<=NF;i++)if($i~/^[0-9.]+$/){print $i;exit}}')
fi
case "$addr" in ''|*[!a-zA-Z0-9.-]*) echo '请指定 IPv4 或域名（无需端口）。' >&2;exit 1;;esac
endpoint=$addr:47443
echo "邀请地址 $endpoint。云主机或 NAT 请确认这是朋友能访问的地址。" >&2
echo '放行 TCP 47443、UDP 47000、UDP 47004。脚本不修改防火墙。' >&2
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
"$bin" setup "$tmp/test" "$endpoint" >/dev/null
if "$check";then
 test -s "$tmp/test/identity.key" && test -s "$tmp/test/access.json" && test -s "$tmp/test/config.toml"
 echo '临时初始化通过，未安装系统服务。'
 exit 0
fi
[ "$(id -u)" = 0 ] || { echo '请用 sudo 运行。' >&2;exit 1; }
for c in systemctl useradd runuser install; do command -v "$c" >/dev/null;done
[ -d /run/systemd/system ] || { echo '需要 systemd。' >&2;exit 1; }
base=/var/lib/open-voice
dest=/usr/local/bin/voice-server
service=/etc/systemd/system/open-voice.service
for path in "$base" "$dest" "$service";do
 if [ -e "$path" ] || [ -L "$path" ];then echo "已有 $path，停止安装以保留已有实例。" >&2;exit 1;fi
done
if id open-voice >/dev/null 2>&1;then echo '已存在 open-voice 用户，请按 README 手动部署。' >&2;exit 1;fi
useradd --system --user-group --home-dir "$base" --no-create-home --shell /usr/sbin/nologin open-voice
install -d -m 0700 -o open-voice -g open-voice "$base"
install -m 0755 "$bin" "$dest"
install -m 0644 "$unit" "$service"
cd "$base"
code=$(runuser -u open-voice -- "$dest" setup "$base/data" "$endpoint")
systemctl daemon-reload
systemctl enable --now open-voice.service
sleep 1
systemctl is-active --quiet open-voice.service
printf '一次性服主邀请码（30 分钟内有效，请勿转发）\n%s\n' "$code"
