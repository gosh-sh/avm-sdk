# Known limitations of this release

This page collects what this SDK release does not do, with what you can
do instead. Each item links to the page with the details.

## Reading from a network

- **Network reads come from the Block Manager.** The `avm-local-stand`
  network commands send deploys and calls and read the status of a message
  you sent. No command reads accounts or events for you: only
  `network-deploy` with `--network` or `--bm-endpoint` reads the deployed
  account internally, to confirm the deploy. The library function
  `avm_network_client::bm_request` sends one read, such as `/v2/account` or
  GraphQL, to the first Block Manager of a list that answers it, but follows no
  pages; see [reads from several Block Managers](host-libraries.md#read-from-several-block-managers).
  From a shell read with the wallet example's `shellnet_read.py`; see
  [read accounts and events](network.md#read-accounts-and-events).
- **No node address of the main network yet.** `--network mainnet` serves reads
  only. A send ends at once with an error until a release lists the nodes; name
  a node with `--endpoint`.
- **Message status is short-lived.** Only the node that queued a message
  knows its status, for at most 10 minutes. It forgets the status earlier when
  it restarts or when its status log is full. The status is then `unknown`,
  also for a message that a block executed; see
  [network message statuses](statuses-and-errors.md#network-message-statuses).
- **`consumed` is not final.** The block that consumed a message can still be
  discarded before it is final.
- **GraphQL serves AVM events only.** The Block Manager's GraphQL service
  indexes AVM events, not AVM accounts or messages.
- **BM public endpoints are still being updated.** Send messages straight to
  the node; `--bm-endpoint` is optional. On shellnet send without it for now:
  messages with a BM token are currently queued but not executed on shellnet, a known issue under investigation.
  `--network` sends without a token unless a node requires one. See
  [Shellnet](network.md#shellnet).
- **HTTPS uses TLS 1.3 and the public web roots.** The network commands
  refuse a server that offers only TLS 1.2, a server certificate that the
  bundled Mozilla root store does not authenticate, and an IPv6 address
  literal in an `https://` URL. A plain `http://` URL must name the port, and
  an `http://` node that redirects to a producer named without a port fails:
  use the node's `https://` API; see the
  [CLI reference](cli-reference.md#network-client).

## Events

- **Network events are read through GraphQL.** No `avm-local-stand` command
  returns them; on shellnet query the Block Manager; see
  [events on a network](events.md#events-on-a-network).
- **The stand lists events as raw records.** `avm-local-stand events` prints
  every event of the stand as hex, without a filter by account or a decoder;
  see [read events on the local stand](events.md#read-events-on-the-local-stand).
- **Declared internal event reads need node support.** A network node
  executes the [reads that a contract declares](events.md#read-internal-events-in-a-contract)
  only when its runtime supports read declarations; a node without that
  support fails the declaring call with status 44.
- **Burns need runtime support.** A contract built with the guest crate's
  `contract-burn` feature burns only on a node whose runtime supports burns;
  a node without that support fails a call that burns with status 44. See
  the [ECC burner](../examples/ecc-burner/README.md#burn-api).
- **Deploy metadata is small.** A deploy's `salt`, `ui_name` and
  `deploy_meta` must fit 235 bytes together, because of the
  [`avm.account.init` event](events.md#the-deploy-event-avmaccountinit).

## Execution

- **Fixed callback budget.** A callback handler always runs on 1 SHELL of
  FUEL and memory; see [callback budget](fuel-and-fees.md#callback-budget).
- **No BN254 host functions.** Contracts that need BN254 must bring their own
  WASM implementation; see [BN254 host functions](runtime-limits.md#bn254-host-functions).
- **No sender code-version lookup.** A contract can check an internal
  sender's derived address but not which code version it runs; see
  [runtime boundaries](tooling-preview.md#runtime-boundaries).
- **No rent accessor in contracts.** The guest ABI does not expose an
  account's storage debt; use stand inspection during development; see
  [storage rent](runtime-limits.md#storage-rent).
- **Minting is for the shellnet minter.** The guest crate's `system-mint`
  feature builds a system minter, which mints only when the network
  configuration designates its address, its code and the currency. It exists
  for the shellnet minters; on other networks currency comes through the
  bridge. Any other mint fails with status 59 (`VM_MINT_NOT_ALLOWED`). The
  local stand designates a minter only with `--avm-system-minters`; without
  that option each mint there fails with status 59 as well. Fund stand
  accounts with `fund-user`.

## Local stand compared with a network

- **One-step code deploy.** The stand runs a deploy that carries code in one
  command. It does not model the compile window, the `Verify` wait or
  finality, so a network deploy completes later; see
  [contract deploy](contract-deploy.md#publish-new-code-the-three-phase-deploy).
- **Logical time.** The stand numbers transactions with its own logical-time
  counter, so the hashes of the messages a contract sends on the stand
  differ from the network's.
- **Fixed limits.** The stand CLI offers no override for its limits; see
  [runtime limits](runtime-limits.md).

## Configuration values

- **Development values.** The stand's limits and rent prices are the
  development configuration of this release, not mainnet values; see
  [runtime limits](runtime-limits.md).
- **Provisional prices and profile values.** The precompile prices and the
  bundled profile's `memory_page_price`, `memory_class_maxima_bytes`,
  `signals_based_traps` and `pooling_linear_memory_keep_resident` are
  provisional and can change; see [memory payment](fuel-and-fees.md#memory-payment)
  and [precompile prices](fuel-and-fees.md#provisional-precompile-compute-prices).
- **No production acceptance.** The examples are educational, and this
  release does not establish production-network or performance acceptance;
  see the [release notes](release-notes.md).
