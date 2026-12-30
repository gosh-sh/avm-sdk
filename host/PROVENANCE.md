# Provenance of the host crates

The files below are copied from <https://github.com/gosh-sh/acki-nacki> at commit
`1d4ac12ed828a5f72aa3f57cb9a597501b6b6c91`, under their upstream
paths, except for `node/libs/avm-config/src/lib.rs`, which follows the runtime
at `e0782a3518563b3c6e91cc7a3d4301542f6e6db2`, and
`node/libs/avm-message-codec/src/lib.rs`, which follows the runtime at
`40a32a70863613c0a8c382e93f1f39dfa53d3a89`:

- the manifests and the non-test sources of `avm-block`, `avm-event-capnp-codec`, `avm-event-binary-codec`,
  `avm-message-codec`, `avm-config`, `avm-canonical`, `avm-types`, `avm-account-codec` and `proof-data`, and
  of the crates they depend on (`avm-code-registry`, `avm-event-ring`, `avm-external-ingress`,
  `avm-state-index`);
- `specs/avm-vm/event-log.capnp`, which `avm-event-capnp-codec` includes;
- `LICENSE.md`, the license of these files, and `clippy.toml`, the lint settings the sources expect.

Test sources (`tests/`, `src/**/tests/`, `tests.rs`, `*_tests.rs`) are left out; they build only in the
crates' own tests upstream.

`crates/avm-network-client` is cut from `node/libs/avm-test-harness/src/network_client.rs` at the same
commit: the connection, submission, status and Block Manager token functions and the HTTP exchange they
use, with their transport tests. The message builders, the command-line client and the deploy confirmation
of the local stand are not part of it. The list of networks, the use of several addresses and
`src/several_addresses_tests.rs` follow the same file at `740804f32509f5e992ac64dcf1a9abf52f362a07`.

Changes from upstream:

- every manifest drops its `[dev-dependencies]`, which name upstream test crates;
- `node/libs/avm-account-codec/Cargo.toml` requires `yoke` `"0.8.3"` instead of `"=0.8.3"`, so that
  applications that need a later compatible `yoke` can link it;
- `crates/avm-network-client` opens HTTPS only through a caller's connector, and leaves out the option of
  the command-line client to return as soon as the message is queued;
- comments that cite internal decision records or issue numbers drop those citations; the code is
  unchanged;
- `Cargo.toml` here is the workspace root with the inherited values of the upstream root `Cargo.toml`.

