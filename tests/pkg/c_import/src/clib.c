#include "clib.h"

int clib_version(void) {
    return CLIB_VERSION;
}

int point_norm(const Point *point) {
    return point->x * point->x;
}

double point_scale(const Point *point, double factor) {
    return point->y * factor;
}

enum Color point_color(const Point *point) {
    if (point->x > 0) {
        return GREEN;
    }
    return RED;
}

void point_apply(Point *point, int (*visit)(Point *point, void *context), void *context) {
    visit(point, context);
}

int clib_sum(int count, ...) {
    return count;
}
