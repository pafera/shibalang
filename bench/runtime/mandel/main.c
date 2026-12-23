#include <stdio.h>

int main(void) {
    long width = 3500, height = 3500;
    long inside = 0;
    for (long y = 0; y < height; y++) {
        for (long x = 0; x < width; x++) {
            double cr = (double)x / (double)width * 3.0 - 2.0;
            double ci = (double)y / (double)height * 2.0 - 1.0;
            double zr = 0.0, zi = 0.0;
            long steps = 0;
            while (steps < 50) {
                double next_r = zr * zr - zi * zi + cr;
                double next_i = 2.0 * zr * zi + ci;
                zr = next_r;
                zi = next_i;
                if (zr * zr + zi * zi > 4.0) break;
                steps++;
            }
            if (steps == 50) inside++;
        }
    }
    printf("inside %ld\n", inside);
    return 0;
}
