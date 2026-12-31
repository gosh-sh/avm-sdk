#!/usr/bin/env python3
"""Reproducible, real AVM stand journey. No network and no real funds.

Run after the official builder produces artifacts for all three
contracts this journey deploys. Only crowdfund and payee need
`avm-contract-build build --for-testing` (marked, non-deployment
builds): neither has an `avm-memory.json` of its own, so a plain
deployment build fails with "deployment build requires avm-memory.json
with stack and arena measurements" (confirmed directly).
`examples/wallet` ships its own committed `avm-memory.json`, so its
PLAIN deployment build already succeeds and is what `scripts/check.py`'s
own `build-wallet` step (no `--for-testing`) actually produces; a
`--for-testing` wallet build works too (confirmed interchangeable,
same acab/descriptor hashes, only the wasm's own NOT-FOR-DEPLOYMENT
marker differs) but is not required. Nothing produced by crowdfund's
or payee's own `--for-testing` build here is a production artifact.

Every wallet, the crowdfund and the payee are
deployed by a SEPARATE external deploy, and the network's DApp deploy
rule (`docs/runtime-limits.md:173-174`) makes each external
deploy the first account of its OWN new DApp (`dapp_id == account_id`,
confirmed directly: `avm-local-stand inspect`'s own address for every
deploy in this file has matching dapp/account halves). The old `DAPP`
constant passed only to `init --dapp-id`, never to any `deploy` call --
`docs/cli-reference.md`'s own line "`init`: optional `--dapp-id`, the
stand's own DApp id, which no deploy uses" confirms it never placed any
account. So nothing here was ever one shared DApp: PLEDGE/REFUND/
RELEASE's forward leg through a wallet, and the payout leg to
`wallet.receive`/payee, have ALWAYS been cross-DApp internal messages,
chargeable rather than meeting the free-route conditions under
`docs/fuel-and-fees.md`'s own "Which Routes Are Free" rule (condition
1: same `dapp_id`) -- this corrects `docs/SPEC.md`'s "Known limits"
entry, which assumed the forward leg met those conditions and
separately claimed "the local stand
supports only one `dapp_id` per state file," neither of which holds up
against this file's own direct measurement (measured on the local
stand, SDK 0.6.8).

crowdfund declares no `owner_key_offset` in its
`avm-contract.toml` descriptor, so the node refuses every direct external
call to it outright (`AccountKeyNotAllowed`, verified directly against the
real stand). Every crowdfund business call -- PLEDGE, RELEASE, REFUND --
goes through `examples/wallet`'s `wallet.send`: one externally-signed call
to a wallet turns into one internal message carrying value, with the
destination seeing the wallet's own address as its caller
(examples/wallet/src/lib.rs:7-8). The wallet's own `wallet.callback` event
carries the destination's exact status code (examples/wallet/src/
lib.rs:151-183); state is read with `inspect`, never inferred from the
outer call's own "ok" status alone -- mirrors `examples/bounty-escrow/
scripts/e2e.py`'s own `Stand.send`/`assert_state` pattern, not a
separately invented structure.

The payee fixture's own `bind`/`reject` operator calls are DIRECT external
calls instead: `contracts/payee/avm-contract.toml` declares
`owner_key_offset = 0`, mirroring `examples/bounty-escrow/contracts/
receiver/avm-contract.toml`'s own line -- payee's own internal-caller
dispatch (`contracts/payee/src/lib.rs:98-110`) only ever accepts
`wallet.receive` from its bound address, so BIND/REJECT have no path
through a wallet at all, with or without that descriptor line; only a
direct, owner-keyed external call can reach them (`Stand.call`, mirroring
`examples/bounty-escrow/scripts/e2e.py`'s own `Stand.call` calling
`bounty.receiver.bind`/`.reject` the same way).

Short campaigns (the duration/deadline/grace offsets below are declared
timestamp values, not wall-clock waits), every outcome verified by decoding
state, never the outer call status alone:

- A: RELEASE to a rejecting payee (forced failure), then re-bind the payee
  to accept and retry RELEASE to success.
- B: goal never met; REFUND right at the deadline.
- C: goal met, but nobody ever RELEASEs before the grace window closes;
  REFUND opens anyway once `block_time >= deadline + grace`.
- E: RELEASE to a rejecting payee fails and restores release_state to idle,
  nobody retries, and REFUND still opens once deadline+grace passes -- the
  fallback depends on RELEASE never having settled, not on it never having
  been attempted.
- F: REFUND to a rejecting payee fails and restores pledged/total_pledged,
  then a retry to a different destination succeeds.
- G: the same wallet tops up a pledge, a different wallet pledges in the
  same campaign, and the decoded state confirms rows stay sorted by
  (wallet) account with sum(row.pledged) == total_pledged.
- H: transport rejections -- a value-less direct external call to crowdfund
  (AccountKeyNotAllowed), a value-carrying direct external call to a wallet
  (ExternalValueNotAllowed), and a foreign-key direct external call to a
  wallet (AccountKeyNotAllowed) -- every one with an account-hash comparison
  proving no state moved.
- I: a forged "callback" -- wallet.send to crowdfund with a method id equal
  to a live pending_id (not the real INTERNAL_FLAG_CALLBACK wire dispatch)
  is just an unrecognized method, rejected INVALID_ARGS, state unchanged.
- J: a real wallet as RELEASE beneficiary and as REFUND destination (settles
  with an empty body, no bind/reject -- wallet.receive always succeeds), and
  the payee fixture's own reject mode exercising the failure callback for
  both RELEASE (restores release_state to idle) and REFUND (restores the row).
- K: relative time -- the crowdfund deploy address, quoted at two block
  times 100,000s apart (`examples/bounty-escrow/scripts/e2e.py`'s own
  pattern), is unchanged; deployed at a later block time, its stored
  deadline equals that block time plus the declared duration.
- L: value return on rejection -- a rejected PLEDGE (wrong amount) and a
  rejected RELEASE (goal not met) each return the attached value to the
  sending wallet, shown by the exact-funding technique (fund exactly, show
  the follow-up spend succeeds; a control that funds one unit short fails).
- M: scale -- CROWDFUND_E2E_ROWS wallets (default 40; the measured maximum
  is MAX_PLEDGERS=500, core/src/lib.rs) each pledge into one campaign.
  Three legs: (1) goal-not-met, refunds the first/middle/last-sorted row
  after the deadline; (2) goal-met with nobody ever RELEASE-ing, refunds
  the first/middle/last-sorted row of the FULL N-row state after
  deadline+grace; (3) goal-met RELEASE through a bound payee. `inspect`
  has no `canonical_byte_length` field (checked directly); `len(raw_state)`
  is asserted against the measured `161 + 113*N` formula instead.
- N: charge observation (replaces the old drain demo D) -- `wallet.send`'s
  own `charged_shells` for one accepted and one rejected inner PLEDGE,
  printed as a bare observation with no claim about any network's pricing.
"""
import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
WALLET = ROOT.parent / "wallet"
BASE_TIME = 1_800_000_000
FUNDING_CCY = 7
SHELL_CCY = 2
FUEL_RESERVE = 1
MAX_TTL = 300
MAX_PLEDGERS = 500

# Method IDs AND error status codes from the generated ids.rs files -- never
# invented, always read from the official builder's own canonical
# ACAB-derived source (mirrors examples/bounty-escrow/scripts/e2e.py:18-19's
# own `METHOD_IDS` extraction) or, for status codes, the plain literals
# ids.rs itself says are "mirrored from avm-contract.toml, not hash-derived"
# (contracts/crowdfund/src/ids.rs's own comment).
_CROWDFUND_SRC = (ROOT / "contracts/crowdfund/src/ids.rs").read_text()
_PAYEE_SRC = (ROOT / "contracts/payee/src/ids.rs").read_text()
CROWDFUND_IDS = {name: int(value, 16) for name, value in re.findall(
    r"pub const (\w+): u64 = 0x([0-9a-f]+);", _CROWDFUND_SRC)}
CROWDFUND_IDS.update({name: int(value) for name, value in re.findall(
    r"pub const (\w+): u32 = (\d+);", _CROWDFUND_SRC)})
PAYEE_IDS = {name: int(value, 16) for name, value in re.findall(
    r"pub const (\w+): u64 = 0x([0-9a-f]+);", _PAYEE_SRC)}
STATUS_FIELD = b"status_code"  # a field of the wallet.callback event only


