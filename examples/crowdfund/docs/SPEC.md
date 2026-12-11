# Crowdfund — Specification

Target: AVM SDK 0.6.8 (`main` `072352b`, tag
`avm-dev-11451d4a83c8-sdk-072352bac1c6`). This is an educational SDK
example: it is **not audited and not for production funds**. Every
number below is either cited to an SDK doc (`file:line`) or labeled
"measured on the local stand, SDK 0.6.8" where it comes from running
this example.

An all-or-nothing crowdfund. Pledgers deposit funding currency `C`
before deadline `T`; if the total reaches goal `G` by `T`, a
`grace`-second window lets anyone RELEASE the whole pot once to a
fixed beneficiary; once that window elapses — whether or not RELEASE
succeeded — each pledger can REFUND their own amount instead. Binary,
not proportional, no accumulator. No admin, pause, or upgrade path.

## What it does, and who calls it

Roles: a **pledger** (any wallet) calls PLEDGE and, if the goal is not
met, REFUND; anyone (no caller restriction) calls RELEASE once the
goal is met; a **payout destination** (the beneficiary, or a
pledger's own chosen refund destination) is any deployed contract
that accepts the SDK wallet's own `wallet.receive` method — see
"Delivery" below; a **funder** calls `crowdfund.fund_fees` to top up
the campaign's own rent/fee balance (see "Rent and operator duties").

**Every business call is a wallet-dispatched internal message, not a
directly-signed external call.** This contract declares no
`owner_key_offset` in `avm-contract.toml`, so the network rejects
every external call to it with `AccountKeyNotAllowed` before any
charge and before WASM (`docs/owner-key-and-external-calls.md:25-27`).
`init` (deploy) is the one exception — deploy is always an external
mechanism. All of PLEDGE, RELEASE, REFUND and `fund_fees` are
therefore reached only via some wallet's own `wallet.send`
(`examples/wallet`), and the caller this contract sees is that
wallet's own address (`contracts/crowdfund/src/lib.rs`'s
`require_internal_business_caller`).

**Rows are keyed by the full 64-byte `AccountAddress`
(`dapp_id` + `account_id`), not a 32-byte account id alone.** A
32-byte account id by itself is unsafe as a row key: `dapp_id` is
absent from the account-id preimage (`docs/runtime-limits.md:172`), so
two different DApps can produce the same account id, and a key that
dropped `dapp_id` would let one pledger's wallet silently alias
another's row across DApps.

## Init parameters (124 bytes)

`funding_currency_id:u32 | goal:u128 | duration:u32 | grace:u32 |
beneficiary:AccountAddress(64) | fuel_reserve:u128 | min_pledge:u128`.
Validated at `init`:

- `funding_currency_id != SHELL_CURRENCY_ID` (`2`;
  `docs/fuel-and-fees.md:16`).
- `1 <= goal/min_pledge/fuel_reserve <= MAX_AMOUNT` (`2^64`);
  `beneficiary` nonzero. `init` does not check that `beneficiary` is a
  funded or even a deployed account — see "Operator notes and platform
  caveats".
- `grace >= 1`, and `deadline + grace` must fit `u32` (checked add).
- `min_pledge * MAX_PLEDGERS >= goal` (checked multiply): a deploy-time
  floor, not a success guarantee — a single pledge can exceed
  `min_pledge` by any amount; this only rules out a config that could
  not reach `goal` even with every slot filled at the bare minimum.
