#!/bin/sh
# 各阶段共用临时安装目录，单独执行时从隔离测试入口开始。
if [ -z "${sandbox:-}" ] || [ ! -f "$sandbox/isolated-test" ]; then
  exec /bin/sh "$(dirname "$0")/run.sh"
fi

# 安装和服务注册。
reject setup_app --size 1G
reject setup_app --backend apfs
reject remove_app --all
# 首次安装注册失败后，不能留下半套程序或已经启动的服务。
: > "$sandbox/fail-gui"
reject setup_app
reject test -e "$sandbox/registered-system"
reject test -e "$sandbox/registered-gui"
reject test -L "$cmd"
reject test -e "$base/ramdisk"
reject test -e "$sandbox/Library/LaunchDaemons/com.local.ramdisk.plist"
reject test -e "$home/Library/LaunchAgents/com.local.ramdisk.plist"
ok setup_app
ok test -x "$cmd"
ok test "$(stat -f '%Lp' "$config")" = 644
ok plutil -lint "$sandbox/Library/LaunchDaemons/com.local.ramdisk.plist"
ok plutil -extract ProgramArguments.2 raw "$home/Library/LaunchAgents/com.local.ramdisk.plist"
contains apfs
contains "bootstrap gui/$EUID" "$sandbox/services"
contains 'bootstrap system' "$sandbox/services"
ok "$cmd" validate
ok "$cmd" status
contains '512 MiB'
cp "$config" "$sandbox/default.json"
configure '{"tmpfs":{"size":"2G"}}'
: > "$sandbox/offline"
: > "$sandbox/services"
ok setup_app
contains '2G' "$config"
contains 'bootout system' "$sandbox/services"
reject grep -q 'bootstrap gui/' "$sandbox/services"
reject grep -q 'bootout gui/' "$sandbox/services"
unlink "$sandbox/offline"
cp "$base/owner" "$sandbox/owner"
print 'other' > "$base/owner"
reject setup_app
reject remove_app --purge
cp "$sandbox/owner" "$base/owner"
unlink "$cmd"
print '保留' > "$cmd"
reject setup_app
contains '保留' "$cmd"
unlink "$cmd"
ok setup_app
