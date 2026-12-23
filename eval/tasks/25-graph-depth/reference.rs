use std::cell::RefCell;
use std::io::{self, BufRead};
use std::rc::Rc;

struct Node {
    name: String,
    up: Option<Rc<RefCell<Node>>>,
}

fn depth(node: &Rc<RefCell<Node>>) -> usize {
    let mut steps = 0;
    let mut current: Option<Rc<RefCell<Node>>> = node.borrow().up.clone();
    while let Some(up) = current {
        steps += 1;
        current = up.borrow().up.clone();
    }
    steps
}

fn main() {
    let mut nodes: Vec<Rc<RefCell<Node>>> = Vec::new();
    let mut previous: Option<Rc<RefCell<Node>>> = None;
    for line in io::stdin().lock().lines() {
        let text = line.unwrap();
        let node = Rc::new(RefCell::new(Node {
            name: text.clone(),
            up: previous.clone(),
        }));
        previous = Some(Rc::clone(&node));
        nodes.push(node);
    }
    for node in &nodes {
        println!("{} {}", node.borrow().name, depth(node));
    }
}
