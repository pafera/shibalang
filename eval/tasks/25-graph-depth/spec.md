# A parent chain of shared nodes

Read all of standard input. Each line holds one node's name; the first line is the root and each later line is a child of the line before it.

Print one line per node, in input order: `name depth`, where the root's depth is 0 and a child's is its parent's depth plus 1.

The nodes must be shared: each is an `Rc<RefCell<Node>>` where `struct Node { name: String, parent: Option<Rc<RefCell<Node>>> }`, so a node is reachable from both the list of all nodes and its children.

Output nothing else.
