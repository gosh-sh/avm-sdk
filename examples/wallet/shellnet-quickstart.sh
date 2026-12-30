#!/usr/bin/env bash
# Shellnet quickstart: gets test SHELL from the shellnet SHELL minter for a new
# wallet address, deploys the wallet example there, mints to the deployed
# wallet, sends 100 base units of SHELL from the wallet to itself with a callback and reads
# the wallet's balance and its wallet.callback event back from shellnet.
set -euo pipefail

example_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
sdk_home="${AVM_SDK_HOME:-${HOME}/.local/share/avm-sdk}"
build="${AVM_CONTRACT_BUILD:-avm-contract-build}"
stand="${AVM_LOCAL_STAND:-avm-local-stand}"
profile="${AVM_WASMTIME_PROFILE:-${sdk_home}/current/profiles/wasmtime-release-profile.v1}"
# The SDK lists the nodes of shellnet. AVM_SHELLNET_NODE names a node instead.
network=(--network shellnet)
if [[ -n "${AVM_SHELLNET_NODE:-}" ]]; then
  network=(--endpoint "$AVM_SHELLNET_NODE")
fi
# Optional: a Block Manager for BM attribution. Without it the messages go to
# the node unattributed. Leave it unset on shellnet for now: messages with a BM
# token are currently queued but not executed there, a known issue under
# investigation.
bm="${AVM_SHELLNET_BM:-}"
reader="${AVM_SHELLNET_READER:-https://shellnet.ackinacki.org}"
# The work directory keeps the key files and every command's JSON output; a
# new directory gives new keys and so a new wallet address.
work="${AVM_SHELLNET_WORK:-$(mktemp -d)}"
minter=51f87c509122d9596d67f96e05f84bfdeb506ffa7cd70426a2d9109be3409896
minter="${minter}:${minter}"
# In base units, enough under the fees of AVM 1.1 and of 1.2: 100,000 SHELL for
# the deploy, then 10 SHELL; 10 SHELL for the FUEL of an external message and
# 1 SHELL for the FUEL of the minter's message.
mint_amount=100000000000000
second_mint_amount=10000000000
external_fuel=10000000000
mint_fuel=1000000000
artifacts="${example_dir}/target/avm"
read_tool=(python3 -I "${example_dir}/shellnet_read.py")
bm_option=()
if [[ -n "$bm" ]]; then
  bm_option=(--bm-endpoint "$bm")
fi

fail() {
  echo "shellnet quickstart failed: $*" >&2
  exit 1
}

# The method id of wallet.receive, as the wallet declares it in src/lib.rs.
receive_method_id="$(python3 -I -c 'import re, sys
match = re.search(r"const RECEIVE_METHOD_ID: u64 = 0x([0-9a-f_]+);", open(sys.argv[1]).read())
print(int(match.group(1).replace("_", ""), 16))' "${example_dir}/src/lib.rs")"

mkdir -p "$work"
chmod 700 "$work"
# New random keys on the first run; keep them private.
for role in owner package-owner; do
  if [[ ! -s "${work}/${role}.key" ]]; then
    (umask 077 && python3 -c 'import secrets; print(secrets.token_hex(32))' >"${work}/${role}.key")
  fi
done

consumed() {
  [[ "$(jq -r .outcome.status "$1")" == consumed ]] || fail "${1##*/}: $(jq -c .outcome "$1")"
}

balance() {
  jq -r '.balances["2"] // "0"' "${work}/account.json"
}

# Waits up to $2 seconds until the account matches the jq condition $3.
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

# Mints $2 base units of SHELL to the address $1 with the wallet.receive method id. The
# request is JSON with exact 64-bit integers, built by Python.
mint() {
  local args
  args="$(python3 -I -c 'import json, sys
print(json.dumps({"destination": sys.argv[1], "amount": int(sys.argv[2]),
                  "fuel_fee_shells": int(sys.argv[4]), "method_id": int(sys.argv[3])}))' "$1" "$2" "$receive_method_id" "$mint_fuel")"
  "$stand" network-call "${network[@]}" "${bm_option[@]}" --wasmtime-profile "$profile" \
    --key "${work}/owner.key" --address "$minter" --acab "${example_dir}/shellnet-shell-minter.acab" \
    --method shellnet.mint --args-json "$args" --fuel-fee-shells "$external_fuel" >"$3"
  consumed "$3"
}

"$build" build --manifest-path "${example_dir}/Cargo.toml" >/dev/null

# 1. Quote the wallet address; the wallet's owner key is the public key of owner.key.
deploy=(network-deploy "${network[@]}" --wasmtime-profile "$profile" --key "${work}/owner.key"
  --wasm "${artifacts}/contract.wasm" --acab "${artifacts}/contract.acab"
  --descriptor "${artifacts}/contract.descriptor" --salt-hex 01 --init-json null
  --fuel-fee-shells "$external_fuel")
publish=(--package-owner-key "${work}/package-owner.key")
"$stand" "${deploy[@]}" "${publish[@]}" --quote-address >"${work}/quote.json"
wallet="$(jq -r .address "${work}/quote.json")"
echo "wallet address ${wallet}"
"${read_tool[@]}" account "$reader" "$wallet" >"${work}/account.json"
[[ "$(jq -r .state "${work}/account.json")" != active ]] ||
  fail "the wallet of these keys is already deployed; use a new AVM_SHELLNET_WORK"

