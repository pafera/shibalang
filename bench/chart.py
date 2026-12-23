#!/usr/bin/env python3
"""Draw the README's benchmark chart. The numbers are from docs/benchmarks.md.

  python3 bench/chart.py      writes docs/img/benchmarks-light.svg and -dark.svg
"""
from pathlib import Path

PORTS = ("File server", "Terminal CLI", "Coding agent", "fd", "ripgrep")
# (title, unit, [(row, shiba, Rust)])
PANELS = [
    ("Rebuild after a one-line edit", "CPU seconds", list(zip(PORTS, (2.2, 4.4, 5.6, 3.5, 2.9), (163, 139, 403, 17.1, 21.8)))),
    ("Clean build", "CPU seconds", list(zip(PORTS, (46, 115, 246, 3.7, 3.1), (335, 383, 666, 48, 43)))),
    ("Program size", "MB", list(zip(PORTS, (6.0, 1.8, 17.2, 0.9, 0.8), (19.5, 5.0, 31.8, 3.0, 3.1)))),
    ("File server memory", "peak MiB under load",
     [("Listing files", 44, 312), ("Downloads", 44, 312), ("Search", 59, 313)]),
    ("fd: walk 200,000 files", "CPU seconds",
     [(".gitignore on", 2.49, 2.56), ("All files", 1.94, 2.25), ("One thread", 1.41, 1.84)]),
    ("ripgrep: search a source tree", "CPU seconds",
     [("Plain text", 0.63, 0.90), ("Regex", 0.67, 1.02), ("Ignore case", 1.78, 0.73)]),
]
THEMES = {
    "light": dict(bg="#ffffff", ink="#191919", dim="#666666", line="#d9d9d9", shiba="#257de0", rust="#f47230"),
    "dark": dict(bg="#191919", ink="#efefef", dim="#9c9c9c", line="#3d3d3d", shiba="#338ced", rust="#e76624"),
}
W, PANEL_W, TOP, LABEL, BAR = 880, 420, 52, 96, 14


def bar(x, y, w, fill):
    """A bar, square at the baseline and rounded at its end."""
    r = min(4, w / 2)
    return (f'<path fill="{fill}" d="M{x} {y}h{w - r:.1f}q{r:.1f} 0 {r:.1f} {r:.1f}v{BAR - 2 * r:.1f}'
            f'q0 {r:.1f} -{r:.1f} {r:.1f}h-{w - r:.1f}z"/>')


def text(x, y, body, fill, size=13, anchor="start", weight=400):
    return (f'<text x="{x:.1f}" y="{y:.1f}" fill="{fill}" font-size="{size}" '
            f'text-anchor="{anchor}" font-weight="{weight}">{body}</text>')


def draw(c):
    # Two panels in a row; a row is as high as the longer one.
    tops, height = [], TOP
    for i in range(0, len(PANELS), 2):
        tops.append(height)
        height += 56 + 50 * max(len(rows) for _, _, rows in PANELS[i:i + 2])
    alt = "; ".join(f"{t} ({u}): " + ", ".join(f"{n} {s} against {r}" for n, s, r in rows) for t, u, rows in PANELS)
    out = [
        f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {W} {height}" width="{W}" height="{height}" role="img" '
        'font-family="-apple-system,BlinkMacSystemFont,\'Segoe UI\',Helvetica,Arial,sans-serif">',
        f"<title>shiba against Rust, shorter is better. {alt}</title>",
        f'<rect width="{W}" height="{height}" rx="8" fill="{c["bg"]}"/>',
        f'<rect x="20" y="17" width="12" height="12" rx="3" fill="{c["shiba"]}"/>', text(38, 28, "shiba", c["ink"], 14, weight=600),
        f'<rect x="92" y="17" width="12" height="12" rx="3" fill="{c["rust"]}"/>', text(110, 28, "Rust", c["ink"], 14, weight=600),
        text(W - 20, 28, "Shorter bars are better", c["dim"], anchor="end"),
    ]
    for i, (title, unit, rows) in enumerate(PANELS):
        x, y = 20 + (i % 2) * (PANEL_W + 20), tops[i // 2]
        base, room = x + LABEL, PANEL_W - LABEL - 60
        most = max(max(s, r) for _, s, r in rows)
        out.append(f'<text x="{x}" y="{y + 16}" fill="{c["ink"]}" font-size="15" font-weight="600">{title}'
                   f'<tspan fill="{c["dim"]}" font-size="13" font-weight="400" dx="8">{unit}</tspan></text>')
        for j, (name, shiba, rust) in enumerate(rows):
            top = y + 34 + j * 50
            out.append(text(base - 10, top + BAR + 6, name, c["ink"], anchor="end"))
            for k, (value, who) in enumerate(((shiba, "shiba"), (rust, "rust"))):
                w, at = max(2, value / most * room), top + k * (BAR + 2)
                out += [bar(base, at, w, c[who]), text(base + w + 6, at + 11.5, f"{value:.0f}" if value >= 20 else f"{value:.1f}" if most > 5 else f"{value:.2f}", c["ink"], 12)]
        out.append(f'<path stroke="{c["line"]}" d="M{base - .5} {y + 28}v{len(rows) * 50 - 6}"/>')
    return "\n".join(out) + "\n</svg>\n"


if __name__ == "__main__":
    folder = Path(__file__).resolve().parent.parent / "docs/img"
    for name, colours in THEMES.items():
        (folder / f"benchmarks-{name}.svg").write_text(draw(colours))
