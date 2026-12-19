# SDK 0.6.7 migration and qualification

This dedicated migration branch updates the actual application sources, not only
an adapted consumer. It does **not** attest complete Shellnet financial settlement.
See the per-project matrix and filtered evidence in
[the qualification branch](https://github.com/h2so4nackl-code/avm-sdk/tree/qualification/sdk067-migrated-20261130/qualification/sdk-0.6.7-migration-20261130).

## Pin and provenance

Official [release](https://github.com/gosh-sh/avm-sdk/releases/tag/avm-dev-9771f1638e96-sdk-6adc85f1ff37),
SDK `6adc85f1ff3764e5735e14426f5ffd2b21a8deb2`, runtime
`9771f1638e963cdeface7d00df886621c5cbd94d`.
Archive SHA256 `3b48dba2e9be22ec2072dc75a26b289724e6facf2f11ea7513e9e89ec23372eb`.
Profile SHA256 `624bf6badeb1559bebdc50b11cadac4c8aa7cc8636521ffa26276e0759bad4db`.
The archive and every SHA256SUMS entry were checked before use. Rust guest builds
use the already installed Rust 1.99.1; the release host tools report Rust 1.98.0.
No protocol/SDK upgrade is implied by the migration. Vendored guest code is from
that exact bundle; its LICENSE.md is retained, not relicensed as application code.

## Preserved accounting and authority

Configured collateral/debt ECC7/ECC9 in the qualification corpus. Callback principal is explicit ECC, never a fabricated zero value.
Failed transfers restore only returned principal; fees and replay/settlement guards
remain separate. Local synthetic assets are **not** evidence of Shellnet funding.

For migrated wallet-routed applications the network state is `WGST067\0` plus
an immutable setup authority, up to 64 **full DApp/account** wallet bindings, then
the original business state. The prefix is 6192 bytes. Business patch offsets are
translated; the original business accounting layout is unchanged. The state schema
and ABI sizes have changed, so this is a fresh deployment migration, not an unsafe
in-place update of an existing funded contract.

Setup uses a same-DApp committed child and owner-only `wallet.gateway.initialize`
exactly once. Business constructors retain their original DApp/treasury guards.
After initialization the wallet forwarding/setup surface is closed. A new role's
wallet can register using an Ed25519 delegation bound to the application, selected
code, full source wallet, public key, expiry and optional business action. Registration
cannot grant a business role: the resulting core state must recognize that role.
The gateway denies cross-wallet/key rebinding, expired proofs and setup escalation.
Lending retains its existing SDK067 adapter and full-address borrower derivation.

Revenue audit uses the admitted `message_isolated` deployment mode. Its native
batch implementation and tests remain; `process_batch` is not exported because
SDK067 admission rejects it in that mode. Native crypto is deliberately not mocked:
strict signature verification is exercised by the actual guest WASM journey.

## Reproduce locally (WSL / Linux)

Set `AVM_SDK` to the verified extracted SDK path. Run from this application's
directory (for SDK examples, `examples/lending-market`), with no mainnet wallet.

```bash
export PATH="$HOME/.cargo/bin:$AVM_SDK/bin:$PATH"
export RUSTUP_TOOLCHAIN=1.99.1
cargo test --workspace --locked --offline
avm-contract-build build --manifest-path contracts/lending/Cargo.toml
avm-contract-build build --manifest-path contracts/payee/Cargo.toml
avm-contract-build build --manifest-path "$AVM_SDK/examples/wallet/Cargo.toml"
python3 scripts/e2e-sdk067.py --sdk "$AVM_SDK" --market "$PWD" --wallet "$AVM_SDK/examples/wallet" --output evidence/sdk067-borrower.json
```

The build emits `contracts/<name>/target/avm/contract.{wasm,acab,descriptor}`.
Use the exact matching triple and verified profile. Public artifact SHA256 values,
native logs, guest checkpoints and measured peaks are in the qualification branch.
Never treat a configured arena limit as a measured maximum. Evidence states which
capacity cases ran; Shellnet maximum-load qualification is not claimed.

## Shellnet boundaries

Only the release-documented Shellnet node, Block Manager and read service were used.
Fresh dedicated task keys remain private. Public account/code/state and finalized
events are checked; a `consumed` receipt alone is not success. Each submit is
journalled before sending. Ambiguous operations are preserved and read back, never
automatically replayed. Do not rerun the one-shot network scripts against an
existing operation journal.

The official `docs/network.md` minter table documents permissionless SHELL ECC2,
but NACKL ECC1 requires its minter owner's key. It documents no public route for
the local corpus's ECC0/ECC7/ECC9. This is a missing demonstrated funding route,
not a claim that those assets cannot exist. Full settlement awaits the relevant
official test funding/access; no real funds or existing user wallets are required.
