#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.."
sdk="$(realpath "${1:?Pass the verified AVM SDK 0.6.8 bundle root}")"
dir=tools/abi-guard-pilot
vault=examples/revenue-hub/contracts/vault
out="$(mktemp -d)"
trap 'rm -rf "$out"' EXIT
(
  cd "$dir"
  PYTHONDONTWRITEBYTECODE=1 python3 -m unittest discover -s tests -v
  printf '%s  %s\n' cce1ca16fce6f0926d871c0e2105e94ebcedae4c876c63f91242b24ce8513800 baseline/revenue-hub-vault.json | sha256sum --check
)
"$sdk/bin/avm-contract-build" build --manifest-path "$vault/Cargo.toml"
"$sdk/bin/avm-contract-build" abi --acab "$vault/target/avm/contract.acab" --json > "$out/candidate.json"
python3 "$dir/abi_guard.py" "$dir/baseline/revenue-hub-vault.json" "$out/candidate.json" --json --deny-review > "$out/compatible.json"
python3 - "$out/candidate.json" "$out/renamed.json" <<'PY'
import json
from pathlib import Path
import sys
doc = json.loads(Path(sys.argv[1]).read_text())
doc["errors"][0]["name"] += "_abi_breaking_control"
Path(sys.argv[2]).write_text(json.dumps(doc))
PY
rc=0
python3 "$dir/abi_guard.py" "$dir/baseline/revenue-hub-vault.json" "$out/renamed.json" --json --deny-review > "$out/rejected.json" || rc=$?
test "$rc" -eq 1
grep -q '"ERROR_NAME_CHANGED"' "$out/rejected.json"
printf '%s\n' "Vault ABI matched the pinned baseline; renamed error correctly rejected."
