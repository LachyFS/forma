// Supersolid shader library: hashes, noise, cellular and pattern textures,
// color utilities and tri-planar mapping. Custom WGSL surface code and node
// graphs both call these functions; `shader_graph::eval` mirrors them on the
// CPU for node previews. Every name starts with `ss_`.
//
// The renderer supplies four bridge functions next to this library:
//   ss_image(input, slot, uv) -> vec4<f32>   material image slot 0..4, filtered
//   ss_default_tangent(normal) -> vec3<f32>  the radial anisotropy tangent
//   ss_material_emission(input) -> vec4<f32> emission_color.rgb, emission_luminance
//   ss_material_subsurface(input) -> vec4<f32> radius_scale.rgb, subsurface_radius

const SS_PI: f32 = 3.14159265358979323846;
const SS_TAU: f32 = 6.28318530717958647692;

// ---------------------------------------------------------------- hashes
// Low-bias 32-bit integer hash (Wellons). Deterministic on every backend.
fn ss_hash_u32(value: u32) -> u32 {
    var x = value;
    x ^= x >> 16u; x *= 0x7feb352du;
    x ^= x >> 15u; x *= 0x846ca68bu;
    return x ^ (x >> 16u);
}
fn ss_hash2u(x: u32, y: u32) -> u32 { return ss_hash_u32(x ^ ss_hash_u32(y)); }
fn ss_hash3u(x: u32, y: u32, z: u32) -> u32 { return ss_hash_u32(x ^ ss_hash_u32(y ^ ss_hash_u32(z))); }
// 24 random bits as a float in [0, 1).
fn ss_unit(h: u32) -> f32 { return f32(h >> 8u) * (1.0 / 16777216.0); }
fn ss_cell(p: vec3<f32>) -> vec3<u32> { return bitcast<vec3<u32>>(vec3<i32>(floor(p))); }
// Hashes of float coordinates use their integer cell, so they are stable
// inside each unit cube. Scale the input for finer random fields.
fn ss_hash1(x: f32) -> f32 { return ss_unit(ss_hash_u32(bitcast<u32>(i32(floor(x))))); }
fn ss_hash2(p: vec2<f32>) -> f32 {
    let c = bitcast<vec2<u32>>(vec2<i32>(floor(p)));
    return ss_unit(ss_hash2u(c.x, c.y));
}
fn ss_hash3(p: vec3<f32>) -> f32 { let c = ss_cell(p); return ss_unit(ss_hash3u(c.x, c.y, c.z)); }
fn ss_hash33(p: vec3<f32>) -> vec3<f32> {
    let c = ss_cell(p);
    let h = ss_hash3u(c.x, c.y, c.z);
    return vec3(ss_unit(h), ss_unit(ss_hash_u32(h ^ 0x9e3779b9u)), ss_unit(ss_hash_u32(h ^ 0x85ebca6bu)));
}
// Random value in [0, 1) for an integer seed, such as `input.object_id`.
fn ss_random(seed: u32) -> f32 { return ss_unit(ss_hash_u32(seed)); }

