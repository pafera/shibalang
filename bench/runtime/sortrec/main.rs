struct Record {
    key: i64,
    name: String,
}

fn main() {
    let mut records: Vec<Record> = Vec::new();
    let mut seed: i64 = 99;
    for i in 0..2000000 {
        seed = (seed * 1103515245 + 12345) % 2147483648;
        records.push(Record {
            key: (seed / 65536) % 1000000,
            name: format!("item{}", i % 977),
        });
    }
    records.sort_by(|a, b| a.key.cmp(&b.key).then(a.name.cmp(&b.name)));
    let mut sum: i64 = 0;
    let mut last: i64 = -1;
    let mut distinct: i64 = 0;
    for record in &records {
        sum += record.key;
        if record.key != last {
            distinct += 1;
            last = record.key;
        }
    }
    println!(
        "first {} last {} sum {} distinct {}",
        records[0].key,
        records[records.len() - 1].key,
        sum,
        distinct
    );
}
