// Fast viewport denoiser for Rendered: an edge-aware a-trous wavelet filter
// (Dammertz et al. 2010) with SVGF's variance-guided luminance weights
// (Schied et al. 2017), guided by the film's albedo and normals. It runs on
// every GPU, including browsers without Open Image Denoise, and leaves the
// film itself untouched: only the displayed image is filtered.
//
// Appended to the render module (gpu_denoise.rs). Group 0 is the film:
// uniforms, accumulation, the display texture and the guides. Group 2 holds
// two scratch images of demodulated irradiance (rgb) and its variance (w),
// and the compact guides every filter tap reads.
@group(2) @binding(0) var<storage, read> denoise_in: array<vec4<f32>>;
@group(2) @binding(1) var<storage, read_write> denoise_out: array<vec4<f32>>;
// Per pixel: albedo as unorm8 rgb with a = 1 on surfaces, and the
// octahedral normal as two snorm16. A quarter of the guides' bytes.
@group(2) @binding(2) var<storage, read_write> denoise_features: array<vec2<u32>>;
// Pixel spacing of one a-trous level: 1, 2, 4, 8, 16.
override DENOISE_STEP: i32 = 1;

// Albedo floor for demodulation: dark texels keep their noise out of the
// irradiance their neighbours average.
const DENOISE_ALBEDO_FLOOR: f32 = 0.02;

struct DenoiseFeature { albedo: vec3<f32>, normal: vec3<f32>, surface: bool }

fn denoise_index(p: vec2<i32>) -> u32 {
    return u32(p.y) * u.image.x + u32(p.x);
}
fn denoise_clamp(p: vec2<i32>) -> vec2<i32> {
    return clamp(p, vec2(0), vec2<i32>(u.image.xy) - vec2(1));
}
// Mean albedo of the pixel's primary hits; white where they missed.
fn denoise_albedo_at(index: u32) -> vec3<f32> {
    let guide = denoise_guides[index];
    return guide.albedo.xyz / max(guide.albedo.w, 1.0);
}
fn denoise_oct(n: vec3<f32>) -> vec2<f32> {
    let p = n.xy / (abs(n.x) + abs(n.y) + abs(n.z));
    let folded = (1.0 - abs(p.yx)) * select(vec2(-1.0), vec2(1.0), p >= vec2(0.0));
    return select(p, folded, n.z < 0.0);
}
fn denoise_unoct(e: vec2<f32>) -> vec3<f32> {
    var n = vec3(e, 1.0 - abs(e.x) - abs(e.y));
    let t = max(-n.z, 0.0);
    n.x += select(t, -t, n.x >= 0.0);
    n.y += select(t, -t, n.y >= 0.0);
    return normalize(n);
}
fn denoise_feature(index: u32) -> DenoiseFeature {
    let packed = denoise_features[index];
    let albedo = unpack4x8unorm(packed.x);
    return DenoiseFeature(albedo.xyz, denoise_unoct(unpack2x16snorm(packed.y)), albedo.w > 0.5);
}
// Normal agreement; the environment (no normal) only agrees with itself.
fn normal_weight(a: DenoiseFeature, b: DenoiseFeature) -> f32 {
    if !a.surface || !b.surface { return select(0.0, 1.0, a.surface == b.surface); }
    var c = max(dot(a.normal, b.normal), 0.0);
    c *= c; c *= c; c *= c; c *= c; c *= c; c *= c; // c^64
    return c;
}
// The exponent of the albedo edge-stopping weight.
fn albedo_falloff(a: DenoiseFeature, b: DenoiseFeature) -> f32 {
    let d = a.albedo - b.albedo;
    return -dot(d, d) * 20.0;
}
// One tap of the B3-spline kernel: 1/16, 1/4, 3/8, 1/4, 1/16.
fn b3_spline(offset: i32) -> f32 {
    return select(select(1.0 / 16.0, 0.25, abs(offset) == 1), 0.375, offset == 0);
}

