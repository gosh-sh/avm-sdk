#!/usr/bin/env python3
"""Exercise example initializers, binds and callback delivery on external deploys."""
import argparse
import json
import os
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile

import blake3

from packaged_lifecycle import Journey, read_accounts, u32


def origins(*addresses):
    pairs = [address.split(":") for address in addresses]
    assert all(dapp == account for dapp, account in pairs), pairs
    assert len({dapp for dapp, _ in pairs}) == len(pairs), pairs


def revenue(sdk, work, case):
    api = runpy.run_path(str(sdk / "examples/revenue-hub/scripts/e2e.py"))
    stand = api["Stand"](sdk, work)
    identities = stand.command("init", dapp_id="11" * 32)["identities"]
    owner = identities["developer"]
    audit = stand.deploy("audit", "audit", bytes([3]), owner_id=owner)
    audit_args = api["receiver_config"](audit, 0)
    if case == "revenue-receiver":
        receiver = stand.deploy("receiver", "receiver", audit_args, owner_id=owner)
        origins(audit, receiver)
        state = bytes.fromhex(stand.call(receiver, "hub.receiver.status")["raw_state"])
        assert state[32:96] == api["address_bytes"](audit)
        return
    # The legacy constructor lets these independent tests get past receiver
    # init on 0.6.7. The full Revenue Hub journey uses full addresses end to end.
    receivers = [stand.deploy("receiver", f"receiver-{index}",
                              bytes(32) + api["receiver_config"](audit, index)[32:], owner_id=owner)
                 for index in range(3)]
    origins(audit, *receivers)
    if case == "revenue-audit":
        address = api["address_bytes"](receivers[0])
        bound = stand.call(audit, "hub.audit.bind", bytes([0]) + address)
        assert bytes.fromhex(bound["raw_state"])[68:132] == address
        return
    roles = ("developer", "package-owner", "user")
    wallets = [stand.wallet(role, role, identities[role.replace("-", "_")]) for role in roles]
    args = api["vault_config"](wallets, receivers)
    if case == "revenue-vault":
        vault = stand.deploy("vault", "vault", args, owner_id=owner)
        origins(vault, *wallets, *receivers)
        status = stand.send(vault, "hub.vault.status")
        assert bytes.fromhex(status["raw_state"])[:len(args)] == args
    else:
        legacy = bytearray(args)
        for index in range(3):
            offset = 288 + 136 * index
            legacy[offset:offset + 32] = bytes(32)
        vault = stand.deploy("vault", "vault", legacy, owner_id=owner)
        origins(vault, receivers[0])
        address = api["address_bytes"](vault)
        bound = stand.call(receivers[0], "hub.receiver.bind", address)
        assert bytes.fromhex(bound["raw_state"])[96:160] == address


def vesting(sdk, work, case):
    api = runpy.run_path(str(sdk / "examples/vesting-streams/scripts/e2e.py"))
    stand = api["Stand"](sdk, work)
    identities = stand.command("init", dapp_id="11" * 32)["identities"]
    owner = identities["developer"]
    roles = ("developer", "package-owner", "user")
    wallets = [stand.wallet(role, identities[role.replace("-", "_")]) for role in roles]
    recipients = [[stand.deploy("receiver", f"receiver-{index}-{lane}", bytes([lane, index]), owner_id=owner)
                   for lane in range(2)] for index in range(3)]
    peers = [address for pair in recipients for address in pair]
    origins(*wallets, *peers)
    args = api["config"](owner, wallets[0], wallets, recipients)
    if case == "vesting-init":
        vault = stand.deploy("vesting", "vesting", args, owner_id=owner)
        origins(vault, *peers)
        status = stand.call(vault, "stream.vesting.status")
        assert bytes.fromhex(status["raw_state"])[:len(args)] == args
    else:
        # Keep bind independently observable when the old vesting init rejects
        # full peers. The full vesting journey uses full addresses throughout.
        legacy = bytearray(args)
        for index in range(3):
            for lane in range(2):
                offset = 184 + 232 * index + 64 * lane
                legacy[offset:offset + 32] = bytes(32)
        vault = stand.deploy("vesting", "vesting", legacy, owner_id=owner)
        origins(vault, recipients[0][0])
        address = api["address_bytes"](vault)
        bound = stand.call(recipients[0][0], "stream.receiver.bind", address)
        assert bytes.fromhex(bound["raw_state"])[32:96] == address


class WholeShellJourney(Journey):
    """The same journey with amounts in whole SHELL, enough under AVM 1.1 and 1.2."""

    def __init__(self, sdk, work, label, avm_version):
        super().__init__(sdk, work, label, source=True)
        self.avm_version = avm_version

    def run(self, command, expected=0, **options):
        for name in ("shells", "fuel_fee_shells"):
            if name in options:
                options[name] *= 1_000_000_000
        return super().run(command, expected, avm_version=self.avm_version, **options)


