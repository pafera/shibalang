use std::io::{self, BufRead};

struct Tree {
    value: i64,
    left: Option<Box<Tree>>,
    right: Option<Box<Tree>>,
}

fn insert(tree: Option<Box<Tree>>, value: i64) -> Option<Box<Tree>> {
    match tree {
        Some(mut node) => {
            if value < node.value {
                node.left = insert(node.left.take(), value);
            } else {
                node.right = insert(node.right.take(), value);
            }
            Some(node)
        }
        None => Some(Box::new(Tree {
            value,
            left: None,
            right: None,
        })),
    }
}

fn walk(tree: &Option<Box<Tree>>, out: &mut Vec<i64>) {
    if let Some(node) = tree {
        walk(&node.left, out);
        out.push(node.value);
        walk(&node.right, out);
    }
}

fn depth(tree: &Option<Box<Tree>>) -> usize {
    match tree {
        Some(node) => depth(&node.left).max(depth(&node.right)) + 1,
        None => 0,
    }
}

fn main() {
    let mut root: Option<Box<Tree>> = None;
    let mut count = 0;
    for line in io::stdin().lock().lines() {
        let text = line.unwrap();
        let value = text.trim().parse::<i64>().unwrap();
        root = insert(root, value);
        count += 1;
    }
    let mut values: Vec<i64> = Vec::new();
    walk(&root, &mut values);
    let parts: Vec<String> = values.iter().map(|v| v.to_string()).collect();
    println!("inorder: {}", parts.join(" "));
    println!("depth {}", depth(&root));
    println!("nodes {}", count);
}
