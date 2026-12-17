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
`refused` when the node refused the message, `failed` for an error after it was
queued, and `not_final` when it is still queued after its expiry. An `Err`
means a transport error: the outcome of the message is then unknown. See
[statuses and errors](statuses-and-errors.md).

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
[`profiles/wasmtime-release-profile.v1`](../profiles/wasmtime-release-profile.v1).

The crates do not check block signatures; check the block's attestation with
your BLS library against the network's Block Keeper set.

The tests in [`host/verification-tests`](../host/verification-tests) run
these steps on real shellnet blocks and on blocks of the next node version,
and refuse a changed byte.
