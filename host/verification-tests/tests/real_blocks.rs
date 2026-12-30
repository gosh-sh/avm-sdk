//! The host crates on real AVM blocks: blocks of the public shellnet, read
//! through its Block Manager GraphQL, and blocks of a stand run of the next
//! node version (`fixtures/SOURCES.md`). Each block part is checked against
//! its commitment, parsed under the network's config, and its events and
//! messages are decoded; a changed byte is refused.

use std::path::PathBuf;

use avm_block::AvmBlockCommitment;
use avm_config::ConfigSnapshot;
use avm_config::SystemMinter;
use base64::Engine;
use serde_json::Value;

const AVM_BLOCK_PART_MARKER: &[u8] = b"AVMP";
const HASH_LEN: usize = 32;
const MULTI_DAPP_SENTINEL: u64 = u64::MAX;
const EMPTY_BLOCK_SENTINEL: u64 = u64::MAX - 1;

fn fixture(name: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures").join(name);
    std::fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

fn json(name: &str) -> Value {
    serde_json::from_slice(&fixture(name)).expect("fixture JSON")
}

fn h32(text: &str) -> [u8; 32] {
    assert_eq!(text.len(), 64, "{text}");
    let mut out = [0; 32];
    for (index, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[2 * index..2 * index + 2], 16).expect("hex");
    }
    out
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The network config: the network's Wasmtime profile and system minters
/// (`dapp_id:account_id selected_code_id currency_id` per line).
fn network(profile: &str, minters: &str) -> ConfigSnapshot {
    let minters = String::from_utf8(fixture(minters)).expect("minters text");
    let mut config = avm_config::network_execution_config(avm_canonical::hash_domain(
        avm_canonical::HashDomain::WasmtimeProfile,
        &fixture(profile),
    ));
    config.system.system_minters = minters
        .lines()
        .map(|line| {
            let fields: Vec<&str> = line.split(' ').collect();
            let (dapp_id, account_id) = fields[0].split_once(':').expect("address");
            SystemMinter {
                address: (h32(dapp_id), h32(account_id)),
                selected_code_id: h32(fields[1]),
                currency_id: fields[2].parse().expect("currency id"),
            }
        })
        .collect();
    let schema = avm_config::fixtures::active_event_schema_profile();
    avm_config::snapshot(config, schema.clone(), schema.schema_hash).expect("network config")
}

fn take<'a>(rest: &mut &'a [u8], len: usize) -> &'a [u8] {
    assert!(rest.len() >= len, "truncated block image");
    let (head, tail) = rest.split_at(len);
    *rest = tail;
    head
}

fn take_u64_be(rest: &mut &[u8]) -> u64 {
    u64::from_be_bytes(take(rest, 8).try_into().unwrap())
}

fn take_u64_le(rest: &mut &[u8]) -> u64 {
    u64::from_le_bytes(take(rest, 8).try_into().unwrap())
}

/// The AVM block part of a block image and the commitment the image carries
/// with it: `common section | block section | tx count | durable state diff |
/// "AVMP" | commitment | part length | part | block hash`.
fn avm_part(image: &[u8]) -> (AvmBlockCommitment, &[u8]) {
    let mut rest = image;
    let len = take_u64_be(&mut rest) as usize;
    take(&mut rest, len);
    match take_u64_be(&mut rest) {
        EMPTY_BLOCK_SENTINEL => {
            let len = take_u64_be(&mut rest) as usize;
            take(&mut rest, len);
        }
        MULTI_DAPP_SENTINEL => {
            let count = u32::from_be_bytes(take(&mut rest, 4).try_into().unwrap());
            for _ in 0..count {
                take(&mut rest, 32);
                let len = take_u64_be(&mut rest) as usize;
                take(&mut rest, len);
            }
        }
        len => {
            take(&mut rest, len as usize);
        }
    }
    take(&mut rest, 8);
    let len = take_u64_be(&mut rest) as usize;
    take(&mut rest, len);
    assert_eq!(take(&mut rest, 4), AVM_BLOCK_PART_MARKER, "the block has no AVM part");
    let commitment = AvmBlockCommitment(take(&mut rest, 32).try_into().unwrap());
    let len = take_u64_be(&mut rest) as usize;
    let part = take(&mut rest, len);
    assert_eq!(rest.len(), HASH_LEN, "trailing bytes after the AVM part");
    (commitment, part)
}

