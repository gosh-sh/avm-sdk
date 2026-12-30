#!/usr/bin/env python3
"""Run accumulated SDK release gates on a bounded qualification host."""

import argparse
import io
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import threading
import tomllib

from release import file_digest, parse_profile, require

# The gates that run each bundled example under the AVM 1.1 and the AVM 1.2 rules.
EXAMPLE_GATES = {
    "bounty-escrow": ("bounty-escrow-application-checks", "bounty-escrow-application-checks-1.2"),
    "contract-a-v1": ("external-example-peers", "external-example-peers"),
    "contract-a-v2": ("external-example-peers", "external-example-peers"),
    "contract-b": ("external-example-peers", "external-example-peers"),
    "contract-batch-patch": ("external-example-peers", "external-example-peers"),
    # No gate under AVM 1.1: a contract can close itself only from AVM 1.2.
    "contract-close": (None, "sdk-close"),
    "contract-deferred-slices": ("sdk-deferred-slices", "sdk-deferred-slices-1.2"),
    "contract-tools": ("sdk-public-issue-paths", "sdk-public-issue-paths-1.2"),
    "deploy-callback-repro": ("sdk-deploy-callback-delivery", "sdk-deploy-callback-delivery-1.2"),
    "ecc-burner": ("ecc-burner-application-checks", "ecc-burner-application-checks-1.2"),
    "factory-child-provenance": ("factory-child-provenance-application-checks",
                                 "factory-child-provenance-application-checks-1.2"),
    "fungible-token": ("fungible-token-application-checks", "fungible-token-application-checks-1.2"),
    "internal-event-reads": ("sdk-internal-event-reads", "sdk-internal-event-reads-1.2"),
    "revenue-hub": ("revenue-hub-application-checks", "revenue-hub-journey-1.2"),
    "signature-verifier": ("signature-verifier-application-checks", "signature-verifier-application-checks-1.2"),
    "vesting-streams": ("vesting-streams-application-checks", "vesting-streams-application-checks-1.2"),
    "wallet": ("wallet-application-checks", "wallet-application-checks-1.2"),
}


def require_example_gates(sdk, passed=None):
    """Every bundled example has its gates; with `passed`, each of them passed with both tool builds."""
    examples = {path.name for path in (sdk / "examples").iterdir() if path.is_dir()}
    require(examples == set(EXAMPLE_GATES),
            f"examples without gates or gates without example: {sorted(examples ^ set(EXAMPLE_GATES))}")
    if passed is not None:
        named = {prefix + gate for gates in EXAMPLE_GATES.values() for gate in gates if gate
                 for prefix in ("", "node-")}
        require(named <= passed, f"example gates did not pass: {sorted(named - passed)}")


def tree_engine_features(text):
    entries = [line.split("|", 1)[1].removesuffix(" (*)").split(",")
               for line in text.splitlines() if line.startswith("wasmtime v48.0.12|")]
    require(entries and all(set(item) == set(entries[0]) for item in entries),
            "missing or ambiguous resolved Wasmtime graph")
    return sorted(entries[0])


def compiled_engine_features(text):
    records = [json.loads(line) for line in text.splitlines() if line.startswith('{"reason":')]
    require(any(row.get("reason") == "build-finished" and row.get("success") for row in records),
            "engine graph compilation did not complete")
    # Select the AVM engine; the node graph can also link another Wasmtime version.
    entries = [row for row in records if row.get("reason") == "compiler-artifact"
               and row.get("target", {}).get("name") == "wasmtime"
               and row.get("package_id", "").endswith("#wasmtime@48.0.12")]
    require(len(entries) == 1, "missing or ambiguous compiled Wasmtime artifact")
    return sorted(entries[0]["features"])


def head(root):
    return subprocess.check_output(["git", "-C", str(root), "rev-parse", "HEAD"], text=True).strip()


def clean(root):
    status = subprocess.check_output(["git", "-C", str(root), "status", "--porcelain", "--untracked-files=all"])
    if status:
        try:
            diagnostic = subprocess.check_output(
                ["git", "-C", str(root), "status", "--porcelain", "-z", "--untracked-files=all"],
                stderr=subprocess.DEVNULL).decode("utf-8", errors="surrogateescape")
        except (OSError, subprocess.CalledProcessError):
            diagnostic = "[raw Git path diagnostics unavailable]"
        # Mask recognized values in raw path records before escaping control
        # bytes or Unicode. Git's C-quoted spellings are not redaction-safe.
        for name, value in os.environ.items():
            if len(value) >= 8 and re.search(r"TOKEN|SECRET|PASSWORD|CREDENTIAL|AUTHORIZATION|COOKIE|PRIVATE_KEY", name, re.I):
                diagnostic = diagnostic.replace(value, "[REDACTED]")
        rendered = "\n".join(json.dumps(record, ensure_ascii=True)[1:-1]
                             for record in diagnostic.split("\x00") if record)
        require(not status, f"dirty source: {root}\n"
                "git status --porcelain -z --untracked-files=all (bounded):\n"
                + _failure_log_tail(rendered))


def normalize_scratch_environment():
    selected = next((os.environ[key] for key in ("TMPDIR", "TMP", "TEMP") if os.environ.get(key)), None)
    scratch = Path(selected if selected is not None else tempfile.gettempdir())
    require(scratch.is_absolute() and scratch.is_dir() and os.access(scratch, os.W_OK),
            "temporary directory must be an existing absolute writable directory")
    scratch = scratch.resolve()
    for key in ("TMPDIR", "TMP", "TEMP"):
        os.environ[key] = str(scratch)
    return scratch


