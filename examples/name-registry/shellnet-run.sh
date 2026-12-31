#!/usr/bin/env bash
# Shellnet run for the name registry: gets test SHELL for a new wallet and a new
# registry address, deploys the wallet and then the registry, drives register,
# duplicate, set_target and release through the wallet with callbacks, and reads
# the callback statuses and the registry's events back from shellnet.
# Modelled on examples/wallet/shellnet-quickstart.sh. It SENDS TO A NETWORK:
# run it only when you mean to, from an SDK checkout with the matching
# avm-contract-build and avm-local-stand on PATH.
#
#   AVM_SHELLNET_WORK=$HOME/registry-run-1 bash examples/name-registry/shellnet-run.sh
#
# AVM_SHELLNET_DRY=1 builds, makes keys and quotes both addresses, then stops
# before anything is sent or read.
set -euo pipefail

example_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
wallet_dir="${example_dir}/../wallet"
sdk_home="${AVM_SDK_HOME:-${HOME}/.local/share/avm-sdk}"
build="${AVM_CONTRACT_BUILD:-avm-contract-build}"
stand="${AVM_LOCAL_STAND:-avm-local-stand}"
profile="${AVM_WASMTIME_PROFILE:-${sdk_home}/current/profiles/wasmtime-release-profile.v1}"
node="${AVM_SHELLNET_NODE:-http://94.156.178.12:8602}"
bm="${AVM_SHELLNET_BM:-}"
reader="${AVM_SHELLNET_READER:-https://shellnet.ackinacki.org}"
# A new directory gives new keys and so new addresses; it keeps every command's JSON.
work="${AVM_SHELLNET_WORK:?set AVM_SHELLNET_WORK to a new directory}"
minter=51f87c509122d9596d67f96e05f84bfdeb506ffa7cd70426a2d9109be3409896
minter="${minter}:${minter}"
mint_amount=10000000
receive_method_id=6078889363790058313 # wallet.receive 0x545c8dab459b5349, decimal as network.md gives it
register_id=0xbda5ed768675c89e   # registry.register
set_target_id=0xa91d5e26c3e95580 # registry.set_target
release_id=0xb4f9f372c44c07d5    # registry.release
wallet_artifacts="${wallet_dir}/target/avm"
registry_artifacts="${example_dir}/target/avm"
read_tool=(python3 -I "${wallet_dir}/shellnet_read.py")
bm_option=()
if [[ -n "$bm" ]]; then
  bm_option=(--bm-endpoint "$bm")
fi

fail() {
  echo "shellnet run failed: $*" >&2
  exit 1
}

le_hex() {
  printf "%0$(($2 * 2))x" "$1" | fold -w2 | tac | tr -d '\n'
}

address_hex() {
  printf '%s' "${1/:/}"
}

name_hex() {
  local hex
  hex="$(printf '%s' "$1" | od -An -tx1 | tr -d ' \n')"
  printf '%s%0*d' "$hex" "$((64 - ${#hex}))" 0
}

consumed() {
  [[ "$(jq -r .outcome.status "$1")" == consumed ]] || fail "${1##*/}: $(jq -c .outcome "$1")"
}

balance() {
  jq -r '.balances["2"] // "0"' "${work}/account.json"
}

# Waits up to $2 seconds until the account $1 matches the jq condition $3.
wait_account() {
  local deadline=$((SECONDS + $2))
  while ((SECONDS < deadline)); do
    "${read_tool[@]}" account "$reader" "$1" >"${work}/account.json"
    if jq -e "$3" "${work}/account.json" >/dev/null; then
      return 0
    fi
    sleep 5
  done
  fail "account $1 does not match $3: $(jq -c . "${work}/account.json")"
}

