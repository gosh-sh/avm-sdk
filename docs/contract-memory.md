# Contract memory, stack and ABI arena

A deployment build reads `avm-memory.json` next to `avm-contract.toml`. Commit
this project file with your source. It records the stack and ABI arena required
by the contract's own tests, their peak linear memory, test count and tested
WASM hashes, and in `module_bytes` the size of the largest tested module.
No fixed stack, arena or linear-memory default is used for deployment.
Missing measurements require explicit settings or a complete test measurement.

The stack is the smallest passing size on a **16-byte ABI alignment** grid.
The arena holds the simultaneously live raw ABI input and output allocations;
its measured capacity is their largest combined byte length, without rounding.
The capacity bounds the live bytes; it is not reserved memory. An allocation
that fits the remaining space of a 4-KiB static region stays in initial memory.
A larger one takes heap memory during the call that makes it, so each call pays
only for the pages its own input, output and work use. The linker reserves no
extra initial heap page. The total memory maximum is the larger of initial
memory and the test peak, rounded up to a **64-KiB WASM page**. Stack and arena
are not rounded to memory pages.

## When the module grows

The input of `init` carries the module itself, so a larger module needs a larger
arena. With an arena that was measured for a smaller module `init` can have no
room for its output: the deploy fails with status 43 and still costs its fee. A
deployment build therefore stops, and writes no artifacts, when the module is
larger than `module_bytes` or when the file has no `module_bytes` because an
SDK before this field wrote it. Measure again with one command; it runs your
tests, selects the resources and replaces `avm-memory.json`:

```bash
python3 "$AVM_SDK_HOME/current/scripts/tests/collect_contract_tests.py" \
  --contract "$PWD" --builder "$AVM_CONTRACT_BUILD" \
  --stand "$AVM_LOCAL_STAND" --profile "$AVM_WASMTIME_PROFILE" \
  --output "$CAPTURE_DIR" --measurement "$MEASUREMENT_DIR" -- bash scripts/test.sh
```

