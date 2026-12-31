# Releases and provenance

Each release has an immutable tag
`avm-dev-<source12>-sdk-<sdk12>`. `BUILD-MANIFEST.json` records the complete
40-character source and SDK commits. Published tags and assets are not replaced.

The guest SDK, examples and documentation come from the recorded SDK commit.
Host tools come from the recorded runtime source and its committed lockfile.
The bundle includes the matching Wasmtime profile. Keep the tools, profile and
local state from one release together; see [compatibility guidance](release-notes.md#compatibility).

## Host and guest compiler identities

The native runtime profile and `provenance/build.json` attest the host tools
built with Rust/Cargo 1.98.0. The SDK 0.8.0 Core-WASM V2 contract builder
separately requires guest Rust/Cargo 1.99.1 and records those exact identities
and `+wide-arithmetic` in `avm-build-provenance.txt`. A native host compiler
version is not the guest compiler requirement. Keep historical release
manifests and compiler/license evidence unchanged.

## Package contents and trust

The v2 bundle contains:

- Host commands, guest source, examples and documentation.
- The runtime profile and `BUILD-MANIFEST.json`.
- `provenance/build.json`, `provenance/runtime.Cargo.lock`, Cargo artifact
  records and `SHA256SUMS`.
- The SDK's MIT license, the host tools' license in
  `licenses/Acki-Nacki-Node-LICENSE.md`, and dependency license notices.

The manifest and build receipt bind the shipped binaries, source identities,
compiler, profile and runtime lockfile. Release notes describe supported
platforms, compatibility changes and known limitations.

The SDK 0.8.0 bundle rebuilds the host tools from its runtime source, which has
its own Wasmtime profile and lockfile. The guest sources are those of the
runtime source; only the path of the example in one test differs.
[`host/PROVENANCE.md`](../host/PROVENANCE.md) names the source commits of the
host libraries.

The SDK 0.7.7 bundle, like SDK 0.7.6, reuses the verified SDK 0.7.5 host
executables, Wasmtime profile and runtime lockfile, and changes only
documentation and example ABIs. Its `host_tools_reuse` entry still names the
SDK 0.7.5 release.

The SDK 0.7.6 bundle reuses the verified SDK 0.7.5 host executables, Wasmtime
profile and runtime lockfile, and changes only documentation. The
`host_tools_reuse` entry in `provenance/build.json` records the SDK 0.7.5
release tag, archive hash, build receipt hash and SDK commit.

The SDK 0.7.5 bundle rebuilds the host tools from its runtime source and keeps
the SDK 0.7.2 guest sources and the SDK 0.7.4 host library sources. Build and
packaging verify the runtime source pin and both guest source trees; the
runtime checkout and the bundle carry the same guest tree.

The SDK 0.7.4 bundle reuses the verified SDK 0.7.3 host executables and adds
the host library sources in `host/`. The `host_tools_reuse` entry in
`provenance/build.json` records the SDK 0.7.3 release tag, archive hash, build
receipt hash and SDK commit.

The SDK 0.7.3 bundle rebuilds the host tools and retains the SDK 0.7.2 guest
sources. Build and packaging verify the runtime source pin and both guest
source trees. The runtime checkout carries the guest tree from SDK 0.7.0,
and the bundle ships the guest tree from SDK 0.7.2.

For the SDK 0.7.2 guest hotfix, the bundle reuses the verified SDK 0.7.0 host
executables. The `host_tools_reuse` entry in `provenance/build.json` records
the original release tag, archive hash, build receipt hash and SDK commit.

From SDK 0.5.0, build paths in `provenance/` and `THIRD-PARTY-NOTICES.json`,
and the source locations compiled into the host commands, use the public roots
`/avm/source`, `/avm/target`, `/avm/toolchain`, `/avm/cargo` and `/avm/sdk`
instead of the build machine's directories. Packaging refuses a bundle in which
any file, the host commands included, still contains one of those directories.

The installer checks the downloaded checksum files and identity bindings before
extracting or activating a bundle. It rejects unsafe archive entries and does
not silently treat a v1 archive as a v2 release. Use the verifier from a trusted
checkout or a previously verified installation, never from an unverified
download. Verifiers from releases before SDK 0.5.0 reject its extended runtime
profile; the SDK 0.5.0 verifier also accepts earlier published bundles.
SHA-256 checksums do not provide an independent signature beyond the
GitHub/HTTPS trust boundary.

## Verify a downloaded bundle

With the verifier from your trusted SDK checkout, validate the archive and its
downloaded checksum before installation:

```bash
python3 scripts/release.py verify \
  --archive /path/to/avm-sdk-linux-x86_64.tar.gz \
  --checksum /path/to/avm-sdk-linux-x86_64.tar.gz.sha256 \
  --tag "$RELEASE_TAG"
```

Set `RELEASE_TAG` to the exact tag from the release page. The verifier checks
the archive checksum, complete payload inventory and manifest/build identity
bindings. Verification does not rebuild or upgrade deployed contracts.

To also compare the bundle with an exact SDK commit available in a local Git
checkout, use local mode. Set the expected full commits and archive SHA-256
from the independently reviewed release inputs:

```bash
python3 scripts/verify-public-release.py \
  --archive /path/to/avm-sdk-linux-x86_64.tar.gz \
  --checksum /path/to/avm-sdk-linux-x86_64.tar.gz.sha256 \
  --sdk /path/to/avm-sdk \
  --tag "$RELEASE_TAG" \
  --sdk-commit "$SDK_COMMIT" \
  --source-commit "$SOURCE_COMMIT" \
  --archive-sha256 "$ARCHIVE_SHA256" \
  --destination /path/to/new-verification-directory
```

This mode reads committed Git objects and local files without contacting
GitHub. It writes `local-verification.json` and establishes archive/source
parity; it does not attest that a public tag or release exists. Omitting all
three local options (`--archive`, `--checksum`, `--sdk`) selects the existing
verification of downloaded GitHub release assets.

## Install a prepared local bundle

The download wrapper selects a published GitHub release. To use an unpublished
matching bundle, pass its local archive and checksum to the trusted verifier
and installer from this checkout. Set `RELEASE_TAG` to the immutable identity
supplied with that bundle, and choose isolated installation directories:

```bash
python3 scripts/release.py install \
  --archive /path/to/avm-sdk-linux-x86_64.tar.gz \
  --checksum /path/to/avm-sdk-linux-x86_64.tar.gz.sha256 \
  --tag "$RELEASE_TAG" \
  --sdk-home /path/to/sdk-install \
  --bin-dir /path/to/sdk-bin
```

```bash
export PATH="/path/to/sdk-bin:$PATH"
AVM_SDK_HOME=/path/to/sdk-install \
  bash /path/to/sdk-install/current/scripts/smoke.sh
```

Installation verifies the archive, complete file inventory and source/build
bindings before activation. Use that installation's commands and profile
together. A Git source archive contains no runtime executables and cannot
replace this bundle.

Follow [Getting Started](getting-started.md) for installation and local stand
initialization. Contract publication and upgrades remain explicit operations.
