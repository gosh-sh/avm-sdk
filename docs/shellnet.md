# Shellnet: Deployed Contracts

Shellnet runs the [AVM 1.2 rules](network.md#avm-versions-of-a-network) since 31 December 2026, 08:30 UTC.

Shellnet is the public AVM test network. This page lists what is deployed there now and the commands that were checked
against it. The contracts are those of [gosh-sh/dex-do-2.0](https://github.com/gosh-sh/dex-do-2.0) `v1.0.0`, built with the AVM SDK 0.7.2 release bundle that they
pin.

## Endpoints

| Purpose | URL |
|---|---|
| Account reads | `GET https://shellnet.ackinacki.org/v2/account?account_id=<id>&dapp_id=<id>` |
| GraphQL | `POST https://shellnet.ackinacki.org/graphql` |
| Message submit and status | `/v2/avm/messages` on the current block producer, `https://shellnet-N.testbk.ackinacki.org` |

### Sending messages

The network names the current block producer by host name only, as
`shellnet-N.testbk.ackinacki.org`. Those hosts are served over HTTPS, and the
producer changes from time to time. The answers that name another producer are
`WRONG_PRODUCER`, `NOT_BLOCK_PRODUCER` (also in a status answer) and
`THREAD_MISMATCH`. With `--network shellnet` the `network-*` commands know these
nodes: they begin with one of them, go on with the next one when it fails, and
resend the message to the named producer themselves. See
[several nodes](network.md#several-nodes). `network-status --network shellnet`
asks the nodes for the status of a message.

The commands below use the installed bundle:

```sh
SDK="${AVM_SDK_HOME:-$HOME/.local/share/avm-sdk}/current"
PROFILE="$SDK/profiles/wasmtime-release-profile.v1"
```

## Getting SHELL

Anyone can call the shellnet SHELL minter `51f87c509122d9596d67f96e05f84bfdeb506ffa7cd70426a2d9109be3409896`
(dapp_id = account_id), signed with any key:

```sh
M=51f87c509122d9596d67f96e05f84bfdeb506ffa7cd70426a2d9109be3409896
avm-local-stand network-call --network shellnet \
  --wasmtime-profile "$SDK/profiles/wasmtime-release-profile.v1" --key any.key \
  --address "$M:$M" --acab "$SDK/examples/wallet/shellnet-shell-minter.acab" --method shellnet.mint \
  --args-json '{"destination":"<dapp>:<account>","amount":100000000000000,"fuel_fee_shells":1000000000,"method_id":6078889363790058313}' \
  --fuel-fee-shells 1000000000
python3 -I "$SDK/examples/wallet/shellnet_read.py" account https://shellnet.ackinacki.org <dapp>:<account>
```

### NACKL, SHELL and USDC from the ECC minter

Anyone can also call the shellnet ECC minter
`f722f0ad15ae9cca1e32dd9bb34cd0b89617d3554d0813d6651c8321169ffdd7`
(dapp_id = account_id), signed with any key. Its method `shellnet.mint_ecc`
mints the currency `currency_id` (1 NACKL, 2 SHELL, 3 USDC) and sends it to
`destination`, also to an address without a contract. Its ABI is
[`examples/wallet/shellnet-ecc-minter.acab`](../examples/wallet/shellnet-ecc-minter.acab).

```sh
E=f722f0ad15ae9cca1e32dd9bb34cd0b89617d3554d0813d6651c8321169ffdd7
avm-local-stand network-call --network shellnet \
  --wasmtime-profile "$SDK/profiles/wasmtime-release-profile.v1" --key any.key \
  --address "$E:$E" --acab "$SDK/examples/wallet/shellnet-ecc-minter.acab" --method shellnet.mint_ecc \
  --args-json '{"destination":"<dapp>:<account>","amount":5000000,"fuel_fee_shells":1000000000,"method_id":6078889363790058313,"currency_id":3}' \
  --fuel-fee-shells 1000000000
```

The destination then holds `amount` of that currency, here 5000000 base units of USDC.

## Deploying a contract

Build each contract from its own directory with `avm-contract-build build --manifest-path Cargo.toml` (toolchain
1.99.1; for miner-order and mining_root set `RUSTUP_TOOLCHAIN=1.99.1`). Then:

```sh
avm-local-stand network-deploy --network shellnet --wasmtime-profile "$PROFILE" --key dev.key \
  --wasm contract.wasm --acab contract.acab --descriptor contract.descriptor --salt-hex <salt> \
  --init-json '"0x<init bytes>"' --fuel-fee-shells 1000000000 --package-owner-key pkg.key --quote-address
```

1. Fund the printed address from the SHELL minter.
2. Run the same command without `--quote-address`. New code activates about two minutes later. Once a contract's code
   is published, deploy it with `--committed` instead of `--package-owner-key`.

Notes:
- The init is a JSON string `"0x..."`; `"0x"` means empty init data.
- A key can deploy to an address once; a repeat is refused with `NonceReplay`.
- A failed constructor leaves the account without code, and the fee is charged. Run the same deploy on the SDK local
  stand to see the constructor status.
- The wallet's constructor deploys its Boosts, so its reserve and the funding of its address must also pay for that
  deploy. Its salt is the signer's public key.

## Deployed contracts (each in its own DApp, dapp_id = account_id)

| Contract | Account id |
|---|---|
| exchange-wallet-avm | 31b9dea8b530365e51284dd790bee32f380959ee16678cb44f9911534f2340d1 |
| exchange-multisig-avm | 430820d704be41765d579713a1277e363c7417fc25aaffb3117c8a35b2b6ed71 |
| mining-vote | 787170d6cc361cddd52f1c0e090c6bb5940492c1f645a66db86010894280e19a |
| code-store | 9295c8e49f7b3739292452b05e84330cec1d44f752cd819c96361aebdfa37437 |
| tee-verifier snp (synthetic test policy) | 1eba94686e6f11cd683c946fbeac5cb28ee400203d69584f6efdc16fc7e11dcd |
| tee-verifier tdx (synthetic test policy) | 90a18415b1880fde2c4a6569c3a05e9520e6a0bf2faa6d3f4986f489cee13c7e |
| tee-verifier nitro (synthetic test policy) | 4311ed2aaec4fe6f0492a79da634fbeb77b236315ef280c4a6203704bbe26bce |
| parameters | 3cf288de606066c1e1501acf6a6a84fd7eb08d805b33220735308e2056fe4128 |
| book | 8482872c3ed10142da8ff54f2517401c76ec6ed4122f612db4cd4f862a377662 |
| mining_root | 64a148b84b9e7b85afbe46c6b1f838f09234397d3fd19ce4f1b4f599cc05af69 |
| mamaboard-catalog | f7119bf095cd745103173beea49417e16c9ac63aaecee4f7fc6dbd2367af7c0d |
| miner-order | 016d90b2c7fb1892e755b4a663c15cbeca22cc45372a2e248a3848c6a9522945 |
| stream | de347d278dcecf732626ffcbf827760af579ab8a615499048eb64639b800312a |
| boosts | 4ed80cc72b39b89e83806488460fceb1d612e3967e4866292b546c6c5a6ecfa8 |
| sandbox-order | 10037a53973d8bf5b5ae66ec7ede6f3e43e64702ee48d88b591b817af83dd572 |
| sandbox-service | 3c89a026dd5bba3235bc924f9e3f4766759121120ea083182ddc887d9879fa28 |
| nackl-minter (without system mint) | 2509dfd7e78d974f750a8c18213fe29298ca85fae22d838703350cd75fd4077c |
| wallet | 6b58a1da836f6f26309491060de2abc1c26ceff15848459ead0efa6b29e8e240 |

These are publication copies: their code is in the code library, so new instances can deploy with `--committed`. The
full market (shared contracts deployed by the GOSH multisig, books, user wallets, offers and trades) is not deployed yet.

## TVM and AVM bridge

The bridge moves SHELL between the TVM and AVM sides of shellnet. Its two
endpoints are:

| Side | Address |
|---|---|
| AVM | `863252081c38419430f4b7d2121517f31371f448ff884b2d12d0338513b6a01a` (dapp_id = account_id) |
| TVM | `0:1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b` |

A transfer from AVM to TVM pays a bridge fee of 1 SHELL, 1000000000 in the units of
the amounts below. A transfer from TVM to AVM costs 1.3 SHELL, 1300000000.

### From AVM to TVM

An AVM contract sends the SHELL to the AVM endpoint's method
`bridge.send_to_tvm`, with the fee and the amount as value and the TVM
recipient in the body. With the deployed `wallet` of gosh-sh/dex-do-2.0
`v1.0.0`, its owner signs `wallet.send`, whose argument is the byte string:

| Bytes | Value |
|---|---|
| 32 | endpoint dapp_id, `8632...a01a` |
| 32 | endpoint account_id, `8632...a01a` |
| 8 | method id of `bridge.send_to_tvm`, `17508684335746645126` as little-endian u64 |
| 4 | number of value entries, `1` (u32 little-endian) |
| 4 + 16 | currency id `2` (SHELL, u32) and the amount plus the fee, for example `1000001000` (u128) |
| 16 | FUEL reserve of the message, for example `1000000000` (u128) |
| 4 + 64 | body length `64` (u32) and the body: 32 zero bytes, then the 32-byte TVM account id of the recipient in workchain 0 |

```sh
W=<dapp_id:account_id of your wallet>
avm-local-stand network-call --endpoint https://shellnet-1.testbk.ackinacki.org \
  --wasmtime-profile "$PROFILE" --key owner.key --address "$W" --acab wallet/contract.acab \
  --method wallet.send --args-json '"0x<the bytes above in hex>"' --fuel-fee-shells 1000000000
```

`wallet/contract.acab` is the ACAB of the wallet's build (see [Deploying a
contract](#deploying-a-contract)). The recipient `0:<account id>` then holds the
amount, here 1000 base units, as SHELL; an account without code keeps it.

### From TVM to AVM

Any TVM wallet that can send currencies with a message body can bridge SHELL
to AVM. It sends to the TVM endpoint `0:1b..1b` a message with:

- `value` 1000000000;
- currencies `{2: <amount plus the fee>}`, for example `{2: 1300001000}`;
- the body of the endpoint's `sendToAvm` with the AVM recipient's `dstDapp` and
  `dstAccount`. The endpoint's ABI is
  [`examples/wallet/tvm-avm-bridge.abi.json`](../examples/wallet/tvm-avm-bridge.abi.json),
  its calls are those of the deployed endpoint (code hash
  `fc68049f7f405a1d4a7b1961b52b712b5b74eec6eb63a5398b504f2105fcf70e`).

```sh
tvm-cli -j body --abi examples/wallet/tvm-avm-bridge.abi.json sendToAvm \
  '{"dstDapp":"0x<dapp_id>","dstAccount":"0x<account_id>"}'
```

The output's `Message` field is the body. The AVM recipient `<dapp_id>:<account_id>`
gets the amount less the fee, here 1000, also at an address without
a contract. Send only to an address without a contract or to a contract that
accepts the method `wallet.receive` with an empty body, as the wallet example of
this SDK does; otherwise the amount is not credited and not returned. The wallet
of dex-do-2.0 `v1.0.0` has no such method.

The shellnet giver `0000000000000000000000000000000000000000000000000000000000000000::1111111111111111111111111111111111111111111111111111111111111111`
is such a wallet: its `sendCurrencyWithBody` takes `dest` `0:1b..1b`, `value`,
`ecc`, `flag` 1 and `body`. Its ABI, with the header `time` and `expire`, is
`contracts/abi/giver/GiverV3.abi.json` in
[gosh-sh/ackinacki-kit](https://github.com/gosh-sh/ackinacki-kit).

## Limitations

- NACKL rewards need the network's designated NACKL minter, which only its owner configures. The mining reward path is
  not available yet.
