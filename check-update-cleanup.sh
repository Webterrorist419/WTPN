#!/usr/bin/env bash
set -euo pipefail
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
cd "$(dirname "$0")"
source <(sed -n '/^rotate_upgrade_snapshots(){/,/^}/p' install.sh)
previous=$tmp/wtpn
for n in 11111111 22222222 33333333; do
 snapshot=$previous/snapshot-$n
 mkdir -p "$snapshot/data"
 echo db > "$snapshot/data/vpn_bot.db"
 echo svc > "$snapshot/service"
 touch "$snapshot/rust-config.json"
 basename "$snapshot" > "$previous/LAST"
 if [[ $n != 22222222 ]]; then rotate_upgrade_snapshots; fi
done
test -d "$snapshot"
test -d "$previous/snapshot-22222222"
test ! -d "$previous/snapshot-11111111"
echo "WTPN OK"
