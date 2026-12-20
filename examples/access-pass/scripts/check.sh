#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
sdk="$(realpath "${1:?Pass the checksum-verified AVM SDK bundle root}")"
out="${2:?Pass a path for the normalized local evidence JSON}"
test "$(uname -m)" = x86_64
mkdir -p "$(dirname "$out")"
cargo fmt --all -- --check
"$sdk/bin/avm-contract-build" build --manifest-path Cargo.toml
baseline="$(sha256sum target/avm/contract.wasm)"
"$sdk/bin/avm-contract-build" build --manifest-path Cargo.toml
[[ "$baseline" = "$(sha256sum target/avm/contract.wasm)" ]]
export AVM_CONTRACT_BINDINGS="$PWD/target/avm/bindings.rs"
cargo clippy --locked --offline --all-targets -- -D warnings -A clippy::chunks_exact_to_as_chunks
cargo test --locked --offline
"$sdk/bin/avm-contract-build" build --manifest-path ../wallet/Cargo.toml
python3 -B scripts/local-stand.py --sdk "$sdk" --out "$out"