// Demodulated irradiance and the compact guides of each pixel.
@compute @workgroup_size(8, 8)
fn denoise_prepare(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x >= u.image.x || id.y >= u.image.y { return; }
    let index = id.y * u.image.x + id.x;
    let total = accumulation[index];
    let guide = denoise_guides[index];
    let weight = max(guide.albedo.w, 1.0);
    let albedo = guide.albedo.xyz / weight;
    let normal = guide.normal.xyz / weight;
    // Pixels whose primary hits mostly missed count as environment.
    let surface = dot(normal, normal) >= 0.25;
    let encoded = select(vec2(0.0), denoise_oct(normal), surface);
    denoise_features[index] = vec2(
        pack4x8unorm(vec4(albedo, select(0.0, 1.0, surface))),
        pack2x16snorm(encoded),
    );
    let color = total.xyz / max(total.w, 1.0);
    denoise_out[index] = vec4(color / max(albedo, vec3(DENOISE_ALBEDO_FLOOR)), 0.0);
}

// The spatial variance of irradiance luminance over a 5 x 5 window of the
// same surface: the noise estimate of a still film.
@compute @workgroup_size(8, 8)
fn denoise_variance(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x >= u.image.x || id.y >= u.image.y { return; }
    let p = vec2<i32>(id.xy);
    let index = id.y * u.image.x + id.x;
    let center = denoise_feature(index);
    var moments = vec2(0.0); var total = 0.0;
    for (var y = -2; y <= 2; y += 1) {
        for (var x = -2; x <= 2; x += 1) {
            let q = denoise_index(denoise_clamp(p + vec2(x, y)));
            let w = normal_weight(center, denoise_feature(q));
            let l = luminance(denoise_in[q].xyz);
            moments += w * vec2(l, l * l); total += w;
        }
    }
    moments /= max(total, 1e-6);
    denoise_out[index] = vec4(denoise_in[index].xyz, max(moments.y - moments.x * moments.x, 0.0));
}

// One a-trous level: a 5 x 5 B3-spline kernel at DENOISE_STEP spacing whose
// taps stop at normal and albedo edges and at luminance differences well
// beyond the local noise.
@compute @workgroup_size(8, 8)
fn denoise_atrous(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x >= u.image.x || id.y >= u.image.y { return; }
    let p = vec2<i32>(id.xy);
    let index = id.y * u.image.x + id.x;
    let center = denoise_in[index];
    let guide = denoise_feature(index);
    // A 3 x 3 Gaussian of the variance steadies the edge-stopping threshold.
    var variance = 0.0;
    for (var y = -1; y <= 1; y += 1) {
        for (var x = -1; x <= 1; x += 1) {
            let k = select(0.5, 1.0, x == 0) * select(0.5, 1.0, y == 0) * 0.25;
            variance += k * denoise_in[denoise_index(denoise_clamp(p + vec2(x, y)))].w;
        }
    }
    let l = luminance(center.xyz);
    let sharpness = -1.0 / (4.0 * sqrt(max(variance, 0.0)) + 1e-4);
    var sum = vec4(0.0); var weights = 0.0;
    for (var y = -2; y <= 2; y += 1) {
        for (var x = -2; x <= 2; x += 1) {
            let q = p + vec2(x, y) * DENOISE_STEP;
            if any(q < vec2(0)) || any(q >= vec2<i32>(u.image.xy)) { continue; }
            let other = denoise_index(q);
            let sample = denoise_in[other];
            var w = b3_spline(x) * b3_spline(y);
            if x != 0 || y != 0 {
                let feature = denoise_feature(other);
                let falloff = albedo_falloff(guide, feature) + abs(l - luminance(sample.xyz)) * sharpness;
                w *= normal_weight(guide, feature) * exp(falloff);
            }
            sum += vec4(w * sample.xyz, w * w * sample.w); weights += w;
        }
    }
    denoise_out[index] = vec4(sum.xyz / weights, sum.w / (weights * weights));
}

// Remodulate, tone map and composite the selection outline, as render_main
// displays a Rendered film.
@compute @workgroup_size(8, 8)
fn denoise_finish(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x >= u.image.x || id.y >= u.image.y { return; }
    let index = id.y * u.image.x + id.x;
    let color = denoise_in[index].xyz * max(denoise_albedo_at(index), vec3(DENOISE_ALBEDO_FLOOR));
    let coverage = denoise_guides[index].normal.w;
    textureStore(output, vec2<i32>(id.xy), vec4(composite_selection(view_display(color, u.settings.x), coverage), 1.0));
}
