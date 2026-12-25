#!/bin/sh
# 各阶段共用临时安装目录，单独执行时从隔离测试入口开始。
if [ -z "${sandbox:-}" ] || [ ! -f "$sandbox/isolated-test" ]; then
  exec /bin/sh "$(dirname "$0")/run.sh"
fi

reject remove_app --purge
ok test -x "$cmd"
ok "$cmd" stop --yes
ok remove_app
ok test -f "$config"
ok test -f "$config.bak"
reject test -L "$cmd"
reject test -e "$home/Library/LaunchAgents/com.local.ramdisk.plist"
reject test -e "$sandbox/Library/LaunchDaemons/com.local.ramdisk.plist"
ok setup_app
contains debug "$config"
ok remove_app --purge
reject test -d "$base"
