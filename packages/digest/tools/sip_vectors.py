#!/usr/bin/env python3
"""Write packages/digest/tests/sip_vectors.txt from a keys.json file of hash results made with Rust.

usage: python3 -I packages/digest/tools/sip_vectors.py <keys.json>
"""
import json
import sys

cases = json.load(open(sys.argv[1]))["cases"]
out = []
for c in cases:
    fn = c["fn"]
    if fn == "siphash_bytes":
        out.append(f"sip {c['k0']} {c['k1']} {c['msg_hex'] or '-'} {c['sip13']} {c['sip24']}")
    elif fn == "repo_key_for":
        out.append(f"path {c['input'].encode().hex() or '-'} {c['expected']}")
    elif fn == "default_hasher_ops":
        out.append(f"ops {c['expected']} {c['ops']}")
    elif fn == "fnv1a_64":
        pass
open("packages/digest/tests/sip_vectors.txt", "w").write("\n".join(out) + "\n")