| File | Upstream bytes | Upstream SHA-256 |
|---|---:|---|
| `node/libs/avm-account-codec/Cargo.toml` | 542 | `2faf45cd4e5a22b32c66080879f531e6d51c949e12dd3d1deee303c12f81f482` |
| `node/libs/avm-block/Cargo.toml` | 865 | `efe7a05a88539ee246c382bdbe2e92c3f6182dd4d657d54ccdc35ff4dbf3060b` |
| `node/libs/avm-block/src/lib.rs` | 119357 | `1dd3778aed7cd5c2de2ed5158c1a9c411477d1c2cc5fdea02ee4b9292a616c06` |
| `node/libs/avm-block/src/wire.rs` | 147434 | `e54ba561296105f6648f565ad7ccf2a07f24f466ab5ee424eb2410f515793038` |
| `node/libs/avm-canonical/Cargo.toml` | 248 | `669a07197cf8082f7f66079d57bd933f3905b5064e86cd88afee400664c67462` |
| `node/libs/avm-code-registry/Cargo.toml` | 397 | `0dc6d61361ccca41a031eb507e125f6b80bbcd5abd9bf5b909ca2f6c31fea775` |
| `node/libs/avm-code-registry/src/lib.rs` | 131483 | `dbdf30b4a16625d7e71c7517cf1906874c817ba1e1cbb43ff1163697cdb3cfee` |
| `node/libs/avm-config/Cargo.toml` | 390 | `1776b29ca6987f3cda49542cc2e7230d9e41b272adeee9d75c4aa0e64068f09b` |
| `node/libs/avm-config/src/lib.rs` | 45940 | `7695bccee0c75b2860c5d2101698e4e4315eb0cf295fa185b954d7117e040735` |
| `node/libs/avm-event-binary-codec/Cargo.toml` | 342 | `67beaae601cefccc70d503ec991cc59433d38becc01e49b89a40832fb1dc675d` |
| `node/libs/avm-event-capnp-codec/Cargo.toml` | 479 | `754e80b5424c7bd43594daa4b6012de4d045c8a2e28db4c5a163b3addb01c5e0` |
| `node/libs/avm-event-capnp-codec/src/lib.rs` | 70078 | `32d0980e8f7c00f3cf693a77aad5f47f9a08edca828ee5667cb63a9bcb3e7587` |
| `node/libs/avm-event-ring/Cargo.toml` | 613 | `fbd6c75db324de0ef3f43553fdcc752e07336874967aec92c47af772f00145c8` |
| `node/libs/avm-event-ring/src/lib.rs` | 43232 | `14d3c8b093c738a408b98ce11230616620ebbeb2b0429d91473523248b873ace` |
| `node/libs/avm-event-ring/src/state.rs` | 25955 | `a9056c962b54a21105b2c0602cde56f3e76c17894dfd2b519a1a642bf856de85` |
| `node/libs/avm-external-ingress/Cargo.toml` | 662 | `b8152e9c7dfe6100b139c0fc3766fdd9a50b15448f6dad6a2f8795f8f16c4b3c` |
| `node/libs/avm-external-ingress/src/lib.rs` | 36925 | `ee2885542236b49d7a0abe12b950e96d9384f51484dee05ee89d117aaa072406` |
| `node/libs/avm-message-codec/Cargo.toml` | 431 | `568b746eb067ecbf37f7902bbf7f5de3741f4922ca3c29d85a5165c9a0a37d4e` |
| `node/libs/avm-message-codec/src/lib.rs` | 65835 | `a761c4328ee3291d3d068e0a13eebae2cf1e9c86b2f8c2abdce4461ae7c4ceba` |
| `node/libs/avm-state-index/src/lib.rs` | 212667 | `17b7f59aad3433b651167f0a024a1b5a1f5ea138c1c4d4e54feabe6bc38ba632` |
| `node/libs/avm-types/src/lib.rs` | 5714 | `2e52dbbca37f0af866cdb1bd628523cafe5691a3420e8db6024456cc10129151` |