def paid_forward(sdk, work, avm_version):
    """contract-a-v1 pays a message without a callback to another DApp."""
    journey = WholeShellJourney(sdk, work, "paid-forward", avm_version)
    journey.run("init", dapp_id="11" * 32)
    sender = journey.deploy("contract-a-v1", funding_extra="0:100,7:40")
    receiver = journey.deploy("contract-batch-patch")
    origins(sender, receiver)
    body = (bytes.fromhex(receiver.replace(":", ""))
            + blake3.blake3(b"causal.batch.patch").digest()[:8] + bytes(8))
    journey.call(sender, "causal.a.forward", "0x" + body.hex())
    received = read_accounts(journey.state)[0][receiver]["data"]
    assert int.from_bytes(received[4:12], "little") == 1, "external receiver did not get the paid forward"


def paid_callback(sdk, work, avm_version, example):
    journey = WholeShellJourney(sdk, work, "paid-callback", avm_version)
    journey.run("init", dapp_id="11" * 32)
    sender = journey.deploy(example, funding_extra="0:100,7:40")
    receiver = journey.deploy("contract-b")
    origins(sender, receiver)
    body = (bytes.fromhex(receiver.replace(":", ""))
            + blake3.blake3(b"causal.b.receive").digest()[:8]
            + blake3.blake3(b"causal.a.callback").digest()[:8])
    journey.call(sender, "causal.a.forward", "0x" + body.hex())
    accounts, _ = read_accounts(journey.state)
    received, sent = (accounts[address]["data"] for address in (receiver, sender))
    assert int.from_bytes(received[:8], "little") == 1, "external receiver did not get the paid forward"
    assert int.from_bytes(sent[8:16], "little") == 1, "sender did not receive a callback"
    assert u32(sent, 16) == 0 and sent[24:40] == bytes([0x99]) * 16


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--sdk", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--optimizer", type=Path, required=True)
    args = parser.parse_args()
    sdk = args.sdk.resolve()
    output = args.output.resolve()
    builder = sdk / "bin/avm-contract-build"
    projects = ["wallet", "contract-a-v1", "contract-a-v2", "contract-b", "contract-batch-patch"]
    projects.extend(f"{example}/contracts/{contract}" for example, contracts in
                    (("revenue-hub", ("audit", "receiver", "vault")),
                     ("vesting-streams", ("receiver", "vesting"))) for contract in contracts)
    output.parent.mkdir(parents=True, exist_ok=True)
    for project in projects:
        environment = os.environ.copy()
        if project.startswith("vesting-streams/"):
            environment.update(CARGO_PROFILE_RELEASE_OPT_LEVEL="s", CARGO_PROFILE_RELEASE_LTO="true",
                               CARGO_PROFILE_RELEASE_CODEGEN_UNITS="1", CARGO_PROFILE_RELEASE_STRIP="symbols")
        subprocess.run([builder, "build", "--manifest-path", sdk / "examples" / project / "Cargo.toml"],
                       env=environment, check=True)
    for example, output_flag in (("revenue-hub", "--out"), ("vesting-streams", "--output")):
        subprocess.run([sys.executable, "-B", sdk / "examples" / example / "scripts/optimize.py",
                        "--wasm-opt", args.optimizer.resolve(), output_flag,
                        output.with_name(f"{output.stem}-{example}-optimization.json")], check=True)
    results = {}
    cases = {"revenue-vault": revenue, "revenue-receiver": revenue, "revenue-audit": revenue,
             "revenue-receiver-bind": revenue, "vesting-init": vesting, "vesting-receiver": vesting,
             "paid-callback": (paid_callback, "1.1", "contract-a-v1"),
             "paid-callback-1.2": (paid_callback, "1.2", "contract-a-v1"),
             "paid-callback-v2": (paid_callback, "1.1", "contract-a-v2"),
             "paid-callback-v2-1.2": (paid_callback, "1.2", "contract-a-v2"),
             "paid-forward": (paid_forward, "1.1"),
             "paid-forward-1.2": (paid_forward, "1.2")}
    for case, test in cases.items():
        try:
            with tempfile.TemporaryDirectory(prefix=f"avm-{case}-") as work:
                if isinstance(test, tuple):
                    test[0](sdk, Path(work), *test[1:])
                else:
                    test(sdk, Path(work), case)
        except (AssertionError, KeyError) as error:
            results[case] = {"passed": False, "error": str(error)}
        else:
            results[case] = {"passed": True}
    output.write_text(json.dumps(results, indent=2) + "\n")
    for case, result in results.items():
        print(case, "PASS" if result["passed"] else "FAIL")
    return 0 if all(row["passed"] for row in results.values()) else 1


if __name__ == "__main__":
    raise SystemExit(main())
