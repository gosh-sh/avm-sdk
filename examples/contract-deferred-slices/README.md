# Long work in slices

This example computes a checksum over a number of rounds that is too large for
one call. The contract does a part, sends itself a deferred message and goes on
when the message arrives, always in a later block.

| Method | Sent by | Effect |
|---|---|---|
| `slices.start` (`total`, `per_slice`) | the owner | begins the work and sends the first slice |
| `slices.run` | the contract, deferred | does one slice and sends the next one |
| `slices.result` | the callback of a slice | clears the mark after a failure |
| `slices.resume` (`per_slice`) | the owner | goes on after a failure |

See [long work in slices](../../docs/deferred-messages.md) for the rules. A
network needs AVM 1.1 or later to run it; see
[AVM versions of a network](../../docs/network.md#avm-versions-of-a-network).

Use matching builder, stand and profile files from one distribution or source
candidate, SDK 0.8.0 or later:

```bash
bash examples/contract-deferred-slices/slices.sh \
  --builder /path/to/avm-contract-build \
  --stand /path/to/avm-local-stand \
  --profile /path/to/wasmtime-release-profile.v1 \
  --out /path/to/new-slices-results
```

`jq` is required. The corresponding environment variables are
`AVM_CONTRACT_BUILD`, `AVM_LOCAL_STAND`, `AVM_WASMTIME_PROFILE` and
`AVM_DEFERRED_SLICES_WORK`. Without `--out`, the script chooses a temporary
output directory and prints its path. It builds a source copy there, leaving the
SDK checkout or installed source bundle unchanged. Remove that output when its
results are no longer needed. `--avm-version 1.2` runs the example under the
AVM 1.2 fees; the default is 1.1.

The local stand produces blocks only for a command. A slice that waits therefore
executes with the next call of the script, not by itself; a network goes on
without a call.

The assertions cover three slices in later blocks, status 1403 (`busy`) while a
slice waits, status 1404 when nothing is left, the same checksum for one slice
and for three, a slice that runs out of FUEL with the recovery by its callback,
and replay. The example is a functional regression, not an audited application
contract or a performance benchmark.
