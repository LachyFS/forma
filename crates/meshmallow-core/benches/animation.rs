//! Keyframe evaluation speed: `cargo bench -p meshmallow-core --bench animation`.
//!
//! Prints the median and best time of one `animation::set_frame` (writing
//! every animated value into the scene) and of `animation::evaluate` (the
//! same on a fresh copy), for 1000 cubes with nine transform curves each,
//! and with three material curves each on top.
use meshmallow_core::animation::{bench_scene, bench_scene_with, evaluate, set_frame};
use std::time::{Duration, Instant};

fn measure(label: &str, runs: usize, mut f: impl FnMut(usize)) {
    for i in 0..5 {
        f(i);
    }
    let mut times: Vec<Duration> = (0..runs)
        .map(|i| {
            let start = Instant::now();
            f(i);
            start.elapsed()
        })
        .collect();
    times.sort();
    let ms = |d: Duration| d.as_secs_f64() * 1000.0;
    println!(
        "{label:<58} median {:7.3} ms   best {:7.3} ms",
        ms(times[runs / 2]),
        ms(times[0])
    );
}

fn main() {
    let frame = |i: usize| 1.0 + (i % 480) as f32 * 0.1;
    let mut scene = bench_scene(1000);
    measure("set_frame: 1000 objects, 9000 transform curves", 200, |i| {
        std::hint::black_box(set_frame(&mut scene, frame(i)));
    });
    measure("evaluate (clone + set_frame): 1000 objects", 100, |i| {
        std::hint::black_box(evaluate(&scene, frame(i)));
    });
    let mut scene = bench_scene_with(1000, true);
    measure(
        "set_frame: 1000 objects, transforms + 3 material curves",
        50,
        |i| {
            std::hint::black_box(set_frame(&mut scene, frame(i)));
        },
    );
    let mut scene = bench_scene_with(100, true);
    measure(
        "set_frame: 100 objects, transforms + 3 material curves",
        100,
        |i| {
            std::hint::black_box(set_frame(&mut scene, frame(i)));
        },
    );
}