// ---------------------------------------------------------------- noise
fn ss_grad3(hash: u32, v: vec3<f32>) -> f32 {
    let h = hash & 15u;
    let u = select(v.y, v.x, h < 8u);
    let w = select(select(v.z, v.x, h == 12u || h == 14u), v.y, h < 4u);
    return select(u, -u, (h & 1u) != 0u) + select(w, -w, (h & 2u) != 0u);
}
// Signed Perlin gradient noise, roughly -1 to 1.
fn ss_perlin(p: vec3<f32>) -> f32 {
    let i = floor(p);
    let f = p - i;
    let c = ss_cell(p);
    let u = f * f * f * (f * (f * 6.0 - 15.0) + 10.0);
    let n000 = ss_grad3(ss_hash3u(c.x, c.y, c.z), f);
    let n100 = ss_grad3(ss_hash3u(c.x + 1u, c.y, c.z), f - vec3(1.0, 0.0, 0.0));
    let n010 = ss_grad3(ss_hash3u(c.x, c.y + 1u, c.z), f - vec3(0.0, 1.0, 0.0));
    let n110 = ss_grad3(ss_hash3u(c.x + 1u, c.y + 1u, c.z), f - vec3(1.0, 1.0, 0.0));
    let n001 = ss_grad3(ss_hash3u(c.x, c.y, c.z + 1u), f - vec3(0.0, 0.0, 1.0));
    let n101 = ss_grad3(ss_hash3u(c.x + 1u, c.y, c.z + 1u), f - vec3(1.0, 0.0, 1.0));
    let n011 = ss_grad3(ss_hash3u(c.x, c.y + 1u, c.z + 1u), f - vec3(0.0, 1.0, 1.0));
    let n111 = ss_grad3(ss_hash3u(c.x + 1u, c.y + 1u, c.z + 1u), f - vec3(1.0, 1.0, 1.0));
    let x00 = mix(n000, n100, u.x); let x10 = mix(n010, n110, u.x);
    let x01 = mix(n001, n101, u.x); let x11 = mix(n011, n111, u.x);
    return 0.982 * mix(mix(x00, x10, u.y), mix(x01, x11, u.y), u.z);
}
// Fractal Brownian motion of Perlin noise: `detail` octaves (0 to 15, the
// fraction blends in the last one), each `roughness` times as strong and
// `lacunarity` times as fine as the one before. Returns 0 to 1, centred on 0.5.
fn ss_fbm(p: vec3<f32>, detail: f32, roughness: f32, lacunarity: f32) -> f32 {
    let d = clamp(detail, 0.0, 15.0);
    let octaves = u32(floor(d));
    var scale = 1.0; var amplitude = 1.0; var total = 0.0; var sum = 0.0;
    for (var i = 0u; i <= octaves; i += 1u) {
        sum += ss_perlin(p * scale) * amplitude;
        total += amplitude;
        amplitude *= clamp(roughness, 0.0, 1.0);
        scale *= lacunarity;
    }
    let base = 0.5 * sum / max(total, 1e-6) + 0.5;
    let rest = d - floor(d);
    if rest > 0.0 {
        let extra = sum + ss_perlin(p * scale) * amplitude;
        return mix(base, 0.5 * extra / max(total + amplitude, 1e-6) + 0.5, rest);
    }
    return base;
}
fn ss_distort(p: vec3<f32>, distortion: f32) -> vec3<f32> {
    if distortion == 0.0 { return p; }
    return p + vec3(
        ss_perlin(p + vec3(13.5, 7.25, 31.75)),
        ss_perlin(p + vec3(-19.5, 41.25, 5.5)),
        ss_perlin(p + vec3(27.75, -11.5, -23.25))) * distortion;
}
// The Noise node: scaled, distorted fBm. Returns 0 to 1.
fn ss_noise(p: vec3<f32>, scale: f32, detail: f32, roughness: f32, distortion: f32) -> f32 {
    return ss_fbm(ss_distort(p * scale, distortion), detail, roughness, 2.0);
}
// The Noise node's color output: three decorrelated fBm channels.
fn ss_noise_color(p: vec3<f32>, scale: f32, detail: f32, roughness: f32, distortion: f32) -> vec3<f32> {
    let q = ss_distort(p * scale, distortion);
    return vec3(
        ss_fbm(q, detail, roughness, 2.0),
        ss_fbm(q + vec3(97.25, 13.5, -51.75), detail, roughness, 2.0),
        ss_fbm(q + vec3(-38.5, 71.25, 29.0), detail, roughness, 2.0));
}
// Ridged multifractal (Musgrave): sharp crests, like eroded rock or veins.
fn ss_ridged(p: vec3<f32>, scale: f32, detail: f32, dimension: f32, lacunarity: f32, offset: f32, gain: f32) -> f32 {
    var q = p * scale;
    let falloff = pow(max(lacunarity, 1.0001), -dimension);
    var weight_scale = falloff;
    var signal = offset - abs(ss_perlin(q));
    signal *= signal;
    var value = signal;
    let octaves = u32(clamp(detail, 0.0, 15.0));
    for (var i = 1u; i <= octaves; i += 1u) {
        q *= lacunarity;
        let weight = clamp(signal * gain, 0.0, 1.0);
        signal = offset - abs(ss_perlin(q));
        signal *= signal * weight;
        value += signal * weight_scale;
        weight_scale *= falloff;
    }
    return value;
}

