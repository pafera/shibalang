#include <math.h>
#include <stdio.h>

typedef struct {
    double x, y, z, vx, vy, vz, mass;
} Body;

int main(void) {
    Body bodies[3] = {
        {0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0},
        {1.0, 0.5, 0.0, 0.0, 0.9, 0.0, 0.001},
        {-1.0, -0.5, 0.2, 0.1, -0.8, 0.0, 0.0005},
    };
    long steps = 12000000;
    double dt = 0.0001;
    for (long step = 0; step < steps; step++) {
        for (int i = 0; i < 3; i++) {
            double ax = 0.0, ay = 0.0, az = 0.0;
            for (int j = 0; j < 3; j++) {
                if (i != j) {
                    double dx = bodies[j].x - bodies[i].x;
                    double dy = bodies[j].y - bodies[i].y;
                    double dz = bodies[j].z - bodies[i].z;
                    double d2 = dx * dx + dy * dy + dz * dz + 0.0001;
                    double d = d2 * sqrt(d2);
                    double pull = bodies[j].mass / d;
                    ax += dx * pull;
                    ay += dy * pull;
                    az += dz * pull;
                }
            }
            bodies[i].vx += ax * dt;
            bodies[i].vy += ay * dt;
            bodies[i].vz += az * dt;
        }
        for (int i = 0; i < 3; i++) {
            bodies[i].x += bodies[i].vx * dt;
            bodies[i].y += bodies[i].vy * dt;
            bodies[i].z += bodies[i].vz * dt;
        }
    }
    double energy = 0.0;
    for (int i = 0; i < 3; i++) {
        energy += bodies[i].mass * (bodies[i].vx * bodies[i].vx + bodies[i].vy * bodies[i].vy + bodies[i].vz * bodies[i].vz);
    }
    printf("x %ld energy %ld\n", (long)(bodies[0].x * 1000000.0), (long)(energy * 1000000000.0));
    return 0;
}
