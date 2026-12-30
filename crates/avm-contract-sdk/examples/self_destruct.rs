use avm_contract_sdk::{
    export_self_destruct_contract, Caller, Contract, MessageInput, MessageOutput,
    SelfDestructContract, SelfDestructOutput, StateUpdate,
};

struct Vault;

impl Contract for Vault {
    fn init(input: MessageInput<'_>) -> MessageOutput {
        let Caller::Internal(owner) = input.caller else {
            return MessageOutput::failure(1000);
        };
        let mut state = owner.dapp_id.to_vec();
        state.extend_from_slice(&owner.account_id);
        MessageOutput::success(StateUpdate::FullReplace(state))
    }

    fn process_message(_: MessageInput<'_>) -> MessageOutput {
        MessageOutput::failure(1001)
    }
}

impl SelfDestructContract for Vault {
    fn process_self_destruct_message(input: MessageInput<'_>) -> SelfDestructOutput {
        if let Caller::Internal(owner) = input.caller {
            if input.message.method_id() == 1
                && !input.message.is_callback()
                && input.state.len() == 64
                && input.state[..32] == owner.dapp_id
                && input.state[32..] == owner.account_id
            {
                return SelfDestructOutput::SelfDestruct { beneficiary: owner };
            }
        }
        Self::process_message(input).into()
    }
}

export_self_destruct_contract!(Vault, arena_bytes = 65536);
