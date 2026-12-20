#!/usr/bin/env python3
"""Replay a synthetic two-DApp Access Pass scenario on the official local stand."""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import tempfile

from shellnet import action, address_bytes, encoded, grant, le, pass_state, wallet_payload, ROOT, WALLET

def require(test, message):
    if not test:
        raise RuntimeError(message)

class Stand:
    def __init__(self, path, sdk):
        manifest = json.loads((sdk / "BUILD-MANIFEST.json").read_text())
        self.sdk_version = manifest.get("bundle_version")
        require(isinstance(self.sdk_version, str) and bool(self.sdk_version), "SDK bundle version missing")
        self.state_path = path / "journey.state"
        self.common = ["--state", self.state_path, "--wasmtime-profile", sdk / "profiles/wasmtime-release-profile.v1"]
        self.exe = sdk / "bin/avm-local-stand"
        self.now = 1800000000
        self.checks = []
        self.mem = path / "memory.jsonl"
    def run(self, cmd, expected=None, **options):
        argv = [self.exe, cmd, *self.common]
        for k, v in options.items():
            argv.append("--" + k.replace("_", "-"))
            if v is not True:
                argv.append(v)
        import os
        environment = os.environ.copy()
        environment["AVM_MEMORY_REPORT"] = str(self.mem)
        proc = subprocess.run(list(map(str, argv)), text=True, capture_output=True, timeout=40, env=environment)
        result = json.loads(proc.stdout)
        if expected is not None:
            require(proc.returncode == expected, f"{cmd}: unexpected exit {proc.returncode}: {result.get('error')} / {result.get('status_code')} {result.get('detail')}")
        return result
    def timing(self):
        self.now += 1
        return dict(block_time=self.now, created_at=self.now, expire_at=self.now + 3600, fuel_fee_shells=10000)
    def deploy(self, role, owner, artifact, salt):
        options = dict(wasm=artifact / "contract.wasm", acab=artifact / "contract.acab",
                       descriptor=artifact / "contract.descriptor", salt_hex=salt.encode().hex(),
                       owner_id=owner, init_json="null", **self.timing())
        quote = self.run("deploy", 0, quote_address=True, **options)
        require(quote.get("quoted") is True, "deploy quote absent")
        addr = quote["address"]
        self.run("fund-user", 0, address=addr, shells=100_000_000)
        self.run("deploy", 0, **options)
        self.checks.append({"case": f"deploy {role}", "address": addr})
        return addr
    def state(self, address):
        return pass_state(self.run("inspect", 0, account=address)["raw_state"])
    def call(self, identity, address, method, body, expected=None):
        return self.run("call", expected, address=address, method=method,
                        args_json=json.dumps(encoded(body)), identity=identity, extra_currencies="", **self.timing())
    def perform(self, identity, wallet, app, body, code, label):
        before = self.state(app)
        evt = self.run("events", 0)
        self.call(identity, wallet, "wallet.send", wallet_payload(app, "pass.perform", body), 0)
        events = [bytes.fromhex(x) for x in self.run("events", 0)["events"][evt["count"]:]]
        observed = []
        for event in events:
            if b"wallet.callback" in event:
                pos = event.index(b"status_code") + len(b"status_code") + 13
                observed.append(int.from_bytes(event[pos:pos + 8], "little"))
        require(observed == [code], f"{label}: expected callback [{code}], observed {observed}")
        after = self.state(app)
        if code:
            require(before == after, label + ": rejected action mutated state")
        else:
            require(after["count"] == before["count"] + 1 and after["last_digest"] == body[9:].hex()
                    and after["last_scope"] == body[0], label + ": action not recorded exactly once")
        self.checks.append({"case": label, "callback_status": code, "block_time": self.now,
                            "actions_before": before["count"], "actions_after": after["count"]})
    def main(self):
        keys = self.run("init", 0, dapp_id="11" * 32)["identities"]
        app = self.deploy("Access Pass", keys["developer"], ROOT / "target/avm", "access")
        wallet = self.deploy("member wallet", keys["user"], WALLET / "target/avm", "member")
        require(app.split(":")[0] != wallet.split(":")[0], "not distinct DApps")
        r = self.call("user", app, "pass.grant", grant(wallet, 1, 25))
        require("AccountKeyNotAllowed" in json.dumps(r) and self.state(app)["generation"] == 0,
                "foreign external signer rejected without state change")
        self.checks.append({"case": "foreign signer", "outcome": "AccountKeyNotAllowed"})
        self.perform("user", wallet, app, action(1, 1, 13), 2304, "ungranted wallet")
        self.call("developer", app, "pass.grant", grant(wallet, 1, 25), 0)
        state = self.state(app)
        require(state["slots"] == [{"address": wallet, "generation": 1, "expires": self.now + 25, "scope": 1}],
                "exact grant state")
        self.perform("user", wallet, app, action(1, 1, 11), 0, "active pass")
        self.perform("user", wallet, app, action(2, 1, 12), 2306, "wrong scope")
        self.now = state["slots"][0]["expires"] - 1
        self.perform("user", wallet, app, action(1, 1, 14), 2305, "exact expiration boundary")
        self.call("developer", app, "pass.grant", grant(wallet, 3, 25), 0)
        self.perform("user", wallet, app, action(1, 1, 15), 2307, "superseded generation")
        self.perform("user", wallet, app, action(2, 2, 16), 0, "renewed pass with second scope")
        self.call("developer", app, "pass.revoke", address_bytes(wallet) + le(2, 8), 0)
        require(self.state(app)["slots"] == [], "revocation cleared slot")
        self.perform("user", wallet, app, action(2, 2, 17), 2304, "revoked pass")
        observed = self.run("inspect", 0)
        replay = self.run("replay", 0)
        for field in ("account_state_root", "registry_root", "accepted_input_count", "cumulative_fee_shells"):
            require(replay[field] == observed[field], "replay field " + field)
        require(observed["queue"]["message_count"] == 0, "queue not drained")
        captures = [json.loads(row) for row in self.mem.read_text().splitlines()]
        require(all(row["complete"] is True for row in captures), "incomplete memory observations")
        wasm = (ROOT / "target/avm/contract.wasm").read_bytes()
        from blake3 import blake3
        contract_runs = [run for row in captures for run in row["runs"] if run["code_hash"] == blake3(wasm).hexdigest()]
        require(contract_runs and not any(r["rejected_growths"] for r in contract_runs), "no complete contract memory qualification")
        return {"status": "PASS", "scope": "local stand, synthetic assets",
                "sdk": self.sdk_version, "wasm_bytes": len(wasm), "wasm_sha256": hashlib.sha256(wasm).hexdigest(),
                "checks": self.checks, "end_state": self.state(app),
                "accepted_replay_inputs": replay["accepted_input_count"],
                "memory": {"observations": len(contract_runs), "peak_bytes": max(r["peak_bytes"] for r in contract_runs)}}

if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--sdk", type=Path, required=True)
    p.add_argument("--out", type=Path, required=True)
    a = p.parse_args()
    with tempfile.TemporaryDirectory(prefix="access-pass-local-") as work:
        result = Stand(Path(work), a.sdk.resolve()).main()
    a.out.write_text(json.dumps(result, indent=2) + "\n")
    print("AVM Access Pass local stand: PASS")
