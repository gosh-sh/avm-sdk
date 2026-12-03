#!/usr/bin/env bash
# Shellnet run for the allowance token: gets test SHELL for two new wallets (an
# owner and a spender) and a new token address, deploys the wallets and then the
# token, drives transfer, approve, transfer_from, a stale approve, an over-limit
# pull and a revoke through the wallets with callbacks, and reads the callback
# statuses and the token's events back from shellnet.
# Modelled on examples/wallet/shellnet-quickstart.sh. It SENDS TO A NETWORK:
# run it only when you mean to, from an SDK checkout with the matching
# avm-contract-build and avm-local-stand on PATH.
#
#   AVM_SHELLNET_WORK=$HOME/allowance-run-1 bash examples/token-allowances/shellnet-run.sh
#
# AVM_SHELLNET_DRY=1 builds, makes keys and quotes the three addresses, then
# stops before anything is sent or read.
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
transfer_id=0x2f7d5d4339128148      # token.transfer
approve_id=0xa98475b8de7feab0       # token.approve
transfer_from_id=0xb142549561b2e223 # token.transfer_from
wallet_artifacts="${wallet_dir}/target/avm"
token_artifacts="${example_dir}/target/avm"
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

# One key signs for both wallets; the salt gives each its own address.
wallet_deploy() {
  printf '%s\n' network-deploy --endpoint "$node" --wasmtime-profile "$profile" --key "${work}/owner.key" \
    --wasm "${wallet_artifacts}/contract.wasm" --acab "${wallet_artifacts}/contract.acab" \
    --descriptor "${wallet_artifacts}/contract.descriptor" --salt-hex "$1" --init-json null \
    --fuel-fee-shells 100000
}
publish=(--package-owner-key "${work}/package-owner.key")

# 1. Quote the two wallet addresses, then the token whose init data is the owner wallet.
mapfile -t owner_deploy < <(wallet_deploy 01)
mapfile -t spender_deploy < <(wallet_deploy 02)
"$stand" "${owner_deploy[@]}" "${publish[@]}" --quote-address >"${work}/quote-owner.json"
"$stand" "${spender_deploy[@]}" "${publish[@]}" --quote-address >"${work}/quote-spender.json"
owner="$(jq -r .address "${work}/quote-owner.json")"
spender="$(jq -r .address "${work}/quote-spender.json")"
token_deploy=(network-deploy --endpoint "$node" --wasmtime-profile "$profile" --key "${work}/owner.key"
  --wasm "${token_artifacts}/contract.wasm" --acab "${token_artifacts}/contract.acab"
  --descriptor "${token_artifacts}/contract.descriptor" --salt-hex 01
  --init-json "\"0x$(address_hex "$owner")\"" --fuel-fee-shells 100000)
"$stand" "${token_deploy[@]}" "${publish[@]}" --quote-address >"${work}/quote-token.json"
token="$(jq -r .address "${work}/quote-token.json")"
echo "owner wallet   ${owner}"
echo "spender wallet ${spender}"
echo "token          ${token}"
if [[ "${AVM_SHELLNET_DRY:-0}" == 1 ]]; then
  echo "dry run: stopped before anything was sent or read; work dir ${work}"
  exit 0
fi

for account in "$owner" "$spender" "$token"; do
  "${read_tool[@]}" account "$reader" "$account" >"${work}/account.json"
  [[ "$(jq -r .state "${work}/account.json")" != active ]] ||
    fail "${account} is already deployed; use a new AVM_SHELLNET_WORK"
done

# 2. Mint test SHELL to all three addresses and wait until it shows.
for account in owner spender token; do
  address="${!account}"
  mint "$address" "$mint_amount" "${work}/mint-${account}.json"
  wait_account "$address" 120 ".balances[\"2\"] == \"${mint_amount}\""
done
echo "minted ${mint_amount} SHELL to each"

