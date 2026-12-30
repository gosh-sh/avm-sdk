//! A contract marks one message to itself as deferred with
//! `deferred_outbound_index` (specs/avm-vm/execution-abi.md "Deferred outbound",
//! specs/avm-vm/workload-execution-models.md "BatchOutput"). The expected bytes
//! are written by hand from these layouts, not with the encoder.

#![cfg(feature = "deferred-self")]

use avm_contract_sdk::decode_batch_input;
use avm_contract_sdk::decode_message_input;
use avm_contract_sdk::encode_batch_output;
use avm_contract_sdk::encode_deferring_batch_output;
use avm_contract_sdk::encode_deferring_message_output;
use avm_contract_sdk::encode_message_output;
use avm_contract_sdk::AccountAddress;
use avm_contract_sdk::BatchOutput;
use avm_contract_sdk::CanonicalMessage;
use avm_contract_sdk::CurrencyAmount;
use avm_contract_sdk::DecodeError;
use avm_contract_sdk::DeferredMessage;
use avm_contract_sdk::EncodeError;
#[cfg(feature = "event-rings")]
use avm_contract_sdk::EventReadEntry;
#[cfg(feature = "event-rings")]
use avm_contract_sdk::InternalEventReadRequest;
use avm_contract_sdk::MaybeDeferred;
use avm_contract_sdk::MessageOutput;
use avm_contract_sdk::OutboundIntent;
use avm_contract_sdk::StateUpdate;
use avm_contract_sdk::VM_DEFERRED_MESSAGE_WAITS;

const ACCOUNT: AccountAddress = AccountAddress { dapp_id: [0x51; 32], account_id: [0x52; 32] };
const OTHER: AccountAddress = AccountAddress { dapp_id: [0x61; 32], account_id: [0x62; 32] };

/// One message of `OTHER`, method 1, fee 2, without currencies and body.
const ORDINARY_INTENT: &[&[u8]] = &[
    &[0, 0, 0, 0],                                     // input_index
    &[0x61; 32],                                       // dst_dapp_id
    &[0x62; 32],                                       // dst_account_id
    &[2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], // fuel_fee_shells
    &[0, 0],                                           // extra_count
    &[1, 0, 0, 0, 0, 0, 0, 0],                         // method_id
    &[0, 0, 0, 0],                                     // body_len
];

/// The message of `deferred()` to `ACCOUNT` behind its `input_index`.
const DEFERRED_INTENT: &[&[u8]] = &[
    &[0x51; 32],                                          // dst_dapp_id
    &[0x52; 32],                                          // dst_account_id
    &[0x2c, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], // fuel_fee_shells 300
    &[1, 0],                                              // extra_count
    &[2, 0, 0, 0],                                        // currency_id
    &[5, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],    // amount
    &[8, 7, 6, 5, 4, 3, 2, 1],                            // method_id
    &[3, 0, 0, 0],                                        // body_len
    b"abc",                                               // body
];

fn deferred() -> DeferredMessage {
    DeferredMessage {
        fuel_fee_shells: 300,
        extra: vec![CurrencyAmount { currency_id: 2, amount: 5 }],
        method_id: 0x0102_0304_0506_0708,
        body: b"abc".to_vec(),
    }
}

fn ordinary() -> OutboundIntent {
    OutboundIntent {
        input_index: 0,
        destination: OTHER,
        fuel_fee_shells: 2,
        extra: Vec::new(),
        method_id: 1,
        body: Vec::new(),
    }
}

fn message_output() -> MessageOutput {
    let mut output = MessageOutput::success(StateUpdate::FullReplace(vec![0xaa, 0xbb]));
    output.outbound_intents.push(ordinary());
    output
}

fn batch_output() -> BatchOutput {
    BatchOutput {
        state_update: StateUpdate::FullReplace(vec![0xaa, 0xbb]),
        status_codes: vec![1000, 0],
        outbound_intents: Vec::new(),
        event_intents: Vec::new(),
        #[cfg(feature = "event-rings")]
        outbound_event_reads: Vec::new(),
    }
}

/// `AvmInternalMessage` to `ACCOUNT` with the header fields that the tests need.
fn message(flags: u8, source: AccountAddress, method_id: u8) -> Vec<u8> {
    let mut bytes = vec![0; 176];
    bytes[1] = flags;
    bytes[8] = method_id;
    bytes[48..80].copy_from_slice(&source.dapp_id);
    bytes[80..112].copy_from_slice(&source.account_id);
    bytes[112..144].copy_from_slice(&ACCOUNT.dapp_id);
    bytes[144..176].copy_from_slice(&ACCOUNT.account_id);
    bytes
}

