# 首次安装、无参数重装和错误选择均不能误触发编译。
reject install_app unknown
reject install_app --size 2G
reject install_app shell --binary "$sandbox/ramdisk-test"
reject install_app go --binary
reject test -e "$base"
ok install_app
ok "$cmd" --version
contains 'ramdisk (shell)'
ok cmp config/config.example.json "$config"
ok install_app
reject test -e "$sandbox/builds"

# 两个实现共享同一份配置、备份、挂载记录和服务定义。
configure '{"tmpfs":{"size":"2G","directories":["构建 缓存"]},"apfs":{"enabled":true,"volumeName":"我的 缓存"}}'
cp "$config" "$sandbox/expected"
cp "$config" "$config.bak"
ok "$cmd" start
ok "$cmd" status
cp "$sandbox/out" "$sandbox/status"
ok "$cmd" --help
cp "$sandbox/out" "$sandbox/help"
print -r -- 保留 > "$tmp/构建 缓存/文件"
print -r -- 保留 > "$sandbox/Volumes/我的 缓存/文件"
cp "$base/tmpfs.state" "$sandbox/tmpfs.state"
cp "$base/user/apfs.state" "$sandbox/apfs.state"
verify_retained() {
  ok cmp "$config" "$sandbox/expected"
  ok cmp "$config.bak" "$sandbox/expected"
  ok cmp "$base/tmpfs.state" "$sandbox/tmpfs.state"
  ok cmp "$base/user/apfs.state" "$sandbox/apfs.state"
  ok "$cmd" status
  cmp "$sandbox/out" "$sandbox/status"
  ok "$cmd" --help
  cmp "$sandbox/out" "$sandbox/help"
  contains '保留' "$tmp/构建 缓存/文件"
  contains '保留' "$sandbox/Volumes/我的 缓存/文件"
}

# 分别让第一个或第二个服务注册失败，核对程序、服务和挂载。
verify_rollback() {
  local previous=$1 next=$2 scope=$3
  local daemon="$sandbox/Library/LaunchDaemons/com.local.ramdisk.plist"
  local agent="$home/Library/LaunchAgents/com.local.ramdisk.plist"
  cp "$daemon" "$sandbox/daemon"
  cp "$agent" "$sandbox/agent"
  : > "$sandbox/fail-$scope"
  reject install_app "$next"
  reject test -f "$sandbox/fail-$scope"
  ok "$cmd" --version
  contains "ramdisk ($previous)"
  ok cmp "$daemon" "$sandbox/daemon"
  ok cmp "$agent" "$sandbox/agent"
  ok test -f "$sandbox/registered-system"
  ok test -f "$sandbox/registered-gui"
  verify_retained
}
verify_rollback shell go gui
verify_rollback shell go system

# 无效程序与编译失败均在替换入口之前退出。
reject install_app go --binary "$sandbox/不存在"
reject install_app go --binary "$repo/src/shell/ramdisk"
reject install_app go --binary /usr/bin/true
: > "$sandbox/build-failure"
reject install_app go
ok "$cmd" --version
contains 'ramdisk (shell)'
verify_retained

# 使用已有二进制时，即使无法编译也能完成切换。
cp "$sandbox/ramdisk-test" "$sandbox/Go 版本"
ok install_app go --binary "$sandbox/Go 版本"
ok "$cmd" --version
contains 'ramdisk (go)'
for file in common.zsh config.zsh disks.zsh config.example.json; do
  reject test -e "$base/$file"
done
verify_retained
reject remove_app --purge
unlink "$sandbox/build-failure"
ok install_app
ok "$cmd" --version
contains 'ramdisk (go)'
verify_retained

# 反向切换仍可用 Shell 正常管理这两块盘。
verify_rollback go shell system
verify_rollback go shell gui
for file in common.zsh config.zsh disks.zsh config.example.json; do
  reject test -e "$base/$file"
done
ok install_app shell
ok "$cmd" --version
contains 'ramdisk (shell)'
verify_retained
ok "$cmd" restart --yes
ok install_app go
ok "$cmd" status
cmp "$sandbox/out" "$sandbox/status"
ok "$cmd" stop --yes

# 两个实现均能接着完成另一版中断的初始化。
configure '{"tmpfs":{},"apfs":{"enabled":true}}'
for next in shell go; do
  : > "$sandbox/no-downloads"
  reject "$cmd" start
  print -r -- 保留 > "$tmp/文件"
  print -r -- 保留 > "$apfs/文件"
  ok install_app "$next"
  ok "$cmd" status
  contains '初始化未完成'
  unlink "$sandbox/no-downloads"
  ok "$cmd" start
  for dir in "$tmp" "$apfs"; do
    contains 保留 "$dir/文件"
    ok test -d "$dir/Downloads"
  done
  ok "$cmd" stop --yes
done
: > "$sandbox/build-failure"
ok remove_app
ok test -f "$config"
ok remove_app --purge
reject test -d "$base"

# 没有 mount_tmpfs 时，两种实现创建的默认配置都应只启用 APFS。
: > "$sandbox/no-tmpfs"
unlink "$sandbox/build-failure"
for implementation in shell go; do
  ok install_app "$implementation"
  ok plutil -extract tmpfs.enabled raw "$config"
  contains false
  ok plutil -extract apfs.enabled raw "$config"
  contains true
  ok "$cmd" validate
  ok remove_app --purge
done
