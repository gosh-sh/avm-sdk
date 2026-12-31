#!/usr/bin/env sh
# Full local verification. Needs `pip install blake3` for the ABI checks.
set -eu
# SDK067 qualification dispatch; historical gate below is for its original SDK.
_sdk067_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
if [[ -f "$_sdk067_root/MIGRATION-SDK067.md" ]]; then
  exec bash "$_sdk067_root/scripts/check-sdk067.sh" "$@"
fi
cd "$(dirname "$0")/.."
python3 scripts/gen_abi.py --selftest
python3 scripts/gen_abi.py --check
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy --target wasm32-unknown-unknown -p avm-multisig-treasury -p avm-treasury-payee -- -D warnings
cargo test --workspace
