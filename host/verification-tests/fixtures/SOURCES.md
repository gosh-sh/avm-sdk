# Sources of the real-block fixtures

## `shellnet/`

Raw responses of the public shellnet Block Manager GraphQL, `POST https://shellnet.ackinacki.org/graphql`,
each fetched once on 2026-12-17T00:28:37Z by a plain read without key or account.

- `events.json` (SHA-256 `acbcb8ea59f2637642f1c0cbd661661b2239d5001924522e4ca9b06ae44a8caf`):

  ```graphql
  { blockchain { avm_events(last: 5) { edges { node { chain_order block_id tx_hash lt time seq kind event_class event_name src_dapp_id src_account topics fields { name type value } } } } } }
  ```

- `block-<block_id>.json`, the blocks of the `avm.account.init` event of block `93f80669...` and the
  `wallet.callback` event of block `8fad59f6...`:

  ```graphql
  { blockchain { block(hash: "<block_id>") { block_id seq_no thread_id data block_merkle_tree_leaves } } }
  ```

  SHA-256 `c4a0e9e351e808164f28f133a88fab039e5c7bf354f48ec4b2f6f199e4257d87` (`93f80669...`) and
  `8bbf066346ddb2c8945ae94624df7d9ce7b92618dbcaf50db8cfb12c54417131` (`8fad59f6...`).

- `system-minters.txt`: the shellnet SHELL and NACKL minters of [network.md](../../../docs/network.md#shellnet),
  one per line as `dapp_id:account_id selected_code_id currency_id`.

## `next-node-stand/`

Three stored blocks of a multi-host stand run of the next AVM node version, acki-nacki
`e8a008ac79de7fe0502f1ffa1afd08cb5beda0c7`, whose AVM block, message and event codecs are those of
acki-nacki `49c57ffd18`. Each file is the node's stored block, named by its block id; `blocks.txt` lists
them. These load blocks carry consumed messages and no events.

- `wasmtime-release-profile.v1`: the Wasmtime profile of that node (`specs/avm-vm/wasmtime-release-profile.v1`
  at that commit).
- `system-minters.txt`: the system minters of the stand network as its nodes reported them at start.

| SHA-256 | Bytes | File |
|---|---:|---|
| `4488ccb4f1e01f40b7aea689c9bba4901c042bfacac4b6f268b5aca6619ce3d9` | 25290 | `8f82adc6cf285a26dccd4426e4dc9d1fd812d41533afffb048789273e9eed451` |
| `077731c8af2b30f44e6e2e5910833eec949fca02f53a244c5866ebef58934c93` | 34005 | `ce266644d12838166923004a25ac63cb3cd3c5664fafb1fdd9978b56ffd08503` |
| `5b78b28083b570dd029a7777c6151992502654b494c078accb194fa772543f6a` | 37903 | `4cd74932958bd88d7dd5b9cd95c979f072d3860e5df61bf3677882fa9c7f1675` |
| `5be4092d45b32dcfffa84f6c076a0c7399d02b2a255a54099994a3bc995052d6` | 6922 | `wasmtime-release-profile.v1` |
