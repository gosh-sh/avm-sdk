#!/usr/bin/env bash
# Current local qualification; never deploys, funds a wallet or contacts Shellnet.
set -euo pipefail
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
sdk="${1:-${AVM_SDK:-$root/.tooling/sdk/avm-sdk-linux-x86_64}}"
sdk="$(cd "$sdk" && pwd -P)"
export PATH="$HOME/.cargo/bin:$PATH"
export RUSTUP_TOOLCHAIN=1.99.1
cd "$root"
mkdir -p evidence/sdk067
python3 scripts/sdk067_check.py "$sdk"
cargo test --workspace --locked --offline 2>&1 | tee evidence/sdk067/native.log
"$sdk/bin/avm-contract-build" build --manifest-path "$root/contracts/treasury/Cargo.toml" 2>&1 | tee evidence/sdk067/build-treasury.log
"$sdk/bin/avm-contract-build" build --manifest-path "$root/contracts/payee/Cargo.toml" 2>&1 | tee evidence/sdk067/build-payee.log
python3 scripts/e2e.py --sdk "$sdk" --output evidence/sdk067/guest.json
printf '%s\n' 'PASS: pinned SDK067 native, deployment build and actual WASM qualification; not Shellnet settlement'
