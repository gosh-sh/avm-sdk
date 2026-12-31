#!/usr/bin/env bash
# Integration check only. Historical SDK067 scripts/evidence remain unchanged.
set -euo pipefail
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
repo="$(cd "$root/../.." && pwd -P)"
tag=avm-dev-3875e2abc74a-sdk-81a94a2927fe
sha=0eefaa78ed8623835636e6862c181c1b44e70ee04295da4e8a89a46d2cbdfe71
archive_name=avm-sdk-linux-x86_64.tar.gz
tmp="$(mktemp -d)"
trap 'rm -rf -- "$tmp"' EXIT
cd "$root"
evidence=evidence/sdk073-ci
mkdir -p "$evidence"
{
  printf 'sdk_tag=%s\narchive_sha256=%s\n' "$tag" "$sha"
  git -C "$repo" show --no-patch --format='checkout=%H%nparents=%P' HEAD
} | tee "$evidence/context.log"
curl --fail --location --proto '=https' --tlsv1.2 \
  "https://github.com/gosh-sh/avm-sdk/releases/download/$tag/$archive_name" \
  --output "$tmp/$archive_name"
printf '%s  %s\n' "$sha" "$archive_name" > "$tmp/$archive_name.sha256"
(cd "$tmp"; sha256sum --check "$archive_name.sha256")
python3 "$repo/scripts/release.py" install --tag "$tag" \
  --archive "$tmp/$archive_name" --checksum "$tmp/$archive_name.sha256" \
  --sdk-home "$tmp/sdk" --bin-dir "$tmp/bin"
sdk="$tmp/sdk/releases/$tag/avm-sdk-linux-x86_64"
diff -qr -- "$sdk/crates/avm-contract-sdk/src" "$repo/crates/avm-contract-sdk/src"
export PATH="$HOME/.cargo/bin:$PATH"
export RUSTUP_TOOLCHAIN=1.99.1
cargo test --workspace --locked --offline 2>&1 | tee "$evidence/native.log"
"$sdk/bin/avm-contract-build" build --manifest-path "$root/contracts/treasury/Cargo.toml" 2>&1 | tee "$evidence/build-treasury.log"
"$sdk/bin/avm-contract-build" build --manifest-path "$root/contracts/payee/Cargo.toml" 2>&1 | tee "$evidence/build-payee.log"
python3 scripts/e2e.py --sdk "$sdk" --output "$evidence/guest.json"
printf '%s\n' 'PASS: pinned SDK 0.7.3 offline integration qualification; no Shellnet transactions'
