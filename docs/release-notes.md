# AVM SDK 0.8.0

This is the full release of the 0.8.0 line. `scripts/install.sh` without a tag
installs the latest full release; see
[Getting Started](getting-started.md#prerequisites).

**Shellnet runs the AVM 1.2 rules since 31 December 2026, 08:30 UTC.** Contracts
that [close themselves](self-destruct.md) and contracts that send themselves a
[deferred message](deferred-messages.md) work there. Fees are in whole SHELL:
one fee unit is 1,000,000,000 base units. Messages with a Block Manager token are
executed there, so `--bm-endpoint` can attribute your messages to a Block Manager.

## Coming from SDK 0.7.x

1. **Start a new local stand.** The state of an earlier SDK does not open. The
   stand starts with the AVM 1.1 rules; pass `--avm-version 1.2` on every
   command from `init` on to test under the rules of Shellnet.
2. **Measure and build your contracts again** as described in
   [the next section](#action-required-measure-your-contracts-again). An integer
   overflow now stops the call, and a rebuilt contract has another code hash.
3. **Raise reserves, fees and account funding.** A reserve that was enough
   before AVM 1.2 buys 1,000,000,000 times less FUEL on it. Transferred amounts
   keep their units. See the [fee table](fuel-and-fees.md#fee-units). A contract
   with a fixed `fuel_fee_shells` in its code needs a new version; with the old
   value its paid messages fail with status 56, also when it is deployed already.
4. **Handle the message status `unknown`** and exit status 3 of the network
   commands: read the destination account before you send a new message. See
   [when the status is `unknown`](statuses-and-errors.md#when-the-status-is-unknown).
5. **Rebuild programs that decode blocks** with the host libraries of this SDK
   and its Wasmtime profile. Set the AVM 1.2 fee unit and, when the network names
   one, the owner multisig; see [host libraries](host-libraries.md) and the
   entry on block readers below. A program that reads accounts and events from a
   Block Manager needs no change.

## Coming from 0.8.0-pre.1 or 0.8.0-pre.2

- **From 0.8.0-pre.2:** `network-call`, `network-deploy` and `network-status`
  accept `--network` and several nodes in `--endpoint`. The commands of
  0.8.0-pre.2 refused `--network`, although its guides described it.
- Contracts, the Wasmtime profile and the state of the local stand are those of
  0.8.0-pre.2.

New since 0.8.0-pre.1:

- **Block readers:** if the network names an owner multisig, set
  `config.system.owner_multisig` to `Some((dapp_id, account_id))` before
  creating the configuration snapshot. The address contributes to the
  configuration hash. Omitting it makes every block on that network fail
  header validation. Leave the field at `None` on networks without one.
- **Local stand:** pass `--avm-system-minters` with the same JSON list on
  each command starting with `init`. Each entry specifies `address`
  (`dapp_id:account_id`), `selected_code_id` and a numeric `currency_id`.
  The stand credits the designated account when its code mints that currency.
  A mismatched designation fails with status 59.
- **Examples and guides:** the examples now use reserves that cover both
  AVM 1.1 and 1.2. The [fee table](fuel-and-fees.md#fee-units) gives the
  base units for each version. The [network guide](network.md) explains
  how to fund a deployment and choose a reserve for a call.

## Action required: measure your contracts again

- **An integer overflow stops the call.** `avm-contract-build` compiles every
  contract and its dependencies with overflow checks. An addition,
  subtraction, multiplication or negation whose result does not fit its type
  ends the call with status 30 instead of giving a wrong number.
  `overflow-checks = false` in a `Cargo.toml` has no effect. Code that wraps on
  purpose uses `wrapping_*`; `as` still cuts a number silently. See
  [arithmetic](concepts.md#arithmetic).
- **A deployment build refuses an old memory measurement.** `avm-memory.json`
  has the new field `module_bytes`, the size of the largest tested module. A
  build with a larger module, or with a file without the field, stops and
  writes no artifacts. Earlier such a contract was built, and its deploy could
  fail with status 43 and still cost its fee. Contracts with all three explicit
  settings in `avm-contract.toml` are not affected.
- **What to do:** run this once for each contract with an `avm-memory.json`, then
  build and test it:

  ```bash
  python3 "$AVM_SDK_HOME/current/scripts/tests/collect_contract_tests.py" \
    --contract "$PWD" --builder "$AVM_CONTRACT_BUILD" \
    --stand "$AVM_LOCAL_STAND" --profile "$AVM_WASMTIME_PROFILE" \
    --output "$CAPTURE_DIR" --measurement "$MEASUREMENT_DIR" -- bash scripts/test.sh
  ```

  See [when the module grows](contract-memory.md#when-the-module-grows). For local
  tests `--for-testing` builds without a measurement.
- A rebuilt contract has another code hash. A contract that names the code hash
  of another contract needs the new one. Contracts that are deployed already
  keep their code and do not change.
- A contract that sends paid messages with a fixed `fuel_fee_shells` needs a
  larger value on AVM 1.2; with the old one they fail with status 56.

## Closing a contract

- With AVM 1.2 and the `self-destruct` feature, a contract can [close its account](self-destruct.md) and send its remaining balances to one beneficiary.

## New: long work in slices

- A contract can send itself a **deferred message**, which executes in a later
  block than the one that sends it. Work that is too long for one call goes on
  block by block, and the account serves its other messages in between. Enable
  the feature `deferred-self` of `avm-contract-sdk`; see
  [long work in slices](deferred-messages.md) and the example
  `contract-deferred-slices`. The network needs AVM 1.1 or later.

## New: the SDK finds the nodes and Block Managers

- Name the network instead of an address: `--network shellnet` in
  `network-call`, `network-deploy` and `network-status`. The SDK lists the nodes
  for sends and the Block Managers for reads. An address given with
  `--endpoint` or `--bm-endpoint` replaces them. `--network mainnet` has Block
  Managers but no nodes yet: a send needs `--endpoint`.
- `--endpoint` takes several nodes, separated by commas. When one fails, the
  next one gets the same signed message, which executes at most once. If one of
  them may have taken the message, a later refusal is reported as `unknown`; see
  [several nodes](network.md#several-nodes).
- `network-deploy --network` confirms the deploy with the Block Managers of the
  network. A message goes without a token. When a node of the network requires a
  token or a ticket, the SDK gets it from these Block Managers and sends the same
  signed message again. With `--endpoint`, only `--bm-endpoint` gives one.
- A Block Manager of a network, or one of several, is asked for
  `GET /v2/readiness` before a read or a token. One whose blocks are old is not
  used; when none is ready, the error names each one with its answer, where
  `diff` is the age of its last block in milliseconds.
- With several nodes, the next one is also asked after `403`, `404`,
  `RATE_EXCEEDED` or `TOO_MANY_LARGE_REQUESTS`, or when a node names no producer.
- The [shellnet guide](shellnet.md) and the wallet quickstart use
  `--network shellnet`.
- `avm_network_client` has `network_endpoints` and `bm_request`; its other
  functions take lists as well. See
  [reads from several Block Managers](host-libraries.md#read-from-several-block-managers).
- A connection that is not open after 15 seconds is a failure, also over
  `http://`. Earlier the command waited as long as the system does.

## Other changes

- The local stand uses Wasmtime 48.0.12 and the AVM 1.1 rules with their fee
  scale. See [AVM versions of a network](network.md#avm-versions-of-a-network)
  for what differs on an older network. Check
  the network rules before funding a deploy. Under **AVM 1.2**, one fee unit
  is 1,000,000,000 base units, which is 1 SHELL. A reserve of 100,000 on the
  stand buys the
  same FUEL as 100,000,000,000,000 base units on 1.2. Update fee fields and
  funding amounts together. Transferred balances keep their units. See
  [FUEL and SHELL](fuel-and-fees.md#fee-units).
- The examples `deploy-callback-repro`, `factory-child-provenance` and
  `internal-event-reads` attach a FUEL reserve of 1 SHELL to each message, and
  `contract-a-v1` and `contract-a-v2` to each message to another DApp; without a
  callback `contract-a-v1` attaches 2 SHELL. The same contract works under
  AVM 1.1 and 1.2. Fund their accounts with more than that for each message.
- The commands in the guides, the checks of the examples and the wallet's
  `shellnet-quickstart.sh` use amounts that are enough under AVM 1.1 and 1.2.
  Each check except that of `contract-close`, which needs 1.2, runs under both;
  the example's README names the option.
- For a new name package such as the DNS package, use `network-deploy`
  with `--no-package-owner` if it has no package owner. The DNS root
  creates the name accounts. See [deploy options](cli-reference.md#network-client).
- On networks that require a ticket, pass `--bm-endpoint` to `network-call`
  or `network-deploy`. You can give several Block Manager URLs separated by
  commas. See [network access](network.md#block-manager-attribution).
- From AVM 1.2 a transfer from TVM to AVM costs 1.3 SHELL.
- A message whose outcome no node named has the new status `unknown`. Earlier
  the network commands and `avm_network_client` reported it as `failed`,
  although a block could have executed it: a node answers `404` for a message
  that it forgot, for example after a restart. `failed` is now only an outcome
  that a node named. Read the destination account before you send a new
  message; the outcome's `advice` field and
  [when the status is `unknown`](statuses-and-errors.md#when-the-status-is-unknown)
  say how.
- `network-call`, `network-deploy` and `network-status` exit with status 3 for
  `unknown`. The exit statuses 0 and 2 keep their meaning.
- After the node accepts a message, a `404`, another HTTP error or a lost
  connection of a status read no longer ends the wait. The commands and
  `avm_network_client::submit_external` ask again every 0.5 seconds until 10
  seconds after `expire_at`.
- When the connection breaks while the message itself is sent, the error says
  that the outcome of the message is not known. With `--bm-endpoint` this case
  was reported as `refused`; it is an error now.
- An answer to the message that is neither a receipt nor a refusal which a node
  names is `unknown` instead of `refused`, for example `502` or `504` of a
  gateway, which can have passed the message on, or a reply that ends early.
- `network-call --until queued` returns when a node has accepted the message;
  read the outcome later with `network-status`. See the
  [CLI reference](cli-reference.md#network-client).
- The network commands and `avm_network_client` send the same bytes again
  after `TOO_MANY_LARGE_REQUESTS`, `REQUEST_BODY_TIMEOUT`, `SESSION_UNKNOWN` or
  `RATE_EXCEEDED`. They wait for the delay the node gives in `retry after N ms`
  or double the pause from 0.5 to 8 seconds, stopping at `expire_at`.
- The host client reports `TICKET_REQUIRED`, `INVALID_TICKET`, `TICKET_REFUSED`
  and `TICKET_MISMATCH` as `refused`. Use the network commands with
  `--bm-endpoint` on a network that requires a ticket.
- `--bm-endpoint` works with a node that has an `https://` URL. Earlier the
  installed command dropped the option without a message: the external message
  got no Block Manager attribution and a deploy was not confirmed.
- `examples/bounty-escrow/scripts/check.sh` builds the wallet that it deploys.
  Earlier it failed in a freshly unpacked SDK unless the wallet example had been
  built before.
- The host libraries read the blocks of the networks that run now. Choose the
  [fee unit and balance rules](host-libraries.md) before taking a snapshot.

## Compatibility

- **A local stand state of an earlier SDK does not open:** the profile changed.
  Run `avm-local-stand init` with a new `--state` path and the profile of this
  SDK, then fund, deploy and set up the contracts again as in
  [Getting Started](getting-started.md#initialize-the-stand).
- A script that treats every status except `consumed` as "not executed" must
  handle `unknown` and exit status 3. `network-status` of a message that the
  node does not know now gives `unknown` instead of `failed`.
- `avm_network_client` keeps its function signatures. `submit_external` and
  `submit_external_through` return `Ok` with `unknown` where a lost status read
  returned `Err`, and can wait until 10 seconds after `expire_at` where a `404`
  ended the call at once.
- The bundled profile's `memory_page_price`, `memory_class_maxima_bytes`,
  `signals_based_traps` and `pooling_linear_memory_keep_resident` remain
  provisional development values. Changing them changes the profile identity.

# AVM SDK 0.7.7

- Get NACKL, SHELL and USDC on shellnet from the ECC minter: anyone calls its
  `shellnet.mint_ecc` with any key. Its ABI ships as
  `examples/wallet/shellnet-ecc-minter.acab`. See
  [Shellnet: deployed contracts](shellnet.md#nackl-shell-and-usdc-from-the-ecc-minter).

## Compatibility

- Documentation and an example ABI only. The bundle keeps the SDK 0.7.5 host
  executables, Wasmtime profile and runtime lockfile from runtime source
  `7df503c0d9af53bc5a152e534224969fdb291c5e`, and the guest sources.
- The bundled profile's `memory_page_price`, `memory_class_maxima_bytes`,
  `signals_based_traps` and `pooling_linear_memory_keep_resident` remain
  provisional development values. Changing them changes the profile identity.

# AVM SDK 0.7.6

- [Shellnet: deployed contracts](shellnet.md) describes the shellnet bridge
  between TVM and AVM: its two endpoints, the 1 SHELL bridge fee, and how to
  send SHELL from AVM to TVM and from TVM to AVM. The ABI of the deployed TVM
  endpoint is `examples/wallet/tvm-avm-bridge.abi.json`.

## Compatibility

- Documentation only. The bundle keeps the SDK 0.7.5 host executables,
  Wasmtime profile and runtime lockfile from runtime source
  `7df503c0d9af53bc5a152e534224969fdb291c5e`, and the guest sources.
- The bundled profile's `memory_page_price`, `memory_class_maxima_bytes`,
  `signals_based_traps` and `pooling_linear_memory_keep_resident` remain
  provisional development values. Changing them changes the profile identity.

# AVM SDK 0.7.5

- The network commands of `avm-local-stand` (`network-call`,
  `network-deploy`, `network-status` and their `--bm-endpoint` reads) accept
  `https://host[:port]` URLs, with port 443 by default, besides
  `http://host:port`. They check the server certificate against the bundled
  Mozilla root store and use TLS 1.3. A producer redirect to a host named
  without a scheme follows the scheme of the request, so a send to a
  Block Keeper's HTTPS API is resent to the producer over HTTPS; an HTTPS
  request never follows a plain HTTP producer. See the
  [CLI reference](cli-reference.md#network-client).
- After the node accepts a message, the network commands keep reading its
  status while the node answers `404`, as while it is `queued`, until 10
  seconds after `expire_at`.
- Shellnet values change to its HTTPS endpoints: send messages to a Block
  Keeper, for example `https://shellnet-1.testbk.ackinacki.org`, without
  `--bm-endpoint` for now, and use `https://shellnet.ackinacki.org` for
  reads. See
  [Shellnet](network.md#shellnet). `examples/wallet/shellnet-quickstart.sh`
  uses these values by default. [Shellnet: deployed contracts](shellnet.md)
  lists the contracts deployed on shellnet and how to deploy there.
- The local stand keeps a FUEL reserve that a contract attaches to an
  outbound message (`fuel_fee_shells > 0`) also on a local-free route and
  debits it from the sender once. After a successful execution of an
  ordinary internal message the receiver gets the unused part of the reserve,
  the whole reserve when the execution ran free, instead of the callback or a
  burn. Failures, refusals and failed deploys keep the earlier settlement.
  See [reserves and DApp splits](fuel-and-fees.md#reserves-and-dapp-splits).

## Compatibility

- The host tools and local stand are built from runtime source
  `7df503c0d9af53bc5a152e534224969fdb291c5e`. The bundled Wasmtime profile
  binds its `Cargo.lock` (`cargo_lock_sha256`); its other values match
  SDK 0.7.4.
- SDK 0.7.5 does not open a local stand state created with SDK 0.7.4: the
  state records the configuration hash of the stand that created it, and
  the profile identity changed. Run `avm-local-stand init` with a new
  `--state` path and the SDK 0.7.5 profile, then fund, deploy and set up the
  contracts again as in [Getting Started](getting-started.md#initialize-the-stand).
- Message bytes, signatures and message hashes do not depend on the profile:
  a message built by SDK 0.7.5 is the one SDK 0.7.4 builds for the same
  inputs.
- The guest SDK sources are those of SDK 0.7.2. Contracts built from the
  same source keep their WASM, ACAB and descriptor bytes and their code hash.
- The host library crates in `host/` are unchanged from SDK 0.7.4;
  `avm_network_client` still opens HTTPS only through a caller's connector.
- The bundled profile's `memory_page_price`, `memory_class_maxima_bytes`,
  `signals_based_traps` and `pooling_linear_memory_keep_resident` remain
  provisional development values. Changing them changes the profile identity.

# AVM SDK 0.7.4

- Add host libraries for off-chain programs in `host/`: the network client
  `avm-network-client` and the AVM block, event and message crates
  `avm-block`, `avm-event-capnp-codec`, `avm-event-binary-codec`,
  `avm-message-codec`, `avm-config`, `avm-canonical`, `avm-types` and
  `proof-data`. They send signed external messages and read their status, and
  check AVM block parts, their commitments and the events and messages they
  carry. See [host libraries](host-libraries.md).
- `avm_test_harness::network_client::{Connection, Connect, submit_external,
  submit_external_through, message_status, message_status_through, bm_token}`
  of the runtime source are now `avm_network_client::{...}` with the same
  names, signatures and outcomes. The message builders and the command-line
  client stay in `avm-local-stand`.

## Compatibility

- The host crates are cut from runtime source
  `3875e2abc74a019e145a1cfd6d69706b574f9bdc`; `host/PROVENANCE.md` lists every
  file. They build with Rust 1.98.0, also as static musl builds for x86_64 and
  aarch64.
- They verify blocks and events of the current shellnet and blocks of the next
  node version (runtime source `e8a008ac79de7fe0502f1ffa1afd08cb5beda0c7`),
  whose block, message and event formats are the same. A block part parses
  only under the exact config of its network, which includes the Wasmtime
  profile of the network's node version.
- The bundle keeps the SDK 0.7.3 host executables, Wasmtime profile and
  runtime lockfile from `3875e2abc74a019e145a1cfd6d69706b574f9bdc`, and the
  SDK 0.7.2 guest sources.
- The bundled profile's `memory_page_price`, `memory_class_maxima_bytes`,
  `signals_based_traps` and `pooling_linear_memory_keep_resident` remain
  provisional development values. Changing them changes the profile identity.

# AVM SDK 0.7.3

- Fix local stand delivery of requested callbacks when a frozen account refuses
  a message. The refusal callback keeps the prepaid FUEL and can run without
  aborting the enclosing call with `InvalidFuelFee`.

## Compatibility

- The bundle rebuilds the host tools from runtime source
  `3875e2abc74a019e145a1cfd6d69706b574f9bdc`.
- SDK 0.7.2 local stand state files remain compatible with the bundled Wasmtime
  profile. The bundle retains the 0.7.2 guest sources, runtime profile and
  runtime lockfile.
- The bundled profile's `memory_page_price`, `memory_class_maxima_bytes`,
  `signals_based_traps` and `pooling_linear_memory_keep_resident` remain
  provisional development values. Changing them changes the profile identity.

# AVM SDK 0.7.2

- Restore the SDK 0.7.0 WASM bytes for existing mint-only and burn-only
  contracts built with the same inputs. SDK 0.7.1 moved a panic source
  location embedded in the compiled WASM and could change a contract's
  code hash even when its execution and output bytes stayed the same.
- Enable the guest feature `mint-burn` for `MintBurnContract` and
  `export_mint_burn_contract!`. The feature enables `system-mint` and
  `contract-burn` and keeps the combined export opt-in. If you adopted the
  combined export in SDK 0.7.1, update your dependency to enable
  `mint-burn`. See [mint and burn from one contract](../examples/ecc-burner/README.md#mint-and-burn-from-one-contract).

## Compatibility

- The separate mint-only, burn-only and ordinary guest APIs keep their
  existing encoding. The bundle keeps the same 0.7.0 host executables,
  Wasmtime profile and runtime lockfile from
  `8fd9a745b2cd7c3b817c2f16842c915bcbd259c9`.
- The bundled profile's `memory_page_price`, `memory_class_maxima_bytes`,
  `signals_based_traps` and `pooling_linear_memory_keep_resident` remain
  provisional development values. Changing them changes the profile identity.

# AVM SDK 0.7.1

- Enable `system-mint` and `contract-burn` together to use
  `MintBurnContract` and `export_mint_burn_contract!`. The single
  `process_message` export can return mint, burn, both or neither. Use
  `encode_mint_burn_output` to check the bytes in native tests. See
  [mint and burn from one contract](../examples/ecc-burner/README.md#mint-and-burn-from-one-contract).
- Minting still requires the network to designate the executing account,
  code and currency. The runtime credits the mint before it debits the burn.
  Both intents require a successful message. The `init` and batch surfaces
  carry neither intent.

## Compatibility

- The ordinary, mint-only and burn-only surfaces retain their existing
  encoding. The guest crate remains version `0.1.1` with the same default
  features.
- The bundle reuses the SDK 0.7.0 host executables, Wasmtime profile and
  runtime lockfile from `8fd9a745b2cd7c3b817c2f16842c915bcbd259c9`. The
  local stand still rejects mint-bearing calls with status 59 because it has
  no designated minter.
- The bundled profile's `memory_page_price`, `memory_class_maxima_bytes`,
  `signals_based_traps` and `pooling_linear_memory_keep_resident` remain
  provisional development values. Changing them changes the profile identity.

# AVM SDK 0.7.0

- The guest crate's opt-in feature `contract-burn` lets contracts burn
  currency they hold from `process_message`. Implement
  `BurnContract::process_burn_message` and use `export_burn_contract!` to
  return the response and the amounts to burn. See the
  [ECC burner example](../examples/ecc-burner/README.md#burn-api).
- The bundled local stand applies the burn from the contract's available
  balance before sending outbound value. A burn above that balance returns
  status 56. A malformed burn intent or a burn intent returned by `init`
  returns status 44. Burn intents belong exclusively to `MessageOutput`.
  See [execution statuses](statuses-and-errors.md#execution-statuses).
- A child deployment that refuses during `init` now returns the remaining
  attached value after the init fee. The parent call commits and the child
  address has no record when its balance reaches zero.
- The local stand accepts `--identity developer|package-owner|user` when
  deploying committed code. The default signer is `developer`. Account
  inspection also reports the retained balances as exact decimal strings.
  See [local stand options](cli-reference.md#avm-local-stand).
- The paired runtime's host client accepts an application-provided connection
  for submission and status. An HTTPS submission requires HTTPS on every
  producer redirect. See [caller-supplied host connections](network.md#caller-supplied-host-connections).

## Compatibility

- The host tools use runtime source
  `8fd9a745b2cd7c3b817c2f16842c915bcbd259c9`. Burn calls on a network require
  node support. Older nodes return status 44 on a call that emits a burn.
- The Wasmtime profile and runtime lockfile match SDK 0.6.9. The guest crate
  remains version `0.1.1` with unchanged default features. Guest builds
  require Rust/Cargo 1.99.1 and native tools use 1.98.0.
- The bundled profile's `memory_page_price`, `memory_class_maxima_bytes`,
  `signals_based_traps` and `pooling_linear_memory_keep_resident` remain
  provisional development values. Changing them changes the profile identity.

# AVM SDK 0.6.9

- The host tools and local stand use runtime source
  `b8f039ff2ea0ad9e0e4e225abd25063edfcc4010`. The bundled stand executes
  `AccountBatch` code: an external call or an internal message to code built
  with `execution_mode = "account_batch"` runs it instead of returning
  status 21. One AccountBatch invocation is capped at 1031871955 FUEL, the
  message cap; in SDK 0.6.8 the stand's `max_bucket_execution_fuel` was
  2063743910. See [runtime limits](runtime-limits.md#fuel-and-failure-diagnostics).
- The bundled Wasmtime profile binds the `Cargo.lock` of this runtime source
  (`cargo_lock_sha256`). Its other values match SDK 0.6.8.
- The bundled profile's `memory_page_price`, `memory_class_maxima_bytes`,
  `signals_based_traps` and `pooling_linear_memory_keep_resident` remain
  provisional development values. A change to these settings changes the profile identity.

## Compatibility

- SDK 0.6.9 works with the current shellnet node and with its next update.
  Shellnet already executes AccountBatch code with the same bucket cap as the
  bundled stand. The node message API, the Block Manager token and account
  reads, and the account layout that the SDK uses do not change in that
  update.
- `network-call` and `network-deploy` keep `--bm-endpoint` and the Block
  Manager deploy confirmation of SDK 0.6.8, with the same output and exit
  status.
- SDK 0.6.9 does not open a local stand state created with SDK 0.6.8. The
  state records the configuration hash of the stand that created it, the
  SDK 0.6.9 stand configuration differs, and every command fails with
  `local state config hash ... differs from active ...`. To recreate the
  state, run `avm-local-stand init` with a new `--state` path and the
  SDK 0.6.9 profile, then fund, deploy and set up the contracts again as in
  [Getting Started](getting-started.md#initialize-the-stand). `init` creates
  new identities for the new state. Keep the earlier state with the SDK 0.6.8
  tools and profile if you still need it.
- The guest SDK crate remains version `0.1.1` and is unchanged. From the same
  source the SDK 0.6.9 builder writes the same WASM, ACAB and descriptor bytes
  as SDK 0.6.8, so contracts keep their code hash. Guest builds require
  Rust/Cargo 1.99.1; native tools use 1.98.0.

# AVM SDK 0.6.8

- Revenue Hub and Vesting Streams accept complete addresses for externally
  deployed peers. Each external deploy creates its own DApp. Deploy the
  components, pass their full addresses to Init and bind, and rebuild the
  bundled contracts to use the fix. Existing same-DApp constructor data with
  a zero DApp id still resolves to the deployed account's DApp.
- The Contract A v1 example reserves one SHELL for callback-requesting
  forwards to another DApp. Its same-DApp callback path and no-callback
  reserve are unchanged.
- The batch patch example accepts a valid internal patch message from
  a different DApp.
- The application gates exercise external deployments, Init, bind, and
  cross-DApp callback delivery.
- The bundled profile's `memory_page_price`, `memory_class_maxima_bytes`,
  `signals_based_traps` and `pooling_linear_memory_keep_resident` remain
  provisional development values. A change to these settings changes the profile identity.

## Compatibility

- The host tools and local stand use runtime source
  `11451d4a83c8dcf6731010b63157872a2f82c366`. The Wasmtime profile and FUEL
  caps match SDK 0.6.7. AccountBatch execution remains inactive on the stand
  and shellnet. Calls that reach the execution-mode check return status 21.
- `network-call` and `network-deploy` keep the `--bm-endpoint` option of
  SDK 0.6.7, and `network-deploy --bm-endpoint` keeps the Block Manager deploy
  confirmation, with the same output and exit status. The installed
  `avm-local-stand` command now runs `scripts/avm-local-stand.sh`, which
  provides these options with `scripts/block_manager.py` and Python 3. See
  [Block Manager attribution](network.md#block-manager-attribution).
- To go back to an earlier release, remove the `avm-local-stand` link that
  SDK 0.6.8 created in your bin directory, then install the earlier release
  with its own installer.
- SDK 0.6.8 works with the current shellnet node and with its next update.
  The update keeps the node message API, the Block Manager token and account
  reads, and the account layout that the SDK uses. After the update,
  AccountBatch code executes on shellnet instead of returning status 21, and
  one AccountBatch invocation is capped at 1031871955 FUEL. The bundled stand
  keeps the current shellnet behaviour.
- The guest SDK crate remains version `0.1.1`. Its input buffer and arena
  implementation match SDK 0.6.7. Existing deployments continue to execute
  the WASM they already run.

# AVM SDK 0.6.7

- Attribute network messages to a Block Manager: `network-deploy` and `network-call` take `--bm-endpoint <url>`, read that Block Manager's current attribution token with `GET /v2/avm/bm_token` and send it with the message. The network counts each attributed message that executes successfully and pays its fee toward that Block Manager's reward. Without the option a message is not attributed, as before. See [Block Manager attribution](network.md#block-manager-attribution).
- Document shellnet, the public test network: the node API for sends and message status, the Block Manager for attribution, account reads and events, the network id and the two system minters, NACKL (ECC id 1) and SHELL (ECC id 2), with their accounts. See [Shellnet](network.md#shellnet).
- Get test SHELL on shellnet: anyone calls the SHELL minter's `shellnet.mint` with any key, and it sends the requested SHELL to any address, also one without a contract. The minter's ABI ships as `examples/wallet/shellnet-shell-minter.acab`. See [get test SHELL](network.md#get-test-shell).
- Read AVM accounts and events on shellnet from its Block Manager: `GET /v2/account` returns the account's balances, state, code hash and data in a documented layout, and the GraphQL query `blockchain { avm_events }` returns the events of finalized blocks with filters and paging. The wallet example's `shellnet_read.py` decodes both and rejects an account payload that does not follow the layout; `examples/wallet/account-readback-vectors.json` holds valid and malformed payloads, and `test_shellnet_read.py` checks the decoder against them. See [read accounts and events](network.md#read-accounts-and-events).
- `network-deploy` with `--bm-endpoint` confirms the deploy with the Block Manager's `GET /v2/account`: it does not send to an address whose account is already active (`already_active`), and after the message is `consumed` it reads the account every 2 seconds, for at most 600 seconds in all, until the account is active with the deploy's code hash. `confirmation.status` is `desired_state_active` (the state the deploy asked for, which does not prove that this message made it), `other_code`, `not_confirmed` or `read_failed`; neither of the last two means that the network refused the deploy, and the output keeps the `outcome` of the send. The command exits with status 2 unless the status is `desired_state_active`. Before, it reported `consumed` and exited 0 also for a deploy the network refused. See [network deploy](network.md#step-4-deploy).
- BM public endpoints are still being updated. On shellnet send every message straight to the node; `--bm-endpoint` is optional, and the quickstart sends without it unless `AVM_SHELLNET_BM` is set.
- Add the wallet example's `shellnet-quickstart.sh`: mint, deploy, mint to the deployed wallet, call and read on shellnet in one script; `AVM_SHELLNET_PUBLISH=1` publishes a wallet build that the network does not have yet. `shellnet_read.py events` reads the pages of the events of one `dapp_id:account_id` address and event name that the Block Manager serves, after a cursor that `shellnet_read.py cursor` gives, and stops on a page that does not advance the cursor; paging is not a guarantee of complete delivery. See [quickstart](network.md#quickstart-mint-deploy-call-read).
- The network commands accept only an `http://host:port` URL: give the port also for port 80, for example `http://shellnet.ackinacki.org:80`.
- The bundled profile's `memory_page_price`, `memory_class_maxima_bytes`, `signals_based_traps` and `pooling_linear_memory_keep_resident` remain provisional development values; changing them changes the profile identity.

## Compatibility

- The bundled tools and profile match the runtime source `9771f1638e963cdeface7d00df886621c5cbd94d`. Against the SDK 0.6.6 runtime source `9df1f812f0ba20fcecf9b2eca460a1fd33ce5d85`, the runtime `Cargo.lock`, the profile and the guest crate are unchanged, so the profile identity of SDK 0.6.6 stays valid and contracts built with SDK 0.6.6 keep their WASM and code hash. The bundled tools change by the network client's `--bm-endpoint` and deploy confirmation and by these runtime changes: `avm-message-queue` removes consumed records in one record-tree pass and seeks a resumed selection or admission walk to its resume point; `avm-block-pipeline` starts no selection after an admission cutoff and checks each producer portion once; `avm-event-ring` restores only the records that a read across threads reads; `avm-event-capnp-codec` adds `decode_capnp_event`; `avm-block` exposes the event records of a parsed segment. A local stand state written by SDK 0.6.6 opens, replays and executes under SDK 0.6.7.
- `--bm-endpoint` needs a Block Manager that serves `GET /v2/avm/bm_token`.
- The guest crate remains version `0.1.1`; guest builds require Rust/Cargo 1.99.1 and native tools use 1.98.0. Linux x86-64-v3 and Python 3.11+ are required. Examples are educational; this release does not establish production-network or performance acceptance.

# AVM SDK 0.6.6

- Internal event rings are now the guest crate's feature `event-rings`: a contract need not write or read them. `EventKind::Internal`, the read declarations and the reader of their results exist only with it, so a contract that writes internal events or declares reads enables it (`features = ["event-rings"]`) or no longer compiles: a breaking change of the guest crate, which keeps version `0.1.1`. A contract without it carries no ring code; external events need no feature. See [enable internal event rings](events.md#enable-internal-event-rings).
- Read the internal events of other accounts. With the feature `event-rings`, a contract declares exact reads, each a source account and an `event_class`, for an internal message it sends, in the new `outbound_event_reads` field of `MessageOutput` and `BatchOutput`. The receiver reads the results with `MessageInput::internal_event_reads`, and `decode_event_fields` decodes an event's fields. A read may name any account in any DApp and sees the state at the start of the receiver's block. See [read internal events in a contract](events.md#read-internal-events-in-a-contract) and the new [internal-event-reads example](../examples/internal-event-reads/README.md).
- The local stand executes declared reads. A network node executes them only when it runs this release's runtime source (see Compatibility) or a runtime that contains it; the runtimes of SDK 0.6.5 and earlier fail a call whose output declares reads with status 44 (`VM_ABI_OUTPUT_MALFORMED`).
- With the feature `event-rings`, `MessageOutput` and `BatchOutput` have the `outbound_event_reads` field: code that enables the feature and builds either with a struct literal must add `outbound_event_reads: Vec::new()`. Without the feature both are unchanged. An output without reads keeps its exact bytes.
- Rebuilding a contract with this guest crate changes its WASM and therefore its code hash. A contract without the feature `event-rings` no longer carries ring code and becomes slightly smaller. Existing deployments keep their code until rebuilt and redeployed, and a rebuilt contract is a new code version.
- Add the guest crate's `system-mint` feature: `MintContract` and `export_mint_contract!` build a system minter, whose `process_message` also returns the currencies it mints. It exists for the shellnet SHELL minter: a mint succeeds only for an address, code and currency that the network configuration designates, and fails with status 59 (`VM_MINT_NOT_ALLOWED`) otherwise. On other networks currency comes through the bridge. Minting needs the same runtime as declared reads: the runtimes of SDK 0.6.5 and earlier fail a call whose output carries a mint intent with status 44 (`VM_ABI_OUTPUT_MALFORMED`). The local stand has no designated minter yet; fund its accounts with `fund-user`. The feature adds no code to a contract built without it.
- deploy-callback-repro: the malformed deploy case now sends the captured deploy body with a non-zero reserved field, which the sender's output accepts as a deploy and the receiver rejects with status 63 (`VM_DEPLOY_FAILED`), returning the 17 SHELL. The runtime classifies an outbound body that starts with `ACDP` as a deploy, so the four-byte `ACDP` body that the case sent before failed the sender's own call with status 44 and never reached the receiver.
- Remeasure the memory records (`avm-memory.json`) of the bundled examples for the new guest crate.
- The bundled tools allow an account's data up to 4194304 bytes (`max_account_data_bytes`, was 1048576). A message input carries the account data outside its 1048576-byte cap, so an account at its data limit stays callable; an `AccountBatch` input has a 6291456-byte cap, account state included. See [runtime limits](runtime-limits.md).
- Nothing in a frozen account changes until a message unfreezes it. Every other internal message to it fails before WASM with status 12 (`VM_ACCOUNT_FROZEN`) and pays the fixed rejection fee of 3,000,000 FUEL (`pre_wasm_rejection_fee_fuel`) from its own value or reserve; the value of a callback or automatic refund to it burns. See [storage rent](runtime-limits.md#storage-rent).
- An account's `last_trans_lt` is now the LT of the last message its last transaction produced, or the transaction LT when it produced none, as a TVM account keeps the end LT of its last transaction; it was the transaction LT.
- Inbox occupancy never rejects a message: a deep inbox executes in parts over later blocks, and status 6 (`VM_ACCOUNT_INBOX_FULL`) is never produced.
- The local stand selects every ready account in one block, each account up to the 1048576-byte input cap.
- The bundled profile's `memory_page_price`, `memory_class_maxima_bytes`, `signals_based_traps` and `pooling_linear_memory_keep_resident` remain provisional development values; changing them changes the profile identity.

## Compatibility

- The bundled tools and profile match the runtime source `9df1f812f0ba20fcecf9b2eca460a1fd33ce5d85`, the minimum runtime source for declared internal event reads and for minting. The profile records the runtime source's new `Cargo.lock` digest, so its identity changed: use this release's tools and profile together and create fresh local stand state. The runtime accepts outputs that declare internal event reads; outputs without them keep their bytes and meaning. Existing deployments keep their WASM until rebuilt and redeployed.
- The guest crate remains version `0.1.1`, although contracts that write internal events or declare reads must now enable its feature `event-rings`; guest builds require Rust/Cargo 1.99.1 and native tools use 1.98.0. Linux x86-64-v3 and Python 3.11+ are required. Examples are educational; this release does not establish production-network or performance acceptance.

# AVM SDK 0.6.5

- Follow the network's DApp deploy rule in the bundled tools and examples. An external deploy creates the first contract of a new DApp at `(account id, account id)`, and only an internal deploy from a contract of a DApp creates another account in that DApp; the local stand now refuses any other deploy, as the node does. Each example publishes its packages by external deploys, and the application's first contract, a wallet, creates the other accounts of the application by internal deploys of the published code. The SDK 0.6.4 examples deployed every contract by an external deploy into one shared DApp, which this runtime refuses.
- vesting-streams and revenue-hub: init data names the peers that live in the account's own DApp, the vesting payout and refund receivers, the vault member receivers and a receiver's audit ledger, by account id after a zero DApp id, and init places the account's own DApp id. The self, nonzero and distinct checks remain, and wallets keep full addresses. Vesting init also accepts an internal deploy from the wallet named in its init data. The init data format of these contracts changed: rebuild and redeploy them with the new journeys.
- factory-child-provenance: children live in the factory's DApp. A relay's forged child deploy into the factory's DApp is refused at the DApp boundary, and the child's own deployer check is shown in the relay's DApp. Only the factory deploys in its DApp, with the code version it runs, so a sender that passes the factory's check is one of its own children: the SDK 0.6.4 limitation in which a relay's child of another code version passed the check no longer occurs. The address still does not commit the code version. deploy-callback-repro: the parent deploys into its own DApp, and the externally deployed capture account is the cross-DApp destination.
- Size the wallet, deploy-callback-repro and factory-child-provenance examples for the largest body the network allows. Their memory records were measured without one, so with the SDK 0.6.4 records a wallet send of a 24,000-byte body ended with status 43 (`VM_ABI_OUTPUT_MISSING`) and of a 65,442-byte body with status 32 (`VM_WASM_MEMORY_LIMIT`). Their tests now forward 65,442, 65,459 and 65,460 bytes and show that one byte more is rejected at ingress, and their arenas grow from 44,155, 41,801 and 50,872 to 131,759, 133,824 and 132,257 bytes. Remeasure your own contract with the largest inputs it accepts; see [contract memory](contract-memory.md).
- Remeasure the memory records of the vesting, revenue vault and revenue receiver contracts for their new init data; the other memory records are unchanged.
- The packaged lifecycle test creates contract A and contract-a-v2 from the wallet in its DApp, and contract-a-v2 deploys contract-b with the forward value. contract-b's init counts that deploy as its first delivery and pays two one-unit payouts back to contract-a-v2, so its count is 1 after the deploy and 2 after the forward from contract A.
- `avm-local-stand init` and `network-deploy` no longer require `--dapp-id`, which never set a deployed address: an external deploy creates a new DApp at the contract's own account id. Without it `init` draws a fresh DApp id for the stand; `network-deploy` still accepts it from older scripts, without effect on the deploy.
- Fix a local stand error on a valid history, as on the network: an internal message without value to an address that has no account leaves the address absent. The stand rejected the block with `local_pipeline_transition_invalid`.
- The local stand accepts a deploy whose `init` sends messages to another DApp. It now expects the FUEL reserve and the cross-DApp delivery fee of those messages in the deploy's economics, as the node charges them; the SDK 0.6.4 stand refused such a deploy with `local deploy materializer returned non-canonical effects`.
- `avm-contract-build` selects an external path package whose crate name occurs at another version in the locked dependency graph, or that exposes such a package, through version-specific Cargo `[patch]` entries instead of a `paths` override, which cannot select one version of a crate name. The build receipt records these entries as `cargo_patches`.
- The local stand's `AVM_MEMORY_REPORT` capture keeps every guest execution of a command. It kept at most 1024, so a command with more executions, such as a long replay or a call that drives a long internal chain, lost its result, saved an empty incomplete report and exited with status 2.
- Correct the documentation: [runtime limits](runtime-limits.md) states where a deploy places an account, and the [getting started](getting-started.md), [network](network.md), [contract deploy](contract-deploy.md) and [command reference](cli-reference.md) guides no longer describe one shared DApp or pass `--dapp-id`.
- The bundled profile's `memory_page_price`, `memory_class_maxima_bytes`, `signals_based_traps` and `pooling_linear_memory_keep_resident` remain provisional development values; changing them changes the profile identity.

## Compatibility

- The bundled tools and profile match the runtime source `a14cddea02030f184e15c63f66d332f10416fa80`. The profile is unchanged from SDK 0.6.4. The node runtime enforces the DApp deploy rule above for every new deploy; existing deployments keep their WASM until rebuilt and redeployed.
- The local stand state format changes to version 9. Local stand state created with an earlier SDK is rejected with `local_state_version_unsupported`: create fresh local stand state for this bundle and keep earlier tools, profile and retained state together.
- The guest crate remains version `0.1.1`; guest builds require Rust/Cargo 1.99.1 and native tools use 1.98.0. Linux x86-64-v3 and Python 3.11+ are required. Examples are educational; this release does not establish production-network or performance acceptance.

# AVM SDK 0.6.4

- Stop initializing the heap input buffer in the contract SDK. The host writes the whole input before the entrypoint runs, so the SDK now only reserves the buffer for an input above its 4 KiB static region. In SDK 0.6.3 the compiler could still fill that buffer before contract code ran, depending on how it generated the contract, at about 3 FUEL per input byte. A call with an input of about 1 MiB now pays only for the extra memory pages: about 3,600 FUEL more than a call with a 64 KiB input, instead of about 2.9 million FUEL more. A callback handler, which runs on a fixed budget, can therefore receive a larger account state. Rebuild a contract to get the saving; its WASM bytes change. This release adds no unsafe code; [unsafe code](unsafe.md) describes the input buffer, its invariant and its tests.
- Remeasure the memory records (`avm-memory.json`) of the bundled examples for the new input buffer. The largest stack change is the contract-a-v1 example, from 2688 to 2960 bytes; no example comes near a limit.
- Fix two local stand errors on valid histories, as on the network. The stand now reopens a state in which a retained internal message ran in a later block than the block that created it; it failed with `local_state_internal_message_invalid`. A message that follows a code upgrade of the same account in the same block, such as the callback of a self-upgrade, now runs on the new code instead of failing with `local_pipeline_selection_changed`.
- Correct the documentation: on the local stand only the hashes of the messages a contract sends differ from the network's, and a deploy that publishes new code is admitted by the block producer without its code bytes.
- The bundled profile's `memory_page_price`, `memory_class_maxima_bytes`, `signals_based_traps` and `pooling_linear_memory_keep_resident` remain provisional development values; changing them changes the profile identity.

## Compatibility

- The bundled tools and profile match the runtime source `7edc5d8fe57a91729299d09ff191a68254f8b7d5`. The node runtime and the profile are unchanged from SDK 0.6.3; the guest crate's input buffer and the local stand changed. Existing deployments keep their WASM until rebuilt and redeployed.
- The guest crate remains version `0.1.1`; guest builds require Rust/Cargo 1.99.1 and native tools use 1.98.0. Linux x86-64-v3 and Python 3.11+ are required. Examples are educational; this release does not establish production-network or performance acceptance.

# AVM SDK 0.6.3

- Accept the return of an unused FUEL reserve in the local stand. An internal message that requests a callback and carries a FUEL reserve larger than its charge, such as a cross-DApp call with a callback, returns the unused reserve to its sender in the callback as ordinary SHELL value, as on the network. Earlier local stands rejected such a call with `local call fees do not conserve canonical debits`. The [deploy callback example](../examples/deploy-callback-repro/README.md) now also checks ordinary calls with callbacks across DApps, with a successful or rejecting receiver.
- Keep a funded address without a contract as an ordinary `Uninit` account that holds its balance, as on the network. After `fund-user` of an undeployed address, local stand `inspect` lists the address under `accounts` instead of `funding`, and `inspect --account` reports a zero `selected_code_id`. Scripts that looked for a prefunded address in `funding` must look in `accounts`.
- Stop zero-filling the heap input buffer in the contract SDK. The host writes the whole input before the entrypoint runs, so a call input above the SDK's 4 KiB static region no longer pays a `memory.fill` of about 3 FUEL per input byte before contract code runs. A callback handler, which runs on a fixed budget, can therefore receive a larger account state. Rebuild a contract to get the saving; its WASM bytes change. The buffer is the SDK's second private unsafe site: [unsafe code](unsafe.md) lists both sites with their invariants and tests.
- Build the contract SDK's entry points, input buffer and guest arena only for `wasm32`, the target the node runs. A native build of a contract crate still compiles for your own logic tests but exports no entry points; exercise the entry points as WASM, for example on the local stand. A dispatch entered while another dispatch of the same instance runs is refused before it reads any input.
- Make the local stand report failures as the node does. A `call` whose contract returns its own status (1000 and above) now exits with status 2 and reports `"error": "execution_failed"` with that `status_code`, committed and charged, instead of `"status": "ok"`; read the status from `status_code`. Internal events above the per-account ring limits fail the call or the deploy with status 54 (`VM_EVENT_LIMIT_EXCEEDED`).
- Add user guides: [concepts](concepts.md), [events](events.md), [from the local stand to a network](network.md) with what a network lets you read today, [message statuses and common errors](statuses-and-errors.md) and [known limitations](known-limitations.md); the README now maps every page to the question it answers.
- Document the [callback budget](fuel-and-fees.md#callback-budget). A handler runs on the fixed 1 SHELL callback fee, which the requester cannot raise and which also pays the handler's memory pages. A callback is terminal; a reply that needs more FUEL is an ordinary message with its own `fuel_fee_shells`.
- Correct the documentation: the optional `avm.precompile` crypto import is the only admitted import; a block carries at most one `Init` record with `InitExecuted` for a code hash, whether its `init` succeeded or failed; and `delete-account` is a local stand control command with no network equivalent. The Revenue Hub vault metadata no longer declares the unused status 3013.
- The bundled profile's `memory_page_price`, `memory_class_maxima_bytes`, `signals_based_traps` and `pooling_linear_memory_keep_resident` remain provisional development values; changing them changes the profile identity.

## Compatibility

- The bundled tools and profile match the runtime source `ffebc633aacc5f7e1f7e735014177d38939343e7`. The profile identity changed, so use this release's matching tools and profile together and create fresh local stand state. Existing deployments keep their WASM until rebuilt and redeployed.
- The guest crate remains version `0.1.1`; guest builds require Rust/Cargo 1.99.1 and native tools use 1.98.0. Linux x86-64-v3 and Python 3.11+ are required. Examples are educational; this release does not establish production-network or performance acceptance.

# AVM SDK 0.6.2

- Add synchronous BLAKE3, SHA-256 and strict Ed25519 verification through the single `avm.precompile` host import. The safe Rust helpers are `crypto::blake3`, `crypto::sha256` and `crypto::ed25519_verify`; verification uses the supplied message directly, without an implicit prehash. See [contract crypto helpers](crypto.md).
- Charge PROVISIONAL compute FUEL before native work: BLAKE3 costs 2,048 + 8 per input byte, SHA-256 costs 2,048 + 4 per input byte, and `ed25519_verify_strict` costs 300,000 + 12 per input byte, including the 96-byte public-key/signature prefix. WASM instructions are charged separately. These prices may change after validator calibration; existing compute allowances and memory payment are unchanged.
- Add the safe [signature verifier example](../examples/signature-verifier/README.md). Its WASM is 29,183 bytes, down from 88,780 bytes when cryptography was compiled into the guest.
- The bundled profile's `memory_page_price`, `memory_class_maxima_bytes`, `signals_based_traps` and `pooling_linear_memory_keep_resident` remain provisional development values; changing them changes the profile identity.

## Compatibility

- Contracts using these crypto helpers require a node with `avm.precompile` support. The minimum runtime source is `4eb0f4dd4a52f3e69d1dcb549a59835e233364ca`; earlier runtimes reject the import during admission. Contracts that do not use the helpers remain import-free.
- Use this release's matching tools and profile together, and create fresh local stand state for its changed profile identity. Existing deployments keep their WASM until rebuilt and redeployed.
- The guest crate remains version `0.1.1`; guest builds require Rust/Cargo 1.99.1 and native tools use 1.98.0. Linux x86-64-v3 and Python 3.11+ are required. Examples are educational; this release does not establish production-network or performance acceptance.

# AVM SDK 0.6.1

- Use relative schedules in `vesting-streams`: start, cliff and end are offsets from the first execution, zero start is allowed, late deployment and funding are accepted, and cancellation after end preserves the full earned amount with no refund entitlement. The `time` event field now reports elapsed seconds from the first execution. State grows from 3592 to 3600 bytes; the new schema id is `252aa2507344852d6703cbe2d53e2020230641e4c6938a93e3ca2f5599af63a5`.
- Use a relative deadline in `bounty-escrow`, measured from its first execution. Deployment and exact one-time funding are accepted after the offset; late submission and approval acknowledge expiry without creating approved rights, and unapproved funds become refundable. Zero offset is valid. Late submission and approval emit `escrow.expired`; status 2005 is returned only for a refund before the offset. State grows from 2864 to 2872 bytes; the new schema id is `611387b8821a94e71fe7a21553d177ef902715f238624b464ba94ec81999b8a7`.
- Store Revenue Hub governance times as wide elapsed offsets from the first execution. A zero governance delay is allowed; expired votes and executions succeed with `hub.expired` and apply no vote or action. Expiry status 3013 is reserved and is no longer returned by votes or executions. Proposal times are now 8 bytes each, expanding the proposal record from 48 to 64 bytes and moving member records from byte 2504 to byte 2520. Vault state grows from 4168 to 4192 bytes; the new schema id is `9b29bb574f1cbe12d9904f2e1c40ea1fade8285ef49566d274b5195ce6a9335f`.
- Deploy a module above 1 MiB, up to `max_code_size`, on the network and on the local stand: the input of a deploy that carries code is bounded only by its own `max_code_deploy_input_bytes` (3276800 bytes). SDK 0.6.0 also applied the general 1048576-byte input limit and rejected such deploys; every other input keeps that general limit.
- The `init` of a deploy that carries code receives the whole deploy message, module included, so the contract's `arena_bytes` must hold that input and the `init` output together. Measure both deploy forms, a deploy that carries the code and a deploy from a committed selection, with production-sized `init_data`, `salt`, `ui_name` and `deploy_meta`, and remeasure `avm-memory.json` after any source, dependency, toolchain or supported-input change; see [contract memory](contract-memory.md).
- Keep a deploy's `salt`, `ui_name` and all `deploy_meta` field names and values within 235 bytes together: the mandatory `avm.account.init` event must fit `max_event_value_bytes` (500 bytes), and a larger deploy fails its `init` with status 44 (`VM_ABI_OUTPUT_MALFORMED`) on the network and on the local stand. Put larger deploy data into `init_data`.
- Admit an external deploy, on the network and on the local stand, only when the funding already committed at its address covers its whole pre-execution charge: its `fuel_fee_shells`, the account initialization fee and, for a deploy that introduces a new selection, the Code Library publication fee; see [code publication fee](fuel-and-fees.md#code-publication-fee). A zero `fuel_fee_shells` is not admitted. Both rules also hold for a deploy of already published code that would complete at once. A refused deploy is not charged and its nonce stays unused, so a funded and paid deploy can reuse it; the reason is `cannot pay the external: InsufficientBalance` for insufficient funding and `cannot pay the external: RouteRequiresFee` for a zero fee.
- Check on the local stand that an external call or deploy can be paid where the network checks it, after the owner key and before the time, nonce and signature checks, and refuse it with the network's reason: an unpaid call now reports `cannot pay the external: RouteRequiresFee` instead of `local call charge failed: RouteRequiresFee`.
- Commit on the local stand, as on the network, an external call that reached WASM execution and then failed: its charge and its spent nonce are committed and none of its effects are kept; see [runtime limits](runtime-limits.md#fuel-and-failure-diagnostics).
- AccountBatch execution is not supported by the node yet; a message to such code ends with status 21. The local stand ends it the same way, and the bundled `contract-batch-patch` example and the Revenue Hub audit ledgers are now message-isolated contracts.

## Compatibility

- Rebuild and redeploy copies of `vesting-streams`, `bounty-escrow` and the Revenue Hub vault to use the new relative schedules and state schemas. Existing deployments keep their old WASM and behavior; no migration handler is provided. Constructor schedule values are durations rather than calendar timestamps.
- Fund the address of every external deploy for its whole pre-execution charge, including the publication fee of a new selection, and give the deploy a non-zero `fuel_fee_shells`: such deploys that SDK 0.6.0 admitted are now refused.
- Scripts that match the local stand's refusal reason for an unpaid external call must expect the network's reason.
- Code built with `execution_mode = "account_batch"` still deploys and initializes, but every message to it ends with status 21. Rebuild copies of the earlier `contract-batch-patch` or Revenue Hub audit examples from this release's message-isolated sources and redeploy them.
- The bundled profile's `memory_page_price`, `memory_class_maxima_bytes`, `signals_based_traps` and `pooling_linear_memory_keep_resident` are provisional development values: they can change before network acceptance, and a bundle with other values has a different profile identity.
- Linux x86-64-v3 and Python 3.11+ are required; see the bundle manifest for measured GLIBC dependencies. Examples are educational, and this SDK release does not establish production-network or performance acceptance.

# AVM SDK 0.6.0

- Authorize external calls by the owner key that a contract keeps in its own data: declare `owner_key_offset` in `[descriptor]` of `avm-contract.toml`, and the builder writes it as a trailing `u32` of the code descriptor. Only that key signs an external call; any other key, or an account without a key, is rejected with `AccountKeyNotAllowed` before any charge; see [owner key and external calls](owner-key-and-external-calls.md).
- Write, read and rotate the key with the guest helpers `set_owner_key`, `owner_key` and `OWNER_KEY_BYTES`. Deploy installs no key; by the SDK convention `init` writes the deploy's `owner_id`, and a rotated key authorizes calls from the next block.
- Reject value on external messages with `ExternalValueNotAllowed`. Fund an account by an internal message or, on the local stand, with `fund-user --extra-currencies`.
- Call and deploy contracts on a network with `avm-local-stand network-call`, `network-deploy` and `network-status`: they sign external messages with key files, send them to a node's `POST /v2/avm/messages`, follow its redirect to the destination's producer and wait for the outcome, such as `consumed` or `MESSAGE_REJECTED` with `AccountKeyNotAllowed` or `NonceReplay`; see [the CLI reference](cli-reference.md#network-client).
- Add the owner wallet example, which turns one signed external call into one internal message with value and an optional callback, the way other people reach a contract.
- Deploy contracts whose deploy body exceeds 65536 bytes: a deploy that carries code may have a body of up to 3145728 bytes (`max_code_deploy_body_size`) and a module of up to 3145440 bytes (`max_code_size`); every other message keeps the 65536-byte body limit. Its `init` input has its own 3276800-byte cap (`max_code_deploy_input_bytes`); see [runtime limits](runtime-limits.md#state-output-and-deploy-body-are-different-limits).
- On the network, a deploy that publishes new code completes in three phases: the block producer admits the deploy without the code bytes, compiles the module within 120 seconds before its bytes enter a block, and `init` runs 120 seconds after the publishing block is final. A deploy over committed code, by an external or an internal message, completes at once; see [contract deploy](contract-deploy.md).
- Charge the Code Library publication fee of a deploy that carries code by the module's size and function count: 1000 SHELL for every started 40 KiB unit, with 256 functions included per unit; see [code publication fee](fuel-and-fees.md#code-publication-fee). Reusing a published selection still pays no publication fee.
- Declare the module's function count in the deploy body: the stand writes the number of entries of the WASM function section at body offset 286 (`function_count`), and `MessageInput::deploy()` accepts it. A deploy without code keeps it 0.
- Sign a deploy that carries code without its code bytes: its signatures cover the deploy with the WASM module omitted, under a separate hash domain, and still bind `code_hash`, `code_len` and `function_count`. Deploys without code keep their signing.
- Reject a `br_table` instruction with more than 65520 targets in code admission.
- Take the guest ABI arena's memory on demand. The configured arena capacity still bounds the simultaneously live input and output bytes, but it is no longer reserved in initial memory: an allocation that fits a 4-KiB static region stays there, and a larger one takes heap memory during the call that makes it. Each call pays only for the pages its own input, output and work use; see [contract memory](contract-memory.md).
- Decode the entrypoint input in place instead of copying it into the heap first, so a large input, such as an initialization message that carries the contract's own module, needs its pages once and no second copy.
- Keep the arena capacity checks, the two live allocations freed in LIFO order, exact-pointer frees, distinct output placement, the guest ABI, the Core-WASM V2 instruction set, operation prices, memory payment and the other runtime limits of SDK 0.5.1.

## Compatibility

- The stand configuration identity changes. Local stand state created with an earlier SDK is rejected with a configuration mismatch: create fresh local stand state for this bundle and keep earlier tools, profile and retained state together.
- An external call to an account without an owner key is rejected. Declare `owner_key_offset`, write the key in `init` and keep it in every later state update in every contract that takes external calls, then rebuild, remeasure `avm-memory.json` and redeploy it; the bundled examples do so. Send value through internal messages instead of external calls.
- Rebuild contracts with this release's guest crate before deploying them with code. An `init` built with an earlier guest crate rejects the non-zero `function_count` of such a deploy: its `input.deploy()` returns `NonZeroReserved`.
- A contract above 40 KiB pays more to publish, for example 2000 SHELL instead of 1000 for a 41441-byte module. Fund deploy addresses for the new fee.
- A deploy that carries code and was signed for an earlier release does not verify under this release.
- Rebuilding a contract changes its WASM, code hash, initial memory and FUEL use. Initial memory no longer includes the arena capacity, so a contract whose arena added initial pages starts each call with fewer pages after rebuilding. Existing deployed WASM is unaffected until it is rebuilt and upgraded.
- The guest crate now uses the Rust standard library for the arena lock. Contract crates that link the standard library, as the examples do, need no change; a `#![no_std]` contract crate with its own panic handler must link the standard library to use this guest crate.
- Existing `avm-memory.json` files keep their schema and are accepted by the builder, but a stack or arena measured with an earlier guest crate can be too small after rebuilding: built with their earlier records, bundled example calls trapped with a stack overflow or had a guest allocation rejected. From SDK 0.5.1 to this release, which also changed the examples' own code, their records changed the stack by -256 to +5696 bytes and the arena by -40 to +4030 bytes. Delete the earlier record so that test builds use the bootstrap stack and arena, rerun the complete test capture and the stack and arena selection, and commit the new record before deployment.
- The guest crate remains version `0.1.1`. Contract WASM using the Core-WASM V2 instruction set remains admissible.
- The bundled profile's `memory_page_price`, `memory_class_maxima_bytes`, `signals_based_traps` and `pooling_linear_memory_keep_resident` are provisional development values: they can change before network acceptance, and a bundle with other values has a different profile identity.
- Linux x86-64-v3 and Python 3.11+ are required; see the bundle manifest for measured GLIBC dependencies. Examples are educational, and this SDK release does not establish production-network or performance acceptance.

# AVM SDK 0.5.1

- Run the local stand with the network execution FUEL limits: `max_message_execution_fuel = 1031871955` and `max_bucket_execution_fuel = 2063743910` instead of 10000000 and 100000000; see [runtime limits](runtime-limits.md#fuel-and-failure-diagnostics).
- Keep the Core-WASM V2 instruction set, admission rules, operation prices, memory payment and the other runtime limits of SDK 0.5.0.

## Compatibility

- The stand configuration identity changes. Local stand state created with SDK 0.5.0 is rejected with a configuration mismatch: create fresh local stand state for this bundle and keep earlier tools, profile and retained state together.
- A message reserve above 10 SHELL now buys up to 1031871955 FUEL instead of 10000000, and one `AccountBatch` invocation up to 2063743910 instead of 100000000. A call that ran out of FUEL at the old cap can complete and is charged for the FUEL it uses, at most its reserve.
- The guest crate remains version `0.1.1`. Contract WASM using the Core-WASM V2 instruction set remains admissible.
- The bundled profile's `memory_page_price`, `memory_class_maxima_bytes`, `signals_based_traps` and `pooling_linear_memory_keep_resident` are provisional development values: they can change before network acceptance, and a bundle with other values has a different profile identity.
- Linux x86-64-v3 and Python 3.11+ are required; see the bundle manifest for measured GLIBC dependencies. Examples are educational, and this SDK release does not establish production-network or performance acceptance.

# AVM SDK 0.5.0

- Run contracts on Wasmtime 48.0.8 LTS with Cranelift 0.135.8 and wasmparser 0.254.2, replacing Wasmtime 36.0.12, which lacks upstream security fixes.
- Build the native tools with Rust/Cargo 1.98.0; contract builds keep Rust/Cargo 1.99.1.
- Apply operation-specific FUEL prices and additional charges for requested memory bytes, table elements and memory-growth pages; see [the charging rules](fuel-and-fees.md#operation-prices-in-sdk-050).
- Keep the Core-WASM V2 instruction set, admission rules and configured runtime limits.
- Run the Revenue Hub guest ABI checks on Wasmtime 48.0.8.
- Produce byte-for-byte reproducible release bundles from identical build inputs.
- Record build paths in bundle provenance, license notices and the host commands' compiled-in source locations under fixed public roots instead of the build machine's directories; see [package contents](releases.md#package-contents-and-trust).
- Charge each paid call for the linear memory it ends with: its 64-KiB pages at the profile's `memory_page_price`, settled with compute FUEL in one rounding and outside every FUEL budget and cap; a paid reserve must also cover the initial memory before the call starts; see [memory payment](fuel-and-fees.md#memory-payment).
- Run contracts in ten pre-created memory classes selected by the declared maximum memory; a class changes neither FUEL nor the memory payment; see [memory classes](fuel-and-fees.md#memory-classes).
- Derive deployment stack, ABI arena and memory maximum from each contract's own tests, with explicit overrides, stack overflow traps and local peak/growth checks; see [contract memory](contract-memory.md).

<a id="compatibility"></a>

## Compatibility

- Rebuilding a contract now requires complete stack, arena and maximum-memory measurements in `avm-memory.json`, or explicit settings. Test the largest supported state and inputs before deployment; `--for-testing` artifacts are marked and must be rebuilt for deployment. Larger production inputs can exhaust the tested limits and stop a call.
- Use the guest SDK source supplied with this release when rebuilding: its export macros provide the resource metadata needed for the checked stack layout.

- The guest crate remains version `0.1.1`. Contract WASM using the Core-WASM V2 instruction set remains admissible.
- Paid calls also pay for memory: size each reserve for `fuel_used + pages_at_end * memory_page_price`. A call that would otherwise succeed with too small a reserve fails with status 56, returns no output and commits no effects; the whole reserve is charged. Local-free calls stay free.
- The bundled profile's `memory_page_price`, `memory_class_maxima_bytes`, `signals_based_traps` and `pooling_linear_memory_keep_resident` are provisional development values: they can change before network acceptance, and a bundle with other values has a different profile identity.
- Existing WASM can consume different FUEL with the new prices. Recheck initialization, message and batch calls against their configured budgets, including allocator and cleanup work. Calls that previously succeeded can exhaust FUEL; paid calls can burn different SHELL amounts and return different unused reserves.
- The profile records additional Wasmtime settings, so its identity, the configuration hash and prepared-cache namespaces change. Create fresh local stand state for the new bundle and keep earlier tools, profile and retained state together.
- Verify and install SDK 0.5.0 bundles with this release's scripts; earlier checkouts reject the new profile. These scripts still verify earlier published bundles.
- Linux x86-64-v3 and Python 3.11+ are required; see the bundle manifest for measured GLIBC dependencies. Examples are educational, and this SDK release does not establish production-network or performance acceptance.

# AVM SDK 0.4.0

- Use Rust/Cargo 1.99.1 for validated wide-arithmetic contract builds; native tools remain on 1.93.0.
- Enable Core-WASM V2 wide arithmetic with a matching runtime profile.
- Record wide-arithmetic compiler warnings in build provenance.
- Update Revenue Hub and Vesting Streams optimizers for wide-arithmetic WASM.
- Optimize Revenue Vault deployment size to fit the existing 65,536-byte limit.
- Update example checks and build/install instructions for matching tool bundles.

## Compatibility

- Guest builds require Rust/Cargo 1.99.1; the guest crate remains version `0.1.1`.
- Guests using the inherited instruction subset remain admissible. Rebuilding can change WASM, code hashes and FUEL use; profile/config identities and prepared-cache namespaces change. Keep tools, profile and retained data together, and create fresh local stand state for the new bundle.
- Linux x86-64-v3 and Python 3.11+ are required; see the bundle manifest for measured GLIBC dependencies. Examples are educational, and this SDK release does not establish production-network or performance acceptance.

# AVM SDK 0.3.0

## Changed

- **Currencies:** explicit ECC balances/transfers; removed ambiguous main-currency fields; enabled currency ID `0`.
- **Constructors:** expose deployment data, salt and identities directly to `init`.
- **Bindings:** generate typed dispatch and method/error IDs instead of handwritten ABI glue.
- **CLI:** inspect ABI/account state and calculate deploy addresses before funding.
- **Deploy callbacks:** support internal-deploy success, failed-init settlement and rejection notifications.
- **Diagnostics:** report constructor errors, invalid timestamps and used/available FUEL.
- **Build/install:** fix relocated dependencies, reject stale generated sources and validate executable permissions.
- **Examples:** add bounty escrow, Revenue Hub, vesting, token and factory-child workflows.
- **Revenue Hub checks:** replace Node.js with Rust/Wasmtime.

## Upgrade

- **Breaking:** encodings, ABI and profiles changed; rebuild contracts and create fresh local stand state.
- Match SDK/profile bytes; guest crate version `0.1.1` alone does not establish compatibility.
- Linux x86-64-v3 bundle; glibc ≥2.39, Python ≥3.11. Builds require Rust/Cargo 1.93.0, WASM target and rust-lld.
- Bash, `gh` and `jq` are required; offline builds need a reviewed `Cargo.lock` and cached dependencies.
- Keep 0.2.0 tools/profile/state together for replay. Examples are educational, not audited applications.
- **Getting started:** [installation and contract builds](getting-started.md), [package verification](releases.md).
- **Fees and limits:** `fuel_fee_shells` rules are unchanged; see [fees](fuel-and-fees.md) and [runtime limits](runtime-limits.md).
- **Credits:** @h2so4nackl-code — [#9](https://github.com/gosh-sh/avm-sdk/pull/9), [#10](https://github.com/gosh-sh/avm-sdk/pull/10), [#11](https://github.com/gosh-sh/avm-sdk/pull/11), [#25](https://github.com/gosh-sh/avm-sdk/pull/25).
- **Credits:** @alandocarmo — [#12](https://github.com/gosh-sh/avm-sdk/pull/12), [#26](https://github.com/gosh-sh/avm-sdk/pull/26), [callback reproducer](../examples/deploy-callback-repro).

## AVM SDK 0.2.0 / guest SDK 0.1.1

- **Guest execution:** direct guest-output encoding and faster input copying; public Rust API and wire format stayed unchanged.
- **Runtime:** pooled allocation and deadlines preserve fresh contexts and FUEL; admission and failed-batch charging were corrected.
- **Build/install:** pinned Rust/Cargo 1.93.0, rust-lld and reviewed `Cargo.lock`; complete package verification before activation.
- **Upgrades:** Contract A embeds the stand owner key at build time for [owner-authorized upgrades](getting-started.md#build-a-contract).
- **Compatibility:** CompactV1 roots/proofs, `List(Data)` EventLog commitments and profile/cache identities changed; use matching tools/profile/state and fresh local state. See [0.2 compatibility guidance](https://github.com/gosh-sh/avm-sdk/blob/0748f4f0767a26da8bc363bcb6b5585539d6970e/docs/release-notes.md#runtime-compatibility-and-reset-guidance); this is not production-reset guidance.
- **0.2-only limits:** no internal-event reads or deploy-success callbacks; ordinary callbacks and event emission/listing worked. No production throughput, deadline or consensus-readiness guarantee.

## Licenses

- Guest SDK: [MIT](../LICENSE.md). Host-tool terms and third-party notices remain in the [verified release bundles](releases.md#package-contents-and-trust).
