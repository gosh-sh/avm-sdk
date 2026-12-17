# Provenance of the host crates

The files below are copied from <https://github.com/gosh-sh/acki-nacki> at commit
`3875e2abc74a019e145a1cfd6d69706b574f9bdc`, the runtime source of AVM SDK 0.7.3, under their upstream
paths:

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
of the local stand are not part of it.

Changes from upstream:

- every manifest drops its `[dev-dependencies]`, which name upstream test crates;
- `node/libs/avm-account-codec/Cargo.toml` requires `yoke` `"0.8.3"` instead of `"=0.8.3"`, so that
  applications that need a later compatible `yoke` can link it;
- comments that cite internal decision records or issue numbers drop those citations; the code is
  unchanged;
- `Cargo.toml` here is the workspace root with the inherited values of the upstream root `Cargo.toml`.

| File | Upstream bytes | Upstream SHA-256 |
|---|---:|---|
| `node/libs/avm-account-codec/Cargo.toml` | 542 | `efa4cbb4146bd79003f1240573c1d314f51255e6b21b3a752dac9aaebcfe669c` |
| `node/libs/avm-block/Cargo.toml` | 865 | `efe7a05a88539ee246c382bdbe2e92c3f6182dd4d657d54ccdc35ff4dbf3060b` |
| `node/libs/avm-block/src/lib.rs` | 118080 | `f217c6fc135426c702d8f724098643326115441f1370534753a083a151df4d24` |
| `node/libs/avm-block/src/wire.rs` | 137464 | `9edd04cec26d19454380d6fb53554e974fa9165583d8d2eca1a5487ef8bbb55d` |
| `node/libs/avm-canonical/Cargo.toml` | 248 | `669a07197cf8082f7f66079d57bd933f3905b5064e86cd88afee400664c67462` |
| `node/libs/avm-code-registry/Cargo.toml` | 397 | `0dc6d61361ccca41a031eb507e125f6b80bbcd5abd9bf5b909ca2f6c31fea775` |
| `node/libs/avm-code-registry/src/lib.rs` | 130099 | `6caadb814ec0753e3ab01420ed976a642908daab00b29ba65c9ac6216411a000` |
| `node/libs/avm-config/Cargo.toml` | 390 | `1776b29ca6987f3cda49542cc2e7230d9e41b272adeee9d75c4aa0e64068f09b` |
| `node/libs/avm-config/src/lib.rs` | 41868 | `48a878e1507038bb180991becd89d88168f1718f8e3406ecad66097042a07e19` |
| `node/libs/avm-event-binary-codec/Cargo.toml` | 342 | `67beaae601cefccc70d503ec991cc59433d38becc01e49b89a40832fb1dc675d` |
| `node/libs/avm-event-capnp-codec/Cargo.toml` | 479 | `754e80b5424c7bd43594daa4b6012de4d045c8a2e28db4c5a163b3addb01c5e0` |
| `node/libs/avm-event-capnp-codec/src/lib.rs` | 66940 | `c4a17aaf66d8510727e526c86151aadca723f1dc3f607a438d670d8dd046b93a` |
| `node/libs/avm-event-ring/Cargo.toml` | 590 | `552207c93ff8e0853b8bf803f11fc80ca3eef9a783c117ee668038fae142bc83` |
| `node/libs/avm-event-ring/src/lib.rs` | 37531 | `9f4d3b426e888b99c109f95ae23be811e9f636335239bacfd8d4b7c0c2164efc` |
| `node/libs/avm-event-ring/src/state.rs` | 24746 | `482f7e76b3957f2fe693c63f40358ea0fce7452340d498df4bc721a24363f4f0` |
| `node/libs/avm-external-ingress/Cargo.toml` | 442 | `d78def7b22f867da7c80554a529a6b40b1cd7855b61a06cf39c388c52c9baeb5` |
| `node/libs/avm-external-ingress/src/lib.rs` | 33192 | `c2060d44c3087dd3de657a1000b3aed5671f34e8dead12fd83757f6c00863922` |
| `node/libs/avm-message-codec/Cargo.toml` | 431 | `568b746eb067ecbf37f7902bbf7f5de3741f4922ca3c29d85a5165c9a0a37d4e` |
| `node/libs/avm-message-codec/src/lib.rs` | 58197 | `4f059df68e4299cd14107aa1e307a6b6c49b2be0b70692be092f734d854c10d9` |
| `node/libs/avm-state-index/src/lib.rs` | 202791 | `7c0db588b21d7699c2c3414cdfbcfc8eca74e7bcc30742f3761269c98898f086` |
| `node/libs/avm-types/src/lib.rs` | 5714 | `2e52dbbca37f0af866cdb1bd628523cafe5691a3420e8db6024456cc10129151` |

