#!/usr/bin/env bash
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
sdk_home="${AVM_SDK_HOME:-${HOME}/.local/share/avm-sdk}"
build="${AVM_CONTRACT_BUILD:-avm-contract-build}"
stand="${AVM_LOCAL_STAND:-avm-local-stand}"
profile="${AVM_WASMTIME_PROFILE:-${sdk_home}/current/profiles/wasmtime-release-profile.v1}"
work="${AVM_CLOSE_WORK:-}"
while [[ $# -gt 0 ]]; do
  case "$1" in
    --builder|--stand|--profile|--out)
      [[ $# -ge 2 && -n $2 ]] || { echo "missing value for $1" >&2; exit 2; }
      case "$1" in
        --builder) build="$2" ;; --stand) stand="$2" ;;
        --profile) profile="$2" ;; --out) work="$2" ;;
      esac
      shift 2 ;;
    --help)
      echo "usage: close.sh [--builder COMMAND] [--stand COMMAND] [--profile FILE] [--out DIRECTORY]"
      exit 0 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done
if [[ -z $work ]]; then work="$(mktemp -d)"; fi
mkdir -p "$work"
[[ ! -e $work/source && ! -e $work/close.state ]] || { echo "choose a fresh --out directory" >&2; exit 2; }
# Build a writable copy, preserving the installed/source checkout unchanged.
sdk="$(cd "$here/../.." && pwd)"
target="$work/source/examples/contract-close"
mkdir -p "$work/source/crates" "$target"
for name in Cargo.toml Cargo.lock rust-toolchain.toml rustfmt.toml LICENSE.md; do
  if [[ -f $sdk/$name ]]; then cp "$sdk/$name" "$work/source/$name"; fi
done
cp -R "$sdk/crates/avm-contract-sdk" "$work/source/crates/avm-contract-sdk"
cp "$here/Cargo.toml" "$here/Cargo.lock" "$here/avm-contract.toml" "$target/"
cp -R "$here/src" "$target/src"
echo "Vault output: $work"
artifacts="$target/target/avm"
state="$work/close.state"
run() {
  local command="$1"
  shift
  "$stand" "$command" --avm-version 1.2 --state "$state" --wasmtime-profile "$profile" "$@"
}

"$build" build --manifest-path "$target/Cargo.toml" >/dev/null
run init >/dev/null
code=(--wasm "$artifacts/contract.wasm" --acab "$artifacts/contract.acab"
  --descriptor "$artifacts/contract.descriptor")
for salt in 01 02; do
  timestamps=(--block-time 18000000$salt --created-at 18000000$salt --expire-at 1800003600 --fuel-fee-shells 10000000000000)
  deploy=("${code[@]}" --salt-hex "$salt" --init-json null "${timestamps[@]}")
  run deploy "${deploy[@]}" --quote-address >"$work/quote.json"
  address=$(jq -er .address "$work/quote.json")
  run fund-user --address "$address" --shells 100000000000000 >/dev/null
  run deploy "${deploy[@]}" >"$work/deploy.json"
  jq -e '.status == "ok"' "$work/deploy.json" >/dev/null
  if [[ $salt == 01 ]]; then
    beneficiary=$address
    code=(--package-id "$(jq -er .package_id "$work/quote.json")"
      --selected-code-id "$(jq -er .selected_code_id "$work/quote.json")")
  fi
done

close() {
  run call --address "$address" --method vault.close --args-json "\"0x${1/:/}\"" \
    --identity user --extra-currencies '' --block-time "$2" --created-at "$2" \
    --expire-at 1800003610 --fuel-fee-shells 10000000000000
}

if close "$address" 1800000009 >"$work/refused.json" 2>/dev/null; then
  echo "the vault accepted itself as beneficiary" >&2
  exit 1
fi
jq -e '.status_code == 1003' "$work/refused.json"
run inspect --account "$address" | jq -e '.status == "ok"'
before=$(run inspect --account "$beneficiary" | jq -er '.balances["2"]')
close "$beneficiary" 1800000010 >"$work/call.json"
jq -e '.status == "ok" and .raw_state == ""' "$work/call.json"
run inspect | jq -e --arg src "$address" 'all(.accounts[]; .address != $src)'
run inspect --account "$beneficiary" | jq -e --arg before "$before" '.balances["2"] | tonumber > ($before | tonumber)'
run replay | jq -e '.status == "ok"'
