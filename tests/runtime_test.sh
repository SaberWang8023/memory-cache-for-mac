#!/bin/sh
# 各阶段共用临时安装目录，单独执行时从隔离测试入口开始。
if [ -z "${sandbox:-}" ] || [ ! -f "$sandbox/isolated-test" ]; then
  exec /bin/sh "$(dirname "$0")/run.sh"
fi

# 手动启动要保留原始目录名，不能执行配置内容。
configure '{"tmpfs":{"autoStart":false,"directories":["中文 名称/子目录","Cache/*","a; echo b","$(echo BAD)","A\"B"]}}'
ok "$cmd" _auto apfs
test_admin=yes ok "$cmd" _auto tmpfs
reject test -e "$sandbox/tmpfs"
reject "$cmd" start apfs
ok "$cmd" start
for dir in '中文 名称/子目录' 'Cache/*' 'a; echo b' '$(echo BAD)' 'A"B' '.metadata_never_index'; do
  ok test -e "$tmp/$dir"
done
contains '-i -s 512m' "$sandbox/creation"
ok "$cmd" start
ok test "$(wc -l < "$sandbox/creation" | tr -d ' ')" = 1
reject remove_app
contains 'ramdisk stop'
reject "$cmd" stop <<< no
ok test -f "$sandbox/tmpfs"

# 新配置有错或目标目录有数据时保留旧盘。
configure '{"apfs":{"size":"typo"}}'
reject "$cmd" restart --yes
contains 'apfs.size'
configure '{"tmpfs":{"mountPoint":"~/busy"}}'
mkdir "$home/busy"
print '保留' > "$home/busy/keep"
reject "$cmd" restart --yes
contains '保留' "$home/busy/keep"
ok test -f "$sandbox/tmpfs"
ln -s "$sandbox/Volumes" "$home/escape"
configure '{"tmpfs":{"mountPoint":"~/escape/test"}}'
reject "$cmd" validate
reject "$cmd" restart --yes
reject test -d "$sandbox/Volumes/test"
ok test -f "$sandbox/tmpfs"
configure '{"tmpfs":{"mountPoint":"~/工作/测试 盘","directories":[],"excludeFromSpotlight":false}}'
ok "$cmd" restart --yes
ok test -d "$home/工作/测试 盘"
ok test -z "$(ls -A "$home/工作/测试 盘")"
ok "$cmd" stop --yes

# 路径相同也不接管外部挂载。
configure '{}'
print -r -- "$tmp" > "$sandbox/tmpfs"
reject "$cmd" start
ok "$cmd" stop --yes
ok test -f "$sandbox/tmpfs"
unlink "$sandbox/tmpfs"
test_admin=yes ok "$cmd" _auto tmpfs
ok test -d "$tmp/Cache/Chrome"
export test_boot=boot2
ok "$cmd" stop --yes
ok test -f "$sandbox/tmpfs"
reject "$cmd" start
unset test_boot
cp "$base/tmpfs.state" "$sandbox/saved-state"
sed -i '' '5s/.*/other/' "$base/tmpfs.state"
reject "$cmd" stop --yes
ok test -f "$sandbox/tmpfs"
cp "$sandbox/saved-state" "$base/tmpfs.state"
ok "$cmd" stop --yes

# 双后端、单盘改名及设备归属。
configure '{"apfs":{"enabled":true}}'
ok "$cmd" start
contains 'ram://1048576' "$sandbox/hdi"
ok test -d "$apfs/Cache/Music"
ok test -d "$tmp/Downloads"
configure '{"tmpfs":{"enabled":false},"apfs":{"enabled":true,"volumeName":"我的 缓存","size":"1g","directories":[],"excludeFromSpotlight":false}}'
ok "$cmd" status apfs
contains "$apfs"
contains '我的 缓存'
reject "$cmd" restart apfs <<< no
ok "$cmd" restart apfs --yes
contains 'detach /dev/disk42' "$sandbox/hdi"
contains 'ram://2097152' "$sandbox/hdi"
ok test -f "$sandbox/tmpfs"
reject test -d "$apfs"
ok test -d "$sandbox/Volumes/我的 缓存"
ok test -z "$(ls -A "$sandbox/Volumes/我的 缓存")"
: > "$sandbox/foreign"
reject "$cmd" stop apfs --yes
contains '拒绝分离'
ok test -f "$sandbox/apfs"
unlink "$sandbox/foreign"
: > "$sandbox/replaced"
reject "$cmd" stop apfs --yes
contains '挂载身份已变化'
ok test -f "$sandbox/apfs"
unlink "$sandbox/replaced"
: > "$sandbox/busy"
reject "$cmd" restart --yes
ok test -f "$sandbox/apfs"
ok test -f "$sandbox/tmpfs"
unlink "$sandbox/busy"
configure '{"tmpfs":{"enabled":false}}'
ok "$cmd" restart --yes
reject test -f "$sandbox/apfs"
reject test -f "$sandbox/tmpfs"

