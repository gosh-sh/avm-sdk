#![forbid(unsafe_code)]

use avm_contract_sdk::{
    Contract, CurrencyAmount, MessageInput, MessageOutput, MintContract, StateUpdate,
};

struct LegacyMint;

impl Contract for LegacyMint {
    fn init(input: MessageInput<'_>) -> MessageOutput {
        let deploy = input.deploy().expect("deploy input");
        MessageOutput::success(StateUpdate::FullReplace(deploy.owner_id().to_vec()))
    }

    fn process_message(input: MessageInput<'_>) -> MessageOutput {
        MessageOutput::success(StateUpdate::FullReplace(input.state.to_vec()))
    }
}

impl MintContract for LegacyMint {
    fn process_mint_message(input: MessageInput<'_>) -> (MessageOutput, Vec<CurrencyAmount>) {
        (Self::process_message(input), vec![CurrencyAmount { currency_id: 7, amount: 25 }])
    }
}

avm_contract_sdk::export_mint_contract!(LegacyMint);
