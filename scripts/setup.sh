#!/bin/sh
set -eu
export PATH=/usr/bin:/bin:/usr/sbin:/sbin
cd "$(dirname "$0")/.."
usage='用法：sudo ./install.sh 或 sudo ./uninstall.sh [--purge]'
case "$#:$1:${2:-}" in
  2:*:-h|2:*:--help) echo "$usage"; exit 0 ;;
  1:_install:|1:_uninstall:|2:_uninstall:--purge) ;;
  *) echo "$usage" >&2; exit 1 ;;
esac
if [ "$(id -u)" != 0 ] || [ -z "${SUDO_UID:-}" ] || [ "$SUDO_UID" = 0 ]; then
  echo '请由目标用户通过 sudo 执行' >&2
  exit 1
fi
base='/Library/Application Support/Ramdisk'
installed="$base/ramdisk"
if [ "$1" = _uninstall ] && [ -x "$installed" ] && [ ! -L "$installed" ] &&
   [ ! -L "$base" ] && [ "$(stat -f '%u:%Lp' "$base")" = 0:755 ] &&
   [ "$(stat -f '%u:%Lp' "$installed")" = 0:755 ] && file -b "$installed" | grep -q '^Mach-O'; then
  exec "$installed" "$@"
fi

# 编译使用原用户的工具链及缓存，管理员仅接收构建结果并执行安装。
stage=$(mktemp -d /private/tmp/ramdisk-install.XXXXXXXX)
trap 'if [ -f "$stage/ramdisk" ]; then unlink "$stage/ramdisk"; fi; rmdir "$stage"' EXIT
sudo -n -H -u "#$SUDO_UID" -- /bin/sh scripts/build.sh > "$stage/ramdisk"
chmod 700 "$stage/ramdisk"
"$stage/ramdisk" "$@"
