#!/bin/sh
set -eu
export PATH=/usr/bin:/bin:/usr/sbin:/sbin
umask 022
usage() {
  cat <<'HELP'
用法
  sudo ./install.sh [shell|go]          首次默认使用 Shell，重装沿用当前实现
  sudo ./install.sh go --binary 文件    使用已编译的 Go 版，无需 Go 工具链
  sudo ./uninstall.sh [--purge]         卸载当前实现，按需清除配置及备份
HELP
}

action=$1
shift
if [ "$#" = 1 ] && { [ "$1" = -h ] || [ "$1" = --help ]; }; then
  usage
  exit 0
fi
impl=''
binary=''
case "$action:$#" in
  _install:0|_uninstall:0) ;;
  _install:1)
    case "$1" in
      shell|go) impl=$1 ;;
      *) usage >&2; exit 1 ;;
    esac ;;
  _install:3)
    if [ "$1" != go ] || [ "$2" != --binary ] || [ -z "$3" ]; then usage >&2; exit 1; fi
    impl=go
    case "$3" in /*) binary=$3 ;; *) binary="$PWD/$3" ;; esac ;;
  _uninstall:1) [ "$1" = --purge ] || { usage >&2; exit 1; } ;;
  *) usage >&2; exit 1 ;;
esac
if [ "$(id -u)" != 0 ] || [ -z "${SUDO_UID:-}" ] || [ "$SUDO_UID" = 0 ]; then
  echo '请由目标用户通过 sudo 执行' >&2
  exit 1
fi
cd "$(dirname "$0")/.."
base='/Library/Application Support/Ramdisk'
installed="$base/ramdisk"

# 直接识别共用入口，不另存一个可能与实际安装不一致的版本标记。
if [ -z "$impl" ]; then
  impl=shell
  if [ -f "$installed" ] && file -b "$installed" | grep -q '^Mach-O'; then
    impl=go
  fi
fi
if [ "$action" = _uninstall ]; then
  if [ "$impl" = go ]; then
    if [ -L "$base" ] || [ -L "$installed" ] ||
       [ "$(stat -f '%u:%Lp' "$base")" != 0:755 ] ||
       [ "$(stat -f '%u:%Lp' "$installed")" != 0:755 ]; then
      echo '安装目录或命令权限异常，拒绝执行' >&2
      exit 1
    fi
    exec "$installed" _uninstall "$@"
  fi
  exec /bin/zsh -f src/shell/setup.zsh uninstall "$@"
fi
if [ "$impl" = shell ]; then
  exec /bin/zsh -f src/shell/setup.zsh install
fi

# 先以原用户读取或编译，在管理员独占的目录中固定安装内容。
stage=$(mktemp -d /private/tmp/ramdisk-install.XXXXXXXX)
trap 'if [ -f "$stage/ramdisk" ]; then unlink "$stage/ramdisk"; fi; rmdir "$stage"' EXIT
if [ -n "$binary" ]; then
  [ -f "$binary" ] || { echo "找不到 Go 程序 $binary" >&2; exit 1; }
  sudo -n -H -u "#$SUDO_UID" -- /bin/cat "$binary" > "$stage/ramdisk"
else
  sudo -n -H -u "#$SUDO_UID" -- /bin/sh scripts/build.sh > "$stage/ramdisk"
fi
if ! file -b "$stage/ramdisk" | grep -q '^Mach-O'; then
  echo '需要 macOS 的 Go 可执行文件' >&2
  exit 1
fi
chmod 711 "$stage"
chmod 755 "$stage/ramdisk"
if ! version=$(sudo -n -H -u "#$SUDO_UID" -- "$stage/ramdisk" --version) ||
   [ "$version" != 'ramdisk (go)' ]; then
  echo '无法识别此 Go 版 ramdisk，请检查版本和系统架构' >&2
  exit 1
fi
"$stage/ramdisk" _install
