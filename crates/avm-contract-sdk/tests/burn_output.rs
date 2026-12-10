//! The SDK encodes the burn intent of a contract in `MessageOutput` as the
//! host reads it (SDK examples/ecc-burner/README.md): flag bit 4, after
//! the mint intent and before `OutboundEventReads`. Run with the SDK feature
//! `contract-burn`.
#![cfg(feature = "contract-burn")]

use avm_contract_sdk::encode_burn_output;
use avm_contract_sdk::encode_message_output;
#[cfg(feature = "event-rings")]
use avm_contract_sdk::AccountAddress;
use avm_contract_sdk::CurrencyAmount;
use avm_contract_sdk::EncodeError;
#[cfg(feature = "event-rings")]
use avm_contract_sdk::EventReadEntry;
#[cfg(feature = "event-rings")]
use avm_contract_sdk::InternalEventReadRequest;
use avm_contract_sdk::MessageOutput;
#[cfg(feature = "event-rings")]
use avm_contract_sdk::OutboundIntent;
use avm_contract_sdk::StateUpdate;

fn output() -> MessageOutput {
    MessageOutput::success(StateUpdate::FullReplace(vec![7]))
}

fn burn(currency_id: u32, amount: u128) -> CurrencyAmount {
    CurrencyAmount { currency_id, amount }
}

#[test]
fn burn_output_is_the_ordinary_output_with_the_flag_and_trailing_burns() {
    let plain = encode_message_output(&output()).unwrap();
    assert_eq!(encode_burn_output(&output(), &[]).unwrap(), plain);
    let mut expected = plain;
    expected[8] |= 1 << 4;
    expected.extend_from_slice(&3_u16.to_le_bytes());
    for (currency_id, amount) in [(0_u32, 1_u128), (2, 5), (9, u128::MAX)] {
        expected.extend_from_slice(&currency_id.to_le_bytes());
        expected.extend_from_slice(&amount.to_le_bytes());
    }
    assert_eq!(
        encode_burn_output(&output(), &[burn(0, 1), burn(2, 5), burn(9, u128::MAX)]).unwrap(),
        expected
    );
}

#[test]
fn burn_output_rejects_a_malformed_intent_and_a_failure() {
    for burns in [vec![burn(2, 0)], vec![burn(9, 1), burn(2, 1)], vec![burn(2, 1), burn(2, 1)]] {
        assert_eq!(encode_burn_output(&output(), &burns), Err(EncodeError::InvalidExtraCurrencies));
    }
    assert_eq!(
        encode_burn_output(&MessageOutput::failure(1000), &[burn(2, 1)]),
        Err(EncodeError::EffectsOnFailure)
    );
}

/// `MessageOutput` puts the burn intent before the trailing
/// `OutboundEventReads`.
#[cfg(feature = "event-rings")]
#[test]
fn burn_intent_precedes_the_outbound_event_reads() {
    let address = AccountAddress { dapp_id: [3; 32], account_id: [4; 32] };
    let mut reading = output();
    reading.outbound_intents.push(OutboundIntent {
        input_index: 0,
        destination: address,
        fuel_fee_shells: 1,
        extra: Vec::new(),
        method_id: 5,
        body: Vec::new(),
    });
    reading.outbound_event_reads = vec![EventReadEntry {
        outbound_index: 0,
        reads: vec![InternalEventReadRequest { source: address, event_class: 6 }],
    }];
    let plain = encode_message_output(&reading).unwrap();
    // event_read_entry_count, outbound_index, read_count, _reserved, one read.
    let (ordinary, reads) = plain.split_at(plain.len() - (4 + 4 + 4 + 72));
    let mut expected = ordinary.to_vec();
    expected[8] |= 1 << 4;
    expected.extend_from_slice(&1_u16.to_le_bytes());
    expected.extend_from_slice(&2_u32.to_le_bytes());
    expected.extend_from_slice(&5_u128.to_le_bytes());
    expected.extend_from_slice(reads);
    assert_eq!(encode_burn_output(&reading, &[burn(2, 5)]).unwrap(), expected);
}
