# AVM Access Pass

An SDK example for **temporary, revocable delegation**, without sharing a
DApp's owner key. The owner gives a wallet permission to submit an update,
archive a record, or both. The example records a digest and increments a
counter when the wallet performs an authorized action. Another app can
reuse this pattern by replacing that demonstration action with its own
business operation in the same execution.

This is a per-contract permission table, not a central registry that
other DApps consult asynchronously. The demo sends an internal message
from the SDK Wallet DApp to an independent Access Pass DApp. It is not
a transferable pass, token, global role or production-ready authorization
service.

## Rules and wire format

- Only an owner-signed external call can grant or revoke. The SDK
  descriptor sets `owner_key_offset = 0`; the guest also checks the
  admitted external public key. Constructor input is empty, with a
  nonzero deployment owner.
- App actions must be non-callback internal messages. The sender is the
  **full** `dapp_id:account_id` authenticated by the runtime, never an address
  supplied in the action arguments. Attached currencies are rejected.
- The owner grants a nonempty mask: **1** to submit an update, **2** to archive
  a record, **3** for both. The TTL is 1 second to 7 days inclusive. It starts
  at the grant's block time. A grant is invalid at its expiry time including
  the exact boundary, regardless of when the caller constructed the message.
- Grant and renewal assign a fresh global generation. An action or revocation
  with a stale generation cannot affect a newer grant. Revocation clears the
  slot immediately; it cannot undo already-committed actions. The table supports
  eight concurrent wallets and reuses an expired slot when full.
- This is not application-level action deduplication: separately submitted
  valid actions under a live grant can repeat. The SDK Wallet and the network
  supply their normal message/nonce rules. The example does not handle owner
  recovery, transfers, fee rebates or code upgrades.

All fields are concatenated; integers are little-endian. The address
is DApp ID (32 bytes) followed by account ID (32 bytes).

| Method | Bytes | Body |
|---|---:|---|
| `pass.grant` | 69 | address + scope mask (u8) + TTL (u32) |
| `pass.revoke` | 72 | address + expected generation (u64) |
| `pass.perform` | 41 | action (u8) + expected generation (u64) + nonzero digest (32 bytes) |

The ABI exposes a fixed 728-byte state. Offsets: owner 0, global
generation 32, action count 40, last digest 48, last action 80,
eight 80-byte slots beginning at 88. Each slot contains address (64),
generation (8), expiry (4), scope (1) and reserved bytes (3).
`scripts/shellnet.py` includes the decoder.

## Verify locally

Use Linux x86_64 or WSL2. Install Rust 1.99.1 with the wasm target,
`rustfmt`, `clippy`, Python 3 and `blake3==1.0.11`.
Download the [pinned SDK 0.6.8 bundle][sdk]. Before extracting
`avm-sdk-linux-x86_64.tar.gz`, check its SHA-256:

`64075ed80d74058a663defe008e5786c05bca86a2d32b19f18cb6a29c0ae8efa`

```bash
rustup toolchain install 1.99.1 --profile minimal --component rustfmt --component clippy --target wasm32-unknown-unknown
python3 -m pip install blake3==1.0.11
bash scripts/check.sh /absolute/path/to/avm-sdk-linux-x86_64 /absolute/path/to/local-report.json
```

The check compares clean WASM builds, runs native policy tests and exercises
the compiled WASM through real Wallet messages in the local stand. Failed
actions must leave contract data unchanged. The journey checks the drained
queue and replay roots, plus measured guest memory. Locally funded stand
accounts are synthetic; it does not connect to Shellnet.

## Optional Shellnet validation

After the same build, use the public **test** faucet only. The command creates
fresh disposable keys and new accounts. Use a new private scratch directory
outside the checkout. The SDK's public Shellnet endpoint and Block Manager
must be reachable. Do not copy out keys or raw intermediate logs. Save only
the normalized `evidence.json` for submission.

```bash
python3 scripts/shellnet.py --sdk /absolute/path/to/avm-sdk-linux-x86_64 \
  --work /absolute/path/to/new-private-scratch --apply
```

The live script requires matching deployment code hashes, distinct DApp IDs,
one callback per action from the fresh wallet, and decoded state proving that
a permitted action changed the contract and the two rejected actions did not.
It does not verify a cryptographic inclusion proof independently, and makes
no claim about Mainnet. There is no automatic resubmission after an ambiguous
network result.

[sdk]: https://github.com/gosh-sh/avm-sdk/releases/tag/avm-dev-11451d4a83c8-sdk-072352bac1c6