// ---------------------------------------------------------------- cellular
struct SsVoronoi { distance: f32, color: vec3<f32>, position: vec3<f32> }
// Voronoi cells with feature points jittered by `randomness` (0 is a grid).
// `second` selects the distance to the second-closest point (F2) instead of F1.
fn ss_voronoi(p: vec3<f32>, scale: f32, randomness: f32, second: bool) -> SsVoronoi {
    let q = p * scale;
    let cell = floor(q);
    let local = q - cell;
    var d1 = 8.0; var d2 = 8.0;
    var c1 = vec3(0.0); var c2 = vec3(0.0);
    var p1 = vec3(0.0); var p2 = vec3(0.0);
    for (var k = -1; k <= 1; k += 1) {
        for (var j = -1; j <= 1; j += 1) {
            for (var i = -1; i <= 1; i += 1) {
                let offset = vec3(f32(i), f32(j), f32(k));
                let point = offset + ss_hash33(cell + offset) * clamp(randomness, 0.0, 1.0);
                let d = length(point - local);
                if d < d1 {
                    d2 = d1; c2 = c1; p2 = p1;
                    d1 = d; c1 = cell + offset; p1 = point;
                } else if d < d2 {
                    d2 = d; c2 = cell + offset; p2 = point;
                }
            }
        }
    }
    if second {
        return SsVoronoi(d2, ss_hash33(c2 + vec3(0.5, 17.0, 3.0)), (cell + p2) / scale);
    }
    return SsVoronoi(d1, ss_hash33(c1 + vec3(0.5, 17.0, 3.0)), (cell + p1) / scale);
}
// Distance from `p` to the nearest Voronoi cell boundary, in scaled units.
fn ss_voronoi_edge(p: vec3<f32>, scale: f32, randomness: f32) -> f32 {
    let q = p * scale;
    let cell = floor(q);
    let local = q - cell;
    let r = clamp(randomness, 0.0, 1.0);
    var nearest = vec3(0.0); var best = 8.0;
    for (var k = -1; k <= 1; k += 1) {
        for (var j = -1; j <= 1; j += 1) {
            for (var i = -1; i <= 1; i += 1) {
                let offset = vec3(f32(i), f32(j), f32(k));
                let v = offset + ss_hash33(cell + offset) * r - local;
                let d = dot(v, v);
                if d < best { best = d; nearest = v; }
            }
        }
    }
    var edge = 8.0;
    for (var k = -1; k <= 1; k += 1) {
        for (var j = -1; j <= 1; j += 1) {
            for (var i = -1; i <= 1; i += 1) {
                let offset = vec3(f32(i), f32(j), f32(k));
                let v = offset + ss_hash33(cell + offset) * r - local;
                let between = v - nearest;
                if dot(between, between) > 1e-4 {
                    edge = min(edge, dot((nearest + v) * 0.5, normalize(between)));
                }
            }
        }
    }
    return edge;
}

