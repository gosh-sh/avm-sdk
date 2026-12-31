# FUEL And SHELL

## The Two Units

AVM has no `vmSHELL`, VM-private currency, or VM-private balance.

All account balances and message transfers use `extra`, with an explicit
`currency_id` for every entry. Currency ID 0 is valid; it has no special role.
Entries remain sorted by ID and unique, and a zero amount is preserved.

AVM uses two different units:

- **FUEL** is the deterministic Wasmtime compute meter. It limits how much WASM
  code an execution may run.
- **SHELL** is ordinary transferable value stored as extra currency
  `currency_id = 2` in AVM accounts and messages.

FUEL is not a token and is never stored in an account. On a chargeable route,
the runtime converts a reserved amount of ordinary SHELL into a deterministic
FUEL budget using the active public `fuel_per_shell` configuration value.

## Fee units

Amounts on the wire are integers in base units. One SHELL is 1,000,000,000
base units. The commands and the ABI arguments take base units: multiply an
amount in SHELL by 1,000,000,000, so 10 SHELL is `10000000000`. The fee scale
depends on the rules of the block:

| Rules | `fee_unit` in base units | Reserve for 1,000,000 FUEL | Account creation | One code publication unit |
|---|---:|---:|---:|---:|
| 1.0 and 1.1, the default of the local stand | 1 | 1 | 10 | 1,000 |
| 1.2, including shellnet | 1,000,000,000 | 1,000,000,000 | 10,000,000,000 | 1,000,000,000,000 |

At the bundled rate, one fee unit buys 1,000,000 FUEL. The callback and
cross-DApp fees are one fee unit each. UI name reservation costs ten units.
Under 1.2 these fixed prices are in whole SHELL. A reserve can be fractional:
`100000000` base units buy 100,000 FUEL before the cap. Storage still
uses its own base-unit price. Transferred amounts keep their face value.

## Message Fields

An AVM message can carry ordinary SHELL in two independent ways:

- `extra[currency_id = 2]` is transferred value. The destination receives it.
- `fuel_fee_shells` is a compute reserve. The destination does not receive it
  as transferred value.

`fuel_fee_shells` is a fixed message-header field so the runtime can distinguish
transferred SHELL from SHELL reserved for execution. It is not another currency.

## Which Routes Are Free

Every execution is metered by Wasmtime FUEL, including a free execution. Free
means that no SHELL is charged for that FUEL; it does not mean unlimited CPU.

An internal `MessageIsolated` execution is local-free only when all of these are
true for the active routing view:

1. source and destination have the same `dapp_id`;
2. source and destination are in the same active routing partition;
3. the destination executes in `MessageIsolated` mode;
4. the message is not a callback.

The runtime gives this execution the configured deterministic free FUEL cap. If
the contract exhausts the cap, execution fails with an out-of-FUEL error, but no
SHELL is burned for compute.

The following routes are chargeable:

- external messages;
- cross-DApp internal messages;
- same-DApp messages whose source and destination are separated by a split;
- callbacks;
- `AccountBatch` execution, under its Library-defined pooled economics.

