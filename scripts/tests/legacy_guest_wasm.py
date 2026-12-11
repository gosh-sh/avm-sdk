#!/usr/bin/env python3
"""Check that the legacy mint and burn exports reproduce their SDK 0.7.0 WASM."""

import argparse
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import tempfile

PROJECTS = ("scripts/tests/fixtures/legacy-mint", "examples/ecc-burner")


def check_guests(sdk, builder, output):
    output.mkdir(parents=True, exist_ok=False)
    hashes = {}
    with tempfile.TemporaryDirectory(prefix="avm-legacy-guests-") as directory:
        root = Path(directory)
        for name in ("Cargo.toml", "LICENSE.md"):
            shutil.copyfile(sdk / name, root / name)
        for name in ("crates/avm-contract-sdk", *PROJECTS):
            shutil.copytree(sdk / name, root / name, ignore=shutil.ignore_patterns("target"))
        for name in PROJECTS:
            project = root / name
            label = project.name
            with (output / (label + ".log")).open("w") as log:
                subprocess.run(
                    [builder, "build", "--manifest-path", str(project / "Cargo.toml")],
                    cwd=project, stdout=log, stderr=subprocess.STDOUT, check=True,
                )
            wasm = (project / "target/avm/contract.wasm").read_bytes()
            (output / (label + ".wasm")).write_bytes(wasm)
            hashes[name] = hashlib.sha256(wasm).hexdigest()
    return hashes


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("sdk", "builder", "output"):
        parser.add_argument("--" + name, type=lambda path: Path(path).resolve(), required=True)
    args = parser.parse_args()
    expected = json.loads(Path(__file__).with_name("legacy-guest-wasm-0.7.0.json").read_text())
    actual = check_guests(args.sdk, args.builder, args.output)
    (args.output / "wasm-sha256.json").write_text(json.dumps(actual, indent=2) + "\n")
    mismatches = [name for name in PROJECTS if expected[name] != actual[name]]
    if mismatches:
        raise SystemExit("\n".join(
            f"{name}: expected SDK 0.7.0 WASM {expected[name]}, built {actual[name]}"
            for name in mismatches
        ))
    print(json.dumps({"passed": True, "wasm_sha256": actual}))


if __name__ == "__main__":
    main()
