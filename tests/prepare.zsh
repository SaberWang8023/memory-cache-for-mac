# 保留真实的安装和卸载入口，只在独立副本中替换系统路径、权限和命令。
repo="$sandbox/repo"
mkdir -p "$repo/src/shell" "$repo/scripts" "$repo/config" "$home" "$sandbox/Volumes"
cp install.sh uninstall.sh "$repo/"
cp config/config.example.json "$repo/config/"
cp src/shell/* "$repo/src/shell/"
cp tests/mock.zsh "$sandbox/mock.zsh"
export RAMDISK_TEST_ROOT="$sandbox" SUDO_USER=$(id -un) SUDO_UID=$EUID

sed "s|^root=''|root='$sandbox'|;s/details\\[uid\\] == 0/details[uid] == EUID/" src/shell/common.zsh > "$repo/src/shell/common.zsh"
cat tests/mock.zsh >> "$repo/src/shell/common.zsh"
grep -Fq "root='$sandbox'" "$repo/src/shell/common.zsh"

sed -e '/^export PATH=/r tests/setup-mock.sh' \
    -e "s|^base=.*|base='$base'|" -e "s|0:755|$EUID:755|g" \
    -e "s|/private/tmp/ramdisk-install|$sandbox/ramdisk-install|" \
    scripts/setup.sh > "$repo/scripts/setup.sh"
grep -Fq "base='$base'" "$repo/scripts/setup.sh"
grep -Fq 'isolated-test' "$repo/scripts/setup.sh"

# 只有测试构建包含模拟系统命令的入口，Shell 测试不会调用 Go。
if [[ $suite != shell ]]; then
  CGO_ENABLED=0 go test -c -o "$sandbox/ramdisk-test" ./src/go
fi
cat > "$repo/scripts/build.sh" <<'SH'
set -eu
echo 'go' >> "$RAMDISK_TEST_ROOT/builds"
[ ! -e "$RAMDISK_TEST_ROOT/build-failure" ] || exit 1
cat "$RAMDISK_TEST_ROOT/ramdisk-test"
SH
