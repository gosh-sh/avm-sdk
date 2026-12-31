#!/usr/bin/env bash
# Builds the name-registry and wallet examples, deploys them on a fresh local
# stand, and drives every registry call through holder wallets: register,
# duplicate, owner-only changes, transfer, release, capacity, the external-call
# rules, the events and the journal replay.
set -euo pipefail

example_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
wallet_dir="${example_dir}/../wallet"
sdk_home="${AVM_SDK_HOME:-${HOME}/.local/share/avm-sdk}"
build="${AVM_CONTRACT_BUILD:-avm-contract-build}"
stand="${AVM_LOCAL_STAND:-avm-local-stand}"
profile="${AVM_WASMTIME_PROFILE:-${sdk_home}/current/profiles/wasmtime-release-profile.v1}"
work="${AVM_REGISTRY_WORK:-$(mktemp -d)}"
mkdir -p "$work"
if [[ -z ${AVM_REGISTRY_WORK:-} ]]; then
  trap 'python3 -c "import shutil,sys; shutil.rmtree(sys.argv[1])" "$work"' EXIT
fi
state="${work}/registry.state"
artifacts="${example_dir}/target/avm"
wallet_artifacts="${wallet_dir}/target/avm"
dapp_id="1111111111111111111111111111111111111111111111111111111111111111"
status_field_hex="7374617475735f636f6465" # "status_code", a field of wallet.callback only
register_id=0xbda5ed768675c89e # registry.register
set_target_id=0xa91d5e26c3e95580 # registry.set_target
transfer_id=0x9956d08b8624edd8 # registry.transfer
release_id=0xb4f9f372c44c07d5 # registry.release
state_hex_chars=2576 # 1288 state bytes

