#![forbid(unsafe_code)]

//! Burns currency that the contract holds. The SDK feature `contract-burn`
//! provides `BurnContract`: its `process_burn_message` returns the output and
//! the amounts to burn from the contract's own balance, and
//! `export_burn_contract!` exports it as `process_message`.
//!
//! The state is the external-call owner's key (32 bytes), then the balance
//! that the last burn left as the contract saw it: one 20-byte entry
//! (currency id u32, amount u128, little endian) for each currency in
//! `MessageInput.extra`, the burned amount subtracted. `burner.burn` takes ABI
//! `bytes` of such entries, ids strictly ascending and amounts non-zero; an
//! empty list burns nothing and only records the balance.
//!
//! The host debits each burn from that balance. A burn above it, a currency
//! the account does not hold included, fails the call with status 56
//! (`VM_INSUFFICIENT_BALANCE`): nothing is burned and the state stays.

use avm_contract_sdk::BurnContract;
use avm_contract_sdk::Caller;
use avm_contract_sdk::Contract;
use avm_contract_sdk::CurrencyAmount;
use avm_contract_sdk::MessageInput;
use avm_contract_sdk::MessageOutput;
use avm_contract_sdk::StateUpdate;
use avm_contract_sdk::OWNER_KEY_BYTES;

mod generated {
    include!(env!("AVM_CONTRACT_BINDINGS"));
}

/// Currency id u32 and amount u128, little endian.
const ENTRY_BYTES: usize = 20;

struct EccBurner;

impl Contract for EccBurner {
    /// Writes the deploy's `owner_id` as the owner key.
    fn init(input: MessageInput<'_>) -> MessageOutput {
        let Ok(deploy) = input.deploy() else {
            return MessageOutput::failure(generated::errors::INVALID_INPUT);
        };
        MessageOutput::success(StateUpdate::FullReplace(deploy.owner_id().to_vec()))
    }

    /// The exported `process_message` is `process_burn_message`; this one
    /// exists for the `Contract` supertrait only.
    fn process_message(input: MessageInput<'_>) -> MessageOutput {
        Self::process_burn_message(input).0
    }
}

impl BurnContract for EccBurner {
    fn process_burn_message(input: MessageInput<'_>) -> (MessageOutput, Vec<CurrencyAmount>) {
        burn(input).unwrap_or_else(|status_code| (MessageOutput::failure(status_code), Vec::new()))
    }
}

fn burn(input: MessageInput<'_>) -> Result<(MessageOutput, Vec<CurrencyAmount>), u32> {
    if input.message.method_id() != generated::methods::BURNER_BURN {
        return Err(generated::errors::UNKNOWN_METHOD);
    }
    // Only the owner's signed external call burns; another contract cannot.
    let Caller::External(_) = input.caller else {
        return Err(generated::errors::EXTERNAL_CALLER_REQUIRED);
    };
    let owner = input.state.get(..OWNER_KEY_BYTES).ok_or(generated::errors::INVALID_STATE)?;
    let burns = bytes_argument(input.message.body())
        .and_then(burn_amounts)
        .ok_or(generated::errors::INVALID_INPUT)?;
    let mut state = owner.to_vec();
    for held in input.extra {
        let burned = burns
            .iter()
            .find(|burn| burn.currency_id == held.currency_id)
            .map_or(0, |burn| burn.amount);
        state.extend_from_slice(&held.currency_id.to_le_bytes());
        // A burn above the balance fails the call, and this state with it.
        state.extend_from_slice(&held.amount.saturating_sub(burned).to_le_bytes());
    }
    Ok((MessageOutput::success(StateUpdate::FullReplace(state)), burns))
}

fn burn_amounts(args: &[u8]) -> Option<Vec<CurrencyAmount>> {
    let (entries, rest) = args.as_chunks::<ENTRY_BYTES>();
    if !rest.is_empty() {
        return None;
    }
    let mut burns: Vec<CurrencyAmount> = Vec::with_capacity(entries.len());
    for entry in entries {
        let currency_id = u32::from_le_bytes(entry[..4].try_into().ok()?);
        let amount = u128::from_le_bytes(entry[4..].try_into().ok()?);
        if amount == 0 || burns.last().is_some_and(|last| last.currency_id >= currency_id) {
            return None;
        }
        burns.push(CurrencyAmount { currency_id, amount });
    }
    Some(burns)
}

fn bytes_argument(body: &[u8]) -> Option<&[u8]> {
    let length = u32::from_le_bytes(body.get(..4)?.try_into().ok()?) as usize;
    body.get(4..).filter(|bytes| bytes.len() == length)
}

avm_contract_sdk::export_burn_contract!(EccBurner);
