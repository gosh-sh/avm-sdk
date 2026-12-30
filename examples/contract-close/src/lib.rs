#![forbid(unsafe_code)]

use avm_contract_sdk::AccountAddress;
use avm_contract_sdk::CanonicalMessage;
use avm_contract_sdk::Contract;
use avm_contract_sdk::MessageInput;
use avm_contract_sdk::MessageOutput;
use avm_contract_sdk::SelfDestructContract;
use avm_contract_sdk::SelfDestructOutput;
use avm_contract_sdk::StateUpdate;

struct Vault;

impl Contract for Vault {
    fn init(input: MessageInput<'_>) -> MessageOutput {
        let Ok(deploy) = input.deploy() else {
            return MessageOutput::failure(1000);
        };
        MessageOutput::success(StateUpdate::FullReplace(deploy.owner_id().to_vec()))
    }

    fn process_message(_: MessageInput<'_>) -> MessageOutput {
        MessageOutput::failure(1001)
    }
}

impl SelfDestructContract for Vault {
    fn process_self_destruct_message(input: MessageInput<'_>) -> SelfDestructOutput {
        // Only the owner can sign the external method declared in the ABI.
        let CanonicalMessage::External(message) = input.message else {
            return Self::process_message(input).into();
        };
        if message.method_id != 0xd1de_9f86_a0e8_1fab || message.body.len() != 64 {
            return Self::process_message(input).into();
        }
        let mut beneficiary = AccountAddress { dapp_id: [0; 32], account_id: [0; 32] };
        beneficiary.dapp_id.copy_from_slice(&message.body[..32]);
        beneficiary.account_id.copy_from_slice(&message.body[32..]);
        if beneficiary == input.destination {
            return MessageOutput::failure(1003).into();
        }
        SelfDestructOutput::SelfDestruct { beneficiary }
    }
}

avm_contract_sdk::export_self_destruct_contract!(Vault, arena_bytes = 65_536);
