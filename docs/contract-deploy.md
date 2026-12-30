# Contract deploy

A deploy creates an account from a deploy message and binds it to code in the
Code Library. It either carries a new WASM module or names code that is
already committed.

## Deploy over committed code

A deploy that names committed code, with `code_len = 0`, can be an external
message or an internal message from a contract. It carries no module bytes and
keeps the 65536-byte message body limit. It pays no publication fee when it
names a published selection, and a publication fee of one unit, 1000 [fee units](fuel-and-fees.md#fee-units),
when it introduces a new selection over the committed code. On the
local stand, deploy over committed code with `deploy --package-id <id>
--selected-code-id <id>`; `inspect` lists the package and its prepared
selections. A deploy that carries module bytes whose code hash is already
committed fails with `VM_CODE_ALREADY_EXISTS`: name the committed code instead.

## Publish new code: the three-phase deploy

Only an external deploy can carry a new module. On the network it completes
in three phases, in which the destination address moves through three states,
`Uninit`, `Verify` and `Active`; `Finalized` and `Init` are records that
blocks write for it:

1. `Uninit`: the block producer of the destination thread admits the deploy,
   with its signatures, times, nonce and funding, and records it without the
   code bytes. The publication fee is fixed now from the declared code length
   and function count.
2. `Verify`: within `code_deploy_window_seconds` (120 seconds of block time)
   that producer validates and compiles the module and publishes its bytes;
   every node then compiles it in the background. A module that fails
   admission validation instead ends the deploy with `VM_DEPLOY_FAILED`:
   nothing commits and the publication fee is burnt.
3. `Active`: once the block that published the code is final, a
   `Finalized` record is written, and `code_deploy_window_seconds` after it
   the `Init` record runs `init`. With a successful `init` the code, its
   selection, package and ABI metadata and the account commit together.
   When the module does not compile or `init` fails, nothing commits and the
   publication fee is still burnt: it burns in every case.

While the address is `Uninit` or `Verify`, internal messages to it wait in its
queue and an external call to it is not admitted.
A block carries at most one `Init` record with `InitExecuted` for a given
code hash: its code compiled and its `init` ran, whether `init` succeeded or
failed. A producer that
misses the compile deadline is penalized by a `CodeDeployPenalty` record of
the block; the deploy's sender takes no part in it.

The deploy is signed without its module bytes: its signatures cover the deploy
with the WASM omitted, under a separate hash domain, and still bind the code
hash, `code_len` and `function_count`.

The local stand runs a deploy that carries code in one command: it does not
model the producer's compile window, the `Verify` wait or finality, so a
network deploy completes later than the same deploy on the stand.

## Deploy on a network

`avm-local-stand network-deploy` signs a deploy and sends it to a network node.
Derive the address with `--quote-address`, fund it by an internal message, for
example from a wallet, and then send the deploy:

```bash
avm-local-stand network-deploy --endpoint "$AVM_NODE" \
  --wasmtime-profile "$AVM_PROFILE" --key deployer.key \
  --package-owner-key package-owner.key \
  --wasm target/avm/contract.wasm --acab target/avm/contract.acab \
  --descriptor target/avm/contract.descriptor \
  --salt-hex 01 --init-json null --fuel-fee-shells 10000000000 --quote-address
```

With `--package-owner-key` the deploy publishes the artifacts as a new package
through the three-phase deploy. Use `--no-package-owner` instead for a new
package without an owner. For example, the DNS root uses the DNS package
without a package owner. Only the root can deploy a named account, by
internal message within its own DApp. With `--committed` instead it deploys another
account over the committed code of the same artifacts, at once. The result
names the address, `package_id`, `selected_code_id` and `code_hash`.

The node reports the deploy message's status, not the phases of its address:
`consumed` means a block consumed the deploy, which for new code is the block
of its `Uninit` record. The later `Verify`, `Finalized` and `Init` records do
not change that status. Internal messages to the address wait in its queue
until `Init` and an external call to it is not admitted before `Init`, so the
first call to the new contract that ends `consumed` shows that the deploy
completed. A deploy that failed leaves no account, and such a call is not
consumed.

## Fees and caps

| Item | Value |
|---|---|
| Publication fee | 1000 fee units (1000 SHELL on 1.2) for every started 40960-byte unit of code, with 256 functions per unit; see [code publication fee](fuel-and-fees.md#code-publication-fee) |
| `max_code_deploy_body_size` | 3145728 bytes, the body of a deploy that carries code |
| `max_code_size` | 3145440 bytes, the module: the body cap minus the 288-byte fixed deploy header |
| `max_code_deploy_input_bytes` | 3276800 bytes, the `init` input of a deploy that carries code |
| `max_body_size` | 65536 bytes, every other message body |
| `code_deploy_window_seconds` | 120 |

Fund the deploy address before deploying for the publication fee, the account
initialization fee and the deploy's FUEL reserve. The configuration with these
values has a 637-byte canonical encoding, so its identity differs from earlier
bundles' configuration.
