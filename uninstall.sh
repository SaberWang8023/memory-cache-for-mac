#!/bin/sh
set -eu
exec /bin/sh "$(dirname "$0")/scripts/setup.sh" _uninstall "$@"
