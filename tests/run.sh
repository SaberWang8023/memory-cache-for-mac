#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
exec /bin/zsh -f tests/run.zsh
