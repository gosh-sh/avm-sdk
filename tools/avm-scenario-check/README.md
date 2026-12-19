# AVM Scenario Check

A read-only Rust CLI for turning Shellnet test evidence into a scoped CI verdict.
It compares saved evidence to a separate expectation file. It has no wallet,
keys, signer, deployment, minting, or transaction-submission code.

## Quick start

Requirements: Rust 1.85 or newer. Python 3 is only needed for the optional
live collector. The checked-in wallet fixture is synthetic and uses the SDK
0.6.8 wallet event shape.

```sh
cargo test --locked
cargo run --locked -- examples/wallet-scenario.json examples/wallet-evidence.json \
  --summary summary.md > report.json
```

| Verdict | Exit | Meaning |
| --- | --- | --- |
| PASS | 0 | All required observations match the expectations. |
| FAIL | 1 | At least one matched observation contradicts the expectations. |
| INCONCLUSIVE | 2 | Evidence is absent, delayed, invalid or ambiguous, without a proven contradiction. |

The JSON report goes to stdout. The optional Markdown summary is written to a
new file. The CI workflow tests all three exit paths and uploads both reports.
A contractual refusal such as callback status `3004` can be a PASS when that
specific failure is the expected outcome of the scenario.

## What is compared

The scenario pins full source and SDK commit labels, the expected external
message hash and destination, the wallet's full callback source address,
the **internal cause message hash**, and an expected status in an inclusive
block-time window. Each required account has an expected active code hash and
can declare exact or ranged before/after raw ECC balances. ECC balances are
canonical decimal strings and parsed exactly as `u128`; a missing currency in
a valid balance map is zero. At least one balance rule is required.

The verifier rejects ambiguous callback matches. A callback with the right
hash but a different DApp, wallet or time window cannot satisfy the check.
A matching external `consumed` receipt is an admission observation, not an
execution verdict. A missing callback may just be late GraphQL indexing.
Failure to read an account does not establish a zero balance or prove a
rejected deployment.

## Collect from the official Shellnet reader

Use `scripts/collect.py before SCENARIO --sdk-reader SDK/examples/wallet/shellnet_read.py`
and save stdout to `before.json` before sending anything. The "before" step
only needs the account list. Run the SDK wallet scenario separately as you
normally would. Keep its original JSON receipt, then record the two distinct
message IDs in the scenario. Supply the internal cause from an independently
identified delivery (or from a single-send, cursor-scoped SDK quickstart whose
original evidence you retain), not from an unfiltered callback list.

```sh
python3 -I scripts/collect.py collect scenario.json \
  --sdk-reader SDK/examples/wallet/shellnet_read.py \
  --before before.json --receipt wallet-send.json > evidence.json
cargo run --locked -- scenario.json evidence.json --summary summary.md
```

The collector reads the fixed public Block Manager through the SDK account
reader and paginates only the requested callback address and time window.
Collection errors leave missing observations. Only filtered account fields,
the submission address/status/hash and matching callback rows go into the
evidence. The caller-run SDK action is not part of this tool.

## Scope

This is a check of supplied observations, not a proof of block inclusion or
a security audit. It does not derive the internal cause hash from the external
receipt, certify that commits produced the deployed WASM, or prove that a
balance change came only from this transaction. Use isolated test accounts,
known artifact hashes and clean before/after snapshots. The version and commit
fields are recorded labels, not a verified build attestation.

References: [SDK Shellnet guide](https://github.com/gosh-sh/avm-sdk/blob/072352bac1c682505625d60ed6b92ce6618db63c/docs/network.md#shellnet)
and [wallet quickstart](https://github.com/gosh-sh/avm-sdk/blob/072352bac1c682505625d60ed6b92ce6618db63c/examples/wallet/shellnet-quickstart.sh).
