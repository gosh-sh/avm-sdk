#!/usr/bin/env bash
# Long work in slices on the local stand: a contract sends itself a deferred
# message for every slice, and each slice executes in a later block.
#
# Run this script from a matching SDK source checkout or installed source bundle.
# Generated source and state stay under --out; the checkout is unchanged.
# Requires avm-contract-build, avm-local-stand, and jq.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
sdk_home="${AVM_SDK_HOME:-${HOME}/.local/share/avm-sdk}"
build="${AVM_CONTRACT_BUILD:-avm-contract-build}"
stand="${AVM_LOCAL_STAND:-avm-local-stand}"
profile="${AVM_WASMTIME_PROFILE:-${sdk_home}/current/profiles/wasmtime-release-profile.v1}"
work="${AVM_DEFERRED_SLICES_WORK:-}"
avm_version=1.1
# In base units, enough under the fees of AVM 1.1 and of 1.2: 100,000 SHELL for
# the account and 10 SHELL for the FUEL of an external message.
funding=100000000000000
external_fuel=10000000000
while [[ $# -gt 0 ]]; do
  case "$1" in
    --builder|--stand|--profile|--out|--avm-version)
      [[ $# -ge 2 && -n $2 ]] || { echo "missing value for $1" >&2; exit 2; }
      case "$1" in
        --builder) build="$2" ;; --stand) stand="$2" ;;
        --profile) profile="$2" ;; --out) work="$2" ;;
        --avm-version) avm_version="$2" ;;
      esac
      shift 2 ;;
    --help)
      echo "usage: slices.sh [--builder COMMAND] [--stand COMMAND] [--profile FILE] [--out DIRECTORY] [--avm-version 1.1|1.2]"
      exit 0 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done
if [[ -z $work ]]; then work="$(mktemp -d)"; fi
mkdir -p "$work"
[[ ! -e $work/source && ! -e $work/slices.state ]] || { echo "choose a fresh --out directory" >&2; exit 2; }
# Build a writable copy, preserving the installed/source checkout unchanged.
sdk="$(cd "$here/../.." && pwd)"
target="$work/source/examples/contract-deferred-slices"
mkdir -p "$work/source/crates" "$target"
for name in Cargo.toml Cargo.lock rust-toolchain.toml rustfmt.toml LICENSE.md; do
  if [[ -f $sdk/$name ]]; then cp "$sdk/$name" "$work/source/$name"; fi
done
cp -R "$sdk/crates/avm-contract-sdk" "$work/source/crates/avm-contract-sdk"
cp "$here/Cargo.toml" "$here/Cargo.lock" "$here/avm-contract.toml" "$target/"
cp -R "$here/src" "$target/src"
echo "Deferred slices output: $work"
artifacts="$target/target/avm"
state="$work/slices.state"
logical_time=1800000000

fail() {
  echo "slices failed: $*" >&2
  exit 1
}

run() {
  local command="$1"
  shift
  "$stand" "$command" --avm-version "$avm_version" --state "$state" --wasmtime-profile "$profile" "$@"
}

tick() {
  logical_time=$((logical_time + 10))
  timestamps=(--block-time "$logical_time" --created-at "$logical_time"
    --expire-at "$((logical_time + 3600))" --fuel-fee-shells "$1")
}

# A signed external call of the owner. With an expected status other than 0 the
# call must fail with exactly that status.
call() {
  local method="$1" args="$2" status="$3" receipt
  tick "$external_fuel"
  receipt="$work/$method-$logical_time.json"
  if run call --address "$address" --method "$method" --args-json "$args" \
    --identity user --extra-currencies '' "${timestamps[@]}" >"$receipt" 2>"$receipt.err"; then
    [[ $status == 0 ]] || fail "$method succeeded, expected status $status"
  else
    [[ $status != 0 ]] || fail "$method failed: $(cat "$receipt" "$receipt.err")"
    jq -e --argjson status "$status" '.status_code == $status' "$receipt" >/dev/null ||
      fail "$method status $(jq -r .status_code "$receipt"), expected $status"
  fi
}

# The data of the contract: owner key (32 bytes), then total, per_slice, done
# and checksum as little-endian u64, then the mark of a waiting slice.
le64() {
  printf '%016x' "$1" | fold -w2 | tac | tr -d '\n'
}

expect_state() {
  local total="$1" per_slice="$2" done="$3" checksum="$4" waiting="$5" hex
  hex="$(run inspect --account "$address" | jq -r .raw_state)"
  [[ ${hex:64:48} == "$(le64 "$total")$(le64 "$per_slice")$(le64 "$done")" ]] || fail "progress ${hex:64:48}"
  [[ -z $checksum || ${hex:112:16} == "$checksum" ]] || fail "checksum ${hex:112:16}, expected $checksum"
  [[ ${hex:128:2} == "$waiting" ]] || fail "mark ${hex:128:2}, expected $waiting"
  sum="${hex:112:16}"
}

"$build" build --manifest-path "$target/Cargo.toml" >/dev/null
run init >/dev/null
tick "$external_fuel"
deploy=(--wasm "$artifacts/contract.wasm" --acab "$artifacts/contract.acab"
  --descriptor "$artifacts/contract.descriptor" --salt-hex 736c69636573 --init-json null "${timestamps[@]}")
run deploy "${deploy[@]}" >"$work/funding.json" 2>/dev/null || true
[[ "$(jq -r .error "$work/funding.json")" == funding_required ]] || fail "deploy precondition"
address="$(jq -r .address "$work/funding.json")"
run fund-user --address "$address" --shells "$funding" >/dev/null
run deploy "${deploy[@]}" | jq -e '.status == "ok"' >/dev/null || fail "deploy"
expect_state 0 0 0 0000000000000000 00
call slices.resume '{"per_slice": 10}' 1404
echo "deployed; nothing to resume: status 1404"

# 25 rounds in slices of 10. The stand produces blocks only for a command, so
# every call below also gives the waiting slice its block. One slice executes
# per block: a call finds the contract at work until the last one is done.
call slices.start '{"total": 25, "per_slice": 10}' 0
expect_state 25 10 0 0000000000000000 01
call slices.resume '{"per_slice": 10}' 1403
expect_state 25 10 10 "" 01
call slices.resume '{"per_slice": 10}' 1403
expect_state 25 10 20 "" 01
call slices.resume '{"per_slice": 10}' 1404
expect_state 25 10 25 "" 00
in_slices="$sum"
echo "25 rounds in three slices, each in a later block; status 1403 while a slice waits"

call slices.start '{"total": 25, "per_slice": 25}' 0
call slices.resume '{"per_slice": 25}' 1404
expect_state 25 25 25 "$in_slices" 00
echo "the same work in one slice: the same checksum $in_slices"

# A slice that needs more than the FUEL of one call stores nothing and sends no
# next slice. Its callback clears the mark, and the owner goes on in smaller ones.
call slices.start '{"total": 400000000, "per_slice": 400000000}' 0
expect_state 400000000 400000000 0 0000000000000000 01
call slices.start '{"total": 0, "per_slice": 0}' 1402
expect_state 400000000 400000000 0 0000000000000000 00
call slices.resume '{"per_slice": 10}' 0
call slices.resume '{"per_slice": 10}' 1403
expect_state 400000000 10 10 "" 01
run replay | jq -e '.status == "ok"' >/dev/null || fail "replay"
echo "PASS: deferred slices in later blocks, one checksum for every slicing, recovery from a slice out of FUEL, replay"
