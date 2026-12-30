# Host Libraries

Off-chain programs, such as services that send messages for their users or
check what a block holds, use the host crates in [`host/`](../host). They are
ordinary Rust libraries for the host, not contract crates:

| Crate | What it does |
|---|---|
| `avm-network-client` | Sends a signed external message to a node and reads its ingress status |
| `avm-block` | Checks an AVM block part against its block commitment and parses it |
| `proof-data` | The block Merkle tree: the block id from the block's leaves |
| `avm-event-capnp-codec`, `avm-event-binary-codec` | Decode the events a block part carries |
| `avm-message-codec` | Parses a message and computes its hash |
| `avm-config` | The network's AVM config, which a block part is parsed under |
| `avm-canonical`, `avm-types` | Canonical hashes and the account address type |

The crates build with stable Rust 1.98.0 (`host/rust-toolchain.toml`), also as
static `x86_64-unknown-linux-musl` and `aarch64-unknown-linux-musl` builds, and
download nothing when they build. They come from the AVM runtime source this
release names; [`host/PROVENANCE.md`](../host/PROVENANCE.md) lists every file
with its SHA-256. They are under the
[Acki Nacki Node License](../host/LICENSE.md), not the SDK's MIT license.

Depend on them from this repository at the release's commit:

```toml
[dependencies]
avm-network-client = { git = "https://github.com/gosh-sh/avm-sdk", rev = "<sdk-commit>" }
avm-block = { git = "https://github.com/gosh-sh/avm-sdk", rev = "<sdk-commit>" }
```

## Send a message and read its status

`avm_network_client::submit_external` posts the message bytes and their hash to
`/v2/avm/messages` of a node and follows the message until it is no longer
`queued`; `message_status` reads its status again later. The message is built
and signed by the caller, for example as `avm-local-stand network-call` builds
it. A Block Manager attribution token from `bm_token` travels with the message
when given. These functions speak plain HTTP over a direct TCP connection.

The address is one node or [several nodes](network.md#several-nodes),
separated by commas. `network_endpoints("shellnet")` returns two such lists:
the nodes of the network for sends and its Block Managers for reads. They are
`https://` addresses, so use them with a connector, as below. An origin without
a port, as in these lists, is port 443. A submission to this whole list of nodes
without a token gets one from the Block Managers of the network, over the same
connector, when a node requires it.

`submit_external_through` and `message_status_through` take a connector
instead, for an application that reaches the node over its own byte stream,
for example a relay with its own TLS. They behave as
[caller-supplied host connections](network.md#caller-supplied-host-connections)
describe: the connector opens each origin by the deadline it receives, the
application authenticates the server and applies the I/O deadline to both
directions through `Connection::set_io_timeout`.

Every function returns the outcome as JSON with `message_hash`, `status`,
`error`, `http_status` and `url`; a submission also reports `posts` and
`polls`. `status` is the node's ingress status (`queued`, `consumed`, ...),
`refused` when the node refused the message, `failed` for an error that the
node named after it was queued, `not_final` when it is still queued after its
expiry, and `unknown` when no node named an outcome. A submission keeps asking
after a `404`, another HTTP error or a lost connection of a status read, until
10 seconds after `expire_at`; `message_status` asks once.

`unknown` comes with an `advice` text. The message can have executed, so do
not treat it as a failure:

```rust
let outcome = avm_network_client::submit_external(node, None, None, &message, hash, expire_at)?;
match outcome["status"].as_str() {
    Some("consumed") => {}
    // Compare the destination account before you build another message.
    Some("unknown") => return Err(format!("check the account: {}", outcome["advice"])),
    _ => return Err(format!("not executed or not final: {outcome}")),
}
```

An `Err` of a submission that starts with `POST` is a transport error of the
message itself. When the connection was open, the node can have taken the
message: the text then says that the outcome is not known, and the same rules
hold. See [when the status is `unknown`](statuses-and-errors.md#when-the-status-is-unknown).
With several nodes this case is not an `Err`: the next node gets the message,
and an outcome that stays open is `unknown`.

## Read from several Block Managers

`bm_request` sends one read to the first Block Manager of a list that answers
it, and returns the answer with the address of that Block Manager:

```rust
let (_, managers) = avm_network_client::network_endpoints("shellnet")?;
let query = br#"{"query":"{ blockchain { avm_events(first: 50) { pageInfo { endCursor hasNextPage } gaps { after_chain_order before_chain_order } edges { cursor } } } }"}"#;
let (answer, manager) =
    avm_network_client::bm_request(Some(&mut connect), managers, "POST", "/graphql", Some(query))?;
```

- Each Block Manager of a network, and each of several, must first answer `GET /v2/readiness` with
  `200`. It answers `503` when its last block is too old; when none is ready, the
  error names each one with its answer. Readiness alone does not
  count: the next one is also asked when the read itself gets no answer, `429`
  or `5xx`. Any other status is an answer.
- Each call asks a Block Manager at most once and remembers nothing. The next
  call begins at the first address again, so a Block Manager that is down costs
  one failed attempt in each call.
- The cursor of an event is its `chain_order`, which is the same at every Block
  Manager. Go on with it wherever the next answer comes from. An empty page can
  mean that this Block Manager is behind: ask again with the same cursor.
- Do not move the cursor over an entry of `gaps`. Read that range
  (`after_chain_order`, `before_chain_order`) from another Block Manager, or
  again later. Read the last part once more to catch an event that was written
  late, and drop what you have by `chain_order`.

## Verify a block and its events

A block's id is the Merkle root of its 16 leaves
(`proof_data::merkle::merkle_root`), and leaf 9 is the commitment of the
block's AVM part. `avm_block::verify_avm_block_commitment` checks the part
against that commitment, and `avm_block::parse_avm_block_part` parses and
checks the part under the network's config. The parsed part gives the event
records (`apply_segment.event_records()`), which
`avm_event_capnp_codec::decode_capnp_event` decodes, and the consumed messages
(`apply_segment.message_queue_delta()`), which
`avm_message_codec::parse_message_view` and `message_hash` read. A part refused
by any of these checks is not the block's part.

Build the network's config with `avm_config::network_execution_config` from the
hash of its Wasmtime profile (`avm_canonical::hash_domain` with
`HashDomain::WasmtimeProfile`), set its system minters, and take a
`ConfigSnapshot` with `avm_config::snapshot` and
`avm_config::fixtures::active_event_schema_profile()`. A block part carries
the hash of the config it was produced under and parses only under that exact
config. The Wasmtime profile is that of the network's node version, so a node
update with a new profile needs the new profile file. This SDK's profile is
[`profiles/wasmtime-release-profile.v1`](../profiles/wasmtime-release-profile.v1),
the profile for AVM 1.2. For historical blocks use the profile of the node
that produced them. Before taking the snapshot, set the network's DNS ids
when it has a DNS root. Choose the block's rules on the config returned by
`network_execution_config`:

| Rules | `config.legacy_balance_rules` | Fee settings |
|---|---|---|
| 1.0 | `true` | Keep the default fees. |
| 1.1 | `false` | Keep the default fees. |
| 1.2 | `false` | Call `config.economics.set_fee_unit(avm_config::whole_shells(1))`. |

The fees enter the config hash. The balance flag does not.

The crates do not check block signatures; check the block's attestation with
your BLS library against the network's Block Keeper set.

The tests in [`host/verification-tests`](../host/verification-tests) run
these steps on real shellnet blocks and on blocks of the next node version,
and refuse a changed byte.
