# Traffic-light state machine

Model a traffic light as an enum of states `Red`, `Green`, `Yellow` and `Flashing`, and drive it with events read from standard input, one per line until end of input. Write the transitions as a match on the state and the event.

The light starts in `Red` at time `t=0` with 0 ticks spent in the state. The normal cycle is `Red` (4 ticks) -> `Green` (3 ticks) -> `Yellow` (1 tick) -> `Red`. Events:

- `tick` — the time `t` advances by 1. In `Red`, `Green` or `Yellow` the ticks spent in the state increase by 1; when they reach the state's duration, the light moves to the next state of the cycle with 0 ticks spent, and the program prints `t=T FROM -> TO`. In `Flashing` nothing else happens.
- `wait N` — exactly the same as `N` consecutive `tick` events.
- `fault` — from `Red`, `Green` or `Yellow`, the light moves to `Flashing` and prints `t=T FROM -> Flashing`; in `Flashing` it prints `t=T ignored fault`.
- `reset` — from `Flashing`, the light moves to `Red` with 0 ticks spent and prints `t=T Flashing -> Red`; in any other state it prints `t=T ignored reset`.
- `status` — prints `t=T STATE E/D`, the ticks spent `E` and the duration `D` of the state, or `t=T Flashing` when flashing.

`T` is always the current time after the event has been applied. After all input, print `final STATE t=T transitions K`, where `K` is the number of `FROM -> TO` lines printed.

Output nothing else.
