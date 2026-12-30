# SDK tooling

This guide describes SDK 0.8.0. Use a matching builder and local-stand binary
for the commands below; check the source identities recorded in the distribution.
SDK 0.2.0 does not include the constructor and CLI additions described here.

## Core-WASM V2 guest builds

SDK 0.8.0 builds contracts with exact Rust/Cargo 1.99.1 and
`-Ctarget-feature=+wide-arithmetic`. This compiler's wide-integer lowering is
validated against a native-integer semantic regression; emitting an instruction
alone does not prove correct arithmetic.
Until Rust 1.101 the target feature emits a compiler warning. The builder records
the observed warning once in `target/avm-build-provenance.txt`, along with its
pinned compiler and existing reproducibility evidence.

Core-WASM V2 enables `i64.add128`, `i64.sub128`, `i64.mul_wide_s` and
`i64.mul_wide_u`. Previously forbidden proposals stay disabled, and the only
admitted import is the optional `avm.precompile` crypto import
([crypto](crypto.md)).
The profile file keeps the `.v1` encoding filename while `wasm_profile_id`
is 2. Use the tools and exact profile from the same bundle. Existing guests
that use only the inherited instruction subset remain admissible; rebuilding
can change WASM/code hashes and FUEL use. Profile/config hashes and prepared
cache namespaces change, so do not mix retained state or native caches from
different profiles. This is not a production-network migration instruction.

The release profile and native build receipt separately attest Wasmtime 48.0.12
and host Rust/Cargo 1.98.0. Guest compiler requirements do not replace that
native host-build identity, alter fees or promise a CPU/FUEL performance ratio.

## Constructor data

`MessageInput.message.body()` continues to contain the complete deploy envelope.
In `init`, `input.deploy()?` returns a borrowed view with `init_data()`, `salt()`,
`ui_name()`, `owner_id()` and `package_id()`. An empty name is possible. These
accessors check envelope structure; host admission still validates signatures,
hashes and configured limits. Decode `init_data()` using the ABI init type.
A deploy that carries code declares the number of functions of its module in
the envelope's `function_count` field at offset 286; `input.deploy()` accepts it
and rejects a non-zero count in a deploy without code.

## Generated IDs and dispatch

Add `[bindings] enabled = true` to `avm-contract.toml`. The builder regenerates
`target/avm/bindings.rs` before its two clean compilations and supplies its path
through `AVM_CONTRACT_BINDINGS`. Include it inside a module:

```rust
pub mod generated { include!(env!("AVM_CONTRACT_BINDINGS")); }
```

`generated::methods` contains method-name-derived `u64` constants and
`generated::errors` contains manifest error codes. Preview the source without
compilation with `avm-contract-build bindings --manifest-path Cargo.toml`.
Identifier collisions and reserved contract error codes are rejected.

For typed dispatch, also set `[bindings] dispatch = true` and put an explicit
`caller = "internal"`, `"external"` or `"either"` on every ABI method. Implement
`generated::Handlers` and export `generated::Contract<YourHandlers>` through the
normal SDK macro. Internal/external handler contexts expose the sender address
or external public key. The dispatcher checks caller kind before decoding the
method body and routes failures through your `on_dispatch_error` hook. It does
not invent application status codes. Internal sender authorization remains your
contract's responsibility; an address is not proof of its current code version.

Types use stable `TypeN` names matching ABI type IDs. Struct fields follow field
ID order; enum variants use `VN` names matching tags. Decoders reject malformed
lengths, booleans, optional/enum tags, UTF-8 and trailing bytes. Opaque type ID 0
remains a borrowed byte slice. Recursive layouts, depth over 64 and arrays of
zero-width elements are currently rejected by generation. ACAB and VM admission
still do not validate method body types; this is generated contract code.

## Inspect ABI and account state

