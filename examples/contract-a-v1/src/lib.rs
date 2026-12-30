#![forbid(unsafe_code)]

use avm_contract_sdk::set_owner_key;
use avm_contract_sdk::AccountAddress;
use avm_contract_sdk::CallbackIntent;
use avm_contract_sdk::Caller;
use avm_contract_sdk::CanonicalMessage;
use avm_contract_sdk::CodeUpgradeIntent;
use avm_contract_sdk::Contract;
use avm_contract_sdk::CurrencyAmount;
use avm_contract_sdk::MessageInput;
use avm_contract_sdk::MessageOutput;
use avm_contract_sdk::OutboundIntent;
use avm_contract_sdk::StateUpdate;
use avm_contract_sdk::CODE_UPGRADE_METHOD_ID;
use avm_contract_sdk::OWNER_KEY_BYTES;

// Account data: 72 contract bytes, then the owner key at `owner_key_offset`.
const STATE_BYTES: usize = 72;
const DATA_BYTES: usize = STATE_BYTES + OWNER_KEY_BYTES;
const FORWARD_ARGS_BYTES: usize = 80;
const VALUE_ECC0: u128 = 37;
const EXTRA_CURRENCY_ID: u32 = 7;
const EXTRA_CURRENCY_AMOUNT: u128 = 11;
const BATCH_FUEL_FEE_SHELLS: u128 = 2;
// The FUEL reserve of a message to another DApp, 1 SHELL: under AVM 1.2 it
// buys 1,000,000 FUEL.
const CROSS_DAPP_FUEL_FEE_SHELLS: u128 = 1_000_000_000;
const OUTBOUND_BODY: [u8; 16] = [0x42; 16];
const CALLBACK_BODY: [u8; 16] = [0x99; 16];
const CODE_UPGRADE_HEADER_BYTES: usize = 72;
const MIGRATION_PAYLOAD: [u8; 24] = *b"avm-a-v2-migrate-state!!";
const MIGRATION_MARKER: [u8; 4] = *b"V1MG";
const FIXTURE_PACKAGE_OWNER_PUBKEY: [u8; 32] = [
    0x81, 0x39, 0x77, 0x0e, 0xa8, 0x7d, 0x17, 0x5f, 0x56, 0xa3, 0x54, 0x66, 0xc3, 0x4c, 0x7e, 0xcc,
    0xcb, 0x8d, 0x8a, 0x91, 0xb4, 0xee, 0x37, 0xa2, 0x5d, 0xf6, 0x0f, 0x5b, 0x8f, 0xc9, 0xb3, 0x94,
];
const PACKAGE_OWNER_PUBKEY: [u8; 32] = package_owner_pubkey();
const VERSION_MARKER: u8 = 1;
const VERSION_METHOD_ID: u64 = 0x0dc1_fee6_93a5_219c;

const fn package_owner_pubkey() -> [u8; 32] {
    let Some(value) = option_env!("AVM_EXAMPLE_PACKAGE_OWNER_PUBKEY") else {
        return FIXTURE_PACKAGE_OWNER_PUBKEY;
    };
    let bytes = value.as_bytes();
    assert!(bytes.len() == 64, "AVM_EXAMPLE_PACKAGE_OWNER_PUBKEY must be 64 lowercase hex digits");
    let mut key = [0; 32];
    let mut index = 0;
    while index < key.len() {
        key[index] = (hex_digit(bytes[index * 2]) << 4) | hex_digit(bytes[index * 2 + 1]);
        index += 1;
    }
    key
}

const fn hex_digit(byte: u8) -> u8 {
    match byte {
        b'0'..=b'9' => byte - b'0',
        b'a'..=b'f' => byte - b'a' + 10,
        _ => panic!("AVM_EXAMPLE_PACKAGE_OWNER_PUBKEY must be 64 lowercase hex digits"),
    }
}

struct ContractA;

impl Contract for ContractA {
    fn init(input: MessageInput<'_>) -> MessageOutput {
        let mut data = vec![0; DATA_BYTES];
        if let Ok(deploy) = input.deploy() {
            // The key slot is inside the data built above.
            let _ = set_owner_key(&mut data, STATE_BYTES as u32, deploy.owner_id());
        }
        MessageOutput::success(StateUpdate::FullReplace(data))
    }

