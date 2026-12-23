enum Op {
    Push(i64),
    Add,
    Sub,
    Mul,
    Mod,
    Dup,
    Load(usize),
    Store(usize),
    JmpNz(usize),
    Halt,
}

struct Machine {
    stack: Vec<i64>,
    locals: Vec<i64>,
    steps: i64,
}

impl Machine {
    fn run(&mut self, code: &Vec<Op>) {
        let mut pc: usize = 0;
        loop {
            self.steps += 1;
            match &code[pc] {
                Op::Push(v) => {
                    self.stack.push(*v);
                    pc += 1;
                }
                Op::Add => {
                    let b = self.stack.pop().unwrap();
                    let a = self.stack.pop().unwrap();
                    self.stack.push(a + b);
                    pc += 1;
                }
                Op::Sub => {
                    let b = self.stack.pop().unwrap();
                    let a = self.stack.pop().unwrap();
                    self.stack.push(a - b);
                    pc += 1;
                }
                Op::Mul => {
                    let b = self.stack.pop().unwrap();
                    let a = self.stack.pop().unwrap();
                    self.stack.push(a * b);
                    pc += 1;
                }
                Op::Mod => {
                    let b = self.stack.pop().unwrap();
                    let a = self.stack.pop().unwrap();
                    self.stack.push(a % b);
                    pc += 1;
                }
                Op::Dup => {
                    let a = self.stack[self.stack.len() - 1];
                    self.stack.push(a);
                    pc += 1;
                }
                Op::Load(slot) => {
                    self.stack.push(self.locals[*slot]);
                    pc += 1;
                }
                Op::Store(slot) => {
                    self.locals[*slot] = self.stack.pop().unwrap();
                    pc += 1;
                }
                Op::JmpNz(target) => {
                    let a = self.stack.pop().unwrap();
                    if a != 0 {
                        pc = *target;
                    } else {
                        pc += 1;
                    }
                }
                Op::Halt => return,
            }
        }
    }
}

fn main() {
    let code: Vec<Op> = vec![
        Op::Push(12000000),
        Op::Store(0),
        Op::Load(1),
        Op::Push(3),
        Op::Mul,
        Op::Load(0),
        Op::Add,
        Op::Push(1000003),
        Op::Mod,
        Op::Store(1),
        Op::Load(0),
        Op::Push(1),
        Op::Sub,
        Op::Dup,
        Op::Store(0),
        Op::JmpNz(2),
        Op::Halt,
    ];
    let mut machine = Machine { stack: Vec::new(), locals: vec![0, 0], steps: 0 };
    machine.run(&code);
    println!("acc {} steps {}", machine.locals[1], machine.steps);
}
