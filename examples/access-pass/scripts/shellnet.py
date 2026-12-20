#!/usr/bin/env python3
"""Opt-in live validation; only fresh Shellnet accounts and faucet test SHELL."""
import argparse
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import re
import secrets
import subprocess
import sys
import time

ROOT = Path(__file__).resolve().parents[1]
WALLET = ROOT.parent / "wallet"
MINTER_ID = "51f87c509122d9596d67f96e05f84bfdeb506ffa7cd70426a2d9109be3409896"
MINTER = f"{MINTER_ID}:{MINTER_ID}"
READER = "https://shellnet.ackinacki.org"
SHELLS = 10_000_000
FUEL = 100_000
PASS_SIZE = 728

def require(test, message):
    if not test:
        raise RuntimeError(message)

def le(value, width):
    return int(value).to_bytes(width, "little")

def address_bytes(address):
    require(bool(re.fullmatch(r"[a-f0-9]{64}:[a-f0-9]{64}", address)), "Invalid full address")
    return bytes.fromhex(address.replace(":", ""))

def grant(address, scope, ttl):
    return address_bytes(address) + bytes([scope]) + le(ttl, 4)

def action(scope, generation, marker):
    return bytes([scope]) + le(generation, 8) + bytes([marker]) * 32

def keyed_method(name):
    import blake3
    return int.from_bytes(blake3.blake3(name.encode()).digest()[:8], "little")

def wallet_payload(address, method, data, fuel=FUEL):
    return address_bytes(address) + le(keyed_method(method), 8) + le(fuel, 16) + bytes([1, 0]) + data

def pass_state(data):
    raw = bytes.fromhex(data.removeprefix("0x"))
    require(len(raw) == PASS_SIZE, "Expected Access Pass state layout")
    slots = []
    for pos in range(88, PASS_SIZE, 80):
        row = raw[pos:pos + 80]
        if row[:64] != bytes(64):
            slots.append({"address": row[:32].hex() + ":" + row[32:64].hex(),
                          "generation": int.from_bytes(row[64:72], "little"),
                          "expires": int.from_bytes(row[72:76], "little"),
                          "scope": row[76]})
    return {"generation": int.from_bytes(raw[32:40], "little"),
            "count": int.from_bytes(raw[40:48], "little"), "last_digest": raw[48:80].hex(),
            "last_scope": raw[80], "slots": slots}

def encoded(value):
    return f"0x{value.hex()}" if isinstance(value, bytes) else value

