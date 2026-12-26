# 只在入口脚本的临时副本内使用，保留真实的参数分派和版本检测。
[ -f "$RAMDISK_TEST_ROOT/isolated-test" ] && [ "$(id -u)" != 0 ] || exit 99
id() { [ "$1" = -u ] && echo 0; }
sudo() {
  [ "$1" = -n ] && [ "$2" = -H ] && [ "$3" = -u ] && [ "$4" = "#$SUDO_UID" ] && [ "$5" = -- ] || exit 99
  shift 5
  test_admin=no "$@"
}
