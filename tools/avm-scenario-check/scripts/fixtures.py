#!/usr/bin/env python3
# Write redistributable, synthetic wallet quickstart fixtures.
import json
from pathlib import Path

out = Path(__file__).resolve().parents[1] / "examples"
dapp, acc, code, cause, external = (n * 64 for n in "abcdef"[:5])
address = dapp + ":" + acc
sdk = "072352bac1c682505625d60ed6b92ce6618db63c"
src = sdk
scenario = {
    "schema": 1, "source_commit": src, "sdk_commit": sdk,
    "message_address": address, "external_hash": external,
    "callback_address": address, "cause_hash": cause,
    "earliest_time": 1796418975, "latest_time": 1796419000, "expected_status": 0,
    "accounts": [{
        "address": address, "code_hash": code,
        "balances": [{
            "ecc": 2, "min_before": "11000000", "max_before": "11000000",
            "min_after": "10800000", "max_after": "11000000",
        }],
    }],
}
def state(lt, amount):
    return {"account_id": acc, "state": "active", "code_hash": code, "last_trans_lt": lt, "balances": {"2": amount}}
evidence = {
    "schema": 1, "network": "shellnet", "source_commit": src, "sdk_commit": sdk,
    "submission": {"address": address, "outcome": {"message_hash": external, "status": "consumed"}},
    "accounts": [{"address": address, "before": state(400, "11000000"), "after": state(410, "10899852")}],
    "events": [{
        "src_dapp_id": dapp, "src_account": acc, "event_name": "wallet.callback", "kind": "EXTERNAL",
        "event_class": "11220642207492267559", "chain_order": "1" * 89, "time": 1796418979,
        "topics": [cause], "fields": [{"name": "status_code", "type": "u64", "value": "0"}],
    }],
}
for name, data in [("wallet-scenario.json", scenario), ("wallet-evidence.json", evidence)]:
    (out / name).write_text(json.dumps(data, indent=2) + "\n")
