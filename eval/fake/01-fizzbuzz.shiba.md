Here is the program.

```shiba
use std::env

fn main() {
    let args = env::args()
    let n = args[1].parse::<i64>().unwrap()
    for i in 1..n + 1 {
        if i % 15 == 0 {
            println("FizzBuzz")
        } else if i % 3 == 0 {
            println("Fizz")
        } else if i % 5 == 0 {
            println("Buzz")
        } else {
            println("{}", i)
        }
    }
    return
}
```
