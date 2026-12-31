#!/usr/bin/env bash
# Builds the token-allowances and wallet examples, deploys them on a fresh local
# stand, and drives every token call through holder wallets: transfer, approve
# (compare-and-set), transfer_from, revoke, slot reuse, both capacities, the
# external-call rules, the events and the journal replay.
set -euo pipefail

example_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
wallet_dir="${example_dir}/../wallet"
sdk_home="${AVM_SDK_HOME:-${HOME}/.local/share/avm-sdk}"
build="${AVM_CONTRACT_BUILD:-avm-contract-build}"
stand="${AVM_LOCAL_STAND:-avm-local-stand}"
profile="${AVM_WASMTIME_PROFILE:-${sdk_home}/current/profiles/wasmtime-release-profile.v1}"
work="${AVM_ALLOWANCE_WORK:-$(mktemp -d)}"
mkdir -p "$work"
if [[ -z ${AVM_ALLOWANCE_WORK:-} ]]; then
  trap 'python3 -c "import shutil,sys; shutil.rmtree(sys.argv[1])" "$work"' EXIT
fi
state="${work}/token.state"
artifacts="${example_dir}/target/avm"
wallet_artifacts="${wallet_dir}/target/avm"
dapp_id="1111111111111111111111111111111111111111111111111111111111111111"
status_field_hex="7374617475735f636f6465" # "status_code", a field of wallet.callback only
transfer_id=0x2f7d5d4339128148      # token.transfer
approve_id=0xa98475b8de7feab0       # token.approve
transfer_from_id=0xb142549561b2e223 # token.transfer_from
holders_hex_chars=1152    # 8 slots x 72 bytes
allowances_hex_chars=2176 # 8 slots x 136 bytes
supply=1000000

fail() {
  echo "token-allowances stand e2e failed: $*" >&2
  exit 1
}

run() {
  "$stand" "$1" --state "$state" --wasmtime-profile "$profile" "${@:2}"
}

# Little-endian hex of an unsigned integer with the given byte width.
le_hex() {
  printf "%0$(($2 * 2))x" "$1" | fold -w2 | tac | tr -d '\n'
}

# A stand address "dapp:account" as 128 hex digits.
address_hex() {
  printf '%s' "${1/:/}"
}

# A made-up nonzero address as 128 hex digits.
other() {
  printf '%0128x' "$1"
}

