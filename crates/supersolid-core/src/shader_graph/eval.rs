//! CPU evaluation of node graphs for the editor's preview thumbnails. The
//! functions here mirror `shader_library.wgsl` operation for operation (same
//! hashes, gradients and octave sums), so a thumbnail shows the pattern the
//! GPU renders, up to floating-point rounding.
use super::*;
use glam::{Vec2, Vec3, Vec4};
use std::collections::HashMap;

const PI: f32 = std::f32::consts::PI;
const TAU: f32 = std::f32::consts::TAU;

// ---------------------------------------------------------------- library
pub fn hash_u32(value: u32) -> u32 {
    let mut x = value;
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846ca68b);
    x ^ (x >> 16)
}
fn hash2u(x: u32, y: u32) -> u32 {
    hash_u32(x ^ hash_u32(y))
}
fn hash3u(x: u32, y: u32, z: u32) -> u32 {
    hash_u32(x ^ hash_u32(y ^ hash_u32(z)))
}
fn unit(h: u32) -> f32 {
    (h >> 8) as f32 * (1.0 / 16777216.0)
}
fn cell(p: Vec3) -> [u32; 3] {
    let f = p.floor();
    [f.x as i32 as u32, f.y as i32 as u32, f.z as i32 as u32]
}
pub fn hash2(p: Vec2) -> f32 {
    let f = p.floor();
    unit(hash2u(f.x as i32 as u32, f.y as i32 as u32))
}
pub fn hash33(p: Vec3) -> Vec3 {
    let c = cell(p);
    let h = hash3u(c[0], c[1], c[2]);
    Vec3::new(
        unit(h),
        unit(hash_u32(h ^ 0x9e3779b9)),
        unit(hash_u32(h ^ 0x85ebca6b)),
    )
}

