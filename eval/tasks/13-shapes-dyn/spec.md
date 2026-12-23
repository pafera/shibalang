# Shapes through a trait

Define a shape trait (or interface) with methods for a shape's name, area and perimeter, implement it for circles, rectangles and triangles, and keep the parsed shapes in one list of trait objects (`dyn`).

Read standard input line by line until end of input. Each line is one of:

- `circle R` — a circle of radius `R`;
- `rect W H` — a rectangle of width `W` and height `H`;
- `triangle A B C` — a triangle with side lengths `A`, `B`, `C` (always a valid triangle).

The numbers are decimal floating-point values. Use `pi = 3.141592653589793`; a triangle's area is Heron's formula `sqrt(s(s-a)(s-b)(s-c))` with `s = (a+b+c)/2`.

Process the lines in order. A shape line prints `NAME area=A perimeter=P`, where `NAME` is `circle`, `rect` or `triangle` and both numbers have exactly 2 digits after the decimal point. Any other line prints `skipped: LINE` (the whole line as read) and adds no shape. After all input, print:

- `total area=T` (2 decimals), the sum of the areas;
- `largest: NAME` — the name of the shape with the largest area, the earliest one on a tie; if there are no shapes print `largest: none`;
- `by area: N1 N2 ...` — the shape names sorted by area from largest to smallest, ties keeping input order, separated by single spaces.

Output nothing else.
