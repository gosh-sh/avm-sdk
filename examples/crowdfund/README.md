# Crowdfund example

An all-or-nothing crowdfund: pledgers deposit funding currency `C`
before a deadline; if the total reaches a fixed goal by then, a grace
window lets anyone RELEASE the whole pot once to a fixed beneficiary;
once that window elapses, each pledger can REFUND their own amount
instead. No admin, pause, or upgrade path.

Target: AVM SDK 0.6.8 (`main` `072352b`, tag
`avm-dev-11451d4a83c8-sdk-072352bac1c6`). **This is an educational SDK
example — it is not audited and not for production funds.** See
[the specification](docs/SPEC.md) for the byte layout, the methods
table, invariants, capacity/cost measurements and open questions; this
file states only the plain operational facts.

## Wallet-only calls

Every business call (PLEDGE, RELEASE, REFUND, `fund_fees`) is an
internal message dispatched by a wallet (`examples/wallet`), never a
directly-signed external call — this contract declares no owner key,
so the network rejects an external call to it outright. Deploy
(`init`) is the one external mechanism.

## No canonical production payout destination

Every payout — RELEASE to the beneficiary, and REFUND to the
pledger's own chosen destination — requires a deployed contract that
accepts the SDK wallet's own `wallet.receive` method. Any deployed
`examples/wallet` works. `contracts/payee/` is a test-only BIND/REJECT
fixture used only by `scripts/e2e.py` to force deterministic outcomes;
never deploy it as a real payout destination.

## Caps

- `MAX_PLEDGERS = 500` is the hard limit on distinct backers, bound by
  a compile-time assertion against the 65,536-byte canonical-size
  ceiling the local stand uses to pick `FullReplace` over
  `DataPatchList` — see `docs/SPEC.md`'s "State layout".
- `min_pledge` is a deploy-time floor every row's own pledge must
  clear; `min_pledge * MAX_PLEDGERS >= goal` is enforced at `init` so
  a fully slot-filled campaign is always capable of reaching `goal`.

## Fund SHELL before launch, and keep it funded

The campaign pays its own storage rent from its own SHELL on every
call that touches it — PLEDGE, REFUND, RELEASE and `fund_fees` alike.
Callers do not pay the campaign's rent; wallets pay their own rent,
separately, from their own SHELL (the sending wallet's own accrued
rent is a separate cost on top of whatever amount and reserve a
recovery call declares — fund it accordingly, see `docs/SPEC.md`).
Rent accrues regardless of activity, and a third consecutive unpaid
*internal* attempt freezes the account (an external call that cannot
buy fuel is never admitted and does not count). **A frozen campaign is
recoverable at any row count by sending `fund_fees` for at least
`due + canonical_bytes × elapsed_seconds` from an adequately funded
wallet** — fund the campaign for its whole duration and top up before
the freeze threshold, not after, so it never needs this. See
`docs/SPEC.md`'s "Rent and operator duties" for the measured rent
formula, a worked funding example, and the full recovery-path detail.

## RELEASE has no seq

RELEASE is permissionless and state-gated, not tied to any one
caller, so it carries no `expected_seq`. A captured RELEASE call can
be resubmitted freely: `release_state` gates it idempotently, so a
replay cannot do anything beyond what the current state already
allows, though a replay may cost the resubmitter another
`fuel_reserve`. REFUND, unlike RELEASE, does carry an `expected_seq`,
and bumps the row's own `seq` at request time regardless of whether
the settlement later succeeds or fails.

## Build and test

Rust 1.99.1 (guest/contract build) and 1.98.0 (native host tests) with
rustfmt, Clippy and `wasm32-unknown-unknown`, plus Python 3.

```bash
cargo +1.98.0 test --workspace --locked --offline
python3 scripts/check.py \
  --sdk /absolute/path/to/verified/avm-sdk-linux-x86_64 \
  --out /absolute/path/to/crowdfund-check
```

`check.py` builds both contracts, runs fmt/Clippy/all workspace tests,
the canonical method/error ID check
(`python3 scripts/sync_ids.py --check`), the doc/code consistency
checker (`python3 scripts/check_docs.py`), and a real local-stand
journey (`scripts/e2e.py`), every outcome verified by decoding state,
not the outer call status alone.

## Source and license

Part of the AVM SDK examples. See the SDK's own top-level license.