/// The image in a GraphQL `Block.data`: base64 of the serialized block bytes,
/// zstd-compressed or raw.
fn graphql_image(data: &str) -> Vec<u8> {
    let served = base64::engine::general_purpose::STANDARD.decode(data).expect("base64");
    let mut encoded = Vec::new();
    let decoded = ruzstd::decoding::StreamingDecoder::new(served.as_slice())
        .ok()
        .and_then(|mut decoder| std::io::Read::read_to_end(&mut decoder, &mut encoded).ok());
    let encoded = if decoded.is_some() { encoded } else { served };
    let mut rest = encoded.as_slice();
    let len = take_u64_le(&mut rest) as usize;
    assert_eq!(rest.len(), len, "block bytes length");
    rest.to_vec()
}

/// The image in a node's stored block file: the signed envelope with the
/// aggregated signature, the signer occurrences and the block bytes.
fn stored_image(file: &[u8]) -> Vec<u8> {
    let mut rest = file;
    let len = take_u64_le(&mut rest) as usize;
    take(&mut rest, len);
    let count = take_u64_le(&mut rest) as usize;
    take(&mut rest, count * 4);
    let len = take_u64_le(&mut rest) as usize;
    assert_eq!(rest.len(), len, "block bytes length");
    rest.to_vec()
}

/// What a verified block part holds.
struct Verified {
    events: Vec<avm_event_capnp_codec::DecodedCapnpEvent>,
    message_hashes: Vec<[u8; 32]>,
}

/// Checks the part against `commitment`, parses it under `network` and
/// decodes every event record and every consumed or same-block message.
fn verify(part: &[u8], commitment: AvmBlockCommitment, network: &ConfigSnapshot) -> Verified {
    avm_block::verify_avm_block_commitment(part, commitment).expect("commitment");
    let parsed = avm_block::parse_avm_block_part(part, network).expect("block part");
    let segment = &parsed.apply_segment;
    let events = segment
        .event_records()
        .expect("parsed event records")
        .iter()
        .map(|record| {
            avm_event_capnp_codec::decode_capnp_event(
                record,
                &network.event_schema_profile,
                &network.config,
            )
            .expect("event")
        })
        .collect();
    let queue = segment.message_queue_delta();
    let consumed = queue.consumed_ranges.iter().flat_map(|range| {
        range.payload.records.iter().map(|record| {
            let at = record.byte_offset as usize;
            &range.payload.message_bytes_blob[at..at + record.byte_len as usize]
        })
    });
    let local = &queue.same_block_local_messages;
    let local = local.records.iter().map(|record| {
        let at = record.byte_offset as usize;
        &local.message_bytes_blob[at..at + record.byte_len as usize]
    });
    let message_hashes = consumed
        .chain(local)
        .map(|bytes| {
            let view =
                avm_message_codec::parse_message_view(bytes, &network.config).expect("message");
            avm_message_codec::message_hash(&view)
        })
        .collect();
    Verified { events, message_hashes }
}

/// A changed byte in the part's header breaks its commitment; a changed byte
/// in its last section fails parsing.
fn assert_tampering_refused(part: &[u8], commitment: AvmBlockCommitment, network: &ConfigSnapshot) {
    let mut header = part.to_vec();
    header[100] ^= 1;
    assert!(avm_block::verify_avm_block_commitment(&header, commitment).is_err());
    let mut body = part.to_vec();
    let last = body.len() - 1;
    body[last] ^= 1;
    assert!(avm_block::parse_avm_block_part(&body, network).is_err());
}