The two directories must be new and outside the project. While you change the
contract, build with `--for-testing`, which needs no measurement, and measure
before the deployment build. A contract with all three
[explicit settings](#explicit-settings) is not checked: its `arena_bytes` must
hold the module, the other `init` input and the output.

## Measure your contract's complete tests

The command above does both steps below. Use them separately to look at the
captured tests before the selection.

The capture wrapper runs your existing test command, preserving its assertions
and outcomes. That command must build and execute the contract through
`AVM_CONTRACT_BUILD` and `AVM_LOCAL_STAND`, or the corresponding executables on
`PATH`. Use fresh disposable stand state. The single-contract capture command
expects one contract package; bundled multi-contract examples have their own
complete-suite command below.

```bash
SDK_TESTS="$AVM_SDK_HOME/current/scripts/tests"
CONTRACT="$PWD"
python3 "$SDK_TESTS/collect_contract_tests.py" \
  --contract "$CONTRACT" --builder "$AVM_CONTRACT_BUILD" \
  --stand "$AVM_LOCAL_STAND" --profile "$AVM_WASMTIME_PROFILE" \
  --output "$CAPTURE_DIR" -- bash scripts/test.sh
python3 "$SDK_TESTS/measure_contract_resources.py" \
  --corpus "$CAPTURE_DIR" --sdk "$(dirname "$CONTRACT")" \
  --builder "$AVM_CONTRACT_BUILD" --stand "$AVM_LOCAL_STAND" \
  --profile "$AVM_WASMTIME_PROFILE" --output "$MEASUREMENT_DIR"
avm-contract-build build --manifest-path Cargo.toml
bash scripts/test.sh
git add avm-memory.json
```

Install the SDK's Python test dependencies first. Both output directories must
be new external scratch directories. Test commands that optimize modules must
call `wasm-opt` through `PATH` and supply its executable with `--optimizer`
to both capture and selection. The
bundled collector also captures direct guest ABI vectors used by the examples.

Selection replays every captured invocation with its original input, expected
status, output and FUEL budget. It searches stack sizes on the 16-byte grid,
checks the next smaller size fails, and checks one byte less arena fails.
It then retests the page-rounded maximum. It preserves explicit build settings
and macro arena overrides. Build recipes are restored after every probe, even
on failure. Review the retained results and rerun your **whole original test
command on the deployment artifacts**; raw-call replay alone cannot replace
stateful assertions, funding checks or a test's external oracle.
Keep all build-recipe project directories available until selection finishes;
test cleanup must not remove a temporary source variant that still needs rebuilding.

`--for-testing` permits bootstrap resources only for collecting tests: the
existing admission cap, 1-MiB stack and 8-MiB-plus-16-byte arena when unspecified.
These are not measurements. Artifacts contain `NOT-FOR-DEPLOYMENT`, provenance
says `memory-test-only`, and stderr warns against deployment. Such bootstrap
values cannot be saved by `record-memory`. A successful ordinary build removes
its stale marker and records purpose `deployment`.

## Explicit settings

Each explicit field overrides the corresponding measurement:

```toml
[build]
stack_bytes = 24576
arena_bytes = 4097
max_memory_bytes = 262144
```

Stack must be positive and a multiple of 16. Arena is an integer byte capacity.
Maximum memory must be a positive multiple of 65536 within the runtime admission
cap and at least the compiled initial memory. All three explicit values allow
a deployment build without a measurement file. An explicit `arena_bytes` macro
parameter takes precedence over the configured arena; the builder reads the
actual compiled capacity and records it. Older guest SDKs without capacity
metadata must be updated; an unknown arena is never reported as zero.

The builder verifies stack-first layout in the actual module: the downward-growing
linear stack starts at address zero, before static data and the heap. It guards
stack-pointer updates so wrapped underflow traps before the function accesses
data using that pointer. Diagnostic globals and the capacity helper are removed
from the final export surface. The emitted maximum and actual stack/arena are
recorded in `target/avm-build-provenance.txt`; two clean builds must agree.

**Larger production inputs can require more stack, arena and memory than the
tests. Exhausting a limit can stop the call.** Test the largest supported state,
inputs, batches and output serialization, and increase explicit limits when
needed. Changing sources, dependencies, compiler settings or supported inputs
requires repeating qualification. Resource changes alter WASM bytes and CodeHash;
deploy a new code version and recheck its FUEL funding.

## Local memory checks

`avm-local-stand ... --check-memory` reports each fresh invocation's CodeHash,
entrypoint, initial bytes, `declared_max_bytes`, `peak_bytes`, `near_limit` and
`rejected_growths`. Peak includes allocator, entrypoint and cleanup growth. It
measures linear-memory capacity, not live Rust allocations or host RSS. Linear
memory cannot shrink within an instance. A warning appears at **80%** of the
declared maximum. No observed invocation, incomplete capture or rejected growth
fails the check. Quoting and inspection do not execute a guest.

`AVM_MEMORY_REPORT` appends synchronous observations to a locked JSONL file
without changing the original command's outcome. Once stack and arena have
been measured or explicitly set, `avm-contract-build record-memory
--manifest-path Cargo.toml --report "$AVM_MEMORY_REPORT"` can refresh the peak.
Repeat `--code-hash` for every tested variant, including optimized artifacts.
Foreign contracts, absent observations and rejected growth cannot provide a
successful measurement. Core-WASM `memory.grow` still returns `-1` on rejected
growth; the check fails even when guest code handles that sentinel. Use
disposable state because actual VM outcomes and state changes are preserved.

## Bundled examples

The 18 contracts without explicit stack and arena settings retain their own
measured project file. The vault, deferred slices and
signature verifier examples set both explicitly. Run
`scripts/tests/measure_example_memory.py --collect-only` with its required tool
and output arguments, then select resources with `measure_contract_resources.py`.
Run the full collector again with `--collect-only --deployment` to check the
original scenario suites on deployment builds. `contract-a-v1` compiles the
package owner key of its build into the module, and its init input carries that
module, so its stored arena can differ by a few bytes between measuring runs.
The measuring build is larger than a deployment build, so the stored arena
covers a deployment build with any owner key. `contract_memory.py` verifies
each emitted memory section and resource provenance. The builder itself always
performs two independent clean compilations and compares their admitted bytes.

## Optional regression budget

When a project already captures measurements from a pinned, successful local
stand journey, it can compare a fresh report with a reviewed baseline in CI.
This opt-in script reads local JSON files; it does not run the stand, select
memory settings, or modify any project files.

    python3 scripts/check-resource-budget.py --reference reference.json --candidate candidate.json --policy policy.json

A report contains the following fields (numbers below are illustrative):

```json
{
  "schema": 1,
  "workload_id": "example-v1",
  "stand_sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
  "profile_sha256": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
  "journey_calls": 10,
  "replay_inputs": 25,
  "roles": {
    "contract": {
      "guest_executions": 12,
      "declared_max_bytes": 393216,
      "peak_linear_bytes": 131072,
      "max_reported_fuel": 30000
    }
  }
}
```

Generate both reports from the same versioned journey, runtime binary and
profile. Assign `workload_id` from the exact scenario revision or fixture
hash; update it whenever the workload changes. A per-method `call_methods`
count object is optional and, if present, must match across reports.
Each role represents one measured guest module. The baseline and candidate may
be built from different code revisions but must agree on role names, execution
counts and declared memory caps. Keep the report producer, scenario identity,
baseline and policy reviewed independently of candidate code in any required CI
gate. These comparisons do not authenticate the input data.

Example policy:

```json
{
  "minimum_memory_headroom_percent": 25,
  "maximum_memory_increase_bytes": 0,
  "maximum_fuel_increase_percent": 5
}
```

To also gate observed input sizes, add `maximum_input_increase_bytes` to the
policy and supply `max_decoded_hex_args_bytes` at the report root and
`max_guest_input_bytes` per role in both reports. Decoded CLI arguments and
guest inputs are different measurements; neither is the signed wire size.
Peak memory is allocated linear memory, not heap usage; FUEL is the maximum
observed per guest execution, not a transaction fee or a worst-case bound.
Thresholds are project choices; the example is not an SDK recommendation.

Exit code 0 means PASS, 1 means a measured limit failed, and 2 means invalid
or incomparable data (INCONCLUSIVE). A pass is limited to the sampled local
journey; it does not qualify deployments or post-quantum cryptography.

The optional resource-budget checker accepts UTF-8 JSON regular files up to
1 MiB per input. Invalid or oversized input is INCONCLUSIVE.
