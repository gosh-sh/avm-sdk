# Lending Market validation with AVM SDK 0.6.8

This documentation-only update reports results measured on the application at
`a347239deac62fb595e856a20dee076581847a4a`, with upstream SDK source
`072352bac1c682505625d60ed6b92ce6618db63c`, runtime
`11451d4a83c8dcf6731010b63157872a2f82c366` and Rust 1.99.1.
[Official release](https://github.com/gosh-sh/avm-sdk/releases/tag/avm-dev-11451d4a83c8-sdk-072352bac1c6).

- 49 workspace tests passed. Market, payee and stock wallet built successfully.
- Two fresh builds gave byte-identical market WASM (72,451 bytes; SHA-256
  `ac58a432e28ae59674d47489fc938a4c4388d523daae74c51fcac25a762da731`).
- All five fresh-state local stand journeys passed, including their replay checks:

| Local scenario | Accepted replay inputs |
| --- | ---: |
| Borrower | 47 |
| Full registry | 139 |
| Admin | 31 |
| Reserve capacity, missing admin position | 118 |
| Reserve capacity, existing admin position | 117 |

The borrower scenario's reported allocated linear-memory peak (including
deploy) was 196,608 bytes, equal to the configured cap. This does not measure
heap usage or establish a production memory margin.

## Reproduce

From the exact source above and a verified SDK 0.6.8 bundle, run workspace
tests with `cargo test --workspace --locked --offline` in this example.
Use the release's `avm-contract-build build --manifest-path .../Cargo.toml`
for `contracts/lending`, `contracts/payee` and SDK repository `examples/wallet`.
Use a temporary copy of `scripts/e2e-sdk067.py` with its two version
identifiers updated: set `PR_HEAD` to the source above, and change the
bundle check to require 0.6.8 and the SDK source commit above. The existing
scenario assertions are unchanged. Run the runner with `--sdk`, `--market`,
`--wallet` and a distinct `--output` for each case: default, `--full-registry`,
`--admin`, `--reserve-capacity missing` and `--reserve-capacity existing`.

All balances and execution are local/synthetic. This does not establish
live funded payouts, live FUEL costs, concurrent payout safety, a funded
account migration, Shellnet/Mainnet readiness or maintainer approval.
