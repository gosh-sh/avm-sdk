# Multisig Treasury: SDK 0.6.8 local validation

Tested the existing example at `5166bd248e5e2d47876045eba04fbb9ea6603f32`
merged with SDK 0.6.8 source `072352bac1c682505625d60ed6b92ce6618db63c`.
Conflicts used upstream's shared toolchain and ignore settings.
The example's application source is unchanged; shared SDK and release docs
are identical to upstream main. Rust 1.99.1 and the
[official SDK 0.6.8 bundle](https://github.com/gosh-sh/avm-sdk/releases/tag/avm-dev-11451d4a83c8-sdk-072352bac1c6)
were used.

- 58 workspace tests passed with the lockfile.
- Treasury and payee deployable WASM builds completed. File SHA-256:
  - Treasury: `9c218e3a7793b129f4e8ec5a8db951ee327cb8df3f874b1006041d618e9158dc`
  - Payee: `54e7ab7d52cbcd612d16ca85f7f3a2f990143a638b40c6d4af4f2fca370b1ec3`
- The existing wallet/treasury journey passed on the local stand with 247
  accepted inputs and successful replay.

Reproduce with `cargo test --workspace --locked --offline`, the verified
release's `avm-contract-build build --manifest-path .../Cargo.toml` for the
treasury and payee, and `python3 scripts/e2e.py --sdk "$SDK" --output /tmp/treasury.json`.
Historical SDK 0.6.7 CI evidence remains separate.
No Shellnet or Mainnet transactions, live payouts, or maintainer review are
implied.