fn grad3(hash: u32, v: Vec3) -> f32 {
    let h = hash & 15;
    let u = if h < 8 { v.x } else { v.y };
    let w = if h < 4 {
        v.y
    } else if h == 12 || h == 14 {
        v.x
    } else {
        v.z
    };
    (if h & 1 != 0 { -u } else { u }) + (if h & 2 != 0 { -w } else { w })
}
fn mix(a: f32, b: f32, t: f32) -> f32 {
    a * (1.0 - t) + b * t
}
pub fn perlin(p: Vec3) -> f32 {
    let i = p.floor();
    let f = p - i;
    let c = cell(p);
    let u = f * f * f * (f * (f * 6.0 - 15.0) + 10.0);
    let n = |dx: u32, dy: u32, dz: u32| {
        grad3(
            hash3u(
                c[0].wrapping_add(dx),
                c[1].wrapping_add(dy),
                c[2].wrapping_add(dz),
            ),
            f - Vec3::new(dx as f32, dy as f32, dz as f32),
        )
    };
    let x00 = mix(n(0, 0, 0), n(1, 0, 0), u.x);
    let x10 = mix(n(0, 1, 0), n(1, 1, 0), u.x);
    let x01 = mix(n(0, 0, 1), n(1, 0, 1), u.x);
    let x11 = mix(n(0, 1, 1), n(1, 1, 1), u.x);
    0.982 * mix(mix(x00, x10, u.y), mix(x01, x11, u.y), u.z)
}
pub fn fbm(p: Vec3, detail: f32, roughness: f32, lacunarity: f32) -> f32 {
    let d = detail.clamp(0.0, 15.0);
    let octaves = d.floor() as u32;
    let (mut scale, mut amplitude, mut total, mut sum) = (1.0, 1.0, 0.0, 0.0);
    for _ in 0..=octaves {
        sum += perlin(p * scale) * amplitude;
        total += amplitude;
        amplitude *= roughness.clamp(0.0, 1.0);
        scale *= lacunarity;
    }
    let base = 0.5 * sum / f32::max(total, 1e-6) + 0.5;
    let rest = d - d.floor();
    if rest > 0.0 {
        let extra = sum + perlin(p * scale) * amplitude;
        return mix(
            base,
            0.5 * extra / f32::max(total + amplitude, 1e-6) + 0.5,
            rest,
        );
    }
    base
}
fn distort(p: Vec3, distortion: f32) -> Vec3 {
    if distortion == 0.0 {
        return p;
    }
    p + Vec3::new(
        perlin(p + Vec3::new(13.5, 7.25, 31.75)),
        perlin(p + Vec3::new(-19.5, 41.25, 5.5)),
        perlin(p + Vec3::new(27.75, -11.5, -23.25)),
    ) * distortion
}
pub fn noise(p: Vec3, scale: f32, detail: f32, roughness: f32, distortion: f32) -> f32 {
    fbm(distort(p * scale, distortion), detail, roughness, 2.0)
}
pub fn noise_color(p: Vec3, scale: f32, detail: f32, roughness: f32, distortion: f32) -> Vec3 {
    let q = distort(p * scale, distortion);
    Vec3::new(
        fbm(q, detail, roughness, 2.0),
        fbm(q + Vec3::new(97.25, 13.5, -51.75), detail, roughness, 2.0),
        fbm(q + Vec3::new(-38.5, 71.25, 29.0), detail, roughness, 2.0),
    )
}
pub fn ridged(
    p: Vec3,
    scale: f32,
    detail: f32,
    dimension: f32,
    lacunarity: f32,
    offset: f32,
    gain: f32,
) -> f32 {
    let mut q = p * scale;
    let falloff = lacunarity.max(1.0001).powf(-dimension);
    let mut weight_scale = falloff;
    let mut signal = offset - perlin(q).abs();
    signal *= signal;
    let mut value = signal;
    let octaves = detail.clamp(0.0, 15.0) as u32;
    for _ in 1..=octaves {
        q *= lacunarity;
        let weight = (signal * gain).clamp(0.0, 1.0);
        signal = offset - perlin(q).abs();
        signal = signal * signal * weight;
        value += signal * weight_scale;
        weight_scale *= falloff;
    }
    value
}
/// (distance, color, position)
pub fn voronoi(p: Vec3, scale: f32, randomness: f32, second: bool) -> (f32, Vec3, Vec3) {
    let q = p * scale;
    let cell = q.floor();
    let local = q - cell;
    let (mut d1, mut d2) = (8.0, 8.0);
    let (mut c1, mut c2, mut p1, mut p2) = (Vec3::ZERO, Vec3::ZERO, Vec3::ZERO, Vec3::ZERO);
    for k in -1..=1 {
        for j in -1..=1 {
            for i in -1..=1 {
                let offset = Vec3::new(i as f32, j as f32, k as f32);
                let point = offset + hash33(cell + offset) * randomness.clamp(0.0, 1.0);
                let d = (point - local).length();
                if d < d1 {
                    (d2, c2, p2) = (d1, c1, p1);
                    (d1, c1, p1) = (d, cell + offset, point);
                } else if d < d2 {
                    (d2, c2, p2) = (d, cell + offset, point);
                }
            }
        }
    }
    let salt = Vec3::new(0.5, 17.0, 3.0);
    if second {
        (d2, hash33(c2 + salt), (cell + p2) / scale)
    } else {
        (d1, hash33(c1 + salt), (cell + p1) / scale)
    }
}
pub fn voronoi_edge(p: Vec3, scale: f32, randomness: f32) -> f32 {
    let q = p * scale;
    let cell = q.floor();
    let local = q - cell;
    let r = randomness.clamp(0.0, 1.0);
    let point = |i: i32, j: i32, k: i32| {
        let offset = Vec3::new(i as f32, j as f32, k as f32);
        offset + hash33(cell + offset) * r - local
    };
    let (mut nearest, mut best) = (Vec3::ZERO, 8.0);
    for k in -1..=1 {
        for j in -1..=1 {
            for i in -1..=1 {
                let v = point(i, j, k);
                let d = v.dot(v);
                if d < best {
                    best = d;
                    nearest = v;
                }
            }
        }
    }
    let mut edge: f32 = 8.0;
    for k in -1..=1 {
        for j in -1..=1 {
            for i in -1..=1 {
                let v = point(i, j, k);
                let between = v - nearest;
                if between.dot(between) > 1e-4 {
                    edge = edge.min(((nearest + v) * 0.5).dot(between.normalize()));
                }
            }
        }
    }
    edge
}
#[allow(clippy::too_many_arguments)]
pub fn wave(
    p: Vec3,
    kind: u32,
    direction: u32,
    profile: u32,
    scale: f32,
    distortion: f32,
    detail: f32,
    detail_scale: f32,
    detail_roughness: f32,
    phase: f32,
) -> f32 {
    let q = (p * scale + 0.000001) * 0.999999;
    let mut n = if kind == 0 {
        (match direction {
            1 => q.y,
            2 => q.z,
            3 => (q.x + q.y + q.z) * 0.5,
            _ => q.x,
        }) * 20.0
    } else {
        let mut r = q;
        match direction {
            0 => r.x = 0.0,
            1 => r.y = 0.0,
            2 => r.z = 0.0,
            _ => {}
        }
        r.length() * 20.0
    };
    n += phase;
    if distortion != 0.0 {
        n += distortion * (fbm(q * detail_scale, detail, detail_roughness, 2.0) * 2.0 - 1.0);
    }
    match profile {
        1 => {
            let t = n / TAU;
            t - t.floor()
        }
        2 => {
            let t = n / TAU;
            (t - (t + 0.5).floor()).abs() * 2.0
        }
        _ => 0.5 + 0.5 * (n - PI * 0.5).sin(),
    }
}
pub fn checker(p: Vec3, scale: f32) -> f32 {
    let q = ((p * scale + 0.000001) * 0.999999).floor().abs();
    let c = [q.x as i32, q.y as i32, q.z as i32];
    let even = ((c[0] & 1) == (c[1] & 1)) == ((c[2] & 1) == 0);
    if even { 1.0 } else { 0.0 }
}
pub fn gradient(p: Vec3, kind: u32) -> f32 {
    match kind {
        1 => p.x.max(0.0).powi(2),
        2 => {
            let r = p.x.clamp(0.0, 1.0);
            let t = r * r;
            3.0 * t - 2.0 * t * r
        }
        3 => (p.x + p.y) * 0.5,
        4 => (1.0 - p.length()).max(0.0),
        5 => (1.0 - p.length()).max(0.0).powi(2),
        6 => p.y.atan2(p.x) / TAU + 0.5,
        _ => p.x,
    }
}
#[allow(clippy::too_many_arguments)]
pub fn brick(
    p: Vec3,
    scale: f32,
    mortar_size: f32,
    mortar_smooth: f32,
    bias: f32,
    brick_width: f32,
    row_height: f32,
    offset: f32,
) -> (f32, f32) {
    let q = p * scale;
    let width = brick_width.max(1e-4);
    let height = row_height.max(1e-4);
    let row = (q.y / height).floor();
    let shift = if (row as i32) & 1 == 0 {
        width * offset
    } else {
        0.0
    };
    let brick = ((q.x + shift) / width).floor();
    let x = q.x + shift - width * brick;
    let y = q.y - height * row;
    let tint = (unit(hash2u(row as i32 as u32, brick as i32 as u32)) + bias).clamp(0.0, 1.0);
    let edge = x.min(y).min((width - x).min(height - y));
    let mut mortar = 0.0;
    if edge < mortar_size {
        mortar = 1.0;
        if mortar_smooth > 0.0 {
            mortar = smoothstep(0.0, mortar_smooth, 1.0 - edge / mortar_size.max(1e-6));
        }
    }
    (tint, mortar)
}
fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}
fn safe_smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0).max(1e-6)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}
pub fn luminance(c: Vec3) -> f32 {
    c.dot(Vec3::new(0.2126, 0.7152, 0.0722))
}
pub fn rgb_to_hsv(c: Vec3) -> Vec3 {
    let high = c.max_element();
    let low = c.min_element();
    let delta = high - low;
    let mut h = 0.0;
    if delta > 0.0 {
        h = if high == c.x {
            (c.y - c.z) / delta
        } else if high == c.y {
            2.0 + (c.z - c.x) / delta
        } else {
            4.0 + (c.x - c.y) / delta
        };
        h = fract(h / 6.0 + 1.0);
    }
    Vec3::new(h, if high > 0.0 { delta / high } else { 0.0 }, high)
}
fn fract(x: f32) -> f32 {
    x - x.floor()
}
pub fn hsv_to_rgb(c: Vec3) -> Vec3 {
    let h = fract(c.x) * 6.0;
    let f = |k: f32| {
        let t = fract((h + k) / 6.0) * 6.0;
        t.min(4.0 - t).clamp(0.0, 1.0)
    };
    let s = c.y.clamp(0.0, 1.0);
    Vec3::new(
        c.z - c.z * s * f(5.0),
        c.z - c.z * s * f(3.0),
        c.z - c.z * s * f(1.0),
    )
}
pub fn blend(mode: BlendMode, fac: f32, a: Vec3, b: Vec3) -> Vec3 {
    let one = Vec3::ONE;
    let per = |f: fn(f32, f32) -> f32| Vec3::new(f(a.x, b.x), f(a.y, b.y), f(a.z, b.z));
    let r = match mode {
        BlendMode::Mix => b,
        BlendMode::Add => a + b,
        BlendMode::Multiply => a * b,
        BlendMode::Screen => one - (one - a) * (one - b),
        BlendMode::Overlay => per(|a, b| {
            if a < 0.5 {
                2.0 * a * b
            } else {
                1.0 - 2.0 * (1.0 - a) * (1.0 - b)
            }
        }),
        BlendMode::Subtract => a - b,
        BlendMode::Divide => per(|a, b| if b != 0.0 { a / b } else { 0.0 }),
        BlendMode::Difference => (a - b).abs(),
        BlendMode::Darken => a.min(b),
        BlendMode::Lighten => a.max(b),
        BlendMode::Dodge => per(|a, b| {
            if b < 1.0 {
                (a / (1.0 - b).max(1e-6)).min(1.0)
            } else {
                1.0
            }
        }),
        BlendMode::Burn => per(|a, b| {
            if b > 0.0 {
                (1.0 - (1.0 - a) / b.max(1e-6)).max(0.0)
            } else {
                0.0
            }
        }),
        BlendMode::SoftLight => {
            let screen = one - (one - a) * (one - b);
            (one - a) * b * a + a * screen
        }
        BlendMode::LinearLight => a + 2.0 * b - one,
        BlendMode::Hue | BlendMode::Saturation | BlendMode::Color | BlendMode::Value => {
            let (ha, hb) = (rgb_to_hsv(a), rgb_to_hsv(b));
            match mode {
                BlendMode::Hue if hb.y > 0.0 => hsv_to_rgb(Vec3::new(hb.x, ha.y, ha.z)),
                BlendMode::Saturation if ha.y > 0.0 => hsv_to_rgb(Vec3::new(ha.x, hb.y, ha.z)),
                BlendMode::Color if hb.y > 0.0 => hsv_to_rgb(Vec3::new(hb.x, hb.y, ha.z)),
                BlendMode::Value => hsv_to_rgb(Vec3::new(ha.x, ha.y, hb.z)),
                _ => a,
            }
        }
    };
    a.lerp(r, fac.clamp(0.0, 1.0))
}
pub fn rotate_euler(v: Vec3, degrees: Vec3) -> Vec3 {
    let a = degrees * (PI / 180.0);
    let (sx, cx) = a.x.sin_cos();
    let (sy, cy) = a.y.sin_cos();
    let (sz, cz) = a.z.sin_cos();
    let x = Vec3::new(v.x, v.y * cx - v.z * sx, v.y * sx + v.z * cx);
    let y = Vec3::new(x.x * cy + x.z * sy, x.y, -x.x * sy + x.z * cy);
    Vec3::new(y.x * cz - y.y * sz, y.x * sz + y.y * cz, y.z)
}
pub fn rotate_euler_inverse(v: Vec3, degrees: Vec3) -> Vec3 {
    let a = -degrees * (PI / 180.0);
    let (sx, cx) = a.x.sin_cos();
    let (sy, cy) = a.y.sin_cos();
    let (sz, cz) = a.z.sin_cos();
    let z = Vec3::new(v.x * cz - v.y * sz, v.x * sz + v.y * cz, v.z);
    let y = Vec3::new(z.x * cy + z.z * sy, z.y, -z.x * sy + z.z * cy);
    Vec3::new(y.x, y.y * cx - y.z * sx, y.y * sx + y.z * cx)
}
pub fn fresnel_dielectric(cosine: f32, eta: f32) -> f32 {
    let c = cosine.abs();
    let g2 = eta * eta - 1.0 + c * c;
    if g2 <= 0.0 {
        return 1.0;
    }
    let g = g2.sqrt();
    let a = (g - c) / (g + c);
    let b = (c * (g + c) - 1.0) / (c * (g - c) + 1.0);
    0.5 * a * a * (1.0 + b * b)
}
fn safe_mod(a: f32, b: f32) -> f32 {
    if b != 0.0 {
        a - b * (a / b).floor()
    } else {
        0.0
    }
}
fn wrap(x: f32, lo: f32, hi: f32) -> f32 {
    let span = hi - lo;
    if span != 0.0 {
        x - span * ((x - lo) / span).floor()
    } else {
        lo
    }
}
fn snap(x: f32, increment: f32) -> f32 {
    if increment != 0.0 {
        (x / increment).floor() * increment
    } else {
        0.0
    }
}
fn pingpong(x: f32, scale: f32) -> f32 {
    if scale == 0.0 {
        return 0.0;
    }
    (fract((x - scale) / (scale * 2.0)) * scale * 2.0 - scale).abs()
}
fn smooth_min(a: f32, b: f32, k: f32) -> f32 {
    if k <= 0.0 {
        return a.min(b);
    }
    let h = (k - (a - b).abs()).max(0.0) / k;
    a.min(b) - h * h * h * k / 6.0
}
pub(crate) fn math(op: MathOp, a: f32, b: f32, c: f32) -> f32 {
    use MathOp::*;
    match op {
        Add => a + b,
        Subtract => a - b,
        Multiply => a * b,
        Divide => {
            if b != 0.0 {
                a / b
            } else {
                0.0
            }
        }
        MultiplyAdd => a * b + c,
        Power => a.max(0.0).powf(b),
        Logarithm => {
            if a > 0.0 && b > 0.0 && b != 1.0 {
                a.max(1e-30).ln() / b.max(1e-30).ln()
            } else {
                0.0
            }
        }
        Sqrt => a.max(0.0).sqrt(),
        Absolute => a.abs(),
        Exponent => a.min(80.0).exp(),
        Minimum => a.min(b),
        Maximum => a.max(b),
        LessThan => f32::from(a < b),
        GreaterThan => f32::from(a > b),
        Sign => {
            if a > 0.0 {
                1.0
            } else if a < 0.0 {
                -1.0
            } else {
                0.0
            }
        }
        SmoothMin => smooth_min(a, b, c),
        SmoothMax => -smooth_min(-a, -b, c),
        Round => (a + 0.5).floor(),
        Floor => a.floor(),
        Ceil => a.ceil(),
        Fraction => fract(a),
        Modulo => safe_mod(a, b),
        Wrap => wrap(a, c, b),
        Snap => snap(a, b),
        PingPong => pingpong(a, b),
        Sine => a.sin(),
        Cosine => a.cos(),
        Tangent => a.tan(),
        Arctan2 => a.atan2(b),
        Smoothstep => safe_smoothstep(b, c, a),
    }
}
pub(crate) fn vector_math(op: VectorOp, a: Vec3, b: Vec3, s: f32) -> Vec3 {
    use VectorOp::*;
    let per = |f: fn(f32, f32) -> f32| Vec3::new(f(a.x, b.x), f(a.y, b.y), f(a.z, b.z));
    match op {
        Add => a + b,
        Subtract => a - b,
        Multiply => a * b,
        Divide => per(|a, b| if b != 0.0 { a / b } else { 0.0 }),
        Scale => a * s,
        Cross => a.cross(b),
        Dot => Vec3::splat(a.dot(b)),
        Length => Vec3::splat(a.length()),
        Distance => Vec3::splat(a.distance(b)),
        Normalize => a.normalize_or_zero(),
        Reflect => {
            if b.dot(b) > 0.0 {
                let n = b.normalize();
                a - 2.0 * a.dot(n) * n
            } else {
                a
            }
        }
        Project => {
            if b.dot(b) > 0.0 {
                b * (a.dot(b) / b.dot(b))
            } else {
                Vec3::ZERO
            }
        }
        Minimum => a.min(b),
        Maximum => a.max(b),
        Absolute => a.abs(),
        Floor => a.floor(),
        Fraction => a - a.floor(),
        Modulo => per(safe_mod),
        Sine => Vec3::new(a.x.sin(), a.y.sin(), a.z.sin()),
        Cosine => Vec3::new(a.x.cos(), a.y.cos(), a.z.cos()),
    }
}

