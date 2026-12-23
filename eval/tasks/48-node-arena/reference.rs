use std::io::BufRead;

struct Node {
    value: i64,
    parent: Option<usize>,
    children: Vec<usize>,
}

struct Arena {
    nodes: Vec<Node>,
}

impl Arena {
    fn node_mut(&mut self, id: usize) -> &mut Node {
        &mut self.nodes[id]
    }

    fn add(&mut self, parent: Option<usize>, value: i64) {
        let id = self.nodes.len();
        self.nodes.push(Node {
            value,
            parent,
            children: Vec::new(),
        });
        if let Some(p) = parent {
            self.node_mut(p).children.push(id);
        }
    }

    fn bump(&mut self, id: usize, d: i64) {
        let mut stack = vec![id];
        while let Some(n) = stack.pop() {
            let node = self.node_mut(n);
            node.value += d;
            stack.extend(node.children.iter().copied());
        }
    }

    fn up(&mut self, id: usize) {
        if self.nodes[id].children.is_empty() {
            return;
        }
        let total: i64 = self.nodes[id]
            .children
            .iter()
            .map(|&c| self.nodes[c].value)
            .sum();
        self.node_mut(id).value = total;
    }
}

fn main() {
    let mut arena = Arena { nodes: Vec::new() };
    for line in std::io::stdin().lock().lines() {
        let line = line.unwrap();
        let w: Vec<&str> = line.split_whitespace().collect();
        match w[0] {
            "add" => {
                let parent = if w[1] == "-" {
                    None
                } else {
                    Some(w[1].parse().unwrap())
                };
                arena.add(parent, w[2].parse().unwrap());
            }
            "bump" => arena.bump(w[1].parse().unwrap(), w[2].parse().unwrap()),
            _ => arena.up(w[1].parse().unwrap()),
        }
    }
    for (id, n) in arena.nodes.iter().enumerate() {
        let parent = n.parent.map_or("-".to_string(), |p| p.to_string());
        println!(
            "{id} parent={parent} value={} children={:?}",
            n.value, n.children
        );
    }
}
