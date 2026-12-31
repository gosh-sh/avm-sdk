#!/usr/bin/env python3
"""Capture crowdfund's and payee's real test command for memory selection.

The SDK's own `scripts/tests/collect_contract_tests.py` registers exactly
one contract package per capture. Our real test command (`scripts/e2e.py`)
deploys and calls BOTH crowdfund and payee in one local-stand journey --
RELEASE/REFUND's delivery and callback settlement only happen against a
second, genuinely deployed contract -- so a one-package capture crashes
the instant payee's wasm deploys: `memory_test_driver.py`'s `register()`
rejects any package not already in `AVM_MEMORY_TEST_PROJECTS`.

This does exactly what `collect_contract_tests.py` does (same
`memory_test_driver.py` wrappers, same env protocol, same corpus layout),
with both packages registered up front and both contracts built through
the wrapper before `scripts/e2e.py` runs. The wrapper dir is also shaped
like an SDK install (`bin/` + `profiles/`, as `scripts/check.py` stages
for the real one) so `e2e.py --sdk` resolves straight to the wrapped
binaries. `scripts/tests/measure_contract_resources.py` (unmodified) then
reads this capture exactly as it would read the SDK script's own output.

`--ladder N1,N2,...` switches to a second mode: for each row
count N it runs `tests/tests/contract_tests.rs`'s own
`generate_max_state_cases` (native, no stand involved) to build a
`--tests` JSONL file, then runs `avm-local-stand check-contract-tests`
through the SAME wrapper so that execution is recorded into the corpus
like any other stand execution (`memory_test_driver.py`'s "stand" mode
does not special-case `check-contract-tests`; it only intercepts `deploy`
for package registration). This never touches `scripts/e2e.py` or
`projects.json`'s payee entry -- payee's own state never scales with
crowdfund's row count.

`examples/wallet` is registered too (`PROJECTS` below), because
the journey ALSO deploys it and `register()` otherwise raises on any
unregistered package. Its own corpus entries are NOT harmless noise --
see the DANGER note on `PROJECTS` and the revert step in the full flow
below, both required because of it.

THE FULL RE-CAPTURE FLOW (run only after a source, dependency, toolchain
or supported-input change -- contract-memory.md's own rule; NOT a
per-check.py-run step, since `avm-memory.json` is a committed project
file selected once and reused, not a build-time artifact):

    SDK=~/sdk068-install/releases/avm-dev-11451d4a83c8-sdk-072352bac1c6/avm-sdk-linux-x86_64
    cd examples/crowdfund
    CROWDFUND_E2E_ROWS=500 python3 scripts/capture_memory.py \
      --sdk-tests "$SDK/scripts/tests" --builder "$SDK/bin/avm-contract-build" \
      --stand "$SDK/bin/avm-local-stand" --profile "$SDK/profiles/wasmtime-release-profile.v1" \
      --output /tmp/capture-n500
    python3 scripts/capture_memory.py --select /tmp/capture-n500 \
      --measure-script "$SDK/scripts/tests/measure_contract_resources.py" \
      --builder "$SDK/bin/avm-contract-build" --stand "$SDK/bin/avm-local-stand" \
      --profile "$SDK/profiles/wasmtime-release-profile.v1" --output /tmp/measure-n500
    # `--select` wraps measure_contract_resources.py and immediately
    # restores+verifies every SDK-owned avm-memory.json it may have
    # touched (`restore_and_verify_sdk_memory_files` below) -- it exits
    # non-zero with a clear message if any such file still differs from
    # HEAD afterward, so a bad capture can never silently sit next to a
    # clobbered SDK file. Confirmed necessary directly: the selector
    # clobbered the SDK's own committed
    # `examples/wallet/avm-memory.json` with a value derived only from
    # how little of wallet OUR journey exercises. Stripping wallet from
    # the corpus first (projects.json/builds.jsonl) was tried and is
    # WORSE: the tool's own `cases`/`recipes` cross-check (measure_
    # contract_resources.py:85, "a tested module has no owning contract
    # recipe") still finds wallet's own executed test vectors and
    # throws, because removing its *build* record does not remove its
    # *execution* records from the same corpus. Letting it write and
    # then reverting+verifying is the only approach that both completes
    # and leaves every SDK-owned file provably untouched.
    python3 scripts/capture_memory.py --verify-deploy-minimum /tmp/measure-n500 \
      --builder "$SDK/bin/avm-contract-build" --stand "$SDK/bin/avm-local-stand" \
      --profile "$SDK/profiles/wasmtime-release-profile.v1" --output /tmp/measure-n500
    # contract-memory.md's own "Review the retained results
    # and rerun your whole original test command on the deployment
    # artifacts; raw-call replay alone cannot replace stateful assertions,
    # funding checks or a test's external oracle" is exactly this gap. The
    # tool's own selected arena_bytes replays captured invocations; it does
    # not perform a real deploy. Confirmed directly: payee's own tool value
    # (43174) fails a real `avm-local-stand deploy` with status 43
    # (VM_ABI_OUTPUT_MISSING, "the guest returned no output"); the real
    # minimum is 43185, an 11-byte gap. `--verify-deploy-minimum` closes it by
    # ascending arena_bytes one byte at a time, rebuilding and running one
    # real deploy at each value, until deploy succeeds -- printing both the
    # tool's own value and the deploy-verified value -- and leaves
    # contracts/<name>/avm-memory.json at the verified value, already
    # rebuilt. No SDK-side check anywhere in this checkout rejects a LARGER
    # arena_bytes than the tool's own output: scripts/tests/
    # contract_memory.py only cross-checks peak_memory_bytes/
    # max_memory_bytes against the compiled module's own memory section; it
    # never reads arena_bytes at all.
    python3 scripts/e2e.py --sdk "$SDK"   # rerun the real journey on the deployment artifacts

`CROWDFUND_E2E_ROWS=500` matters: the capture must exercise the LARGEST
state and the largest successful pledge (N=499, `MAX_PLEDGERS-1`) for the
measured arena to cover production inputs (contract-memory.md's own
"Larger production inputs can require more stack, arena and memory than
the tests"). `measure_contract_resources.py`'s own `--sdk` must be the
example's ROOT (not a contract subdirectory): it joins `--sdk / project`
for every registered project, including `../wallet`, which only resolves
correctly from the root. It must also run with the repo's own
`rust-toolchain.toml` (at the repo root) in its ancestry -- confirmed
the hard way: running it from an unrelated cwd (e.g. `$HOME`) picks
up whatever Rust `stable` resolves to instead of 1.99.1 and fails with
"required rustc 1.99.1; active compiler differs".

`check.py`'s own `build-crowdfund`/`build-payee` steps (plain builds, no
`--for-testing`) already consume `contracts/crowdfund/avm-memory.json`
and `contracts/payee/avm-memory.json` directly once they exist -- that
IS "check.py using" this capture's own output; check.py does not invoke
this script itself, and should not: re-running the whole capture-and-
select flow on every `check.py` invocation would re-derive a project
file that is supposed to be committed and stable, exactly the opposite
of contract-memory.md's own "Commit this project file with your source"
rule. The one thing this script cannot automate: producing a non-empty
`ui_name`/`deploy_meta` deploy for measurement -- `avm-local-stand
deploy`'s own documented flags (docs/cli-reference.md) are only
`--wasm`/`--acab`/`--descriptor` or `--package-id`/`--selected-code-id`,
plus `--salt-hex`, `--init-json`, `--owner-id` and the timestamp/fee
options; there is no `--ui-name`/`--deploy-meta` flag to drive from this
script (or from `scripts/e2e.py`), so every deploy in this capture uses
an empty `ui_name` and empty `deploy_meta` and the measured arena does
not reflect a maximal 235-byte salt+ui_name+deploy_meta deploy -- not
invented here, reported as a real gap.
"""
import argparse
import json
import os
from pathlib import Path
import shlex
import subprocess
import sys

