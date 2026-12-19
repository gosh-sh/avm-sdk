#!/usr/bin/env python3
"""Compare normalized local-stand measurements against an opt-in resource budget."""

import argparse
import json
import re
from pathlib import Path


FINGERPRINTS = ("stand_sha256", "profile_sha256")
COUNTS = ("journey_calls", "replay_inputs")
ROLE_COUNTS = ("guest_executions", "declared_max_bytes")
ROLE_METRICS = ("peak_linear_bytes", "max_reported_fuel")
REQUIRED_POLICY = {
    "minimum_memory_headroom_percent",
    "maximum_memory_increase_bytes",
    "maximum_fuel_increase_percent",
}
INPUT_LIMIT = "maximum_input_increase_bytes"


def require(condition, message):
    if not condition:
        raise ValueError(message)


def object_value(value, name):
    require(type(value) is dict, f"{name} must be an object")
    return value


def integer(data, key, minimum=0):
    value = data.get(key)
    require(type(value) is int and value >= minimum, f"{key} must be an integer >= {minimum}")
    return value


def validate_report(report):
    object_value(report, "report")
    require(integer(report, "schema") == 1, "unsupported report schema")
    workload = report.get("workload_id")
    require(isinstance(workload, str) and bool(re.fullmatch(r"[a-zA-Z0-9._:/-]{1,128}", workload)),
            "missing or invalid workload_id")
    for field in FINGERPRINTS:
        value = report.get(field)
        require(isinstance(value, str) and bool(re.fullmatch(r"[0-9a-f]{64}", value)),
                f"invalid {field}")
    for field in COUNTS:
        integer(report, field, minimum=1)
    if "call_methods" in report:
        methods = object_value(report["call_methods"], "call_methods")
        require(bool(methods) and all(isinstance(k, str) and k for k in methods), "invalid call methods")
        require(sum(integer(methods, k, minimum=1) for k in methods) == report["journey_calls"],
                "call_methods do not match journey_calls")
    if "max_decoded_hex_args_bytes" in report:
        integer(report, "max_decoded_hex_args_bytes")
    roles = object_value(report.get("roles"), "roles")
    require(bool(roles), "no measured roles")
    for role, row in roles.items():
        require(bool(re.fullmatch(r"[a-zA-Z0-9._-]{1,80}", role)), "invalid role name")
        object_value(row, role)
        for field in (*ROLE_COUNTS, *ROLE_METRICS):
            integer(row, field, minimum=1)
        require(row["peak_linear_bytes"] <= row["declared_max_bytes"], f"{role}: peak above memory cap")
        if "max_guest_input_bytes" in row:
            integer(row, "max_guest_input_bytes")


def compare(reference, candidate, policy):
    for report in (reference, candidate):
        validate_report(report)
    object_value(policy, "policy")
    require(REQUIRED_POLICY <= policy.keys() <= REQUIRED_POLICY | {INPUT_LIMIT}, "missing or unknown policy fields")
    for field in policy:
        integer(policy, field)
    minimum = policy["minimum_memory_headroom_percent"]
    require(minimum <= 100, "minimum_memory_headroom_percent cannot exceed 100")
    for field in ("workload_id", *FINGERPRINTS, *COUNTS, "call_methods"):
        require(reference.get(field) == candidate.get(field), f"incomparable reports: {field}")
    require(reference["roles"].keys() == candidate["roles"].keys(), "incomparable reports: role set")

    checks = []

    def record(role, metric, actual, bound, relation):
        passed = actual >= bound if relation == ">=" else actual <= bound
        checks.append(dict(role=role, metric=metric, actual=actual, bound=bound,
                           relation=relation, passed=passed))

    if INPUT_LIMIT in policy:
        field = "max_decoded_hex_args_bytes"
        record(None, field, integer(candidate, field), integer(reference, field) + policy[INPUT_LIMIT], "<=")
    for role, new in sorted(candidate["roles"].items()):
        old = reference["roles"][role]
        for field in ROLE_COUNTS:
            require(old[field] == new[field], f"incomparable {role}: {field}")
        cap, peak = new["declared_max_bytes"], new["peak_linear_bytes"]
        record(role, "memory_headroom_percent", 100 * (cap - peak) // cap, minimum, ">=")
        record(role, "peak_linear_bytes", peak,
               old["peak_linear_bytes"] + policy["maximum_memory_increase_bytes"], "<=")
        record(role, "max_reported_fuel", new["max_reported_fuel"],
               old["max_reported_fuel"] * (100 + policy["maximum_fuel_increase_percent"]) // 100, "<=")
        if INPUT_LIMIT in policy:
            field = "max_guest_input_bytes"
            record(role, field, integer(new, field), integer(old, field) + policy[INPUT_LIMIT], "<=")
    return checks


def unique_object(items):
    result = {}
    for key, value in items:
        require(key not in result, "duplicate JSON key")
        result[key] = value
    return result


def invalid_constant(_value):
    raise ValueError("non-finite JSON value")


INPUT_BYTE_LIMIT = 1024 * 1024


def read(path):
    require(path.is_file(), f"not a regular input file: {path.name}")
    with path.open("rb") as stream:
        raw = stream.read(INPUT_BYTE_LIMIT + 1)
    require(len(raw) <= INPUT_BYTE_LIMIT, f"input exceeds 1 MiB: {path.name}")
    return json.loads(raw.decode("utf-8"), object_pairs_hook=unique_object,
                      parse_constant=invalid_constant)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--reference", type=Path, required=True)
    parser.add_argument("--candidate", type=Path, required=True)
    parser.add_argument("--policy", type=Path, required=True)
    args = parser.parse_args()
    try:
        checks = compare(read(args.reference), read(args.candidate), read(args.policy))
    except (OSError, ValueError, RecursionError) as error:
        print(json.dumps({"status": "INCONCLUSIVE", "reason": str(error)}))
        return 2
    passed = all(row["passed"] for row in checks)
    print(json.dumps({"status": "PASS" if passed else "FAIL", "checks": checks}, indent=2))
    return 0 if passed else 1


if __name__ == "__main__":
    raise SystemExit(main())
