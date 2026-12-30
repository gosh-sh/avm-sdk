//! Plain, wrapping and checked integer steps on the values of a message.
//!
//! `arithmetic.compute` takes `step` (u8), `bits` (u8: 64 or 128), `left` and
//! `right` (u128 LE) and stores the result. `arithmetic.fanout` takes a
//! destination (`dapp_id`, `account_id`) and a list of such steps, and sends
//! each of them to the destination as one `arithmetic.compute` message.
//! The account data is the owner key, the number of completed steps (u64 LE)
//! and the last result (u128 LE).
#![forbid(unsafe_code)]

use avm_contract_sdk::{
    set_owner_key, AccountAddress, BatchContract, BatchInput, BatchOutput, CanonicalMessage,
    Contract, MessageInput, MessageOutput, OutboundIntent, StateUpdate, OWNER_KEY_BYTES,
};

/// The first eight bytes of the BLAKE3 hash of the method name, little endian.
const COMPUTE_METHOD_ID: u64 = 0x30af_dd1e_f266_ac52;
const FANOUT_METHOD_ID: u64 = 0x8515_7902_8cf2_733c;
const STEP_BYTES: usize = 34;
const STATE_BYTES: usize = OWNER_KEY_BYTES + 24;
const STEP_FEE_SHELLS: u128 = 1_000;
const INVALID_INPUT: u32 = 1000;
const NO_RESULT: u32 = 1100;

struct Arithmetic;

fn number(bytes: &[u8]) -> Result<u128, u32> {
    bytes.try_into().map(u128::from_le_bytes).map_err(|_| INVALID_INPUT)
}

macro_rules! steps {
    ($name:ident, $integer:ty, $library:path) => {
        fn $name(step: u8, left: $integer, right: $integer) -> Result<$integer, u32> {
            Ok(match step {
                0 => left + right,
                1 => left - right,
                2 => left * right,
                3 => left.wrapping_add(right),
                4 => left.checked_add(right).ok_or(NO_RESULT)?,
                5 => $library(left, right),
                _ => return Err(INVALID_INPUT),
            })
        }
    };
}

steps!(steps_64, u64, arithmetic_library::add_64);
steps!(steps_128, u128, arithmetic_library::add_128);

fn compute(step: &[u8]) -> Result<u128, u32> {
    if step.len() != STEP_BYTES {
        return Err(INVALID_INPUT);
    }
    let (left, right) = (number(&step[2..18])?, number(&step[18..])?);
    match step[1] {
        64 => {
            let narrow = |value| u64::try_from(value).map_err(|_| INVALID_INPUT);
            steps_64(step[0], narrow(left)?, narrow(right)?).map(u128::from)
        }
        128 => steps_128(step[0], left, right),
        _ => Err(INVALID_INPUT),
    }
}

/// The value of an ABI `bytes` argument: a u32 LE length, then the bytes.
fn argument(body: &[u8]) -> Option<&[u8]> {
    let (length, value) = body.split_first_chunk()?;
    (u32::from_le_bytes(*length) as usize == value.len()).then_some(value)
}

fn fanout(input_index: u32, body: &[u8]) -> Result<Vec<OutboundIntent>, u32> {
    let (destination, steps) = body.split_first_chunk::<64>().ok_or(INVALID_INPUT)?;
    let mut address = AccountAddress { dapp_id: [0; 32], account_id: [0; 32] };
    address.dapp_id.copy_from_slice(&destination[..32]);
    address.account_id.copy_from_slice(&destination[32..]);
    let (steps, []) = steps.as_chunks::<STEP_BYTES>() else {
        return Err(INVALID_INPUT);
    };
    Ok(steps
        .iter()
        .map(|step| OutboundIntent {
            input_index,
            destination: address,
            fuel_fee_shells: STEP_FEE_SHELLS,
            extra: Vec::new(),
            method_id: COMPUTE_METHOD_ID,
            body: [&(STEP_BYTES as u32).to_le_bytes(), step.as_slice()].concat(),
        })
        .collect())
}

/// Runs one message on the account data. The data changes only on success.
fn run(
    state: &mut [u8],
    input_index: u32,
    message: CanonicalMessage<'_>,
) -> Result<Vec<OutboundIntent>, u32> {
    if state.len() != STATE_BYTES {
        return Err(INVALID_INPUT);
    }
    let body = argument(message.body()).ok_or(INVALID_INPUT)?;
    match message.method_id() {
        COMPUTE_METHOD_ID => {
            let result = compute(body)?;
            let (completed, last) = state[OWNER_KEY_BYTES..].split_at_mut(8);
            let mut count = [0; 8];
            count.copy_from_slice(completed);
            completed.copy_from_slice(&(u64::from_le_bytes(count) + 1).to_le_bytes());
            last.copy_from_slice(&result.to_le_bytes());
            Ok(Vec::new())
        }
        FANOUT_METHOD_ID => fanout(input_index, body),
        _ => Err(INVALID_INPUT),
    }
}

impl Contract for Arithmetic {
    fn init(input: MessageInput<'_>) -> MessageOutput {
        let mut state = vec![0; STATE_BYTES];
        let Ok(deploy) = input.deploy() else {
            return MessageOutput::failure(INVALID_INPUT);
        };
        if set_owner_key(&mut state, 0, deploy.owner_id()).is_err() {
            return MessageOutput::failure(INVALID_INPUT);
        }
        MessageOutput::success(StateUpdate::FullReplace(state))
    }

    fn process_message(input: MessageInput<'_>) -> MessageOutput {
        let mut state = input.state.to_vec();
        match run(&mut state, 0, input.message) {
            Ok(intents) => {
                let mut output = MessageOutput::success(StateUpdate::FullReplace(state));
                output.outbound_intents = intents;
                output
            }
            Err(status) => MessageOutput::failure(status),
        }
    }
}

impl BatchContract for Arithmetic {
    fn process_batch(input: BatchInput<'_>) -> BatchOutput {
        let mut state = input.state.to_vec();
        let mut status_codes = Vec::new();
        let mut outbound_intents = Vec::new();
        for (index, message) in input.messages().enumerate() {
            let outcome = message
                .map_err(|_| INVALID_INPUT)
                .and_then(|message| run(&mut state, index as u32, message));
            status_codes.push(match outcome {
                Ok(intents) => {
                    outbound_intents.extend(intents);
                    0
                }
                Err(status) => status,
            });
        }
        BatchOutput {
            state_update: StateUpdate::FullReplace(state),
            status_codes,
            outbound_intents,
            event_intents: Vec::new(),
        }
    }
}

avm_contract_sdk::export_batch_contract!(Arithmetic, arena_bytes = 262_144);
