#!/usr/bin/env bash
# Download a pinned official archive as data, verify before using any executable.
set -euo pipefail
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cache="$root/.tooling/sdk"
mkdir -p "$cache"
archive="$cache/avm-sdk-linux-x86_64.tar.gz"
if [[ ! -f "$archive" ]]; then
  curl --fail --location --proto '=https' --tlsv1.2 'https://github.com/gosh-sh/avm-sdk/releases/download/avm-dev-9771f1638e96-sdk-6adc85f1ff37/avm-sdk-linux-x86_64.tar.gz' --output "$archive.partial"
  mv -- "$archive.partial" "$archive"
fi
printf '%s  %s\n' '3b48dba2e9be22ec2072dc75a26b289724e6facf2f11ea7513e9e89ec23372eb' "$archive" | sha256sum --check -
if [[ "${AVM_VERIFY_ARCHIVE_ONLY:-0}" == 1 ]]; then exit 0; fi
if [[ ! -d "$cache/avm-sdk-linux-x86_64" ]]; then tar --no-same-owner -xzf "$archive" -C "$cache"; fi
python3 "$root/scripts/sdk067_check.py" "$cache/avm-sdk-linux-x86_64"