class Live:
    def __init__(self, sdk, endpoint, work):
        self.binary = sdk / "bin/avm-local-stand"
        self.profile = sdk / "profiles/wasmtime-release-profile.v1"
        self.endpoint, self.work = endpoint, work
        self.report = {"status": "INCOMPLETE", "network": "Acki Nacki Shellnet",
                       "sdk_version": "0.6.8", "assets": "Disposable keys; faucet test SHELL only.",
                       "components": {}, "steps": [],
                       "evidence_limit": "Block Manager readback and wallet callback; no independent inclusion proof."}
        self.save()

    def save(self):
        (self.work / "evidence.json").write_text(json.dumps(self.report, indent=2) + "\n")

    def cmd(self, argv, name=None):
        p = subprocess.run(list(map(str, argv)), capture_output=True, text=True, timeout=100)
        if name:
            (self.work / f"{name}.raw.json").write_text(p.stdout)
            if p.stderr:
                (self.work / f"{name}.stderr.log").write_text(p.stderr)
        if p.returncode:
            raise RuntimeError(f"{name or 'reader'} returned {p.returncode}; no automatic resubmission")
        return json.loads(p.stdout)

    def cli(self, op, name, *options):
        return self.cmd([self.binary, op, "--endpoint", self.endpoint, "--wasmtime-profile", self.profile, *options], name)

    def read(self, *args):
        return self.cmd([sys.executable, "-I", WALLET / "shellnet_read.py", *args])

    def account(self, address):
        return self.read("account", READER, address)

    def poll(self, fn, predicate, label, seconds=100):
        end = time.monotonic() + seconds
        while time.monotonic() < end:
            try:
                result = fn()
            except (RuntimeError, ValueError, subprocess.SubprocessError):
                time.sleep(4)
                continue
            if predicate(result):
                return result
            time.sleep(4)
        raise RuntimeError(f"{label}: no conclusive readback; no resubmission")

    @staticmethod
    def outcome(value):
        result = value.get("outcome", {})
        require(result.get("status") == "consumed",
                f"Expected consumed outcome, observed {result.get('status')}")
        return {"message_hash": result.get("message_hash"), "status": result["status"]}

    def call(self, key, label, address, acab, method, value):
        return self.outcome(self.cli("network-call", label, "--key", key, "--address", address,
                                     "--acab", acab, "--method", method, "--args-json",
                                     json.dumps(encoded(value)), "--fuel-fee-shells", FUEL))

    def fund(self, key, label, address):
        return self.call(key, label, MINTER, WALLET / "shellnet-shell-minter.acab",
                         "shellnet.mint", {"destination": address, "amount": SHELLS,
                         "fuel_fee_shells": 1, "method_id": keyed_method("wallet.receive")})

    def deploy(self, role, artifact, key, package=None):
        options = ["--key", key, "--wasm", artifact / "contract.wasm", "--acab", artifact / "contract.acab",
                   "--descriptor", artifact / "contract.descriptor", "--salt-hex", secrets.token_hex(4),
                   "--init-json", "null", "--fuel-fee-shells", FUEL]
        options += ["--package-owner-key", package] if package else ["--committed"]
        quoted = self.cli("network-deploy", role + "-quote", *options, "--quote-address")
        address = quoted["address"]
        address_bytes(address)
        require(self.account(address).get("state") == "absent", f"{role} is not a fresh address")
        mint = self.fund(key, role + "-mint", address)
        self.poll(lambda: self.account(address),
                  lambda j: int((j.get("balances") or {}).get("2", 0)) >= SHELLS, role + " faucet")
        receipt = self.outcome(self.cli("network-deploy", role + "-deploy", *options))
        ready = self.poll(lambda: self.account(address),
                          lambda j: j.get("state") == "active" and j.get("code_hash") == quoted["code_hash"],
                          role + " deployment", 360 if package else 120)
        return role, {"address": address, "code_hash": ready["code_hash"], "mint": mint, "deploy": receipt}

    def state(self, address):
        return pass_state(self.account(address)["data"])

    def transition(self, key, label, app, method, body, expected):
        before = self.state(app)
        receipt = self.call(key, label, app, ROOT / "target/avm/contract.acab", method, body)
        after = self.poll(lambda: self.state(app), expected, label)
        self.report["steps"].append({"label": label, "external": receipt, "before": before, "after": after})
        self.save()
        print(label, "confirmed", flush=True)
        return after

    def perform(self, key, label, wallet, app, body, status, expected_count):
        before = self.state(app)
        cursor = self.read("cursor", READER, wallet, "wallet.callback")
        args = [cursor] if cursor else []
        receipt = self.call(key, label, wallet, WALLET / "target/avm/contract.acab",
                            "wallet.send", wallet_payload(app, "pass.perform", body))
        events = self.poll(lambda: self.read("events", READER, wallet, "wallet.callback", *args),
                           bool, label + " callback")
        require(len(events) == 1, f"{label}: ambiguous callback attribution")
        event = events[0]
        codes = [v["value"] for v in event["fields"] if v["name"] == "status_code"]
        require([int(v) for v in codes] == [status], f"{label}: different callback status {codes}")
        after = self.poll(lambda: self.state(app), lambda s: s["count"] == expected_count, label + " state")
        if status:
            require(after == before, f"{label}: a rejected action changed contract state")
        else:
            require(after["last_digest"] == body[9:].hex() and after["last_scope"] == body[0],
                    f"{label}: wrong committed action")
        self.report["steps"].append({"label": label, "external": receipt, "callback_status": status,
            "callback_event": {k: event.get(k) for k in ("chain_order", "topics", "time")},
            "before": before, "after": after})
        self.save()
        print(label, "confirmed", flush=True)

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--sdk", type=Path, required=True)
    parser.add_argument("--work", type=Path, required=True, help="New private scratch directory.")
    parser.add_argument("--endpoint", default="http://94.156.178.12:8602")
    parser.add_argument("--apply", action="store_true", help="Submit the bounded Shellnet scenario.")
    a = parser.parse_args()
    require(a.apply, "No network writes without --apply")
    require(bool(re.fullmatch(r"http://(?:94\.156\.178\.12:8602|127\.0\.0\.1:[0-9]{1,5})", a.endpoint)),
            "Only the published Shellnet node or an explicit local transport is allowed")
    work = a.work.resolve()
    os.umask(0o077)
    work.mkdir(mode=0o700, parents=True, exist_ok=False)
    keys = [work / f"{role}.key" for role in ("admin", "wallet", "package")]
    for path in keys:
        path.write_text(secrets.token_hex(32) + "\n")
    admin, member, package = keys
    live = Live(a.sdk.resolve(), a.endpoint, work)
    try:
        # Serialized writes avoid concurrent minter calls; both accounts are funded
        # only from the public test minter. The wallet code is upstream's existing code.
        for args in [("wallet", WALLET / "target/avm", member),
                     ("access-pass", ROOT / "target/avm", admin, package)]:
            role, comp = live.deploy(*args)
            live.report["components"][role] = comp
            live.save()
            print(role, "active", flush=True)
        wallet, app = [live.report["components"][k]["address"] for k in ("wallet", "access-pass")]
        require(wallet.split(":")[0] != app.split(":")[0], "Expected two DApps")
        first = live.transition(admin, "grant", app, "pass.grant", grant(wallet, 1, 120),
                                lambda s: len(s["slots"]) == 1 and s["slots"][0]["address"] == wallet)
        slot = first["slots"][0]
        live.perform(member, "active-pass", wallet, app, action(1, slot["generation"], 17), 0, 1)
        # Revoke while active, then confirm a paid cross-DApp call is rejected.
        live.transition(admin, "revoke", app, "pass.revoke", address_bytes(wallet) + le(slot["generation"], 8),
                        lambda s: s["slots"] == [])
        live.perform(member, "revoked-pass", wallet, app, action(1, slot["generation"], 18), 2304, 1)
        current = live.transition(admin, "short-grant", app, "pass.grant", grant(wallet, 1, 1),
                                  lambda s: len(s["slots"]) == 1 and s["generation"] > slot["generation"])
        # Positive expiration follows receiver block time, never sender clock.
        time.sleep(8)
        live.perform(member, "expired-pass", wallet, app, action(1, current["generation"], 19), 2305, 1)
        live.report["status"] = "PASS"
    except (RuntimeError, OSError, ValueError, subprocess.SubprocessError, KeyError) as err:
        live.report["reason"] = str(err)
        print(str(err), file=sys.stderr)
        return 2
    finally:
        live.report["checked_utc"] = datetime.now(timezone.utc).isoformat()
        live.save()
    return 0

if __name__ == "__main__":
    sys.exit(main())
