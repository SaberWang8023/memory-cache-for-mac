#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
export PATH="$HOME/.local/share/mise/shims:/opt/homebrew/bin:/usr/local/go/bin:/usr/local/bin:$PATH"
if ! command -v go >/dev/null; then
  echo '未找到 Go，请安装 Go 1.26 或更新版本，或使用 sudo ./install.sh shell。' >&2
  exit 1
fi
build=$(mktemp -d)
trap 'if [ -f "$build/ramdisk" ]; then unlink "$build/ramdisk"; fi; rmdir "$build"' EXIT
CGO_ENABLED=0 go build -trimpath -o "$build/ramdisk" ./src/go
cat "$build/ramdisk"
