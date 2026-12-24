//! Shader modules with their function calls expanded, as Metal gets them,
//! must compute what the calls compute. The render suites compare whole
//! images; this runs the control flow that expansion has to rebuild.
use supersolid_render::inlined_module;

/// Functions that return early from branches, loops, switches and both
/// nested, keep variables between statements, change their caller's through
/// pointers and call each other in loops.
const SHADER: &str = "
@group(0) @binding(0) var<storage, read_write> results: array<u32>;
var<private> visits: u32;

struct Pair { a: u32, b: u32 }
const OFF: bool = false;
const ON: bool = true;

fn step(state: ptr<function, u32>) -> u32 {
    *state = *state * 1664525u + 1013904223u;
    return *state >> 16u;
}
fn branches(x: u32) -> u32 {
    if OFF { return 5u; }
    if x % 7u == 0u { return 1u; }
    var y = x;
    if ON { y += 0u; } else { return 6u; }
    var scale = vec2(9u, 1u);
    scale.x += scale.y;
    if x % 5u == 0u { y += 3u; if y % 2u == 0u { return y; } y *= 2u; }
    if x % 3u == 0u { y += 1u; } else { if x % 11u == 0u { return 77u; } y += 2u; }
    visits += 1u;
    return y * scale.x;
}
fn loops(x: u32) -> Pair {
    var total = 0u;
    for (var i = 0u; i < 9u; i += 1u) {
        var fresh: u32;
        fresh += i;
        for (var j = 0u; j < 9u; j += 1u) {
            if OFF { continue; }
            if j == 7u { if ON { break; } total += 1000u; }
            if (i * j) % 4u == 3u { continue; }
            total += fresh + j;
            if total > x { return Pair(total, i * 16u + j); }
        }
        visits += 1u;
        if total * 2u == x { return Pair(0u, i); }
    }
    return Pair(total, 999u);
}
fn switches(x: u32) -> u32 {
    var y = 5u;
    for (var i = 0u; i < 4u; i += 1u) {
        switch (x + i) % 6u {
            case 0u: { return y + 100u; }
            case 1u, 2u: { y += x; }
            case 3u: { if y > 40u { return y; } y += 4u; break; }
            default: { y *= 3u; if y > 400u { return y - 1u; } }
        }
        y += 1u;
    }
    switch x % 4u {
        case 0u: { return y; }
        case 1u: { y += 7u; }
        default: { return y + 1u; }
    }
    return y * 2u;
}
fn nothing(state: ptr<function, u32>, x: u32) {
    if x % 2u == 0u { return; }
    *state += x;
    { if x % 3u == 0u { return; } *state ^= 5u; }
    *state += 1u;
}
fn combined(x: u32) -> u32 {
    var state = x;
    var sum = 0u;
    loop {
        let drawn = step(&state) % 200u;
        nothing(&state, drawn);
        let pair = loops(drawn);
        sum += branches(drawn) + pair.a * 3u + pair.b + switches(drawn);
        if sum > 20000u { return sum; }
        if step(&state) % 9u == 0u { break; }
        continuing { sum += 1u; }
    }
    return sum + visits;
}
@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    let x = id.x;
    var state = x;
    nothing(&state, x);
    let pair = loops(x);
    let at = x * 6u;
    results[at] = branches(x);
    results[at + 1u] = pair.a * 1000u + pair.b;
    results[at + 2u] = switches(x);
    results[at + 3u] = state;
    results[at + 4u] = combined(x);
    results[at + 5u] = visits;
}
";
const COUNT: u32 = 256;

