# Optional AVM ABI compatibility pilot

This pilot covers only the Revenue Hub Vault's declared ABI. It does not change
the SDK runtime, the Vault, or branch protection. The workflow is read-only
and scoped to this tool and the Vault and its local dependencies.

    bash tools/abi-guard-pilot/check.sh /path/to/verified/avm-sdk-linux-x86_64

Baseline: SDK 0.6.8, source commit
`072352bac1c682505625d60ed6b92ce6618db63c`, exported with the release's
`avm-contract-build abi --acab ... --json`. Its binary ACAB SHA-256 is
`723542bfb1cb03c60caaf7c222722ff82683b661ae2f21ed5b4f1fc9e7f07fd1`.
The script checks the JSON SHA-256, rebuilds the candidate and checks
both an actual positive comparison and an in-memory error-name change.

For a real compatibility decision, trust the baseline and guard from a reviewed
commit. Keep baseline changes explicit and review them separately. A pass does
not verify runtime behavior, permissions, FUEL, storage migration or the layout
inside opaque bytes. Unknown formats fail as inconclusive. The pilot has no
keys and does not send anything to Shellnet or Mainnet.

Use optional `--baseline-sha256 HEX_DIGEST` to enforce the exact bytes of a
separately approved baseline. An ACAB is decoded from a private snapshot of
the same bounded bytes that were checked. The pin establishes byte identity,
not approval or protocol compatibility by itself.
