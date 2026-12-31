#!/usr/bin/env python3
"""Build the guest and run the local regression journey with explicit tools.

Rust/Cargo 1.99.1 for the guest build, matching `docs/getting-started.md`.
Builds the two contracts in this workspace -- the production `crowdfund`
contract, and the test-only `payee` fixture the e2e journey deploys for
its forced-accept/forced-reject steps, never used by production itself --
plus the SDK's own `examples/wallet`, which the journey also deploys --
crowdfund declares no `owner_key_offset`, so every business call goes
through a wallet's own `wallet.send`.

The local-stand journey (scripts/e2e.py) deploys, pledges, releases and
refunds for real, through the wallet transport, with every outcome
verified by decoding state and the wallet's own callback event -- never
the outer call's own "ok" status alone.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess

ROOT = Path(__file__).resolve().parents[1]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--sdk", type=Path)
    for name in ("builder", "stand", "profile", "out"):
        parser.add_argument("--" + name, type=Path, required=name == "out")
    args = parser.parse_args()
    if args.sdk:
        args.builder = args.builder or args.sdk / "bin/avm-contract-build"
        args.stand = args.stand or args.sdk / "bin/avm-local-stand"
        args.profile = args.profile or args.sdk / "profiles/wasmtime-release-profile.v1"
    if not all((args.builder, args.stand, args.profile)):
        parser.error("supply --sdk or --builder, --stand and --profile")
    out = args.out.resolve()
    out.mkdir(parents=True, exist_ok=True)
    scratch = out / "tmp"
    scratch.mkdir(exist_ok=True)
    env = os.environ.copy()
    env.update(TMPDIR=str(scratch), TMP=str(scratch), TEMP=str(scratch), CARGO_TARGET_DIR=str(out / "target"))
    runtime = out / "runtime"
    inputs = {}
    for name, source in (("bin/avm-contract-build", args.builder),
                         ("bin/avm-local-stand", args.stand),
                         ("profiles/wasmtime-release-profile.v1", args.profile)):
        source = source.resolve(strict=True)
        target = runtime / name
        target.parent.mkdir(parents=True, exist_ok=True)
        if target.is_symlink():
            target.unlink()
        target.symlink_to(source)
        inputs[name] = {"path": str(source), "sha256": hashlib.sha256(source.read_bytes()).hexdigest()}
    (out / "inputs.json").write_text(json.dumps(inputs, indent=2) + "\n")
    commands = []

    def run(label, command):
        command = [str(item) for item in command]
        result = subprocess.run(command, cwd=ROOT, env=env, text=True, capture_output=True)
        (out / (label + ".log")).write_text(result.stdout + result.stderr)
        commands.append({"label": label, "command": command, "exit_code": result.returncode})
        (out / "commands.json").write_text(json.dumps(commands, indent=2) + "\n")
        if result.returncode:
            raise SystemExit(f"{label} failed; see {out / (label + '.log')}")

    # Native tools (fmt/clippy/native tests) use 1.98.0; only the guest/
    # wasm build and lint need 1.99.1 -- docs/getting-started.md's own
    # line: "The per-command environment selects the guest compiler even
    # when the calling shell or native Cargo test uses Rust 1.98.0.
    # Native runtime tools retain their separate 1.98.0 build identity."
    run("format", ["cargo", "+1.98.0", "fmt", "--all", "--", "--check"])
    run("native-clippy", ["cargo", "+1.98.0", "clippy", "--workspace", "--all-targets", "--locked", "--offline", "--", "-D", "warnings"])
    run("native-tests", ["cargo", "+1.98.0", "test", "--workspace", "--locked", "--offline"])
    run("build-crowdfund", [args.builder, "build", "--manifest-path", ROOT / "contracts/crowdfund/Cargo.toml"])
    # Lint the guest with the arena capacity the builder actually admitted
    # (its own build provenance), the same convention
    # examples/bounty-escrow and examples/revenue-hub use -- the
    # `export_message_contract!` macro does not take an `arena_bytes`
    # parameter (docs/contract-memory.md).
    provenance = (ROOT / "contracts/crowdfund/target/avm-build-provenance.txt").read_text()
    env["AVM_GUEST_ARENA_BYTES"] = next(
        line.removeprefix("arena_bytes: ") for line in provenance.splitlines() if line.startswith("arena_bytes: ")
    )
    run("wasm-clippy-crowdfund", ["cargo", "+1.99.1", "clippy", "-p", "avm-crowdfund", "--target", "wasm32-unknown-unknown", "--locked", "--offline", "--", "-D", "warnings"])
    # Test-only fixture the e2e journey deploys for forced-accept/
    # forced-reject steps -- never used by the production contract itself.
    run("build-payee", [args.builder, "build", "--manifest-path", ROOT / "contracts/payee/Cargo.toml"])
    provenance = (ROOT / "contracts/payee/target/avm-build-provenance.txt").read_text()
    env["AVM_GUEST_ARENA_BYTES"] = next(
        line.removeprefix("arena_bytes: ") for line in provenance.splitlines() if line.startswith("arena_bytes: ")
    )
    run("wasm-clippy-payee", ["cargo", "+1.99.1", "clippy", "-p", "avm-crowdfund-payee", "--target", "wasm32-unknown-unknown", "--locked", "--offline", "--", "-D", "warnings"])
    run("canonical-ids", ["python3", "scripts/sync_ids.py", "--check"])
    run("doc-consistency", ["python3", "scripts/check_docs.py"])
    # The journey also deploys the SDK's own examples/wallet, the
    # transport every business call goes through -- build its own
    # --for-testing artifact triple the same way, no clippy step (it is not
    # part of this workspace; it is the SDK's own example source).
    run("build-wallet", [args.builder, "build", "--manifest-path", ROOT.parent / "wallet/Cargo.toml"])
    run("journey", ["python3", "scripts/e2e.py", "--sdk", runtime, "--output", out / "journey.json"])
    (out / "summary.json").write_text(json.dumps({"status": "PASS", "scope": "local correctness and a real local-stand journey through the wallet transport", "commands": commands, "inputs": inputs}, indent=2) + "\n")
    print("Crowdfund local checks: PASS")


if __name__ == "__main__":
    main()