/// The shader again, in Rust.
mod expected {
    pub fn step(state: &mut u32) -> u32 {
        *state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        *state >> 16
    }
    pub fn branches(x: u32, visits: &mut u32) -> u32 {
        if x.is_multiple_of(7) {
            return 1;
        }
        let mut y = x;
        if x.is_multiple_of(5) {
            y += 3;
            if y.is_multiple_of(2) {
                return y;
            }
            y *= 2;
        }
        if x.is_multiple_of(3) {
            y += 1;
        } else {
            if x.is_multiple_of(11) {
                return 77;
            }
            y += 2;
        }
        *visits += 1;
        y * 10
    }
    pub fn loops(x: u32, visits: &mut u32) -> (u32, u32) {
        let mut total = 0;
        for i in 0..9 {
            for j in 0..7 {
                if (i * j) % 4 == 3 {
                    continue;
                }
                total += i + j;
                if total > x {
                    return (total, i * 16 + j);
                }
            }
            *visits += 1;
            if total * 2 == x {
                return (0, i);
            }
        }
        (total, 999)
    }
    pub fn switches(x: u32) -> u32 {
        let mut y = 5;
        for i in 0..4 {
            match (x + i) % 6 {
                0 => return y + 100,
                1 | 2 => y += x,
                3 => {
                    if y > 40 {
                        return y;
                    }
                    y += 4;
                }
                _ => {
                    y *= 3;
                    if y > 400 {
                        return y - 1;
                    }
                }
            }
            y += 1;
        }
        match x % 4 {
            0 => return y,
            1 => y += 7,
            _ => return y + 1,
        }
        y * 2
    }
    pub fn nothing(state: &mut u32, x: u32) {
        if x.is_multiple_of(2) {
            return;
        }
        *state = state.wrapping_add(x);
        if x.is_multiple_of(3) {
            return;
        }
        *state ^= 5;
        *state = state.wrapping_add(1);
    }
    pub fn combined(x: u32, visits: &mut u32) -> u32 {
        let (mut state, mut sum) = (x, 0u32);
        loop {
            let drawn = step(&mut state) % 200;
            nothing(&mut state, drawn);
            let pair = loops(drawn, visits);
            sum += branches(drawn, visits) + pair.0 * 3 + pair.1 + switches(drawn);
            if sum > 20000 {
                return sum;
            }
            if step(&mut state).is_multiple_of(9) {
                break;
            }
            sum += 1;
        }
        sum + *visits
    }
    pub fn results(x: u32) -> [u32; 6] {
        let (mut visits, mut state) = (0, x);
        nothing(&mut state, x);
        let pair = loops(x, &mut visits);
        let first = branches(x, &mut visits);
        let sum = combined(x, &mut visits);
        [
            first,
            pair.0 * 1000 + pair.1,
            switches(x),
            state,
            sum,
            visits,
        ]
    }
}

fn run(device: &wgpu::Device, queue: &wgpu::Queue, source: wgpu::ShaderSource<'_>) -> Vec<u32> {
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: None,
        source,
    });
    let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: None,
        layout: None,
        module: &module,
        entry_point: Some("main"),
        compilation_options: Default::default(),
        cache: None,
    });
    let size = u64::from(COUNT) * 24;
    let buffer = |usage| {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size,
            usage,
            mapped_at_creation: false,
        })
    };
    let storage = buffer(wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC);
    let readback = buffer(wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST);
    let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout: &pipeline.get_bind_group_layout(0),
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: storage.as_entire_binding(),
        }],
    });
    let mut encoder = device.create_command_encoder(&Default::default());
    {
        let mut pass = encoder.begin_compute_pass(&Default::default());
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(0, &group, &[]);
        pass.dispatch_workgroups(COUNT / 64, 1, 1);
    }
    encoder.copy_buffer_to_buffer(&storage, 0, &readback, 0, size);
    queue.submit([encoder.finish()]);
    readback.map_async(wgpu::MapMode::Read, .., |result| result.unwrap());
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    let bytes = readback.get_mapped_range(..).unwrap();
    bytemuck::cast_slice(&bytes).to_vec()
}

#[test]
fn expanded_calls_compute_what_the_calls_compute() {
    let expanded = inlined_module(SHADER).expect("the shader expands");
    assert!(expanded.functions.is_empty());
    let instance = wgpu::Instance::default();
    let adapter = pollster::block_on(instance.request_adapter(&Default::default()))
        .expect("a GPU or software adapter");
    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default())).unwrap();
    let expected: Vec<u32> = (0..COUNT).flat_map(expected::results).collect();
    let calls = run(&device, &queue, wgpu::ShaderSource::Wgsl(SHADER.into()));
    let flat = run(
        &device,
        &queue,
        wgpu::ShaderSource::Naga(std::borrow::Cow::Owned(expanded)),
    );
    for (name, results) in [("calls", calls), ("expanded", flat)] {
        for x in 0..COUNT as usize {
            let range = x * 6..x * 6 + 6;
            assert_eq!(results[range.clone()], expected[range], "{name}, input {x}");
        }
    }
}

/// Wrong shaders go to wgpu as text, whose errors quote it.
#[test]
fn shaders_that_do_not_compile_are_not_expanded() {
    assert!(inlined_module("fn broken( {").is_err());
    assert!(inlined_module("fn f() -> u32 { return 1.5; }").is_err());
}