import blake3

ROOT = Path(__file__).resolve().parents[1]
REPO_ROOT = ROOT.parents[1]
OWNED_MEMORY_FILES = {ROOT / "contracts/crowdfund/avm-memory.json", ROOT / "contracts/payee/avm-memory.json"}
PROJECTS = {"avm-crowdfund": "contracts/crowdfund", "avm-crowdfund-payee": "contracts/payee",
            # The journey (scripts/e2e.py) also deploys the SDK's own
            # examples/wallet. memory_test_driver.py's own `register()`
            # (scripts/tests/memory_test_driver.py:19-25) raises
            # "unregistered contract package" for ANY --wasm deploy whose
            # package name is not in AVM_MEMORY_TEST_PROJECTS, wallet
            # included -- register it too so its deploys don't crash the
            # capture.
            #
            # DANGER, confirmed directly: wallet's own corpus
            # entries are NOT harmless. `measure_contract_resources.py`
            # processes every project named in the corpus's own
            # `projects.json` and unconditionally OVERWRITES
            # `<--sdk>/<project>/avm-memory.json` for each one
            # (scripts/tests/measure_contract_resources.py:244) -- with
            # wallet registered, it overwrote the SDK's own committed
            # `examples/wallet/avm-memory.json` (arena_bytes 131759,
            # the SDK's own committed value) with a SMALLER,
            # WRONG value derived only from how little of wallet our own
            # journey exercises (our journey never sends the near-65-KiB
            # body wallet's own official suite measures against). Caught
            # and reverted with `git checkout -- examples/wallet/
            # avm-memory.json`; the full flow above runs that same revert
            # immediately after the selector so this cannot recur.
            "avm-example-wallet": "../wallet"}


