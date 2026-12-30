#!/usr/bin/env python3
"""Check what an integer overflow in a contract does on the local stand.

A result that its integer type cannot hold ends the message with
`VM_WASM_TRAP` (30). The account data stays as it was, the account pays the
FUEL of the message and nothing else, and its next message runs. In an
`AccountBatch` only the messages with the overflow fail. `wrapping_*` and
`checked_*` steps keep their results. The fixture's own release profile
switches overflow checks off, and one of its steps is in a linked library, so
the test fails when the builder's checks do not cover both.
"""

import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

ADD, SUBTRACT, MULTIPLY, WRAPPING_ADD, CHECKED_ADD, LIBRARY_ADD = range(6)
MAX_64, MAX_128 = 2**64 - 1, 2**128 - 1
TRAP, NO_RESULT = 30, 1100
FEE = 100_000
OVERFLOWS = [(step, bits, left, right)
             for bits, maximum in ((128, MAX_128), (64, MAX_64))
             for step, left, right in ((ADD, maximum, 1), (SUBTRACT, 0, 1), (MULTIPLY, maximum, 2), (LIBRARY_ADD, maximum, 1))]
RESULTS = [(ADD, 128, MAX_128 - 1, 1, MAX_128), (SUBTRACT, 64, 1, 1, 0), (MULTIPLY, 64, MAX_64, 1, MAX_64),
           (LIBRARY_ADD, 128, 1, 2, 3), (WRAPPING_ADD, 128, MAX_128, 1, 0), (WRAPPING_ADD, 64, MAX_64, 2, 1),
           (CHECKED_ADD, 64, MAX_64 - 1, 1, MAX_64)]


