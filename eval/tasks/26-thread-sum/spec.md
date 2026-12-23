# A sum over worker threads

Read one line of standard input: a positive integer `N`.

Split the integers `1..=N` into four consecutive ranges, add each range up on its own thread, and send each partial sum back over one channel. Print `total T joined J`, where `T` is the sum the channel delivered and `J` is the sum the thread handles returned when joined.

The program must use `thread::spawn`, a `channel`, and `JoinHandle::join`.

Output nothing else.
