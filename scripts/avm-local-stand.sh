#!/usr/bin/env bash
# The installed avm-local-stand command. It runs the bundled binary. A network
# command with --bm-endpoint runs through scripts/block_manager.py, which adds
# Block Manager attribution and the deploy confirmation.
set -euo pipefail
here="$(dirname "$(readlink -f "${BASH_SOURCE[0]}")")"
binary="$here/../bin/avm-local-stand"
for argument in "$@"; do
  if [[ "$argument" == --bm-endpoint ]]; then
    exec python3 -I "$here/block_manager.py" "$binary" "$@"
  fi
done
exec "$binary" "$@"