def setup_wrappers(output, sdk_tests, builder, stand, profile):
    output.mkdir(parents=True, exist_ok=False)
    (output / "projects.json").write_text(json.dumps(PROJECTS) + "\n")
    for name in ("builds.jsonl", "memory-runs.jsonl"):
        (output / name).write_text("")
    bin_dir = output / "bin"
    bin_dir.mkdir()
    driver = (sdk_tests / "memory_test_driver.py").resolve(strict=True)
    for mode, name in (("builder", "avm-contract-build"), ("stand", "avm-local-stand")):
        wrapper = bin_dir / name
        wrapper.write_text("#!/bin/sh\nexec " + shlex.quote(sys.executable) + " -B "
                            + shlex.quote(str(driver)) + " " + mode + ' "$@"\n')
        wrapper.chmod(0o755)
    profiles_dir = output / "profiles"
    profiles_dir.mkdir()
    (profiles_dir / "wasmtime-release-profile.v1").symlink_to(profile.resolve(strict=True))
    environment = os.environ.copy()
    environment.update(
        AVM_MEMORY_VECTOR_STATS="1", AVM_GUEST_ARENA_BYTES="8388624",
        AVM_MEMORY_REPORT=str(output / "memory-runs.jsonl"),
        AVM_MEMORY_TEST_PROJECTS=str(output / "projects.json"),
        AVM_MEMORY_TEST_BUILDS=str(output / "builds.jsonl"),
        AVM_MEMORY_TEST_VECTORS=str(output / "test-vectors"),
        AVM_MEMORY_TEST_BUILDER=str(builder.resolve(strict=True)),
        AVM_MEMORY_TEST_STAND=str(stand.resolve(strict=True)),
        AVM_CONTRACT_BUILD=str(bin_dir / "avm-contract-build"), AVM_LOCAL_STAND=str(bin_dir / "avm-local-stand"),
        AVM_WASMTIME_PROFILE=str(profile.resolve(strict=True)),
        PATH=str(bin_dir) + os.pathsep + environment["PATH"])
    environment.pop("AVM_MEMORY_TEST_DEPLOYMENT", None)
    return bin_dir, environment


def run_step(output, environment, label, argv, cwd=ROOT):
    result = subprocess.run(list(map(str, argv)), cwd=cwd, env=environment, capture_output=True)
    (output / (label + ".stdout")).write_bytes(result.stdout)
    (output / (label + ".stderr")).write_bytes(result.stderr)
    return result


