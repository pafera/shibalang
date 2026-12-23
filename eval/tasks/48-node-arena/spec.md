# An arena of nodes addressed by index

Keep every node of a forest in one `Vec<Node>` (the arena) and refer to nodes by `usize` index, never by reference or `Rc`. A `Node` has a `value: i64`, a `parent: Option<usize>` and a `children: Vec<usize>`. Give the arena a method `node_mut(&mut self, id: usize) -> &mut Node`, and make every update go through it.

Read standard input line by line. Each line is one command:

- `add P V` — add a node with value `V` whose parent is node `P`, or a root when `P` is `-`; its id is the number of nodes before it (ids start at 0);
- `bump ID D` — add `D` to the value of node `ID` and of every node below it;
- `up ID` — set the value of node `ID` to the sum of its children's values (leave it alone when it has no children).

Commands are valid. After the last line print one line per node in id order: `ID parent=P value=V children=[C1, C2]`, where `P` is the parent id or `-`, and the children list is printed as `{:?}` prints a `Vec<usize>`.

Output nothing else.