def preflight_environment(scratch):
    environment = os.environ.copy()
    if not environment.get("AVM_TMPDIR"):
        environment["AVM_TMPDIR"] = str(scratch)
    return environment


def guest_environment():
    environment = os.environ.copy()
    environment["RUSTUP_TOOLCHAIN"] = "1.99.1"
    for name, tool in (("CARGO", "cargo"), ("RUSTC", "rustc")):
        environment[name] = subprocess.check_output(
            ["rustup", "which", "--toolchain", "1.99.1", tool], text=True).strip()
    return environment


def example_environment(source, manifest, evidence, run):
    environment = guest_environment()
    environment.pop("AVM_CONTRACT_BINDINGS", None)
    metadata = manifest.parent / "avm-contract.toml"
    config = tomllib.loads(metadata.read_text()) if metadata.is_file() else {}
    bindings_config = config.get("bindings", {})
    # Lint the guest with the arena capacity that avm-contract-build passes:
    # build.arena_bytes, else the committed avm-memory.json measurement.
    arena = config.get("build", {}).get("arena_bytes")
    if arena is None:
        arena = json.loads((manifest.parent / "avm-memory.json").read_text())["arena_bytes"]
    environment["AVM_GUEST_ARENA_BYTES"] = str(arena)
    if bindings_config.get("enabled"):
        bindings = evidence / (manifest.parent.name + "-bindings.rs")
        command = ["cargo", "run", "--quiet", "--locked", "--offline",
            "-p", "avm-contract-build", "--bin", "avm-contract-build", "--", "bindings",
            "--manifest-path", str(manifest)]
        if bindings_config.get("dispatch"):
            command.append("--dispatch")
        run(manifest.parent.name + "-bindings", command, source, stdout_file=bindings)
        environment["AVM_CONTRACT_BINDINGS"] = str(bindings)
    return environment