def capture(args):
    output = args.output.resolve()
    if output.is_relative_to(ROOT):
        args_error("capture output must be outside the example project")
    bin_dir, environment = setup_wrappers(output, args.sdk_tests, args.builder, args.stand, args.profile)
    steps = [(f"build-{Path(path).name}", [bin_dir / "avm-contract-build", "build", "--manifest-path", ROOT / path / "Cargo.toml"])
             for path in PROJECTS.values()]
    steps.append(("tests", [sys.executable, "scripts/e2e.py", "--sdk", output, "--output", output / "journey.json"]))
    for label, argv in steps:
        result = run_step(output, environment, label, argv)
        if result.returncode:
            raise SystemExit(f"{label} failed; inspect {output / (label + '.stderr')}")
    print("PASS: test command captured; select resources with measure_contract_resources.py")


def ladder(args, ns):
    output = args.output.resolve()
    if output.is_relative_to(ROOT):
        args_error("capture output must be outside the example project")
    bin_dir, environment = setup_wrappers(output, args.sdk_tests, args.builder, args.stand, args.profile)
    manifest = ROOT / "contracts/crowdfund/Cargo.toml"
    result = run_step(output, environment, "build-crowdfund", [bin_dir / "avm-contract-build", "build", "--manifest-path", manifest])
    if result.returncode:
        raise SystemExit(f"build-crowdfund failed; inspect {output / 'build-crowdfund.stderr'}")
    wasm = ROOT / "contracts/crowdfund/target/avm/contract.wasm"
    code_hash = blake3.blake3(wasm.read_bytes()).hexdigest()
    report = []
    for n in ns:
        tests_file = output / f"n{n}.jsonl"
        gen_env = {**environment, "GEN_N": str(n), "GEN_OUTPUT": str(tests_file), "GEN_CODE_HASH": code_hash}
        gen = run_step(output, gen_env, f"n{n}-generate",
                        ["cargo", "+1.99.1", "test", "--test", "contract_tests", "--locked", "--offline",
                         "--", "--ignored", "--exact", "generate_max_state_cases"])
        if gen.returncode:
            report.append({"n": n, "stage": "generate", "failed": True})
            print(f"n={n}: generate FAILED, see {output / f'n{n}-generate.stderr'}")
            continue
        check = run_step(output, environment, f"n{n}-check",
                          [bin_dir / "avm-local-stand", "check-contract-tests", "--wasm", wasm,
                           "--manifest-path", manifest, "--tests", tests_file, "--wasmtime-profile", args.profile])
        try:
            parsed = json.loads((output / f"n{n}-check.stdout").read_bytes())
        except json.JSONDecodeError:
            parsed = {"passed": None, "raw_stderr": (output / f"n{n}-check.stderr").read_text()}
        parsed["n"] = n
        report.append(parsed)
        print(f"n={n}: {json.dumps(parsed)[:200]}")
    (output / "ladder-report.json").write_text(json.dumps(report, indent=2) + "\n")
    print(f"LADDER DONE: {output / 'ladder-report.json'}")


def args_error(message):
    raise SystemExit(message)


def find_sdk_owned_memory_files():
    """Every `avm-memory.json` under this checkout's `examples/` tree that
    is NOT one of ours. `measure_contract_resources.py:244` writes
    `<--sdk>/<project>/avm-memory.json` for EVERY project named in the
    corpus's own `projects.json` -- today that means only `examples/
    wallet`'s (PROJECTS above), but this scans broadly so a future
    PROJECTS entry, or a corpus built some other way, is caught too."""
    found = []
    for path in REPO_ROOT.glob("examples/**/avm-memory.json"):
        if path.resolve() not in OWNED_MEMORY_FILES:
            found.append(path)
    return found


def git(args, cwd=REPO_ROOT, check=True):
    result = subprocess.run(["git", *args], cwd=cwd, capture_output=True, text=True)
    if check and result.returncode:
        raise SystemExit(f"git {' '.join(args)} failed: {result.stderr}")
    return result