| SHA-256 | Bytes | Path |
|---|---:|---|
| `c4d9116e95ad476595fc6030af958fc774a157d63d061657470859c2fb46a022` | 5839 | `LICENSE.md` |
| `05892c171a7a75f16ff49330c90ec42a67eeaf6574ba213a194d17b5c5ce88a5` | 1817 | `clippy.toml` |
| `2bf2c76330b672714066f361f7b23b7ea6a7ee5ae608d8ca8e14e2ff8d26e000` | 357 | `node/libs/avm-account-codec/Cargo.toml` |
| `fe07434b72a54327b86531b5d589b439499e320f5c7a3dab43c7c6eefe0a04c8` | 44464 | `node/libs/avm-account-codec/src/lib.rs` |
| `44687e5c31a07a7951f8cce7d81a1d71f5839f8c6e3f8a4b2da322a943a14ec5` | 738 | `node/libs/avm-block/Cargo.toml` |
| `585a440b53193fba977317d7ffbbe57bbd9dc67bd60510ee87294002e938f6c4` | 18307 | `node/libs/avm-block/src/chunk_ranges.rs` |
| `07fb38d861428d4b5fdd33892c64789e1dc40cdca162db59af841d1e2692cf33` | 117897 | `node/libs/avm-block/src/lib.rs` |
| `0e909fd0109e97e268177ede4f1d1c0b96e6f319cdb7288be2977b1e7d98f34f` | 10342 | `node/libs/avm-block/src/snapshot_cut.rs` |
| `c5de79bb4d3ac1f51fe12f6fce57b6daf2456b86a4a1ab823d9f9728b8166c92` | 9100 | `node/libs/avm-block/src/verified_outbounds.rs` |
| `7f30ffab0b769eac2ed3d3025e22e08432324f41ac4c54f9198c94ca7fb9ad81` | 137415 | `node/libs/avm-block/src/wire.rs` |
| `a6c11aea994ad2b30a619e6c39d34ae72f668a192ba82fe23c7ccee3f7b1c051` | 200 | `node/libs/avm-canonical/Cargo.toml` |
| `cad47a3d303465ace4861c8ccbb88d372033b0b1d30e8cf220baa9951d12f480` | 51074 | `node/libs/avm-canonical/src/lib.rs` |
| `1c0971f2800bccb131de983c1d797d8da4829171949b23d398a55c2e61391caa` | 2650 | `node/libs/avm-canonical/src/profile.rs` |
| `db633616ab653dfcd8166645a7e2868ca643689880d6452def8df56d2afbd3b2` | 41467 | `node/libs/avm-canonical/src/retained.rs` |
| `4daadd2c8a4adbb56dc3b7dc7b4c409d65da8d664719f77aac9ec768b6543e8f` | 17155 | `node/libs/avm-canonical/src/retained/dirty.rs` |
| `f35ba32f97784ef7bf40e6dd86f0f75105abca193b1c51bb4cefcebb26fe479a` | 28342 | `node/libs/avm-canonical/src/retained/edit.rs` |
| `a519715b6693f0ea3ca3889560890fd0eb5b91c9e906d66e9bd77da6bd440b48` | 4278 | `node/libs/avm-canonical/src/retained/ranges.rs` |
| `a0d6a18b9157f156c7d93e61aa26ccc1844f5ee2b51688f721fef94e8e428359` | 9444 | `node/libs/avm-canonical/src/retained/source.rs` |
| `17532c291ddc848920c1bf4c12c808e827dea5f2b865fd27528c8546de237d0a` | 361 | `node/libs/avm-code-registry/Cargo.toml` |
| `3a616fb5f1b8a52199a49e0563cd43396d66276587f9e3d0e4f499659ef14ee9` | 3407 | `node/libs/avm-code-registry/src/archive.rs` |
| `3e61c7c9ce66a6f85dd1ebe4a4fcd1874bea6355307ece636f6c0c80ba3db6a0` | 130013 | `node/libs/avm-code-registry/src/lib.rs` |
| `452513b76f1a35a2845559562a1cb7a16d660f1424cd05b90aa90446b86f320c` | 8591 | `node/libs/avm-code-registry/src/recovery.rs` |
| `e00e5b569eed1d41972a1e1f6c5dcf3c57a3d8f720392c465c42d40d1cc01c2e` | 35657 | `node/libs/avm-code-registry/src/state.rs` |
| `e0567d855ecbf5f1d4db7425008e7f4b1848f365ca48f922312bddc233e6fec5` | 329 | `node/libs/avm-config/Cargo.toml` |
| `3b39ca80041ad78388b8fb62f65628c2724b3d6ee1c23c80eb34e99790c2ee15` | 41812 | `node/libs/avm-config/src/lib.rs` |
| `81e18ca6456c93e4e975a7a8ed9494d8b0107282ebea99745b5de1671223ee62` | 293 | `node/libs/avm-event-binary-codec/Cargo.toml` |
| `6908585138c1718662d0982b5a96a9730ea6307119fdb3f6488723ef6325b0bb` | 29382 | `node/libs/avm-event-binary-codec/src/lib.rs` |
| `693c62e75fc9057703a72f151c194432d0f23fbecebd7853541d9705477081be` | 430 | `node/libs/avm-event-capnp-codec/Cargo.toml` |
| `3b5c670f308906c1274afc2dfcac060f7c9dabc5aff38f065bc20c80ec77ea19` | 115934 | `node/libs/avm-event-capnp-codec/src/event_log_capnp.rs` |
| `f65d6d30df5d3a448223bf15b6e42336bf206a2bb266250ef3cc8b3000d781c9` | 66913 | `node/libs/avm-event-capnp-codec/src/lib.rs` |
| `0bfce6862afe610d394fa9d668a087966bf9921b32e7cca61c13bf5c109e7a6e` | 467 | `node/libs/avm-event-ring/Cargo.toml` |
| `d6be3bb351825c1f56c249065f7e39d2c57223a21fa5afab80b9e11d36271ea5` | 37403 | `node/libs/avm-event-ring/src/lib.rs` |
| `79738f76a55bd17ffa14becd312c7c44d125a653defee4f55ae61a401cea31a9` | 24719 | `node/libs/avm-event-ring/src/state.rs` |
| `a13e92c27f98da10ff2458f911b04e46f281a63859d6d83e32072284e2d3aaa9` | 393 | `node/libs/avm-external-ingress/Cargo.toml` |
| `fb1e1f65e05f44c578572a28255a6cf98d4d6a76a6a14be2ef87b0e04d47a4f8` | 2943 | `node/libs/avm-external-ingress/src/epoch.rs` |
| `6be9ccb48fa302a850dfe2a78c2ccbee8d568bc665a4377709f00db70471a070` | 33003 | `node/libs/avm-external-ingress/src/lib.rs` |
| `81c3d07e3df3f5c71784b0e55996486eb98c01366e18e397829e839da06a3e16` | 305 | `node/libs/avm-message-codec/Cargo.toml` |
| `40b1a2663935a567b1b01febd4a0bb96efcbb44f5c2258ffe77548d9feb8ff8a` | 58142 | `node/libs/avm-message-codec/src/lib.rs` |
| `1e397f19085efa71a4d61c4502494a59135583bde7f26f81ecd9dac19ad7620b` | 406 | `node/libs/avm-state-index/Cargo.toml` |
| `0decc20b33d444ec0641bd276d51fb519e3a6bd06d0f67837cf631ff8e2d864f` | 202738 | `node/libs/avm-state-index/src/lib.rs` |
| `fe82f824b81945636b478adec6810a043f2fd4e7209880c1ff7fa106ef37a7de` | 62969 | `node/libs/avm-state-index/src/records.rs` |
| `d77f274b188f73e754335b8558e78038fb8e13b9a76ba7664b799e50f452335d` | 211 | `node/libs/avm-types/Cargo.toml` |
| `b7687987dcb43736221020e6c51a9d7a6b12cbc43a91c64a9e2837f13b51ca02` | 36238 | `node/libs/avm-types/src/diagnostics.rs` |
| `b35098243ed9e44d127442de60f29a6609a25027a421d592d8edce43fefa5cac` | 5659 | `node/libs/avm-types/src/lib.rs` |
| `890cd67266f390e7dc7c0705fa9ece36ce225a2197d7724966361584509681c0` | 6164 | `node/libs/avm-types/src/receive_timing.rs` |
| `af6cb60140bee337e1c91a066a72ddaf37a507050f1b37addca0fd14be8ff5ca` | 172 | `node/libs/proof-data/Cargo.toml` |
| `22f1033f079e4edc6d2cc60e3994ceaa794d45acbb36c8c7732265b4ae51b2b8` | 5058 | `node/libs/proof-data/src/layer_tree.rs` |
| `a5968c33e9b34b6d6cd84975d6318f2a68ee5002fd3be41449cca639132cb29e` | 5021 | `node/libs/proof-data/src/layers.rs` |
| `4a664ee50fc29e41918a93b8a780a92bfd49267b86df627c037772d3f419a3c6` | 1338 | `node/libs/proof-data/src/leaves.rs` |
| `2409f41e13eb27777dd144d9b8cd3ae3f9da6963904aabbd70f1180eec9527ad` | 2025 | `node/libs/proof-data/src/lib.rs` |
| `5d8702808e41222452fd3fc85ef7da5c52132e3d45a36062ec383dd32600087c` | 4384 | `node/libs/proof-data/src/merkle.rs` |
| `92368d245437a99bc3e9593592be02203b7906e349f7ddde9c8e39a6c0744373` | 3620 | `node/libs/proof-data/src/tracked.rs` |
| `6c1e11ebfc08941347b29712bf5a4c9dd7a8dad8736746343ac7f0044a00fe6b` | 1056 | `specs/avm-vm/event-log.capnp` |
