#!/usr/bin/env bash
set -euo pipefail
here="$(dirname "$(readlink -f "${BASH_SOURCE[0]}")")"
binary="$here/../bin/avm-local-stand"
exec "$binary" "$@"