# 2. Mint test SHELL to the address. The minter takes a call signed with any key.
mint "$wallet" "$mint_amount" "${work}/mint.json"
wait_account "$wallet" 120 ".balances[\"2\"] == \"${mint_amount}\""
echo "minted ${mint_amount} base units of SHELL"

# 3. Deploy the wallet. By default the deploy names the wallet code that is
#    already published on shellnet (--committed) and completes at once. Set
#    AVM_SHELLNET_PUBLISH=1 when this exact build is not published on the
#    network yet, for example a changed wallet or a new network: the deploy
#    then publishes the code in three phases, and init runs 120 seconds of
#    block time after the block that published it is final. A publishing
#    deploy of code that is already published is refused without charge.
if [[ "${AVM_SHELLNET_PUBLISH:-0}" == 1 ]]; then
  wait_seconds=600
else
  publish=(--committed)
  wait_seconds=120
fi
# With --network or a Block Manager the deploy reads the account until it is
# active with the wallet code and exits with status 2 otherwise; with only
# AVM_SHELLNET_NODE this script reads the account itself.
"$stand" "${deploy[@]}" "${publish[@]}" "${bm_option[@]}" >"${work}/deploy.json" ||
  fail "deploy not confirmed: $(jq -c '.confirmation // .outcome' "${work}/deploy.json")"
consumed "${work}/deploy.json"
wait_account "$wallet" "$wait_seconds" '.state == "active"'
[[ "$(jq -r .code_hash "${work}/account.json")" == "$(jq -r .code_hash "${work}/quote.json")" ]] ||
  fail "the wallet runs another code hash"
echo "deployed; balance $(balance) base units of SHELL"

# 4. Mint to the deployed wallet: the minter's message calls wallet.receive,
#    which keeps the SHELL; a failed call would return it to the minter.
before="$(balance)"
mint "$wallet" "$second_mint_amount" "${work}/mint-deployed.json"
wait_account "$wallet" 120 ".balances[\"2\"] != \"${before}\""
# The wallet also receives the unused FUEL reserve and pays its storage rent.
python3 -I -c 'import sys
before, after, amount, fuel = map(int, sys.argv[1:])
sys.exit(0 if amount - 10000 < after - before <= amount + fuel else 1)' \
  "$before" "$(balance)" "$second_mint_amount" "$mint_fuel" ||
  fail "wallet.receive did not keep the minted SHELL: ${before} -> $(balance)"
echo "minted ${second_mint_amount} base units of SHELL to the deployed wallet; balance $(balance)"

# 5. Send 100 base units of SHELL from the wallet to itself with a callback. wallet.send args:
#    destination, method id (u64 LE), message fuel_fee_shells (u128 LE),
#    callback flag, one extra entry (u32 LE id 2, u128 LE amount 100). The
#    cursor of the wallet's last wallet.callback event comes first, so that
#    step 6 reads only events after this send.
cursor="$("${read_tool[@]}" cursor "$reader" "$wallet" wallet.callback | jq -r '. // empty')"
send_args="$(python3 -I -c 'import sys
dapp_id, account_id = sys.argv[1].split(":")
args = (bytes.fromhex(dapp_id + account_id) + int(sys.argv[2]).to_bytes(8, "little")
        + (0).to_bytes(16, "little") + bytes([1, 1]) + (2).to_bytes(4, "little")
        + (100).to_bytes(16, "little"))
print("\"0x" + args.hex() + "\"")' "$wallet" "$receive_method_id")"
"$stand" network-call "${network[@]}" "${bm_option[@]}" --wasmtime-profile "$profile" \
  --key "${work}/owner.key" --address "$wallet" --acab "${artifacts}/contract.acab" \
  --method wallet.send --args-json "$send_args" --fuel-fee-shells "$external_fuel" >"${work}/send.json"
consumed "${work}/send.json"

# 6. Read the wallet.callback event of this send: the one event of the wallet
#    after the cursor, with the status code of the delivery and the returned
#    currencies. Its topic is the hash of the delivered message.
deadline=$((SECONDS + 120))
until "${read_tool[@]}" events "$reader" "$wallet" wallet.callback ${cursor:+"$cursor"} >"${work}/events.json" &&
  [[ "$(jq length "${work}/events.json")" -ge 1 ]]; do
  ((SECONDS < deadline)) || fail "no wallet.callback event"
  sleep 5
done
[[ "$(jq length "${work}/events.json")" == 1 ]] ||
  fail "more than one new wallet.callback event: $(jq -c . "${work}/events.json")"
[[ "$(jq -r '.[0].fields[] | select(.name == "status_code") | .value' "${work}/events.json")" == 0 ]] ||
  fail "the callback reports a failed delivery: $(jq -c '.[0]' "${work}/events.json")"
"${read_tool[@]}" account "$reader" "$wallet" >"${work}/account.json"
echo "callback status 0; balance $(balance) base units of SHELL"
echo "shellnet quickstart passed; outputs in ${work}"
