//! Code finished on a helper thread is taken into use while the program runs
//! on in one loop that calls only compiled functions.
//!
//! `advance` is compiled before its arithmetic is known to be on doubles, and
//! Tier C makes it a second body while the first runs on. The first body
//! looked for Tier O's code only: the second was never installed, and the
//! loop ran the first to its end, 2.6 times as slowly. The program is
//! `bench/typescript/nbody.ts` without its types.
#![cfg(feature = "jit")]

const PROGRAM: &str = r#"
const PI = Math.PI;
const SOLAR_MASS = 4 * PI * PI;
const DAYS_PER_YEAR = 365.24;
class Body {
    x;
    y;
    z;
    vx;
    vy;
    vz;
    mass;
    constructor(x, y, z, vx, vy, vz, mass){
        this.x = x;
        this.y = y;
        this.z = z;
        this.vx = vx;
        this.vy = vy;
        this.vz = vz;
        this.mass = mass;
    }
}
function system() {
    const bodies = [
        new Body(0, 0, 0, 0, 0, 0, SOLAR_MASS),
        new Body(4.84143144246472090e+00, -1.16032004402742839e+00, -1.03622044471123109e-01, 1.66007664274403694e-03 * DAYS_PER_YEAR, 7.69901118419740425e-03 * DAYS_PER_YEAR, -6.90460016972063023e-05 * DAYS_PER_YEAR, 9.54791938424326609e-04 * SOLAR_MASS),
        new Body(8.34336671824457987e+00, 4.12479856412430479e+00, -4.03523417114321381e-01, -2.76742510726862411e-03 * DAYS_PER_YEAR, 4.99852801234917238e-03 * DAYS_PER_YEAR, 2.30417297573763929e-05 * DAYS_PER_YEAR, 2.85885980666130812e-04 * SOLAR_MASS),
        new Body(1.28943695621391310e+01, -1.51111514016986312e+01, -2.23307578892655734e-01, 2.96460137564761618e-03 * DAYS_PER_YEAR, 2.37847173959480950e-03 * DAYS_PER_YEAR, -2.96589568540237556e-05 * DAYS_PER_YEAR, 4.36624404335156298e-05 * SOLAR_MASS),
        new Body(1.53796971148509165e+01, -2.59193146099879641e+01, 1.79258772950371181e-01, 2.68067772490389322e-03 * DAYS_PER_YEAR, 1.62824170038242295e-03 * DAYS_PER_YEAR, -9.51592254519715870e-05 * DAYS_PER_YEAR, 5.15138902046611451e-05 * SOLAR_MASS)
    ];
    let px = 0, py = 0, pz = 0;
    for (const b of bodies){
        px += b.vx * b.mass;
        py += b.vy * b.mass;
        pz += b.vz * b.mass;
    }
    const sun = bodies[0];
    sun.vx = -px / SOLAR_MASS;
    sun.vy = -py / SOLAR_MASS;
    sun.vz = -pz / SOLAR_MASS;
    return bodies;
}
function advance(bodies, dt) {
    const n = bodies.length;
    for(let i = 0; i < n; i++){
        const bi = bodies[i];
        for(let j = i + 1; j < n; j++){
            const bj = bodies[j];
            const dx = bi.x - bj.x, dy = bi.y - bj.y, dz = bi.z - bj.z;
            const d2 = dx * dx + dy * dy + dz * dz;
            const mag = dt / (d2 * Math.sqrt(d2));
            bi.vx -= dx * bj.mass * mag;
            bi.vy -= dy * bj.mass * mag;
            bi.vz -= dz * bj.mass * mag;
            bj.vx += dx * bi.mass * mag;
            bj.vy += dy * bi.mass * mag;
            bj.vz += dz * bi.mass * mag;
        }
    }
    for (const b of bodies){
        b.x += dt * b.vx;
        b.y += dt * b.vy;
        b.z += dt * b.vz;
    }
}
function energy(bodies) {
    let e = 0;
    for(let i = 0; i < bodies.length; i++){
        const bi = bodies[i];
        e += 0.5 * bi.mass * (bi.vx * bi.vx + bi.vy * bi.vy + bi.vz * bi.vz);
        for(let j = i + 1; j < bodies.length; j++){
            const bj = bodies[j];
            const dx = bi.x - bj.x, dy = bi.y - bj.y, dz = bi.z - bj.z;
            e -= bi.mass * bj.mass / Math.sqrt(dx * dx + dy * dy + dz * dz);
        }
    }
    return e;
}
const bodies = system();
const before = energy(bodies).toFixed(9);
for(let i = 0; i < 300000; i++)advance(bodies, 0.01);
console.log(before, energy(bodies).toFixed(9));
"#;

#[test]
fn background_code_child() {
    let out = zipp_vm::run(PROGRAM).expect("source compiles");
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    // Node 24 prints the same.
    assert_eq!(out.output.join("\n").trim(), "-0.169075164 -0.169087840");
}

#[test]
fn a_replaced_body_gives_way_and_tiers_up() {
    if std::env::var_os("ZIPP_NOJIT").is_some() || std::env::var_os("ZIPP_NO_OPT").is_some() {
        return;
    }
    let exe = std::env::current_exe().expect("test exe path");
    let mut last = String::new();
    // The helper threads may get no processor while the loop runs.
    for _ in 0..5 {
        let out = std::process::Command::new(&exe)
            .args(["background_code_child", "--exact", "--nocapture"])
            .env("ZIPP_JITLOG", "1")
            // (The log alone turns the helper threads off.)
            .env("ZIPP_OPT_THREAD", "1")
            .env_remove("ZIPP_NO_OPT_THREAD")
            .env_remove("ZIPP_NO_MEM_THREAD")
            .env_remove("ZIPP_JIT_THRESHOLD")
            .output()
            .expect("spawn the test binary");
        last = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(out.status.success(), "child failed:\n{last}");
        let Some(at) = last.find(" EVICTED (first double") else {
            panic!("the program no longer has its body replaced:\n{last}");
        };
        let name = last[..at].rsplit(' ').next().expect("a function");
        if last[at..].contains(&format!("Tier C {name} tiers up")) {
            return;
        }
    }
    panic!("the second body was never used:\n{last}");
}
