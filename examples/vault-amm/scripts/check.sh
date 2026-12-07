#!/usr/bin/env sh
# Full local verification. Needs `pip install blake3` for the id checks.
set -eu
# SDK067 qualification dispatch; historical gate below is for its original SDK.
_sdk067_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
if [[ -f "$_sdk067_root/MIGRATION-SDK067.md" ]]; then
  exec bash "$_sdk067_root/scripts/check-sdk067.sh" "$@"
fi
cd "$(dirname "$0")/.."
python3 scripts/gen_ids.py --selftest
python3 scripts/gen_ids.py --check
python3 scripts/gen_vectors.py --check
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy --target wasm32-unknown-unknown -p avm-vault-amm -p avm-vault-receiver -- -D warnings
cargo test --workspace
