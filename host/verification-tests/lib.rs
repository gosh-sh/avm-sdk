//! Tests of the host crates on real AVM blocks; see `tests/`.

#[test]
fn network_fees_follow_the_unit_of_the_block() {
    let mut config = avm_config::network_execution_config([0; 32]);
    avm_config::validate_config(&config).unwrap();
    let unit = 1_000_000_000;
    config.economics.callback_fuel_fee_shells = unit;
    assert!(avm_config::validate_config(&config).is_err());
    config.economics.cross_dapp_message_fee_shells = unit;
    config.economics.code_library_publication_fee_shells = 1_000 * unit;
    config.economics.ui_name_reservation_fee_shells = 10 * unit;
    config.economics.account_init_fee_shells = 10 * unit;
    config.economics.max_batch_min_fuel_fee_shells = 1_000 * unit;
    avm_config::validate_config(&config).unwrap();
}