| SHA-256 | Bytes | Path |
|---|---:|---|
| `c4d9116e95ad476595fc6030af958fc774a157d63d061657470859c2fb46a022` | 5839 | `LICENSE.md` |
| `05892c171a7a75f16ff49330c90ec42a67eeaf6574ba213a194d17b5c5ce88a5` | 1817 | `clippy.toml` |
| `a420ccdd12f713bc408209cc9913e9bc47fb85f98144b1158fe1ed93f4bc34db` | 357 | `node/libs/avm-account-codec/Cargo.toml` |
| `7ef43204abbef12cd179a0335970398f19b7facd1530a19521b65d409f3ebf7d` | 45587 | `node/libs/avm-account-codec/src/lib.rs` |
| `44687e5c31a07a7951f8cce7d81a1d71f5839f8c6e3f8a4b2da322a943a14ec5` | 738 | `node/libs/avm-block/Cargo.toml` |
| `510e80dc59dbc661467a3fc04cb29c238b768bb836ab42721680982aece247a0` | 22187 | `node/libs/avm-block/src/chunk_ranges.rs` |
| `6132da149046999430ed76bc69ea89a030e7740cd35c0a345a93496d03fe9b6e` | 119174 | `node/libs/avm-block/src/lib.rs` |
| `7b160a08a1f0e292cb98c2a137f7ca75b95d43eeef63dd791d2ac0e5d93c3677` | 10241 | `node/libs/avm-block/src/snapshot_cut.rs` |
| `4ed9a01e622a411c762699ffa72872572a52c1fd88323fc71abe13ce92d7dbec` | 9192 | `node/libs/avm-block/src/verified_outbounds.rs` |
| `630a10b706d9a058e42f75dd7568e3ffb1dbd956996b2824a048553c0037d25a` | 147385 | `node/libs/avm-block/src/wire.rs` |
| `a6c11aea994ad2b30a619e6c39d34ae72f668a192ba82fe23c7ccee3f7b1c051` | 200 | `node/libs/avm-canonical/Cargo.toml` |
| `4b680cd4a6e0aed6f6a9c2ac4252817e39c444c65dae84f7c2cf178d1ceb0ecb` | 51199 | `node/libs/avm-canonical/src/lib.rs` |
| `1c0971f2800bccb131de983c1d797d8da4829171949b23d398a55c2e61391caa` | 2650 | `node/libs/avm-canonical/src/profile.rs` |
| `f36b722e2c70c3924ebb30babe6447404f791fd3af6b840557b0b5d7a7f776ff` | 41528 | `node/libs/avm-canonical/src/retained.rs` |
| `4daadd2c8a4adbb56dc3b7dc7b4c409d65da8d664719f77aac9ec768b6543e8f` | 17155 | `node/libs/avm-canonical/src/retained/dirty.rs` |
| `4a5b66f2eca5d2ebcea05977659cb00e7c0274f1e254a86c9aa134c29c26fcac` | 28364 | `node/libs/avm-canonical/src/retained/edit.rs` |
| `2eae68f83cbcc0cea321c4046d4de51c2002da0462609a472f8fd420c502b9a0` | 4299 | `node/libs/avm-canonical/src/retained/ranges.rs` |
| `a0d6a18b9157f156c7d93e61aa26ccc1844f5ee2b51688f721fef94e8e428359` | 9444 | `node/libs/avm-canonical/src/retained/source.rs` |
| `423430de926225261ce762978ed3286db51333d1b74bc0c9664940f2af4b49c5` | 5414 | `node/libs/avm-canonical/src/sorted_account_root.rs` |
| `17532c291ddc848920c1bf4c12c808e827dea5f2b865fd27528c8546de237d0a` | 361 | `node/libs/avm-code-registry/Cargo.toml` |
| `40f74edf84e9679051a77331934492cfb92599d3a9ea9e196814ade0d986e296` | 3408 | `node/libs/avm-code-registry/src/archive.rs` |
| `ab796626908ae459e6933f72c3d1dde0e998760fc590015966b19acec7ae20be` | 131397 | `node/libs/avm-code-registry/src/lib.rs` |
| `452513b76f1a35a2845559562a1cb7a16d660f1424cd05b90aa90446b86f320c` | 8591 | `node/libs/avm-code-registry/src/recovery.rs` |
| `1629a18d0a278d3bd9867024a5ec7dfbf3716ebe816e3cef79433f7d8134a5af` | 36245 | `node/libs/avm-code-registry/src/state.rs` |
| `e0567d855ecbf5f1d4db7425008e7f4b1848f365ca48f922312bddc233e6fec5` | 329 | `node/libs/avm-config/Cargo.toml` |
| `b5f22981c8e37b9dc43faa9594c53f34800b429d646d68fada6bb4c07503fca2` | 45884 | `node/libs/avm-config/src/lib.rs` |
| `81e18ca6456c93e4e975a7a8ed9494d8b0107282ebea99745b5de1671223ee62` | 293 | `node/libs/avm-event-binary-codec/Cargo.toml` |
| `6908585138c1718662d0982b5a96a9730ea6307119fdb3f6488723ef6325b0bb` | 29382 | `node/libs/avm-event-binary-codec/src/lib.rs` |
| `693c62e75fc9057703a72f151c194432d0f23fbecebd7853541d9705477081be` | 430 | `node/libs/avm-event-capnp-codec/Cargo.toml` |
| `3b5c670f308906c1274afc2dfcac060f7c9dabc5aff38f065bc20c80ec77ea19` | 115934 | `node/libs/avm-event-capnp-codec/src/event_log_capnp.rs` |
| `bb4cbd7598a4241ba0e929b9e25d168a02c2cd64e3746f1f7cd152d9b8adfd7b` | 70051 | `node/libs/avm-event-capnp-codec/src/lib.rs` |
| `6f5c9f023bcd91df4b6e4d765457e1a3c4bbd188b591116b6c6fd44e2d3ac7a0` | 490 | `node/libs/avm-event-ring/Cargo.toml` |
| `9fb2adca180fe97a4aa5bae34d8db1176275f7c994ea10501c09a29b390decc3` | 43104 | `node/libs/avm-event-ring/src/lib.rs` |
| `e015714870281c10576f4f9bf7e051c49a3e0c71d2785230646b29ad34bc4dca` | 25928 | `node/libs/avm-event-ring/src/state.rs` |
| `15e6029ad7158836a08e758aba74996fb3edc352cabcafa7533f0a0cbc297543` | 613 | `node/libs/avm-external-ingress/Cargo.toml` |
| `fb1e1f65e05f44c578572a28255a6cf98d4d6a76a6a14be2ef87b0e04d47a4f8` | 2943 | `node/libs/avm-external-ingress/src/epoch.rs` |
| `11db0e14b26cda45c577add0d1c46de660d80499ce65f4fde178069ed11e9369` | 36708 | `node/libs/avm-external-ingress/src/lib.rs` |
| `81c3d07e3df3f5c71784b0e55996486eb98c01366e18e397829e839da06a3e16` | 305 | `node/libs/avm-message-codec/Cargo.toml` |
| `b7a2266379d868211a7421f42b786544e43a1eac0d1a5d34d0ea971123f2b8f2` | 65780 | `node/libs/avm-message-codec/src/lib.rs` |
| `1e397f19085efa71a4d61c4502494a59135583bde7f26f81ecd9dac19ad7620b` | 406 | `node/libs/avm-state-index/Cargo.toml` |
| `cde2c28dc4e942ca76090b8a9f967b7fb4a159a67779f2e26f7392864893f175` | 212627 | `node/libs/avm-state-index/src/lib.rs` |
| `be93ee906538ae66afd85451fa25311f118699bf6aff17cba9795cfbd433f290` | 62991 | `node/libs/avm-state-index/src/records.rs` |
| `d77f274b188f73e754335b8558e78038fb8e13b9a76ba7664b799e50f452335d` | 211 | `node/libs/avm-types/Cargo.toml` |
| `3bdf9b7fc68c726cf0fdd28902f75e96c17b2b34f2d4d73e41a89de444dbb048` | 36234 | `node/libs/avm-types/src/diagnostics.rs` |
| `b35098243ed9e44d127442de60f29a6609a25027a421d592d8edce43fefa5cac` | 5659 | `node/libs/avm-types/src/lib.rs` |
| `ce6127c7a1b29d83e7392c7918dcc68a31b52037962a6f8f51a02e7eb3658fcf` | 6185 | `node/libs/avm-types/src/receive_timing.rs` |
| `af6cb60140bee337e1c91a066a72ddaf37a507050f1b37addca0fd14be8ff5ca` | 172 | `node/libs/proof-data/Cargo.toml` |
| `22f1033f079e4edc6d2cc60e3994ceaa794d45acbb36c8c7732265b4ae51b2b8` | 5058 | `node/libs/proof-data/src/layer_tree.rs` |
| `a5968c33e9b34b6d6cd84975d6318f2a68ee5002fd3be41449cca639132cb29e` | 5021 | `node/libs/proof-data/src/layers.rs` |
| `4a664ee50fc29e41918a93b8a780a92bfd49267b86df627c037772d3f419a3c6` | 1338 | `node/libs/proof-data/src/leaves.rs` |
| `2409f41e13eb27777dd144d9b8cd3ae3f9da6963904aabbd70f1180eec9527ad` | 2025 | `node/libs/proof-data/src/lib.rs` |
| `5d8702808e41222452fd3fc85ef7da5c52132e3d45a36062ec383dd32600087c` | 4384 | `node/libs/proof-data/src/merkle.rs` |
| `92368d245437a99bc3e9593592be02203b7906e349f7ddde9c8e39a6c0744373` | 3620 | `node/libs/proof-data/src/tracked.rs` |
| `6c1e11ebfc08941347b29712bf5a4c9dd7a8dad8736746343ac7f0044a00fe6b` | 1056 | `specs/avm-vm/event-log.capnp` |
