#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
case "${1:-all}" in
  all)
    for suite in shell go switch; do
      /bin/zsh -f tests/run.zsh "$suite"
    done ;;
  shell|go|switch) exec /bin/zsh -f tests/run.zsh "$1" ;;
  *) echo '用法：./tests/run.sh [shell|go|switch|all]' >&2; exit 1 ;;
esac