#[test]
fn shellnet_blocks_match_their_leaves_commitments_and_events() {
    let rows = json("shellnet/events.json");
    let rows = rows["data"]["blockchain"]["avm_events"]["edges"].as_array().expect("events");
    let mut checked = 0;
    for name in [
        "shellnet/block-93f806699ba4f81f123142272e5b5dd004a616b740afc95b0db82d3797aa45a2.json",
        "shellnet/block-8fad59f607992a187f4829e64417717a0378e40336032d6640c7ed90c3092887.json",
    ] {
        let block = json(name);
        let block = &block["data"]["blockchain"]["block"];
        let block_id = h32(block["block_id"].as_str().unwrap());
        let leaves: Vec<[u8; 32]> = block["block_merkle_tree_leaves"]
            .as_array()
            .unwrap()
            .iter()
            .map(|leaf| h32(leaf.as_str().unwrap()))
            .collect();
        assert_eq!(leaves.len(), 16);
        assert_eq!(proof_data::merkle::merkle_root(&leaves), block_id, "leaves of {name}");
        let image = graphql_image(block["data"].as_str().unwrap());
        let (carried, part) = avm_part(&image);
        // The block's commitment leaf binds the AVM part to the block id.
        let commitment = AvmBlockCommitment(leaves[9]);
        assert_eq!(carried, commitment);
        // The network config of the current shellnet node is not built from
        // public inputs here: the part's own config hash stands in for it, so
        // this checks the wire format, the events and the messages.
        let mut network =
            network("../../../profiles/wasmtime-release-profile.v1", "shellnet/system-minters.txt");
        network.config_hash = part[8..40].try_into().unwrap();
        let verified = verify(part, commitment, &network);
        for row in rows.iter().map(|edge| &edge["node"]) {
            if row["block_id"].as_str() != Some(&hex(&block_id)) {
                continue;
            }
            let found = verified.events.iter().any(|decoded| {
                decoded.event.event_name == row["event_name"].as_str().unwrap()
                    && hex(&decoded.src.account_id) == row["src_account"].as_str().unwrap()
                    && hex(&decoded.src.dapp_id) == row["src_dapp_id"].as_str().unwrap()
                    && hex(&decoded.event.tx_hash) == row["tx_hash"].as_str().unwrap()
                    && decoded.event.lt.to_string() == row["lt"].as_str().unwrap()
            });
            assert!(found, "the event row of {name} is not in its block part");
            let tx_hash = h32(row["tx_hash"].as_str().unwrap());
            assert!(verified.message_hashes.contains(&tx_hash), "the event's message of {name}");
            checked += 1;
        }
        assert_tampering_refused(part, commitment, &network);
    }
    assert_eq!(checked, 2);
}

#[test]
fn next_node_stand_blocks_verify_under_the_stand_network_config() {
    let network = network(
        "next-node-stand/wasmtime-release-profile.v1",
        "next-node-stand/system-minters.txt",
    );
    let blocks = String::from_utf8(fixture("next-node-stand/blocks.txt")).unwrap();
    let mut messages = 0;
    for block_id in blocks.lines() {
        let image = stored_image(&fixture(&format!("next-node-stand/{block_id}")));
        let (commitment, part) = avm_part(&image);
        let verified = verify(part, commitment, &network);
        messages += verified.message_hashes.len();
        assert_tampering_refused(part, commitment, &network);
    }
    // These load blocks carry messages; the sampled blocks carry no events.
    assert!(messages > 0);
}

#[test]
fn a_block_part_is_refused_under_another_network_config() {
    let blocks = String::from_utf8(fixture("next-node-stand/blocks.txt")).unwrap();
    let block_id = blocks.lines().next().unwrap();
    let image = stored_image(&fixture(&format!("next-node-stand/{block_id}")));
    let (_, part) = avm_part(&image);
    let other = network(
        "../../../profiles/wasmtime-release-profile.v1",
        "next-node-stand/system-minters.txt",
    );
    assert!(avm_block::parse_avm_block_part(part, &other).is_err());
}

#[test]
fn the_block_header_requires_the_network_owner_multisig() {
    let mut config = avm_config::network_execution_config([0; 32]);
    config.economics.set_fee_unit(avm_config::whole_shells(1));
    let schema = avm_config::fixtures::active_event_schema_profile();
    let without = avm_config::snapshot(config.clone(), schema.clone(), schema.schema_hash).unwrap();
    config.system.owner_multisig = Some(([1; 32], [2; 32]));
    let with = avm_config::snapshot(config, schema.clone(), schema.schema_hash).unwrap();
    // Frozen from the node for the same profile, fees and owner address.
    let node_hash = h32("2918158401f2b2f344ac115b0162f9b5b181f38481f0ea634b4f103e15b01bfc");
    assert_eq!(with.config_hash, node_hash);

    let blocks = String::from_utf8(fixture("next-node-stand/blocks.txt")).unwrap();
    let block_id = blocks.lines().next().unwrap();
    let image = stored_image(&fixture(&format!("next-node-stand/{block_id}")));
    let (_, part) = avm_part(&image);
    // Reuse the sections and change only the header's configuration hash.
    let mut bytes = part.to_vec();
    bytes[8..40].copy_from_slice(&node_hash);
    let parsed = avm_block::parse_avm_block_part(&bytes, &with).unwrap();
    assert_eq!(parsed.header.config_hash, node_hash);
    assert!(matches!(
        avm_block::parse_avm_block_part(&bytes, &without),
        Err(avm_block::AvmBlockError::InvalidHeader)
    ));
}
