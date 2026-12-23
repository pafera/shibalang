use std::io::BufRead;

struct Node {
    value: i64,
    next: Option<Box<Node>>,
}

fn build(values: &[i64]) -> Option<Box<Node>> {
    let mut head = None;
    for &value in values.iter().rev() {
        head = Some(Box::new(Node { value, next: head }));
    }
    head
}

fn reverse(mut head: Option<Box<Node>>) -> Option<Box<Node>> {
    let mut done = None;
    while let Some(mut node) = head {
        head = node.next.take();
        node.next = done;
        done = Some(node);
    }
    done
}

fn render(head: &Option<Box<Node>>) -> String {
    let mut parts = Vec::new();
    let mut cur = head;
    while let Some(node) = cur {
        parts.push(node.value.to_string());
        cur = &node.next;
    }
    if parts.is_empty() { "empty".to_string() } else { parts.join(" -> ") }
}

fn main() {
    for line in std::io::stdin().lock().lines() {
        let line = line.unwrap();
        let values: Vec<i64> = line.split_whitespace().map(|w| w.parse().unwrap()).collect();
        let list = build(&values);
        println!("list: {}", render(&list));
        let list = reverse(list);
        println!("reversed: {}", render(&list));
        let (mut len, mut sum) = (0, 0);
        let mut cur = &list;
        while let Some(node) = cur {
            len += 1;
            sum += node.value;
            cur = &node.next;
        }
        println!("len {len} sum {sum}");
    }
}
