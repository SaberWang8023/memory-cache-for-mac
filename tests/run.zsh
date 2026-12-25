#!/bin/zsh -f
setopt ERR_EXIT NO_UNSET PIPE_FAIL
(( EUID != 0 )) || { print -u2 '请用普通用户执行测试'; exit 1; }
sandbox=$(mktemp -d)
sandbox=${sandbox:A}
trap '[[ -f $sandbox/isolated-test ]] && /usr/bin/find "$sandbox" -depth -delete' EXIT
: > "$sandbox/isolated-test"
home="$sandbox/Users/测试 用户"
base="$sandbox/Library/Application Support/Ramdisk"
config="$base/config.json"
cmd="$sandbox/usr/local/bin/ramdisk"
tmp="$home/tmpfs"
apfs="$sandbox/Volumes/Ramdisk"
mkdir -p "$home" "$sandbox/Volumes" "$sandbox/repo/src"
cp install.sh uninstall.sh "$sandbox/repo"
cp src/*.zsh src/ramdisk "$sandbox/repo/src"
# 使用真实脚本和系统 plutil，只在临时副本中替换权限及系统操作。
sed "s|^root=''|root='$sandbox'|;s/details\\[uid\\] == 0/details[uid] == EUID/" src/common.zsh > "$sandbox/repo/src/common.zsh"
cat tests/mock.zsh >> "$sandbox/repo/src/common.zsh"
grep -Fq "root='$sandbox'" "$sandbox/repo/src/common.zsh"
export SUDO_USER=$(id -un) SUDO_UID=$EUID
typeset -i passed=0
setup_app() { test_admin=yes "$sandbox/repo/install.sh" "$@" }
remove_app() { test_admin=yes "$sandbox/repo/uninstall.sh" "$@" }
ok() {
  if ! "$@" > "$sandbox/out" 2>&1; then
    cat "$sandbox/out" >&2
    print -ru2 -- "意外失败 $*"; exit 1
  fi
  (( ++passed ))
}
reject() {
  if "$@" > "$sandbox/out" 2>&1; then
    cat "$sandbox/out" >&2
    print -ru2 -- "意外成功 $*"; exit 1
  fi
  (( ++passed ))
}
contains() { grep -Fq -- "$1" "${2:-$sandbox/out}" || { cat "$sandbox/out"; print -ru2 -- "缺少 $1"; exit 1; }; (( ++passed )) }
configure() { print -r -- "$1" > "$config" }
source tests/install_test.sh
source tests/config_test.sh
source tests/runtime_test.sh
source tests/uninstall_test.sh
print -r -- "$passed 项检查通过"