def restore_and_verify_sdk_memory_files():
    """After the selector runs, restore every SDK-owned
    `avm-memory.json` it may have overwritten from `git`, verify the
    restored hash equals HEAD's, and exit non-zero with a clear message
    if any SDK file still differs from HEAD afterwards. Confirmed
    necessary directly: the selector clobbered `examples/
    wallet/avm-memory.json` with a value derived only from our own
    journey's narrow exercise of it."""
    candidates = find_sdk_owned_memory_files()
    if not candidates:
        print("no SDK-owned avm-memory.json files found under examples/ -- nothing to guard")
        return
    rel_paths = [path.relative_to(REPO_ROOT) for path in candidates]
    status = git(["status", "--porcelain", "--", *map(str, rel_paths)])
    touched = [line[3:] for line in status.stdout.splitlines() if line]
    if not touched:
        print(f"checked {len(candidates)} SDK-owned avm-memory.json file(s): none were touched")
        return
    print(f"RESTORING {len(touched)} SDK-owned avm-memory.json file(s) the selector touched: {touched}")
    git(["checkout", "--", *touched])
    still_dirty = git(["status", "--porcelain", "--", *touched]).stdout.strip()
    if still_dirty:
        sys.exit(
            "CAPTURE GUARD FAILED: the following SDK-owned avm-memory.json file(s) still differ from "
            f"HEAD after `git checkout --`: {still_dirty!r}. Do NOT commit or trust this capture -- "
            "restore them manually and re-run the selector."
        )
    print(f"restored and verified {len(touched)} SDK-owned avm-memory.json file(s) match HEAD exactly")


def ensure_sdk_memory_files_clean_before_select():
    """Refuse to even START the selector if any SDK-
    owned `avm-memory.json` is ALREADY dirty beforehand -- otherwise
    `restore_and_verify_sdk_memory_files()`'s own post-run `git status`
    check cannot tell "the selector touched this" apart from "this was
    already modified by something else before we ever ran", and could
    silently `git checkout --` away someone else's unrelated, pre-
    existing uncommitted change to an SDK-owned file (e.g. examples/
    wallet) while still reporting PASS."""
    candidates = find_sdk_owned_memory_files()
    if not candidates:
        return
    rel_paths = [path.relative_to(REPO_ROOT) for path in candidates]
    status = git(["status", "--porcelain", "--", *map(str, rel_paths)])
    dirty = [line[3:] for line in status.stdout.splitlines() if line]
    if dirty:
        sys.exit(
            "CAPTURE GUARD REFUSED TO START: the following SDK-owned avm-memory.json "
            f"file(s) are already dirty BEFORE the selector ran: {dirty!r}. Restore or "
            "commit them first (outside this tool) and re-run -- running the selector now "
            "could not tell its own changes apart from these, and `restore_and_verify_"
            "sdk_memory_files()` could otherwise discard whatever those files already held."
        )


