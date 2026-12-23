use std::collections::BTreeMap;

pub struct Entry {
    pub category: String,
    pub amount: i64,
}

/// The sum of each category's amounts, sorted by category.
pub fn totals(entries: &[Entry]) -> Vec<(String, i64)> {
    let mut sums: BTreeMap<String, i64> = BTreeMap::new();
    for e in entries {
        *sums.entry(e.category.clone()).or_insert(0) += e.amount;
    }
    sums.into_iter().collect()
}

/// The sum of every amount.
pub fn total(entries: &[Entry]) -> i64 {
    entries.iter().map(|e| e.amount).sum()
}
