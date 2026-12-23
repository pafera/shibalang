// A remove-by-index loop is `retain`, a find loop `position`.
struct Job {
    name: String,
    done: bool,
}

fn main() {
    let mut jobs = vec![
        Job { name: "a".to_string(), done: true },
        Job { name: "b".to_string(), done: false },
        Job { name: "c".to_string(), done: true },
        Job { name: "d".to_string(), done: false },
    ];
    let mut index = 0;
    while index < jobs.len() {
        if jobs[index].done {
            let _gone = jobs.remove(index);
        } else {
            index += 1;
        }
    }
    let mut numbers = vec![4, 8, 15, 16, 23, 42];
    let mut kept = numbers.clone();
    kept.retain(|x| !(*x > 10 && *x < 20));
    let mut i = 0;
    while i < numbers.len() {
        if numbers[i] > 10 && numbers[i] < 20 {
            let _ = numbers.remove(i);
        } else {
            i += 1;
        }
    }
    let mut j = 0;
    while j < numbers.len() {
        if numbers[j] > 9 {
            break;
        }
        j += 1;
    }
    let found = numbers.iter().position(|x| *x > 9);
    if j < numbers.len() {
        println!("loop {} {:?}", j, found);
    }
    let missing = numbers.iter().position(|x| *x == 99);
    let names: Vec<&String> = jobs.iter().map(|job| &job.name).collect();
    println!("{:?} {:?} {:?} {:?}", names, numbers, kept, missing);
}
