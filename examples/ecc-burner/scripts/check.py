"""Builds the ECC burner, deploys it on a fresh local stand funded with SHELL,
ECC 1 and ECC 7, and checks its burns: a successful burn of three currencies,
a burn above the balance and a burn of a currency the account does not hold
(status 56, nothing burned, state kept), a burn over the currency count limit
(status 44), a contract failure (status 1900), the burn of a whole balance
(the entry stays with amount 0) and replay."""

from pathlib import Path
import argparse
import json
import os
import subprocess

parser = argparse.ArgumentParser()
for name in ("builder", "stand", "profile", "out"):
    parser.add_argument("--" + name, required=True, type=Path)
parser.add_argument("--avm-version", choices=("1.1", "1.2"), default="1.1")
args = parser.parse_args()
project = Path(__file__).resolve().parents[1]
root = args.out.resolve()
root.mkdir(parents=True, exist_ok=False)
tool = str(args.stand.resolve())
common = ["--avm-version", args.avm_version, "--state", str(root / "developer.state"), "--wasmtime-profile", str(args.profile.resolve())]

environment = os.environ.copy()
environment["RUSTUP_TOOLCHAIN"] = "1.99.1"
for name, program in (("CARGO", "cargo"), ("RUSTC", "rustc")):
    environment[name] = subprocess.check_output(
        ["rustup", "which", "--toolchain", "1.99.1", program], text=True).strip()
with (root / "build.log").open("w") as log:
    subprocess.run([str(args.builder.resolve()), "build", "--manifest-path", str(project / "Cargo.toml")],
                   env=environment, stdout=log, stderr=subprocess.STDOUT, check=True)

counter = 0


def run(command, *options, exit_code=0):
    global counter
    result = subprocess.run([tool, command, *common, *map(str, options)], capture_output=True, text=True)
    (root / f"{counter:02d}-{command}.json").write_text(result.stdout)
    (root / f"{counter:02d}-{command}.stderr").write_text(result.stderr)
    counter += 1
    assert result.returncode == exit_code, (command, result.returncode, result.stdout[-1600:], result.stderr[-600:])
    return json.loads(result.stdout)


SHELL, NACKL, ECC = 2, 1, 7
# In base units, enough under the fees of AVM 1.1 and of 1.2: 100,000 SHELL for
# the account and 10 SHELL for the FUEL of an external message.
ACCOUNT_FUNDING = 100_000_000_000_000
EXTERNAL_FUEL = 10_000_000_000
FUNDED = {NACKL: 5000, ECC: 900}
init = run("init", "--dapp-id", "19" * 32)
owner = init["identities"]["user"]
artifacts = project / "target/avm"
time = 1800000000
deploy = ["--wasm", artifacts / "contract.wasm", "--acab", artifacts / "contract.acab",
          "--descriptor", artifacts / "contract.descriptor", "--salt-hex", "6275726e",
          "--init-json", "null", "--owner-id", owner, "--block-time", time, "--created-at", time,
          "--expire-at", time + 3600, "--fuel-fee-shells", EXTERNAL_FUEL]
address = run("deploy", *deploy, "--quote-address")["address"]
run("fund-user", "--address", address, "--shells", ACCOUNT_FUNDING,
    "--extra-currencies", ",".join(f"{currency}:{amount}" for currency, amount in sorted(FUNDED.items())))
run("deploy", *deploy)
assert run("inspect", "--account", address)["raw_state"] == owner


def amounts_hex(entries):
    return "".join(currency.to_bytes(4, "little").hex() + amount.to_bytes(16, "little").hex()
                   for currency, amount in entries)


def balances(raw_state):
    """The balance entries after the owner key, by currency id."""
    assert raw_state.startswith(owner), raw_state
    entries = bytes.fromhex(raw_state[len(owner):])
    assert len(entries) % 20 == 0, raw_state
    return {int.from_bytes(entries[at:at + 4], "little"): int.from_bytes(entries[at + 4:at + 20], "little")
            for at in range(0, len(entries), 20)}


def burn(entries, exit_code=0):
    global time
    time += 10
    return run("call", "--address", address, "--method", "burner.burn",
               "--args-json", json.dumps("0x" + amounts_hex(entries)), "--identity", "user",
               "--extra-currencies", "", "--block-time", time, "--created-at", time,
               "--expire-at", time + 3600, "--fuel-fee-shells", EXTERNAL_FUEL, exit_code=exit_code)


def state():
    return run("inspect", "--account", address)["raw_state"]


outcomes = []


def record(name, value):
    """What the SDK and the node graph must agree on; the owner key differs per stand."""
    raw_state = value.get("raw_state")
    outcomes.append({"name": name, "status_code": value.get("status_code"),
                     "balances": balances(raw_state) if raw_state else None,
                     "charged_shells": value["receipt"]["charged_shells"]})


# Three currencies burn in one call: the owner sees each balance less its burn.
value = burn([(NACKL, 1200), (SHELL, 7000), (ECC, 300)])
record("burn-three", value)
after = balances(value["raw_state"])
assert after[NACKL] == FUNDED[NACKL] - 1200 and after[ECC] == FUNDED[ECC] - 300, after
assert state() == value["raw_state"]

# Above the balance, or a currency the account does not hold: status 56,
# nothing burned, the state kept.
kept = state()
for name, entries in (("burn-above-balance", [(ECC, FUNDED[ECC] - 300 + 1)]),
                      ("burn-not-held", [(9, 1)]),
                      ("burn-one-above-balance", [(NACKL, 1), (ECC, FUNDED[ECC])])):
    failed = burn(entries, exit_code=2)
    assert failed["error"] == "execution_failed" and failed["status_code"] == 56, failed
    record(name, failed)
    assert state() == kept, name

# The local stand configuration allows eight currency entries per burn.
failed = burn([(currency, 1) for currency in range(9)], exit_code=2)
assert failed["error"] == "execution_failed" and failed["status_code"] == 44, failed
record("burn-over-currency-limit", failed)
assert state() == kept

# A contract failure burns nothing: unsorted ids are invalid input.
failed = burn([(ECC, 1), (NACKL, 1)], exit_code=2)
assert failed["error"] == "execution_failed" and failed["status_code"] == 1900, failed
record("burn-invalid-input", failed)
assert state() == kept

# An empty list records the balance: the failed calls burned nothing.
value = burn([])
record("burn-nothing", value)
assert {currency: amount for currency, amount in balances(value["raw_state"]).items() if currency != SHELL} \
    == {NACKL: FUNDED[NACKL] - 1200, ECC: FUNDED[ECC] - 300}, value["raw_state"]

# The whole balance of a currency: its entry stays with amount 0.
value = burn([(NACKL, FUNDED[NACKL] - 1200)])
record("burn-whole-balance", value)
assert balances(value["raw_state"])[NACKL] == 0, value["raw_state"]
value = burn([])
record("burn-nothing-after-whole", value)
assert balances(value["raw_state"])[NACKL] == 0, value["raw_state"]

before = run("inspect")
run("replay")
assert run("inspect") == before, "replay changed final visible state"
summary = {"passed": True, "label": "ecc-burner", "wasm_bytes": (artifacts / "contract.wasm").stat().st_size,
           "replay_verified": True, "outcomes": outcomes}
(root / "result.json").write_text(json.dumps(summary, indent=2) + "\n")
print(json.dumps({"passed": True, "label": "ecc-burner", "calls": len(outcomes), "replay_identical": True}))
