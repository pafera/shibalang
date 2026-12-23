/* The C surface of `rustlib`, as `cbindgen` writes it. */
#include <stdint.h>

struct Pair {
    int32_t sum;
    int32_t product;
};
typedef struct Pair Pair;

int32_t rust_add(int32_t a, int32_t b);
void rust_pair(int32_t a, int32_t b, struct Pair *out);
double rust_scale(double value);
