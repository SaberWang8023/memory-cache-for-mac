#!/bin/sh
set -eu
PATH=/usr/bin:/bin:/usr/sbin:/sbin
export PATH
exec /bin/zsh -f "$(dirname "$0")/src/setup.zsh" uninstall "$@"
