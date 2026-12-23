#ifndef CLIB_H
#define CLIB_H

#define CLIB_VERSION 3
#define CLIB_LIMIT (1 << 4)

/* A point in the plane. */
typedef struct Point {
    int x;
    double y;
} Point;

enum Color { RED, GREEN, BLUE };

typedef unsigned long clib_size;

int point_norm(const Point *point);
double point_scale(const Point *point, double factor);
enum Color point_color(const Point *point);
void point_apply(Point *point, int (*visit)(Point *point, void *context), void *context);
int clib_version(void);
int clib_sum(int count, ...);

#endif