```bash
avm-contract-build abi --acab target/avm/contract.acab
avm-contract-build abi --acab target/avm/contract.acab --json
avm-contract-build abi --acab target/avm/contract.acab \
  --method tools.add --body-file call-body.bin --json
avm-local-stand inspect --state demo.state --wasmtime-profile "$PROFILE" \
  --account "$ADDRESS"
```

ABI inspection reports types, method IDs, fixed input sizes where available,
init/state roots, events and errors; see [events](events.md) for emitting and
reading them. `--body-file` is raw canonical body bytes.
Account inspection returns raw data and its ABI projection without executing a
message. Opaque state has a null projection; unavailable/invalid metadata or
invalid typed data is reported in `state_decode_error` alongside raw data.
An absent account is an error.

Inspection also exposes the selected `local_config`. Attempted WASM failures
name the VM status and report used/budgeted FUEL. See [runtime limits, rent and
addresses](runtime-limits.md) for the local values and their scope.

## Reproducible builds and reinstall checks

The pinned builder gives external path dependencies stable Cargo
identities and remaps source paths, including SDK panic locations. Identical
sources and build inputs in different absolute directories produce identical
WASM, code hashes, ACAB and descriptors. The build receipt records this policy
and actual remappings. A generated tree preserves the directory layout from the
common ancestor of the contract workspace and its path-dependency workspaces.
It links original files and projects Cargo workspace ownership into private
manifests. Root packages, lexical parent traversal and helper processes retain
that layout; the resolved locked package/feature graph must remain identical.
Original manifests and locks are not edited. Builds sharing the target namespace
serialize through a file lock; conflicting generated entries fail with repair
instructions. Compiler, Cargo, lockfile and wrapper validation and
the two clean builds remain mandatory. Path normalization does not make
different sources, build-script inputs or compiler profiles identical.
Earlier builders can produce different code/package hashes from these same
sources; re-quote deployment addresses after rebuilding with different tools.

If a build script reads inputs above that common ancestor, include them explicitly:
`avm-contract-build build --manifest-path path/to/Cargo.toml --source-root path/to/source-tree`.
The root must contain the contract and every path-dependency workspace. Keep the
same relative source-tree layout across builds. Paths outside that tree and
application-generated strings containing absolute paths are not normalized.

Reinstall checks executable permissions as well as every installed file's
contents. A nonexecutable command or bundled shell script causes an actionable
failure before activation; apply the reported `chmod 755` repair and retry.
Successful installation no longer silently accepts missing executable bits.

## Quote, fund and deploy

Add `--quote-address` to the same `deploy` arguments you intend to submit. It
returns the deterministic address without funding, execution or state changes.
Fund that exact address using `fund-user`, then repeat `deploy` without the flag.
The existing `funding_required` response remains supported. Prefunding an absent
address creates an ordinary Uninit account with that balance, not an active
contract. An already active
address cannot be deployed again.

Constructor failures now report the returned status; contract success requires
0. ABI errors must use codes >=1000. A block time earlier than an account's last
storage-payment time is rejected with both times in the diagnostic.

## Runtime boundaries

The [deploy callback example](../examples/deploy-callback-repro/README.md)
exercises ordinary callbacks, requested successful-deploy callbacks and pre-init
rejection notifications with matching release tools. It accepts explicit tool,
profile and output paths and leaves the source checkout unchanged.

These helpers use the existing canonical ABI. They do not add WASM imports,
dynamic libraries, network access, clocks or randomness to contracts. The
runtime rejects every imported host function other than the optional
`avm.precompile` crypto import ([crypto](crypto.md)); BN254 imports stay
rejected.
Contract code executes within the fixed deterministic core-WASM profile.

Comparing an internal sender with an expected derived address can check its
package, owner, salt and initialization-data binding. It does not authenticate
the sender's current selected code/version or its actual deployer. The SDK has
no authenticated sender code-version lookup; see the
[derived-address example](../examples/factory-child-provenance/README.md) for
these limits. Contract authorization must follow the application's trust model.