    fn process_message(input: MessageInput<'_>) -> MessageOutput {
        if input.message.is_callback() {
            return process_callback(input);
        }
        if input.message.method_id() == CODE_UPGRADE_METHOD_ID {
            return process_code_upgrade(input);
        }
        if input.message.method_id() == VERSION_METHOD_ID {
            return process_version_probe(input);
        }
        let Caller::External(_) = input.caller else {
            return MessageOutput::failure(1000);
        };
        let Some(arguments) = input.message.body().get(..FORWARD_ARGS_BYTES) else {
            return MessageOutput::failure(1000);
        };
        if input.message.body().len() != FORWARD_ARGS_BYTES {
            return MessageOutput::failure(1000);
        }
        let Some(destination_dapp_id) = arguments.get(..32).and_then(|bytes| bytes.try_into().ok())
        else {
            return MessageOutput::failure(1000);
        };
        let Some(destination_account_id) =
            arguments.get(32..64).and_then(|bytes| bytes.try_into().ok())
        else {
            return MessageOutput::failure(1000);
        };
        let Some(method_id) =
            arguments.get(64..72).and_then(|bytes| bytes.try_into().ok()).map(u64::from_le_bytes)
        else {
            return MessageOutput::failure(1000);
        };
        let Some(callback_method_id) =
            arguments.get(72..80).and_then(|bytes| bytes.try_into().ok()).map(u64::from_le_bytes)
        else {
            return MessageOutput::failure(1000);
        };
        let Some(previous_count) = input
            .state
            .get(..8)
            .filter(|_| input.state.len() == DATA_BYTES)
            .and_then(|bytes| bytes.try_into().ok())
            .map(u64::from_le_bytes)
        else {
            return MessageOutput::failure(1001);
        };
        let Some(next_count) = previous_count.checked_add(1) else {
            return MessageOutput::failure(1001);
        };
        if input.state[8..STATE_BYTES].iter().any(|byte| *byte != 0) {
            return MessageOutput::failure(1001);
        }

        let destination =
            AccountAddress { dapp_id: destination_dapp_id, account_id: destination_account_id };
        let mut next_state = cleared(input.state);
        next_state[..8].copy_from_slice(&next_count.to_le_bytes());

        let mut output = MessageOutput::success(StateUpdate::FullReplace(next_state));
        output.outbound_intents = vec![OutboundIntent {
            input_index: 0,
            destination,
            // A message to another DApp is a paid route and needs a reserve,
            // as in contract-a-v2.
            // contract-batch-patch, the receiver without a callback, needs twice as much.
            fuel_fee_shells: match (
                destination.dapp_id != input.destination.dapp_id,
                callback_method_id,
            ) {
                (true, 0) => 2 * CROSS_DAPP_FUEL_FEE_SHELLS,
                (true, _) => CROSS_DAPP_FUEL_FEE_SHELLS,
                (false, 0) => BATCH_FUEL_FEE_SHELLS,
                (false, _) => 0,
            },
            extra: vec![
                CurrencyAmount { currency_id: 0, amount: VALUE_ECC0 },
                CurrencyAmount { currency_id: EXTRA_CURRENCY_ID, amount: EXTRA_CURRENCY_AMOUNT },
            ],
            method_id,
            body: Vec::from(OUTBOUND_BODY),
        }];
        if callback_method_id != 0 {
            output.callback_intents =
                vec![CallbackIntent { outbound_index: 0, handler_method_id: callback_method_id }];
        }
        output
    }
}