# 3. Deploy both wallets over their published code (--committed). Set
#    AVM_SHELLNET_PUBLISH=1 when this exact wallet build is not published yet.
if [[ "${AVM_SHELLNET_PUBLISH:-0}" == 1 ]]; then
  wallet_mode=("${publish[@]}")
  wallet_wait=600
else
  wallet_mode=(--committed)
  wallet_wait=120
fi
"$stand" "${owner_deploy[@]}" "${wallet_mode[@]}" "${bm_option[@]}" >"${work}/deploy-owner.json" ||
  fail "owner wallet deploy not confirmed: $(jq -c '.confirmation // .outcome' "${work}/deploy-owner.json")"
consumed "${work}/deploy-owner.json"
wait_account "$owner" "$wallet_wait" '.state == "active"'
"$stand" "${spender_deploy[@]}" "${wallet_mode[@]}" "${bm_option[@]}" >"${work}/deploy-spender.json" ||
  fail "spender wallet deploy not confirmed: $(jq -c '.confirmation // .outcome' "${work}/deploy-spender.json")"
consumed "${work}/deploy-spender.json"
wait_account "$spender" "$wallet_wait" '.state == "active"'
echo "wallets deployed"

# 4. Deploy the token: new code, so publish it (about two minutes). Its init data
#    credits the whole supply to the owner wallet.
"$stand" "${token_deploy[@]}" "${publish[@]}" "${bm_option[@]}" >"${work}/deploy-token.json" ||
  fail "token deploy not confirmed: $(jq -c '.confirmation // .outcome' "${work}/deploy-token.json")"
consumed "${work}/deploy-token.json"
wait_account "$token" 600 '.state == "active"'
[[ "$(jq -r .code_hash "${work}/account.json")" == "$(jq -r .code_hash "${work}/quote-token.json")" ]] ||
  fail "the token runs another code hash"
echo "token deployed; balance $(balance) SHELL"

# 5. One token call through the wallet $1 (owner or spender) with a callback
#    request; waits for that wallet's wallet.callback event after the cursor
#    taken before the send and compares its status code with the one expected.
token_call() {
  local label="$1" who="$2" method_id="$3" payload="$4" expected="$5" wallet cursor send deadline
  wallet="${!who}"
  cursor="$("${read_tool[@]}" cursor "$reader" "$wallet" wallet.callback | jq -r '. // empty')"
  send="$(address_hex "$token")$(le_hex "$method_id" 8)$(le_hex 100000 16)0100${payload}"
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
  echo "${label}: token status ${expected}"
}

owner_hex="$(address_hex "$owner")"
spender_hex="$(address_hex "$spender")"
token_call transfer owner "$transfer_id" "${spender_hex}$(le_hex 1000 8)" 0
token_call approve owner "$approve_id" "${spender_hex}$(le_hex 0 8)$(le_hex 500 8)" 0
token_call stale-approve owner "$approve_id" "${spender_hex}$(le_hex 0 8)$(le_hex 900 8)" 1510
token_call pull spender "$transfer_from_id" "${owner_hex}${spender_hex}$(le_hex 200 8)" 0
token_call over-limit spender "$transfer_from_id" "${owner_hex}${spender_hex}$(le_hex 301 8)" 1505
token_call revoke owner "$approve_id" "${spender_hex}$(le_hex 300 8)$(le_hex 0 8)" 0
token_call revoked-pull spender "$transfer_from_id" "${owner_hex}${spender_hex}$(le_hex 1 8)" 1505

# 6. The token's own events: transferred = mint + transfer + pull; approved = approve + pull remainder + revoke.
"${read_tool[@]}" events "$reader" "$token" token.transferred >"${work}/token-transferred.json"
"${read_tool[@]}" events "$reader" "$token" token.approved >"${work}/token-approved.json"
[[ "$(jq length "${work}/token-transferred.json")" == 3 ]] || fail "expected three token.transferred events"
[[ "$(jq length "${work}/token-approved.json")" == 3 ]] || fail "expected three token.approved events"
echo "shellnet run passed; outputs in ${work}"
echo "token address for the README: ${token}"
