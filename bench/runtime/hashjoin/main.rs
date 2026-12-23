use std::collections::HashMap;

struct Customer {
    name: String,
    region: usize,
}

struct Order {
    customer: String,
    amount: i64,
}

fn next(seed: &mut i64) -> i64 {
    *seed = (*seed * 1103515245 + 12345) % 2147483648;
    *seed / 65536
}

fn main() {
    let mut seed: i64 = 31;
    let mut customers: Vec<Customer> = Vec::new();
    for i in 0..200000 {
        customers.push(Customer { name: format!("c{}", i), region: (next(&mut seed) % 16) as usize });
    }
    let mut orders: Vec<Order> = Vec::new();
    for _ in 0..3000000 {
        let hi = next(&mut seed);
        let lo = next(&mut seed);
        let amount = next(&mut seed) % 1000;
        orders.push(Order { customer: format!("c{}", (hi * 32768 + lo) % 300000), amount });
    }
    let mut index: HashMap<String, usize> = HashMap::new();
    for (i, customer) in customers.iter().enumerate() {
        index.insert(customer.name.clone(), i);
    }
    let big = |amount: i64| -> bool { amount >= 500 };
    let mut totals: Vec<i64> = vec![0; 16];
    let mut matched: i64 = 0;
    let mut large: i64 = 0;
    for order in orders.iter() {
        if let Some(i) = index.get(&order.customer) {
            totals[customers[*i].region] += order.amount;
            matched += 1;
            if big(order.amount) {
                large += 1;
            }
        }
    }
    let mut checksum: i64 = 0;
    for (region, total) in totals.iter().enumerate() {
        checksum += *total * (region as i64 + 1);
    }
    println!("matched {} large {} first {} checksum {}", matched, large, totals[0], checksum);
}
