# Lending Market: executed SDK 0.6.7 local validation

Date: 30 November 2026. Application baseline: `8bb783e37de5d99a24acb3e89d13bdc56ac23d7d`. This update adds a version-pinned SDK 0.6.7 runner and evidence; contract business logic is unchanged.

Inputs were the checksum-verified public release `avm-dev-9771f1638e96-sdk-6adc85f1ff37`, guest Rust/Cargo 1.99.1 and the matching Wasmtime profile. The archive SHA-256 is `3b48dba2e9be22ec2072dc75a26b289724e6facf2f11ea7513e9e89ec23372eb`; the profile SHA-256 is `624bf6badeb1559bebdc50b11cadac4c8aa7cc8636521ffa26276e0759bad4db`.

## Passed

- 49 native workspace tests against the guest SDK source from that bundle.
- Deployment builds of the market, payee and official wallet, with no `NOT-FOR-DEPLOYMENT` marker. The builder performs its own two-clean-build reproducibility check.
- Five actual local-stand scenarios: borrower lifecycle, 24-account capacity, administrator parameters, reserve collection when the administrator entry is absent at capacity, and reserve collection with an existing administrator entry.
- The lifecycle assertions include full principal refund after recipient rejection, successful retry, duplicate-withdrawal rejection and state/accounting checkpoints. All scenarios finish with an empty queue and matching replay roots, fees and accepted-input counts.

The market WASM is **72,451 bytes** on this SDK. The measured market peak including deployment remains **196,608 bytes**. These values belong to this build, not the earlier SDK 0.6.5 artifact. Full compressed scenario records and their checksums, native test log and deployment-build logs are under [`evidence/sdk-0.6.7/`](evidence/sdk-0.6.7/). `summary.json` contains the measurements and checkpoints; each `.json.xz` retains the full executed scenario record.

## Reproduce

With the verified immutable bundle installed and Rust 1.99.1 plus its wasm32 target available:

```sh
export PATH="$HOME/.cargo/bin:$PATH"
export RUSTUP_TOOLCHAIN=1.99.1
bash scripts/check-sdk067.sh /absolute/path/to/verified/sdk NEW_OUTPUT_DIRECTORY
```

The script prepares a disposable consumer against the selected SDK, builds all three contracts, runs the native suite and executes the five scenarios. It does not modify the installed SDK, reuse funded accounts or send network messages. The `sdk065-wallet-memory.json` resource file is retained as the existing project input; the SDK 0.6.7 build and actual runtime measurements are in the new evidence.

## Shellnet is not qualified by these results

A read-only `network-status` probe at the SDK-documented Shellnet node failed from this environment with `Network is unreachable (os error 101)`. The command and response are recorded in [`evidence/sdk-0.6.7/network-preflight.json`](evidence/sdk-0.6.7/network-preflight.json). Only the read-only status query was attempted; no state-changing network message was submitted.

The five scenarios use local synthetic ECC 7 and ECC 9. Shellnet's public SHELL faucet cannot supply these two non-SHELL market assets. Network deployment, ordinary live calls, funded live borrowing/repayment/liquidation and payout settlement still require an accessible node and a supported test-asset funding route. No mainnet execution, migration of existing funded accounts, runtime-controlled callback ordering or maintainer approval is established.

## Coverage and source identity

The five scenarios exercise `repay`, `remove_collateral`, `set_params`,
`lend.params`, `collect_reserves` and withdrawal settlement. They do not
execute `liquidate`, `write_off`, `redeem` or a pause toggle. The older
SDK 0.4.0 journey is not evidence that these paths were rerun on SDK 0.6.7.
Peak linear-memory capacity is measured; allocator heap peak is not separately
measured.

The runner's legacy `pr_head` field denotes the application baseline
`8bb783e37de5d99a24acb3e89d13bdc56ac23d7d`, as does `application_baseline`
in the summary. It is not a dynamically captured runner checkout identity.
The SDK 0.6.7 runner and evidence were published in
`5154d3f180f15193ed43b03ec19e6ed3f904440d`. Historical records remain unchanged;
this documentation update does not claim a new run.