// ---------------------------------------------------------------- patterns
// Bands (kind 0) or rings (kind 1) along x, y, z or diagonally (direction
// 0 to 3), with a sine (profile 0), saw (1) or triangle (2) profile.
fn ss_wave(p: vec3<f32>, kind: u32, direction: u32, profile: u32, scale: f32,
           distortion: f32, detail: f32, detail_scale: f32, detail_roughness: f32, phase: f32) -> f32 {
    let q = (p * scale + 0.000001) * 0.999999;
    var n = 0.0;
    if kind == 0u {
        n = select(select(select(q.x, q.y, direction == 1u), q.z, direction == 2u),
                   (q.x + q.y + q.z) * 0.5, direction == 3u) * 20.0;
    } else {
        var r = q;
        if direction == 0u { r.x = 0.0; } else if direction == 1u { r.y = 0.0; } else if direction == 2u { r.z = 0.0; }
        n = length(r) * 20.0;
    }
    n += phase;
    if distortion != 0.0 {
        n += distortion * (ss_fbm(q * detail_scale, detail, detail_roughness, 2.0) * 2.0 - 1.0);
    }
    if profile == 1u {
        let t = n / SS_TAU;
        return t - floor(t);
    }
    if profile == 2u {
        let t = n / SS_TAU;
        return abs(t - floor(t + 0.5)) * 2.0;
    }
    return 0.5 + 0.5 * sin(n - SS_PI * 0.5);
}
// 1 on the first color's squares, 0 on the second's.
fn ss_checker(p: vec3<f32>, scale: f32) -> f32 {
    let q = (p * scale + 0.000001) * 0.999999;
    let c = vec3<i32>(abs(floor(q)));
    let even = ((c.x & 1) == (c.y & 1)) == ((c.z & 1) == 0);
    return select(0.0, 1.0, even);
}
// Linear 0, quadratic 1, easing 2, diagonal 3, spherical 4, quadratic
// sphere 5, radial 6.
fn ss_gradient(p: vec3<f32>, kind: u32) -> f32 {
    switch kind {
        case 1u: { let r = max(p.x, 0.0); return r * r; }
        case 2u: { let r = clamp(p.x, 0.0, 1.0); let t = r * r; return 3.0 * t - 2.0 * t * r; }
        case 3u: { return (p.x + p.y) * 0.5; }
        case 4u: { return max(1.0 - length(p), 0.0); }
        case 5u: { let r = max(1.0 - length(p), 0.0); return r * r; }
        case 6u: { return atan2(p.y, p.x) / SS_TAU + 0.5; }
        default: { return p.x; }
    }
}
// Running-bond bricks. Returns (tint, mortar): tint is the per-brick random
// value shifted by `bias`, mortar is 1 in the joints.
fn ss_brick(p: vec3<f32>, scale: f32, mortar_size: f32, mortar_smooth: f32, bias: f32,
            brick_width: f32, row_height: f32, offset: f32) -> vec2<f32> {
    let q = p * scale;
    let width = max(brick_width, 1e-4);
    let height = max(row_height, 1e-4);
    let row = floor(q.y / height);
    let shift = select(0.0, width * offset, (i32(row) & 1) == 0);
    let brick = floor((q.x + shift) / width);
    let x = q.x + shift - width * brick;
    let y = q.y - height * row;
    let tint = clamp(ss_unit(ss_hash2u(bitcast<u32>(i32(row)), bitcast<u32>(i32(brick)))) + bias, 0.0, 1.0);
    let edge = min(min(x, y), min(width - x, height - y));
    var mortar = 0.0;
    if edge < mortar_size {
        mortar = 1.0;
        if mortar_smooth > 0.0 {
            mortar = smoothstep(0.0, mortar_smooth, 1.0 - edge / max(mortar_size, 1e-6));
        }
    }
    return vec2(tint, mortar);
}