def step_bytes(step, bits, left, right):
    return bytes([step, bits]) + left.to_bytes(16, "little") + right.to_bytes(16, "little")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("sdk", "builder", "stand", "profile", "output"):
        parser.add_argument("--" + name, type=Path, required=True)
    args = parser.parse_args()
    args.output.mkdir(parents=True, exist_ok=True)
    commands, summary = [], {}
    now = 1_800_000_000

    def run(argv, label, expected=0, **variables):
        process = subprocess.run([str(value) for value in argv], capture_output=True, env={**os.environ, **variables})
        (args.output / (label + ".stdout")).write_bytes(process.stdout)
        (args.output / (label + ".stderr")).write_bytes(process.stderr)
        commands.append({"argv": [str(value) for value in argv], "exit": process.returncode})
        (args.output / "commands.json").write_text(json.dumps(commands, indent=2) + "\n")
        assert process.returncode == expected, label + ": " + process.stderr.decode() + process.stdout.decode()[:2000]
        return process

    with tempfile.TemporaryDirectory(prefix="avm-arithmetic-overflow-") as temporary:
        consumer = Path(temporary) / "consumer"
        shutil.copytree(args.sdk / "crates/avm-contract-sdk", consumer / "crates/avm-contract-sdk", ignore=shutil.ignore_patterns("target"))
        for name in ("Cargo.toml", "Cargo.lock", "LICENSE.md"):
            shutil.copy2(args.sdk / name, consumer / name)

        for mode in ("message_isolated", "account_batch"):
            fixture = consumer / "scripts/tests/fixtures" / mode
            shutil.copytree(args.sdk / "scripts/tests/fixtures/arithmetic-overflow", fixture, ignore=shutil.ignore_patterns("target"))
            if mode == "message_isolated":
                source, manifest = fixture / "src/lib.rs", fixture / "avm-contract.toml"
                text = source.read_text()
                assert text.count("avm_contract_sdk::export_batch_contract!") == 1
                source.write_text(text.replace("avm_contract_sdk::export_batch_contract!", "avm_contract_sdk::export_message_contract!"))
                head, _, rest = manifest.read_text().partition("[descriptor.batch]")
                manifest.write_text(head.replace('"account_batch"', f'"{mode}"') + rest[rest.index("[abi]"):])
            run([args.builder.resolve(), "build", "--manifest-path", fixture / "Cargo.toml"], mode + "-build")
            artifacts = fixture / "target/avm"
            state = Path(temporary) / (mode + ".state")
            executions = Path(temporary) / (mode + ".tsv")

            def stand(name, label, expected=0, **options):
                argv = [args.stand.resolve(), name, "--state", state, "--wasmtime-profile", args.profile.resolve()]
                for key, value in options.items():
                    argv += ["--" + key.replace("_", "-"), str(value)]
                return json.loads(run(argv, f"{mode}-{label}", expected, AVM_COMBINED_EXECUTION_PATH=str(executions)).stdout)

            def timing():
                nonlocal now
                now += 1
                return dict(block_time=now, created_at=now, expire_at=now + 3600, fuel_fee_shells=FEE)

            def account(address):
                read = stand("inspect", "inspect", account=address)
                data = bytes.fromhex(read["raw_state"].removeprefix("0x"))
                assert len(data) == 56, "owner key, completed steps, last result"
                return dict(data=data, completed=int.from_bytes(data[32:40], "little"),
                            result=int.from_bytes(data[40:], "little"), shells=int(read["balances"]["2"]))

            def call(address, label, method, body, expected=0):
                return stand("call", label, expected, address=address, method=method, args_json=json.dumps("0x" + body.hex()),
                             identity="user", extra_currencies="", **timing())

            def deploy(label, salt, code):
                options = dict(**code, salt_hex=salt, init_json="null", **timing())
                address = stand("deploy", label + "-precondition", 2, **options)["address"]
                stand("fund-user", label + "-fund", address=address, shells=1_000_000_000)
                stand("deploy", label, **options)
                return address

            stand("init", "init", dapp_id="11" * 32)
            target = deploy("deploy-target", "00", {name: artifacts / ("contract." + name) for name in ("wasm", "acab", "descriptor")})
            charges = []
            for index, step in enumerate(OVERFLOWS):
                before = account(target)
                failed = call(target, f"overflow-{index}", "arithmetic.compute", step_bytes(*step), 2)
                assert (failed["error"], failed["status_code"]) == ("execution_failed", TRAP), (step, failed)
                after = account(target)
                assert after["data"] == before["data"], (step, "a trap keeps the account data")
                paid, charged = before["shells"] - after["shells"], int(failed["receipt"]["charged_shells"])
                # The charge is the message fee and the storage rent of the elapsed time.
                # An AccountBatch account also pays the failed batch attempt.
                assert 0 < charged < 2 * FEE and (paid == charged if mode == "message_isolated" else charged <= paid < 3 * FEE), (step, paid, charged)
                charges.append(paid)
                # The next message of the same account runs.
                call(target, f"next-{index}", "arithmetic.compute", step_bytes(ADD, 128, index, 1))
                following = account(target)
                assert (following["completed"], following["result"]) == (before["completed"] + 1, index + 1), step
            for index, (*step, expected) in enumerate(RESULTS):
                call(target, f"result-{index}", "arithmetic.compute", step_bytes(*step))
                assert account(target)["result"] == expected, step
            before = account(target)
            failed = call(target, "checked", "arithmetic.compute", step_bytes(CHECKED_ADD, 128, MAX_128, 1), 2)
            assert failed["status_code"] == NO_RESULT and account(target)["data"] == before["data"], failed
            summary[mode] = {"overflows": len(OVERFLOWS), "status": TRAP, "paid_shells": charges}

            if mode == "account_batch":
                registry = stand("inspect", "registry")
                package = next(entry["key"][2:] for entry in registry["registry_entries"] if entry["key"].startswith("01"))
                sender = deploy("deploy-sender", "01", dict(package_id=package, selected_code_id=registry["prepared_selection_ids"][0]))
                steps = [(ADD, 128, 1, 1), (ADD, 128, MAX_128, 1), (SUBTRACT, 64, 0, 1), (MULTIPLY, 64, 2, 3),
                         (CHECKED_ADD, 128, MAX_128, 1), (ADD, 64, 5, 6)]
                before = account(target)
                seen = len(executions.read_text().splitlines())
                call(sender, "fanout", "arithmetic.fanout", bytes.fromhex(target.replace(":", "")) + b"".join(step_bytes(*step) for step in steps))
                rows = [dict(field.split("=", 1) for field in line.split("\t")) for line in executions.read_text().splitlines()[seen:]]
                runs = [(row["entrypoint"], int(row["vm_status"])) for row in rows]
                after = account(target)
                summary["fanout_runs"] = runs
                # The three representable sums and products run, the others leave nothing behind.
                assert (after["completed"], after["result"]) == (before["completed"] + 3, 11), (runs, after)
                assert ("process_batch", TRAP) in runs and ("process_batch", 0) in runs, runs
                assert runs.count(("process_message", TRAP)) == 2, runs
                stand("replay", "replay")
    (args.output / "result.json").write_text(json.dumps({"passed": True, **summary}, indent=2) + "\n")
    print(json.dumps({"passed": True, **summary}))


if __name__ == "__main__":
    main()
