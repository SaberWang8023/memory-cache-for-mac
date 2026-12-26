#!/bin/zsh -f
# 只运行只读命令。副本仅调整数据根目录和所有者，系统工具按原样调用。
setopt ERR_EXIT NO_UNSET PIPE_FAIL
(( EUID != 0 )) || { print -u2 '请用普通用户执行基准测试'; exit 1; }
cd "${0:A:h:h}"
export LC_ALL=C
umask 022
sandbox=$(mktemp -d /private/tmp/ramdisk-bench.XXXXXXXX)
trap '/usr/bin/find "$sandbox" -depth -delete' EXIT
base="$sandbox/Library/Application Support/Ramdisk"
home="$sandbox/Users/测试 用户"
config="$base/config.json"
mkdir -p "$base/user" "$home" "$sandbox/Volumes" "$sandbox/src/go" "$sandbox/config" "$sandbox/shell"
print -rl -- "$EUID" "$(id -un)" "$home" > "$base/owner"
: > "$base/lock"
cp go.mod "$sandbox/"
cp config/* "$sandbox/config/"
cp src/go/*.go "$sandbox/src/go/"
cp src/shell/{ramdisk,common.zsh,config.zsh,disks.zsh} config/config.example.json "$sandbox/shell/"
sed -i '' "s|^root=''|root='$sandbox'|;s/details\\[uid\\] == 0/details[uid] == EUID/" "$sandbox/shell/common.zsh"
sed -i '' "s|newApp(\"/\").cli|newApp(\"$sandbox\").cli|" "$sandbox/src/go/main.go"
sed -i '' '/return \&app{/a\
        rootUID: os.Geteuid(),
' "$sandbox/src/go/system.go"
grep -Fq "root='$sandbox'" "$sandbox/shell/common.zsh"
grep -Fq "newApp(\"$sandbox\").cli" "$sandbox/src/go/main.go"
export CGO_ENABLED=0
go -C "$sandbox" build -trimpath -o "$sandbox/ramdisk" ./src/go
# 体积统计使用未修改的正式构建，不计用户配置、状态文件、日志和服务定义。
go build -trimpath -o "$sandbox/release" ./src/go
print -r -- "$(sw_vers -productVersion) / $(sysctl -n machdep.cpu.brand_string) / $(sysctl -n hw.memsize) 字节 / Zsh $ZSH_VERSION / $(go version)"
wc -c src/shell/{ramdisk,common.zsh,config.zsh,disks.zsh} config/config.example.json | awk 'END {print "Shell 程序及模板字节数", $1}'
stat -f 'Go 程序字节数 %z' "$sandbox/release"

typeset -A exe=(shell "$sandbox/shell/ramdisk" go "$sandbox/ramdisk")
TIMEFMT='%uE %uU %uS %M'
print '场景 实现 样本数 耗时中位数(ms) 耗时P95(ms) CPU中位数(ms) 峰值RSS中位数(MiB)'
measure() {
  local label=$1 action=$2 impl i field
  local -a order values
  for impl in shell go; do
    : > "$sandbox/$impl.times"
    for i in {1..3}; do
      "$exe[$impl]" "$action" > "$sandbox/$impl.out"
    done
  done
  if [[ $action != --version ]]; then
    cmp "$sandbox/shell.out" "$sandbox/go.out"
  fi
  for i in {1..31}; do
    if (( i % 2 )); then order=(shell go); else order=(go shell); fi
    for impl in $order; do
      { time "$exe[$impl]" "$action" > /dev/null 2>&3; } 3>&2 2>> "$sandbox/$impl.times"
    done
  done
  for impl in shell go; do
    # 按各列单独排序，31 个样本取第 16 和第 30 个。
    awk 'NF != 4 || $1 !~ /^[0-9]+us$/ || $2 !~ /^[0-9]+us$/ || $3 !~ /^[0-9]+us$/ || $4 !~ /^[0-9]+$/ {exit 1}
      {print $1+0, ($2+0)+($3+0), $4}
      END {if (NR != 31) exit 1}' "$sandbox/$impl.times" > "$sandbox/samples"
    values=()
    for field in 1 2 3; do
      values+=($(sort -n -k$field,$field "$sandbox/samples" |
        awk -v n="$field" 'NR == 16 || (n == 1 && NR == 30) {printf "%.2f ", $n/(n == 3 ? 1024 : 1000)}'))
    done
    print -r -- "$label $impl 31 $values"
  done
}

# 完整配置和大目录列表使用相同的后端开关，兼容没有 mount_tmpfs 的机器。
cp config/config.example.json "$config"
if [[ ! -x /sbin/mount_tmpfs ]]; then
  plutil -replace tmpfs.enabled -bool NO "$config"
  plutil -replace apfs.enabled -bool YES "$config"
fi
measure 进程启动 --version
measure 默认校验 validate
measure 未挂载状态 status
dirs=('"Cache/'{01..64}'"')
plutil -replace tmpfs.directories -json "[${(j:,:)dirs}]" "$config"
[[ $(plutil -extract tmpfs.directories raw -expect array "$config") == 64 ]]
measure 校验64项目录 validate
