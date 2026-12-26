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
ok install_app shell
ok "$cmd" --version
contains 'ramdisk (shell)'
verify_retained
ok "$cmd" restart --yes
ok install_app go
ok "$cmd" status
cmp "$sandbox/out" "$sandbox/status"
ok "$cmd" stop --yes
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