fn message_input(message: &[u8], source: AccountAddress) -> Vec<u8> {
    let length = u32::try_from(message.len()).unwrap().to_le_bytes();
    [
        b"ACMI",
        &[0; 48][..], // block_lt, block_time, block_seq_no, block_rand
        &[0; 8],      // an internal caller
        &source.dapp_id,
        &source.account_id,
        &[0; 32],
        &ACCOUNT.dapp_id,
        &ACCOUNT.account_id,
        &[0x44; 32], // selected_code_id
        &[0; 8],     // FullReplace
        &[0; 2],     // extra_count
        &[0; 4],     // state_len
        &length,
        message,
        &[0; 4], // no event results
    ]
    .concat()
}

fn batch_input(messages: [&[u8]; 2]) -> Vec<u8> {
    let first = u32::try_from(messages[0].len()).unwrap();
    let both = first + u32::try_from(messages[1].len()).unwrap();
    [
        b"ACBI",
        &[0; 48][..],
        &ACCOUNT.dapp_id,
        &ACCOUNT.account_id,
        &[0x44; 32],
        &[0; 8],
        &[0; 2],
        &[0; 4],
        &[2, 0, 0, 0],
        &[0; 4],
        &first.to_le_bytes(),
        &both.to_le_bytes(),
        messages[0],
        messages[1],
        &[0; 4],
    ]
    .concat()
}

#[test]
fn a_message_output_names_its_deferred_message_after_every_other_section() {
    let bytes = message_input(&message(0, OTHER, 1), OTHER);
    let input = decode_message_input(&bytes).unwrap();
    let output = message_output().defer_to_self(&input, deferred(), Some(0x99));
    assert_eq!(output.deferred_outbound_index(), Some(1));
    let expected = [
        &b"ACMO"[..],
        &[0, 0, 0, 0],                // status_code
        &[0b0010_0001],               // has_state_update, has_deferred_outbound
        &[0, 0, 0, 0],                // FullReplace, reserved
        &[2, 0, 0, 0, 0xaa, 0xbb],    // state
        &[0, 0, 0, 0],                // callback_result_body_len
        &[2, 0, 0, 0],                // outbound_count
        &ORDINARY_INTENT.concat(),    // index 0
        &[0, 0, 0, 0],                // input_index of index 1
        &DEFERRED_INTENT.concat(),    //
        &[1, 0, 0, 0],                // callback_count
        &[1, 0, 0, 0],                // its outbound_index
        &[0x99, 0, 0, 0, 0, 0, 0, 0], // its handler_method_id
        &[0, 0, 0, 0],                // event_count
        &[1, 0, 0, 0],                // deferred_outbound_index
    ]
    .concat();
    assert_eq!(encode_deferring_message_output(&output).unwrap(), expected);
}

#[test]
fn an_init_output_names_a_deferred_message() {
    // Flag bit 1: a deploy, whose output `init` returns.
    let bytes = message_input(&message(2, OTHER, 0), OTHER);
    let input = decode_message_input(&bytes).unwrap();
    assert!(input.message.is_deploy());
    let output = MessageOutput::success(StateUpdate::FullReplace(Vec::new())).defer_to_self(
        &input,
        deferred(),
        None,
    );
    let expected = [
        &b"ACMO"[..],
        &[0, 0, 0, 0],
        &[0b0010_0001],
        &[0; 8],       // FullReplace of no bytes
        &[0; 4],       // callback_result_body_len
        &[1, 0, 0, 0], // outbound_count
        &[0, 0, 0, 0],
        &DEFERRED_INTENT.concat(),
        &[0; 4],       // callback_count
        &[0; 4],       // event_count
        &[0, 0, 0, 0], // deferred_outbound_index
    ]
    .concat();
    assert_eq!(encode_deferring_message_output(&output).unwrap(), expected);
}

#[test]
fn a_batch_output_names_the_deferred_message_of_one_input() {
    let sent = message(0, OTHER, 1);
    let bytes = batch_input([&sent, &sent]);
    let input = decode_batch_input(&bytes).unwrap();
    let output = batch_output().defer_to_self(&input, 1, deferred());
    let expected = [
        &b"ACBO"[..],
        &[0],                                     // FullReplace
        &[0b0000_0010],                           // has_deferred_outbound
        &[0, 0],                                  // reserved
        &[2, 0, 0, 0, 0xaa, 0xbb],                // state
        &[2, 0, 0, 0, 0xe8, 3, 0, 0, 0, 0, 0, 0], // statuses 1000 and 0
        &[1, 0, 0, 0],                            // outbound_count
        &[1, 0, 0, 0],                            // input_index
        &DEFERRED_INTENT.concat(),
        &[0, 0, 0, 0], // event_count
        &[0, 0, 0, 0], // deferred_outbound_index
    ]
    .concat();
    assert_eq!(encode_deferring_batch_output(&output).unwrap(), expected);
}