// ---------------------------------------------------------------- graph

/// The shading inputs one evaluation sees, as `ShaderInput` on the GPU.
#[derive(Clone, Copy, Debug)]
pub struct Coords {
    pub uv: Vec2,
    pub generated: Vec3,
    pub position: Vec3,
    pub normal: Vec3,
    pub view_direction: Vec3,
    pub tangent: Vec3,
    pub bitangent: Vec3,
    pub generated_dt: Vec3,
    pub generated_db: Vec3,
    pub uv_dt: Vec2,
    pub uv_db: Vec2,
}

impl Coords {
    /// A flat swatch: uv and generated span 0..1 across the image.
    pub fn flat(u: f32, v: f32) -> Self {
        Self {
            // Images store their top row first, so V runs down.
            uv: Vec2::new(u, 1.0 - v),
            generated: Vec3::new(u, v, 0.5),
            position: Vec3::new(u * 2.0 - 1.0, v * 2.0 - 1.0, 0.0),
            normal: Vec3::Z,
            view_direction: Vec3::Z,
            tangent: Vec3::X,
            bitangent: Vec3::Y,
            generated_dt: Vec3::new(0.5, 0.0, 0.0),
            generated_db: Vec3::new(0.0, 0.5, 0.0),
            uv_dt: Vec2::new(0.5, 0.0),
            uv_db: Vec2::new(0.0, -0.5),
        }
    }
}