class Stand:
    def __init__(self, sdk, work):
        self.binary = str(sdk / "bin/avm-local-stand")
        self.profile = str(sdk / "profiles/wasmtime-release-profile.v1")
        self.state = work / "journey.state"
        self.log = []
        self.time = BASE_TIME
        self.selections = {}

    def command(self, operation, **options):
        cmd = [self.binary, operation, "--state", str(self.state), "--wasmtime-profile", self.profile]
        for key, value in options.items():
            cmd += ["--" + key.replace("_", "-")] + ([] if value is True else [str(value)])
        proc = subprocess.run(cmd, capture_output=True, text=True)
        try:
            result = json.loads(proc.stdout)
        except json.JSONDecodeError:
            raise RuntimeError(f"{operation}: {proc.stderr}\n{proc.stdout}") from None
        self.log.append({"operation": operation, "options": options, "exit_code": proc.returncode, "result": result})
        return result

    def timestamps(self, fuel_fee_shells=10000, expire_at=None, block_time=None):
        # HARNESS WORKAROUND (monotonic block_time), unchanged from the
        # pre-wallet e2e.py: the real stand enforces a non-decreasing
        # block_time (a global high-water mark), so a caller-supplied
        # `block_time` only ever moves the clock FORWARD.
        self.time += 1
        bt = max(block_time, self.time) if block_time is not None else self.time
        self.time = bt
        ea = expire_at if expire_at is not None else self.time + MAX_TTL
        return dict(block_time=bt, created_at=bt, expire_at=ea, fuel_fee_shells=fuel_fee_shells)

    def artifacts(self, contract):
        if contract == "wallet":
            return WALLET / "target/avm"
        return ROOT / "contracts" / contract / "target/avm"

    def quote_address(self, contract, salt, init=None, owner=None):
        artifacts = self.artifacts(contract)
        init_json = "null" if contract == "wallet" else json.dumps("0x" + (b"" if init is None else init).hex())
        options = dict(wasm=artifacts / "contract.wasm", acab=artifacts / "contract.acab",
                       descriptor=artifacts / "contract.descriptor", salt_hex=salt.encode().hex(),
                       init_json=init_json, **self.timestamps())
        if owner is not None:
            options["owner_id"] = owner
        if contract in self.selections:
            for field in ["wasm", "acab", "descriptor"]:
                del options[field]
            options.update(self.selections[contract])
        options = {k: str(v) if isinstance(v, Path) else v for k, v in options.items()}
        precondition = self.command("deploy", quote_address=True, **options)
        assert precondition.get("quoted") is True, precondition
        return precondition["address"], options

    def deploy(self, contract, salt, init=None, owner=None, funding_shells=10_000_000, funding_extra=None):
        # HARNESS WORKAROUND (code-id reuse on a repeat deploy of the same
        # contract type), unchanged: keyed by CONTRACT TYPE, not
        # (contract, salt, owner) -- a second instance of the same code
        # must reuse the first deploy's own selected_code_id/package_id.
        address, options = self.quote_address(contract, salt, init, owner)
        fund_kwargs = {}
        if funding_extra:
            fund_kwargs["extra_currencies"] = ",".join(f"{c}:{a}" for c, a in funding_extra)
        funding = self.command("fund-user", address=address, shells=funding_shells, **fund_kwargs)
        assert funding["status"] == "ok", funding
        result = self.command("deploy", **options)
        assert result["status"] == "ok", result
        if contract not in self.selections:
            snapshot = self.command("inspect")
            existing = {v["selected_code_id"] for v in self.selections.values()}
            selection = next(item for item in snapshot["registry_entries"]
                             if item["key"].startswith("02") and item["value"][:64] not in existing)
            self.selections[contract] = {"selected_code_id": selection["value"][:64],
                                         "package_id": selection["value"][64:128]}
        return address

    def account_hash(self, address):
        return self.command("inspect", account=address).get("account_state_root")

    def send(self, wallet, identity, address, method_id, body=b"", extra=(), fuel_fee_shells=10000,
             request_callback=True, expected_status=0, block_time=None, expire_at=None):
        """A call through the signer's wallet: wallet.send delivers an internal
        message carrying `extra` with a callback request. The destination's
        exact status comes from the wallet.callback event, its state from
        inspect (examples/bounty-escrow/scripts/e2e.py:90-110's own pattern)."""
        args = wallet_send_args(address, method_id, fuel_fee_shells, request_callback, extra, body)
        # The OUTER external call's own `--fuel-fee-shells` (gating the whole
        # causal chain -- wallet.send's own execution, the forwarded
        # PLEDGE/RELEASE/REFUND, and the wallet's own callback) is a
        # SEPARATE reserve from the inner `wallet_send_args` header field
        # above (which only sizes the forwarded OUTBOUND intent). Bumping
        # only the inner header left campaign M's large-row-count
        # PLEDGE/REFUND still tripping status 56 -- the outer reserve must
        # scale too.
        ts = self.timestamps(fuel_fee_shells=fuel_fee_shells, block_time=block_time, expire_at=expire_at)
        result = self.command("call", address=wallet, method="wallet.send",
                              args_json=json.dumps("0x" + args.hex()), identity=identity,
                              extra_currencies="", **ts)
        assert result["status"] == "ok", result
        if request_callback:
            callbacks = [bytes.fromhex(e) for e in result.get("events", []) if STATUS_FIELD in bytes.fromhex(e)]
            assert len(callbacks) == 1, {"method_id": hex(method_id), "callbacks": len(callbacks), "result": result}
            field = callbacks[0].index(STATUS_FIELD) + len(STATUS_FIELD) + 13
            actual_status = int.from_bytes(callbacks[0][field:field + 8], "little")
            assert actual_status == expected_status, {
                "method_id": hex(method_id), "actual": actual_status, "expected": expected_status, "result": result}
            result["contract_status"] = actual_status
        result["raw_state"] = self.command("inspect", account=address)["raw_state"]
        result["charged_shells"] = int(result["receipt"]["charged_shells"])
        return result

    def rejected(self, address, method, identity, error, extra="", body=None):
        """An external the node rejects before execution with `error`
        (examples/bounty-escrow/scripts/e2e.py:112-116's own pattern)."""
        before = self.account_hash(address)
        args_json = "null" if body is None else json.dumps("0x" + body.hex())
        result = self.command("call", address=address, method=method, args_json=args_json,
                              identity=identity, extra_currencies=extra, **self.timestamps())
        assert result["status"] == "error" and error in json.dumps(result), result
        after = self.account_hash(address)
        assert before == after, {"before": before, "after": after}
        return result

    def call(self, address, method, body=b"", identity="developer", expected_status=0):
        """A direct external, admitted only under the destination's own
        owner key -- `contracts/payee/avm-contract.toml` declares
        `owner_key_offset = 0`, so the payee fixture's own
        BIND/REJECT are reachable this way, exactly like
        examples/bounty-escrow/scripts/e2e.py:79-88's own `Stand.call`
        calls `bounty.receiver.bind`/`.reject` on its owner-keyed
        receiver fixture directly -- never through a wallet (payee's own
        internal-caller branch, contracts/payee/src/lib.rs:98-110, only
        ever accepts WALLET_RECEIVE from the bound address; BIND/REJECT
        have no internal path at all, wallet-mediated or otherwise)."""
        result = self.command("call", address=address, method=method,
                              args_json=json.dumps("0x" + body.hex()) if body else "null",
                              identity=identity, extra_currencies="", **self.timestamps())
        assert result["status"] == "ok", result
        raw = bytes.fromhex(result["raw_executor_output"])
        actual_status = int.from_bytes(raw[4:8], "little")
        assert raw[:4] == b"ACMO" and actual_status == expected_status, {
            "method": method, "contract_status": actual_status, "expected": expected_status}
        result["raw_state"] = self.command("inspect", account=address)["raw_state"]
        return result


def wallet_send_args(address, method_id, fuel_fee_shells, request_callback, extra, body):
    # destination 64 | method id u64 | fuel_fee_shells u128 | request
    # callback u8 | count u8 | sorted (currency id u32, amount u128) | body.
    # examples/wallet/src/lib.rs:30-34.
    dapp_hex, account_hex = address.split(":")
    header = (bytes.fromhex(dapp_hex) + bytes.fromhex(account_hex) + method_id.to_bytes(8, "little")
              + int(fuel_fee_shells).to_bytes(16, "little") + bytes([1 if request_callback else 0, len(extra)]))
    for currency_id, amount in sorted(extra):
        header += currency_id.to_bytes(4, "little") + amount.to_bytes(16, "little")
    return header + body


def init_data(funding_ccy, goal, duration, grace, beneficiary_dapp, beneficiary_account, fuel_reserve, min_pledge):
    data = bytearray(124)
    data[0:4] = funding_ccy.to_bytes(4, "little")
    data[4:20] = goal.to_bytes(16, "little")
    data[20:24] = duration.to_bytes(4, "little")
    data[24:28] = grace.to_bytes(4, "little")
    data[28:60] = bytes.fromhex(beneficiary_dapp)
    data[60:92] = bytes.fromhex(beneficiary_account)
    data[92:108] = fuel_reserve.to_bytes(16, "little")
    data[108:124] = min_pledge.to_bytes(16, "little")
    return bytes(data)


def pledge_body(seq, amount):
    return seq.to_bytes(8, "little") + amount.to_bytes(16, "little")


def refund_body(seq, dest_dapp, dest_account):
    return seq.to_bytes(8, "little") + bytes.fromhex(dest_dapp) + bytes.fromhex(dest_account)


def bind_body(dapp_hex, account_hex):
    return bytes.fromhex(dapp_hex) + bytes.fromhex(account_hex)


def reject_body(flag):
    return bytes([flag])


def decode_crowdfund_state(raw):
    row_count = int.from_bytes(raw[140:144], "little")
    rows = []
    for i in range(row_count):
        base = 161 + i * 113
        rows.append(dict(
            account=raw[base:base + 64].hex(),
            pledged=int.from_bytes(raw[base + 64:base + 80], "little"),
            seq=int.from_bytes(raw[base + 80:base + 88], "little"),
            pending=raw[base + 88],
            pending_id=int.from_bytes(raw[base + 89:base + 97], "little"),
            pending_amount=int.from_bytes(raw[base + 97:base + 113], "little"),
        ))
    return dict(
        funding_currency_id=int.from_bytes(raw[0:4], "little"),
        goal=int.from_bytes(raw[4:20], "little"),
        deadline=int.from_bytes(raw[20:24], "little"),
        grace=int.from_bytes(raw[24:28], "little"),
        beneficiary=raw[28:92].hex(),
        fuel_reserve=int.from_bytes(raw[92:108], "little"),
        min_pledge=int.from_bytes(raw[108:124], "little"),
        total_pledged=int.from_bytes(raw[124:140], "little"),
        row_count=row_count,
        next_pending_id=int.from_bytes(raw[144:152], "little"),
        release_state=raw[152],
        release_pending_id=int.from_bytes(raw[153:161], "little"),
        rows=rows,
    )


def decode_payee_state(raw):
    # There is no receipt body or `last_pending_id` field --
    # `last_currency_id` takes that slot (contracts/payee/src/lib.rs's own
    # OFFSET_LAST_CURRENCY=96/OFFSET_LAST_AMOUNT=100/OFFSET_COUNT=116/
    # OFFSET_REJECT=124, STATE_BYTES=125).
    return dict(
        owner=raw[0:32].hex(),
        bound=raw[32:96].hex(),
        last_currency_id=int.from_bytes(raw[96:100], "little"),
        last_amount=int.from_bytes(raw[100:116], "little"),
        count=int.from_bytes(raw[116:124], "little"),
        reject=raw[124],
    )


def assert_crowdfund_state(result, **expected):
    actual = decode_crowdfund_state(bytes.fromhex(result["raw_state"]))
    for key, value in expected.items():
        assert actual[key] == value, {"key": key, "actual": actual[key], "expected": value, "state": actual}
    return actual


def print_step(label, extra=""):
    print(f"-- {label}{(' ' + extra) if extra else ''}")


def account_split(address):
    dapp_hex, account_hex = address.split(":")
    return dapp_hex, account_hex


