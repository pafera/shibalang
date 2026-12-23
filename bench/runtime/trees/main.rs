struct Node {
    left: Option<Box<Node>>,
    right: Option<Box<Node>>,
}

fn make(depth: i64) -> Option<Box<Node>> {
    if depth == 0 {
        return Some(Box::new(Node {
            left: None,
            right: None,
        }));
    }
    Some(Box::new(Node {
        left: make(depth - 1),
        right: make(depth - 1),
    }))
}

fn count(tree: &Option<Box<Node>>) -> i64 {
    match tree {
        Some(node) => 1 + count(&node.left) + count(&node.right),
        None => 0,
    }
}

fn main() {
    let mut total: i64 = 0;
    for depth in 1..24 {
        let tree = make(depth);
        total += count(&tree);
    }
    println!("nodes {}", total);
}
