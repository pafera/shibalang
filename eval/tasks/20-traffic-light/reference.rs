use std::fmt;
use std::io::BufRead;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Light {
    Red,
    Green,
    Yellow,
    Flashing,
}

enum Event {
    Tick,
    Fault,
    Reset,
    Status,
}

impl fmt::Display for Light {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

impl Light {
    fn duration(self) -> u32 {
        match self {
            Light::Red => 4,
            Light::Green => 3,
            Light::Yellow => 1,
            Light::Flashing => 0,
        }
    }
    fn next(self) -> Light {
        match self {
            Light::Red => Light::Green,
            Light::Green => Light::Yellow,
            Light::Yellow => Light::Red,
            Light::Flashing => Light::Flashing,
        }
    }
}

struct Machine {
    light: Light,
    t: u32,
    spent: u32,
    transitions: u32,
}

impl Machine {
    fn change(&mut self, to: Light) {
        println!("t={} {} -> {}", self.t, self.light, to);
        self.light = to;
        self.spent = 0;
        self.transitions += 1;
    }

    fn handle(&mut self, event: Event) {
        match (self.light, event) {
            (Light::Flashing, Event::Tick) => self.t += 1,
            (light, Event::Tick) => {
                self.t += 1;
                self.spent += 1;
                if self.spent == light.duration() {
                    self.change(light.next());
                }
            }
            (Light::Flashing, Event::Fault) => println!("t={} ignored fault", self.t),
            (_, Event::Fault) => self.change(Light::Flashing),
            (Light::Flashing, Event::Reset) => self.change(Light::Red),
            (_, Event::Reset) => println!("t={} ignored reset", self.t),
            (Light::Flashing, Event::Status) => println!("t={} Flashing", self.t),
            (light, Event::Status) => {
                println!("t={} {} {}/{}", self.t, light, self.spent, light.duration())
            }
        }
    }
}

fn main() {
    let mut m = Machine { light: Light::Red, t: 0, spent: 0, transitions: 0 };
    for line in std::io::stdin().lock().lines() {
        let line = line.unwrap();
        let words: Vec<&str> = line.split(' ').collect();
        match words[0] {
            "tick" => m.handle(Event::Tick),
            "wait" => {
                let n: u32 = words[1].parse().unwrap();
                for _ in 0..n {
                    m.handle(Event::Tick);
                }
            }
            "fault" => m.handle(Event::Fault),
            "reset" => m.handle(Event::Reset),
            "status" => m.handle(Event::Status),
            other => panic!("unknown event {other}"),
        }
    }
    println!("final {} t={} transitions {}", m.light, m.t, m.transitions);
}
