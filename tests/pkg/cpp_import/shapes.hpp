#pragma once

namespace shapes {

enum Kind { CIRCLE = 0, SQUARE = 1 };

inline int add(int a, int b) { return a + b; }

inline double scale(double value, double factor) { return value * factor; }

inline Kind kind_of(int sides) { return sides <= 2 ? CIRCLE : SQUARE; }

// An overload set has no single signature, so only the first is bound.
inline int twice(int a) { return a * 2; }

inline double twice(double a) { return a * 2.0; }

// A template is not instantiated in v0.2.
template <typename T>
T identity(T value) {
    return value;
}

// A class crosses as an opaque handle: `new`, its methods and `drop`.
class Counter {
public:
    Counter(int start) : value(start) {}
    int add(int amount) {
        value += amount;
        return value;
    }
    int get() const { return value; }
    int doubled() const { return value * 2; }

private:
    int value;
};

}  // namespace shapes
