# Vault AMM: SDK 0.6.8 local validation

Tested example source `e243b4d5acc11d01ee3c4787a8b82204a97f9851` merged
with SDK 0.6.8 source `072352bac1c682505625d60ed6b92ce6618db63c`.
Conflicts used upstream's shared toolchain and ignore settings.
The example's application source is unchanged; shared SDK and release docs
are identical to upstream main. Rust 1.99.1 and the
[official SDK 0.6.8 bundle](https://github.com/gosh-sh/avm-sdk/releases/tag/avm-dev-11451d4a83c8-sdk-072352bac1c6)
were used.

- 67 workspace tests passed with the lockfile.
- AMM and receiver deployable WASM builds completed. File SHA-256:
  - AMM: `57c591f653b562041c6333acd6a209ad6a8c2f552f6ca257b631af75ab78c982`
  - Receiver: `1ae2aee9eba88d80063198f7fd15fa2049235ea6bc1b6991fd430b98de37cd9e`
- The existing wallet/AMM journey and replay passed on the local stand.

Reproduce with `cargo test --workspace --locked --offline`, the verified
release's `avm-contract-build build --manifest-path .../Cargo.toml` for the
AMM and receiver, and `python3 scripts/e2e.py --sdk "$SDK" --output /tmp/amm.json`.
This does not validate live payouts, prices, Shellnet, Mainnet, or
maintainer approval. Historical SDK 0.6.7 CI evidence remains separate.

Local replay accepted 121 inputs.
