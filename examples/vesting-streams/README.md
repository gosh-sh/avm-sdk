# AVM Vesting Streams

A MessageIsolated Rust example for up to eight fixed-beneficiary grants, with
cliffs, linear or stepped accrual, optional cancellation and independent
payout/refund callback lanes. It uses the in-tree guest SDK and retains the
upstream application's MIT license.

The example explicitly chooses ECC id `0` for synthetic test principal. This
does not assign an asset to ECC0, reserve that id in AVM, convert an older
currency format, or provide a live token adapter. Execution funds are SHELL
(ECC id `2`), accounted for separately.

Every participant acts through its own keyed wallet (the SDK `wallet`
example): it signs an external to its wallet, which sends the internal call and
any value to the vesting account. The owner funds the exact aggregate principal
once at any execution time from its wallet, and cancels or refunds by
externals signed with the owner key the account keeps at `owner_key_offset` 0.
Beneficiaries claim from their configured wallets to immutable payout
destinations. Schedule start, cliff and end are durations from the first
execution, read against deterministic AVM block time. No calendar timestamp
is part of constructor data or the account address, and late deployment or
funding is accepted. A claim releases the amount due at that execution; a
terminal cliff releases all funds on the first claim at or after its end.
Cancellation freezes earned rights and permits only the unearned part to reach the fixed
refund destination. Each lane allows one pending payment; only an authentic
callback settles or restores its entitlement. Missing callbacks keep that lane
pending. Cancellation after end preserves all earned funds. Native callbacks may carry unused FUEL refunds as SHELL; those refunds
cannot replace or enlarge the principal entitlement.

The local journey externally deploys one wallet per stand identity, each
receiver and both grant books. Every deployed account starts its own DApp. It funds grants of 1,000, 600 and 300 test units, exercises claims from a foreign wallet, externals
under a foreign key or with value, and premature claims, rejects and retries a
payout and a refund, then checks receiver totals `[[400,600],[400,200],[300,0]]`. It requires final
claimed=1,100, refunded=800, held=0 and pending=0 for the primary grant book.
It also checks that an independent book accepts funding after its schedule
has elapsed, then requires an empty queue and exact journal replay of roots,
accepted inputs and fees. This is a local correctness fixture,
not a network, production performance or security audit result.

Use Rust 1.99.1 with rustfmt, Clippy and `wasm32-unknown-unknown`, Python 3.11+
with the `blake3` package and a matching installed SDK/tool profile. From this example directory:

```bash
export TMPDIR=/path/to/external/scratch
export TMP="$TMPDIR" TEMP="$TMPDIR"
export AVM_EVIDENCE_DIR="$TMPDIR/vesting-check"
bash scripts/install_binaryen.sh "$TMPDIR/vesting-tools"
bash scripts/check.sh /path/to/installed/sdk \
  "$TMPDIR/vesting-tools/binaryen-version_133/bin/wasm-opt"
```

`AVM_VERSION=1.2` runs the check under the AVM 1.2 fees; the default is 1.1. The
configured SHELL reserve is 1 SHELL, 1,000,000,000 base units, which is enough
under both. A much smaller reserve buys too little FUEL under AVM 1.2.

The check runs the native regression suite, 1,200 independent Python bigint
oracle cases, 14,400 generated state transitions, both real WASM builds and
Clippy checks, canonical identifier and no-import export checks, then the
complete stand journey and replay. The official builder checks two clean
compilations. The checksum-pinned Binaryen 133 optimizer runs twice and its
outputs must match. Generated evidence goes into the external directory
selected above.

Recipients must be distinct from the vesting account and each other.
Constructor data accepts full addresses in any DApp. Receivers are bound
fixtures that retain payments and provide no withdrawal API. Callback checks
use native VM authenticity and replay protection; they do not promise safety
against arbitrary forged VM headers. No upgrade or state migration is supplied.

See the [application protocol](docs/SPEC.md), [source provenance](docs/PROVENANCE.md)
and [SDK integration notes](docs/SDK-INTEGRATION.md).
