#!/usr/bin/env python3
"""What the canonical spelling costs, in bytes, on a shiba package.

    python3 -I bench/style_cost.py packages/findlite/src packages/regex/src

Not a gate. Three spellings are measured against the Rust one:

- `Option::Some` / `Option::None` / `Result::Ok` / `Result::Err` against
  `Some` / `None` / `Ok` / `Err`;
- a `match` with one arm doing work and an empty other arm, which Rust writes
  as `if let` or `unwrap_or`;
- an explicit `return` at the end of a function body, which Rust writes as a
  bare tail expression.

The counts are exact; the byte savings are the difference between the
canonical text and the Rust spelling of the same token, not the effect on the
file, which a formatter would also change.
"""

import sys
from pathlib import Path

LONG = {
    "Option::Some": "Some",
    "Option::None": "None",
    "Result::Ok": "Ok",
    "Result::Err": "Err",
}


def measure(paths):
    files = 0
    lines = 0
    size = 0
    long_count = 0
    long_lines = 0
    long_line_bytes = 0
    long_saved = 0
    empty_arm_matches = 0
    empty_arm_lines = 0
    empty_arm_bytes = 0
    tail_returns = 0
    tail_return_bytes = 0
    for root in paths:
        for path in sorted(Path(root).rglob("*.shiba")):
            text = path.read_text()
            body = text.splitlines()
            files += 1
            lines += len(body)
            size += len(text)
            stripped = [line.strip() for line in body]
            for index, line in enumerate(body):
                hits = 0
                for long, short in LONG.items():
                    count = line.count(long)
                    if count:
                        hits += count
                        long_saved += count * (len(long) - len(short))
                if hits:
                    long_count += hits
                    long_lines += 1
                    long_line_bytes += len(line) + 1
            # A `match` whose arms are `X => {` … `}` with nothing between,
            # which is Rust's `if let` or `unwrap_or`.
            index = 0
            while index < len(body):
                if stripped[index].startswith("match ") and stripped[index].endswith("{"):
                    depth = 0
                    at = index
                    empty = 0
                    arms = 0
                    span = 0
                    while at < len(body):
                        current = stripped[at]
                        if current.endswith("=> {}"):
                            arms += 1
                            empty += 1
                        elif current.endswith("=> {"):
                            arms += 1
                            span = at
                            if at + 1 < len(body) and stripped[at + 1] == "}":
                                empty += 1
                        depth += current.count("{") - current.count("}")
                        at += 1
                        if depth <= 0 and at > index:
                            break
                    if arms >= 2 and empty >= 1:
                        empty_arm_matches += 1
                        empty_arm_lines += at - index
                        empty_arm_bytes += sum(
                            len(body[line]) + 1 for line in range(index, min(at, len(body)))
                        )
                    index = at
                    continue
                index += 1
            # `return` on the line before a closing brace, at any depth: the
            # tail of a block.
            for index, line in enumerate(body):
                if not stripped[index].startswith("return"):
                    continue
                ahead = index + 1
                while ahead < len(body) and stripped[ahead] == "":
                    ahead += 1
                if ahead < len(body) and stripped[ahead].startswith("}"):
                    tail_returns += 1
                    tail_return_bytes += len(line) + 1
    return {
        "files": files,
        "lines": lines,
        "bytes": size,
        "long_count": long_count,
        "long_lines": long_lines,
        "long_line_bytes": long_line_bytes,
        "long_saved": long_saved,
        "empty_arm_matches": empty_arm_matches,
        "empty_arm_lines": empty_arm_lines,
        "empty_arm_bytes": empty_arm_bytes,
        "tail_returns": tail_returns,
        "tail_return_bytes": tail_return_bytes,
    }


def report(label, m):
    print(f"== {label} ==")
    print(f"  {m['files']} files, {m['lines']} lines, {m['bytes']} bytes")
    print(
        f"  long paths: {m['long_count']} on {m['long_lines']} lines "
        f"({m['long_line_bytes']} bytes); Rust spelling saves {m['long_saved']} bytes"
    )
    print(
        f"  empty-arm matches: {m['empty_arm_matches']} blocks, "
        f"{m['empty_arm_lines']} lines, {m['empty_arm_bytes']} bytes"
    )
    print(
        f"  tail returns: {m['tail_returns']} "
        f"({m['tail_return_bytes']} bytes in those lines; "
        f"{m['tail_returns'] * len('return ')} bytes are the keyword)"
    )
    share = 100.0 * (m["long_line_bytes"] + m["empty_arm_bytes"] + m["tail_return_bytes"]) / m["bytes"]
    print(f"  the three together: {share:.1f}% of the bytes")


def main():
    roots = sys.argv[1:] or ["packages/findlite/src", "packages/regex/src"]
    for root in roots:
        report(root, measure([root]))
    report("both", measure(roots))


if __name__ == "__main__":
    main()