# Mints $2 SHELL to the address $1; the request keeps 64-bit integers exact.
mint() {
  local args
  args="$(printf '{"destination": "%s", "amount": %s, "fuel_fee_shells": 1, "method_id": %s}' \
    "$1" "$2" "$receive_method_id")"
  "$stand" network-call --endpoint "$node" "${bm_option[@]}" --wasmtime-profile "$profile" \
    --key "${work}/owner.key" --address "$minter" --acab "${wallet_dir}/shellnet-shell-minter.acab" \
    --method shellnet.mint --args-json "$args" --fuel-fee-shells 100000 >"$3"
  consumed "$3"
}

mkdir -p "$work"
chmod 700 "$work"
[[ ! -e "${work}/owner.key" ]] || fail "${work} already holds keys; use a new AVM_SHELLNET_WORK"
for role in owner package-owner; do
  (umask 077 && head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n' >"${work}/${role}.key")
done

"$build" build --manifest-path "${wallet_dir}/Cargo.toml" >/dev/null
"$build" build --manifest-path "${example_dir}/Cargo.toml" >/dev/null

wallet_deploy=(network-deploy --endpoint "$node" --wasmtime-profile "$profile" --key "${work}/owner.key"
  --wasm "${wallet_artifacts}/contract.wasm" --acab "${wallet_artifacts}/contract.acab"
  --descriptor "${wallet_artifacts}/contract.descriptor" --salt-hex 01 --init-json null
  --fuel-fee-shells 100000)
registry_deploy=(network-deploy --endpoint "$node" --wasmtime-profile "$profile" --key "${work}/owner.key"
  --wasm "${registry_artifacts}/contract.wasm" --acab "${registry_artifacts}/contract.acab"
  --descriptor "${registry_artifacts}/contract.descriptor" --salt-hex 01 --init-json null
  --fuel-fee-shells 100000)
publish=(--package-owner-key "${work}/package-owner.key")

# 1. Quote both addresses. Nothing is sent.
"$stand" "${wallet_deploy[@]}" "${publish[@]}" --quote-address >"${work}/quote-wallet.json"
"$stand" "${registry_deploy[@]}" "${publish[@]}" --quote-address >"${work}/quote-registry.json"
wallet="$(jq -r .address "${work}/quote-wallet.json")"
registry="$(jq -r .address "${work}/quote-registry.json")"
echo "wallet   ${wallet}"
echo "registry ${registry}"
if [[ "${AVM_SHELLNET_DRY:-0}" == 1 ]]; then
  echo "dry run: stopped before anything was sent or read; work dir ${work}"
  exit 0
fi

for account in "$wallet" "$registry"; do
  "${read_tool[@]}" account "$reader" "$account" >"${work}/account.json"
  [[ "$(jq -r .state "${work}/account.json")" != active ]] ||
    fail "${account} is already deployed; use a new AVM_SHELLNET_WORK"
done

# 2. Mint test SHELL to both addresses and wait until it shows.
mint "$wallet" "$mint_amount" "${work}/mint-wallet.json"
wait_account "$wallet" 120 ".balances[\"2\"] == \"${mint_amount}\""
mint "$registry" "$mint_amount" "${work}/mint-registry.json"
wait_account "$registry" 120 ".balances[\"2\"] == \"${mint_amount}\""
echo "minted ${mint_amount} SHELL to each"

# 3. Deploy the wallet over its published code (--committed). Set
#    AVM_SHELLNET_PUBLISH=1 when this exact wallet build is not published yet.
if [[ "${AVM_SHELLNET_PUBLISH:-0}" == 1 ]]; then
  wallet_mode=("${publish[@]}")
  wallet_wait=600
else
  wallet_mode=(--committed)
  wallet_wait=120
fi
"$stand" "${wallet_deploy[@]}" "${wallet_mode[@]}" "${bm_option[@]}" >"${work}/deploy-wallet.json" ||
  fail "wallet deploy not confirmed: $(jq -c '.confirmation // .outcome' "${work}/deploy-wallet.json")"
consumed "${work}/deploy-wallet.json"
wait_account "$wallet" "$wallet_wait" '.state == "active"'
echo "wallet deployed; balance $(balance) SHELL"

# 4. Deploy the registry: new code, so publish it. This takes about two minutes
#    (three phases); a publish of code that is already published is refused
#    without charge, which is the signal to rerun with --committed.
"$stand" "${registry_deploy[@]}" "${publish[@]}" "${bm_option[@]}" >"${work}/deploy-registry.json" ||
  fail "registry deploy not confirmed: $(jq -c '.confirmation // .outcome' "${work}/deploy-registry.json")"
consumed "${work}/deploy-registry.json"
wait_account "$registry" 600 '.state == "active"'
[[ "$(jq -r .code_hash "${work}/account.json")" == "$(jq -r .code_hash "${work}/quote-registry.json")" ]] ||
  fail "the registry runs another code hash"
echo "registry deployed; balance $(balance) SHELL"

# 5. One registry call through the wallet with a callback request; waits for the
#    wallet.callback event after the cursor taken before the send and compares
#    its status code with the one expected.
registry_call() {
  local label="$1" method_id="$2" payload="$3" expected="$4" cursor send deadline
  cursor="$("${read_tool[@]}" cursor "$reader" "$wallet" wallet.callback | jq -r '. // empty')"
  send="$(address_hex "$registry")$(le_hex "$method_id" 8)$(le_hex 100000 16)0100${payload}"
  "$stand" network-call --endpoint "$node" "${bm_option[@]}" --wasmtime-profile "$profile" \
    --key "${work}/owner.key" --address "$wallet" --acab "${wallet_artifacts}/contract.acab" \
    --method wallet.send --args-json "\"0x${send}\"" --fuel-fee-shells 100000 >"${work}/${label}.json"
  consumed "${work}/${label}.json"
  deadline=$((SECONDS + 180))
  until "${read_tool[@]}" events "$reader" "$wallet" wallet.callback ${cursor:+"$cursor"} >"${work}/${label}-events.json" &&
    [[ "$(jq length "${work}/${label}-events.json")" -ge 1 ]]; do
    ((SECONDS < deadline)) || fail "${label}: no wallet.callback event"
    sleep 5
  done
  [[ "$(jq length "${work}/${label}-events.json")" == 1 ]] ||
    fail "${label}: more than one new wallet.callback event"
  [[ "$(jq -r '.[0].fields[] | select(.name == "status_code") | .value' "${work}/${label}-events.json")" == "$expected" ]] ||
    fail "${label}: expected callback status ${expected}: $(jq -c '.[0]' "${work}/${label}-events.json")"
  echo "${label}: registry status ${expected}"
}

target="$(address_hex "$wallet")"
registry_call register "$register_id" "$(name_hex tom-registry)${target}" 0
registry_call duplicate "$register_id" "$(name_hex tom-registry)${target}" 1403
registry_call set-target "$set_target_id" "$(name_hex tom-registry)$(address_hex "$registry")" 0
registry_call release "$release_id" "$(name_hex tom-registry)" 0
registry_call released-again "$release_id" "$(name_hex tom-registry)" 1405

# 6. The registry's own events: one registered, one target_set, one released.
"${read_tool[@]}" events "$reader" "$registry" registry.registered >"${work}/registry-registered.json"
"${read_tool[@]}" events "$reader" "$registry" registry.target_set >"${work}/registry-target-set.json"
"${read_tool[@]}" events "$reader" "$registry" registry.released >"${work}/registry-released.json"
[[ "$(jq length "${work}/registry-registered.json")" == 1 ]] || fail "expected one registry.registered event"
[[ "$(jq length "${work}/registry-target-set.json")" == 1 ]] || fail "expected one registry.target_set event"
[[ "$(jq length "${work}/registry-released.json")" == 1 ]] || fail "expected one registry.released event"
echo "shellnet run passed; outputs in ${work}"
echo "registry address for the README: ${registry}"
