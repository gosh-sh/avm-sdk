#![forbid(unsafe_code)]

use avm_contract_sdk::{
    Contract, CurrencyAmount, MessageInput, MessageOutput, MintBurnContract, StateUpdate,
};

struct Fixture;

impl Contract for Fixture {
    fn init(input: MessageInput<'_>) -> MessageOutput {
        let deploy = input.deploy().expect("deploy input");
        MessageOutput::success(StateUpdate::FullReplace(deploy.owner_id().to_vec()))
    }

    fn process_message(_: MessageInput<'_>) -> MessageOutput {
        panic!("the unified export must call process_mint_burn_message")
    }
}

impl MintBurnContract for Fixture {
    fn process_mint_burn_message(
        input: MessageInput<'_>,
    ) -> (MessageOutput, Vec<CurrencyAmount>, Vec<CurrencyAmount>) {
        let action = u32::from_le_bytes(input.message.body().try_into().expect("u32 action"));
        let mut state = input.state[..32].to_vec();
        state.push(action as u8);
        let output = if action & 4 == 0 {
            MessageOutput::success(StateUpdate::FullReplace(state))
        } else {
            MessageOutput::failure(1900)
        };
        let mints = if action & 1 == 0 {
            vec![]
        } else {
            vec![CurrencyAmount { currency_id: 7, amount: 25 }]
        };
        let burns = if action & 2 == 0 {
            vec![]
        } else {
            let amount = if action == 10 { 100 } else { 5 };
            vec![CurrencyAmount { currency_id: 7, amount }]
        };
        (output, mints, burns)
    }
}

avm_contract_sdk::export_mint_burn_contract!(Fixture);