/// Evaluates outputs of one graph for one material.
pub struct Evaluator<'a> {
    graph: &'a ShaderGraph,
    material: &'a Material,
    cache: HashMap<u32, Vec<Vec3>>,
}

impl<'a> Evaluator<'a> {
    pub fn new(graph: &'a ShaderGraph, material: &'a Material) -> Self {
        Self {
            graph,
            material,
            cache: HashMap::new(),
        }
    }

    /// The value of `input` on `node` at `at` (floats in x).
    pub fn input(&mut self, node: &Node, name: &str, at: &Coords) -> Vec3 {
        let Some(def) = node.kind.input(name) else {
            return Vec3::ZERO;
        };
        let graph = self.graph;
        if let Some(link) = graph.link_into(node.id, name)
            && let Some(from) = graph.node(link.from)
            && let Some(out) = from.kind.output(&link.output)
        {
            let index = from
                .kind
                .outputs()
                .iter()
                .position(|o| o.name == out.name)
                .unwrap_or(0);
            let value = self.outputs(from, at)[index];
            return convert(value, out.ty, def.ty);
        }
        match def.fallback {
            Fallback::Value(default) => {
                let v = node.value(name).unwrap_or(default);
                match def.ty {
                    SocketType::Float => Vec3::new(v.float(), 0.0, 0.0),
                    _ => Vec3::from_array(v.vec3()),
                }
            }
            Fallback::Coord(Coord::Generated) => at.generated,
            Fallback::Coord(Coord::Uv) => at.uv.extend(0.0),
            Fallback::Coord(Coord::Normal) => at.normal,
            Fallback::Coord(Coord::Position) => at.position,
            Fallback::Coord(Coord::Id) => Vec3::ZERO,
            Fallback::Material => material_value(self.material, name)
                .map(|v| match def.ty {
                    SocketType::Float => Vec3::new(v.float(), 0.0, 0.0),
                    _ => Vec3::from_array(v.vec3()),
                })
                .unwrap_or(Vec3::ZERO),
            Fallback::None => Vec3::ZERO,
        }
    }

