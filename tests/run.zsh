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
suite=$1
source tests/prepare.zsh
typeset -i passed=0
install_app() { test_admin=yes "$repo/install.sh" "$@" }
setup_app() { install_app "$suite" "$@" }
remove_app() { test_admin=yes "$repo/uninstall.sh" "$@" }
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
if [[ $suite == switch ]]; then
  source tests/switch_test.zsh
else
  source tests/install_test.sh
  source tests/config_test.sh
  source tests/runtime_test.sh
  source tests/uninstall_test.sh
fi
print -r -- "$suite 通过 $passed 项检查"