def verify_real_deploy(contract, builder, stand, profile):
    """One real `avm-local-stand deploy` of `contract` against whatever is
    CURRENTLY built at contracts/<contract>/target/avm, using scripts/e2e.py's
    own `Stand`/`init_data`/`account_split` helpers (same wire-format code
    e2e.py itself already uses, not re-invented here). Returns True on
    success. Returns False ONLY for the one documented failure this step
    exists to catch -- status 43 (VM_ABI_OUTPUT_MISSING, "the guest
    returned no output"), the exact symptom an undersized arena_bytes
    produces at deploy time (measured on the local stand: payee's
    tool-selected 43174 failed this way; the real minimum is 43185). Any
    OTHER failure is a
    different problem and is re-raised, not swallowed.

    `salt_hex` is transmitted as part of the deploy message's own raw
    wire input, not only hashed into the derived address
    (`docs/cli-reference.md`'s own `--salt-hex` deploy flag; the node
    must read the raw salt bytes to verify the address it derives
    matches) -- so a LONGER salt string genuinely needs more arena,
    not just a different address. Confirmed the hard way: an earlier
    version of this function deployed payee's own helper (for
    crowdfund's branch) under a longer salt than payee's own
    standalone branch verifies against, so payee's own verified arena
    was sufficient for ITS OWN salt but undersized for the longer one,
    and crowdfund's own ascent loop misattributed the resulting status
    43 to crowdfund's arena instead of payee's. Both branches below now
    use the exact same salt string for payee for exactly this reason --
    do not give them different salts again."""
    sys.path.insert(0, str(ROOT / "scripts"))
    import e2e  # local import: only needed for this verification step
    import tempfile
    work = Path(tempfile.mkdtemp(prefix="deploy-verify-"))
    sdk_root = Path(builder).resolve().parent.parent
    stand_obj = e2e.Stand(sdk_root, work)
    init = stand_obj.command("init")
    if init.get("status") != "ok":
        raise SystemExit(f"deploy-verify: stand init failed: {init}")
    developer = init["identities"]["developer"]
    try:
        if contract == "payee":
            stand_obj.deploy("payee", "deploy-verify-payee")
        else:
            payee_addr = stand_obj.deploy("payee", "deploy-verify-payee")
            p_dapp, p_acct = e2e.account_split(payee_addr)
            stand_obj.deploy(
                "crowdfund", "deploy-verify-crowdfund",
                e2e.init_data(e2e.FUNDING_CCY, 100, 1000, 15, p_dapp, p_acct, e2e.FUEL_RESERVE, 1))
        return True
    except AssertionError as exc:
        detail = exc.args[0] if exc.args else {}
        if isinstance(detail, dict) and detail.get("status_code") == 43:
            return False
        raise


def raise_arena_to_deploy_minimum(args):
    """contract-memory.md's own selection replays captured invocations with
    their original input and expected output; it is explicit that this
    "cannot replace stateful assertions, funding checks or a test's
    external oracle" and that the whole original test command must be
    rerun on the deployment artifacts. This is a concrete
    case where that matters: the tool's own selected arena_bytes for payee
    (43174) fails a real `avm-local-stand deploy` with status 43
    (VM_ABI_OUTPUT_MISSING); the real minimum is 43185, an 11-byte gap. No
    validation anywhere in this checkout rejects a LARGER arena_bytes than
    the tool's own value -- scripts/tests/contract_memory.py (the SDK's own
    memory-declaration checker) only cross-checks `peak_memory_bytes`/
    `max_memory_bytes` against the compiled module's memory section; it
    never reads or validates `arena_bytes` against measure_contract_
    resources.py's own output at all. So this step is safe to run
    unconditionally: for each of crowdfund and payee, starting at the
    tool's own selected value, build and run ONE real deploy; if it fails
    with status 43, raise arena_bytes by one byte and repeat. Print both
    the tool's own value and the deploy-verified value, and leave the
    committed contracts/<name>/avm-memory.json at the verified value
    (rebuilt one final time) -- this is the only change this flow makes to
    that file; no hand edits."""
    # payee first: verifying crowdfund's own deploy needs a helper payee
    # deploy (crowdfund's init_data binds a beneficiary address), so payee's
    # own arena_bytes must already be deploy-correct before crowdfund's
    # loop runs, or a still-broken payee makes the HELPER deploy fail with
    # the same status 43 and gets misread as crowdfund's own problem.
    for name in ("payee", "crowdfund"):
        select_output_record = args.output / f"contracts_{name}" / "avm-memory.json"
        record = json.loads(select_output_record.read_text())
        tool_value = record["arena_bytes"]
        manifest = ROOT / "contracts" / name / "Cargo.toml"
        committed_record_path = manifest.with_name("avm-memory.json")
        value = tool_value
        verified = False
        for _ in range(256):  # generous bound; the one observed gap was 11 bytes
            record["arena_bytes"] = value
            committed_record_path.write_text(json.dumps(record, indent=2) + "\n")
            # Confirmed transient, not a logic error: this checkout's own
            # WSL/DrvFs mount occasionally reports "Permission denied"
            # creating the builder's own temp subdirectory under rapid
            # repeated builds; the SAME manifest always succeeds on retry.
            # Retry a few times before treating a build failure as real.
            for build_attempt in range(4):
                build = subprocess.run([str(args.builder), "build", "--manifest-path", str(manifest)],
                                        cwd=ROOT, capture_output=True, text=True)
                if build.returncode == 0:
                    break
            if build.returncode:
                raise SystemExit(f"{name}: build failed at arena_bytes={value} "
                                  f"after {build_attempt + 1} attempts: {build.stderr}")
            if verify_real_deploy(name, args.builder, args.stand, args.profile):
                verified = True
                break
            value += 1
        if not verified:
            raise SystemExit(
                f"{name}: no arena_bytes within 256 bytes of the tool value {tool_value} "
                "let a real deploy succeed -- this is no longer the documented 11-byte gap; stop and report")
        # `record` was copied from the SELECT output, whose own
        # `test_wasm_hashes` is measure_contract_resources.py's own
        # `--for-testing`-marked build hash, not this loop's own PLAIN
        # `build` (no `--for-testing`) above -- the two wasms differ by
        # that one NOT-FOR-DEPLOYMENT marker byte and so hash
        # differently. Recompute the real hash of what this loop just
        # actually built and committed, rather than silently carrying
        # the select output's own stale hash forward (caught directly:
        # the committed hash did not match the committed wasm on disk).
        wasm_path = ROOT / "contracts" / name / "target" / "avm" / "contract.wasm"
        record["test_wasm_hashes"] = [blake3.blake3(wasm_path.read_bytes()).hexdigest()]
        committed_record_path.write_text(json.dumps(record, indent=2) + "\n")
        # Keep the select output's own record consistent with what actually
        # got committed, for anyone inspecting args.output afterward.
        select_output_record.write_text(json.dumps(record, indent=2) + "\n")
        print(f"{name}: tool value={tool_value} deploy-verified value={value}"
              + (" (unchanged)" if value == tool_value else f" (+{value - tool_value} bytes)"))