fail() {
  echo "name-registry stand e2e failed: $*" >&2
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

# A 32-byte zero-padded name as 64 hex digits.
name_hex() {
  local hex
  hex="$(printf '%s' "$1" | od -An -tx1 | tr -d ' \n')"
  printf '%s%0*d' "$hex" "$((64 - ${#hex}))" 0
}

# A made-up nonzero target address as 128 hex digits.
target() {
  printf '%0128x' "$1"
}

# One state slot: name | owner | target.
slot() {
  printf '%s%s%s' "$(name_hex "$1")" "$2" "$3"
}

# The registry state read from the registry account itself.
expect_state() {
  local name="$1" count="$2" slots="$3"
  local expected="$(le_hex "$count" 4)00000000${slots}"
  if [[ ${#expected} -lt $state_hex_chars ]]; then
    expected+="$(printf '%0*d' "$((state_hex_chars - ${#expected}))" 0)"
  fi
  run inspect --account "$address" >"${work}/${name}-state.json"
  [[ "$(jq -r .raw_state "${work}/${name}-state.json")" == "$expected" ]] ||
    fail "unexpected state after ${name}"
}

# The registry's exact status for the delivery, from the one wallet.callback
# event of the call: 13 bytes after the field name, trailing zeros not stored.
expect_status() {
  local events value
  events="$(jq -r --arg field "$status_field_hex" '[.events[] | select(contains($field))] | .[]' "${work}/$1.json")"
  [[ -n "$events" && "$events" != *$'\n'* ]] || fail "expected one wallet.callback event in $1"
  value="${events#*"$status_field_hex"}"
  value="${value:26:16}0000000000000000"
  [[ "${value:0:16}" == "$(le_hex "$2" 8)" ]] || fail "expected registry status $2 in $1"
}

# Every external call goes to the signer's own wallet; the wallet sends the
# registry method as an internal message with a callback request.
call_registry() {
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

# Events of one registry event name, by its NUL-terminated name in hex.
event_count() {
  local hex
  hex="$(printf '%s\0' "$1" | od -An -tx1 | tr -d ' \n')"
  jq -r --arg name "$hex" '[.events[] | select(contains($name))] | length' "${work}/events.json"
}

"$build" build --manifest-path "${wallet_dir}/Cargo.toml" >/dev/null
# AVM_REGISTRY_BUILD_FLAGS is for measurement runs only, e.g. --for-testing.
# shellcheck disable=SC2086
"$build" build ${AVM_REGISTRY_BUILD_FLAGS:-} --manifest-path "${example_dir}/Cargo.toml" >/dev/null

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

# One keyed wallet per holder identity; later wallets reuse the committed code.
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
developer="$(address_hex "${wallets[developer]}")"
user="$(address_hex "${wallets[user]}")"
other="$(address_hex "${wallets[package-owner]}")"

# The registry has no owner key and takes no init data.
deploy "$artifacts" 6e616d652d7265676973747279 \
  "$(jq -r .identities.developer "${work}/init.json")" null
address="$deployed"
expect_state deployed 0 ""

t1="$(target 161)"
t2="$(target 162)"
t3="$(target 163)"

# Register: the caller's wallet becomes the owner.
call_registry register-alice developer "$register_id" "$(name_hex alice)${t1}" 1800000010
expect_status register-alice 0
expect_state register-alice 1 "$(slot alice "$developer" "$t1")"

# A taken name is rejected for another wallet and for its own owner.
call_registry duplicate-other user "$register_id" "$(name_hex alice)${t3}" 1800000020
expect_status duplicate-other 1403
call_registry duplicate-owner developer "$register_id" "$(name_hex alice)${t3}" 1800000025
expect_status duplicate-owner 1403
expect_state duplicates 1 "$(slot alice "$developer" "$t1")"

# Only the owner changes a name.
call_registry foreign-target user "$set_target_id" "$(name_hex alice)${t3}" 1800000030
expect_status foreign-target 1404
call_registry foreign-transfer user "$transfer_id" "$(name_hex alice)${user}" 1800000035
expect_status foreign-transfer 1404
call_registry foreign-release user "$release_id" "$(name_hex alice)" 1800000040
expect_status foreign-release 1404
expect_state foreign 1 "$(slot alice "$developer" "$t1")"

call_registry set-target developer "$set_target_id" "$(name_hex alice)${t2}" 1800000050
expect_status set-target 0
expect_state set-target 1 "$(slot alice "$developer" "$t2")"

# An unknown name, a malformed name, a zero target and a short argument are rejected.
call_registry unknown user "$set_target_id" "$(name_hex ghost)${t3}" 1800000055
expect_status unknown 1405
call_registry bad-name user "$register_id" "$(name_hex Alice)${t3}" 1800000056
expect_status bad-name 1401
call_registry zero-target user "$register_id" "$(name_hex carol)$(target 0)" 1800000057
expect_status zero-target 1401
call_registry short-args user "$release_id" "$(name_hex alice)00" 1800000058
expect_status short-args 1401
call_registry unknown-method user 0x0000000000000001 "$(name_hex alice)" 1800000059
expect_status unknown-method 1408
expect_state rejected-args 1 "$(slot alice "$developer" "$t2")"

# Transfer moves control: the old owner is out, the new owner is in.
call_registry transfer developer "$transfer_id" "$(name_hex alice)${user}" 1800000060
expect_status transfer 0
expect_state transfer 1 "$(slot alice "$user" "$t2")"
call_registry old-owner developer "$set_target_id" "$(name_hex alice)${t3}" 1800000070
expect_status old-owner 1404
call_registry new-owner user "$set_target_id" "$(name_hex alice)${t3}" 1800000080
expect_status new-owner 0
expect_state new-owner 1 "$(slot alice "$user" "$t3")"

# Release frees the name for anyone; the slot order of the rest is kept.
call_registry register-bob developer "$register_id" "$(name_hex bob)${t1}" 1800000090
expect_status register-bob 0
expect_state register-bob 2 "$(slot alice "$user" "$t3")$(slot bob "$developer" "$t1")"
call_registry release-alice user "$release_id" "$(name_hex alice)" 1800000100
expect_status release-alice 0
expect_state release-alice 1 "$(slot bob "$developer" "$t1")"
call_registry reregister-alice package-owner "$register_id" "$(name_hex alice)${t1}" 1800000110
expect_status reregister-alice 0
expect_state reregister-alice 2 "$(slot bob "$developer" "$t1")$(slot alice "$other" "$t1")"

# Six more names fill the eight slots; the ninth is rejected.
slots="$(slot bob "$developer" "$t1")$(slot alice "$other" "$t1")"
for index in 1 2 3 4 5 6; do
  call_registry "fill-${index}" user "$register_id" "$(name_hex "n${index}")${t1}" "$((1800000110 + index * 10))"
  expect_status "fill-${index}" 0
  slots+="$(slot "n${index}" "$user" "$t1")"
  expect_state "fill-${index}" "$((2 + index))" "$slots"
done
call_registry capacity user "$register_id" "$(name_hex extra)${t1}" 1800000180
expect_status capacity 1406
expect_state capacity 8 "$slots"

# The node admits an external only under the destination's owner key and
# without value: another identity's wallet, the keyless registry and an
# external carrying value are all rejected before execution.
run inspect >"${work}/before-rejections.json"
call_options=(--block-time 1800000190 --created-at 1800000190 --expire-at 1800003790 --fuel-fee-shells 10000)
expect_rejected foreign-key AccountKeyNotAllowed --address "${wallets[developer]}" \
  --method wallet.receive --args-json null --identity user --extra-currencies '' "${call_options[@]}"
expect_rejected direct-registry AccountKeyNotAllowed --address "$address" --method registry.release \
  --args-json "\"0x$(name_hex bob)\"" --identity developer --extra-currencies '' "${call_options[@]}"
expect_rejected external-value ExternalValueNotAllowed --address "${wallets[developer]}" \
  --method wallet.receive --args-json null --identity developer --extra-currencies '2:1' "${call_options[@]}"
expect_state rejected-externals 8 "$slots"
run inspect >"${work}/after-rejections.json"
jq -e --slurpfile before "${work}/before-rejections.json" \
  '.account_state_root == $before[0].account_state_root and .cumulative_fee_shells == $before[0].cumulative_fee_shells
   and .accepted_input_count == $before[0].accepted_input_count' \
  "${work}/after-rejections.json" >/dev/null || fail "a rejected external changed the stand"

# Events: one per successful call, none for a rejected one.
run events >"${work}/events.json"
[[ "$(event_count registry.registered)" == 9 ]] || fail "expected nine registry.registered events"
# The first registered event names alice, her owner wallet and her target.
registered_hex="$(printf '%s\0' registry.registered | od -An -tx1 | tr -d ' \n')"
jq -e --arg name "$registered_hex" --arg alice "$(name_hex alice)" --arg owner "$developer" --arg target "$t1" \
  '[.events[] | select(contains($name) and contains($alice) and contains($owner) and contains($target))] | length >= 1' \
  "${work}/events.json" >/dev/null || fail "registered event for alice has wrong fields"
[[ "$(event_count registry.target_set)" == 2 ]] || fail "expected two registry.target_set events"
[[ "$(event_count registry.transferred)" == 1 ]] || fail "expected one registry.transferred event"
[[ "$(event_count registry.released)" == 1 ]] || fail "expected one registry.released event"

# The capacity receipt covers only the wallet's external; its internal
# deliveries run after it, so replay is compared with the final stand.
run replay >"${work}/replay.json"
jq -e --slurpfile last "${work}/after-rejections.json" \
  '.status == "ok" and .account_state_root == $last[0].account_state_root
   and .cumulative_fee_shells == $last[0].cumulative_fee_shells
   and .accepted_input_count == $last[0].accepted_input_count' \
  "${work}/replay.json" >/dev/null || fail "replay diverged from the recorded journal"

echo "name-registry stand e2e passed"
