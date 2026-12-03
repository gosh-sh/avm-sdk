#!/usr/bin/env python3
"""Verify the exact executable/profile/guest interface used by this branch."""
import hashlib,json,sys
from pathlib import Path
root=Path(__file__).resolve().parents[1];sdk=Path(sys.argv[1]).resolve()
manifest=json.loads((sdk/'BUILD-MANIFEST.json').read_text())
assert manifest['bundle_version']=='0.6.7' and manifest['sdk_commit']=='6adc85f1ff3764e5735e14426f5ffd2b21a8deb2','Use the pinned SDK 0.6.7 release'
pins=json.loads((root/'scripts/sdk067-pins.json').read_text())
guest=root/('../../crates/avm-contract-sdk')
for path,expected in pins.items():
 actual=hashlib.sha256((sdk/path).read_bytes()).hexdigest();assert actual==expected,'Release file mismatch: '+path
 if path.startswith('crates/avm-contract-sdk/src/'):
  relative=path.removeprefix('crates/avm-contract-sdk/')
  assert hashlib.sha256((guest/relative).read_bytes()).hexdigest()==expected,'Vendored guest source mismatch: '+relative
print('PASS: SDK 0.6.7 executable, profile and exact guest-source pins')