// ---------------------------------------------------------------- color
fn ss_luminance(c: vec3<f32>) -> f32 { return dot(c, vec3(0.2126, 0.7152, 0.0722)); }
fn ss_srgb_to_linear(c: vec3<f32>) -> vec3<f32> {
    return select(pow((c + 0.055) / 1.055, vec3(2.4)), c / 12.92, c <= vec3(0.04045));
}
fn ss_linear_to_srgb(c: vec3<f32>) -> vec3<f32> {
    let v = max(c, vec3(0.0));
    return select(1.055 * pow(v, vec3(1.0 / 2.4)) - 0.055, v * 12.92, v <= vec3(0.0031308));
}
fn ss_rgb_to_hsv(c: vec3<f32>) -> vec3<f32> {
    let high = max(c.r, max(c.g, c.b));
    let low = min(c.r, min(c.g, c.b));
    let delta = high - low;
    var h = 0.0;
    if delta > 0.0 {
        if high == c.r { h = (c.g - c.b) / delta; }
        else if high == c.g { h = 2.0 + (c.b - c.r) / delta; }
        else { h = 4.0 + (c.r - c.g) / delta; }
        h = fract(h / 6.0 + 1.0);
    }
    return vec3(h, select(0.0, delta / high, high > 0.0), high);
}
fn ss_hsv_to_rgb(c: vec3<f32>) -> vec3<f32> {
    let k = vec3(5.0, 3.0, 1.0);
    let h = fract(c.x) * 6.0;
    let f = clamp(min(fract((h + k) / 6.0) * 6.0, 4.0 - fract((h + k) / 6.0) * 6.0), vec3(0.0), vec3(1.0));
    return c.z - c.z * clamp(c.y, 0.0, 1.0) * f;
}
// Photoshop-style blend of `b` over `a` by `fac`. Modes: mix 0, add 1,
// multiply 2, screen 3, overlay 4, subtract 5, divide 6, difference 7,
// darken 8, lighten 9, dodge 10, burn 11, soft light 12, linear light 13,
// hue 14, saturation 15, color 16, value 17.
fn ss_blend(mode: u32, fac: f32, a: vec3<f32>, b: vec3<f32>) -> vec3<f32> {
    var r = b;
    switch mode {
        case 1u: { r = a + b; }
        case 2u: { r = a * b; }
        case 3u: { r = vec3(1.0) - (vec3(1.0) - a) * (vec3(1.0) - b); }
        case 4u: { r = select(vec3(1.0) - 2.0 * (vec3(1.0) - a) * (vec3(1.0) - b), 2.0 * a * b, a < vec3(0.5)); }
        case 5u: { r = a - b; }
        case 6u: { r = select(vec3(0.0), a / b, b != vec3(0.0)); }
        case 7u: { r = abs(a - b); }
        case 8u: { r = min(a, b); }
        case 9u: { r = max(a, b); }
        case 10u: { r = select(vec3(1.0), min(a / max(vec3(1.0) - b, vec3(1e-6)), vec3(1.0)), b < vec3(1.0)); }
        case 11u: { r = select(vec3(0.0), max(vec3(1.0) - (vec3(1.0) - a) / max(b, vec3(1e-6)), vec3(0.0)), b > vec3(0.0)); }
        case 12u: { let screen = vec3(1.0) - (vec3(1.0) - a) * (vec3(1.0) - b); r = (vec3(1.0) - a) * b * a + a * screen; }
        case 13u: { r = a + 2.0 * b - vec3(1.0); }
        case 14u: { let ha = ss_rgb_to_hsv(a); let hb = ss_rgb_to_hsv(b); r = select(a, ss_hsv_to_rgb(vec3(hb.x, ha.y, ha.z)), hb.y > 0.0); }
        case 15u: { let ha = ss_rgb_to_hsv(a); let hb = ss_rgb_to_hsv(b); r = select(a, ss_hsv_to_rgb(vec3(ha.x, hb.y, ha.z)), ha.y > 0.0); }
        case 16u: { let ha = ss_rgb_to_hsv(a); let hb = ss_rgb_to_hsv(b); r = select(a, ss_hsv_to_rgb(vec3(hb.x, hb.y, ha.z)), hb.y > 0.0); }
        case 17u: { let ha = ss_rgb_to_hsv(a); let hb = ss_rgb_to_hsv(b); r = ss_hsv_to_rgb(vec3(ha.x, ha.y, hb.z)); }
        default: { r = b; }
    }
    return mix(a, r, clamp(fac, 0.0, 1.0));
}