# Pads a hex string with zeros to the given number of digits.
pad() {
  local text="$1"
  if [[ ${#text} -lt $2 ]]; then
    text+="$(printf '%0*d' "$(($2 - ${#text}))" 0)"
  fi
  printf '%s' "$text"
}

holder() {
  printf '%s%s' "$1" "$(le_hex "$2" 8)"
}

allowance() {
  printf '%s%s%s' "$1" "$2" "$(le_hex "$3" 8)"
}

# The token state read from the token account itself: counts, then the holders
# and the allowances in creation order, zero padded.
expect_state() {
  local name="$1" holder_count="$2" allowance_count="$3" holders="$4" allowances="$5"
  local expected
  expected="$(le_hex "$supply" 8)$(le_hex "$holder_count" 4)$(le_hex "$allowance_count" 4)"
  expected+="$(pad "$holders" "$holders_hex_chars")$(pad "$allowances" "$allowances_hex_chars")"
  run inspect --account "$address" >"${work}/${name}-state.json"
  [[ "$(jq -r .raw_state "${work}/${name}-state.json")" == "$expected" ]] ||
    fail "unexpected state after ${name}"
}

# The token's exact status for the delivery, from the one wallet.callback
# event of the call: 13 bytes after the field name, trailing zeros not stored.
expect_status() {
  local events value
  events="$(jq -r --arg field "$status_field_hex" '[.events[] | select(contains($field))] | .[]' "${work}/$1.json")"
  [[ -n "$events" && "$events" != *$'\n'* ]] || fail "expected one wallet.callback event in $1"
  value="${events#*"$status_field_hex"}"
  value="${value:26:16}0000000000000000"
  [[ "${value:0:16}" == "$(le_hex "$2" 8)" ]] || fail "expected token status $2 in $1"
}

# Every external call goes to the signer's own wallet; the wallet sends the
# token method as an internal message with a callback request.
call_token() {
  local name="$1" identity="$2" method_id="$3" payload="$4" time="$5"
  local wallet="${wallets[$identity]}"
  local send="$(address_hex "$address")$(le_hex "$method_id" 8)$(le_hex 10000 16)0100${payload}"
  run call --address "$wallet" --method wallet.send --args-json "\"0x${send}\"" \
    --identity "$identity" --extra-currencies '' \
    --block-time "$time" --created-at "$time" --expire-at "$((time + 3600))" \
    --fuel-fee-shells 10000 >"${work}/${name}.json"
  [[ "$(jq -r .status "${work}/${name}.json")" == ok ]] || fail "wallet send ${name}"
}

# A rejected external returns the named admission error and changes nothing.
expect_rejected() {
  local name="$1" error="$2"
  shift 2
  if run call "$@" >"${work}/${name}.json"; then
    fail "${name} was accepted"
  fi
  jq -e --arg error "$error" '.status == "error" and (tostring | contains($error))' \
    "${work}/${name}.json" >/dev/null || fail "expected ${error} in ${name}"
}

# Events of one token event name, by its NUL-terminated name in hex.
event_count() {
  local hex
  hex="$(printf '%s\0' "$1" | od -An -tx1 | tr -d ' \n')"
  jq -r --arg name "$hex" '[.events[] | select(contains($name))] | length' "${work}/events.json"
}

"$build" build --manifest-path "${wallet_dir}/Cargo.toml" >/dev/null
# AVM_ALLOWANCE_BUILD_FLAGS is for measurement runs only, e.g. --for-testing.
# shellcheck disable=SC2086
"$build" build ${AVM_ALLOWANCE_BUILD_FLAGS:-} --manifest-path "${example_dir}/Cargo.toml" >/dev/null

run init --dapp-id "$dapp_id" >"${work}/init.json"

# Deploys new code from artifacts, or committed code given as
# "--package-id <id> --selected-code-id <id>".
deploy() {
  local code="$1" salt="$2" owner="$3" init="$4" source
  if [[ -d "$code" ]]; then
    source=(--wasm "${code}/contract.wasm" --acab "${code}/contract.acab" --descriptor "${code}/contract.descriptor")
  else
    read -r -a source <<<"$code"
  fi
  local options=(
    deploy
    "${source[@]}"
    --salt-hex "$salt" --owner-id "$owner"
    --init-json "$init"
    --block-time 1800000000 --created-at 1800000000 --expire-at 1800003600
    --fuel-fee-shells 10000
  )
  run "${options[@]}" --quote-address >"${work}/quote-${salt}.json"
  [[ "$(jq -r .quoted "${work}/quote-${salt}.json")" == true ]] || fail "deploy quote ${salt}"
  deployed="$(jq -r .address "${work}/quote-${salt}.json")"
  run fund-user --address "$deployed" --shells 10000000 >/dev/null
  run "${options[@]}" >"${work}/deploy-${salt}.json"
  [[ "$(jq -r .status "${work}/deploy-${salt}.json")" == ok ]] || fail "deploy ${salt}"
}

# One keyed wallet per identity; later wallets reuse the committed code.
declare -A wallets
wallet_code="$wallet_artifacts"
for identity in developer user package-owner; do
  key="$(jq -r ".identities[\"${identity/-/_}\"]" "${work}/init.json")"
  deploy "$wallet_code" "$(printf 'wallet-%s' "$identity" | od -An -tx1 | tr -d ' \n')" "$key" null
  wallets[$identity]="$deployed"
  if [[ $identity == developer ]]; then
    run inspect >"${work}/wallet-code.json"
    wallet_code="--package-id $(jq -r '.registry_entries[] | select(.key | startswith("01")) | .key[2:]' "${work}/wallet-code.json")"
    wallet_code+=" --selected-code-id $(jq -r '.prepared_selection_ids[0]' "${work}/wallet-code.json")"
  fi
done
dev="$(address_hex "${wallets[developer]}")"
user="$(address_hex "${wallets[user]}")"
shop="$(address_hex "${wallets[package-owner]}")"

# The token has no owner key; init credits the supply to the developer wallet.
deploy "$artifacts" 616c6c6f77616e63652d746f6b656e \
  "$(jq -r .identities.developer "${work}/init.json")" "\"0x${dev}\""
address="$deployed"
expect_state minted 1 0 "$(holder "$dev" 1000000)" ""

# 1. Plain transfer, and an overdraft that is rejected.
call_token transfer developer "$transfer_id" "${user}$(le_hex 250000 8)" 1800000010
expect_status transfer 0
expect_state transfer 2 0 "$(holder "$dev" 750000)$(holder "$user" 250000)" ""
call_token overdraft user "$transfer_id" "${dev}$(le_hex 250001 8)" 1800000020
expect_status overdraft 1503
call_token zero-amount user "$transfer_id" "${dev}$(le_hex 0 8)" 1800000021
expect_status zero-amount 1501
expect_state overdraft 2 0 "$(holder "$dev" 750000)$(holder "$user" 250000)" ""

# 2. The developer lets the shop spend up to 100000. Compare-and-set: a stale
#    expectation is rejected, and so is an owner approving itself.
call_token approve developer "$approve_id" "${shop}$(le_hex 0 8)$(le_hex 100000 8)" 1800000030
expect_status approve 0
expect_state approve 2 1 "$(holder "$dev" 750000)$(holder "$user" 250000)" "$(allowance "$dev" "$shop" 100000)"
call_token stale-approve developer "$approve_id" "${shop}$(le_hex 0 8)$(le_hex 5 8)" 1800000040
expect_status stale-approve 1510
call_token self-approve developer "$approve_id" "${dev}$(le_hex 0 8)$(le_hex 5 8)" 1800000041
expect_status self-approve 1501
call_token short-approve developer "$approve_id" "${shop}$(le_hex 0 8)" 1800000042
expect_status short-approve 1501

# 3. The shop pulls tokens. A wallet without an allowance cannot.
call_token no-allowance user "$transfer_from_id" "${dev}${user}$(le_hex 1 8)" 1800000050
expect_status no-allowance 1505
call_token pull package-owner "$transfer_from_id" "${dev}${shop}$(le_hex 30000 8)" 1800000060
expect_status pull 0
expect_state pull 3 1 "$(holder "$dev" 720000)$(holder "$user" 250000)$(holder "$shop" 30000)" "$(allowance "$dev" "$shop" 70000)"
call_token over-allowance package-owner "$transfer_from_id" "${dev}${shop}$(le_hex 70001 8)" 1800000070
expect_status over-allowance 1505
expect_state over-allowance 3 1 "$(holder "$dev" 720000)$(holder "$user" 250000)$(holder "$shop" 30000)" "$(allowance "$dev" "$shop" 70000)"

# 4. An allowance larger than the balance is allowed, but spends only the balance.
call_token big-approve user "$approve_id" "${shop}$(le_hex 0 8)$(le_hex 10000000 8)" 1800000080
expect_status big-approve 0
call_token over-balance package-owner "$transfer_from_id" "${user}${shop}$(le_hex 250001 8)" 1800000090
expect_status over-balance 1503
expect_state over-balance 3 2 "$(holder "$dev" 720000)$(holder "$user" 250000)$(holder "$shop" 30000)" \
  "$(allowance "$dev" "$shop" 70000)$(allowance "$user" "$shop" 10000000)"

# 5. Revoke removes the allowance; the shop can no longer pull from the user.
call_token revoke user "$approve_id" "${shop}$(le_hex 10000000 8)$(le_hex 0 8)" 1800000100
expect_status revoke 0
call_token revoked-pull package-owner "$transfer_from_id" "${user}${shop}$(le_hex 1 8)" 1800000110
expect_status revoked-pull 1505
expect_state revoke 3 1 "$(holder "$dev" 720000)$(holder "$user" 250000)$(holder "$shop" 30000)" "$(allowance "$dev" "$shop" 70000)"

# 6. Spending the allowance down to zero removes it.
call_token exhaust package-owner "$transfer_from_id" "${dev}${user}$(le_hex 70000 8)" 1800000120
expect_status exhaust 0
expect_state exhaust 3 0 "$(holder "$dev" 650000)$(holder "$user" 320000)$(holder "$shop" 30000)" ""

# 7. A holder that gives away everything frees its slot.
call_token empty-shop package-owner "$transfer_id" "${user}$(le_hex 30000 8)" 1800000130
expect_status empty-shop 0
expect_state empty-shop 2 0 "$(holder "$dev" 650000)$(holder "$user" 350000)" ""

# 8. Six more holders fill the eight holder slots; the seventh new one is rejected.
remaining=650000
added=""
for index in 1 2 3 4 5 6; do
  call_token "holder-${index}" developer "$transfer_id" "$(other "$index")$(le_hex "$index" 8)" "$((1800000130 + index * 10))"
  expect_status "holder-${index}" 0
  remaining=$((remaining - index))
  added+="$(holder "$(other "$index")" "$index")"
done
holders="$(holder "$dev" "$remaining")$(holder "$user" 350000)${added}"
expect_state holders-full 8 0 "$holders" ""
call_token holder-capacity developer "$transfer_id" "$(other 7)$(le_hex 1 8)" 1800000200
expect_status holder-capacity 1504
expect_state holder-capacity 8 0 "$holders" ""

# 9. Eight spenders fill the allowance slots; the ninth is rejected.
allowances=""
for index in 1 2 3 4 5 6 7 8; do
  call_token "spender-${index}" developer "$approve_id" "$(other "$((100 + index))")$(le_hex 0 8)$(le_hex 10 8)" "$((1800000200 + index * 10))"
  expect_status "spender-${index}" 0
  allowances+="$(allowance "$dev" "$(other "$((100 + index))")" 10)"
done
expect_state allowances-full 8 8 "$holders" "$allowances"
call_token allowance-capacity developer "$approve_id" "$(other 109)$(le_hex 0 8)$(le_hex 10 8)" 1800000300
expect_status allowance-capacity 1506
expect_state allowance-capacity 8 8 "$holders" "$allowances"

# 10. A method that is not in the ABI.
call_token unknown-method developer 0x0000000000000001 "${user}$(le_hex 1 8)" 1800000310
expect_status unknown-method 1509

# The node admits an external only under the destination's owner key and
# without value: another identity's wallet, the keyless token and an external
# carrying value are all rejected before execution.
run inspect >"${work}/before-rejections.json"
call_options=(--block-time 1800000320 --created-at 1800000320 --expire-at 1800003920 --fuel-fee-shells 10000)
expect_rejected foreign-key AccountKeyNotAllowed --address "${wallets[developer]}" \
  --method wallet.receive --args-json null --identity user --extra-currencies '' "${call_options[@]}"
expect_rejected direct-token AccountKeyNotAllowed --address "$address" --method token.transfer \
  --args-json "\"0x${user}$(le_hex 1 8)\"" --identity developer --extra-currencies '' "${call_options[@]}"
expect_rejected external-value ExternalValueNotAllowed --address "${wallets[developer]}" \
  --method wallet.receive --args-json null --identity developer --extra-currencies '2:1' "${call_options[@]}"
expect_state rejected-externals 8 8 "$holders" "$allowances"
run inspect >"${work}/after-rejections.json"
jq -e --slurpfile before "${work}/before-rejections.json" \
  '.account_state_root == $before[0].account_state_root and .cumulative_fee_shells == $before[0].cumulative_fee_shells
   and .accepted_input_count == $before[0].accepted_input_count' \
  "${work}/after-rejections.json" >/dev/null || fail "a rejected external changed the stand"

# Events: only successful calls emit. Transfers: the mint, transfer, pull,
# exhaust, empty-shop and six holders. Approvals: approve, the pull's remainder,
# big-approve, revoke, the exhausting pull's remainder and eight spenders.
run events >"${work}/events.json"
[[ "$(event_count token.transferred)" == 11 ]] || fail "expected eleven token.transferred events"
[[ "$(event_count token.approved)" == 13 ]] || fail "expected thirteen token.approved events"

# The capacity receipt covers only the wallet's external; its internal
# deliveries run after it, so replay is compared with the final stand.
run replay >"${work}/replay.json"
jq -e --slurpfile last "${work}/after-rejections.json" \
  '.status == "ok" and .account_state_root == $last[0].account_state_root
   and .cumulative_fee_shells == $last[0].cumulative_fee_shells
   and .accepted_input_count == $last[0].accepted_input_count' \
  "${work}/replay.json" >/dev/null || fail "replay diverged from the recorded journal"

echo "token-allowances stand e2e passed"
