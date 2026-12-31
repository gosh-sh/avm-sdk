#!/usr/bin/env python3
"""Read only public Shellnet state, plus a user-supplied receipt and before snapshot."""
import argparse
import json
import re
import subprocess
import sys
import urllib.request
from pathlib import Path

READER = "https://shellnet.ackinacki.org"
LIMIT = 8 * 1024 * 1024
ADDRESS = re.compile(r"[a-f0-9]{64}:[a-f0-9]{64}")


def load(path):
    with path.open("rb") as f:
        data = f.read(LIMIT + 1)
    if len(data) > LIMIT:
        raise ValueError(f"{path.name}: oversized input")
    return json.loads(data)


def account(reader, address):
    if not ADDRESS.fullmatch(address):
        raise ValueError("invalid AVM address")
    data = subprocess.run(
        [sys.executable, "-I", str(reader), "account", READER, address],
        timeout=45, capture_output=True, check=True,
    ).stdout
    if len(data) > LIMIT:
        raise ValueError("account response exceeds limit")
    state = json.loads(data)
    # Exclude raw account state and any fields unnecessary for these assertions.
    return {k: state[k] for k in ("account_id", "state", "code_hash", "last_trans_lt", "balances") if k in state}


def callbacks(s):
    dapp, acct = s["callback_address"].split(":")
    if not ADDRESS.fullmatch(s["callback_address"]):
        raise ValueError("invalid AVM callback address")
    lo, hi = s["earliest_time"], s["latest_time"]
    if type(lo) is not int or type(hi) is not int or not 0 <= lo <= hi < 2**32:
        raise ValueError("invalid time filter")
    query = '''query($dapp: String, $account: String, $after: String) {
      blockchain { avm_events(src_dapp_id: $dapp, src_account: $account,
        event_name: "wallet.callback", first: 50, after: $after, time_from: %i, time_to: %i) {
        pageInfo { hasNextPage endCursor }
        edges { node { chain_order time kind event_name event_class src_dapp_id src_account topics fields {name type value} } }
      } }
    }''' % (lo, hi)
    cursor = None
    found = []
    for _ in range(10):
        body = json.dumps({"query": query, "variables": {"dapp": dapp, "account": acct, "after": cursor}}).encode()
        request = urllib.request.Request(READER + "/graphql", data=body, headers={
            "Content-Type": "application/json", "User-Agent": "avm-scenario-check/0.1",
        })
        with urllib.request.urlopen(request, timeout=15) as result:
            data = result.read(LIMIT + 1)
        if len(data) > LIMIT:
            raise ValueError("GraphQL response exceeds limit")
        response = json.loads(data)
        if response.get("errors"):
            raise ValueError("GraphQL returned errors")
        page = response["data"]["blockchain"]["avm_events"]
        for edge in page["edges"]:
            e = edge["node"]
            if (e["src_dapp_id"], e["src_account"], e["event_name"]) != (dapp, acct, "wallet.callback"):
                raise ValueError("GraphQL returned wrong event source")
            if not isinstance(e["chain_order"], str) or (cursor is not None and e["chain_order"] <= cursor):
                raise ValueError("GraphQL page is unordered")
            cursor = e["chain_order"]
            if s["cause_hash"] in e["topics"]:
                found.append(e)
        if not page["pageInfo"]["hasNextPage"]:
            return found
        if not page["edges"] or cursor != page["pageInfo"]["endCursor"]:
            raise ValueError("GraphQL cursor did not advance")
    raise ValueError("callback query exceeded ten pages; shorten the time window")


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("mode", choices=["before", "collect"])
    p.add_argument("scenario", type=Path)
    p.add_argument("--sdk-reader", required=True, type=Path)
    p.add_argument("--before", type=Path)
    p.add_argument("--receipt", type=Path)
    a = p.parse_args()
    s = load(a.scenario)
    addresses = [x["address"] for x in s["accounts"]]
    if not 1 <= len(addresses) <= 16 or len(set(addresses)) != len(addresses):
        raise ValueError("expected 1 to 16 distinct addresses in scenario")
    if a.mode == "before":
        print(json.dumps({addr: account(a.sdk_reader, addr) for addr in addresses}, indent=2))
        return
    if a.before is None or a.receipt is None:
        p.error("collect requires both --before and --receipt")
    before = load(a.before)
    receipt = load(a.receipt)
    report = {
        "schema": 1, "network": "shellnet", "source_commit": s["source_commit"], "sdk_commit": s["sdk_commit"],
        "submission": {
            "address": receipt["address"],
            "outcome": {k: receipt["outcome"].get(k) for k in ("status", "message_hash")},
        },
        "accounts": [], "events": [],
    }
    # Preserve missing observations instead of silently turning collection errors into success.
    for addr in addresses:
        item = {"address": addr, "before": before.get(addr)}
        try:
            item["after"] = account(a.sdk_reader, addr)
        except (ValueError, KeyError, OSError, subprocess.SubprocessError) as e:
            print(f"Account collection unavailable: {addr} ({type(e).__name__})", file=sys.stderr)
        report["accounts"].append(item)
    try:
        report["events"] = callbacks(s)
    except (ValueError, KeyError, OSError) as e:
        print(f"Callback collection unavailable ({type(e).__name__})", file=sys.stderr)
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
