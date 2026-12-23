#include <stdio.h>
#include <stdlib.h>

typedef enum { PUSH, ADD, SUB, MUL, MOD, DUP, LOAD, STORE, JMPNZ, HALT } Kind;

typedef struct {
    Kind kind;
    long arg;
} Op;

typedef struct {
    long *stack;
    size_t len, cap;
    long locals[2];
    long steps;
} Machine;

static void push(Machine *m, long v) {
    if (m->len == m->cap) {
        m->cap = m->cap ? m->cap * 2 : 16;
        m->stack = realloc(m->stack, m->cap * sizeof(long));
    }
    m->stack[m->len++] = v;
}

static long pop(Machine *m) {
    return m->stack[--m->len];
}

static void run(Machine *m, const Op *code) {
    size_t pc = 0;
    for (;;) {
        m->steps++;
        const Op *op = &code[pc];
        switch (op->kind) {
        case PUSH: push(m, op->arg); pc++; break;
        case ADD: { long b = pop(m), a = pop(m); push(m, a + b); pc++; break; }
        case SUB: { long b = pop(m), a = pop(m); push(m, a - b); pc++; break; }
        case MUL: { long b = pop(m), a = pop(m); push(m, a * b); pc++; break; }
        case MOD: { long b = pop(m), a = pop(m); push(m, a % b); pc++; break; }
        case DUP: { long a = m->stack[m->len - 1]; push(m, a); pc++; break; }
        case LOAD: push(m, m->locals[op->arg]); pc++; break;
        case STORE: m->locals[op->arg] = pop(m); pc++; break;
        case JMPNZ: { long a = pop(m); if (a != 0) pc = (size_t)op->arg; else pc++; break; }
        case HALT: return;
        }
    }
}

int main(void) {
    Op code[] = {
        {PUSH, 12000000}, {STORE, 0}, {LOAD, 1}, {PUSH, 3}, {MUL, 0}, {LOAD, 0}, {ADD, 0},
        {PUSH, 1000003}, {MOD, 0}, {STORE, 1}, {LOAD, 0}, {PUSH, 1}, {SUB, 0}, {DUP, 0},
        {STORE, 0}, {JMPNZ, 2}, {HALT, 0},
    };
    Machine m = {0};
    run(&m, code);
    printf("acc %ld steps %ld\n", m.locals[1], m.steps);
    free(m.stack);
    return 0;
}