# 运行中的旧盘必须计入单盘重建预算，超限时不能先卸载。
configure '{"apfs":{"enabled":true,"size":"6G"}}'
ok "$cmd" start
configure '{"tmpfs":{"size":"4G"}}'
reject "$cmd" restart tmpfs --yes
contains '50%'
ok test -f "$sandbox/tmpfs"
ok "$cmd" status tmpfs
contains '运行中 512 MiB'
ok "$cmd" stop --yes

# 部分失败的清理和日志级别。
configure '{"apfs":{"enabled":true}}'
: > "$sandbox/no-partition"
: > "$sandbox/hdi"
reject "$cmd" start
contains 'tmpfs 已启动'
contains 'apfs 启动失败'
contains 'detach /dev/disk42' "$sandbox/hdi"
ok test -d "$tmp/Downloads"
unlink "$sandbox/no-partition"
: > "$sandbox/no-index"
configure '{"logLevel":"warn"}'
ok "$cmd" restart --yes
contains '[warn]'
[[ $(<"$sandbox/out") != *已启动* ]]
configure '{"logLevel":"error"}'
ok "$cmd" restart --yes
[[ ! -s $sandbox/out ]]
configure '{"logLevel":"debug"}'
ok "$cmd" restart --yes
contains '[debug]'
unlink "$sandbox/no-index"

# 初始化失败后只补齐目录，保留挂载和已写入的数据。
ok "$cmd" stop --yes
configure '{"apfs":{"enabled":true}}'
: > "$sandbox/no-downloads"
reject "$cmd" start
for dir in "$tmp" "$apfs"; do
  print -r -- 保留 > "$dir/文件"
  reject test -d "$dir/Downloads"
done
reject "$cmd" start
ok "$cmd" status
contains '初始化未完成'
unlink "$sandbox/no-downloads"
configure '{"tmpfs":{"mountPoint":"~/新盘"},"apfs":{"enabled":true}}'
reject "$cmd" start tmpfs
reject test -e "$home/新盘"
configure '{"apfs":{"enabled":true}}'
ok "$cmd" start
for dir in "$tmp" "$apfs"; do
  contains 保留 "$dir/文件"
  ok test -d "$dir/Downloads"
  ok rmdir "$dir/Downloads"
done
ok "$cmd" start
reject test -e "$tmp/Downloads"
reject test -e "$apfs/Downloads"

# stop 不依赖配置，但必须保留身份检查、确认和必要的提权。
configure '{'
: > "$sandbox/replaced"
reject "$cmd" stop apfs --yes
contains '挂载身份已变化'
unlink "$sandbox/replaced"
reject "$cmd" stop <<< no
contains '操作已取消'
: > "$sandbox/no-sudo"
reject "$cmd" stop --yes
contains '禁止提权'
ok "$cmd" stop apfs --yes
ok test -f "$sandbox/tmpfs"
unlink "$sandbox/no-sudo"
ok "$cmd" stop --yes
reject test -f "$sandbox/tmpfs"

# 只操作 APFS 时无需 sudo，已禁用但仍在运行的 tmpfs 需要提权才能停止。
configure '{"tmpfs":{"enabled":false},"apfs":{"enabled":true}}'
: > "$sandbox/no-sudo"
ok "$cmd" start
ok test -f "$sandbox/apfs"
ok "$cmd" restart --yes
ok "$cmd" stop --yes
reject test -f "$sandbox/apfs"
unlink "$sandbox/no-sudo"
configure '{"logLevel":"debug"}'
ok "$cmd" start
configure '{"tmpfs":{"enabled":false},"apfs":{"enabled":true}}'
: > "$sandbox/no-sudo"
reject "$cmd" restart --yes
contains '禁止提权'
ok test -f "$sandbox/tmpfs"
unlink "$sandbox/no-sudo"
configure '{"logLevel":"debug"}'
