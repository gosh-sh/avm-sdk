#!/usr/bin/env bash
# Qualify the actual current branch; the old adapted-consumer runner is preserved separately.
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
for contract in lending payee; do
  "$sdk/bin/avm-contract-build" build --manifest-path "$root/contracts/$contract/Cargo.toml" 2>&1 | tee "evidence/sdk067/build-$contract.log"
done
"$sdk/bin/avm-contract-build" build --manifest-path "$sdk/examples/wallet/Cargo.toml" 2>&1 | tee evidence/sdk067/build-sdk-wallet.log
for case in borrower full-registry admin reserves-admin-missing reserves-admin-existing; do
  extra=()
  case "$case" in
    full-registry) extra=(--full-registry) ;;
    admin) extra=(--admin) ;;
    reserves-admin-missing) extra=(--reserve-capacity missing) ;;
    reserves-admin-existing) extra=(--reserve-capacity existing) ;;
  esac
  python3 scripts/e2e-sdk067.py --sdk "$sdk" --market "$root" --wallet "$sdk/examples/wallet" --output "evidence/sdk067/$case.json" "${extra[@]}"
done
printf '%s\n' 'PASS: actual Lending sources, five SDK067 WASM scenarios; not Shellnet settlement'