def _failure_log_tail(text, *, environment=None, max_lines=40, max_bytes=8192):
    """Bound diagnostic output and redact known secrets and common token formats."""
    text = re.sub(r"\x1b\][^\x07]*(?:\x07|\x1b\\)", "", text)
    text = re.sub(r"\x1b\[[0-?]*[ -/]*[@-~]", "", text)
    text = re.sub(r"[\x00-\x08\x0b-\x1f\x7f]", "", text)
    for name, value in (os.environ if environment is None else environment).items():
        if len(value) >= 8 and re.search(r"TOKEN|SECRET|PASSWORD|CREDENTIAL|AUTHORIZATION|COOKIE|PRIVATE_KEY", name, re.I):
            text = text.replace(value, "[REDACTED]")
    text = re.sub(r"-----BEGIN ([A-Z0-9 ]*PRIVATE KEY)-----.*?-----END \1-----",
                  "[REDACTED_PRIVATE_KEY]", text, flags=re.S)
    text = re.sub(r"(?:gh[pousr]_[A-Za-z0-9_]{20,}|github_pat_[A-Za-z0-9_]{20,}|"
                  r"eyJ[A-Za-z0-9_-]{15,}\.[A-Za-z0-9_-]{15,}\.[A-Za-z0-9_-]+)", "[REDACTED]", text)
    text = re.sub(r"(?im)^([^\n]*\b(?:authorization|cookie)\s*[:=]\s*)[^\r\n]*", r"\1[REDACTED]", text)
    text = re.sub(r"(?i)\b((?:[A-Z][A-Z0-9_]*_)?(?:TOKEN|PASSWORD|SECRET|CREDENTIAL|PRIVATE_KEY)\s*[:=]\s*)"
                  r"(?:\"[^\"]*\"|'[^']*'|[^\s]+)", r"\1[REDACTED]", text)
    tail = "\n".join(text.splitlines()[-max_lines:])
    return tail.encode("utf-8")[-max_bytes:].decode("utf-8", errors="ignore")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--source", required=True, type=Path)
    parser.add_argument("--sdk", required=True, type=Path)
    parser.add_argument("--evidence", required=True, type=Path)
    parser.add_argument("--optimizer", type=Path, help="checksum-pinned Binaryen 133 wasm-opt")
    parser.add_argument("--serial", action="store_true", help="reuse and reclaim isolated Cargo targets between gate groups")
    args = parser.parse_args()
    source, sdk, evidence = args.source.resolve(), args.sdk.resolve(), args.evidence.resolve()
    require(os.environ.get("AVM_SDK_QUALIFICATION") == "1"
            or os.environ.get("AVM_SDK_POD_QUALIFICATION") == "1", "use a bounded qualification launcher")
    cpus = len(os.sched_getaffinity(0))
    require(cpus >= 2, "qualification requires at least 2 allowed CPUs")
    require(os.environ.get("CARGO_BUILD_JOBS") == str(cpus), "CARGO_BUILD_JOBS must equal the allowed CPU count")
    require(args.optimizer is not None and args.optimizer.is_file()
            and os.access(args.optimizer, os.X_OK), "pass --optimizer with checksum-pinned Binaryen 133 wasm-opt")
    optimizer = args.optimizer.resolve()
    scratch = normalize_scratch_environment()
    clean(source)
    clean(sdk)
    evidence.mkdir(parents=True, exist_ok=False)
    result = {"schema": "gosh.avm-sdk.gates.v1", "source_commit": head(source),
              "sdk_commit": head(sdk), "passed": False, "gates": []}
    # Independent gate groups run concurrently. Each group owns a separate
    # Cargo target directory, so no group reuses another group's artifacts.
    # gates.json lists the gates in this fixed section order, which is the
    # former serial order.
    order = ("checks", "sdk", "runtime", "unit", "applications", "applications-revenue-hub", "applications-tail", "applications-node", "applications-revenue-hub-node", "applications-tail-node", "executor", "engine", "e2e")
    sections = {name: [] for name in order}
    lock = threading.Lock()
    failed = threading.Event()
    target_root = Path(os.environ.get("CARGO_TARGET_DIR") or source / "target").resolve() / "gate-groups"
    serial_workspace = None
    if args.serial:
        target_root.mkdir(parents=True, exist_ok=True)
        serial_workspace = tempfile.TemporaryDirectory(prefix="serial-", dir=target_root)
        target_root = Path(serial_workspace.name)

    def target_for(group):
        if not args.serial:
            return target_root / group
        return target_root / ("engine" if group in {"engine", "e2e"} else "debug")

    def runner(section, target):
        def run(label, argv, cwd=source, tests=False, exact=None, python_tests=False,
                environment=None, stdout_file=None):
            require(not failed.is_set(), f"gate skipped after another gate failed: {label}")
            environment = dict(os.environ if environment is None else environment)
            environment["CARGO_TARGET_DIR"] = str(target)
            log = evidence / (label + ".log")
            with lock:
                (evidence / "current.json").write_text(json.dumps({"gate": label, "pid": os.getpid(), "completed": len(result["gates"]), "source_commit": result["source_commit"], "sdk_commit": result["sdk_commit"]}) + "\n")
            with log.open("wb") as stream:
                if stdout_file is None:
                    process = subprocess.run(argv, cwd=cwd, env=environment, stdout=stream, stderr=subprocess.STDOUT)
                else:
                    with stdout_file.open("wb") as generated:
                        process = subprocess.run(argv, cwd=cwd, env=environment, stdout=generated, stderr=stream)
            text = log.read_text(errors="replace")
            counts = [int(n) for n in re.findall(r"test result: ok\. (\d+) passed", text)]
            matched = sum(counts)
            passed = process.returncode == 0 and (not tests or matched > 0)
            if python_tests:
                count = re.search(r"Ran (\d+) tests? in", text)
                passed = passed and count is not None and int(count[1]) > 0
            if exact:
                passed = passed and re.search(r"test " + re.escape(exact) + r" \.{3} ok", text) is not None
            record = ({"name": label, "argv": argv, "cwd": str(cwd),
                                    "exit_code": process.returncode, "rust_tests_passed": matched,
                                    "exact_selector": exact, "passed": passed,
                                    "log_sha256": file_digest(log)})
            if stdout_file is not None:
                record["stdout_file"] = stdout_file.name
                record["stdout_sha256"] = file_digest(stdout_file)
            with lock:
                sections[section].append(record)
                result["gates"] = [gate for name in order for gate in sections[name]]
                (evidence / "gates.json").write_text(json.dumps(result, indent=2) + "\n")
            if not passed:
                failed.set()
                print(f"gate={label} exit_code={process.returncode} failure log tail:", file=sys.stderr)
                print(_failure_log_tail(text), file=sys.stderr)
            require(passed, f"gate failed: {label}; see {log}")
            return text
        return run

    def tester(run):
        def test(package, target, selectors=(), release=False):
            common = ["cargo", "test", "--locked", "--offline", "--message-format=json", "-p", package, *target]
            if release:
                common.append("--release")
            if not selectors:
                run(package + "-" + "-".join(target).replace("--", ""), common + ["--", "--test-threads=1"], tests=True)
            for selector in selectors:
                run(package + "-" + selector.replace("::", "-"), common + [selector, "--", "--exact", "--test-threads=1"], tests=True, exact=selector)
        return test

    guest = guest_environment()

    def checks_and_sdk():
        cargo_target = target_for("checks")
        run = runner("checks", cargo_target)
        run("shared-avm-preflight", ["bash", "scripts/check-avm-ci-preflight.sh"],
            environment=preflight_environment(scratch))
        run("engine-format", ["cargo", "fmt", "-p", "avm-wasm-code", "-p", "avm-wasm-executor", "--", "--check"])
        run("release-input-identity", [sys.executable, "-B", str(sdk / "scripts/build-release.py"),
            "check-inputs", "--source", str(source), "--sdk", str(sdk)])
        run("release-text", [sys.executable, "-B", "scripts/check-release-text.py"], sdk)
        run("installer-regressions", [sys.executable, "-B", "-m", "unittest", "discover", "-s", "scripts/tests", "-p", "test_*.py", "-v"], sdk, python_tests=True)
        run = runner("sdk", cargo_target)
        run("sdk-format", [guest["CARGO"], "fmt", "--", "--check"], sdk, environment=guest)
        run("sdk-clippy", [guest["CARGO"], "clippy", "--locked", "--offline", "--all-targets", "--", "-D", "warnings"], sdk, environment=guest)
        run("sdk-tests", [guest["CARGO"], "test", "--locked", "--offline", "--", "--test-threads=1"], sdk, tests=True, environment=guest)
        # The features `event-rings` and `system-mint` compile code that the default
        # build leaves out; their clippy and tests also run with all features.
        run("sdk-clippy-all-features", [guest["CARGO"], "clippy", "--locked", "--offline", "--all-targets", "--all-features", "--", "-D", "warnings"], sdk, environment=guest)
        run("sdk-tests-all-features", [guest["CARGO"], "test", "--locked", "--offline", "--all-features", "--", "--test-threads=1"], sdk, tests=True, environment=guest)
        # The host libraries: the SDK-owned crates are formatted and linted; the
        # copied runtime crates build as they are (host/PROVENANCE.md).
        host = sdk / "host"
        own = ["-p", "avm-network-client", "-p", "avm-host-verification-tests"]
        run("host-fetch", ["cargo", "fetch", "--locked"], host)
        run("host-format",["cargo", "fmt", *own, "--", "--check"], host)
        run("host-clippy", ["cargo", "clippy", "--locked", "--offline", *own, "--all-targets", "--", "-D", "warnings"], host)
        run("host-build", ["cargo", "build", "--locked", "--offline", "--workspace"], host)
        run("host-tests", ["cargo", "test", "--locked", "--offline", *own, "--", "--test-threads=1"], host, tests=True)
        for manifest in sorted((sdk / "examples").glob("*/Cargo.toml")):
            # These workspaces own full native, guest, optimizer and application
            # gates below; compiling a virtual root as one WASM package is invalid.
            if manifest.parent.name in {"bounty-escrow", "revenue-hub", "vesting-streams"}:
                continue
            run(manifest.parent.name + "-format", [guest["CARGO"], "fmt", "--manifest-path", str(manifest), "--", "--check"], sdk, environment=guest)
            environment = example_environment(source, manifest, evidence, run)
            run(manifest.parent.name + "-clippy", [guest["CARGO"], "clippy", "--locked", "--offline", "--manifest-path", str(manifest), "--target", "wasm32-unknown-unknown", "--", "-D", "warnings"], sdk, environment=environment)

    def runtime_unit_and_executor():
        cargo_target = target_for("debug")
        run = runner("runtime", cargo_target)
        packages = ["avm-config", "avm-contract-sdk", "avm-contract-build", "avm-code-registry", "avm-deploy-upgrade", "avm-economics", "avm-effect-materializer", "avm-test-harness", "avm-wasm-code", "avm-wasm-executor"]
        selection = [arg for package in packages for arg in ("-p", package)]
        run("runtime-check", ["cargo", "check", "--locked", "--offline", "--all-targets", *selection])
        run("runtime-clippy", ["cargo", "clippy", "--locked", "--offline", "--all-targets", *selection, "--", "-D", "warnings"])
        for fixture in ("contract-b", "contract-batch-patch", "contract-a-v1"):
            manifest = source / "node/libs/avm-test-harness/tests/fixtures/e2e-standard-contract-stand" / fixture / "Cargo.toml"
            run("runtime-" + fixture + "-clippy", [guest["CARGO"], "clippy", "--locked", "--offline", "--manifest-path", str(manifest), "--target", "wasm32-unknown-unknown", "--", "-D", "warnings"], environment=guest)
        test = tester(runner("unit", cargo_target))
        # Preserve every pre-existing release gate, then add the audited owner cases.
        for package in ("avm-test-harness", "avm-contract-sdk", "avm-contract-build", "avm-wasm-code"):
            test(package, ["--lib"])
        # Library tests and --all-targets check/clippy do not execute these owner
        # admission/preparation boundaries.
        for target in ("validate_wasm_module", "prepare_code", "get_prepared",
                       "invalid_forbidden_sections", "invalid_mvp_function_body",
                       "disabled_feature_encodings"):
            test("avm-wasm-code", ["--test", target])
        for package in ("avm-code-registry", "avm-deploy-upgrade", "avm-economics", "avm-config"):
            test(package, [])
        test("avm-execution-abi", ["--test", "burn_intent"])
        test("avm-effect-materializer", ["--test", "zero_intent_checkpoint"])
        test("avm-contract-sdk", ["--test", "canonical_io"])
        test("avm-contract-sdk", ["--lib"], ["output::writer_tests::" + case for case in "direct_message_output_writes_once_without_the_vec_growth_path ten_thousand_wallet_sized_outputs_remove_observed_vec_growth_and_copy batch_output_preserves_count_mode_and_failed_index_checks".split()])
        # This comparison also covers the outbound event reads, so it exists with the feature event-rings.
        test("avm-contract-sdk", ["--lib", "--features", "event-rings"], ["output::writer_tests::direct_message_sections_and_batch_match_the_public_serializer"])
        # Safety tests of the SDK input-buffer unsafe exception, run in real WASM.
        test("avm-contract-build", ["--test", "sdk_input_wasm"], "input_buffer_reads_back_host_bytes_at_every_boundary_size_and_the_maximum a_nested_dispatch_is_refused_before_any_input_read input_view_is_in_place_and_bounded_by_the_live_allocation small_allocations_stay_static_and_larger_ones_take_the_heap dispatch_keeps_the_live_input_and_places_the_output_after_it batch_dispatch_writes_the_public_serializer_bytes direct_output_takes_only_its_reservation_from_the_guest_allocator".split())
        test("avm-contract-build", ["--test", "sdk_arena_memory"], ["arena_capacity_lifo_and_exact_free_bounds_hold_in_real_wasm"])
        test("avm-contract-build", ["--test", "reproducible_build"])
        for target_name in ("sdk_issue_abi", "sdk_issue_bindings", "sdk_issue_diagnostics", "sdk_issue_dispatch_wasm"):
            test("avm-contract-build", ["--test", target_name])
        test("avm-contract-sdk", ["--test", "deploy_accessors"])
        test = tester(runner("executor", cargo_target))
        cases = "deploy_init_success_executes_real_wasm_with_exact_output_and_fuel process_message_selects_real_export_with_exact_output_and_fuel process_batch_uses_the_batch_export_and_output_at_effective_cap_succeeds allocator_fuel_exhaustion_precedes_the_generic_trap_status invalid_non_null_allocator_ranges_do_not_copy_call_init_or_free output_cap_precedes_pointer_validation invalid_output_pointer_range_and_input_overlap_are_rejected_before_read_or_free output_free_non_fuel_trap_skips_input_free_and_discards_copied_output fuel_exhaustion_at_output_free_and_input_free_has_fuel_precedence successful_cleanup_copies_output_then_frees_output_before_input same_input_uses_fresh_stores_and_is_deterministic failed_attempts_also_discard_their_store_state".split()
        test("avm-wasm-executor", ["--lib"], ["tests::" + case for case in cases])
        test("avm-wasm-executor", ["--lib"], ["tests::deadline::" + case for case in "completed_controlled_exports_preserve_exact_output_status_and_fuel expired_control_starts_no_guest_or_alarm cutoff_interrupts_allocator_entrypoint_and_each_free cancelled_store_is_discarded_and_next_call_matches_fresh_execution".split()])
        test("avm-canonical", ["--test", "compact_maps"])
        test("avm-canonical", ["--test", "compact_account"], ["profile_dispatch_preserves_legacy_roots_errors_and_load_trace", "source_rejects_wrong_hashes_missing_nodes_and_mixed_profiles"])
        test("avm-event-capnp-codec", ["--test", "build_event_log"], "avm_event_capnp_codec_build_event_log_fixed_raw_vectors avm_event_capnp_codec_parse_event_log_unit_determinism_and_no_payload_copy avm_event_capnp_codec_parse_event_log_negative avm_event_capnp_codec_parse_event_log_does_not_replace_inner_validation verified_log_preserves_encoding_and_rejects_invalid_inputs avm_event_capnp_codec_build_event_log_competing_fault_precedence".split())
        test("avm-scheduler", ["--test", "isolated_fuel_admission"])
        test("avm-test-harness", ["--lib"], ["local_stand::tests::" + case for case in "owner_event_reads_use_block_start_and_advance_only_in_the_next_block owner_block_records_failed_batch_and_rejected_input_fuel_burns_once account_batch_out_of_fuel_attempt_is_paid_by_its_account_and_its_one_runs".split()])

    def applications(node_graph=False):
        require_example_gates(sdk)
        application_evidence = evidence / ("node-examples" if node_graph else "stand-examples")
        application_evidence.mkdir()
        cargo_target = target_for("engine" if node_graph else "applications")
        def application_runner(section, target):
            execute = runner(section + ("-node" if node_graph else ""), target)
            def run(label, *positional, **options):
                return execute(("node-" if node_graph else "") + label, *positional, **options)
            return run
        run = application_runner("applications", cargo_target)
        command = ["cargo", "build", "--locked", "--offline", "--message-format=json",
            "-p", "avm-contract-build", "--bin", "avm-contract-build",
            "-p", "avm-test-harness", "--bin", "avm-local-stand"]
        if node_graph:
            command.extend(("--release", "-p", "node", "--bin", "node"))
        built = run("candidate-tools", command)
        if node_graph:
            require(compiled_engine_features(built) == engine["node_wasmtime_features"],
                    "example tools did not compile with the actual node engine graph")
        target = cargo_target.resolve() / ("release" if node_graph else "debug")
        builder, stand = target / "avm-contract-build", target / "avm-local-stand"
        profile = source / "specs/avm-vm/wasmtime-release-profile.v1"
        archive = subprocess.check_output(["git", "-C", str(sdk), "archive", "HEAD"])

        def consumer_copy(name):
            # Every application group gets its own writable SDK copy: the
            # checks build and write inside the example directories.
            consumer = application_evidence / name
            consumer.mkdir()
            with tarfile.open(fileobj=io.BytesIO(archive)) as snapshot:
                snapshot.extractall(consumer, filter="data")
            (consumer / "bin").mkdir()
            for binary in (builder, stand):
                (consumer / "bin" / binary.name).symlink_to(binary)
            return consumer

        consumer_sdk = consumer_copy("consumer-sdk")
        # The application checks share the candidate tools above and run in
        # three concurrent groups; each group's own Cargo commands use a
        # separate target directory.
        def tools_and_bounty():
            run = application_runner("applications", cargo_target / "tools")
            run("external-example-peers", [sys.executable, "-B",
                str(consumer_sdk / "scripts/tests/external_example_peers.py"), "--sdk", str(consumer_sdk),
                "--optimizer", str(optimizer), "--output",
                str(application_evidence / "external-example-peers.json")], environment=guest)
            run("bm-endpoint", [sys.executable, "-B",
                str(consumer_sdk / "scripts/tests/bm_endpoint.py"), "--sdk", str(consumer_sdk), "--output",
                str(application_evidence / "bm-endpoint.json")], environment=guest)
            run("contract-memory-sections", [sys.executable, "-B", str(sdk / "scripts/tests/contract_memory.py"),
                "--sdk", str(consumer_sdk), "--builder", str(builder),
                "--output", str(application_evidence / "contract-memory-sections")], environment=guest)
            run("contract-memory-lifecycle", [sys.executable, "-B", str(sdk / "scripts/tests/memory_lifecycle.py"),
                "--sdk", str(consumer_sdk), "--builder", str(builder), "--stand", str(stand),
                "--profile", str(profile), "--output", str(application_evidence / "contract-memory-lifecycle")], environment=guest)
            run("guest-input-fuel", [sys.executable, "-B", str(sdk / "scripts/tests/input_fuel.py"),
                "--sdk", str(consumer_sdk), "--builder", str(builder), "--stand", str(stand),
                "--profile", str(profile), "--output", str(application_evidence / "guest-input-fuel")], environment=guest)
            run("guest-arithmetic-overflow", [sys.executable, "-B", str(sdk / "scripts/tests/arithmetic_overflow.py"),
                "--sdk", str(consumer_sdk), "--builder", str(builder), "--stand", str(stand),
                "--profile", str(profile), "--output", str(application_evidence / "guest-arithmetic-overflow")], environment=guest)
            run("sdk-public-issue-paths", [sys.executable, "-B", str(sdk / "scripts/tests/sdk_issue_public_paths.py"),
                "--sdk", str(consumer_sdk), "--builder", str(builder), "--stand", str(stand),
                "--profile", str(profile), "--out", str(application_evidence / "public-issue-paths")], environment=guest)
            run("sdk-public-issue-paths-1.2", [sys.executable, "-B", str(sdk / "scripts/tests/sdk_issue_public_paths.py"),
                "--sdk", str(consumer_sdk), "--builder", str(builder), "--stand", str(stand),
                "--profile", str(profile), "--avm-version", "1.2",
                "--out", str(application_evidence / "public-issue-paths-1.2")], environment=guest)
            run("sdk-deploy-callback-delivery", ["bash", str(sdk / "examples/deploy-callback-repro/repro.sh"),
                "--builder", str(builder), "--stand", str(stand), "--profile", str(profile),
                "--out", str(application_evidence / "deploy-callback-repro")], sdk, environment=guest)
            run("sdk-deploy-callback-delivery-1.2", ["bash", str(sdk / "examples/deploy-callback-repro/repro.sh"),
                "--builder", str(builder), "--stand", str(stand), "--profile", str(profile), "--avm-version", "1.2",
                "--out", str(application_evidence / "deploy-callback-repro-1.2")], sdk, environment=guest)
            run("sdk-internal-event-reads", ["bash", str(sdk / "examples/internal-event-reads/reads.sh"),
                "--builder", str(builder), "--stand", str(stand), "--profile", str(profile),
                "--out", str(application_evidence / "internal-event-reads")], sdk, environment=guest)
            run("sdk-internal-event-reads-1.2", ["bash", str(sdk / "examples/internal-event-reads/reads.sh"),
                "--builder", str(builder), "--stand", str(stand), "--profile", str(profile), "--avm-version", "1.2",
                "--out", str(application_evidence / "internal-event-reads-1.2")], sdk, environment=guest)
            run("sdk-deferred-slices", ["bash", str(sdk / "examples/contract-deferred-slices/slices.sh"),
                "--builder", str(builder), "--stand", str(stand), "--profile", str(profile),
                "--out", str(application_evidence / "deferred-slices")], sdk, environment=guest)
            run("sdk-deferred-slices-1.2", ["bash", str(sdk / "examples/contract-deferred-slices/slices.sh"),
                "--builder", str(builder), "--stand", str(stand), "--profile", str(profile), "--avm-version", "1.2",
                "--out", str(application_evidence / "deferred-slices-1.2")], sdk, environment=guest)
            run("sdk-close", ["bash", str(consumer_sdk / "examples/contract-close/close.sh"),
                "--builder", str(builder), "--stand", str(stand), "--profile", str(profile),
                "--out", str(application_evidence / "close")], consumer_sdk, environment=guest)
            run("signature-verifier-application-checks", [sys.executable, "-B",
                str(consumer_sdk / "examples/signature-verifier/scripts/check.py"),
                "--builder", str(builder), "--stand", str(stand), "--profile", str(profile),
                "--out", str(application_evidence / "signature-verifier")], consumer_sdk,
                environment=guest)
            run("signature-verifier-application-checks-1.2", [sys.executable, "-B",
                str(consumer_sdk / "examples/signature-verifier/scripts/check.py"),
                "--builder", str(builder), "--stand", str(stand), "--profile", str(profile), "--avm-version", "1.2",
                "--out", str(application_evidence / "signature-verifier-1.2")], consumer_sdk,
                environment=guest)
            run("ecc-burner-application-checks", [sys.executable, "-B",
                str(consumer_sdk / "examples/ecc-burner/scripts/check.py"),
                "--builder", str(builder), "--stand", str(stand), "--profile", str(profile),
                "--out", str(application_evidence / "ecc-burner")], consumer_sdk,
                environment=guest)
            run("ecc-burner-application-checks-1.2", [sys.executable, "-B",
                str(consumer_sdk / "examples/ecc-burner/scripts/check.py"),
                "--builder", str(builder), "--stand", str(stand), "--profile", str(profile), "--avm-version", "1.2",
                "--out", str(application_evidence / "ecc-burner-1.2")], consumer_sdk,
                environment=guest)
            # A fresh copy: the check builds everything that it deploys.
            bounty_sdk = consumer_copy("consumer-sdk-bounty")
            name = "bounty-escrow"
            command = ["bash", str(bounty_sdk / "examples" / name / "scripts/check.sh"),
                "--builder", str(builder), "--stand", str(stand), "--profile", str(profile),
                "--out", str(application_evidence / name)]
            run(name + "-application-checks", command, bounty_sdk, environment=guest)
            run(name + "-application-checks-1.2", [*command[:-1], str(application_evidence / (name + "-1.2"))],
                bounty_sdk, environment={**guest, "AVM_VERSION": "1.2"})
            run("relocated-contract-build", [sys.executable, "-B", str(sdk / "scripts/tests/relocated_contract_build.py"),
                "--sdk", str(consumer_sdk), "--builder", str(builder),
                "--out", str(application_evidence / "relocated-contract-build")], sdk, environment=guest)

        def revenue_hub():
            run = application_runner("applications-revenue-hub", cargo_target / "revenue-hub")
            consumer_sdk = consumer_copy("consumer-sdk-revenue-hub")
            name = "revenue-hub"
            command = ["bash", str(consumer_sdk / "examples" / name / "scripts/check.sh"),
                "--builder", str(builder), "--stand", str(stand), "--profile", str(profile),
                "--out", str(application_evidence / name)]
            command.extend(("--optimizer", str(optimizer)))
            run(name + "-application-checks", command, consumer_sdk, environment=guest)
            run(name + "-journey-1.2", [sys.executable, "-B",
                str(consumer_sdk / "examples" / name / "scripts/e2e.py"), "--sdk", str(consumer_sdk),
                "--output", str(application_evidence / "revenue-hub-1.2.json")], consumer_sdk,
                environment={**guest, "AVM_VERSION": "1.2"})

        def remaining_applications():
            run = application_runner("applications-tail", cargo_target / "tail")
            consumer_sdk = consumer_copy("consumer-sdk-tail")
            application_environment = guest.copy()
            application_environment.update(AVM_CONTRACT_BUILD=str(builder), AVM_LOCAL_STAND=str(stand),
                                           AVM_WASMTIME_PROFILE=str(profile),
                                           AVM_EVIDENCE_DIR=str(application_evidence / "vesting-streams"))
            run("vesting-streams-application-checks", ["bash",
                str(consumer_sdk / "examples/vesting-streams/scripts/check.sh"), str(consumer_sdk), str(optimizer)],
                consumer_sdk, environment=application_environment)
            run("vesting-streams-application-checks-1.2", ["bash",
                str(consumer_sdk / "examples/vesting-streams/scripts/check.sh"), str(consumer_sdk), str(optimizer)],
                consumer_sdk, environment={**application_environment, "AVM_VERSION": "1.2",
                                           "AVM_EVIDENCE_DIR": str(application_evidence / "vesting-streams-1.2")})
            application_environment.update(AVM_TOKEN_WORK=str(application_evidence / "fungible-token"),
                                           PROVENANCE_OUT=str(application_evidence / "factory-child-provenance"), PROVENANCE_KEEP="1")
            run("wallet-application-checks", ["bash",
                str(consumer_sdk / "examples/wallet/stand-e2e.sh")], consumer_sdk,
                environment={**application_environment, "AVM_WALLET_WORK": str(application_evidence / "wallet")})
            run("wallet-application-checks-1.2", ["bash",
                str(consumer_sdk / "examples/wallet/stand-e2e.sh")], consumer_sdk,
                environment={**application_environment, "AVM_VERSION": "1.2",
                             "AVM_WALLET_WORK": str(application_evidence / "wallet-1.2")})
            run("fungible-token-application-checks", ["bash",
                str(consumer_sdk / "examples/fungible-token/stand-e2e.sh")], consumer_sdk,
                environment=application_environment)
            run("fungible-token-application-checks-1.2", ["bash",
                str(consumer_sdk / "examples/fungible-token/stand-e2e.sh")], consumer_sdk,
                environment={**application_environment, "AVM_VERSION": "1.2",
                             "AVM_TOKEN_WORK": str(application_evidence / "fungible-token-1.2")})
            run("factory-child-provenance-application-checks", ["bash",
                str(consumer_sdk / "examples/factory-child-provenance/prove.sh")], consumer_sdk,
                environment=application_environment)
            run("factory-child-provenance-application-checks-1.2", ["bash",
                str(consumer_sdk / "examples/factory-child-provenance/prove.sh")], consumer_sdk,
                environment={**application_environment, "AVM_VERSION": "1.2"})

        run_groups((tools_and_bounty, revenue_hub, remaining_applications))

    engine = {}

    def engine_qualification():
        cargo_target = target_for("engine")
        run = runner("engine", cargo_target)
        # Inspect and compile the actual node graph. Separately run
        # the owner assertions with the exact same compiled Wasmtime feature set.
        tree = ["cargo", "tree", "--locked", "--offline", "--edges", "normal,build",
                "--prefix", "none", "--format", "{p}|{f}"]
        sdk_features = tree_engine_features(run("sdk-engine-graph", tree + ["-p", "avm-contract-build", "-p", "avm-test-harness"]))
        node_features = tree_engine_features(run("node-engine-graph", tree + ["-p", "node"]))
        profile = parse_profile((source / "specs/avm-vm/wasmtime-release-profile.v1").read_bytes())
        required_features = set(profile["wasmtime_required_features"].split(","))
        for features in (sdk_features, node_features):
            require(required_features <= set(features) and "component-model-async" not in features,
                    "unqualified Wasmtime build capability")
        node_build = run("node-release-compiler-artifacts", ["cargo", "build", "--locked", "--offline",
                         "--release", "--message-format=json", "-vv", "-p", "node", "--bin", "node"])
        require(compiled_engine_features(node_build) == node_features,
                "actual node build differs from its resolved graph")
        for package in ("avm-wasm-code", "avm-wasm-executor"):
            text = run(package + "-node-engine-features", ["cargo", "test", "--locked", "--offline",
                       "--release", "--message-format=json", "-p", package,
                       "--lib", "--", "--test-threads=1"], tests=True)
            require(compiled_engine_features(text) == node_features,
                    "node feature assertions ran under a different engine build graph")
        engine["sdk_wasmtime_features"] = sdk_features
        engine["node_wasmtime_features"] = node_features

    def end_to_end():
        test = tester(runner("e2e", target_for("e2e")))
        test("avm-test-harness", ["--test", "e2e_standard_contract_stand"], ["e2e_standard_contract_stand"], release=True)
        test("avm-test-harness", ["--test", "e2e_deploy_upgrade_and_code_lifecycle"], release=True)

    errors = []

    def guarded(group):
        try:
            group()
        except BaseException as error:  # a failed require() in a group thread
            failed.set()
            with lock:
                errors.append(f"{group.__name__}: {error}")

    def run_groups(groups):
        if args.serial:
            for group in groups:
                if failed.is_set():
                    break
                guarded(group)
        else:
            threads = [threading.Thread(target=guarded, args=(group,), name=group.__name__)
                       for group in groups]
            for thread in threads:
                thread.start()
            for thread in threads:
                thread.join()

    if args.serial:
        run_groups((checks_and_sdk, runtime_unit_and_executor, applications))
        debug_target = target_for("debug")
        if debug_target.is_dir():
            shutil.rmtree(debug_target)
        run_groups((end_to_end, engine_qualification))
    else:
        run_groups((checks_and_sdk, runtime_unit_and_executor, applications, engine_qualification, end_to_end))
    require(not errors, "gate groups failed: " + "; ".join(errors))
    # Repeat every application gate with tools compiled in the actual node graph.
    # The SDK and node executions retain separate consumer copies and evidence.
    applications(node_graph=True)
    require(not errors, "node example gates failed: " + "; ".join(errors))
    for relative in ("signature-verifier/result.json",):
        sdk_result = json.loads((evidence / "stand-examples" / relative).read_text())
        node_result = json.loads((evidence / "node-examples" / relative).read_text())
        normalize = lambda result: [(item["payload_bytes"], item["receipt"]["charged_shells"])
                                    for item in result["outcomes"]]
        require(normalize(sdk_result) == normalize(node_result), "crypto SDK/node charges differ")
    burner = [json.loads((evidence / examples / "ecc-burner/result.json").read_text())["outcomes"]
              for examples in ("stand-examples", "node-examples")]
    require(burner[0] == burner[1], "burn SDK/node outcomes differ")
    fuel_runs = [evidence / group / "guest-input-fuel" for group in ("stand-examples", "node-examples")]
    require(json.loads((fuel_runs[0] / "result.json").read_text()) ==
            json.loads((fuel_runs[1] / "result.json").read_text()), "input SDK/node FUEL differs")
    calls = sorted(fuel_runs[0].glob("grow-*.stdout")) + sorted(fuel_runs[0].glob("probe-*.stdout"))
    require(calls, "no input fixture calls")
    for call in calls:
        outcomes = []
        for run in fuel_runs:
            reply = json.loads((run / call.name).read_text())
            owner = json.loads((run / "init.stdout").read_text())["identities"]["user"]
            require(reply["raw_state"].startswith(owner), f"input owner changed in {call.name}")
            # Each stand creates its own user. The first call returns the whole state.
            output = reply["raw_executor_output"]
            if call == calls[0]:
                require(owner in output, "first growth did not return the owner")
                output = output.replace(owner, "<owner>", 1)
            outcomes.append((reply["status"], reply["result"], output,
                             reply["events"], reply["raw_state"][len(owner):],
                             reply["receipt"]["charged_shells"]))
        require(outcomes[0] == outcomes[1], f"input SDK/node outcomes differ in {call.name}")
    sdk_features = engine["sdk_wasmtime_features"]
    node_features = engine["node_wasmtime_features"]
    require(compiled_engine_features((evidence / "avm-wasm-code-lib.log").read_text()) == sdk_features,
            "SDK graph differs from its executed engine assertions")
    result["engine_qualification"] = {"sdk_wasmtime_features": sdk_features,
                                      "node_wasmtime_features": node_features,
                                      "profile_sha256": file_digest(source / "specs/avm-vm/wasmtime-release-profile.v1")}
    clean(source)
    clean(sdk)
    require(head(source) == result["source_commit"] and head(sdk) == result["sdk_commit"], "source changed during gates")
    if serial_workspace is not None:
        serial_workspace.cleanup()
    require_example_gates(sdk, {gate["name"] for gate in result["gates"] if gate["passed"]})
    result["passed"] = True
    (evidence / "gates.json").write_text(json.dumps(result, indent=2) + "\n")
    print(json.dumps({"passed": True, "gates": len(result["gates"]), "evidence": str(evidence)}))


if __name__ == "__main__":
    main()
