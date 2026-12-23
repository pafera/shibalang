# A binary search tree

Read all of standard input: one integer per line.

Insert the integers into a binary search tree in the order they arrive; a value equal to a node's goes to that node's right. Then print

- `inorder:` followed by the in-order traversal on the same line, values separated by single spaces (nothing after the colon when there is no value),
- `depth D`, the number of nodes on the longest root-to-leaf path (0 for an empty tree),
- `nodes N`, how many values were read.

The tree's nodes are `struct Tree { value: i64, left: Option<Box<Tree>>, right: Option<Box<Tree>> }`.

Output nothing else.