The bundled stand and shellnet execute `AccountBatch` code. The bucket cap
bounds one AccountBatch invocation; see [runtime limits](runtime-limits.md#fuel-and-failure-diagnostics).

Local-free applies only to delivery and receiver compute for that message. It
does not waive storage rent, code publication fees, account initialization
fees, name fees, or other protocol operations that have their own prices.

## Traps That Cost The Whole Budget

A failed call pays for the FUEL it used. That holds for an error that the
contract returns, a Rust panic (an integer overflow or a division by zero that
Rust checks), stack exhaustion and out of FUEL. A few traps of the WASM code
itself lose the count: an access outside the linear memory or a table, and an
unchecked division by zero, integer overflow or conversion of a float. Such a
call is charged with its whole FUEL budget. Safe Rust compiled by
`avm-contract-build` does not produce them in ordinary code.

## Reserves And DApp Splits

A contract may set a non-zero `fuel_fee_shells` reserve on a same-DApp outbound
intent even while source and destination are currently local.

The committed message keeps the attached reserve on every route, and the
sender is debited for it once:

- on a local-free route the receiver runs free: the reserve does not make the
  execution paid, and on success the receiver gets the whole reserve;
- if a split makes the route chargeable, the paid-route rules apply, and on
  success the receiver gets the unused part of the reserve;
- if a chargeable route has no sufficient reserve, it fails before receiver
  WASM starts.

A message without an attached reserve carries `fuel_fee_shells = 0`, debits
nothing and is delivered free on a local route. Applications that require
delivery after a possible split should attach a sufficient reserve instead of
relying on the current topology remaining local.

## Operation prices in SDK 0.5.0

SDK 0.5.0 uses the exact operation schedule in the bundled
[`wasmtime-release-profile.v1`](../profiles/wasmtime-release-profile.v1).
`operator_cost` lists a fixed FUEL price for each admitted WASM instruction;
`variable_operator_costs` adds charges for requested volume. These prices
apply to both paid and local-free execution.

- `block`, `loop`, `else`, `end`, `nop`, `drop`, `return` and `unreachable`
  have zero instruction price.
- Other instructions have explicit prices from 1 to 255 FUEL. Calls,
  indirect calls, loads/stores, division/remainder, floating-point operations
  and conversions can have different prices. Use the bundled schedule for
  the exact opcode and release.
- `memory.copy`, `memory.fill` and `memory.init` add a charge for each
  requested byte. `table.copy` and `table.init` add a charge for each
  requested element.
- `memory.grow` adds a charge for each requested 64-KiB page, including a
  failed growth request. The instruction price is charged separately.
- Unlisted variable charges are zero. The complete fixed and variable
  schedules are recorded together with `fuel_semantics_revision=6` in the
  profile.

Volume charges use the requested length, not the amount of new data or the
number of cache misses. A bulk operation with zero requested length still
has its instruction price. Include the volume charges, allocator code,
function entries, input/output handling and cleanup when budgeting the
complete execution's FUEL.

Existing contract WASM remains admissible under the same Core-WASM V2 rules,
but its FUEL use can change without recompilation. Re-run concrete init,
message and batch inputs with the matching tools/profile/configuration. Check
both the attached reserve and the applicable message or batch cap. A larger
reserve cannot exceed the configured cap. On paid routes a changed
`fuel_used` also changes rounded SHELL charges and unused-reserve refunds;
the payer, local-free conditions and refund rules below remain the same.

## Chargeable FUEL

For chargeable `MessageIsolated` execution, the runtime derives:

```text
fuel_budget = min(
    floor(fuel_fee_shells * fuel_per_shell / fee_unit),
    max_message_execution_fuel,
)
```

The runtime enables Wasmtime FUEL, starts the execution with this budget, and
records the exact `fuel_used`. The [memory payment](#memory-payment) never
reduces this budget. Settlement converts used FUEL and the memory payment
back to ordinary SHELL with one ceiling division:

```text
memory_fee_units = pages_at_end * memory_page_price
required_shells = ceil((fuel_used + memory_fee_units) * fee_unit / fuel_per_shell)
charged_shells = min(fuel_fee_shells, required_shells)
unused_shells = fuel_fee_shells - charged_shells
```

The sender prepays the reserve when the outbound message is materialized. The
receiver does not debit the same reserve again.

After a successful execution of an ordinary internal message the receiver gets
the unused reserve. Otherwise, if a callback was requested, unused reserve is
returned to the original sender through the callback as ordinary SHELL value;
without a callback, unused reserve is burned. AVM does not create an automatic
refund message solely to return unused reserve.

Fixed delivery and callback fees are separate from `fuel_fee_shells`. A
chargeable message may therefore debit transferred SHELL, the FUEL reserve, and
fixed fees independently.

### Callback Budget

A callback handler runs on one fee unit. It buys 1,000,000 FUEL at the
bundled rate and covers ending memory too. A callback queued under the
earlier rules keeps its budget after the switch to 1.2. The requester
cannot raise it.
The callback input is an ordinary `MessageInput`, so it carries the whole state
of the account that receives the callback. The SDK entry does not zero-fill
or copy that input, so its cost does not grow with the state size: a handler
that refuses at once used 21,148 FUEL at 66,000 bytes of state and 22,423 FUEL
at 400,000 bytes.
A callback is terminal: if its handler fails, no second callback and no refund
message is created. Value returned in the callback is still credited.
Keep the handler's work independent of the state size: do not copy or decode
the whole state in it. Above 65,536 bytes of state, return a patch list with
only the changed ranges. When a reply needs more FUEL than the callback budget,
answer with an ordinary message that carries its own `fuel_fee_shells`.

## Memory Payment

A paid call also pays for the linear memory it ends with. The bundled profile's
`memory_page_price` is the price, in FUEL-equivalent fee units, of one 64-KiB
WASM page for one call. `pages_at_end` is the contract's linear-memory size
in pages when the call stops, whether it succeeds, fails or traps. It counts
every page of that size, including grown pages that were never written. A
failed `memory.grow` adds no pages. Memory cannot shrink during a call, so
`pages_at_end` is at least the module's initial memory.

The bundled `memory_page_price` is a provisional development value and can
change before network acceptance. Size reserves with the price in the profile
you run.

The memory payment is not FUEL. It never enters `fuel_used`, the FUEL budget
or the message and batch caps, and it does not depend on the contract's
[memory class](#memory-classes).

Before a paid call starts, the reserve must cover the module's initial memory:

```text
ceil(initial_pages * memory_page_price * fee_unit / fuel_per_shell) <= fuel_fee_shells
```

Otherwise the call fails with status 56 (`VM_INSUFFICIENT_BALANCE`) before
WASM starts, nothing is charged, and the reserve follows the callback or burn
rules above.

If a call that would otherwise succeed needs more SHELL than its reserve, it
fails with status 56, returns no output and commits none of its effects; the
whole reserve is charged. A call that already failed keeps its own status and
is charged at most its reserve. Local-free calls pay neither compute nor memory.

An `AccountBatch` invocation pays its ending pages once for the whole batch
from the pooled reserve. A successful batch credits its remainder under the
Library rules; after a failed batch the remainder remains available to the
fallback.

Size every paid reserve for the complete call:
`fuel_used + pages_at_end * memory_page_price` must not exceed
`floor(fuel_fee_shells * fuel_per_shell / fee_unit)`. Memory that a call never touches still
costs its pages, so keep initial memory and growth as small as the contract
tests allow; `--check-memory` reports peak linear-memory capacity.

## Memory Classes

The runtime runs each contract in one of ten memory classes: the first class
whose maximum contains the module's declared maximum linear memory. Each class
has its own pre-created engine and allocation pool. A class changes neither
operation prices, FUEL budgets nor the memory payment: equal code, state and
input produce equal `fuel_used`, status and `pages_at_end` in every class.
The class maxima, `memory_class_maxima_bytes` in the bundled profile, are
provisional development values and can change before network acceptance.

## Code Publication Fee

A deploy that carries code pays a Code Library publication fee in
SHELL from the funding of its deploy address. The fee follows the size of the
WASM module and its declared function count:

```text
units    = ceil(code_len / 40960)
estimate = 159904 * units + 136 * (function_count - min(function_count, 256 * units))
fee_in_base_units = 1000 * fee_unit * ceil(estimate / 159904)
```

`code_len` is the byte length of the module and `function_count` the number of
entries in its function section, which the deploy declares in its body. Every
started 40 KiB unit pays 1000 fee units and includes 256 functions, so a contract
with at most 256 functions per started unit pays 1000 SHELL on 1.2 per unit: 2000 SHELL
for a 41441-byte contract, 26000 SHELL for 1 MiB and 52000 SHELL for 2 MiB.
A deploy that publishes a new selection with its module bytes pays this fee for
them; a new selection over code that is already committed carries no module
bytes and pays one unit, 1000 SHELL on 1.2; a deploy that reuses a published selection
pays no publication fee. Fund the deploy address for this fee, the account
initialization fee and the deploy's FUEL reserve before deploying.

## Funding Is A Separate Concern

The FUEL reserve is message-scoped. It is not a DApp credit account, spending
ceiling, sponsorship facility, or non-transferable balance.

Base AVM does not provide a `DappConfig`-style native balance, an `is_unlimit`
flag, or a DApp-bound currency. Ordinary SHELL held by an AVM account remains
ordinary transferable value. A local-free message can execute without paying
SHELL for receiver compute, but that does not create a persistent DApp funding
pool and does not make the account's SHELL non-transferable.

Applications that require sponsored execution or funds that cannot leave a
DApp need an explicit protocol or application design for that property. They
must not represent it as `vmSHELL` or infer it from `fuel_fee_shells`.

## Contract Guidance

- Treat FUEL as a compute limit, not as money.
- Treat `fuel_fee_shells` as ordinary SHELL reserved for a potentially
  chargeable execution.
- Use `extra[currency_id = 2]` only for SHELL that the destination should
  receive as value.
- Give same-DApp outbounds a reserve when they must continue working after a
  DApp split. The local-free path does not charge it; the sender is debited
  once and a successful receiver gets the reserve.
- Request a callback when the unused reserve of a failed delivery must return
  to the sender; after a success it goes to the receiver.
- Simulate against the same AVM configuration, code, input, and account state
  when estimating `fuel_used` and `pages_at_end`.
- Size paid reserves for compute FUEL plus the memory payment of the ending
  pages, not for compute alone.

Any implementation that stores a `vmSHELL` balance, treats
`fuel_fee_shells` as a separate token, charges the local-free path, or debits a
prepaid internal reserve again at the receiver is incorrect.

## PROVISIONAL Precompile Compute Prices

The active runtime charges `base_fuel + per_byte_fuel * input_bytes` before
native work. These are PROVISIONAL prices; final prices require worst-host
validator calibration and may change with a later runtime profile.

- BLAKE3: base 2,048 FUEL plus 8 FUEL per input byte.
- SHA-256: base 2,048 FUEL plus 4 FUEL per input byte.
- Strict Ed25519 verification: base 300,000 FUEL plus 12 FUEL per input byte.
  Its input includes the 32-byte public key and 64-byte signature, so use
  `input_bytes = 96 + message_bytes`.

The WASM call and wrapper instructions are additional metered compute.
These charges consume the existing invocation allowance; they do not replace
or increase it. Memory capacity payment, SHELL conversion and settlement stay
separate and unchanged. Insufficient compute allowance stops the call before
native cryptographic work; it is not a `false` verification result.