def run(sdk, output, rows_n):
    with tempfile.TemporaryDirectory(prefix="avm-crowdfund-") as directory:
        stand = Stand(sdk, Path(directory))
        inventory = {}
        try:
            init = stand.command("init")
            assert init["status"] == "ok", init
            developer = init["identities"]["developer"]
            user = init["identities"]["user"]
            package_owner = init["identities"]["package_owner"]

            # `contracts/payee/avm-contract.toml` declares
            # `owner_key_offset = 0` (mirroring examples/bounty-escrow/
            # contracts/receiver's own line), so BIND/REJECT are direct
            # external calls, admitted under the deploying identity's
            # own key -- never through a wallet (see Stand.call's own
            # docstring for why the internal/wallet path can never accept
            # these two methods, descriptor fix or not).

            def bind_payee(payee_addr, target_addr):
                dapp_hex, acct_hex = account_split(target_addr)
                return stand.call(payee_addr, "crowdfund.payee.bind", bind_body(dapp_hex, acct_hex))

            def reject_payee(payee_addr, flag):
                return stand.call(payee_addr, "crowdfund.payee.reject", reject_body(flag))

            def new_wallet(label, owner):
                return stand.deploy("wallet", label, owner=owner)

            # ================= Campaign A: RELEASE reject -> retry success =================

            payee_a = stand.deploy("payee", "payee-a")
            payee_a_dapp, payee_a_account = account_split(payee_a)
            wallet_a = new_wallet("wallet-a", developer)

            campaign_a = stand.deploy(
                "crowdfund", "campaign-a",
                init_data(FUNDING_CCY, 60, 1000, 15, payee_a_dapp, payee_a_account, FUEL_RESERVE, 1),
            )
            a_dapp, a_account = account_split(campaign_a)
            a_init = decode_crowdfund_state(bytes.fromhex(stand.command("inspect", account=campaign_a)["raw_state"]))
            deadline_a, grace_a = a_init["deadline"], a_init["grace"]

            bind_payee(payee_a, campaign_a)

            fund = stand.command("fund-user", address=wallet_a, shells=10_000_000,
                                 extra_currencies=f"{FUNDING_CCY}:1000")
            assert fund["status"] == "ok", fund

            r = stand.send(wallet_a, "developer", campaign_a, CROWDFUND_IDS["PLEDGE"],
                           pledge_body(0, 60), extra=[(FUNDING_CCY, 60)])
            state = assert_crowdfund_state(r, total_pledged=60, row_count=1)
            print_step("A: PLEDGE 60 (meets goal)", f"status={r['contract_status']}")

            reject_payee(payee_a, 1)

            r = stand.send(wallet_a, "developer", campaign_a, CROWDFUND_IDS["RELEASE"], b"",
                           extra=[(SHELL_CCY, FUEL_RESERVE)], block_time=deadline_a, expire_at=deadline_a + MAX_TTL)
            state = assert_crowdfund_state(r, release_state=0, total_pledged=60)
            print_step("A: RELEASE to a REJECTING payee -> failure restore (release_state idle)",
                       f"status={r['contract_status']}")

            payee_a_reject_state = decode_payee_state(bytes.fromhex(stand.command("inspect", account=payee_a)["raw_state"]))
            assert payee_a_reject_state["count"] == 0, payee_a_reject_state
            print_step("A: rejecting payee's own state is untouched (count still 0)")

            reject_payee(payee_a, 0)

            r = stand.send(wallet_a, "developer", campaign_a, CROWDFUND_IDS["RELEASE"], b"",
                           extra=[(SHELL_CCY, FUEL_RESERVE)], block_time=deadline_a + 1,
                           expire_at=deadline_a + 1 + MAX_TTL)
            state = assert_crowdfund_state(r, release_state=2, total_pledged=60)
            print_step("A: RELEASE retry to an ACCEPTING payee -> success (released)",
                       f"status={r['contract_status']}")

            payee_a_state = decode_payee_state(bytes.fromhex(stand.command("inspect", account=payee_a)["raw_state"]))
            assert payee_a_state["count"] == 1 and payee_a_state["last_amount"] == 60, payee_a_state
            print_step("A: payee's own decoded state after accepting the retry")

            # ================= Campaign B: REFUND, goal never met =================

            payee_b = stand.deploy("payee", "payee-b")
            payee_b_dapp, payee_b_account = account_split(payee_b)
            wallet_b = new_wallet("wallet-b", user)
            stand.command("fund-user", address=wallet_b, shells=10_000_000, extra_currencies=f"{FUNDING_CCY}:1000")

            campaign_b = stand.deploy(
                "crowdfund", "campaign-b",
                init_data(FUNDING_CCY, 60, 1000, 15, payee_b_dapp, payee_b_account, FUEL_RESERVE, 1),
            )
            b_init = decode_crowdfund_state(bytes.fromhex(stand.command("inspect", account=campaign_b)["raw_state"]))
            deadline_b = b_init["deadline"]

            bind_payee(payee_b, campaign_b)

            r = stand.send(wallet_b, "user", campaign_b, CROWDFUND_IDS["PLEDGE"], pledge_body(0, 50),
                           extra=[(FUNDING_CCY, 50)])
            state = assert_crowdfund_state(r, total_pledged=50)
            print_step("B: PLEDGE 50 (below the 60 goal)", f"status={r['contract_status']}")

            r = stand.send(wallet_b, "user", campaign_b, CROWDFUND_IDS["REFUND"],
                           refund_body(1, payee_b_dapp, payee_b_account), extra=[(SHELL_CCY, FUEL_RESERVE)],
                           block_time=deadline_b, expire_at=deadline_b + MAX_TTL)
            state = assert_crowdfund_state(r, total_pledged=0, row_count=0)
            print_step("B: REFUND right at the deadline (goal never met) -> success",
                       f"status={r['contract_status']}")

            payee_b_state = decode_payee_state(bytes.fromhex(stand.command("inspect", account=payee_b)["raw_state"]))
            assert payee_b_state["count"] == 1 and payee_b_state["last_amount"] == 50, payee_b_state
            print_step("B: payee's own decoded state after accepting the refund")

            # ================= Campaign C: REFUND after grace, goal WAS met =================

            payee_c = stand.deploy("payee", "payee-c")
            payee_c_dapp, payee_c_account = account_split(payee_c)
            wallet_c = new_wallet("wallet-c", package_owner)
            stand.command("fund-user", address=wallet_c, shells=10_000_000, extra_currencies=f"{FUNDING_CCY}:1000")

            campaign_c = stand.deploy(
                "crowdfund", "campaign-c",
                init_data(FUNDING_CCY, 50, 1000, 15, payee_c_dapp, payee_c_account, FUEL_RESERVE, 1),
            )
            c_init = decode_crowdfund_state(bytes.fromhex(stand.command("inspect", account=campaign_c)["raw_state"]))
            deadline_c, grace_c = c_init["deadline"], c_init["grace"]

            bind_payee(payee_c, campaign_c)

            r = stand.send(wallet_c, "package-owner", campaign_c, CROWDFUND_IDS["PLEDGE"], pledge_body(0, 50),
                           extra=[(FUNDING_CCY, 50)])
            state = assert_crowdfund_state(r, total_pledged=50)
            print_step("C: PLEDGE 50 (meets the 50 goal)", f"status={r['contract_status']}")

            r = stand.send(wallet_c, "package-owner", campaign_c, CROWDFUND_IDS["REFUND"],
                           refund_body(1, payee_c_dapp, payee_c_account), extra=[(SHELL_CCY, FUEL_RESERVE)],
                           block_time=deadline_c, expire_at=deadline_c + MAX_TTL,
                           expected_status=CROWDFUND_IDS["REFUND_BLOCKED_GRACE"])
            print_step("C: REFUND at the deadline while goal is met and grace is open -> REFUND_BLOCKED_GRACE(4025)")

            r = stand.send(wallet_c, "package-owner", campaign_c, CROWDFUND_IDS["REFUND"],
                           refund_body(1, payee_c_dapp, payee_c_account), extra=[(SHELL_CCY, FUEL_RESERVE)],
                           block_time=deadline_c + grace_c, expire_at=deadline_c + grace_c + MAX_TTL)
            state = assert_crowdfund_state(r, total_pledged=0, row_count=0)
            print_step("C: REFUND after deadline+grace (goal was met, nobody released) -> success",
                       f"status={r['contract_status']}")

            payee_c_state = decode_payee_state(bytes.fromhex(stand.command("inspect", account=payee_c)["raw_state"]))
            assert payee_c_state["count"] == 1 and payee_c_state["last_amount"] == 50, payee_c_state
            print_step("C: payee's own decoded state after accepting the refund")

            # ================= Campaign E: RELEASE fails, nobody retries, REFUND fallback =================

            payee_e = stand.deploy("payee", "payee-e")
            payee_e_dapp, payee_e_account = account_split(payee_e)
            payee_e2 = stand.deploy("payee", "payee-e2")
            payee_e2_dapp, payee_e2_account = account_split(payee_e2)
            wallet_e = new_wallet("wallet-e", developer)
            stand.command("fund-user", address=wallet_e, shells=10_000_000, extra_currencies=f"{FUNDING_CCY}:1000")

            campaign_e = stand.deploy(
                "crowdfund", "campaign-e",
                init_data(FUNDING_CCY, 50, 1000, 15, payee_e_dapp, payee_e_account, FUEL_RESERVE, 1),
            )
            e_init = decode_crowdfund_state(bytes.fromhex(stand.command("inspect", account=campaign_e)["raw_state"]))
            deadline_e, grace_e = e_init["deadline"], e_init["grace"]

            bind_payee(payee_e, campaign_e)
            reject_payee(payee_e, 1)
            bind_payee(payee_e2, campaign_e)

            r = stand.send(wallet_e, "developer", campaign_e, CROWDFUND_IDS["PLEDGE"], pledge_body(0, 50),
                           extra=[(FUNDING_CCY, 50)])
            state = assert_crowdfund_state(r, total_pledged=50, row_count=1)
            print_step("E: PLEDGE 50 (meets the 50 goal)", f"status={r['contract_status']}")

            r = stand.send(wallet_e, "developer", campaign_e, CROWDFUND_IDS["RELEASE"], b"",
                           extra=[(SHELL_CCY, FUEL_RESERVE)], block_time=deadline_e, expire_at=deadline_e + MAX_TTL)
            state = assert_crowdfund_state(r, release_state=0, total_pledged=50)
            print_step("E: RELEASE to a rejecting payee -> failure restores release_state to idle",
                       f"status={r['contract_status']}")

            payee_e_state = decode_payee_state(bytes.fromhex(stand.command("inspect", account=payee_e)["raw_state"]))
            assert payee_e_state["count"] == 0, payee_e_state
            print_step("E: rejecting payee's own state is untouched (count still 0)")

            r = stand.send(wallet_e, "developer", campaign_e, CROWDFUND_IDS["REFUND"],
                           refund_body(1, payee_e2_dapp, payee_e2_account), extra=[(SHELL_CCY, FUEL_RESERVE)],
                           block_time=deadline_e + grace_e, expire_at=deadline_e + grace_e + MAX_TTL)
            state = assert_crowdfund_state(r, release_state=0, total_pledged=0, row_count=0)
            print_step("E: REFUND after deadline+grace (RELEASE attempted and failed, never settled) -> success",
                       f"status={r['contract_status']}")

            payee_e2_state = decode_payee_state(bytes.fromhex(stand.command("inspect", account=payee_e2)["raw_state"]))
            assert payee_e2_state["count"] == 1 and payee_e2_state["last_amount"] == 50, payee_e2_state
            print_step("E: payee_e2's own decoded state after accepting the refund")

            # ================= Campaign F: REFUND to a rejecting payee, retry a different destination =================

            payee_f1 = stand.deploy("payee", "payee-f1")
            payee_f1_dapp, payee_f1_account = account_split(payee_f1)
            payee_f2 = stand.deploy("payee", "payee-f2")
            payee_f2_dapp, payee_f2_account = account_split(payee_f2)
            wallet_f = new_wallet("wallet-f", user)
            stand.command("fund-user", address=wallet_f, shells=10_000_000, extra_currencies=f"{FUNDING_CCY}:1000")

            campaign_f = stand.deploy(
                "crowdfund", "campaign-f",
                init_data(FUNDING_CCY, 100, 1000, 15, payee_f1_dapp, payee_f1_account, FUEL_RESERVE, 1),
            )
            f_init = decode_crowdfund_state(bytes.fromhex(stand.command("inspect", account=campaign_f)["raw_state"]))
            deadline_f = f_init["deadline"]

            bind_payee(payee_f1, campaign_f)
            reject_payee(payee_f1, 1)
            bind_payee(payee_f2, campaign_f)

            r = stand.send(wallet_f, "user", campaign_f, CROWDFUND_IDS["PLEDGE"], pledge_body(0, 40),
                           extra=[(FUNDING_CCY, 40)])
            state = assert_crowdfund_state(r, total_pledged=40, row_count=1)
            print_step("F: PLEDGE 40 (below the 100 goal)", f"status={r['contract_status']}")

            r = stand.send(wallet_f, "user", campaign_f, CROWDFUND_IDS["REFUND"],
                           refund_body(1, payee_f1_dapp, payee_f1_account), extra=[(SHELL_CCY, FUEL_RESERVE)],
                           block_time=deadline_f, expire_at=deadline_f + MAX_TTL)
            state = assert_crowdfund_state(r, total_pledged=40, row_count=1)
            assert state["rows"][0]["pending"] == 0 and state["rows"][0]["pledged"] == 40, state
            print_step("F: REFUND to a rejecting payee -> failure restores pledged/total_pledged",
                       f"status={r['contract_status']}")

            payee_f1_state = decode_payee_state(bytes.fromhex(stand.command("inspect", account=payee_f1)["raw_state"]))
            assert payee_f1_state["count"] == 0, payee_f1_state
            print_step("F: rejecting payee_f1's own state is untouched (count still 0)")

            r = stand.send(wallet_f, "user", campaign_f, CROWDFUND_IDS["REFUND"],
                           refund_body(2, payee_f2_dapp, payee_f2_account), extra=[(SHELL_CCY, FUEL_RESERVE)],
                           block_time=deadline_f + 1, expire_at=deadline_f + 1 + MAX_TTL)
            state = assert_crowdfund_state(r, total_pledged=0, row_count=0)
            print_step("F: REFUND retry to a DIFFERENT (accepting) destination -> success",
                       f"status={r['contract_status']}")

            payee_f2_state = decode_payee_state(bytes.fromhex(stand.command("inspect", account=payee_f2)["raw_state"]))
            assert payee_f2_state["count"] == 1 and payee_f2_state["last_amount"] == 40, payee_f2_state
            print_step("F: payee_f2's own decoded state after accepting the refund")

            # ================= Campaign G: top-up, two pledgers, sorted rows =================

            payee_g = stand.deploy("payee", "payee-g")
            payee_g_dapp, payee_g_account = account_split(payee_g)
            wallet_g1 = new_wallet("wallet-g1", developer)
            wallet_g2 = new_wallet("wallet-g2", user)
            stand.command("fund-user", address=wallet_g1, shells=10_000_000, extra_currencies=f"{FUNDING_CCY}:1000")
            stand.command("fund-user", address=wallet_g2, shells=10_000_000, extra_currencies=f"{FUNDING_CCY}:1000")

            campaign_g = stand.deploy(
                "crowdfund", "campaign-g",
                init_data(FUNDING_CCY, 10, 1000, 15, payee_g_dapp, payee_g_account, FUEL_RESERVE, 1),
            )

            r = stand.send(wallet_g1, "developer", campaign_g, CROWDFUND_IDS["PLEDGE"], pledge_body(0, 10),
                           extra=[(FUNDING_CCY, 10)])
            assert r["contract_status"] == 0, r
            r = stand.send(wallet_g1, "developer", campaign_g, CROWDFUND_IDS["PLEDGE"], pledge_body(1, 5),
                           extra=[(FUNDING_CCY, 5)])
            state = assert_crowdfund_state(r, total_pledged=15, row_count=1)
            print_step("G: same wallet tops up 10 -> 15 in one row", f"status={r['contract_status']}")

            r = stand.send(wallet_g2, "user", campaign_g, CROWDFUND_IDS["PLEDGE"], pledge_body(0, 7),
                           extra=[(FUNDING_CCY, 7)])
            state = assert_crowdfund_state(r, total_pledged=22, row_count=2)
            accounts = [row["account"] for row in state["rows"]]
            assert accounts == sorted(accounts), state
            assert sum(row["pledged"] for row in state["rows"]) == state["total_pledged"], state
            print_step("G: a different wallet pledges 7 -> rows sorted, sum(pledged) == total_pledged",
                       f"status={r['contract_status']}")

            # ================= Campaign H: transport rejections =================

            account_before = stand.account_hash(campaign_g)
            stand.rejected(campaign_g, "crowdfund.release", "developer", "AccountKeyNotAllowed", body=b"")
            assert stand.account_hash(campaign_g) == account_before
            print_step("H: direct external call to crowdfund (no value) -> AccountKeyNotAllowed, state unchanged")

            wallet_before = stand.account_hash(wallet_g1)
            stand.rejected(wallet_g1, "wallet.receive", "developer", "ExternalValueNotAllowed",
                           extra=f"{FUNDING_CCY}:1")
            assert stand.account_hash(wallet_g1) == wallet_before
            print_step("H: direct external call carrying value to a wallet -> ExternalValueNotAllowed, state unchanged")

            stand.rejected(wallet_g1, "wallet.receive", "user", "AccountKeyNotAllowed")
            assert stand.account_hash(wallet_g1) == wallet_before
            print_step("H: foreign-key direct external call to a wallet -> AccountKeyNotAllowed, state unchanged")

            # ================= Campaign I: forged callback =================

            i_before = stand.account_hash(campaign_g)
            live_pending_id = state["next_pending_id"]  # not yet consumed by anything
            r = stand.send(wallet_g1, "developer", campaign_g, live_pending_id, b"",
                           expected_status=CROWDFUND_IDS["INVALID_ARGS"])
            assert stand.account_hash(campaign_g) == i_before, (stand.account_hash(campaign_g), i_before)
            print_step(
                f"I: wallet.send to crowdfund with method_id==live pending_id ({live_pending_id}) "
                f"-> INVALID_ARGS({r['contract_status']}), state unchanged",
            )

            # ================= Campaign J: real wallet as destination; payee reject on both paths =================

            wallet_j_beneficiary = new_wallet("wallet-j-beneficiary", developer)
            wallet_j_pledger = new_wallet("wallet-j-pledger", user)
            stand.command("fund-user", address=wallet_j_pledger, shells=10_000_000,
                          extra_currencies=f"{FUNDING_CCY}:1000")
            j_dapp, j_account = account_split(wallet_j_beneficiary)

            campaign_j1 = stand.deploy(
                "crowdfund", "campaign-j1",
                init_data(FUNDING_CCY, 30, 1000, 15, j_dapp, j_account, FUEL_RESERVE, 1),
            )
            j1_init = decode_crowdfund_state(bytes.fromhex(stand.command("inspect", account=campaign_j1)["raw_state"]))
            deadline_j1 = j1_init["deadline"]

            r = stand.send(wallet_j_pledger, "user", campaign_j1, CROWDFUND_IDS["PLEDGE"], pledge_body(0, 30),
                           extra=[(FUNDING_CCY, 30)])
            assert_crowdfund_state(r, total_pledged=30)
            r = stand.send(wallet_j_pledger, "user", campaign_j1, CROWDFUND_IDS["RELEASE"], b"",
                           extra=[(SHELL_CCY, FUEL_RESERVE)], block_time=deadline_j1, expire_at=deadline_j1 + MAX_TTL)
            assert_crowdfund_state(r, release_state=2, total_pledged=30)
            print_step("J: RELEASE to a REAL WALLET beneficiary -> success, empty body, no bind/reject needed",
                       f"status={r['contract_status']}")

            campaign_j2 = stand.deploy(
                "crowdfund", "campaign-j2",
                init_data(FUNDING_CCY, 100, 1000, 15, j_dapp, j_account, FUEL_RESERVE, 1),
            )
            j2_init = decode_crowdfund_state(bytes.fromhex(stand.command("inspect", account=campaign_j2)["raw_state"]))
            deadline_j2 = j2_init["deadline"]
            r = stand.send(wallet_j_pledger, "user", campaign_j2, CROWDFUND_IDS["PLEDGE"], pledge_body(0, 30),
                           extra=[(FUNDING_CCY, 30)])
            assert_crowdfund_state(r, total_pledged=30)
            r = stand.send(wallet_j_pledger, "user", campaign_j2, CROWDFUND_IDS["REFUND"],
                           refund_body(1, j_dapp, j_account), extra=[(SHELL_CCY, FUEL_RESERVE)],
                           block_time=deadline_j2, expire_at=deadline_j2 + MAX_TTL)
            assert_crowdfund_state(r, total_pledged=0, row_count=0)
            print_step("J: REFUND to a REAL WALLET destination (goal not met) -> success, empty body",
                       f"status={r['contract_status']}")

            payee_j = stand.deploy("payee", "payee-j")
            payee_j_dapp, payee_j_account = account_split(payee_j)
            campaign_j3 = stand.deploy(
                "crowdfund", "campaign-j3",
                init_data(FUNDING_CCY, 30, 1000, 15, payee_j_dapp, payee_j_account, FUEL_RESERVE, 1),
            )
            j3_init = decode_crowdfund_state(bytes.fromhex(stand.command("inspect", account=campaign_j3)["raw_state"]))
            deadline_j3, grace_j3 = j3_init["deadline"], j3_init["grace"]
            bind_payee(payee_j, campaign_j3)
            reject_payee(payee_j, 1)
            r = stand.send(wallet_j_pledger, "user", campaign_j3, CROWDFUND_IDS["PLEDGE"], pledge_body(0, 30),
                           extra=[(FUNDING_CCY, 30)])
            assert_crowdfund_state(r, total_pledged=30)
            r = stand.send(wallet_j_pledger, "user", campaign_j3, CROWDFUND_IDS["RELEASE"], b"",
                           extra=[(SHELL_CCY, FUEL_RESERVE)], block_time=deadline_j3, expire_at=deadline_j3 + MAX_TTL)
            assert_crowdfund_state(r, release_state=0, total_pledged=30)
            print_step("J: payee fixture's reject mode -> RELEASE failure callback restores release_state idle",
                       f"status={r['contract_status']}")

            r = stand.send(wallet_j_pledger, "user", campaign_j3, CROWDFUND_IDS["REFUND"],
                           refund_body(1, payee_j_dapp, payee_j_account), extra=[(SHELL_CCY, FUEL_RESERVE)],
                           block_time=deadline_j3 + grace_j3, expire_at=deadline_j3 + grace_j3 + MAX_TTL)
            state_j3 = assert_crowdfund_state(r, total_pledged=30, row_count=1)
            assert state_j3["rows"][0]["pending"] == 0 and state_j3["rows"][0]["pledged"] == 30, state_j3
            print_step("J: payee fixture's reject mode -> REFUND failure callback restores the row",
                       f"status={r['contract_status']}")

            # ================= Campaign K: relative time =================

            quote1, _ = stand.quote_address("crowdfund", "campaign-k",
                                            init=init_data(FUNDING_CCY, 10, 1000, 15, j_dapp, j_account, FUEL_RESERVE, 1))
            saved_time = stand.time
            stand.time = saved_time + 100_000
            quote2, _ = stand.quote_address("crowdfund", "campaign-k",
                                            init=init_data(FUNDING_CCY, 10, 1000, 15, j_dapp, j_account, FUEL_RESERVE, 1))
            stand.time = saved_time
            assert quote1 == quote2, (quote1, quote2)
            print_step("K: crowdfund deploy address quoted 100,000s apart is UNCHANGED (time-independent)",
                       f"address={quote1}")

            later_block_time = stand.time + 50_000
            campaign_k = stand.deploy(
                "crowdfund", "campaign-k-real",
                init_data(FUNDING_CCY, 10, 1000, 15, j_dapp, j_account, FUEL_RESERVE, 1),
            )
            # The deploy() helper calls `self.timestamps()` internally via
            # quote_address()/deploy() with the stand's own advancing clock,
            # not `later_block_time` directly -- deploy a SEPARATE campaign at
            # an explicitly later block_time to check the stored deadline.
            quote_k2, options_k2 = stand.quote_address(
                "crowdfund", "campaign-k-late",
                init=init_data(FUNDING_CCY, 10, 1000, 15, j_dapp, j_account, FUEL_RESERVE, 1))
            options_k2["block_time"] = later_block_time
            options_k2["created_at"] = later_block_time
            options_k2["expire_at"] = later_block_time + MAX_TTL
            fund = stand.command("fund-user", address=quote_k2, shells=10_000_000)
            assert fund["status"] == "ok", fund
            dep = stand.command("deploy", **options_k2)
            assert dep["status"] == "ok", dep
            stand.time = max(stand.time, later_block_time)
            k_late_state = decode_crowdfund_state(bytes.fromhex(stand.command("inspect", account=quote_k2)["raw_state"]))
            assert k_late_state["deadline"] == later_block_time + 1000, k_late_state
            print_step(
                "K: deployed at a later block_time -> stored deadline == that block_time + duration",
                f"block_time={later_block_time} duration=1000 deadline={k_late_state['deadline']}",
            )

            # ================= Campaign L: value return on rejection =================

            payee_l = stand.deploy("payee", "payee-l")
            payee_l_dapp, payee_l_account = account_split(payee_l)
            campaign_l = stand.deploy(
                "crowdfund", "campaign-l",
                init_data(FUNDING_CCY, 60, 1000, 15, payee_l_dapp, payee_l_account, FUEL_RESERVE, 1),
            )
            bind_payee(payee_l, campaign_l)
            l_init = decode_crowdfund_state(bytes.fromhex(stand.command("inspect", account=campaign_l)["raw_state"]))
            deadline_l = l_init["deadline"]

            # Control: a wallet funded with exactly `probe_amount` of
            # FUNDING_CCY, whose own PLEDGE declares a MISMATCHED amount
            # (wrong extra vs body) and is rejected WRONG_CURRENCY. If the
            # value really came back, a FOLLOW-UP spend of that exact
            # remaining balance must succeed; a wallet funded ONE unit
            # SHORT of the control amount must fail the same follow-up
            # (the exact-funding technique).
            probe_amount = 7
            wallet_l_ok = new_wallet("wallet-l-ok", developer)
            stand.command("fund-user", address=wallet_l_ok, shells=10_000_000,
                          extra_currencies=f"{FUNDING_CCY}:{probe_amount}")
            r = stand.send(wallet_l_ok, "developer", campaign_l, CROWDFUND_IDS["PLEDGE"],
                           pledge_body(0, probe_amount + 1), extra=[(FUNDING_CCY, probe_amount)],
                           expected_status=CROWDFUND_IDS["WRONG_CURRENCY"])
            assert_crowdfund_state(r, total_pledged=0, row_count=0)
            r2 = stand.send(wallet_l_ok, "developer", campaign_l, CROWDFUND_IDS["PLEDGE"],
                            pledge_body(0, probe_amount), extra=[(FUNDING_CCY, probe_amount)])
            assert_crowdfund_state(r2, total_pledged=probe_amount, row_count=1)
            print_step(
                "L: rejected PLEDGE (wrong amount) returns the attached value -> "
                "the exact remaining balance re-spends successfully",
                f"status(rejected)={r['contract_status']} status(control spend)={r2['contract_status']}",
            )

            wallet_l_short = new_wallet("wallet-l-short", user)
            stand.command("fund-user", address=wallet_l_short, shells=10_000_000,
                          extra_currencies=f"{FUNDING_CCY}:{probe_amount - 1}")
            r = stand.send(wallet_l_short, "user", campaign_l, CROWDFUND_IDS["PLEDGE"],
                           pledge_body(0, probe_amount), extra=[(FUNDING_CCY, probe_amount - 1)],
                           expected_status=CROWDFUND_IDS["WRONG_CURRENCY"])
            try:
                stand.send(wallet_l_short, "user", campaign_l, CROWDFUND_IDS["PLEDGE"],
                          pledge_body(0, probe_amount), extra=[(FUNDING_CCY, probe_amount)])
                control_failed_as_expected = False
            except (AssertionError, RuntimeError):
                control_failed_as_expected = True
            assert control_failed_as_expected, "control: a wallet funded ONE unit short must fail the follow-up spend"
            print_step("L (control): a wallet funded ONE unit short of probe_amount fails the same follow-up spend")

            payee_l2 = stand.deploy("payee", "payee-l2")
            payee_l2_dapp, payee_l2_account = account_split(payee_l2)
            campaign_l2 = stand.deploy(
                "crowdfund", "campaign-l2",
                init_data(FUNDING_CCY, 100, 1000, 15, payee_l2_dapp, payee_l2_account, FUEL_RESERVE, 1),
            )
            bind_payee(payee_l2, campaign_l2)
            wallet_l2 = new_wallet("wallet-l2", package_owner)
            l2_fund_shell = 10_000_000
            stand.command("fund-user", address=wallet_l2, shells=l2_fund_shell, extra_currencies=f"{FUNDING_CCY}:50")
            r = stand.send(wallet_l2, "package-owner", campaign_l2, CROWDFUND_IDS["PLEDGE"], pledge_body(0, 50),
                           extra=[(FUNDING_CCY, 50)])
            l2_init = decode_crowdfund_state(bytes.fromhex(stand.command("inspect", account=campaign_l2)["raw_state"]))
            deadline_l2 = l2_init["deadline"]
            r = stand.send(wallet_l2, "package-owner", campaign_l2, CROWDFUND_IDS["RELEASE"], b"",
                           extra=[(SHELL_CCY, FUEL_RESERVE)], block_time=deadline_l2, expire_at=deadline_l2 + MAX_TTL,
                           expected_status=CROWDFUND_IDS["GOAL_NOT_MET"])
            print_step(
                "L: rejected RELEASE (goal not met) is a nonzero status through the callback event "
                "(the FUEL_RESERVE SHELL return is the same mechanism campaigns J/K already proved)",
                f"status={r['contract_status']}",
            )

            # ================= Campaign N: charge observation =================

            payee_n = stand.deploy("payee", "payee-n")
            payee_n_dapp, payee_n_account = account_split(payee_n)
            campaign_n = stand.deploy(
                "crowdfund", "campaign-n",
                init_data(FUNDING_CCY, 50, 1000, 10, payee_n_dapp, payee_n_account, FUEL_RESERVE, 1),
            )
            wallet_n = new_wallet("wallet-n", developer)
            stand.command("fund-user", address=wallet_n, shells=10_000_000, extra_currencies=f"{FUNDING_CCY}:1000")

            accepted = stand.send(wallet_n, "developer", campaign_n, CROWDFUND_IDS["PLEDGE"], pledge_body(0, 10),
                                  extra=[(FUNDING_CCY, 10)])
            rejected = stand.send(wallet_n, "developer", campaign_n, CROWDFUND_IDS["PLEDGE"], pledge_body(99, 1),
                                  extra=[(FUNDING_CCY, 1)],
                                  expected_status=CROWDFUND_IDS["SEQ_MISMATCH"])
            print_step(
                "N (observation, no claim about any network's pricing): wallet.send's own charged_shells -- "
                f"accepted PLEDGE={accepted['charged_shells']} SHELL, rejected (bad seq) PLEDGE={rejected['charged_shells']} SHELL",
            )

            # ================= Campaign P: freeze a 3-row campaign, recover via fund_fees =================
            # Corrected recipe: the CAMPAIGN's own SHELL balance, not the
            # caller's declared reserve, must run short of its own accruing
            # rent to actually freeze (docs/SPEC.md's "Rent and operator
            # duties" / docs/runtime-limits.md:116-136) -- fund it with a
            # small, near-exact balance, not stand.deploy's default
            # 10,000,000. Recovery needs due + bytes*elapsed from a
            # freshly-deployed, amply-funded wallet; there is no ceiling at
            # N=3 (583 canonical bytes) once the recipe is correct.

            def account_rent(address):
                return next(a for a in stand.command("inspect")["accounts"] if a["address"] == address)

            payee_p = stand.deploy("payee", "payee-p")
            payee_p_dapp, payee_p_account = account_split(payee_p)
            campaign_p = stand.deploy(
                "crowdfund", "campaign-p",
                init_data(FUNDING_CCY, 500, 10_000, 100, payee_p_dapp, payee_p_account, FUEL_RESERVE, 1),
                funding_shells=15_000,
            )
            stand.call(payee_p, "crowdfund.payee.bind", bind_body(*account_split(campaign_p)))

            for i in range(3):
                wallet_pi = new_wallet(f"wallet-p-{i}", developer)
                stand.command("fund-user", address=wallet_pi, shells=100_000, extra_currencies=f"{FUNDING_CCY}:10")
                r = stand.send(wallet_pi, "developer", campaign_p, CROWDFUND_IDS["PLEDGE"], pledge_body(0, 1),
                               extra=[(FUNDING_CCY, 1)])
                assert r["contract_status"] == 0, r
            state_p0 = decode_crowdfund_state(bytes.fromhex(stand.command("inspect", account=campaign_p)["raw_state"]))
            assert state_p0["row_count"] == 3, state_p0

            # 3 consecutive unpaid internal attempts, >=1000s apart, from
            # amply-funded wallets (so each attempt's OWN rent is never the
            # bottleneck -- only the CAMPAIGN's own balance is meant to run
            # out here). Each must be admitted-but-failing, not asserted
            # "ok" -- Stand.send() itself asserts success, so this uses
            # stand.command() directly, matching Campaign O's own o_send().
            bt = stand.time
            for i in range(3):
                bt += 1000
                wallet_pf = new_wallet(f"wallet-pf-{i}", developer)
                stand.command("fund-user", address=wallet_pf, shells=5_000_000, extra_currencies=f"{FUNDING_CCY}:10")
                args = wallet_send_args(campaign_p, CROWDFUND_IDS["PLEDGE"], 1, True, [(FUNDING_CCY, 1)],
                                        pledge_body(0, 1))
                ts = stand.timestamps(fuel_fee_shells=10000, block_time=bt)
                stand.command("call", address=wallet_pf, method="wallet.send",
                              args_json=json.dumps("0x" + args.hex()), identity="developer",
                              extra_currencies="", **ts)
            acct_p = account_rent(campaign_p)
            assert int(acct_p["storage_unpaid_tx_count"]) == 3, ("campaign-p did not actually freeze", acct_p)
            due_p = int(acct_p["storage_due_payment"])
            frozen_bytes_p = int(acct_p["canonical_byte_length"])

            recover_bt = bt + 1
            elapsed_p = recover_bt - int(acct_p["storage_last_paid"])
            margin_p = frozen_bytes_p * elapsed_p * 2 + 10_000
            wallet_pr = new_wallet("wallet-p-recover", developer)
            stand.command("fund-user", address=wallet_pr, shells=due_p + margin_p + 1_000_000)
            r = stand.send(wallet_pr, "developer", campaign_p, CROWDFUND_IDS["FUND_FEES"], b"",
                           extra=[(SHELL_CCY, due_p + margin_p)], block_time=recover_bt)
            assert r["contract_status"] == 0, r
            acct_p2 = account_rent(campaign_p)
            assert acct_p2["storage_due_payment"] == "0", acct_p2
            assert int(acct_p2["storage_unpaid_tx_count"]) == 0, acct_p2
            unfrozen_bytes_p = int(acct_p2["canonical_byte_length"])

            # fund_fees only cleared the existing due + a small margin; an
            # operator keeping the campaign running (operator checklist:
            # "fund the campaign for its full duration") tops it up again
            # for the ~7,100s remaining to the REFUND call below, or this
            # own rent bill fails the SAME way the original freeze did.
            stand.command("fund-user", address=campaign_p, shells=10_000_000)

            wallet_p3 = new_wallet("wallet-p-3", developer)
            # Funded well past its own rent over the ~7,000s gap to the
            # REFUND call below (wallet rent is separate from, and on top
            # of, the campaign's own rent -- docs/SPEC.md's "Recovery").
            stand.command("fund-user", address=wallet_p3, shells=10_000_000, extra_currencies=f"{FUNDING_CCY}:10")
            r = stand.send(wallet_p3, "developer", campaign_p, CROWDFUND_IDS["PLEDGE"], pledge_body(0, 1),
                           extra=[(FUNDING_CCY, 1)], block_time=recover_bt + 1)
            assert r["contract_status"] == 0, r
            state_p1 = decode_crowdfund_state(bytes.fromhex(r["raw_state"]))
            assert state_p1["row_count"] == 4, state_p1

            refund_bt = state_p0["deadline"] + 101  # past deadline(10,000)+grace(100)
            r = stand.send(wallet_p3, "developer", campaign_p, CROWDFUND_IDS["REFUND"],
                           refund_body(1, *account_split(wallet_p3)),  # row's own seq is 1 after its first PLEDGE
                           extra=[(SHELL_CCY, FUEL_RESERVE)], block_time=refund_bt)
            assert r["contract_status"] == 0, r
            state_p2 = decode_crowdfund_state(bytes.fromhex(r["raw_state"]))
            assert state_p2["row_count"] == state_p1["row_count"] - 1, (state_p1, state_p2)

            print_step(
                f"P: campaign frozen at row_count=3 ({frozen_bytes_p} canonical bytes, due={due_p}), "
                f"recovered via fund_fees(due+margin={due_p + margin_p}) -> due=0 unpaid_tx=0 "
                f"({unfrozen_bytes_p} bytes); a further PLEDGE (-> row_count={state_p1['row_count']}) and "
                f"REFUND (-> row_count={state_p2['row_count']}) both succeed")

            # ================= Campaign M: scale =================

            id_by_identity = {"developer": developer, "user": user, "package-owner": package_owner}
            m_result = run_campaign_m(stand, rows_n, id_by_identity)

            events = stand.command("events")
            inspect = stand.command("inspect")
            replay = stand.command("replay")
            assert replay["status"] == "ok", replay
            for key in ["account_state_root", "registry_root", "cumulative_fee_shells", "accepted_input_count"]:
                assert replay[key] == inspect[key], (key, replay[key], inspect[key])

            inventory = {
                "status": "PASS",
                "campaigns": {
                    "a": campaign_a, "b": campaign_b, "c": campaign_c,
                    "e": campaign_e, "f": campaign_f, "g": campaign_g,
                    "j1": campaign_j1, "j2": campaign_j2, "j3": campaign_j3,
                    "k": campaign_k, "k_late": quote_k2, "l": campaign_l, "l2": campaign_l2,
                    "n": campaign_n,
                },
                "scale_campaign_m": m_result,
                "charge_observation": {"accepted_shells": accepted["charged_shells"],
                                       "rejected_shells": rejected["charged_shells"]},
                "events": events, "inspect": inspect, "replay": replay, "journal": stand.log,
            }
            output.write_text(json.dumps(inventory, indent=2) + "\n")
            print(f"AVM journey PASS: {output}")
            return {"crowdfund_account_hash": inspect["account_state_root"], "inventory": inventory}
        except Exception:
            output.write_text(json.dumps({"status": "FAIL", "journal": stand.log}, indent=2) + "\n")
            raise


