#!/usr/bin/env python3
"""Candidate tooling integration gate: actual guest WASM and public CLI, no state injection.

Pass a writable exported SDK source copy and isolated evidence directory. This
is not a release gate result until its exact SDK/runtime heads are recorded.
"""
import argparse
import hashlib
import json
from pathlib import Path
import struct
import subprocess

from fixture_oracle import function_count, publication_fee


def main():
    parser = argparse.ArgumentParser()
    for name in ("sdk", "builder", "stand", "profile", "out"):
        parser.add_argument("--" + name, required=True, type=Path)
    parser.add_argument("--avm-version", choices=("1.1", "1.2"), default="1.1")
    args = parser.parse_args()
    fee_unit = 1 if args.avm_version == "1.1" else 1_000_000_000
    args.out.mkdir(parents=True, exist_ok=True)
    evidence = []

    def run(command, expected=0):
        result = subprocess.run([str(part) for part in command], text=True, capture_output=True)
        evidence.append({"command": [str(part) for part in command], "exit": result.returncode,
                         "stdout": result.stdout, "stderr": result.stderr})
        (args.out / "commands.json").write_text(json.dumps(evidence, indent=2) + "\n")
        assert (result.returncode == 0) == (expected == 0), result.stderr + result.stdout
        return result.stdout

    contract = args.sdk / "examples/contract-tools"
    run([args.builder, "build", "--manifest-path", contract / "Cargo.toml"])
    artifact = contract / "target/avm"
    abi = json.loads(run([args.builder, "abi", "--acab", artifact / "contract.acab", "--json"]))
    methods = {method["name"]: method for method in abi["methods"]}
    assert methods["tools.add"]["input_fixed_size"] == 16
    assert {error["status_code"] for error in abi["errors"]} == {1750, 1751, 1752, 1753}
    body = args.out / "body.bin"
    body.write_bytes(struct.pack("<QQ", 5, 7))
    decoded = json.loads(run([args.builder, "abi", "--acab", artifact / "contract.acab", "--json", "--method", "tools.add", "--body-file", body]))
    assert decoded["decoded_body"] == {"a": 5, "b": 7}
    body.write_bytes(body.read_bytes() + b"\0")
    run([args.builder, "abi", "--acab", artifact / "contract.acab", "--method", "tools.add", "--body-file", body], expected=1)
    state = args.out / "public.state"
    now = 1_800_000_000

    def stand(command, *rest, expected=0):
        return json.loads(run([args.stand, command, "--avm-version", args.avm_version, "--state", state, "--wasmtime-profile", args.profile, *rest], expected))

    def timing():
        return ["--block-time", now, "--created-at", now, "--expire-at", now + 3600, "--fuel-fee-shells", 10000 * fee_unit]

    # The deploy's owner_id defaults to the user identity, so the user's key is
    # the owner key the constructor writes at owner_key_offset 0.
    user_key = bytes.fromhex(stand("init", "--dapp-id", "75" * 32)["identities"]["user"])
    deploy = ["--wasm", artifact / "contract.wasm", "--acab", artifact / "contract.acab",
              "--descriptor", artifact / "contract.descriptor", "--salt-hex", "1750",
              "--init-json", '"0x010203"', *timing()]
    before = state.read_bytes()
    quote = stand("deploy", *deploy, "--quote-address")
    assert quote["quoted"] is True and state.read_bytes() == before
    assert quote == stand("deploy", *deploy, "--quote-address")
    missing = stand("deploy", *deploy, expected=1)
    assert missing["error"] == "funding_required" and missing["address"] == quote["address"]
    assert state.read_bytes() == before
    address = quote["address"]
    stand("fund-user", "--address", address, "--shells", 10_000_000 * fee_unit)
    stand("fund-user", "--address", address, "--shells", 17)
    # A funded undeployed address is an ordinary Uninit account without code; its
    # image equals that of the same address funded once with the same total.
    funded = stand("inspect")
    assert funded["funding"] == []
    uninit = next(account for account in funded["accounts"] if account["address"] == address)
    assert stand("inspect", "--account", address)["selected_code_id"] == "0" * 64
    reference = args.out / "uninit-reference.state"
    run([args.stand, "init", "--avm-version", args.avm_version, "--state", reference, "--wasmtime-profile", args.profile, "--dapp-id", "75" * 32])
    run([args.stand, "fund-user", "--avm-version", args.avm_version, "--state", reference, "--wasmtime-profile", args.profile,
         "--address", address, "--shells", 10_000_000 * fee_unit + 17])
    expected = json.loads(run([args.stand, "inspect", "--avm-version", args.avm_version, "--state", reference, "--wasmtime-profile", args.profile]))
    assert [account for account in expected["accounts"] if account["address"] == address] == [uninit]
    assert stand("deploy", *deploy)["status"] == "ok"

    def inspect():
        before = state.read_bytes()
        value = stand("inspect", "--account", address)
        assert state.read_bytes() == before, "inspection mutated persisted state"
        data = bytes.fromhex(value["raw_state"])
        assert data[:32] == user_key, "owner key must stay at owner_key_offset 0"
        return data[32:]

    assert inspect() == b"\x01\x02\x03", "constructor must decode init_data, not ACDP"

    def call(method, value, identity="user", expected=0):
        nonlocal now
        now += 10
        receipt = stand("call", "--address", address, "--method", method,
                        "--args-json", json.dumps(value), "--identity", identity,
                        "--extra-currencies", "", *timing(), expected=expected)
        if expected:
            return receipt
        raw = bytes.fromhex(receipt["raw_executor_output"])
        assert raw[:4] == b"ACMO" and struct.unpack_from("<I", raw, 4)[0] == 0
        return receipt

    before_foreign = state.read_bytes()
    foreign = call("tools.add", {"a": 5, "b": 7}, identity="developer", expected=1)
    assert "AccountKeyNotAllowed" in foreign["error"] and state.read_bytes() == before_foreign
    call("tools.add", {"a": 5, "b": 7})
    assert inspect() == struct.pack("<Q", 12), "generated internal dispatch did not run"
    before_topup = stand("inspect")
    before_account = stand("inspect", "--account", address)
    topups = (13, 17)
    for shells in topups:
        assert stand("fund-user", "--address", address, "--shells", shells)["status"] == "ok"
    after_topup = stand("inspect")
    after_account = stand("inspect", "--account", address)
    assert after_account["account_hash"] != before_account["account_hash"]
    shell_currency = "2"
    expected_balances = dict(before_account["balances"])
    expected_balances[shell_currency] = str(int(expected_balances[shell_currency]) + sum(topups))
    assert after_account == {**before_account, "account_hash": after_account["account_hash"],
                             "balances": expected_balances}
    for key in ("registry_root", "receipts", "cumulative_fee_shells", "accepted_input_count"):
        assert after_topup[key] == before_topup[key], key
    assert len(before_topup["accounts"]) == len(after_topup["accounts"])
    for old, new in zip(before_topup["accounts"], after_topup["accounts"]):
        assert {k: v for k, v in old.items() if k != "account_hash"} == {
            k: v for k, v in new.items() if k != "account_hash"}

    # Publish a distinct, unchanged example into this already populated stand.
    second_contract = args.sdk / "examples/contract-b"
    run([args.builder, "build", "--manifest-path", second_contract / "Cargo.toml"])
    second_artifact = second_contract / "target/avm"
    assert (second_artifact / "contract.wasm").read_bytes() != (artifact / "contract.wasm").read_bytes()
    now += 10
    second_deploy = ["--wasm", second_artifact / "contract.wasm", "--acab", second_artifact / "contract.acab",
                     "--descriptor", second_artifact / "contract.descriptor", "--salt-hex", "1751",
                     "--init-json", '"0x"', *timing()]
    second_quote = stand("deploy", *second_deploy, "--quote-address")
    assert second_quote["package_id"] != quote["package_id"]
    second_address = second_quote["address"]
    stand("fund-user", "--address", second_address, "--shells", 10_000_000 * fee_unit)
    before_second = stand("inspect")
    assert stand("deploy", *second_deploy)["status"] == "ok"
    after_second = stand("inspect")
    old_registry = {row["key"]: row["value"] for row in before_second["registry_entries"]}
    new_registry = {row["key"]: row["value"] for row in after_second["registry_entries"]}
    assert all(new_registry[key] == value for key, value in old_registry.items())
    assert len(new_registry) == len(old_registry) + 7
    added_keys = new_registry.keys() - old_registry.keys()
    assert sorted(key[:2] for key in added_keys) == ["01", "02", "03", "04", "05", "08", "09"]
    assert len(after_second["code_blobs"]) == len(before_second["code_blobs"]) + 1
    assert stand("inspect", "--account", address) == after_account
    assert bytes.fromhex(stand("inspect", "--account", second_address)["raw_state"]) == bytes(128)
    # The other charges of the second deploy stay 10,011 fee units; its Code Library publication
    # fee follows the size and function count of the published module.
    second_wasm = (second_artifact / "contract.wasm").read_bytes()
    assert int(after_second["cumulative_fee_shells"]) - int(before_second["cumulative_fee_shells"]) == (
        (10011 + publication_fee(len(second_wasm), function_count(second_wasm))) * fee_unit)
    assert after_second["counters"]["init_executor_calls"] == before_second["counters"]["init_executor_calls"] + 1
    call("tools.add", {"a": 8, "b": 9})
    assert inspect() == struct.pack("<Q", 17), "first package must remain executable"

    # A committed-code deploy reuses the selection a code deploy published. Its
    # init input carries no code, so the guest allocator grows memory in a
    # different order than for the code deploy; the deployment build must
    # cover both deploy forms.
    batch_contract = args.sdk / "examples/contract-batch-patch"
    run([args.builder, "build", "--manifest-path", batch_contract / "Cargo.toml"])
    batch_artifact = batch_contract / "target/avm"
    now += 10
    batch_deploy = ["--wasm", batch_artifact / "contract.wasm", "--acab", batch_artifact / "contract.acab",
                    "--descriptor", batch_artifact / "contract.descriptor", "--salt-hex", "1752",
                    "--init-json", "null", *timing()]
    batch_address = stand("deploy", *batch_deploy, "--quote-address")["address"]
    stand("fund-user", "--address", batch_address, "--shells", 10_000_000 * fee_unit)
    assert stand("deploy", *batch_deploy)["status"] == "ok"
    published = stand("inspect", "--account", batch_address)
    now += 10
    committed_deploy = ["--selected-code-id", published["selected_code_id"], "--salt-hex", "1753",
                        "--init-json", "null", *timing()]
    committed_address = stand("deploy", *committed_deploy, "--quote-address")["address"]
    assert committed_address != batch_address
    stand("fund-user", "--address", committed_address, "--shells", 10_000_000 * fee_unit)
    before_committed = stand("inspect")
    assert stand("deploy", *committed_deploy)["status"] == "ok"
    after_committed = stand("inspect")
    assert after_committed["code_blobs"] == before_committed["code_blobs"]
    committed = stand("inspect", "--account", committed_address)
    assert committed["selected_code_id"] == published["selected_code_id"]
    assert committed["raw_state"] == published["raw_state"]
    assert stand("replay")["status"] == "ok"
    summary = {"status": "passed", "paths": ["constructor", "owner_key", "manifest_bindings", "abi_inspection_and_body_decode", "generated_external_internal_dispatch", "read_only_account_inspection", "quote_fund_deploy", "repeated_placeholder_and_executable_topups", "independent_package_in_populated_stand", "original_package_continuation", "committed_selection_deploy", "replay"],
               "state_sha256": hashlib.sha256(state.read_bytes()).hexdigest(),
               "wasm_sha256": hashlib.sha256((artifact / "contract.wasm").read_bytes()).hexdigest(),
               "second_wasm_sha256": hashlib.sha256((second_artifact / "contract.wasm").read_bytes()).hexdigest()}
    (args.out / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps(summary))


if __name__ == "__main__":
    main()
