# ECC Burner

This contract burns currency that it holds, as a TVM contract burns ECC with
`gosh.burnecc`. Its state is the external-call owner's key (32 bytes), then the
balance that its last burn left: one 20-byte entry (currency id `u32`, amount
`u128`, little endian) for each currency it holds.

`burner.burn` takes ABI `bytes` of such entries: the currencies and amounts to
burn, ids strictly ascending and amounts non-zero. Only the owner's signed
external call burns; an internal caller gets status 1902. An empty list burns
nothing and only records the balance. Malformed arguments return 1900,
malformed state 1901 and an unsupported method 1903; a failed call burns
nothing.

## Burn API

Enable the guest crate feature `contract-burn`:

```toml
[dependencies]
avm-contract-sdk = { path = "../../crates/avm-contract-sdk", features = ["contract-burn"] }
```

Implement `BurnContract` and export it with `export_burn_contract!`. Its
`process_burn_message` returns the output and the amounts to burn; the export
runs it as `process_message`:

```rust
impl BurnContract for EccBurner {
    fn process_burn_message(input: MessageInput<'_>) -> (MessageOutput, Vec<CurrencyAmount>) {
        let output = MessageOutput::success(StateUpdate::FullReplace(input.state.to_vec()));
        (output, vec![CurrencyAmount { currency_id: 1, amount: 100 }])
    }
}

avm_contract_sdk::export_burn_contract!(EccBurner);
```

`encode_burn_output(&output, &burns)` returns the same output bytes, for
example for native tests.

The rules of a burn:

- Every currency id can be burned, SHELL (2) and id 0 included.
- Ids are strictly ascending and amounts are non-zero. A failed output
  (`MessageOutput::failure`) burns nothing. The SDK refuses other burns and
  returns no output (status 43).
- A burn has at most `max_extra_currencies_per_message` entries; more fail
  the call with status 44 (`VM_ABI_OUTPUT_MALFORMED`).
- `init` never burns: only `process_message` returns a burn.
- The host debits each burn from the balance that `MessageInput.extra` gives
  the contract, before it debits any outbound value or fee. That balance
  already has the pre-execution fees and FUEL reserve debited and the value of
  the message credited.
- A burn above that balance, a currency that the account does not hold
  included, fails the call with status 56 (`VM_INSUFFICIENT_BALANCE`). The
  call then burns nothing and keeps the state, like any failed call.
- A burn that empties a currency keeps the currency in the balance with
  amount 0.
- Burned currency leaves the total supply. It is not a fee and goes to no
  account.

## Mint and burn from one contract

Enable the `mint-burn` guest feature in the contract's manifest.

```toml
[dependencies]
avm-contract-sdk = { path = "../../crates/avm-contract-sdk", features = ["mint-burn"] }
```

Implement `MintBurnContract::process_mint_burn_message` and return
`(MessageOutput, mints, burns)`, where both lists are
`Vec<CurrencyAmount>`. Use an empty list for either intent you want to omit.
Each non-empty list uses strictly ascending currency IDs and positive amounts.

```rust
avm_contract_sdk::export_mint_burn_contract!(MyContract);
```

Use this macro once. Its `process_message` calls the unified method, and its
`init` calls `Contract::init`. Only a successful message can mint or burn.
`encode_mint_burn_output(&output, &mints, &burns)` encodes the same bytes
for native tests.

The network must designate the executing account, code and currency for every
mint. The runtime credits the mint before debiting the burn and then deducts
outbound value and fees. The local stand has no designated minter, so a call
that carries a mint fails with status 59 and neither intent takes effect.

## Build and check

Build with the matching SDK builder and Rust/Cargo 1.99.1:

```bash
avm-contract-build build --manifest-path examples/ecc-burner/Cargo.toml
```

`scripts/check.py` builds the contract and deploys it on a fresh local stand
funded with SHELL, ECC 1 and ECC 7. It then checks these calls:

- a burn of all three currencies;
- a burn above the balance and a burn of a currency the account does not
  hold (status 56, nothing burned);
- a burn above the currency count limit (status 44);
- an invalid argument (status 1900, nothing burned);
- the burn of a whole balance;
- replay.

```bash
python3 examples/ecc-burner/scripts/check.py --builder "$(command -v avm-contract-build)" \
  --stand "$(command -v avm-local-stand)" --profile /path/to/wasmtime-release-profile.v1 \
  --out /path/to/new-check-directory
```

`--avm-version 1.2` runs the check under the AVM 1.2 fees; the default is 1.1.

The manifest supplies explicit resources for the bounded example corpus.