fn process_code_upgrade(input: MessageInput<'_>) -> MessageOutput {
    let Caller::External(package_owner) = input.caller else {
        return MessageOutput::failure(1004);
    };
    if package_owner != PACKAGE_OWNER_PUBKEY
        || input.state.len() != DATA_BYTES
        || input.message.body().len() != CODE_UPGRADE_HEADER_BYTES + MIGRATION_PAYLOAD.len()
        || input.message.body().get(..4) != Some(b"ACUG")
        || input.message.body().get(68..72)
            != Some((MIGRATION_PAYLOAD.len() as u32).to_le_bytes().as_slice())
        || input.message.body().get(CODE_UPGRADE_HEADER_BYTES..)
            != Some(MIGRATION_PAYLOAD.as_slice())
    {
        return MessageOutput::failure(1004);
    }
    let Some(target_selected_code_id) =
        input.message.body().get(4..36).and_then(|bytes| bytes.try_into().ok())
    else {
        return MessageOutput::failure(1004);
    };
    let Some(expected_code_hash) =
        input.message.body().get(36..68).and_then(|bytes| bytes.try_into().ok())
    else {
        return MessageOutput::failure(1004);
    };
    if target_selected_code_id == input.selected_code_id
        || target_selected_code_id == [0; 32]
        || expected_code_hash == [0; 32]
    {
        return MessageOutput::failure(1004);
    }

    let mut migrated_state = input.state.to_vec();
    migrated_state[16..20].copy_from_slice(&MIGRATION_MARKER);
    migrated_state[20..24].copy_from_slice(&(MIGRATION_PAYLOAD.len() as u32).to_le_bytes());
    migrated_state[24..48].copy_from_slice(&MIGRATION_PAYLOAD);
    for (state_byte, payload_byte) in migrated_state[48..72].iter_mut().zip(MIGRATION_PAYLOAD) {
        *state_byte ^= payload_byte;
    }

    let mut output = MessageOutput::success(StateUpdate::FullReplace(migrated_state));
    output.code_upgrade_intent =
        Some(CodeUpgradeIntent { target_selected_code_id, expected_code_hash });
    output
}

fn process_version_probe(input: MessageInput<'_>) -> MessageOutput {
    let Caller::External(_) = input.caller else {
        return MessageOutput::failure(1003);
    };
    if !input.message.body().is_empty() || input.state.len() != DATA_BYTES {
        return MessageOutput::failure(1003);
    }
    let mut next_state = input.state.to_vec();
    next_state[16] = VERSION_MARKER;
    MessageOutput::success(StateUpdate::FullReplace(next_state))
}

fn process_callback(input: MessageInput<'_>) -> MessageOutput {
    let (Caller::Internal(_), CanonicalMessage::Internal(message)) = (input.caller, input.message)
    else {
        return MessageOutput::failure(1002);
    };
    let Some(callback) = message.callback else {
        return MessageOutput::failure(1002);
    };
    let Some(previous_forward_count) = input
        .state
        .get(..8)
        .filter(|_| input.state.len() == DATA_BYTES)
        .and_then(|bytes| bytes.try_into().ok())
        .map(u64::from_le_bytes)
    else {
        return MessageOutput::failure(1001);
    };
    let Some(previous_callback_count) =
        input.state.get(8..16).and_then(|bytes| bytes.try_into().ok()).map(u64::from_le_bytes)
    else {
        return MessageOutput::failure(1001);
    };
    if previous_forward_count != 1
        || previous_callback_count != 0
        || input.state[16..STATE_BYTES].iter().any(|byte| *byte != 0)
        || message.has_callback_request()
        || callback.status_code != 0
        || callback.cause_address != input.destination
        || message.body != CALLBACK_BODY
        || input.internal_event_results != 0_u32.to_le_bytes()
    {
        return MessageOutput::failure(1002);
    }

    let mut next_state = cleared(input.state);
    next_state[..8].copy_from_slice(&previous_forward_count.to_le_bytes());
    next_state[8..16].copy_from_slice(&1_u64.to_le_bytes());
    next_state[16..20].copy_from_slice(&callback.status_code.to_le_bytes());
    next_state[20..24].copy_from_slice(&(CALLBACK_BODY.len() as u32).to_le_bytes());
    next_state[24..40].copy_from_slice(&CALLBACK_BODY);
    next_state[40..72].copy_from_slice(&callback.cause_msg_hash);
    MessageOutput::success(StateUpdate::FullReplace(next_state))
}

/// Zeroed contract bytes followed by the owner key kept from `state`.
fn cleared(state: &[u8]) -> Vec<u8> {
    let mut next = state.to_vec();
    next[..STATE_BYTES].fill(0);
    next
}

avm_contract_sdk::export_message_contract!(ContractA);