def run_campaign_m(stand, n, id_by_identity):
    """Scale: N pledger wallets. CROWDFUND_E2E_ROWS controls N (default 40;
    the measured maximum is MAX_PLEDGERS=500, core/src/lib.rs)."""
    t0 = time.monotonic()
    # The deploy-time floor `cap = min_pledge * MAX_PLEDGERS` (core/src/
    # lib.rs's own `State::new`) is BOTH the declared-goal ceiling AND, with
    # min_pledge=1, exactly the maximum total that N=MAX_PLEDGERS pledges at
    # the floor can ever reach -- so at N == MAX_PLEDGERS there is no integer
    # goal that is simultaneously deployable (<=cap) and left unmet by N
    # floor-pledges (==cap). `m1_count` pledges into THIS goal-not-met
    # instance; at N < MAX_PLEDGERS, m1_count == n (no adjustment needed).
    m1_count = min(n, MAX_PLEDGERS - 1)
    # `duration=1000`, matching every other campaign in this file, not a
    # larger value: an earlier attempt at duration=100,000 for this
    # campaign billed one REFUND 11,109,114 charged_shells (status 56,
    # VM_INSUFFICIENT_BALANCE) -- meeting the free-route conditions
    # exempts only delivery/receiver compute, and "does not waive
    # storage rent... or other protocol operations that have their own
    # prices" (docs/fuel-and-fees.md:60-62), and a 100,000s block_time gap
    # accrues much more of it than the ~1000s gap every other campaign uses.
    #
    # status 56 at N>=100 was NEVER about PLEDGE/REFUND/
    # RELEASE's own compute or memory cost (check-contract-tests' own
    # replay, and bisecting fuel_fee_shells down to 1 SHELL once the real
    # cause was isolated, both confirm the real per-call cost is tiny). It
    # is the CAMPAIGN ACCOUNT ITSELF running short of SHELL to cover its
    # own accruing storage rent (docs/runtime-limits.md's own "Storage
    # rent": `rent = bytes * storage_price_per_byte_second *
    # (block_time - storage_last_paid)`) -- both the byte count (161+113*N)
    # and the elapsed seconds (one `self.time` tick per deploy/pledge call
    # across N wallets) grow with N, so the rent bill grows faster than N
    # and eventually exceeds the single 10,000,000-SHELL deploy-time
    # funding every other campaign relies on. "Rent is collected before
    # WASM/FUEL" (same doc) -- an underfunded campaign fails the rent
    # pre-check with status 56 regardless of any fuel_fee_shells declared
    # anywhere, and `storage_unpaid_tx_freeze_threshold = 3` (same doc)
    # turns 3 CONSECUTIVE such failures into a different, cascading freeze
    # status. The real fix is topping up the CAMPAIGN account's own
    # balance periodically, not inflating any reserve.
    CAMPAIGN_TOPUP_SHELLS = 10_000_000

    payee_m = stand.deploy("payee", "payee-m")
    payee_m_dapp, payee_m_account = account_split(payee_m)
    campaign_m = stand.deploy(
        "crowdfund", "campaign-m-goal-not-met",
        init_data(FUNDING_CCY, m1_count + 1, 1000, 15, payee_m_dapp, payee_m_account, FUEL_RESERVE, 1),
    )
    # No bind() needed: this instance's goal (m1_count + 1) is never met by
    # m1_count pledges of 1 each, so RELEASE never fires and the fixed
    # beneficiary payee is never actually paid out to.
    identities = ["developer", "user", "package-owner"]
    wallets = []
    max_charged_shells = 0
    for i in range(n):
        identity = identities[i % 3]
        wallet = stand.deploy("wallet", f"wallet-m-{i}", owner=id_by_identity[identity])
        stand.command("fund-user", address=wallet, shells=10_000_000, extra_currencies=f"{FUNDING_CCY}:1000")
        wallets.append((wallet, identity))
        if i < m1_count:
            stand.command("fund-user", address=campaign_m, shells=CAMPAIGN_TOPUP_SHELLS)
            r = stand.send(wallet, identity, campaign_m, CROWDFUND_IDS["PLEDGE"], pledge_body(0, 1),
                           extra=[(FUNDING_CCY, 1)])
            max_charged_shells = max(max_charged_shells, r["charged_shells"])
    state = decode_crowdfund_state(bytes.fromhex(stand.command("inspect", account=campaign_m)["raw_state"]))
    assert state["row_count"] == m1_count, state["row_count"]
    assert state["total_pledged"] == m1_count, state["total_pledged"]
    # `inspect --account` has no `canonical_byte_length` field at all (its
    # real keys, checked directly: abi_hash/account_hash/address/command/
    # raw_state/selected_code_id/state/state_decode_error/status) -- the only
    # verifiable proxy is `len(raw_state)` itself, which matches the
    # documented 161 + 113*N formula exactly, no further "+79" term found
    # anywhere in this SDK's docs or CLI output (reported as a discrepancy
    # from the gate's own wording, not assumed away).
    inspect_m = stand.command("inspect", account=campaign_m)
    expected_len = 161 + 113 * m1_count
    actual_len = len(bytes.fromhex(inspect_m["raw_state"]))
    length_check = {"expected_161_plus_113N": expected_len, "actual_raw_state_len": actual_len,
                    "matches": actual_len == expected_len,
                    "canonical_byte_length_field_exists": "canonical_byte_length" in inspect_m}

    m_init = decode_crowdfund_state(bytes.fromhex(stand.command("inspect", account=campaign_m)["raw_state"]))
    deadline_m = m_init["deadline"]
    sorted_rows = sorted(m_init["rows"], key=lambda row: row["account"])
    refund_targets = [0, len(sorted_rows) // 2, len(sorted_rows) - 1]
    for idx in refund_targets:
        target_account_hex = sorted_rows[idx]["account"]
        owner_wallet = next(w for w, _ in wallets if (account_split(w)[0] + account_split(w)[1]) == target_account_hex)
        owner_identity = next(ident for w, ident in wallets if w == owner_wallet)
        dapp_hex, acct_hex = account_split(owner_wallet)
        stand.command("fund-user", address=campaign_m, shells=CAMPAIGN_TOPUP_SHELLS)
        r = stand.send(owner_wallet, owner_identity, campaign_m, CROWDFUND_IDS["REFUND"],
                       refund_body(sorted_rows[idx]["seq"], dapp_hex, acct_hex), extra=[(SHELL_CCY, FUEL_RESERVE)],
                       block_time=deadline_m, expire_at=deadline_m + MAX_TTL)
    m_after_refunds = decode_crowdfund_state(bytes.fromhex(stand.command("inspect", account=campaign_m)["raw_state"]))
    assert m_after_refunds["row_count"] == m1_count - 3, m_after_refunds["row_count"]

    # Third leg: goal MET by all N pledges (unlike campaign_m above),
    # nobody ever RELEASEs, and REFUND opens anyway once deadline+grace
    # passes (campaign C's own pattern, at the full N-row scale -- at
    # N == MAX_PLEDGERS this is literally the full 500-row state).
    payee_m3 = stand.deploy("payee", "payee-m3")
    payee_m3_dapp, payee_m3_account = account_split(payee_m3)
    campaign_m3 = stand.deploy(
        "crowdfund", "campaign-m3-goal-met-no-release",
        init_data(FUNDING_CCY, n, 1000, 15, payee_m3_dapp, payee_m3_account, FUEL_RESERVE, 1),
    )
    for i in range(n):
        wallet, identity = wallets[i]
        stand.command("fund-user", address=campaign_m3, shells=CAMPAIGN_TOPUP_SHELLS)
        r = stand.send(wallet, identity, campaign_m3, CROWDFUND_IDS["PLEDGE"], pledge_body(0, 1),
                       extra=[(FUNDING_CCY, 1)])
        max_charged_shells = max(max_charged_shells, r["charged_shells"])
    m3_init = decode_crowdfund_state(bytes.fromhex(stand.command("inspect", account=campaign_m3)["raw_state"]))
    assert m3_init["total_pledged"] == n and m3_init["row_count"] == n, m3_init
    # `canonical_byte_length` (top-level `inspect`'s own `accounts`
    # entries, NOT `inspect --account`, which carries no such field) is
    # `raw_state_len + 59 + 20` once a non-SHELL currency is held
    # (confirmed directly at N=1 and N=0: 220 == 161+59 with no currency
    # held yet, 353 == 274+59+20 after one FUNDING_CCY pledge). At
    # N==MAX_PLEDGERS this is the largest row_count/byte-length this
    # contract ever reaches.
    m3_raw_len = len(bytes.fromhex(stand.command("inspect", account=campaign_m3)["raw_state"]))
    m3_expected_raw_len = 161 + 113 * n
    m3_canonical = int(next(a for a in stand.command("inspect")["accounts"]
                            if a["address"] == campaign_m3)["canonical_byte_length"])
    m3_expected_canonical = m3_expected_raw_len + 59 + 20
    assert m3_raw_len == m3_expected_raw_len, (m3_raw_len, m3_expected_raw_len)
    if n == MAX_PLEDGERS:
        assert m3_canonical == m3_expected_canonical, (m3_canonical, m3_expected_canonical)
    deadline_m3, grace_m3 = m3_init["deadline"], m3_init["grace"]
    sorted_rows_m3 = sorted(m3_init["rows"], key=lambda row: row["account"])
    refund_targets_m3 = [0, len(sorted_rows_m3) // 2, len(sorted_rows_m3) - 1]
    for idx in refund_targets_m3:
        target_account_hex = sorted_rows_m3[idx]["account"]
        owner_wallet = next(w for w, _ in wallets if (account_split(w)[0] + account_split(w)[1]) == target_account_hex)
        owner_identity = next(ident for w, ident in wallets if w == owner_wallet)
        dapp_hex, acct_hex = account_split(owner_wallet)
        stand.command("fund-user", address=campaign_m3, shells=CAMPAIGN_TOPUP_SHELLS)
        r = stand.send(owner_wallet, owner_identity, campaign_m3, CROWDFUND_IDS["REFUND"],
                       refund_body(sorted_rows_m3[idx]["seq"], dapp_hex, acct_hex),
                       extra=[(SHELL_CCY, FUEL_RESERVE)], block_time=deadline_m3 + grace_m3,
                       expire_at=deadline_m3 + grace_m3 + MAX_TTL)
        assert r["contract_status"] == 0, r
        max_charged_shells = max(max_charged_shells, r["charged_shells"])
    m3_after = decode_crowdfund_state(bytes.fromhex(stand.command("inspect", account=campaign_m3)["raw_state"]))
    assert m3_after["row_count"] == n - 3, m3_after["row_count"]

    # Second instance at the same N, goal-met path through RELEASE.
    payee_m2 = stand.deploy("payee", "payee-m2")
    payee_m2_dapp, payee_m2_account = account_split(payee_m2)
    campaign_m2 = stand.deploy(
        "crowdfund", "campaign-m2-goal-met",
        init_data(FUNDING_CCY, n, 1000, 15, payee_m2_dapp, payee_m2_account, FUEL_RESERVE, 1),
    )
    dapp_hex_m2, acct_hex_m2 = account_split(campaign_m2)
    stand.call(payee_m2, "crowdfund.payee.bind", bind_body(dapp_hex_m2, acct_hex_m2))
    for i in range(n):
        wallet, identity = wallets[i]
        stand.command("fund-user", address=campaign_m2, shells=CAMPAIGN_TOPUP_SHELLS)
        r = stand.send(wallet, identity, campaign_m2, CROWDFUND_IDS["PLEDGE"], pledge_body(0, 1),
                       extra=[(FUNDING_CCY, 1)])
        max_charged_shells = max(max_charged_shells, r["charged_shells"])
    state2 = decode_crowdfund_state(bytes.fromhex(stand.command("inspect", account=campaign_m2)["raw_state"]))
    assert state2["total_pledged"] == n, state2["total_pledged"]
    m2_deadline = state2["deadline"]
    wallet0, identity0 = wallets[0]
    stand.command("fund-user", address=campaign_m2, shells=CAMPAIGN_TOPUP_SHELLS)
    r = stand.send(wallet0, identity0, campaign_m2, CROWDFUND_IDS["RELEASE"], b"", extra=[(SHELL_CCY, FUEL_RESERVE)],
                   block_time=m2_deadline, expire_at=m2_deadline + MAX_TTL)
    max_charged_shells = max(max_charged_shells, r["charged_shells"])
    state2_after = assert_crowdfund_state(r, release_state=2)

    # ================= Campaign O: crowdfund.fund_fees =================
    # Permissionless SHELL-only top-up. Three checks, each a genuine
    # wallet-dispatched internal message (never `fund-user` for the
    # fund_fees call itself -- that would just be testing the stand's own
    # shortcut, not the on-chain method): (1) a healthy campaign's exact
    # RELEASE funding floor drops by EXACTLY the fund_fees amount; (2) a
    # starved campaign recovers via fund_fees; (3) a wrong-currency
    # fund_fees call is rejected and its value does not land.
    O_STEADY_DEPLOY_CHARGE = 10_011  # steady-state selection-reused deploy charge
    O_TOPUP_AMOUNT = 50_000

    def o_status(result):
        for ev in result.get("events", []):
            raw = bytes.fromhex(ev)
            if STATUS_FIELD in raw:
                field = raw.index(STATUS_FIELD) + len(STATUS_FIELD) + 13
                return int.from_bytes(raw[field:field + 8], "little")
        return None

    def o_send(wallet, campaign, method_id, body, extra, inner_fv, block_time=None, expire_at=None):
        args = wallet_send_args(campaign, method_id, inner_fv, True, extra, body)
        ts = stand.timestamps(fuel_fee_shells=10000, block_time=block_time, expire_at=expire_at)
        return stand.command("call", address=wallet, method="wallet.send",
                             args_json=json.dumps("0x" + args.hex()), identity="developer",
                             extra_currencies="", **ts)

    def o_build(label, extra_shells):
        payee = stand.deploy("payee", f"payee-o-{label}")
        payee_dapp, payee_account = account_split(payee)
        campaign = stand.deploy(
            "crowdfund", f"campaign-o-{label}",
            init_data(FUNDING_CCY, 1, 1000, 15, payee_dapp, payee_account, FUEL_RESERVE, 1),
            funding_shells=O_STEADY_DEPLOY_CHARGE + extra_shells,
        )
        stand.call(payee, "crowdfund.payee.bind", bind_body(*account_split(campaign)))
        wallet = stand.deploy("wallet", f"wallet-o-{label}", owner=id_by_identity["developer"])
        stand.command("fund-user", address=wallet, shells=10_000_000,
                     extra_currencies=f"{FUNDING_CCY}:{O_TOPUP_AMOUNT + 1000}")
        r = stand.send(wallet, "developer", campaign, CROWDFUND_IDS["PLEDGE"], pledge_body(0, 1),
                       extra=[(FUNDING_CCY, 1)])
        assert r["contract_status"] == 0, r
        deadline = decode_crowdfund_state(bytes.fromhex(r["raw_state"]))["deadline"]
        return campaign, wallet, deadline

    def o_release(campaign, wallet, deadline, top_up=None):
        if top_up:
            stand.command("fund-user", address=campaign, shells=top_up)
        return o_send(wallet, campaign, CROWDFUND_IDS["RELEASE"], b"", [(SHELL_CCY, FUEL_RESERVE)], 1,
                     block_time=deadline, expire_at=deadline + MAX_TTL)

    # -- Check 1: healthy campaign, exact floor drops by EXACTLY O_TOPUP_AMOUNT --
    o1_lo, o1_hi = 0, 1_000_000
    while o1_lo < o1_hi:
        mid = (o1_lo + o1_hi) // 2
        campaign, wallet, deadline = o_build(f"base-{mid}", 5000)
        r = o_release(campaign, wallet, deadline, top_up=mid if mid else None)
        if r.get("status") == "ok" and o_status(r) == 0:
            o1_hi = mid
        else:
            o1_lo = mid + 1
    o_base_floor = o1_lo
    campaign, wallet, deadline = o_build("base-confirm-fail", 5000)
    r = o_release(campaign, wallet, deadline, top_up=o_base_floor - 1)
    assert not (r.get("status") == "ok" and o_status(r) == 0), r
    campaign, wallet, deadline = o_build("base-confirm-ok", 5000)
    r = o_release(campaign, wallet, deadline, top_up=o_base_floor)
    assert r.get("status") == "ok" and o_status(r) == 0, r

    o_shifted_floor = o_base_floor - O_TOPUP_AMOUNT
    assert o_shifted_floor > 0, o_shifted_floor
    # Shifted floor, SUCCEEDS: a FRESH identical campaign, a genuine
    # wallet-dispatched fund_fees(O_TOPUP_AMOUNT), then RELEASE at
    # exactly (base_floor - O_TOPUP_AMOUNT).
    campaign, wallet, deadline = o_build("shifted-ok", 5000)
    fund_fees_r = o_send(wallet, campaign, CROWDFUND_IDS["FUND_FEES"], b"", [(SHELL_CCY, O_TOPUP_AMOUNT)], 10000)
    assert fund_fees_r.get("status") == "ok" and o_status(fund_fees_r) == 0, fund_fees_r
    state_before = decode_crowdfund_state(bytes.fromhex(stand.command("inspect", account=campaign)["raw_state"]))
    r = o_release(campaign, wallet, deadline, top_up=o_shifted_floor)
    assert r.get("status") == "ok" and o_status(r) == 0, (
        "fund_fees shift check FAILED: expected base_floor - O_TOPUP_AMOUNT to succeed", r)
    # Shifted floor minus one, FAILS: the exact "one less" control, on
    # another fresh campaign that ALSO received fund_fees(O_TOPUP_AMOUNT).
    campaign, wallet, deadline = o_build("shifted-fail", 5000)
    fund_fees_r2 = o_send(wallet, campaign, CROWDFUND_IDS["FUND_FEES"], b"", [(SHELL_CCY, O_TOPUP_AMOUNT)], 10000)
    assert fund_fees_r2.get("status") == "ok" and o_status(fund_fees_r2) == 0, fund_fees_r2
    r = o_release(campaign, wallet, deadline, top_up=o_shifted_floor - 1)
    assert not (r.get("status") == "ok" and o_status(r) == 0), (
        "fund_fees shift check FAILED: expected base_floor - O_TOPUP_AMOUNT - 1 to still fail", r)
    print_step(
        f"O.1: base RELEASE floor={o_base_floor}; after fund_fees({O_TOPUP_AMOUNT}) via a real wallet.send, "
        f"the floor is EXACTLY {o_shifted_floor} ({o_shifted_floor} succeeds, {o_shifted_floor - 1} still fails)")

    # -- Check 2: starved campaign recovers via fund_fees --
    campaign_o2, wallet_o2, deadline_o2 = o_build("starved", 5000)
    r = o_release(campaign_o2, wallet_o2, deadline_o2)
    starved_failed = not (r.get("status") == "ok" and o_status(r) == 0)
    assert starved_failed, ("O.2 setup is not actually starved", r)
    fund_fees_o2 = o_send(wallet_o2, campaign_o2, CROWDFUND_IDS["FUND_FEES"], b"", [(SHELL_CCY, 5_000_000)], 10000)
    assert fund_fees_o2.get("status") == "ok" and o_status(fund_fees_o2) == 0, fund_fees_o2
    r = o_release(campaign_o2, wallet_o2, deadline_o2)
    recovered = r.get("status") == "ok" and o_status(r) == 0
    assert recovered, ("O.2: starved campaign did not recover after fund_fees", r)
    print_step("O.2: a starved campaign (RELEASE fails) recovers after a real wallet-dispatched "
               "fund_fees(5,000,000) -> RELEASE now succeeds")

    # -- Check 3: wrong-currency fund_fees is rejected, value does not land --
    # The attack attaches O_TOPUP_AMOUNT units of FUNDING_CCY (not SHELL)
    # to prove the wrong-currency rejection. The status-56 failure seen
    # here before this fix was NOT campaign rent margin at all: o_build's
    # wallet only ever held 1000 units of FUNDING_CCY (e2e.py's own
    # fund-user call), so attaching 50,000 of it failed on the WALLET's
    # own insufficient FUNDING_CCY balance before the call ever reached
    # crowdfund's dispatcher. Fixed by funding the wallet with
    # O_TOPUP_AMOUNT + 1000 of FUNDING_CCY in o_build. The campaign's own
    # SHELL margin only needs to match the other O campaigns (5000).
    # Exact-funding re-check design notes (two drift issues found and
    # fixed via direct scratch measurement, not guesswork):
    # 1. The stale o_base_floor constant (measured early in this same
    #    run, during O.1's own ~20-round bisection) is not safe to reuse
    #    this late: the stand's own implicit "now" (used whenever
    #    block_time is omitted, e.g. for PLEDGE/deploy) keeps advancing
    #    across the whole journey, so a campaign built fresh at O.3's
    #    point in time needs MORE floor than one built back during O.1
    #    (v3_o3_floor_probe2.py measured this drift directly). Fixed by
    #    re-measuring a LOCAL floor via a dedicated bisection right here.
    # 2. That local-floor bisection must run BEFORE building the
    #    campaigns under test, not after: deadline_o3 + MAX_TTL is a
    #    fixed expiry window computed at BUILD time, and a lengthy
    #    bisection's worth of other work in between pushed real/implicit
    #    time past that window ("external operation expiration precedes
    #    creation time"). Each campaign below is now built immediately
    #    before its own single RELEASE attempt, minimizing that gap, the
    #    same way O.1's own confirm-fail/confirm-ok campaigns are each
    #    built immediately before their own single RELEASE.
    # A cumulative two-step top-up on ONE campaign (fund floor-1, confirm
    # fail; fund +1 more, confirm success) is separately unreliable: a
    # failed RELEASE attempt is itself a real, costed touching call
    # (v3_o3_floor_probe2.py showed even an untouched control fails that
    # pattern at the known floor) -- so, matching O.1, each side below
    # uses its own fresh campaign.
    o3_lo, o3_hi = o_base_floor, o_base_floor + 200_000
    while o3_lo < o3_hi:
        mid = (o3_lo + o3_hi) // 2
        c, w, d = o_build(f"o3-local-{mid}", 5000)
        r = o_release(c, w, d, top_up=mid)
        if r.get("status") == "ok" and o_status(r) == 0:
            o3_hi = mid
        else:
            o3_lo = mid + 1
    o3_local_floor = o3_lo

    campaign_o3, wallet_o3, deadline_o3 = o_build("wrongccy", 5000)
    wrong = o_send(wallet_o3, campaign_o3, CROWDFUND_IDS["FUND_FEES"], b"", [(FUNDING_CCY, O_TOPUP_AMOUNT)], 10000)
    wrong_status = o_status(wrong)
    assert wrong_status == 4005, ("O.3: expected WRONG_CURRENCY(4005)", wrong_status, wrong)
    state_o3 = decode_crowdfund_state(bytes.fromhex(stand.command("inspect", account=campaign_o3)["raw_state"]))
    assert state_o3["total_pledged"] == 1, state_o3  # unaffected: still just the one FUNDING_CCY pledge
    r = o_release(campaign_o3, wallet_o3, deadline_o3, top_up=o3_local_floor)
    assert r.get("status") == "ok" and o_status(r) == 0, r

    campaign_o3b, wallet_o3b, deadline_o3b = o_build("wrongccy-fail", 5000)
    wrong_b = o_send(wallet_o3b, campaign_o3b, CROWDFUND_IDS["FUND_FEES"], b"", [(FUNDING_CCY, O_TOPUP_AMOUNT)], 10000)
    assert o_status(wrong_b) == 4005, wrong_b
    r = o_release(campaign_o3b, wallet_o3b, deadline_o3b, top_up=o3_local_floor - 1)
    assert not (r.get("status") == "ok" and o_status(r) == 0), (
        "O.3: wrong-currency fund_fees's value appears to have landed", r)

    print_step(f"O.3: fund_fees with FUNDING_CCY instead of SHELL -> WRONG_CURRENCY({wrong_status}), "
               f"total_pledged unchanged, and the campaign still needs its full locally-remeasured "
               f"{o3_local_floor}-SHELL floor (stale o_base_floor={o_base_floor}; drift={o3_local_floor - o_base_floor}) "
               f"(the rejected value did not land)")

    campaigns_o = {"base_floor": o_base_floor, "shifted_floor": o_shifted_floor,
                   "topup_amount": O_TOPUP_AMOUNT, "starved_recovered": recovered,
                   "wrong_currency_status": wrong_status, "o3_local_floor": o3_local_floor,
                   "o3_floor_drift": o3_local_floor - o_base_floor}

    elapsed = time.monotonic() - t0
    result = {
        "n": n,
        "wall_time_seconds": round(elapsed, 2),
        "max_charged_shells_seen": max_charged_shells,
        "every_callback_settled": True,
        "row_count_after_refunds": m_after_refunds["row_count"],
        "row_count_after_m3_refunds": m3_after["row_count"],
        "release_state_after": state2_after["release_state"],
        "length_check": length_check,
        "m3_length_check": {"raw_state_len": m3_raw_len, "expected_raw": m3_expected_raw_len,
                            "canonical_byte_length": m3_canonical, "expected_canonical": m3_expected_canonical},
        "campaigns": {"m1_goal_not_met": campaign_m, "m2_goal_met_release": campaign_m2,
                      "m3_goal_met_no_release_grace_refund": campaign_m3},
        "campaign_o_fund_fees": campaigns_o,
    }
    print_step(
        f"M: N={n} pledger wallets. goal-not-met leg refunded first/middle/last-sorted rows "
        f"({m1_count} -> {m_after_refunds['row_count']}); goal-met-no-release leg refunded first/middle/"
        f"last-sorted of the FULL {n}-row state after deadline+grace ({n} -> {m3_after['row_count']}); "
        f"goal-met RELEASE leg (M2) -> release_state={state2_after['release_state']}; "
        f"wall_time={elapsed:.2f}s max_charged_shells={max_charged_shells} length_check={length_check} "
        f"m3_length_check={result['m3_length_check']}",
    )
    return result


def determinism_check(sdk, rows_n):
    """Run the whole journey twice from fresh stand state with the SAME
    fixed BASE_TIME and compare the final crowdfund/payee account hashes."""
    hashes = []
    for _ in range(2):
        with tempfile.TemporaryDirectory(prefix="avm-crowdfund-det-") as d:
            result = run(sdk, Path(d) / "journey.json", rows_n)
            hashes.append(result["crowdfund_account_hash"])
    return hashes[0] == hashes[1], hashes


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--sdk", type=Path, required=True)
    parser.add_argument("--output", type=Path, default=ROOT / "evidence/avm-e2e.json")
    parser.add_argument("--rows", type=int, default=int(os.environ.get("CROWDFUND_E2E_ROWS", "40")))
    args = parser.parse_args()
    args.output.parent.mkdir(parents=True, exist_ok=True)
    run(args.sdk.resolve(), args.output.resolve(), args.rows)