#[cfg(feature = "event-rings")]
#[test]
fn the_index_precedes_the_event_reads() {
    let reads = |outbound_index| {
        let source = OTHER;
        vec![EventReadEntry {
            outbound_index,
            reads: vec![InternalEventReadRequest { source, event_class: 7 }],
        }]
    };
    let section = |index: u8| {
        [
            &[1, 0, 0, 0][..],
            &[index, 0, 0, 0],
            &[1, 0, 0, 0],
            &[0x61; 32],
            &[0x62; 32],
            &[7, 0, 0, 0, 0, 0, 0, 0],
        ]
        .concat()
    };
    let bytes = message_input(&message(0, OTHER, 1), OTHER);
    let input = decode_message_input(&bytes).unwrap();
    let mut output = message_output();
    // The reads of the deferred message itself: it becomes outbound message 1.
    output.outbound_event_reads = reads(1);
    let encoded =
        encode_deferring_message_output(&output.defer_to_self(&input, deferred(), None)).unwrap();
    assert_eq!(encoded[8], 0b0010_1001);
    let tail = [&[0; 8][..], &[1, 0, 0, 0], &section(1)].concat();
    assert_eq!(encoded[encoded.len() - tail.len()..], tail, "callbacks, events, index, reads");

    let sent = message(0, OTHER, 1);
    let bytes = batch_input([&sent, &sent]);
    let input = decode_batch_input(&bytes).unwrap();
    let mut output = batch_output();
    output.outbound_event_reads = reads(0);
    let encoded =
        encode_deferring_batch_output(&output.defer_to_self(&input, 1, deferred())).unwrap();
    assert_eq!(encoded[5], 0b0000_0011);
    let tail = [&[0; 4][..], &[0, 0, 0, 0], &section(0)].concat();
    assert_eq!(encoded[encoded.len() - tail.len()..], tail, "events, index, reads");
}

#[test]
fn an_output_without_a_deferred_message_keeps_its_bytes() {
    let plain = MaybeDeferred::from(message_output());
    assert_eq!(plain.deferred_outbound_index(), None);
    let encoded = encode_deferring_message_output(&plain).unwrap();
    assert_eq!(encoded, encode_message_output(plain.output()).unwrap());
    assert_eq!(encoded[8], 1);
    let plain = MaybeDeferred::from(batch_output());
    let encoded = encode_deferring_batch_output(&plain).unwrap();
    assert_eq!(encoded, encode_batch_output(plain.output()).unwrap());
    assert_eq!(encoded[5], 0);
}

#[test]
fn a_failed_output_carries_no_deferred_message() {
    let bytes = message_input(&message(0, OTHER, 1), OTHER);
    let input = decode_message_input(&bytes).unwrap();
    let output = MessageOutput::failure(1000).defer_to_self(&input, deferred(), None);
    assert_eq!(encode_deferring_message_output(&output), Err(EncodeError::EffectsOnFailure));
}

/// Flag bit 5 marks a deferred message: from the account to itself, never a
/// callback (specs/avm-vm/message-format.md "Deferred self-messages").
#[test]
fn a_contract_reads_its_deferred_message() {
    for (flags, is_deferred) in [(0, false), (1 << 5, true)] {
        let bytes = message_input(&message(flags, ACCOUNT, 1), ACCOUNT);
        let input = decode_message_input(&bytes).unwrap();
        let CanonicalMessage::Internal(received) = input.message else {
            panic!("an internal message");
        };
        assert_eq!(received.is_deferred(), is_deferred);
    }
    let foreign = message_input(&message(1 << 5, OTHER, 1), OTHER);
    assert_eq!(decode_message_input(&foreign), Err(DecodeError::InvalidValue));

    let callback = |flags| {
        let mut bytes = message(flags, ACCOUNT, 1);
        bytes.extend_from_slice(&[9; 32]); // cause_msg_hash
        bytes.extend_from_slice(&ACCOUNT.dapp_id);
        bytes.extend_from_slice(&ACCOUNT.account_id);
        bytes.extend_from_slice(&VM_DEFERRED_MESSAGE_WAITS.to_le_bytes());
        message_input(&bytes, ACCOUNT)
    };
    assert!(decode_message_input(&callback(1)).is_ok());
    assert_eq!(decode_message_input(&callback(1 | 1 << 5)), Err(DecodeError::InvalidValue));
}

#[test]
fn the_status_of_a_second_waiting_message_is_66() {
    assert_eq!(VM_DEFERRED_MESSAGE_WAITS, 66);
}