// ---------------------------------------------------------------- geometry
// Rotate `v` by Euler angles in degrees, X then Y then Z.
fn ss_rotate_euler(v: vec3<f32>, degrees: vec3<f32>) -> vec3<f32> {
    let a = degrees * (SS_PI / 180.0);
    let cx = cos(a.x); let sx = sin(a.x);
    let cy = cos(a.y); let sy = sin(a.y);
    let cz = cos(a.z); let sz = sin(a.z);
    let x = vec3(v.x, v.y * cx - v.z * sx, v.y * sx + v.z * cx);
    let y = vec3(x.x * cy + x.z * sy, x.y, -x.x * sy + x.z * cy);
    return vec3(y.x * cz - y.y * sz, y.x * sz + y.y * cz, y.z);
}
fn ss_rotate_euler_inverse(v: vec3<f32>, degrees: vec3<f32>) -> vec3<f32> {
    let a = -degrees * (SS_PI / 180.0);
    let cx = cos(a.x); let sx = sin(a.x);
    let cy = cos(a.y); let sy = sin(a.y);
    let cz = cos(a.z); let sz = sin(a.z);
    let z = vec3(v.x * cz - v.y * sz, v.x * sz + v.y * cz, v.z);
    let y = vec3(z.x * cy + z.z * sy, z.y, -z.x * sy + z.z * cy);
    return vec3(y.x, y.y * cx - y.z * sx, y.y * sx + y.z * cx);
}
// Dielectric Fresnel reflectance for a relative index `eta` at `cosine`.
fn ss_fresnel_dielectric(cosine: f32, eta: f32) -> f32 {
    let c = abs(cosine);
    let g2 = eta * eta - 1.0 + c * c;
    if g2 <= 0.0 { return 1.0; }
    let g = sqrt(g2);
    let a = (g - c) / (g + c);
    let b = (c * (g + c) - 1.0) / (c * (g - c) + 1.0);
    return 0.5 * a * a * (1.0 + b * b);
}
// Blend weights of the three axis projections for normal `n`; higher
// `sharpness` narrows the seams.
fn ss_triplanar_weights(n: vec3<f32>, sharpness: f32) -> vec3<f32> {
    let w = pow(abs(n), vec3(max(sharpness, 1.0)));
    return w / max(w.x + w.y + w.z, 1e-6);
}
// Tri-planar Perlin fBm: noise projected along x, y and z and blended by
// the normal. Avoids the stretching of a single projection on curved parts.
fn ss_triplanar_fbm(p: vec3<f32>, n: vec3<f32>, scale: f32, detail: f32, roughness: f32, sharpness: f32) -> f32 {
    let w = ss_triplanar_weights(n, sharpness);
    let q = p * scale;
    return w.x * ss_fbm(vec3(q.y, q.z, 0.37), detail, roughness, 2.0)
         + w.y * ss_fbm(vec3(q.z, q.x, 0.71), detail, roughness, 2.0)
         + w.z * ss_fbm(vec3(q.x, q.y, 0.13), detail, roughness, 2.0);
}
// Tri-planar projection of a material image slot (see ss_image).
fn ss_triplanar_image(input: ShaderInput, slot: u32, p: vec3<f32>, n: vec3<f32>, scale: f32, sharpness: f32) -> vec4<f32> {
    let w = ss_triplanar_weights(n, sharpness);
    let q = p * scale;
    return w.x * ss_image(input, slot, q.yz) + w.y * ss_image(input, slot, q.zx) + w.z * ss_image(input, slot, q.xy);
}
// Perturb `normal` by the gradient of a height field sampled at the shading
// point (h) and one `delta` along `tangent` (h_t) and `bitangent` (h_b).
fn ss_bump(normal: vec3<f32>, tangent: vec3<f32>, bitangent: vec3<f32>, h: f32, h_t: f32, h_b: f32,
           delta: f32, strength: f32, distance: f32) -> vec3<f32> {
    let gradient = (tangent * (h_t - h) + bitangent * (h_b - h)) / max(delta, 1e-6);
    let bumped = normalize(normal - gradient * distance);
    return normalize(mix(normal, bumped, clamp(strength, 0.0, 1.0)));
}
// Tangent-space normal map (OpenGL convention, +Y) around the shading frame.
fn ss_normal_map(normal: vec3<f32>, tangent: vec3<f32>, bitangent: vec3<f32>, color: vec3<f32>, strength: f32) -> vec3<f32> {
    var m = color * 2.0 - vec3(1.0);
    m.x *= strength; m.y *= strength;
    let n = tangent * m.x + bitangent * m.y + normal * m.z;
    return select(normal, normalize(n), dot(n, n) > 1e-12);
}

// ---------------------------------------------------------------- math
fn ss_map_range(x: f32, from_min: f32, from_max: f32, to_min: f32, to_max: f32) -> f32 {
    let span = from_max - from_min;
    if span == 0.0 { return to_min; }
    return to_min + (x - from_min) / span * (to_max - to_min);
}
fn ss_smootherstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = clamp((x - edge0) / max(edge1 - edge0, 1e-6), 0.0, 1.0);
    return t * t * t * (t * (t * 6.0 - 15.0) + 10.0);
}
fn ss_smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = clamp((x - edge0) / max(edge1 - edge0, 1e-6), 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}
fn ss_safe_divide(a: f32, b: f32) -> f32 { return select(0.0, a / b, b != 0.0); }
fn ss_safe_mod(a: f32, b: f32) -> f32 { return select(0.0, a - b * floor(a / b), b != 0.0); }
fn ss_wrap(x: f32, lo: f32, hi: f32) -> f32 {
    let span = hi - lo;
    return select(lo, x - span * floor((x - lo) / span), span != 0.0);
}
fn ss_snap(x: f32, increment: f32) -> f32 { return select(0.0, floor(x / increment) * increment, increment != 0.0); }
fn ss_pingpong(x: f32, scale: f32) -> f32 {
    if scale == 0.0 { return 0.0; }
    return abs(fract((x - scale) / (scale * 2.0)) * scale * 2.0 - scale);
}
fn ss_smooth_min(a: f32, b: f32, k: f32) -> f32 {
    if k <= 0.0 { return min(a, b); }
    let h = max(k - abs(a - b), 0.0) / k;
    return min(a, b) - h * h * h * k / 6.0;
}
