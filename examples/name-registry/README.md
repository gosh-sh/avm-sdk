# Name registry

A first-come name registry for AVM, written for the `message_isolated` execution mode. A name maps to a
target address and belongs to the wallet that registered it. The owner is the internal caller, so a holder
acts through its own keyed wallet ([`wallet`](../wallet/README.md)); the registry has no owner key, no admin
and no fees of its own, and the node rejects every external call to it with `AccountKeyNotAllowed`.

| Method | Arguments | Who may call | Event |
|---|---|---|---|
| `registry.register` | name (32) \| target (64) | any wallet, for a free name | `registry.registered` |
| `registry.set_target` | name (32) \| target (64) | the owner | `registry.target_set` |
| `registry.transfer` | name (32) \| new owner (64) | the owner | `registry.transferred` |
| `registry.release` | name (32) | the owner | `registry.released` |

A name is 1 to 32 bytes of lowercase `a-z`, `0-9` and hyphens, never starting or ending with a hyphen,
zero padded to 32 bytes. An address is a DApp ID then an account ID (64 bytes) and may not be all zero.
The registry holds eight names in registration order; releasing a name frees its slot and keeps the order of
the rest. State is canonical: the decoder rejects a reserved field that is not zero, duplicate names, zero
addresses, and any non-zero byte in an unused slot.

Failures return the declared error code and leave state and events untouched:
`1400` internal caller required, `1401` invalid arguments, `1402` invalid registry state, `1403` name taken,
`1404` not the owner, `1405` name not found, `1406` capacity exhausted, `1407` invalid event, `1408` unknown
method.

## Tests

- `cargo test` runs the pure registry logic natively: registration, duplicates, owner-only changes, transfer,
  release order, capacity, name and argument validation, and canonical state.
- `bash examples/name-registry/stand-e2e.sh` (from an SDK checkout with the matching `avm-contract-build`
  and `avm-local-stand` on `PATH`) builds the real registry and wallet WASM, deploys one funded wallet per
  stand identity and the registry, and drives every call through the caller's wallet with a callback
  request, so the exact registry status comes from the `wallet.callback` event and the state from the
  registry account. It then checks the external-call rules, the events and the journal replay.
  `AVM_CONTRACT_BUILD`, `AVM_LOCAL_STAND` and `AVM_WASMTIME_PROFILE` select an explicit matching tool set;
  `AVM_REGISTRY_WORK` retains the journey in a directory for inspection.
- `avm-memory.json` was measured from the e2e (50 test calls) with the SDK's
  `collect_contract_tests.py` and `measure_contract_resources.py`.

- `shellnet-run.sh` (sends to a network, run it on purpose) mints test SHELL, deploys the wallet and the
  registry on shellnet, and drives register, duplicate, set_target, release and a second release through the
  wallet. It passed on shellnet on 2026-12-03: callback statuses 0, 1403, 0, 0 and 1405, registry code hash
  `8191d0e1d89406b3ac3d328308e5fe8b1a13f3d62d591b75c323e2741b042589`, registry address
  `a76aa22d43f4191cec3b4176b18c62fc73386ea95b5260c0cdd726e8dc43a9c5` (DApp ID and account ID are equal).
  Set `AVM_SHELLNET_WORK` to a new directory; `AVM_SHELLNET_DRY=1` only builds and quotes.

Coverage notes: the contract's `1400` and `1402` checks are defence in depth. The node rejects an external
call to a keyless account, and the registry only ever writes canonical state, so neither can be reached
through the stand.

## Limits

Eight names, no expiry, no renewal fee and no reverse lookup. A name is not a DNS name: nothing checks that
the target address holds a contract. These are design limits of an example, not production advice, and the
SDK's examples are educational and not audited.