def select_resources(args):
    """Wrap `measure_contract_resources.py` (unmodified) and apply the
    guard above immediately afterward, regardless of whether the
    selector itself succeeded or failed -- it can touch files before
    raising partway through."""
    ensure_sdk_memory_files_clean_before_select()
    cmd = [sys.executable, str(args.measure_script), "--corpus", str(args.corpus), "--sdk", str(ROOT),
           "--builder", str(args.builder), "--stand", str(args.stand), "--profile", str(args.profile),
           "--output", str(args.output)]
    result = subprocess.run(cmd, cwd=ROOT)
    try:
        restore_and_verify_sdk_memory_files()
    except SystemExit:
        raise
    if result.returncode:
        raise SystemExit(f"measure_contract_resources.py failed with exit code {result.returncode}")
    print(f"PASS: selection complete in {args.output}, SDK-owned files verified clean")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--sdk-tests", type=Path, help="required unless --select")
    for name in ("builder", "stand", "profile", "output"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--ladder", help="comma-separated row counts N to probe instead of the normal capture")
    parser.add_argument("--select", type=Path, metavar="CORPUS_DIR",
                        help="run measure_contract_resources.py against CORPUS_DIR and guard SDK-owned "
                             "avm-memory.json files, instead of capturing")
    parser.add_argument("--measure-script", type=Path,
                        help="path to the SDK's measure_contract_resources.py (required with --select)")
    parser.add_argument("--verify-deploy-minimum", type=Path, metavar="SELECT_OUTPUT_DIR",
                        help="after a completed --select run, raise arena_bytes from the tool's own value "
                             "until a real deploy succeeds; SELECT_OUTPUT_DIR is that "
                             "run's own --output directory")
    args = parser.parse_args()
    if args.verify_deploy_minimum:
        args.output = args.verify_deploy_minimum
        raise_arena_to_deploy_minimum(args)
    elif args.select:
        if not args.measure_script:
            args_error("--select requires --measure-script")
        args.corpus = args.select
        select_resources(args)
    elif args.ladder:
        if not args.sdk_tests:
            args_error("--ladder requires --sdk-tests")
        ladder(args, [int(n) for n in args.ladder.split(",")])
    else:
        if not args.sdk_tests:
            args_error("capture requires --sdk-tests")
        capture(args)


if __name__ == "__main__":
    main()
