# Token with allowances

A fixed-supply token that adds `approve` and `transfer_from` to what the [`fungible-token`](../fungible-token/README.md)
example does: a holder lets another address spend a limited amount of its tokens, without handing over its
wallet. This is the piece an exchange, a shop or a subscription needs, because the token otherwise accepts a
transfer only from the holder's own wallet.

Holders are wallet addresses and act through their own keyed wallet ([`wallet`](../wallet/README.md)). The
token has no owner key and no admin, so the node rejects every external call to it with `AccountKeyNotAllowed`.
`token.transfer` and the `token.transferred` event are the same as in `fungible-token`, so tooling that reads
one reads the other. `init` credits 1,000,000 units to the holder wallet whose 64-byte address is the init data.

| Method | Arguments | Caller is | Event(s) |
|---|---|---|---|
| `token.transfer` | to (64) \| amount u64 | the owner | `token.transferred` |
| `token.approve` | spender (64) \| expected u64 \| new u64 | the owner | `token.approved` |
| `token.transfer_from` | owner (64) \| to (64) \| amount u64 | the spender | `token.transferred`, `token.approved` |

- **`approve` is a compare-and-set.** It names the allowance the owner expects to replace (`expected`) and the
  one it wants (`new`). If the allowance on record differs, the call fails with `1510` and changes nothing. This
  closes the classic ERC-20 race, where a spender uses the old allowance and the new one around the owner's
  change. `new = 0` revokes; `expected = 0` creates a new allowance.
- **`transfer_from` spends the allowance and the owner's balance together.** It needs both, and it fails
  without side effects if either falls short. An allowance may be larger than the owner's balance; it spends
  only what the owner holds. The call emits `token.transferred` and a `token.approved` carrying what remains.
- **Slots are reused.** The ledger holds 8 holders and 8 allowances. A holder left with nothing, and an
  allowance spent to zero or revoked, give their slot back and keep the order of the rest.
- **State is canonical.** The decoder rejects a state whose balances do not add up to the supply, a stored
  zero balance or zero allowance, a repeated holder or (owner, spender) pair, an owner approving itself, and any
  non-zero byte in an unused slot.

Failures return the declared error code and leave state and events untouched: `1500` wallet caller required,
`1501` invalid arguments, `1502` invalid token state, `1503` insufficient balance, `1504` holder capacity,
`1505` insufficient allowance, `1506` allowance capacity, `1507` invalid event, `1508` invalid initial holder,
`1509` unknown method, `1510` allowance mismatch.

## Tests

- `cargo test` runs the pure ledger logic natively.
- `bash examples/token-allowances/stand-e2e.sh` (from an SDK checkout with the matching `avm-contract-build` and
  `avm-local-stand` on `PATH`) builds the real token and wallet WASM, deploys one funded wallet per stand
  identity and the token, and drives every call through the caller's wallet with a callback request, so the exact
  token status comes from the `wallet.callback` event and the state from the token account. It checks transfers,
  an overdraft, approve, a stale approve, self-approve, pulls with and without an allowance, an allowance larger
  than the balance, revoke, exhausting an allowance, slot reuse, both capacities, an unknown method, the
  external-call rules, the events and the journal replay. `AVM_CONTRACT_BUILD`, `AVM_LOCAL_STAND` and
  `AVM_WASMTIME_PROFILE` select an explicit matching tool set; `AVM_ALLOWANCE_WORK` keeps the journey for
  inspection.
- `avm-memory.json` is measured from that e2e with the SDK's `collect_contract_tests.py` and
  `measure_contract_resources.py`.

Coverage notes: `1500` (an external caller) cannot be reached through the stand, because the node rejects an
external call to a keyless account first. `1502` is defence in depth, because the token only writes canonical
state. `1508` is covered by a unit test of the init-address check, not by a rejected deploy on the stand.

## Shellnet

`shellnet-run.sh` ran on shellnet on 2026-12-03 (SDK 0.6.8). It minted test SHELL to an owner wallet, a spender
wallet and the token, deployed both wallets over the published wallet code and the token as new code, and sent
seven calls through the wallets. Every callback carried the expected token status: transfer 0, approve 0,
stale approve 1510, pull 0, pull over the allowance 1505, revoke 0, pull after revoke 1505. The script also checks
the three `token.transferred` and three `token.approved` events read back from shellnet.

Token address: `99f83393462713a40866a23064f88ef2cc6821e4562147b1a98f01d6d7bce2fe` (DApp ID and account ID are
the same value).

## Limits

Eight holders and eight allowances, a fixed supply and no mint or burn, and no unlimited-allowance convention.
These are limits of an example. The SDK's examples are educational and not audited.
