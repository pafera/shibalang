Here is the program.

```shiba
use std::env

fn main() {
    let args = env::args()
    let n = args[1].parse::<u64>().unwrap()
    let mut a: u64 = "0"
    let mut b: u64 = 1
    for k in 0..n {
        println("{} {}", k, a)
        let next = b
        if k + 2 < n {
            b = a + b
        }
        a = next
    }
    return
}
```
