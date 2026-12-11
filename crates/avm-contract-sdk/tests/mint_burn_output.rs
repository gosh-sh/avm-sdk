#![cfg(all(feature = "system-mint", feature = "contract-burn"))]

use avm_contract_sdk::{
    encode_burn_output, encode_message_output, encode_mint_burn_output, encode_mint_output,
    CurrencyAmount, EncodeError, MessageOutput, StateUpdate,
};

const MINTS: [CurrencyAmount; 2] = [
    CurrencyAmount { currency_id: 1, amount: 3 },
    CurrencyAmount { currency_id: 7, amount: u128::MAX },
];
const BURNS: [CurrencyAmount; 1] = [CurrencyAmount { currency_id: 7, amount: 2 }];

fn output() -> MessageOutput {
    MessageOutput::success(StateUpdate::FullReplace(vec![7]))
}

#[test]
fn absent_intents_keep_ordinary_mint_and_burn_bytes() {
    let output = output();
    assert_eq!(encode_mint_burn_output(&output, &[], &[]), encode_message_output(&output));
    assert_eq!(encode_mint_burn_output(&output, &MINTS, &[]), encode_mint_output(&output, &MINTS));
    assert_eq!(encode_mint_burn_output(&output, &[], &BURNS), encode_burn_output(&output, &BURNS));
}

#[test]
fn mint_section_precedes_burn_section() {
    let output = output();
    let mut expected = encode_message_output(&output).unwrap();
    assert_eq!(expected[8], 0b00001);
    expected[8] = 0b10101;
    expected.extend_from_slice(&2_u16.to_le_bytes());
    expected.extend_from_slice(&1_u32.to_le_bytes());
    expected.extend_from_slice(&3_u128.to_le_bytes());
    expected.extend_from_slice(&7_u32.to_le_bytes());
    expected.extend_from_slice(&u128::MAX.to_le_bytes());
    expected.extend_from_slice(&1_u16.to_le_bytes());
    expected.extend_from_slice(&7_u32.to_le_bytes());
    expected.extend_from_slice(&2_u128.to_le_bytes());
    assert_eq!(encode_mint_burn_output(&output, &MINTS, &BURNS).unwrap(), expected);
}

#[cfg(feature = "event-rings")]
#[test]
fn both_intents_precede_outbound_event_reads() {
    use avm_contract_sdk::{
        AccountAddress, EventReadEntry, InternalEventReadRequest, OutboundIntent,
    };

    let mut output = output();
    let address = AccountAddress { dapp_id: [3; 32], account_id: [4; 32] };
    output.outbound_intents.push(OutboundIntent {
        input_index: 0,
        destination: address,
        fuel_fee_shells: 1,
        extra: Vec::new(),
        method_id: 5,
        body: Vec::new(),
    });
    let mut expected = encode_mint_burn_output(&output, &MINTS, &BURNS).unwrap();
    output.outbound_event_reads.push(EventReadEntry {
        outbound_index: 0,
        reads: vec![InternalEventReadRequest { source: address, event_class: 6 }],
    });
    let ordinary_with_reads = encode_message_output(&output).unwrap();
    expected[8] = 0b11101;
    // Entry count, outbound index, read count, reserved bytes and one read.
    expected.extend_from_slice(&ordinary_with_reads[ordinary_with_reads.len() - 84..]);
    assert_eq!(encode_mint_burn_output(&output, &MINTS, &BURNS).unwrap(), expected);
    assert_eq!(encode_mint_burn_output(&output, &MINTS, &[]), encode_mint_output(&output, &MINTS));
    assert_eq!(encode_mint_burn_output(&output, &[], &BURNS), encode_burn_output(&output, &BURNS));
}

#[test]
fn failure_outputs_carry_neither_intent() {
    let failure = MessageOutput::failure(1000);
    assert_eq!(encode_mint_burn_output(&failure, &[], &[]), encode_message_output(&failure));
    for (mints, burns) in [(&MINTS[..], &[][..]), (&[], &BURNS[..]), (&MINTS[..], &BURNS[..])] {
        assert_eq!(
            encode_mint_burn_output(&failure, mints, burns),
            Err(EncodeError::EffectsOnFailure)
        );
    }
}

#[test]
fn each_intent_requires_positive_amounts_and_strictly_ascending_ids() {
    let output = output();
    let zero = [CurrencyAmount { currency_id: 1, amount: 0 }];
    let duplicate = [MINTS[0]; 2];
    let reversed = [MINTS[1], MINTS[0]];
    for invalid in [&zero[..], &duplicate[..], &reversed[..]] {
        assert_eq!(
            encode_mint_burn_output(&output, invalid, &BURNS),
            Err(EncodeError::InvalidExtraCurrencies)
        );
        assert_eq!(
            encode_mint_burn_output(&output, &MINTS, invalid),
            Err(EncodeError::InvalidExtraCurrencies)
        );
    }
}