    fn f(&mut self, node: &Node, name: &str, at: &Coords) -> f32 {
        self.input(node, name, at).x
    }

    /// Every output of `node`, in declaration order.
    pub fn outputs(&mut self, node: &Node, at: &Coords) -> Vec<Vec3> {
        if let Some(cached) = self.cache.get(&node.id) {
            return cached.clone();
        }
        let values = self.compute(node, at);
        self.cache.insert(node.id, values.clone());
        values
    }

    fn compute(&mut self, node: &Node, at: &Coords) -> Vec<Vec3> {
        let s = Vec3::splat;
        let x = |v: f32| Vec3::new(v, 0.0, 0.0);
        match &node.kind {
            NodeKind::TextureCoordinate => vec![
                at.generated,
                at.uv.extend(0.0),
                at.generated * 2.0 - Vec3::ONE,
                at.position,
                at.normal,
                {
                    let i = -at.view_direction;
                    i - 2.0 * i.dot(at.normal) * at.normal
                },
            ],
            NodeKind::Mapping { mode } => {
                let v = self.input(node, "vector", at);
                let location = self.input(node, "location", at);
                let rotation = self.input(node, "rotation", at);
                let scale = self.input(node, "scale", at);
                let safe = Vec3::select(scale.cmpeq(Vec3::ZERO), Vec3::ONE, scale);
                vec![match mode {
                    MappingMode::Point => rotate_euler(v * scale, rotation) + location,
                    MappingMode::Texture => rotate_euler_inverse(v - location, rotation) / safe,
                    MappingMode::Vector => rotate_euler(v * scale, rotation),
                    MappingMode::Normal => rotate_euler(v / safe, rotation).normalize_or_zero(),
                }]
            }
            NodeKind::Noise => {
                let p = self.input(node, "vector", at);
                let (scale, detail, roughness, distortion) = (
                    self.f(node, "scale", at),
                    self.f(node, "detail", at),
                    self.f(node, "roughness", at),
                    self.f(node, "distortion", at),
                );
                vec![
                    x(noise(p, scale, detail, roughness, distortion)),
                    noise_color(p, scale, detail, roughness, distortion),
                ]
            }
            NodeKind::Voronoi { feature } => {
                let p = self.input(node, "vector", at);
                let scale = self.f(node, "scale", at);
                let randomness = self.f(node, "randomness", at);
                if *feature == VoronoiFeature::Edge {
                    let d = voronoi_edge(p, scale, randomness);
                    vec![x(d), s(d), p]
                } else {
                    let (d, c, position) =
                        voronoi(p, scale, randomness, *feature == VoronoiFeature::F2);
                    vec![x(d), c, position]
                }
            }
            NodeKind::Wave {
                wave: kind,
                direction,
                profile,
            } => {
                let p = self.input(node, "vector", at);
                let f = wave(
                    p,
                    kind.index() as u32,
                    direction.index() as u32,
                    profile.index() as u32,
                    self.f(node, "scale", at),
                    self.f(node, "distortion", at),
                    self.f(node, "detail", at),
                    self.f(node, "detail_scale", at),
                    self.f(node, "detail_roughness", at),
                    self.f(node, "phase", at),
                );
                vec![s(f), x(f)]
            }
            NodeKind::Checker => {
                let p = self.input(node, "vector", at);
                let c1 = self.input(node, "color1", at);
                let c2 = self.input(node, "color2", at);
                let f = checker(p, self.f(node, "scale", at));
                vec![c2.lerp(c1, f), x(f)]
            }
            NodeKind::Gradient { gradient: kind } => {
                let p = self.input(node, "vector", at);
                let f = gradient(p, kind.index() as u32).clamp(0.0, 1.0);
                vec![s(f), x(f)]
            }
            NodeKind::Brick => {
                let p = self.input(node, "vector", at);
                let (tint, mortar) = brick(
                    p,
                    self.f(node, "scale", at),
                    self.f(node, "mortar_size", at),
                    self.f(node, "mortar_smooth", at),
                    self.f(node, "bias", at),
                    self.f(node, "brick_width", at),
                    self.f(node, "row_height", at),
                    self.f(node, "offset", at),
                );
                let c1 = self.input(node, "color1", at);
                let c2 = self.input(node, "color2", at);
                let m = self.input(node, "mortar", at);
                vec![c1.lerp(c2, tint).lerp(m, mortar), x(mortar)]
            }
            NodeKind::Ridged => {
                let p = self.input(node, "vector", at);
                vec![x(ridged(
                    p,
                    self.f(node, "scale", at),
                    self.f(node, "detail", at),
                    self.f(node, "dimension", at),
                    self.f(node, "lacunarity", at),
                    self.f(node, "offset", at),
                    self.f(node, "gain", at),
                ))]
            }
            NodeKind::ImageTexture { slot } => {
                let p = self.input(node, "vector", at);
                let t = sample_image(self.material, *slot, Vec2::new(p.x, p.y));
                vec![t.truncate(), x(t.w)]
            }
            NodeKind::ColorRamp {
                interpolation,
                stops,
            } => {
                let t = self.f(node, "fac", at).clamp(0.0, 1.0);
                let c = ramp(*interpolation, stops, t);
                vec![c.truncate(), x(c.w)]
            }
            NodeKind::Mix { blend: mode, clamp } => {
                let fac = self.f(node, "fac", at);
                let a = self.input(node, "a", at);
                let b = self.input(node, "b", at);
                let mut r = blend(*mode, fac, a, b);
                if *clamp {
                    r = r.clamp(Vec3::ZERO, Vec3::ONE);
                }
                vec![r]
            }
            NodeKind::Math { op, clamp } => {
                let a = self.f(node, "a", at);
                let b = if op.arity() >= 2 {
                    self.f(node, "b", at)
                } else {
                    0.0
                };
                let c = if op.arity() >= 3 {
                    self.f(node, "c", at)
                } else {
                    0.0
                };
                let mut v = math(*op, a, b, c);
                if *clamp {
                    v = v.clamp(0.0, 1.0);
                }
                vec![x(v)]
            }
            NodeKind::VectorMath { op } => {
                let a = self.input(node, "a", at);
                let b = if op.arity() >= 2 && *op != VectorOp::Scale {
                    self.input(node, "b", at)
                } else {
                    Vec3::ZERO
                };
                let scale = if *op == VectorOp::Scale {
                    self.f(node, "scale", at)
                } else {
                    1.0
                };
                let r = vector_math(*op, a, b, scale);
                if op.scalar_result() {
                    vec![r, x(r.x)]
                } else {
                    vec![r, x(r.length())]
                }
            }
            NodeKind::MapRange { mode, clamp } => {
                let v = self.f(node, "value", at);
                let (a, b) = (self.f(node, "from_min", at), self.f(node, "from_max", at));
                let (c, d) = (self.f(node, "to_min", at), self.f(node, "to_max", at));
                let mut f = if b != a { (v - a) / (b - a) } else { 0.0 };
                match mode {
                    MapRangeMode::Linear => {}
                    MapRangeMode::Stepped => {
                        let steps = self.f(node, "steps", at);
                        f = if steps > 0.0 {
                            (f * (steps + 1.0)).floor() / steps
                        } else {
                            0.0
                        };
                    }
                    MapRangeMode::Smoothstep => {
                        f = f.clamp(0.0, 1.0);
                        f = f * f * (3.0 - 2.0 * f);
                    }
                }
                let mut r = c + f * (d - c);
                if *clamp && *mode != MapRangeMode::Smoothstep {
                    r = r.clamp(c.min(d), c.max(d));
                }
                vec![x(r)]
            }
            NodeKind::SeparateXyz => {
                let v = self.input(node, "vector", at);
                vec![x(v.x), x(v.y), x(v.z)]
            }
            NodeKind::CombineXyz => vec![Vec3::new(
                self.f(node, "x", at),
                self.f(node, "y", at),
                self.f(node, "z", at),
            )],
            NodeKind::SeparateColor { model } => {
                let c = self.input(node, "color", at);
                let h = match model {
                    ColorModel::Rgb => c,
                    ColorModel::Hsv => rgb_to_hsv(c),
                };
                vec![x(h.x), x(h.y), x(h.z)]
            }
            NodeKind::CombineColor { model } => {
                let c = Vec3::new(
                    self.f(node, "r", at),
                    self.f(node, "g", at),
                    self.f(node, "b", at),
                );
                vec![match model {
                    ColorModel::Rgb => c,
                    ColorModel::Hsv => hsv_to_rgb(c),
                }]
            }
            NodeKind::Value => vec![x(self.f(node, "value", at))],
            NodeKind::Rgb => vec![self.input(node, "color", at)],
            NodeKind::Bump { invert } => {
                let strength = self.f(node, "strength", at);
                let distance = self.f(node, "distance", at);
                let normal = self.input(node, "normal", at);
                let h = self.f(node, "height", at);
                let step = 0.002;
                let mut heights = [0.0; 2];
                for (i, (along, shift, uv)) in [
                    (at.tangent, at.generated_dt, at.uv_dt),
                    (at.bitangent, at.generated_db, at.uv_db),
                ]
                .into_iter()
                .enumerate()
                {
                    let shifted = Coords {
                        position: at.position + along * step,
                        generated: at.generated + shift * step,
                        uv: at.uv + uv * step,
                        ..*at
                    };
                    let mut sub = Evaluator::new(self.graph, self.material);
                    heights[i] = sub.f(node, "height", &shifted);
                }
                let gradient =
                    (at.tangent * (heights[0] - h) + at.bitangent * (heights[1] - h)) / step;
                let d = if *invert { -distance } else { distance };
                let bumped = (normal - gradient * d).normalize_or(normal);
                vec![
                    normal
                        .lerp(bumped, strength.clamp(0.0, 1.0))
                        .normalize_or(normal),
                ]
            }
            NodeKind::NormalMap => {
                let strength = self.f(node, "strength", at);
                let c = self.input(node, "color", at);
                let mut m = c * 2.0 - Vec3::ONE;
                m.x *= strength;
                m.y *= strength;
                let n = at.tangent * m.x + at.bitangent * m.y + at.normal * m.z;
                vec![n.normalize_or(at.normal)]
            }
            NodeKind::Fresnel => {
                let ior = self.f(node, "ior", at);
                let n = self.input(node, "normal", at);
                vec![x(fresnel_dielectric(
                    at.view_direction.dot(n),
                    ior.max(1.0001),
                ))]
            }
            NodeKind::LayerWeight => {
                let blend = self.f(node, "blend", at).clamp(0.0, 0.99999);
                let n = self.input(node, "normal", at);
                let d = at.view_direction.dot(n);
                let fresnel = fresnel_dielectric(d, 1.0 / (1.0 - blend).max(1e-5));
                let exponent = if blend < 0.5 {
                    2.0 * blend
                } else {
                    0.5 / (1.0 - blend)
                };
                vec![x(fresnel), x(1.0 - d.abs().powf(exponent))]
            }
            NodeKind::OpenPbrSurface => {
                vec![self.input(node, "base_color", at)]
            }
            NodeKind::MaterialOutput => Vec::new(),
        }
    }
}

