#!/usr/bin/env python3
"""Exercise the unified WASM export with the installed builder and local stand."""

import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile


def le(value, width):
    return value.to_bytes(width, "little")


def output_bytes(state, *, mints=0, burns=0, failure=0):
    flags = 0 if state is None else 1
    flags |= (4 if mints else 0) | (16 if burns else 0)
    output = b"ACMO" + le(failure, 4) + bytes([flags])
    if state is not None:
        output += bytes(4) + le(len(state), 4) + state
    output += bytes(16)
    for amount in (mints, burns):
        if amount:
            output += le(1, 2) + le(7, 4) + le(amount, 16)
    return output.hex()


def check(args, consumer):
    for name in ("Cargo.toml", "Cargo.lock", "LICENSE.md"):
        shutil.copy2(args.sdk / name, consumer / name)
    shutil.copytree(args.sdk / "crates/avm-contract-sdk", consumer / "crates/avm-contract-sdk")
    relative = Path("scripts/tests/fixtures/mint-burn")
    project = consumer / relative
    shutil.copytree(args.sdk / relative, project, ignore=shutil.ignore_patterns("target"))
    manifest = project / "Cargo.toml"
    executions = args.output / "executions.tsv"
    env = dict(os.environ, AVM_COMBINED_EXECUTION_PATH=str(executions))
    for name, tool in (("CARGO", "cargo"), ("RUSTC", "rustc")):
        env[name] = subprocess.check_output(
            ["rustup", "which", "--toolchain", "1.99.1", tool], text=True
        ).strip()
    with (args.output / "build.log").open("w") as log:
        subprocess.run(
            [args.builder, "build", "--manifest-path", manifest],
            stdout=log, stderr=subprocess.STDOUT, env=env, check=True,
        )
    artifacts = project / "target/avm"
    common = ["--state", args.output / "developer.state", "--wasmtime-profile", args.profile]

    def stand(label, command, *options, status=0):
        result = subprocess.run(
            [str(part) for part in (args.stand, command, *common, *options)],
            capture_output=True, text=True, env=env,
        )
        (args.output / f"{label}.json").write_text(result.stdout)
        (args.output / f"{label}.stderr").write_text(result.stderr)
        assert result.returncode == (2 if status else 0), (label, result.stdout, result.stderr)
        payload = json.loads(result.stdout)
        if status:
            assert payload["status_code"] == status, (label, payload)
        return payload

    def execution(entrypoint, expected):
        row = dict(field.split("=", 1) for field in executions.read_text().splitlines()[-1].split("\t"))
        assert row["entrypoint"] == entrypoint, row
        assert row["output"] == expected, row
        if expected:
            assert row["vm_status"] == "0", row
        return row

    def timing(now):
        return ("--block-time", now, "--created-at", now, "--expire-at", now + 3600,
                "--fuel-fee-shells", 100000)

    init = stand("stand-init", "init", "--dapp-id", "19" * 32)
    owner = init["identities"]["user"]
    owner_bytes = bytes.fromhex(owner)
    time = 1800000000
    deploy = (
        "--wasm", artifacts / "contract.wasm", "--acab", artifacts / "contract.acab",
        "--descriptor", artifacts / "contract.descriptor", "--salt-hex", "6d62",
        "--init-json", "null", "--owner-id", owner, *timing(time),
    )
    address = stand("quote", "deploy", *deploy, "--quote-address")["address"]
    stand("fund", "fund-user", "--address", address, "--shells", 10000000,
          "--extra-currencies", "7:20")
    stand("deploy", "deploy", *deploy)
    deploy_run = execution("init", output_bytes(owner_bytes))

    previous_state = owner
    call_run = None
    cases = (
        (0, "neither", 0), (1, "mint", 59), (2, "burn", 0), (3, "both", 59),
        (4, "failure", 1900), (5, "failure-with-mint", 43),
        (6, "failure-with-burn", 43), (7, "failure-with-both", 43),
        (10, "burn-above-balance", 56),
    )
    for action, label, status in cases:
        time += 10
        expected_state = owner_bytes + bytes([action])
        expected = output_bytes(
            expected_state, mints=25 if action & 1 else 0,
            burns=(100 if action == 10 else 5) if action & 2 else 0,
        )
        if action & 4:
            expected = "" if action != 4 else output_bytes(None, failure=1900)
        stand(label, "call", "--address", address, "--method", "fixture.apply",
              "--args-json", action, "--identity", "user", *timing(time), status=status)
        row = execution("process_message", expected)
        if action == 3:
            call_run = row
        if not status:
            previous_state = expected_state.hex()
        inspected = stand(f"inspect-{label}", "inspect", "--account", address)
        assert inspected["raw_state"] == previous_state, (label, inspected)
        currency = int(inspected["balances"]["7"])
        assert currency == (20 if action < 2 else 15), (label, currency)

    # Enter the wrong export with each real input. Neither call may return effects.
    vectors = args.output / "init-restrictions.jsonl"
    with vectors.open("w") as stream:
        for entrypoint, row in (("process_message", deploy_run), ("init", call_run)):
            print(json.dumps({"entrypoint": entrypoint, "input": row["input"], "output": "",
                              "vm_status": 43, "output_cap": 0, "fuel_budget": 1000000}), file=stream)
    result = subprocess.run(
        [args.stand, "check-contract-tests", "--wasm", artifacts / "contract.wasm",
         "--manifest-path", manifest, "--tests", vectors, "--wasmtime-profile", args.profile],
        capture_output=True, text=True, check=True,
    )
    (args.output / "init-restrictions.json").write_text(result.stdout)
    assert json.loads(result.stdout)["passed"], result.stdout
    shutil.copy2(artifacts / "contract.wasm", args.output / "contract.wasm")
    print(json.dumps({"passed": True, "deployments": 1, "calls": len(cases), "wrong_entrypoints": 2}))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("sdk", "builder", "stand", "profile", "output"):
        parser.add_argument("--" + name, type=lambda path: Path(path).resolve(), required=True)
    args = parser.parse_args()
    args.output.mkdir(parents=True, exist_ok=False)
    with tempfile.TemporaryDirectory(prefix="avm-mint-burn-") as directory:
        check(args, Path(directory))


if __name__ == "__main__":
    main()
