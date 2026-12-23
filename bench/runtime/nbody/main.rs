struct Body {
    x: f64,
    y: f64,
    z: f64,
    vx: f64,
    vy: f64,
    vz: f64,
    mass: f64,
}

fn main() {
    let mut bodies = vec![
        Body { x: 0.0, y: 0.0, z: 0.0, vx: 0.0, vy: 0.0, vz: 0.0, mass: 1.0 },
        Body { x: 1.0, y: 0.5, z: 0.0, vx: 0.0, vy: 0.9, vz: 0.0, mass: 0.001 },
        Body { x: -1.0, y: -0.5, z: 0.2, vx: 0.1, vy: -0.8, vz: 0.0, mass: 0.0005 },
    ];
    let steps = 12000000;
    let dt = 0.0001;
    for _ in 0..steps {
        for i in 0..bodies.len() {
            let (mut ax, mut ay, mut az) = (0.0, 0.0, 0.0);
            for j in 0..bodies.len() {
                if i != j {
                    let dx = bodies[j].x - bodies[i].x;
                    let dy = bodies[j].y - bodies[i].y;
                    let dz = bodies[j].z - bodies[i].z;
                    let d2 = dx * dx + dy * dy + dz * dz + 0.0001;
                    let d = d2 * d2.sqrt();
                    let pull = bodies[j].mass / d;
                    ax += dx * pull;
                    ay += dy * pull;
                    az += dz * pull;
                }
            }
            bodies[i].vx += ax * dt;
            bodies[i].vy += ay * dt;
            bodies[i].vz += az * dt;
        }
        for i in 0..bodies.len() {
            bodies[i].x += bodies[i].vx * dt;
            bodies[i].y += bodies[i].vy * dt;
            bodies[i].z += bodies[i].vz * dt;
        }
    }
    let mut energy = 0.0;
    for body in &bodies {
        energy += body.mass * (body.vx * body.vx + body.vy * body.vy + body.vz * body.vz);
    }
    println!(
        "x {} energy {}",
        (bodies[0].x * 1000000.0) as i64,
        (energy * 1000000000.0) as i64
    );
}
