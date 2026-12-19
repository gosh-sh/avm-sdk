#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked
out="$(mktemp -d)"
trap 'rm -rf "$out"' EXIT
exe=target/debug/avm-scenario-check
"$exe" examples/wallet-scenario.json examples/wallet-evidence.json --summary "$out/summary.md" > "$out/report.json"
python3 - "$out" <<'PY'
import json, sys
from pathlib import Path
out=Path(sys.argv[1])
r=json.loads((out/"report.json").read_text())
assert r["verdict"]=="PASS" and r["callback_chain_order"]
e=json.loads(Path("examples/wallet-evidence.json").read_text())
e["events"][0]["fields"][0]["value"]="3004"
(out/"fail.json").write_text(json.dumps(e))
e["events"]=[]
(out/"inconclusive.json").write_text(json.dumps(e))
PY
for pair in fail:1 inconclusive:2; do
  name="${pair%:*}"; status="${pair#*:}"; observed=0
  "$exe" examples/wallet-scenario.json "$out/$name.json" > "$out/$name-report.json" || observed="$?"
  test "$observed" = "$status"
  python3 -c 'import json,sys; assert json.load(open(sys.argv[1]))["verdict"]==sys.argv[2]' "$out/$name-report.json" "${name^^}"
done
if [[ -n "${GITHUB_STEP_SUMMARY:-}" ]]; then cat "$out/summary.md" >> "$GITHUB_STEP_SUMMARY"; fi
if [[ -n "${SCENARIO_REPORT_DIR:-}" ]]; then
  mkdir -p "$SCENARIO_REPORT_DIR"
  cp "$out"/summary.md "$out"/*report.json "$SCENARIO_REPORT_DIR/"
fi
printf 'AVM Scenario Check: all three CLI verdicts verified\n'