- `duration` is **seconds from this `init` call's own `block_time`**,
  not an absolute deadline — the same relative-time convention
  `examples/bounty-escrow` uses for its own `origin_time`
  (`examples/bounty-escrow/contracts/escrow/src/lib.rs`'s
  `state.origin_time = input.context.block_time`). `init` computes
  `deadline = block_time + duration` with a checked add
  (`core/src/lib.rs`'s `State::new`), rejecting `duration == 0` and an
  overflowing sum with `INVALID_DEADLINE` (4017). `init` receives the
  same `MessageInput` as every other call, so `input.context.
  block_time` is a real platform-supplied read
  (`crates/avm-contract-sdk/src/input.rs:297-298`), not an assumption.
  **The constructor bytes themselves are time-independent**: `duration`
  is a fixed relative offset, so the exact same 124 init bytes deployed
  at two different real times produce two different stored absolute
  `deadline` values (campaign K: a deploy quoted
  100,000 seconds apart with identical init bytes produced an unchanged
  *address* — address derivation does not depend on `block_time` — but
  the resulting `deadline = block_time + duration` differed by exactly
  that same 100,000 seconds). The STORED state still holds only the
  computed absolute `deadline:u32`; there is no stored `duration`
  anywhere.

## State layout (byte-packed, little-endian)

**Header, 161 bytes:** `funding_currency_id:u32`(4) `goal:u128`(16)
`deadline:u32`(4) `grace:u32`(4) `beneficiary:AccountAddress`(64)
`fuel_reserve:u128`(16) `min_pledge:u128`(16) `total_pledged:u128`(16)
`row_count:u32`(4) `next_pending_id:u64`(8) `release_state:u8`(1)
`release_pending_id:u64`(8). `release_state`: `0` idle, `1` pending,
`2` released (terminal); the pending amount is never stored since it
cannot change while pending, so it is always `total_pledged` itself,
read fresh at settlement.

**Row, 113 bytes:** `account:AccountAddress`(64) `pledged:u128`(16)
`seq:u64`(8) `pending_flag:u8`(1) `pending_id:u64`(8)
`pending_amount:u128`(16) (`core/src/lib.rs:26-34`). Deleted once
`pledged == 0 && pending == idle`. One shared `next_pending_id`
counter feeds both the pool-level release slot and every row's own
refund slot, so the two `pending_id` spaces never collide.

**`MAX_PLEDGERS = 500`** (`core/src/lib.rs:24`), bounded by a
compile-time assertion (`core/src/lib.rs:36-49`):
`HEADER_BYTES + ROW_BYTES*MAX_PLEDGERS + 79 <= 65536` — i.e.
`161 + 113*500 + 79 = 56,740 <= 65536`. The `+79` is the measured fixed
overhead (59 bytes base account overhead + 20 bytes for the one
non-SHELL currency balance this account always holds once pledged)
once the account holds any non-SHELL balance at all, confirmed
empirically on the local stand's own `inspect` `canonical_byte_length`
field at N=0, 1, 2, 499 and 500 (see "Capacity and cost" for the
measured values at each point). **65,536 bytes is the threshold the
current stand uses to select `FullReplace` over `DataPatchList`**
(`docs/runtime-limits.md:77-80`): "The current stand selects
`FullReplace` when the previous canonical account image... is at most
65536 bytes. Larger active accounts require `DataPatchList`." Because
crowdfund's own canonical size at `MAX_PLEDGERS` (56,740 bytes) stays
under that threshold at every row count, **`DataPatchList` is
unreachable for this contract in practice** — every real call this
contract ever makes uses `FullReplace` (measured
on the local stand, SDK 0.6.8: a real N=499 campaign's own canonical
size, read via `inspect`, is 56,627 bytes; a real N=500 campaign is
56,740 bytes — the compile-time-asserted ceiling above is this same
formula evaluated at `N=MAX_PLEDGERS` including the full `+79`
overhead, and matches exactly). Only `fund_fees` reads and matches on
`input.required_state_output_mode`
(`crates/avm-contract-sdk/src/input.rs:302`,
`contracts/crowdfund/src/lib.rs:319-321`); `deploy`, `pledge`,
`release`, `refund`, and every `process_callback` settlement branch
return `StateUpdate::FullReplace` unconditionally, never reading the
field. This is safe only because this contract's own canonical size
never crosses the 65,536-byte threshold above, so the stand never
selects `DataPatchList` for any of those branches here; if that
threshold were crossed, a branch that still hardcoded `FullReplace`
would fail with status 43 (`VM_ABI_OUTPUT_MISSING`). `fund_fees` is
the one branch whose state update is always a true no-op, where
`DataPatchList(Vec::new())` is strictly cheaper, which is why it alone
reads the field.

## Methods

| Method | ids.rs const | Hex id | Caller | Body | Extra | Phase precondition |
|---|---|---|---|---|---|---|
| `crowdfund.pledge` | `PLEDGE` | `0x6402cb53e962cf4e` | any wallet (internal) | `expected_seq:u64 \| amount:u128` (24 B) | exactly `amount` of `C` | `block_time < deadline` |
| `crowdfund.release` | `RELEASE` | `0x4a7b9673c24f913b` | any wallet (internal, permissionless) | empty | exactly `fuel_reserve` SHELL | `release_state == idle`; `deadline <= block_time < deadline+grace`; `total_pledged >= goal` |
| `crowdfund.refund` | `REFUND` | `0xf032f25729797d12` | the pledger (internal) | `expected_seq:u64 \| destination:AccountAddress(64)` (72 B) | exactly `fuel_reserve` SHELL | `release_state == idle`; `block_time >= deadline`; goal not met OR past `deadline+grace` |
| `crowdfund.fund_fees` | `FUND_FEES` | `0x2225ccb57707916d` | any wallet (internal, permissionless) | empty | exactly one SHELL entry, `amount > 0` | none — every phase, every row count |

`crowdfund.fees_added` (event, `EVENT_FEES_ADDED`): hex id
`0x249c021b6eebbc49`.

All four require `Caller::Internal` and a non-callback message
(`require_internal_business_caller`, `contracts/crowdfund/src/
lib.rs:201-211`) and return `UNAUTHORIZED` (4001) otherwise. On the
real network no caller ever reaches this check for an external
message — the network's own `AccountKeyNotAllowed` rejection intercepts
every external call before this contract's own dispatch ever runs
(see "What it does, and who calls it"). `UNAUTHORIZED` (4001) is
exercised directly in this contract's own native host tests
(`tests/tests/contract_tests.rs`'s `external_caller_rejected_for_pledge`),
which call `process_message` directly and bypass the node's admission
layer entirely — this is the contract's own defense-in-depth path, not
a status a real external caller can ever observe through the network.

**PLEDGE**: state `row.pledged += amount` (new row if needed);
`total_pledged += amount`, each capped at `MAX_AMOUNT`. `min_pledge`
applies to the resulting `row.pledged`, not the delta. Overfunding is
allowed; RELEASE pays the entire `total_pledged`, not just `goal`.
Errors: `SEQ_MISMATCH`(4003), `WRONG_CURRENCY`(4005),
`EXCEEDS_MAX_AMOUNT`(4010), `BELOW_MIN_PLEDGE`(4009),
`PLEDGE_WINDOW_CLOSED`(4011), `TOO_MANY_PLEDGERS`(4012, new row only).

**RELEASE**: no `expected_seq` — permissionless and state-gated, not
caller-specific. State: `release_state = pending`,
`release_pending_id = <fresh id>`; emits one named-method
`OutboundIntent{C: total_pledged}` to `beneficiary` plus a
`CallbackIntent` (see "Delivery"). **Success:** `release_state =
released` (terminal). **Failure:** `release_state = idle` — trivial
restore, retriable within the window. Errors:
`RELEASE_NOT_IDLE`(4020), `RELEASE_NOT_YET_OPEN`(4021),
`RELEASE_WINDOW_CLOSED`(4022), `GOAL_NOT_MET`(4023),
`WRONG_CURRENCY`(4005, mismatched fee currency).

**REFUND**: a met goal gives RELEASE exclusive priority for the grace
window; REFUND opens against a met goal only once that window fully
elapses without a settled RELEASE — pledgers can still REFUND after
the grace window even when the goal was met, as long as RELEASE never
settled. Row must have `pledged > 0`, `pending == idle`. State:
`row.pending = {id, amount: row.pledged}`; `row.pledged = 0`;
`total_pledged -= amount`; `row.seq += 1` (bumps regardless of whether
settlement later succeeds or fails, so a failed REFUND still consumes
a seq). Emits one named-method `OutboundIntent{C: amount}` to the
caller-supplied `destination` plus a `CallbackIntent`. **Success:**
row deleted. **Failure:** `pledged`/`total_pledged` restored exactly.
Errors: `SEQ_MISMATCH`(4003), `RELEASE_NOT_IDLE`(4020),
`REFUND_NOT_YET_OPEN`(4024), `REFUND_BLOCKED_GRACE`(4025),
`NO_PLEDGE`(4026, no row), `PENDING_IN_FLIGHT`(4007, already pending).

**`fund_fees`** (modeled on `examples/revenue-hub/contracts/vault/
src/lib.rs:51-58`'s own `TOPUP`): permissionless SHELL-only top-up for
the account's own rent/fee balance, which this contract otherwise has
no way to replenish once deployed. No precondition on phase, row
count, or `release_state` — reachable in every state this contract can
be in, including zero rows and after a terminal RELEASE. State:
unchanged — see "Invariants" item 8. Emits one `crowdfund.fees_added`
event (`amount` field). Errors: `INVALID_ARGS`(4000, non-empty body),
`WRONG_CURRENCY`(4005, mismatched currency, count != 1, or zero amount).

## Events

`crowdfund.fees_added` (`amount:u128`, type_id 6) — emitted by
`fund_fees` on every success. No other method emits an event.

## Delivery

Named method, not a bare `method_id: 0` transfer — but the name is
the SDK wallet's own receive selector, not a crowdfund-specific one:
`method_id: ids::WALLET_RECEIVE`, the exact same hash
`examples/wallet/avm-contract.toml`'s own `"wallet.receive"` method
produces (confirmed by building `examples/wallet` directly and reading
its ACAB with the same `identifier()` technique `scripts/
sync_ids.py` uses: both equal `0x545c8dab459b5349`). Any deployed
`examples/wallet`, not only `contracts/payee`, is therefore a valid
payout destination. The payout body is always empty — there is no
receipt to echo. `pending_id` (the release/refund `pending_id`, the
two spaces never colliding) is carried as the callback's own
`method_id`, which alone tells the callback which kind settled.

Callback success (both RELEASE and REFUND) requires `header.
status_code == 0` and `extra` carrying only SHELL — the body is never
inspected at all. "Only SHELL" is literal: any entry whose
`currency_id` is not SHELL — the funding currency `C` included —
fails this check and the callback is rejected (`INVALID_CALLBACK`,
4028). SHELL is the only currency that can legitimately appear here:
a success callback can only ever be returning unused `fuel_fee_shells`
reserve, handed back to the sending wallet as ordinary SHELL value
when one was requested (`docs/fuel-and-fees.md:144-146`); the full `C`
principal already left via the outbound `OutboundIntent{C: amount}`
itself.

Callback failure is NOT symmetric between the two methods:

- **REFUND failure** stays strict about the one entry matching `C`:
  the exact pending `amount` back as `C` and an empty body are
  required, or the callback is rejected and the row's own `pending`
  stays set. Any other currency present in that same `extra` is not
  inspected and does not affect this check; see "Invariants" item 7
  for where it ends up. A row stuck this way blocks only that one
  pledger's own future REFUND — RELEASE's own precondition does not
  inspect per-row state at all.
- **RELEASE failure** is deliberately tolerant: any non-zero status
  restores `release_state` to idle, checking only `cause_address` and
  this slot's own `pending_id` — the returned `extra`/`body` are not
  inspected at all. RELEASE's pending slot is pool-level, not per-row:
  a strict check here that ever rejected a legitimate payload would
  leave `release_state` stuck `Pending` forever, blocking every future
  RELEASE *and* REFUND for the whole campaign (REFUND's own
  precondition requires `release_state == idle` too) — a
  campaign-wide risk strict REFUND failure does not share.

**Why every rejection returns a nonzero status, never a success-plus-
value-kept outcome:** `examples/wallet/README.md:34` states plainly
"a failed delivery returns the value." Measured directly on the local
stand: a genuine contract-level rejection (reaching this contract's own
dispatcher and returning a nonzero status) does not let attached value
land on the destination — a later exact-funding RELEASE still needed
its full, un-shifted floor after such a rejection. This is proven for
the funding currency `C` (campaign L's exact-funding control) and
observed for SHELL attached to a rejected call on this contract
(rejected attached SHELL does not land, confirmed by an exact-funding
follow-up); it is **not independently proven for a rejected call's own
SHELL landing on a wallet** — the exact-funding control run against a
wallet-side rejection did not fail on this stand, so that specific path
is reported as consistent with, not independently proving, the same
rule. Every window check in this contract (`PLEDGE_WINDOW_CLOSED`,
`REFUND_NOT_YET_OPEN`, `REFUND_BLOCKED_GRACE`, `RELEASE_NOT_YET_OPEN`,
`RELEASE_WINDOW_CLOSED`) therefore returns the matching nonzero status
rather than a success status that would keep the caller's attached
value.

## Operator notes and platform caveats

See "Rent and operator duties" below for the funding and recovery
path. Payout destinations must be deployed contracts;
`init` does not check that `beneficiary` is funded or even deployed —
RELEASE's own outbound delivery to an unfunded or undeployed
beneficiary is the first point that can fail, not deploy. Rent accrues
on this account's own state bytes, and a third consecutive unpaid
*internal* attempt freezes it (`docs/runtime-limits.md:127-136`; an
external call that cannot buy fuel is never admitted at all and does
not count toward the three) — this contract's own recovery path is
`fund_fees` (below). `min_pledge * MAX_PLEDGERS >= goal` means a fully
slot-filled campaign is guaranteed to reach `goal`, so an attacker who
fills every slot at the minimum to block new pledgers at least funds
the goal rather than only blocking it. PLEDGE closes at `deadline`,
REFUND only opens at/after it, so a row REFUND deletes can never be
recreated by a later PLEDGE.

### Frozen accounts

Each line below is labeled Measured (local stand, SDK 0.6.8),
Documented (with the SDK doc line) or Not established.

- **Measured.** Freezing needs three **consecutive unpaid internal**
  attempts. External calls that cannot buy fuel are never admitted in
  the first place and do not count toward the three.
- **Measured.** A frozen **campaign** is unfrozen by any `fund_fees`
  call whose attached SHELL covers the outstanding
  `storage_due_payment` in full; an amount below what is due is
  rejected and changes nothing.
- **Measured.** A `wallet.send` to an already-frozen campaign, with
  callback requested and attached SHELL below `storage_due_payment +
  canonical_bytes × elapsed_seconds`, is rejected before admission —
  no receipt, error `InvalidFuelFee` — at every declared reserve
  tested (1, 3, 5 and 10 SHELL); nothing moves at any of them. The
  same call with attached SHELL at or above that amount succeeds
  instead — that is the recovery path above.
- **Measured.** The same under-funded call with no callback requested
  is instead *accepted* at the wallet's own level (the wallet's own
  dispatch reports `ok`, with a real receipt charged to the wallet),
  but the campaign's own account is byte-for-byte unchanged afterward
  (`account_hash`, `storage_due_payment`, `storage_unpaid_tx_count`
  and `transaction_lt` all identical before and after); no event is
  emitted for a non-callback call, so the forwarded message's own
  inner status could not be read directly in this checkout.
- **Measured.** RELEASE to a frozen **beneficiary**: the whole RELEASE
  call — not just its outbound delivery leg — is rejected before
  admission, with no receipt, whether or not the caller requested a
  callback (RELEASE's own payout already registers a `CallbackIntent`
  regardless of the caller's own flag). State is identical before and
  after; the same call succeeds once the beneficiary is unfrozen.
- **Not established.** Why a callback-requesting message to a frozen
  account is rejected before admission with `InvalidFuelFee`
  specifically: no doc line in this checkout names or explains
  `InvalidFuelFee` (see "Known limits"). This is reported as a
  measured fact about this stand's behavior, not a documented rule.
- **Measured.** A frozen **pledger wallet** is unfrozen by ordinary
  SHELL delivered via `wallet.receive` from a healthy wallet; a
  REFUND to that pledger's own destination then succeeds normally,
  and the row's own pledge is untouched by the freeze in the
  meantime.
- **By design.** `init` does not check that `beneficiary` is funded or
  live (`contracts/crowdfund/src/lib.rs`'s `init` validation has no
  such check) — **measured** consequence: an unfunded or frozen
  beneficiary can only be discovered this way, at RELEASE time.

Status **12** (`VM_ACCOUNT_FROZEN`) is documented directly in this SDK
checkout: `docs/statuses-and-errors.md:79` and
`docs/runtime-limits.md:127-136` both describe it, including the fixed
3,000,000 FUEL rejection fee an unfreezing-ineligible internal message
pays and the fact that a callback or automatic refund to a frozen
account burns its value outright rather than returning it.

## Known limits

- **REFUND's own callback has no source check.** RELEASE's callback
  checks `source == state.beneficiary` because RELEASE always pays a
  fixed, state-decodable address. REFUND pays a caller-chosen
  `destination` per request instead, and that destination is not
  persisted anywhere in the row — only `pending_id`/`amount` are — so
  an equivalent check is not made (it would need a data-model change,
  out of scope here). This is accepted rather than fixed: a bad or
  malicious destination can strand only that one requester's own
  pending refund, never any other pledger's row and never RELEASE.

- **The callback budget is a fixed 1 SHELL, documented.**
  `docs/fuel-and-fees.md:156-171` ("Callback Budget"): "A callback
  handler runs on the fixed callback fee: 1 SHELL, which is 1,000,000
  FUEL at the bundled `fuel_per_shell`. The requester cannot raise it.
  The same 1 SHELL also pays for the handler's memory pages at the end
  of the call." `docs/known-limitations.md:55-56` states the same rule
  under "Fixed callback budget." This fixed budget pays the handler's
  own compute and memory for the callback, independent of the business
  call's own declared `fuel_fee_shells`. The worst real callback
  measured against this contract's own `pages_at_end` uses 626,754 of
  the 1,000,000 FUEL budget (62.68%: 619,742 compute + 7,012 memory) —
  comfortably inside the fixed budget, with margin, at
  `MAX_PLEDGERS = 500`.

- **The replay-vs-stand minimum-reserve gap.** Replaying every request
  shape against the real deployment build with `check-contract-tests
  --memory-payment` gives true minimums that diverge from what a real
  wallet-dispatched call needed on the stand for five of the seven
  cases measured (see "Capacity and cost" for the full table); the gap
  is 1-2 SHELL for PLEDGE top-up/new-row-middle/new-row-last, REFUND
  and RELEASE, and exactly 0 for PLEDGE new-row-first and `fund_fees`.
  The two paths do not use different `required_state_output_mode`s
  (both are `FullReplace`, since this contract's own canonical size
  never crosses the 65536-byte threshold) — mode mismatch is not the
  explanation. **What is established**: the gap is real, reproducible,
  and position-dependent, measured both ways for every case. **What is
  not established**: why the stateless replay preview's own
  compute-fuel accounting for an identically-shaped call differs at all
  from what a real stateful dispatch actually required, or why the gap
  vanishes for exactly two of the seven cases — no SDK doc describes a
  compute-fuel difference between the two paths for the same WASM code
  path. A maintainer question, not a contract bug.

- **What happens to attached SHELL depends on the account's own rent
  state, and the return rule itself is undocumented.**
  `docs/runtime-limits.md:139-142` states that "transferred ECC value
  and unused prepaid FUEL have separate refund rules" and points
  onward to `fuel-and-fees.md` without stating the rule itself;
  `docs/fuel-and-fees.md:24-31` only covers the general
  transferred-value-vs-reserve distinction, not a failure-path return
  rule. `examples/wallet/README.md:34`'s "a failed delivery returns the
  value" is the closest explicit statement, and matches what was
  measured for a genuine contract-level rejection. This contract's own
  PLEDGE dispatch requires exactly one currency in `extra`, matching
  `state.funding_currency_id` (`contracts/crowdfund/src/lib.rs:229-235`:
  `if extra.len() != 1 || extra[0].currency_id != state.funding_currency_id
  ... return Err(WRONG_CURRENCY)`). Against a healthy campaign (no
  `storage_due_payment` carried forward), a PLEDGE carrying SHELL as a
  second currency reaches this check and the callback event reports
  `WRONG_CURRENCY` (4005) exactly, as that code expects; the campaign's
  own rent state is untouched by the rejection. Against a campaign that
  already owes rent, rent is collected before WASM, so the same PLEDGE
  is instead admitted and charged a real receipt, but its own
  row-insertion effect does not commit (measured: `row_count` unchanged,
  `storage_due_payment` increased) — the contract's own argument checks
  above are never reached. Whether `fund_fees`'s own surplus (an
  attached amount exceeding due) is returned to the sender or stays on
  the campaign is not independently verified in this checkout: there is
  no CLI field for a wallet's own raw SHELL balance, and an
  exact-funding control (funding the sender with no slack beyond the
  attached amount) can only show whether that amount is sufficient, not
  where any surplus lands afterward.

- **No receipt field shows route class.** Nothing in a call's own
  JSON receipt (`charged_shells`, `cumulative_fee_shells`, etc.)
  identifies whether a given message's forward leg met the free-route
  conditions or was paid — this is inferred, where it matters, from
  the stand's own documented free-route conditions (same `dapp_id`),
  never read off a receipt directly.

- **`InvalidFuelFee` is wholly undocumented.** It does not appear in
  any doc or source file in this checkout, under any name. The related
  phrase "local call charge" appears exactly once
  (`docs/release-notes.md:158`), describing an unrelated error reason
  (`RouteRequiresFee`) and a message-text rename from "local call
  charge failed: X" to "cannot pay the external: X" — it is not a
  definition of `InvalidFuelFee` and does not explain the
  frozen-account callback rejection noted above.

- **Rent exhaustion is an operator duty, not a contract safeguard.**
  This contract has no automatic rent top-up and no way to pause
  itself if underfunded — see "Rent and operator duties" below for the
  recovery path and the operator's own responsibility.

- **One campaign is one funding currency**, fixed at deploy time;
  there is no method to change `funding_currency_id` afterward.

- **Deployed code is never re-upgraded.** This contract declares no
  upgrade intent anywhere in its dispatch; a bug found after deploy
  requires a fresh deployment, not an in-place fix.

## Invariants

1. Conservation: cumulative `C` in minus settled payouts ==
   `total_pledged + sum(row pending amounts) - (total_pledged if
   release_state == released else 0)`. The subtracted term exists
   because `total_pledged` is left stale (invariant 3) once released —
   the true held balance is then `0`, not whatever `total_pledged`
   still reads.
2. `sum(row.pledged for every row) == total_pledged` at all times.
3. `release_state == released` is terminal and alters no row —
   `total_pledged`/every row's `pledged` are left as settled, not zeroed.
4. RELEASE's window/goal-met condition and REFUND's goal-not-met/post-
   grace condition never both admit at once. No double payout:
   `release_state != idle` blocks a second RELEASE; per-row `pending !=
   idle` blocks a second REFUND of that row.
5. `row_count <= MAX_PLEDGERS`; every `pledged`/`total_pledged <=
   MAX_AMOUNT`.
6. Rows strictly sorted by `account`.
7. Any SHELL present in a callback's own `extra` — unused
   `fuel_fee_shells` reserve returned per `docs/fuel-and-fees.md:
   144-146`, or (REFUND failure only) any other currency that is
   neither `C` nor SHELL — is never credited to `total_pledged` or any
   row's own `pledged`/`pending.amount`. That value is left in this
   contract's own account balance, outside the byte-level state layout
   entirely — unaccounted dust by design: nothing in this contract's
   own state ever claims to track raw currency balances, only the
   pledge ledger.
8. `fund_fees`'s own SHELL credit is never credited to `total_pledged`
   or any row's own `pledged`/`pending.amount` either, for a stronger
   reason than invariant 7's dust: the funding currency `C` can never
   be SHELL at all (`CurrencyCannotBeShell`, "Init parameters"), so a
   SHELL-only credit structurally cannot be confused with, or merged
   into, pledge accounting — `fund_fees`'s own dispatch branch never
   reads or writes `total_pledged`, `rows`, or any other state field;
   its state update is always a no-op. There is no method on this
   contract that withdraws SHELL from the account: it leaves only
   through storage rent and per-call fees, both charged by the
   platform, never by this contract's own logic.

## Capacity and cost (measured, SDK 0.6.8)

Canonical account size: `161 + 113*N + 59` bytes at `N = 0`, and
`161 + 113*N + 79` bytes once `N >= 1` (`core/src/lib.rs:36-49`'s own
compile-time-asserted formula at `N = MAX_PLEDGERS`). Measured
directly via `inspect`'s own `canonical_byte_length`:

| N | Canonical bytes (measured) |
|---|---|
| 0 | 220 |
| 1 | 353 |
| 2 | 466 |
| 499 | 56,627 |
| 500 | 56,740 |

Every row matches the formula exactly; `N = 500` is also the
compile-time-asserted ceiling.

**Request-side fuel/memory, replayed on the deployment build
(`check-contract-tests --memory-payment`) vs. measured directly on the
stand (real wallet dispatch) — these differ:**

| Case | Stand minimum (SHELL) | Replay minimum (SHELL) | Replay compute FUEL | Memory fee units | Pages (`memory_fee_units / 1753`) |
|---|---|---|---|---|---|
| PLEDGE new row, first position (N=0) | 1 | 1 | 42,680 | 3,506 | 2 |
| PLEDGE new row, middle position (N=250) | 2 | 3 | 2,256,669 | 7,012 | 4 |
| PLEDGE new row, last position (N=499) | 3 | 5 | 4,408,775 | 12,271 | 7 |
| PLEDGE top-up, N=499 | 2 | 3 | 2,769,089 | 7,012 | 4 |
| REFUND, N=499 (post deadline+grace) | 2 | 3 | 2,780,520 | 7,012 | 4 |
| RELEASE, N=499 | 2 | 3 | 2,753,325 | 7,012 | 4 |
| `fund_fees`, N=499 | 1 | 1 | 617,864 | 7,012 | 4 |

The `memory_fee_units = pages_at_end * memory_page_price` formula is
documented at `docs/fuel-and-fees.md:138`; `memory_page_price` (1753
in this build) is "a provisional development value" per
`docs/fuel-and-fees.md:183` and does not appear as a literal number in
any doc in this checkout — it is read from the stand's own
`--memory-payment` preview output, not assumed.

Arena: both contracts commit a single whole-module `arena_bytes`
figure — this does not vary per case (see "Build and memory").

The replay-vs-stand gap is 1-2 SHELL for five of the seven cases and
exactly 0 for PLEDGE new-row-first and `fund_fees`; see "Known limits"
for why this is not further explained here.

**Callback budget:** fixed at 1 SHELL, documented
(`docs/fuel-and-fees.md:156-171`, `docs/known-limitations.md:55-56` —
see "Known limits" for the exact quote); the worst real callback
measured against this contract uses 626,754 of the 1,000,000 FUEL that
1 SHELL buys (62.68%: 619,742 compute + 7,012 memory). **Client-side
advice, not a protocol
value:** callers choosing their own `fuel_fee_shells` for a request
that may trigger a callback should send a generous reserve — 10 SHELL
is a comfortable margin above every measured request-side figure
above, with no claim that 10 is a minimum or a protocol-enforced
number.

**Cost model:** a call's own `charged_shells` receipt figure is mostly
the caller-declared outer reserve (whatever of it the platform burns)
plus any storage rent due at that moment — it is **not** a per-operation
cost figure for PLEDGE/RELEASE/REFUND/`fund_fees` specifically.
`charged_shells` values observed across different calls and row counts
vary with rent owed and declared reserve, not primarily with which
method ran; no number pulled from a `charged_shells` receipt should be
read as "this operation costs X." Cumulative figures such as a
journey's own total `cumulative_fee_shells` or accepted-input count are
run-specific outputs, not contract properties, and are not quoted here
for that reason.

## Rent and operator duties

The local stand's own rent formula
(`docs/runtime-limits.md:121-125`, quoted as stated for the local
stand):

```text
new rent = (canonical account bytes + policy-charged chunk overhead)
           * storage_price_per_byte_second
           * (block_time - storage_last_paid)
```

with `storage_price_per_byte_second = 1` SHELL
(`docs/runtime-limits.md:118`). Rent is collected before WASM/FUEL;
any already-outstanding unpaid debt is also due.

**The campaign pays this rent from its own SHELL on every call that
touches it — PLEDGE, REFUND, RELEASE and `fund_fees` alike. Callers do
not pay the campaign's rent; wallets pay their own rent, separately,
from their own SHELL.** `storage_due_payment` only shows a nonzero
reading when the touched account's own available SHELL (its existing
balance, plus whatever this call attaches) falls short of the rent
actually due; a touch backed by enough SHELL pays silently and
`storage_due_payment` reads `0` afterward.

**Measured directly, campaign-side, at N = 0, 1, 100, 499 and 500**
(each run funds a fresh campaign with a known, exact amount, lets a
known elapsed time D pass since its own `storage_last_paid`, then
sends one touch that cannot fully cover the resulting bill; the
difference between the literal formula and the raw `storage_due_payment`
reading is accounted for below, not asserted away):

| N | Canonical bytes | D (s) | `storage_due_payment` (raw) | known funding margin left unconsumed | bytes × D | margin + due vs. bytes × D |
|---|---|---|---|---|---|---|
| 0 | 220 | 150 | 25,010 | 7,989 (20,000 funding − 12,011 deploy) | 33,000 | 32,999 (off by 1) |
| 1 | 353 | 150 | 45,400 | 7,549 (7,989 − 440 rent during setup) | 52,950 | 52,949 (off by 1) |
| 100 | 11,540 | 50,000 | 576,878,670 | 121,329 (1,300,000 funding − 1,178,671 computed exact need) | 577,000,000 | 576,999,999 (off by 1) |
| 499 | 56,627 | 50,000 | 2,830,682,216 | 667,783 (29,000,000 − 28,332,217) | 2,831,350,000 | 2,831,349,999 (off by 1) |
| 500 | 56,740 | 50,000 | 2,836,345,470 | 654,529 (29,100,000 − 28,445,471) | 2,837,000,000 | 2,836,999,999 (off by 1) |

Every row matches `bytes × storage_price_per_byte_second(1) × D`
**exactly**, to within 1 SHELL of integer rounding, once the known
funding margin left over in the account is added back to the raw
`storage_due_payment` reading. The "known funding margin" in each row
is not a free parameter fit to the data — it is the account's own
starting balance minus its own known, independently-measured costs
(the 12,011 first-deploy floor, and the exact per-tick setup rent this
same formula predicts), computed before the measured touch ran.
**Conclusion: the formula's own `storage_price_per_byte_second = 1`
term accounts for the entire bill; "policy-charged chunk overhead"
is 0 in this profile** — the ratio of the corrected bill to
`bytes × D` is `1.0000` at every N tested, and the residual is
explained exactly by the funding margin, not left as an unexplained
gap.

**Derivation of the N = 100/499/500 rows' own "computed exact need"
figures** (1,178,671 / 28,332,217 / 28,445,471), from independently
measured inputs only — the 12,011 first-deploy floor (measured
separately, "Deploy floors" below) plus the setup phase's own rent
bill, itself computed from the already-measured canonical-byte-size
table above (220 at N=0, 353 at N=1, +113 per row after that) and the
setup loop's own fixed timing (each setup PLEDGE is issued exactly 2
seconds after the previous one, from `scripts/e2e.py`'s `Stand.
timestamps()` incrementing its own clock by one tick per `stand.
command()` call, two calls per setup pledge): the first setup
pledge is charged on the N=0 size (220 bytes) for 2 seconds; every
pledge after that is charged on the
post-first-pledge size (353 bytes), growing by 113 bytes per further
pledge, also for 2 seconds each. For `N` setup pledges (`N ≥ 1`):

```text
setup_rent(N) = 2×220 + Σ[i=1..N-1] 2×(353 + 113×(i-1))
              = 440 + (N-1)×(480 + 113×N)
exact_need(N) = 12,011 + setup_rent(N)
```

This reproduces all three figures exactly: `exact_need(100) =
12,011 + 1,166,660 = 1,178,671`; `exact_need(499) = 12,011 +
28,320,206 = 28,332,217`; `exact_need(500) = 12,011 + 28,433,460 =
28,445,471` — confirmed by direct computation, not asserted.

A separate, exact-funding confirmation at the byte level: deploying a
fresh campaign with exactly `12,451` SHELL (`12,011` deploy floor +
`440` = `220 bytes × 2 s` elapsed before the first PLEDGE) lets that
PLEDGE succeed in full (row added, `canonical_byte_length = 353`,
`storage_due_payment = 0`); funding with exactly `12,450` — one SHELL
less — makes the same PLEDGE fail with no row added
(`canonical_byte_length = 222`, `storage_due_payment = 1`): on this
specific deploy-time, first-touch boundary, the contract's own
row-insertion effect does not commit when
the campaign is exactly one SHELL short of covering its own rent. This
does not generalize to every later touch of an already-indebted
campaign: re-tested against a campaign already carrying a nonzero
`storage_due_payment` from one already-recorded unpaid attempt
(`storage_unpaid_tx_count = 1`, not yet frozen), both a `fund_fees`
call attaching less than the full due and an ordinary PLEDGE
attaching no SHELL at all are admitted
and charged a real receipt (`charged_shells` 111,185 and 131,225
respectively, not the pre-admission-rejection floor) — `fund_fees`'s
own partial payment is applied to `storage_due_payment` (it drops, but
does not reach zero, and `storage_unpaid_tx_count` increments), while
the PLEDGE's own row-insertion effect does not commit (`row_count` and
`total_pledged` unchanged). The difference measured here is in which
business effect commits, not in whether the call is charged or runs.

A wallet's own rent was checked once, separately: a fresh wallet
(91 canonical bytes) touched 150 seconds after its own
`storage_last_paid` was charged `13,852` SHELL; `bytes × D = 13,650`.
No formula is claimed for this figure and no cause is stated for the
`202`-SHELL difference from `bytes × D` — this is reported as a single
measured data point, nothing more. What is established is only that
the wallet pays its own rent from its own SHELL, separately from the
campaign's.

**Freeze threshold**: a third consecutive unpaid *internal* attempt
freezes the account (`storage_unpaid_tx_freeze_threshold = 3`,
`docs/runtime-limits.md:119`); an external call that cannot buy fuel is
never admitted and does not count toward the three. The resulting
status, **12** (`VM_ACCOUNT_FROZEN`), is documented directly in this
checkout at `docs/statuses-and-errors.md:79` and
`docs/runtime-limits.md:127-136`.

**Recovery works at every row count tested (N = 0 through 499), with
one rule.** `crowdfund.fund_fees` is the documented, explicit recovery
path for a frozen account (`docs/runtime-limits.md:130-131`:
"unfreezing requires full due payment and normal transaction costs").
Measured on the local stand, SDK 0.6.8, at N = 0, 1, 2, 3, 10, 100 and
499 (fresh campaign each, frozen by three consecutive unpaid internal
PLEDGE attempts, `storage_unpaid_tx_count = 3`, minimal successful
amount found by bisection against a snapshot/restore of the frozen
state — validated once against two independent fresh builds before
use): recovery needs the outstanding `storage_due_payment` in full,
plus the rent that accrues on the account's own frozen-state canonical
size between the moment `storage_due_payment` was read and the moment
the recovery transaction itself executes. The rent term matches the
already-documented formula (`storage_price_per_byte_second = 1` ×
canonical bytes × elapsed seconds), applied to the frozen account's
own canonical size (which carries a 4-byte `storage_unpaid_tx_count`
field once nonzero, not present at `storage_unpaid_tx_count = 0`):

| N | Canonical bytes (frozen) | Elapsed seconds | `storage_due_payment` | Minimal successful amount | `m` = amount − due | `m` / (bytes × elapsed) |
|---|---|---|---|---|---|---|
| 0 | 224 | 2 | 665,231 | 665,679 | 448 | 1.0 |
| 1 | 357 | 2 | 1,064,231 | 1,064,945 | 714 | 1.0 |
| 2 | 470 | 2 | 1,403,231 | 1,404,171 | 940 | 1.0 |
| 3 | 583 | 2 | 1,742,231 | 1,743,397 | 1,166 | 1.0 |
| 3 | 583 | 10 | 1,742,231 | 1,748,061 | 5,830 | 1.0 |
| 10 | 1,375 | 2 | 4,116,231 | 4,118,981 | 2,750 | 1.0 |
| 100 | 11,545 | 2 | 34,627,231 | 34,650,321 | 23,090 | 1.0 |
| 499 | 56,632 | 2 | 169,888,231 | 170,001,495 | 113,264 | 1.0 |
| 499 | 56,632 | 10 | 169,888,231 | 170,454,551 | 566,320 | 1.0 |

`m = canonical_bytes × elapsed_seconds` exactly at every N and both
elapsed values tried, with no ceiling at any row count measured.

**The sending wallet pays its own rent too, separately from the
campaign's, and on top of whatever it attaches or declares as
reserve.** A wallet idle since its own deploy accrues `canonical_bytes
× elapsed_seconds` against itself, exactly like any other account;
measured directly: a 91-byte wallet idle 3,001 seconds was charged
283,104 SHELL recovering an N = 3 campaign, where
`91 × 3,001 = 273,091` — the remaining gap (≈10,013 SHELL) matches the
wallet's own first-touch deploy floor (see "Deploy floors" below)
almost exactly. A wallet funded only `amount + reserve` for the
forwarded message, with no allowance for its own idle rent, fails the
whole call (VM status 56, `docs/statuses-and-errors.md:90`) even
though the attached amount comfortably covers the campaign's own due.
Fund the sending wallet for `amount + reserve + (its own canonical
bytes × seconds since its own storage_last_paid)`, not merely `amount
+ reserve`.

**A worked N = 500 example (computed from the table above, not
separately measured in this checkout):** extrapolating the measured
N = 499 row (56,632 bytes) by one more row (+113 bytes, this
contract's own per-row growth) gives 56,745 canonical bytes frozen at
N = 500. At a 2-second gap, `m = 56,745 × 2 = 113,490`; recovering a
campaign whose own `storage_due_payment` reads `D` at that moment
needs `D + 113,490` SHELL attached, from a wallet whose own funding
separately covers that wallet's own idle rent as above. This row is a
computed extrapolation of the measured formula, not a new
measurement.

**Deploy floors, measured**: a first deploy (no selection committed
yet) costs **12,011 SHELL**; a steady-state deploy that reuses an
already-committed selection costs **10,011 SHELL** — the difference
is exactly the 2,000-SHELL Code Library publication fee (see "Build
and memory" for the full formula and crowdfund's own 2,000-SHELL
figure).

### Operator checklist

- **Fund the campaign for its full duration and do not let it
  freeze** — rent accrues whether or not the campaign is active, and
  recovering a frozen campaign needs a correctly-funded wallet on top
  of `due + canonical_bytes × elapsed_seconds` (see "Recovery" above),
  so avoiding the freeze altogether is simpler than recovering from
  it. Worked example for the ongoing rent bill alone, computed from
  the validated formula (`rent = canonical_bytes * 1 * seconds`), not
  separately
  measured: carrying a full `N = 500` campaign (56,740 canonical
  bytes) for one day (86,400 seconds) costs
  `56,740 * 86,400 = 4,902,336,000` SHELL in rent alone, on top of the
  12,011/10,011-SHELL deploy floor above.
- **Anyone can call `fund_fees`** — there is no restriction to a
  designated operator; any wallet holding SHELL can top up any
  campaign at any time, and (measured above) a `fund_fees` call
  attaching less than the full due still applies that amount against
  `storage_due_payment` rather than being rejected outright, while an
  ordinary PLEDGE touching the same indebted (not yet frozen) campaign
  is admitted and charged a real receipt but its own row-insertion
  effect does not commit.
- **A `fund_fees` call below the full due still records another
  unpaid attempt.** It applies the attached amount against
  `storage_due_payment`, but `storage_unpaid_tx_count` increments
  exactly as an ordinary unpaid touch would (measured:
  `storage_unpaid_tx_count` 1 → 2, `storage_due_payment` 350,231 →
  175,473 for one such call) — top up with at least the full due, and
  top up before the freeze threshold, not with a partial amount.
- **Watch `storage_due_payment` and `storage_unpaid_tx_count`** via
  `avm-local-stand inspect` (on a real network, via whatever
  equivalent read path it offers) and top up well before the freeze
  threshold, not after, to avoid needing the recovery path below at
  all.
- **A frozen campaign is recoverable at any row count**: send
  `fund_fees` with `storage_due_payment + canonical_bytes ×
  elapsed_seconds` (the seconds between reading `storage_due_payment`
  and the recovery transaction's own execution) or more, measured
  exactly at N = 0, 1, 2, 3, 10, 100 and 499 — see "Recovery" above for
  the full table. A smaller amount is rejected outright and changes
  nothing. The sending wallet additionally needs its own idle rent on
  top of that amount and its declared reserve (see "Recovery" above) —
  an underfunded recovery wallet is the most likely way this still
  fails in practice.

## Build and memory

`avm-memory.json` is committed alongside the source
(`contracts/crowdfund/avm-memory.json`), per
`docs/contract-memory.md`'s own "commit this project file with your
source" convention. Measured: **stack 2,752 bytes, arena 114,079
bytes**. The arena figure is bound by the single most memory-hungry
case this contract has: `refund_request` at `N=500` rows (confirmed
directly — the arena measurement comes from running the full captured
test corpus, including that case, through
`measure_contract_resources.py`).

**The committed arena figure is not the real deploy-time minimum.**
`docs/contract-memory.md:50-56`'s own selection tool replays each
captured invocation's own recorded input and output; the same lines
direct rerunning the full test command against the deployed build
outputs themselves, since "raw-call replay alone cannot replace
stateful assertions, funding checks or a test's external oracle." A
real `avm-local-stand deploy` of each contract, bisected directly
against the current source, needs far less:

| Contract | Committed `arena_bytes` | Real deploy minimum (bisected) | Margin |
|---|---|---|---|
| crowdfund | 114,079 | 60,117 (fails at 60,116) | 53,962 bytes (47.3%) |
| payee | 43,185 | 43,185 (tool's own selected value, 43,174, fails with status 43) | 11 bytes |

crowdfund's large margin is not a bug: its committed value is driven
by its own worst-case `refund_request` at `N=499`, far above its own
deploy-only requirement. payee's committed value already equals its
real minimum because `scripts/capture_memory.py`'s own
`--verify-deploy-minimum` step (added to this checkout) ascends
`arena_bytes` one byte at a time, rebuilding and running one real
deploy at each value, until deploy succeeds — closing the exact
11-byte gap the tool's own selection left for payee (the exact gap
size reflects the salt string this step's own deploy-verification
helper uses, since `salt_hex` is itself part of the deploy message's
raw wire input, not only hashed into the derived address — a longer
salt genuinely needs more arena), and leaving
`contracts/<name>/avm-memory.json` at the verified value. No SDK-side
check anywhere in this checkout rejects a LARGER `arena_bytes` than the
tool's own output: `scripts/tests/contract_memory.py` only cross-checks
`peak_memory_bytes`/`max_memory_bytes` against the compiled module's
own memory section; it never reads `arena_bytes` at all, so raising it
is always safe.

**The committed arena values are verified for a deploy whose
`salt_hex` is at most the length this step's own verification used**
— `capture_memory.py`'s own `--verify-deploy-minimum` deploys payee
under the salt `"deploy-verify-payee"` (19 bytes). `salt_hex`,
`ui_name` and `deploy_meta` are all part of the deploy message's own
raw wire input, so a longer one enlarges that input and can need more
arena. Measured directly: the longest salt `scripts/e2e.py` itself
ever uses for payee is `"payee-o-wrongccy-fail"` (21 bytes, 2 bytes
longer); a **first-ever** payee deploy (one that still embeds the
WASM module, before any selection is committed) under that 21-byte
salt fails with status 43 (`VM_ABI_OUTPUT_MISSING`) against the
committed `43,185`. This is not a bug in the committed example: every
payee deploy inside the real `scripts/e2e.py` journey after its own
first one reuses an already-committed selection (no module bytes in
the input), and a steady-state deploy under that same 21-byte salt
succeeds cleanly against the committed value — confirmed directly,
and consistent with every full journey run in this checkout passing.
The fragility is specific to a **first-ever** deploy under a salt
longer than the one `--verify-deploy-minimum` itself used.

Tested a margin value directly: rebuilding payee with
`arena_bytes = 43,185 + 4,096 = 47,281` lets the same first-ever,
21-byte-salt deploy succeed cleanly (`canonical_byte_length = 184`,
`storage_due_payment = 0`, an ordinary receipt) — no charge,
`check-contract-tests` result, or memory-related receipt field
changes beyond the wasm/acab/descriptor hashes that any `arena_bytes`
change produces by rebuilding. A margin of this size is harmless to
add. **Recommendation, not a change made here:** the current committed
`43,185` is sufficient for this example's own real usage (every real
payee deploy in `scripts/e2e.py` is either short-salted or
steady-state) and needs no change for that reason alone; a tool-side
safety margin, if the maintainers want one for a **first-ever** deploy
under a longer salt, should come from re-running
`capture_memory.py --verify-deploy-minimum` itself with a salt as long
as the longest one this checkout's own scripts use, never from a hand
edit to the committed file.

Both deploy forms were exercised: `avm-contract-build build
--manifest-path <Cargo.toml>` (plain, production) and `build
--for-testing` (marked, non-deployment, measurement-only — its own
wasm carries a NOT-FOR-DEPLOYMENT marker, otherwise interchangeable
with the plain build's own acab/descriptor hashes).

`ui_name`/`deploy_meta` are not measured at production (full N=500)
state size: `avm-local-stand deploy` offers no CLI flag to attach
either (`docs/cli-reference.md:68-71`'s own full list of `deploy`'s
options has no such flag). This is not a binding concern in practice:
a deploy that carries the module itself (init-with-module) runs at
roughly 58-61 KB of input against the 114 KB committed arena figure
above — comfortable margin, not a close call.

**Module size and publication fee:** crowdfund's module is **57,353
bytes**, with **198** entries in its WASM function section
(`contracts/crowdfund/target/avm/contract.wasm`, measured, reproducible
across independent builds — confirmed byte-identical wasm, acab and
descriptor hashes across two consecutive builds of the same source).
The Code Library publication fee follows the full documented formula
(`docs/fuel-and-fees.md:227-241`), not bytes alone:

```text
units    = ceil(code_len / 40960)
estimate = 159904 * units + 136 * (function_count - min(function_count, 256 * units))
fee      = 1000 * ceil(estimate / 159904)
```

For crowdfund: `units = ceil(57353 / 40960) = 2`; `function_count =
198 <= 256 * 2 = 512`, so the function-count term is `0` and
`estimate = 159904 * 2 = 319808`; `fee = 1000 * ceil(319808 / 159904) =
2000` SHELL. The function count stays well under the 512-function
allowance for 2 units, so the fee is exactly what the byte-size-only
shortcut would predict here — but that was checked, not assumed, since
the formula's own function-count term could have raised it above the
naive per-unit figure.

The `payee` contract (`contracts/payee/`) is a **test fixture only** —
a BIND/REJECT fixture used by `scripts/e2e.py` to force deterministic
accept/reject outcomes. Its own module is 41,804 bytes with 146
function-section entries; it is never a production payout destination
and is not covered by `check-contract-tests` (it is a private,
test-only contract, `contracts/payee/src/lib.rs:38`) — only deploy
itself verifies it builds and runs. Any deployed `examples/wallet`
(see "Delivery") is the real production payout destination.

**Deploy charges, measured on the local stand:** a first deploy
(selection not yet committed, carrying its own publication fee) costs
**12,011 SHELL**; a steady-state deploy that reuses an already-
committed selection costs **10,011 SHELL** — the difference is exactly
the 2,000-SHELL publication fee above.

## Verification

`cargo +1.98.0 test --test contract_tests --locked --offline` (native
host tooling — `docs/getting-started.md:74-76`): the
full host-level SDK-facing dispatch suite, with one `#[ignore]`d test
(the max-state ladder generator, run explicitly per row count — see
its own doc comment in `tests/tests/contract_tests.rs`).
`avm-crowdfund-core`'s own host tests (`core/tests/core_tests.rs`)
cover the pure state machine directly, with no SDK wire format
involved.

`scripts/e2e.py` runs a real local-stand journey (campaigns A through
P), every outcome verified by decoding state and the wallet's own
callback event, never the outer call's own "ok" status alone. Each
campaign exercises a distinct accept/reject/retry/position shape:
successful and rejected RELEASE/REFUND delivery with retry, goal-met
vs. goal-not-met REFUND timing (including the `REFUND_BLOCKED_GRACE`
window), top-up vs. new-row PLEDGE, direct external-call rejection,
delivery to a real `examples/wallet` destination (not only the test
fixture), deploy-address time-independence, rejected-call value return
with an exact-funding control, (campaign O, `fund_fees`) the exact
floor-shift/starved-recovery/mismatched-currency checks described above,
and (campaign P) freezing a real 3-row campaign by three consecutive
unpaid internal attempts and recovering it with `fund_fees`, then a
further PLEDGE and REFUND both succeeding — see "Recovery" above for
the full N-row table this one row is drawn from.
Every wallet, the crowdfund and the payee are deployed by a SEPARATE
external deploy (`docs/runtime-limits.md:173-174`'s own DApp-per-
external-deploy rule) — PLEDGE/REFUND/RELEASE's forward leg through a
wallet, and the payout leg to `wallet.receive`/payee, are cross-DApp
internal messages, failing condition 1 of `docs/fuel-and-fees.md:33-41`'s
own "Which Routes Are Free" ("source and destination have the same
`dapp_id`"). The docs do not name this leg's own charge; per
`docs/fuel-and-fees.md`'s own "Reserves And DApp Splits", "if a split
makes the route chargeable, the committed message contains the
proposed reserve and the paid-route rules apply" — this leg pays under
those paid-route rules, out of its own declared `fuel_fee_shells`.

**What cannot be checked this way:** the stand's own `inspect`
exposes no per-currency balance field, so no campaign confirms a
SHELL charge by a before/after balance
read — only each call's own receipt. Random per-run identities mean a
run's own account roots differ run to run; cumulative run totals are
not quoted in this document (see "Capacity and cost").

Commands:

```bash
cargo +1.98.0 fmt --all -- --check
cargo +1.98.0 clippy --workspace --all-targets --locked --offline -- -D warnings
cargo +1.98.0 test --workspace --locked --offline
python3 scripts/sync_ids.py --check
python3 scripts/check_docs.py
python3 scripts/e2e.py --sdk /absolute/path/to/avm-sdk-linux-x86_64
python3 scripts/check.py --sdk /absolute/path/to/avm-sdk-linux-x86_64 --out /absolute/path/to/out
```

The memory-capture flow (run only after a source, dependency, toolchain
or supported-input change; its output is committed, not re-run by
`check.py`):

```bash
CROWDFUND_E2E_ROWS=500 python3 scripts/capture_memory.py \
  --sdk-tests "$SDK/scripts/tests" --builder "$SDK/bin/avm-contract-build" \
  --stand "$SDK/bin/avm-local-stand" --profile "$SDK/profiles/wasmtime-release-profile.v1" \
  --output /tmp/capture-n500
python3 scripts/capture_memory.py --select /tmp/capture-n500 \
  --measure-script "$SDK/scripts/tests/measure_contract_resources.py" \
  --builder "$SDK/bin/avm-contract-build" --stand "$SDK/bin/avm-local-stand" \
  --profile "$SDK/profiles/wasmtime-release-profile.v1" --output /tmp/measure-n500
python3 scripts/capture_memory.py --verify-deploy-minimum /tmp/measure-n500 \
  --builder "$SDK/bin/avm-contract-build" --stand "$SDK/bin/avm-local-stand" \
  --profile "$SDK/profiles/wasmtime-release-profile.v1" --output /tmp/measure-n500
python3 scripts/e2e.py --sdk "$SDK"
```
