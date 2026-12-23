# Reverse a Box linked list

Define a singly linked list whose nodes each own the next node through a heap pointer (`Option<Box<Node>>` or the language's equivalent): a node holds a signed 64-bit value and its optional successor.

Read standard input line by line until end of input. Each line holds zero or more integers separated by single spaces. For each line:

1. Build a list holding the integers in input order.
2. Print `list: ` followed by the values joined by ` -> `, or `list: empty` if there are none.
3. Reverse the list in place by relinking its existing nodes: do not allocate new nodes and do not copy the values into another collection.
4. Print `reversed: ` and the reversed list in the same format.
5. Print `len N sum S`, the number of nodes and the sum of their values, computed by walking the reversed list.

Output nothing else.