fn convert(v: Vec3, from: SocketType, to: SocketType) -> Vec3 {
    use SocketType::*;
    match (from, to) {
        (a, b) if a == b => v,
        (Float, Color | Vector) => Vec3::splat(v.x),
        (Color, Float) => Vec3::new(luminance(v), 0.0, 0.0),
        (Vector, Float) => Vec3::new((v.x + v.y + v.z) / 3.0, 0.0, 0.0),
        _ => v,
    }
}

/// The color ramp at `t`, as the generated code chains it.
pub fn ramp(interpolation: RampInterpolation, stops: &[RampStop], t: f32) -> Vec4 {
    let mut c = stops
        .first()
        .map_or(Vec4::new(0.0, 0.0, 0.0, 1.0), |s| Vec4::from_array(s.color));
    for pair in stops.windows(2) {
        let (a, b) = (pair[0].position, pair[1].position);
        let next = Vec4::from_array(pair[1].color);
        let f = ((t - a) / (b - a).max(1e-6)).clamp(0.0, 1.0);
        c = match interpolation {
            RampInterpolation::Linear => c.lerp(next, f),
            RampInterpolation::Ease => c.lerp(next, f * f * (3.0 - 2.0 * f)),
            RampInterpolation::Constant => {
                if t >= b {
                    next
                } else {
                    c
                }
            }
        };
    }
    c
}

