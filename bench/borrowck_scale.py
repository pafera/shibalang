"""Generate one-body programs that stress borrowck.

usage: python3 bench/borrowck_scale.py SHAPE N > out.shiba
shapes: calls, mutcalls, lets, loops, match
"""
import sys

shape, n = sys.argv[1], int(sys.argv[2])
out = ["fn take(v: &Vec<i64>) -> i64 { v.len() as i64 }",
       "fn bump(v: &mut Vec<i64>) { v.push(1) }", "",
       "fn main() {", "    let mut v: Vec<i64> = Vec::new()", "    let mut t = 0"]
if shape == "calls":
    out += [f"    t += take(&v)" for _ in range(n)]
elif shape == "mutcalls":
    out += [f"    v.push({i})" for i in range(n)]
elif shape == "lets":
    for i in range(n):
        out += [f"    let r{i} = &v", f"    t += r{i}.len() as i64"]
elif shape == "loops":
    for i in range(n):
        out += [f"    for x in v.iter() {{ t += *x + {i} }}"]
elif shape == "match":
    out += ["    let k = v.len() as i64", "    match k {"]
    out += [f"        {i} => {{ t += take(&v) + {i} }}" for i in range(n)]
    out += ["        _ => bump(&mut v)", "    }"]
else:
    sys.exit(f"unknown shape {shape}")
out += ["    println(\"{}\", t)", "}"]
print("\n".join(out))