fn sample_image(material: &Material, slot: ImageSlot, uv: Vec2) -> Vec4 {
    let Some(image) = &material.textures[slot.index()] else {
        return Vec4::ONE;
    };
    let (w, h) = (image.width as usize, image.height as usize);
    let x = ((uv.x - uv.x.floor()) * w as f32) as usize % w;
    let y = ((uv.y - uv.y.floor()) * h as f32) as usize % h;
    let p = &image.rgba[(y * w + x) * 4..(y * w + x) * 4 + 4];
    let srgb = matches!(slot, ImageSlot::BaseColor | ImageSlot::Emission);
    let channel = |i: usize| {
        let v = p[i] as f32 / 255.0;
        if srgb && i < 3 {
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        } else {
            v
        }
    };
    Vec4::new(channel(0), channel(1), channel(2), channel(3))
}

/// An 8-bit sRGB RGBA thumbnail, top row first.
#[derive(Clone, Debug, PartialEq)]
pub struct Preview {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

fn encode(c: Vec3) -> [u8; 3] {
    c.to_array().map(|v| {
        let v = v.clamp(0.0, 1.0);
        let s = if v <= 0.0031308 {
            v * 12.92
        } else {
            1.055 * v.powf(1.0 / 2.4) - 0.055
        };
        (s * 255.0 + 0.5) as u8
    })
}

/// A thumbnail of `node`'s main output: a flat swatch for values and
/// textures (floats in gray), or a lit sphere for the OpenPBR Surface.
pub fn preview(
    graph: &ShaderGraph,
    material: &Material,
    node: u32,
    width: u32,
    height: u32,
) -> Option<Preview> {
    let target = graph.node(node)?;
    if target.kind.outputs().is_empty() || width == 0 || height == 0 {
        return None;
    }
    if target.kind == NodeKind::OpenPbrSurface {
        return Some(sphere_preview(graph, material, target, width, height));
    }
    let outputs = target.kind.outputs();
    // Show what the graph uses: the first linked output, else the first
    // color output, else the first output.
    let linked = outputs.iter().position(|o| {
        graph
            .links
            .iter()
            .any(|link| link.from == node && link.output == o.name)
    });
    let index = linked
        .or_else(|| outputs.iter().position(|o| o.ty == SocketType::Color))
        .unwrap_or(0);
    let ty = outputs[index].ty;
    let mut rgba = Vec::with_capacity((width * height * 4) as usize);
    // Swatches keep square texels: the longer side spans 0..1.
    let span = width.max(height) as f32;
    for y in 0..height {
        for x in 0..width {
            let u = (x as f32 + 0.5) / span;
            let v = 1.0 - (y as f32 + 0.5) / span;
            let mut evaluator = Evaluator::new(graph, material);
            let value = evaluator.outputs(target, &Coords::flat(u, v))[index];
            let color = match ty {
                SocketType::Float => Vec3::splat(value.x),
                _ => value,
            };
            let [r, g, b] = encode(color);
            rgba.extend_from_slice(&[r, g, b, 255]);
        }
    }
    Some(Preview {
        width,
        height,
        rgba,
    })
}

fn sphere_preview(
    graph: &ShaderGraph,
    material: &Material,
    node: &Node,
    width: u32,
    height: u32,
) -> Preview {
    let radius = width.min(height) as f32 * 0.46;
    let center = Vec2::new(width as f32 * 0.5, height as f32 * 0.5);
    let light = Vec3::new(-0.45, 0.6, 0.66).normalize();
    let mut rgba = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            let d = (Vec2::new(x as f32 + 0.5, y as f32 + 0.5) - center) / radius;
            let r2 = d.length_squared();
            if r2 > 1.0 {
                rgba.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            let n = Vec3::new(d.x, -d.y, (1.0 - r2).sqrt());
            let generated = n * 0.5 + Vec3::splat(0.5);
            let tangent = Vec3::Y.cross(n).normalize_or(Vec3::X);
            let at = Coords {
                uv: Vec2::new(n.x.atan2(n.z) / TAU + 0.5, n.y.clamp(-1.0, 1.0).acos() / PI),
                generated,
                position: n,
                normal: n,
                view_direction: Vec3::Z,
                tangent,
                bitangent: n.cross(tangent),
                generated_dt: tangent * 0.5,
                generated_db: n.cross(tangent) * 0.5,
                uv_dt: Vec2::new(1.0 / TAU, 0.0),
                uv_db: Vec2::new(0.0, -1.0 / PI),
            };
            let mut e = Evaluator::new(graph, material);
            let base = e
                .input(node, "base_color", &at)
                .clamp(Vec3::ZERO, Vec3::ONE);
            let metal = e.input(node, "base_metalness", &at).x.clamp(0.0, 1.0);
            let rough = e.input(node, "specular_roughness", &at).x.clamp(0.03, 1.0);
            let coat = e.input(node, "coat_weight", &at).x.clamp(0.0, 1.0);
            let luminance = e.input(node, "emission_luminance", &at).x.max(0.0);
            let emission = e.input(node, "emission_color", &at) * luminance;
            let normal = e.input(node, "normal", &at).normalize_or(n);
            let ndl = normal.dot(light).max(0.0);
            let h = (light + Vec3::Z).normalize();
            let shininess = 2.0 / (rough * rough) - 1.5;
            let spec = normal.dot(h).max(0.0).powf(shininess.max(1.0)) * (shininess + 2.0) / 8.0;
            let f0 = Vec3::splat(0.04).lerp(base, metal);
            let diffuse = base * (1.0 - metal) * (0.18 + 0.82 * ndl);
            let coat_spec = normal.dot(h).max(0.0).powf(400.0) * 8.0 * coat;
            let ambient = Vec3::splat(0.06) * f0;
            let color =
                diffuse + f0 * spec * ndl + Vec3::splat(coat_spec * ndl) + ambient + emission;
            let [r, g, b] = encode(color);
            // Antialias the silhouette over one pixel.
            let edge = ((1.0 - r2.sqrt()) * radius).clamp(0.0, 1.0);
            rgba.extend_from_slice(&[r, g, b, (edge * 255.0) as u8]);
        }
    }
    Preview {
        width,
        height,
        rgba,
    }
}
