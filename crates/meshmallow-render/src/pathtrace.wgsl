// Rendered mode: an OpenPBR Surface 1.1 path tracer. Concatenated after
// shader.wgsl. Native Metal keeps its own frozen integrator in shader.metal.
//
// Light transport: next event estimation with one light per vertex, chosen
// from a power-proportional distribution over analytic lights, emissive
// triangles and the environment, combined with BSDF sampling by the power
// heuristic. Lights are transparent to rays and hidden from camera rays.

const INV_TWO_PI: f32 = 0.15915494309189535;
const ALPHA_MIN: f32 = 2.0e-4;
const FUZZ_ROUGHNESS_MIN: f32 = 0.05;

// ----------------------------------------------------------------------------
// Light table (binding 3). Layout written by lights.rs.
const LT_ANALYTIC: u32 = 0u;
const LT_ENTRIES: u32 = 1u;
const LT_ENV_ENTRY: u32 = 2u;
const LT_FLAGS: u32 = 3u;
const LT_ENV_WIDTH: u32 = 4u;
const LT_ENV_HEIGHT: u32 = 5u;
const LT_TRIANGLE_SCALE: u32 = 6u;
const LT_ENV_PMF: u32 = 7u;
const LT_ENV_COS: u32 = 8u;
const LT_ENV_SIN: u32 = 9u;
const LT_ENV_STRENGTH: u32 = 10u;
const LT_CLAMP: u32 = 11u;
const LT_CDF: u32 = 12u;
const LT_TRIANGLES: u32 = 13u;
const LT_ENV_MARGINAL: u32 = 14u;
const LT_ENV_CONDITIONAL: u32 = 15u;
const LT_HEADER: u32 = 32u;
const LIGHT_STRIDE: u32 = 20u;
const FLAG_ENV_MAP: u32 = 1u;
const FLAG_TRANSPARENT: u32 = 2u;
const LIGHT_POINT: u32 = 0u;
const LIGHT_SPOT: u32 = 1u;
const LIGHT_SUN: u32 = 2u;
const LIGHT_RECT: u32 = 3u;
const LIGHT_DISK: u32 = 4u;

fn lt_u32(index: u32) -> u32 { return light_data[index]; }
fn lt_f32(index: u32) -> f32 { return bitcast<f32>(light_data[index]); }
fn lt_vec3(index: u32) -> vec3<f32> {
    return vec3(lt_f32(index), lt_f32(index + 1u), lt_f32(index + 2u));
}

struct AnalyticLight {
    position: vec3<f32>, kind: u32,
    // Radiance; intensity (W/sr) for points of zero radius, irradiance for a
    // sun of zero angle.
    radiance: vec3<f32>,
    // Sphere radius for point and spot, 1 - cos(half angle) for the sun.
    radius: f32,
    // Emission direction: spot axis, sun travel direction, area normal.
    direction: vec3<f32>, cos_angle: f32,
    // Half extents of area lights.
    axis_u: vec3<f32>, spot_scale: f32,
    axis_v: vec3<f32>, pmf: f32,
}
fn analytic_light(index: u32) -> AnalyticLight {
    let o = LT_HEADER + index * LIGHT_STRIDE;
    return AnalyticLight(
        lt_vec3(o), u32(lt_f32(o + 3u)), lt_vec3(o + 4u), lt_f32(o + 7u),
        lt_vec3(o + 8u), lt_f32(o + 11u), lt_vec3(o + 12u), lt_f32(o + 15u),
        lt_vec3(o + 16u), lt_f32(o + 19u));
}
struct LightSample {
    direction: vec3<f32>, distance: f32, radiance: vec3<f32>,
    // Solid-angle density including the selection probability, or the
    // selection probability alone for delta lights.
    pdf: f32, delta: bool,
}
fn no_light() -> LightSample { return LightSample(vec3(0.0, 1.0, 0.0), 0.0, vec3(0.0), 0.0, false); }

// First index whose inclusive cumulative value exceeds u.
fn search_cdf(offset: u32, count: u32, u: f32) -> u32 {
    var lo = 0u; var hi = count - 1u;
    loop {
        if lo >= hi { break; }
        let mid = (lo + hi) / 2u;
        if lt_f32(offset + mid) > u { hi = mid; } else { lo = mid + 1u; }
    }
    return lo;
}
fn cdf_before(offset: u32, index: u32) -> f32 {
    return select(0.0, lt_f32(offset + index - 1u), index > 0u);
}

fn triangle_area(tri: Triangle) -> f32 {
    return 0.5 * length(cross(tri.v1.xyz - tri.v0.xyz, tri.v2.xyz - tri.v0.xyz));
}
// Must match triangle_power in lights.rs: both faces emit.
fn triangle_light_pmf(index: u32) -> f32 {
    let tri = triangles[index];
    let custom = select(0.0, 1.0, tri.emission.w > 0.5);
    let power = 2.0 * PI_F * triangle_area(tri) * max(luminance(max(tri.emission.xyz, vec3(0.0))), custom);
    return power * lt_f32(LT_TRIANGLE_SCALE);
}
fn triangle_light_pdf(index: u32, origin: vec3<f32>, y: vec3<f32>) -> f32 {
    let tri = triangles[index];
    let area = triangle_area(tri);
    let delta = y - origin; let d2 = dot(delta, delta);
    if area <= 1e-16 || d2 <= 1e-16 { return 0.0; }
    let n = safe_normalize(cross(tri.v1.xyz - tri.v0.xyz, tri.v2.xyz - tri.v0.xyz), vec3(0.0, 1.0, 0.0));
    let cosine = abs(dot(n, delta * inverseSqrt(d2)));
    if cosine <= 1e-6 { return 0.0; }
    return triangle_light_pmf(index) * d2 / (area * cosine);
}

// ----------------------------------------------------------------------------
// Environment
fn env_rotate(world: vec3<f32>) -> vec3<f32> {
    let c = lt_f32(LT_ENV_COS); let s = lt_f32(LT_ENV_SIN);
    return vec3(c * world.x - s * world.z, world.y, s * world.x + c * world.z);
}
fn env_unrotate(local: vec3<f32>) -> vec3<f32> {
    let c = lt_f32(LT_ENV_COS); let s = lt_f32(LT_ENV_SIN);
    return vec3(c * local.x + s * local.z, local.y, -s * local.x + c * local.z);
}
fn has_environment_map() -> bool { return (lt_u32(LT_FLAGS) & FLAG_ENV_MAP) != 0u; }
fn environment_radiance(direction: vec3<f32>) -> vec3<f32> {
    if has_environment_map() {
        let uv = direction_uv(env_rotate(direction));
        return max(sample_env_level(render_environment, uv, 0).xyz, vec3(0.0)) * lt_f32(LT_ENV_STRENGTH);
    }
    return max(u.world.xyz, vec3(0.0)) * max(u.world.w, 0.0);
}
// Solid-angle density of environment sampling, without the selection
// probability. A constant world is cosine sampled about the shading normal.
fn environment_pdf(direction: vec3<f32>, normal: vec3<f32>) -> f32 {
    if !has_environment_map() { return max(0.0, dot(normal, direction)) * INV_PI_F; }
    let width = lt_u32(LT_ENV_WIDTH); let height = lt_u32(LT_ENV_HEIGHT);
    let uv = direction_uv(env_rotate(direction));
    let col = min(u32(uv.x * f32(width)), width - 1u);
    let row = min(u32(uv.y * f32(height)), height - 1u);
    let marginal = lt_u32(LT_ENV_MARGINAL); let conditional = lt_u32(LT_ENV_CONDITIONAL) + row * width;
    let p_row = lt_f32(marginal + row) - cdf_before(marginal, row);
    let p_col = lt_f32(conditional + col) - cdf_before(conditional, col);
    let sin_theta = sqrt(max(0.0, 1.0 - direction.y * direction.y));
    if sin_theta < 1e-5 { return 0.0; }
    return p_row * p_col * f32(width * height) / (2.0 * PI_F * PI_F * sin_theta);
}
fn sample_environment(normal: vec3<f32>, u: vec2<f32>) -> vec3<f32> {
    if !has_environment_map() { return cosine_sample(u, normal); }
    let width = lt_u32(LT_ENV_WIDTH); let height = lt_u32(LT_ENV_HEIGHT);
    let marginal = lt_u32(LT_ENV_MARGINAL);
    let row = search_cdf(marginal, height, u.y);
    let row_lo = cdf_before(marginal, row);
    let dv = clamp((u.y - row_lo) / max(lt_f32(marginal + row) - row_lo, 1e-12), 0.0, 1.0);
    let conditional = lt_u32(LT_ENV_CONDITIONAL) + row * width;
    let col = search_cdf(conditional, width, u.x);
    let col_lo = cdf_before(conditional, col);
    let du = clamp((u.x - col_lo) / max(lt_f32(conditional + col) - col_lo, 1e-12), 0.0, 1.0);
    let uv = vec2((f32(col) + du) / f32(width), (f32(row) + dv) / f32(height));
    let theta = uv.y * PI_F; let phi = (uv.x - 0.5) * 2.0 * PI_F;
    let local = vec3(sin(theta) * cos(phi), cos(theta), sin(theta) * sin(phi));
    return env_unrotate(local);
}

// ----------------------------------------------------------------------------
// Analytic lights
fn spot_attenuation(light: AnalyticLight, from_light: vec3<f32>) -> f32 {
    if light.kind != LIGHT_SPOT { return 1.0; }
    let x = (dot(from_light, light.direction) - light.cos_angle) * light.spot_scale;
    return smoothstep(0.0, 1.0, x);
}
fn sphere_one_minus_cos(d2: f32, r2: f32) -> f32 {
    let sin2 = r2 / d2;
    return sin2 / (1.0 + sqrt(max(0.0, 1.0 - sin2)));
}
fn cone_direction(axis: vec3<f32>, one_minus_cos: f32, u: vec2<f32>) -> vec3<f32> {
    let cos_t = 1.0 - u.x * one_minus_cos;
    let sin_t = sqrt(max(0.0, 1.0 - cos_t * cos_t)); let phi = 2.0 * PI_F * u.y;
    return local_to_world(vec3(sin_t * cos(phi), sin_t * sin(phi), cos_t), axis);
}
fn intersect_sphere(origin: vec3<f32>, direction: vec3<f32>, center: vec3<f32>, radius: f32) -> f32 {
    let oc = origin - center;
    let b = dot(oc, direction); let c = dot(oc, oc) - radius * radius;
    let disc = b * b - c;
    if disc < 0.0 { return -1.0; }
    let root = sqrt(disc);
    let near_t = -b - root;
    if near_t > 1e-5 { return near_t; }
    return -1.0;
}
// Ureña, Fajardo and King 2013, spherical rectangle sampling.
struct SphQuad {
    o: vec3<f32>, x: vec3<f32>, y: vec3<f32>, z: vec3<f32>,
    z0: f32, x0: f32, y0: f32, x1: f32, y1: f32, b0: f32, b1: f32, k: f32, solid_angle: f32,
}
fn sph_quad(corner: vec3<f32>, ex: vec3<f32>, ey: vec3<f32>, o: vec3<f32>) -> SphQuad {
    var q: SphQuad;
    let exl = length(ex); let eyl = length(ey);
    q.o = o; q.x = ex / exl; q.y = ey / eyl; q.z = cross(q.x, q.y);
    let d = corner - o;
    q.z0 = dot(d, q.z);
    if q.z0 > 0.0 { q.z0 = -q.z0; q.z = -q.z; }
    q.x0 = dot(d, q.x); q.y0 = dot(d, q.y); q.x1 = q.x0 + exl; q.y1 = q.y0 + eyl;
    let v00 = vec3(q.x0, q.y0, q.z0); let v01 = vec3(q.x0, q.y1, q.z0);
    let v10 = vec3(q.x1, q.y0, q.z0); let v11 = vec3(q.x1, q.y1, q.z0);
    let n0 = normalize(cross(v00, v10)); let n1 = normalize(cross(v10, v11));
    let n2 = normalize(cross(v11, v01)); let n3 = normalize(cross(v01, v00));
    let g0 = acos(clamp(-dot(n0, n1), -1.0, 1.0)); let g1 = acos(clamp(-dot(n1, n2), -1.0, 1.0));
    let g2 = acos(clamp(-dot(n2, n3), -1.0, 1.0)); let g3 = acos(clamp(-dot(n3, n0), -1.0, 1.0));
    q.b0 = n0.z; q.b1 = n2.z; q.k = 2.0 * PI_F - g2 - g3;
    q.solid_angle = g0 + g1 - q.k;
    return q;
}
fn sph_quad_sample(q: SphQuad, u: vec2<f32>) -> vec3<f32> {
    let au = u.x * q.solid_angle + q.k;
    let fu = (cos(au) * q.b0 - q.b1) / sin(au);
    var cu = select(-1.0, 1.0, fu > 0.0) / sqrt(fu * fu + q.b0 * q.b0);
    cu = clamp(cu, -1.0, 1.0);
    var xu = -(cu * q.z0) / max(sqrt(1.0 - cu * cu), 1e-7);
    xu = clamp(xu, q.x0, q.x1);
    let dd = sqrt(xu * xu + q.z0 * q.z0);
    let h0 = q.y0 / sqrt(dd * dd + q.y0 * q.y0); let h1 = q.y1 / sqrt(dd * dd + q.y1 * q.y1);
    let hv = h0 + u.y * (h1 - h0); let hv2 = hv * hv;
    let yv = select(q.y1, (hv * dd) / sqrt(1.0 - hv2), hv2 < 1.0 - 1e-6);
    return q.o + xu * q.x + yv * q.y + q.z0 * q.z;
}
// Spherical sampling of a rectangle, or uniform area sampling when it
// subtends too little to sample stably. Both sides decide identically.
fn rect_spherical(light: AnalyticLight, p: vec3<f32>) -> SphQuad {
    return sph_quad(light.position - light.axis_u - light.axis_v, 2.0 * light.axis_u, 2.0 * light.axis_v, p);
}
fn rect_uses_spherical(q: SphQuad) -> bool { return q.solid_angle > 1e-4 && q.solid_angle < 2.0 * PI_F; }
fn area_light_area(light: AnalyticLight) -> f32 {
    let a = length(light.axis_u) * length(light.axis_v);
    return select(4.0 * a, PI_F * a, light.kind == LIGHT_DISK);
}
// Solid-angle density of sampling point y on an area light from p.
fn area_light_pdf(light: AnalyticLight, p: vec3<f32>, y: vec3<f32>) -> f32 {
    if light.kind == LIGHT_RECT {
        let q = rect_spherical(light, p);
        if rect_uses_spherical(q) { return 1.0 / q.solid_angle; }
    }
    let delta = y - p; let d2 = dot(delta, delta);
    let cosine = abs(dot(light.direction, delta)) * inverseSqrt(max(d2, 1e-20));
    if cosine <= 1e-6 { return 0.0; }
    return d2 / (area_light_area(light) * cosine);
}
fn sample_analytic(light: AnalyticLight, p: vec3<f32>, u: vec2<f32>) -> LightSample {
    var ls = no_light();
    if light.kind == LIGHT_POINT || light.kind == LIGHT_SPOT {
        let d = light.position - p; let d2 = dot(d, d);
        if d2 <= 1e-12 { return ls; }
        let axis = d * inverseSqrt(d2);
        let attenuation = spot_attenuation(light, -axis);
        if attenuation <= 0.0 { return ls; }
        if light.radius <= 0.0 {
            ls.direction = axis; ls.distance = sqrt(d2);
            ls.radiance = light.radiance * attenuation / d2;
            ls.pdf = 1.0; ls.delta = true;
            return ls;
        }
        let r2 = light.radius * light.radius;
        if d2 <= r2 * 1.0001 { return ls; }
        let one_minus = sphere_one_minus_cos(d2, r2);
        ls.direction = cone_direction(axis, one_minus, u);
        let b = dot(d, ls.direction);
        ls.distance = b - sqrt(max(0.0, r2 - (d2 - b * b)));
        ls.radiance = light.radiance * attenuation;
        ls.pdf = 1.0 / (2.0 * PI_F * one_minus);
        return ls;
    }
    if light.kind == LIGHT_SUN {
        ls.distance = FAR;
        if light.radius <= 0.0 {
            ls.direction = -light.direction; ls.radiance = light.radiance; ls.pdf = 1.0; ls.delta = true;
            return ls;
        }
        ls.direction = cone_direction(-light.direction, light.radius, u);
        ls.radiance = light.radiance;
        ls.pdf = 1.0 / (2.0 * PI_F * light.radius);
        return ls;
    }
    // Area lights emit from the face their direction points to.
    if dot(p - light.position, light.direction) <= 0.0 { return ls; }
    var y: vec3<f32>;
    var spherical = false;
    if light.kind == LIGHT_RECT {
        let q = rect_spherical(light, p);
        if rect_uses_spherical(q) { y = sph_quad_sample(q, u); spherical = true; ls.pdf = 1.0 / q.solid_angle; }
        else { y = light.position + light.axis_u * (2.0 * u.x - 1.0) + light.axis_v * (2.0 * u.y - 1.0); }
    } else {
        let r = sqrt(u.x); let phi = 2.0 * PI_F * u.y;
        y = light.position + light.axis_u * (r * cos(phi)) + light.axis_v * (r * sin(phi));
    }
    let delta = y - p; let d2 = dot(delta, delta);
    if d2 <= 1e-12 { return no_light(); }
    ls.distance = sqrt(d2); ls.direction = delta / ls.distance;
    if !spherical { ls.pdf = area_light_pdf(light, p, y); }
    if ls.pdf <= 0.0 || !(ls.pdf < FAR) { return no_light(); }
    ls.radiance = light.radiance;
    return ls;
}
// Emission of every analytic light a ray crosses before t_max, MIS weighted
// against the BSDF density bsdf_pdf (0 for unweighted).
fn analytic_light_hits(ray: Ray, t_max: f32, bsdf_pdf: f32) -> vec3<f32> {
    var sum = vec3(0.0);
    let count = lt_u32(LT_ANALYTIC);
    for (var i = 0u; i < count; i += 1u) {
        let light = analytic_light(i);
        var t = -1.0; var pdf = 0.0; var radiance = light.radiance;
        if light.kind == LIGHT_POINT || light.kind == LIGHT_SPOT {
            if light.radius <= 0.0 { continue; }
            t = intersect_sphere(ray.origin, ray.direction, light.position, light.radius);
            if t <= 0.0 { continue; }
            let d = light.position - ray.origin; let d2 = dot(d, d);
            let r2 = light.radius * light.radius;
            if d2 <= r2 { continue; }
            radiance *= spot_attenuation(light, -d * inverseSqrt(d2));
            pdf = 1.0 / (2.0 * PI_F * sphere_one_minus_cos(d2, r2));
        } else if light.kind == LIGHT_RECT || light.kind == LIGHT_DISK {
            let facing = dot(ray.direction, light.direction);
            if facing >= 0.0 { continue; }
            t = dot(light.position - ray.origin, light.direction) / facing;
            if t <= 1e-5 { continue; }
            let y = ray.origin + ray.direction * t - light.position;
            let a = dot(y, light.axis_u) / dot(light.axis_u, light.axis_u);
            let b = dot(y, light.axis_v) / dot(light.axis_v, light.axis_v);
            if light.kind == LIGHT_RECT && (abs(a) > 1.0 || abs(b) > 1.0) { continue; }
            if light.kind == LIGHT_DISK && a * a + b * b > 1.0 { continue; }
            pdf = area_light_pdf(light, ray.origin, ray.origin + ray.direction * t);
        } else { continue; }
        if t >= t_max { continue; }
        var weight = 1.0;
        if bsdf_pdf > 0.0 { weight = power_heuristic(bsdf_pdf, pdf * light.pmf); }
        sum += radiance * weight;
    }
    return sum;
}
// Radiance arriving along an escaping ray: the environment plus any sun
// disk it points into, MIS weighted against the BSDF density.
fn escaped_radiance(direction: vec3<f32>, bsdf_pdf: f32, normal: vec3<f32>, from_camera: bool) -> vec3<f32> {
    var result = environment_radiance(direction);
    if bsdf_pdf > 0.0 && lt_u32(LT_ENV_ENTRY) != NO_HIT {
        result *= power_heuristic(bsdf_pdf, lt_f32(LT_ENV_PMF) * environment_pdf(direction, normal));
    }
    if from_camera { return result; }
    let count = lt_u32(LT_ANALYTIC);
    for (var i = 0u; i < count; i += 1u) {
        let light = analytic_light(i);
        if light.kind != LIGHT_SUN || light.radius <= 0.0 { continue; }
        if dot(direction, -light.direction) < light.cos_angle { continue; }
        var weight = 1.0;
        if bsdf_pdf > 0.0 { weight = power_heuristic(bsdf_pdf, light.pmf / (2.0 * PI_F * light.radius)); }
        result += light.radiance * weight;
    }
    return result;
}

// ----------------------------------------------------------------------------
// Albedo tables (binding 10), baked by bake_bsdf_tables below.
// Layers 0..15: rough dielectric reflection and transmission energy for
// (cos theta, roughness, eta) entering (.xy) and leaving (.zw) the medium.
// Layer 16: GGX with F = 1, unused, Charlie fuzz, Fujii Oren-Nayar.
// Layer 17: cosine-weighted averages of layer 16 per roughness.
const TABLE_SIZE: u32 = 32u;
const TABLE_ETAS: u32 = 16u;
const TABLE_SINGLE: i32 = 16;
const TABLE_AVERAGE: i32 = 17;
fn table_mu(i: u32) -> f32 { return max(f32(i) / f32(TABLE_SIZE - 1u), 0.02); }
fn table_eta(layer: u32) -> f32 { let x = f32(layer) / 30.0; return (1.0 + x) / (1.0 - x); }
fn table_bilinear(coord: vec2<f32>, layer: i32) -> vec4<f32> {
    let p = clamp(coord, vec2(0.0), vec2(f32(TABLE_SIZE - 1u)));
    let base = vec2<i32>(floor(p)); let f = fract(p);
    let hi = min(base + vec2(1), vec2(i32(TABLE_SIZE) - 1));
    let a = textureLoad(bsdf_tables, base, layer, 0);
    let b = textureLoad(bsdf_tables, vec2(hi.x, base.y), layer, 0);
    let c = textureLoad(bsdf_tables, vec2(base.x, hi.y), layer, 0);
    let d = textureLoad(bsdf_tables, hi, layer, 0);
    return mix(mix(a, b, f.x), mix(c, d, f.x), f.y);
}
fn table_coord(mu: f32, roughness: f32) -> vec2<f32> {
    return vec2(clamp(mu, 0.0, 1.0), clamp(roughness, 0.0, 1.0)) * f32(TABLE_SIZE - 1u);
}
// eta >= 1 is the relative IOR of the denser side.
fn dielectric_table(mu: f32, roughness: f32, eta: f32) -> vec4<f32> {
    let x = clamp((eta - 1.0) / (eta + 1.0) * 30.0, 0.0, f32(TABLE_ETAS - 1u));
    let lo = i32(floor(x)); let hi = min(lo + 1, i32(TABLE_ETAS) - 1);
    let coord = table_coord(mu, roughness);
    return mix(table_bilinear(coord, lo), table_bilinear(coord, hi), fract(x));
}
fn single_table(mu: f32, roughness: f32) -> vec4<f32> {
    return table_bilinear(table_coord(mu, roughness), TABLE_SINGLE);
}
fn average_table(roughness: f32) -> vec4<f32> {
    return table_bilinear(table_coord(0.0, roughness), TABLE_AVERAGE);
}

// ----------------------------------------------------------------------------
// Microfacet distribution in the local frame (z = shading normal).
fn ggx_ndf(m: vec3<f32>, alpha: vec2<f32>) -> f32 {
    if m.z <= 0.0 { return 0.0; }
    let x = m.x / alpha.x; let y = m.y / alpha.y;
    let d = x * x + y * y + m.z * m.z;
    return 1.0 / (PI_F * alpha.x * alpha.y * d * d);
}
fn ggx_lambda(w: vec3<f32>, alpha: vec2<f32>) -> f32 {
    let z2 = w.z * w.z;
    if z2 <= 1e-12 { return 1e6; }
    let a2 = (alpha.x * alpha.x * w.x * w.x + alpha.y * alpha.y * w.y * w.y) / z2;
    return 0.5 * (sqrt(1.0 + a2) - 1.0);
}
fn ggx_g1(w: vec3<f32>, alpha: vec2<f32>) -> f32 { return 1.0 / (1.0 + ggx_lambda(w, alpha)); }
fn ggx_g2(wo: vec3<f32>, wi: vec3<f32>, alpha: vec2<f32>) -> f32 {
    return 1.0 / (1.0 + ggx_lambda(wo, alpha) + ggx_lambda(wi, alpha));
}
// Eto and Tokuyoshi 2023: bounded VNDF sampling of GGX reflection.
fn bounded_vndf_k(wo: vec3<f32>, alpha: vec2<f32>) -> f32 {
    let a = clamp(min(alpha.x, alpha.y), 0.0, 1.0);
    let s = 1.0 + length(wo.xy);
    let a2 = a * a; let s2 = s * s;
    return (1.0 - a2) * s2 / (s2 + a2 * wo.z * wo.z);
}
fn sample_ggx_reflection(wo: vec3<f32>, alpha: vec2<f32>, u: vec2<f32>) -> vec3<f32> {
    let wo_std = normalize(vec3(wo.xy * alpha, wo.z));
    let phi = 2.0 * PI_F * u.x;
    let b = select(wo_std.z, bounded_vndf_k(wo, alpha) * wo_std.z, wo.z > 0.0);
    let z = (1.0 - u.y) * (1.0 + b) - b;
    let sin_theta = sqrt(clamp(1.0 - z * z, 0.0, 1.0));
    let o_std = vec3(sin_theta * cos(phi), sin_theta * sin(phi), z);
    let m_std = wo_std + o_std;
    let m = normalize(vec3(m_std.xy * alpha, m_std.z));
    return 2.0 * dot(wo, m) * m - wo;
}
fn ggx_reflection_pdf(wo: vec3<f32>, wi: vec3<f32>, alpha: vec2<f32>) -> f32 {
    let m = normalize(wo + wi);
    let ndf = ggx_ndf(m, alpha);
    let ai = alpha * wo.xy;
    let len2 = dot(ai, ai);
    let t = sqrt(len2 + wo.z * wo.z);
    if wo.z >= 0.0 { return ndf / (2.0 * (bounded_vndf_k(wo, alpha) * wo.z + t)); }
    return ndf * (t - wo.z) / (2.0 * len2);
}
// Dupuy and Benyoub 2023: visible normal sampling with spherical caps.
fn sample_ggx_normal(wo: vec3<f32>, alpha: vec2<f32>, u: vec2<f32>) -> vec3<f32> {
    let wo_std = normalize(vec3(wo.xy * alpha, wo.z));
    let phi = 2.0 * PI_F * u.x;
    let z = (1.0 - u.y) * (1.0 + wo_std.z) - wo_std.z;
    let sin_theta = sqrt(clamp(1.0 - z * z, 0.0, 1.0));
    let h_std = vec3(sin_theta * cos(phi), sin_theta * sin(phi), z) + wo_std;
    return normalize(vec3(h_std.xy * alpha, h_std.z));
}
// D * G2 / (4 cos_o cos_i): the GGX reflection lobe without Fresnel.
fn ggx_reflection_value(wo: vec3<f32>, wi: vec3<f32>, alpha: vec2<f32>) -> f32 {
    let m = normalize(wo + wi);
    return ggx_ndf(m, alpha) * ggx_g2(wo, wi, alpha) / (4.0 * wo.z * wi.z);
}
struct Refraction { value: f32, pdf: f32, cos_oh: f32 }
// Radiance BTDF without Fresnel for wo above and wi below the surface, with
// eta = IOR beyond the surface / IOR on the wo side (Walter et al. 2007).
fn ggx_refraction(wo: vec3<f32>, wi: vec3<f32>, alpha: vec2<f32>, eta: f32) -> Refraction {
    var result = Refraction(0.0, 0.0, 0.0);
    var h = wo + wi * eta;
    let len2 = dot(h, h);
    if len2 < 1e-12 { return result; }
    h = h * inverseSqrt(len2);
    if h.z < 0.0 { h = -h; }
    let oh = dot(wo, h); let ih = dot(wi, h);
    if oh <= 0.0 || ih >= 0.0 { return result; }
    let denom = eta * ih + oh; let d2 = denom * denom;
    if d2 < 1e-12 { return result; }
    let d = ggx_ndf(h, alpha);
    result.value = d * ggx_g2(wo, wi, alpha) * abs(ih * oh) / (abs(wi.z) * wo.z * d2);
    result.pdf = ggx_g1(wo, alpha) * oh * d / wo.z * eta * eta * abs(ih) / d2;
    result.cos_oh = oh;
    return result;
}
// OpenPBR roughness and anisotropy to GGX alphas along tangent and bitangent.
fn roughness_alpha(roughness: f32, anisotropy: f32) -> vec2<f32> {
    let r = clamp(roughness, 0.0, 1.0); let a = clamp(anisotropy, 0.0, 1.0);
    let alpha = r * r;
    let at = alpha * sqrt(2.0 / (1.0 + (1.0 - a) * (1.0 - a)));
    return max(vec2(at, (1.0 - a) * at), vec2(ALPHA_MIN));
}
// Isotropic roughness for the albedo tables. roughness_alpha keeps the mean
// squared alpha of the isotropic lobe, which tracks anisotropic GGX energy
// loss more closely than the geometric mean does.
fn alpha_roughness(alpha: vec2<f32>) -> f32 { return sqrt(sqrt(0.5 * dot(alpha, alpha))); }

// ----------------------------------------------------------------------------
// Fresnel models
fn schlick3(f0: vec3<f32>, mu: f32) -> vec3<f32> {
    let x = clamp(1.0 - mu, 0.0, 1.0); let x2 = x * x;
    return f0 + (vec3(1.0) - f0) * (x2 * x2 * x);
}
// OpenPBR F82-tint metal Fresnel; b from metal_f82_b.
fn f82_fresnel(mu: f32, f0: vec3<f32>, b: vec3<f32>) -> vec3<f32> {
    let x = clamp(1.0 - mu, 0.0, 1.0); let x5 = x * x * x * x * x;
    return clamp(f0 + (vec3(1.0) - f0) * x5 - b * (mu * x5 * x), vec3(0.0), vec3(1.0));
}
fn metal_f82_b(f0: vec3<f32>, tint: vec3<f32>) -> vec3<f32> {
    // mu_bar = 1/7: mu_bar * (1 - mu_bar)^6 = 0.0566527
    return schlick3(f0, 1.0 / 7.0) * (vec3(1.0) - tint) / 0.0566527;
}
// Specular weight scales the dielectric F0, as an effective IOR.
fn weighted_ior(ior: f32, weight: f32) -> f32 {
    if weight >= 1.0 { return ior; }
    let f0 = min(dielectric_f0(ior) * max(weight, 0.0), 0.9999);
    let r = sqrt(f0);
    return (1.0 + r) / (1.0 - r);
}
const XYZ_TO_SRGB = mat3x3<f32>(
    vec3(3.2404542, -0.9692660, 0.0556434),
    vec3(-1.5371385, 1.8760108, -0.2040259),
    vec3(-0.4985314, 0.0415560, 1.0572252));
// Belcour and Barla 2017 Fourier-space spectral integration, as in the
// Khronos KHR_materials_iridescence reference.
fn iridescence_sensitivity(opd: f32, shift: vec3<f32>) -> vec3<f32> {
    let phase = 2.0 * PI_F * opd * 1.0e-9;
    let val = vec3(5.4856e-13, 4.4201e-13, 5.2481e-13);
    let pos = vec3(1.6810e+06, 1.7953e+06, 2.2084e+06);
    let spread = vec3(4.3278e+09, 9.3046e+09, 6.6121e+09);
    var xyz = val * sqrt(2.0 * PI_F * spread) * cos(pos * phase + shift) * exp(-phase * phase * spread);
    xyz.x += 9.7470e-14 * sqrt(2.0 * PI_F * 4.5282e+09) * cos(2.2399e+06 * phase + shift.x) * exp(-4.5282e+09 * phase * phase);
    return XYZ_TO_SRGB * (xyz / 1.0685e-7);
}
fn thin_film_fresnel(cos1: f32, film_ior: f32, thickness_nm: f32, base_f0: vec3<f32>) -> vec3<f32> {
    let eta2 = mix(1.0, film_ior, smoothstep(0.0, 0.03, thickness_nm));
    let sin2 = (1.0 - cos1 * cos1) / (eta2 * eta2);
    if sin2 >= 1.0 { return vec3(1.0); }
    let cos2 = sqrt(1.0 - sin2);
    let r0 = dielectric_f0(eta2);
    let r12 = r0 + (1.0 - r0) * pow(clamp(1.0 - cos1, 0.0, 1.0), 5.0);
    let t121 = 1.0 - r12;
    let phi12 = select(0.0, PI_F, eta2 < 1.0);
    let phi21 = PI_F - phi12;
    let sqrt_f0 = sqrt(clamp(base_f0, vec3(0.0), vec3(0.9999)));
    let base_ior = (vec3(1.0) + sqrt_f0) / (vec3(1.0) - sqrt_f0);
    let r1 = ((base_ior - eta2) / (base_ior + eta2)) * ((base_ior - eta2) / (base_ior + eta2));
    let r23 = schlick3(r1, cos2);
    let phi23 = select(vec3(0.0), vec3(PI_F), base_ior < vec3(eta2));
    let opd = 2.0 * eta2 * thickness_nm * cos2;
    let phi = vec3(phi21) + phi23;
    let r123 = clamp(r12 * r23, vec3(1e-5), vec3(0.9999));
    let sr123 = sqrt(r123);
    let rs = t121 * t121 * r23 / (vec3(1.0) - r123);
    var reflectance = vec3(r12) + rs;
    var cm = rs - vec3(t121);
    for (var m = 1; m <= 2; m += 1) {
        cm *= sr123;
        reflectance += cm * 2.0 * iridescence_sensitivity(f32(m) * opd, f32(m) * phi);
    }
    return clamp(reflectance, vec3(0.0), vec3(1.0));
}
// Kulla and Conty 2017 average dielectric Fresnel fit.
fn dielectric_fresnel_average(eta: f32) -> f32 { return (eta - 1.0) / (4.08567 + 1.00071 * eta); }

// ----------------------------------------------------------------------------
// Fuzz: Charlie sheen (Estevez and Kulla 2017) with Neubelt's visibility,
// renormalized by its tabulated albedo.
fn charlie_value(wo: vec3<f32>, wi: vec3<f32>, roughness: f32) -> f32 {
    let h = normalize(wo + wi);
    let inv_r = 1.0 / roughness;
    let sin2 = max(1.0 - h.z * h.z, 0.0);
    let d = (2.0 + inv_r) * pow(sin2, 0.5 * inv_r) * INV_TWO_PI;
    return d / (4.0 * (wi.z + wo.z - wi.z * wo.z));
}
// Fujii Oren-Nayar single scattering for unit albedo (Portsmouth et al. 2025).
const FON_C1: f32 = 0.2877934; // 0.5 - 2 / (3 pi)
fn fon_value(wo: vec3<f32>, wi: vec3<f32>, sigma: f32) -> f32 {
    let s = dot(wi, wo) - wi.z * wo.z;
    let s_over_t = select(s, s / max(wi.z, wo.z), s > 0.0);
    return INV_PI_F * (1.0 + sigma * s_over_t) / (1.0 + FON_C1 * sigma);
}

// ----------------------------------------------------------------------------
// OpenPBR closure: fuzz over coat over a metal / dielectric mix whose
// dielectric part is a specular interface over transmission, diffuse (EON)
// and subsurface. Layers combine by albedo scaling with tabulated albedos.
const LOBE_FUZZ: u32 = 0u;
const LOBE_COAT: u32 = 1u;
const LOBE_METAL: u32 = 2u;
const LOBE_SPECULAR: u32 = 3u;
const LOBE_TRANSMISSION: u32 = 4u;
const LOBE_DIFFUSE: u32 = 5u;
const LOBE_SUBSURFACE: u32 = 6u;
const LOBE_NONE: u32 = 7u;

struct Closure {
    n: vec3<f32>, t: vec3<f32>, b: vec3<f32>, ng: vec3<f32>, wo: vec3<f32>,
    inside: bool, thin: bool,
    // Lobe selection probabilities: fuzz, coat, metal, specular; transmission,
    // diffuse, subsurface.
    p_upper: vec4<f32>, p_lower: vec4<f32>,
    fuzz_weight: f32, fuzz_color: vec3<f32>, fuzz_roughness: f32, fuzz_norm: f32, above_fuzz: f32,
    coat_weight: f32, coat_alpha: vec2<f32>, coat_eta: f32, coat_color: vec3<f32>, coat_albedo: f32,
    darkening: vec3<f32>,
    metalness: f32, metal_f0: vec3<f32>, metal_b: vec3<f32>, metal_ms: vec3<f32>, specular_weight: f32,
    alpha: vec2<f32>, opaque_eta: f32, eta: f32, specular_tint: vec3<f32>,
    film_weight: f32, film_thickness: f32, film_ior: f32,
    // Reflected energy of the opaque specular layer at wo, film included.
    opaque_albedo: vec3<f32>,
    // 1 / single-scattering energy of the transmissive interface at wo.
    interface_norm: f32,
    transmission: f32, transmission_tint: vec3<f32>,
    diffuse_color: vec3<f32>, diffuse_sigma: f32, fon_albedo: f32, fon_average: f32,
    subsurface: f32, subsurface_color: vec3<f32>,
    // Weight of the random-walk lobe when it is chosen (excludes its color).
    subsurface_entry: vec3<f32>,
}

fn coat_transmittance(c: Closure, mu_o: f32, mu_i: f32) -> vec3<f32> {
    if all(c.coat_color >= vec3(1.0)) { return vec3(1.0); }
    let inv = 1.0 / (c.coat_eta * c.coat_eta);
    let co = sqrt(max(1.0 - (1.0 - mu_o * mu_o) * inv, 1e-4));
    let ci = sqrt(max(1.0 - (1.0 - mu_i * mu_i) * inv, 1e-4));
    return pow(max(c.coat_color, vec3(1e-6)), vec3(0.5 * (1.0 / co + 1.0 / ci)));
}
fn film_mix(f: vec3<f32>, c: Closure, mu: f32, base_f0: vec3<f32>) -> vec3<f32> {
    if c.film_weight <= 0.0 { return f; }
    return mix(f, thin_film_fresnel(mu, c.film_ior, c.film_thickness, base_f0), c.film_weight);
}
fn dispersive_ior(nd: f32, abbe: f32, wavelength: f32) -> f32 {
    // Cauchy n = A + B / lambda^2 through n_d (587.56 nm) with Abbe number V.
    let b = (nd - 1.0) / (abbe * (1.0 / (0.48613 * 0.48613) - 1.0 / (0.65627 * 0.65627)));
    let a = nd - b / (0.58756 * 0.58756);
    let l = wavelength * 1e-3;
    return max(a + b / (l * l), 1.01);
}
fn is_dispersive(s: Surface) -> bool {
    return s.transmission_dispersion_scale > 0.0 && s.transmission_weight > 0.0 && !s.thin_walled;
}

fn make_closure(s: Surface, wo_world: vec3<f32>, wavelength: f32) -> Closure {
    var c: Closure;
    c.n = s.normal; c.ng = s.geometric_normal;
    var tangent = s.tangent - c.n * dot(s.tangent, c.n);
    if dot(tangent, tangent) < 1e-8 { tangent = basis(c.n).tangent; }
    c.t = normalize(tangent); c.b = cross(c.n, c.t);
    c.wo = normalize(vec3(dot(wo_world, c.t), dot(wo_world, c.b), max(dot(wo_world, c.n), 1e-4)));
    let mu = c.wo.z;
    c.thin = s.thin_walled;
    c.inside = !s.front_face && !s.thin_walled && s.transmission_weight > 0.0;
    var ior = s.ior;
    if wavelength > 0.0 && s.transmission_dispersion_scale > 0.0 {
        ior = dispersive_ior(s.ior, s.transmission_dispersion_abbe_number / s.transmission_dispersion_scale, wavelength);
    }
    let eta_s = weighted_ior(ior, s.specular_weight);
    c.alpha = roughness_alpha(s.roughness, s.specular_roughness_anisotropy);
    c.transmission_tint = select(vec3(1.0), s.transmission_color, s.transmission_depth <= 0.0);
    c.specular_tint = s.specular_color; c.specular_weight = s.specular_weight;
    c.above_fuzz = 1.0; c.darkening = vec3(1.0); c.coat_color = vec3(1.0); c.coat_eta = 1.5;
    c.coat_alpha = vec2(1.0); c.fuzz_roughness = 0.5; c.fuzz_norm = 1.0;
    if c.inside {
        // Leaving a transmissive solid: only its interface, seen from inside.
        c.eta = 1.0 / eta_s; c.opaque_eta = c.eta; c.transmission = 1.0;
        let e = dielectric_table(mu, alpha_roughness(c.alpha), eta_s).zw;
        c.interface_norm = 1.0 / max(e.x + e.y, 1e-3);
        let w_spec = e.x * luminance(c.specular_tint);
        let w_trans = e.y * luminance(c.transmission_tint);
        let total = w_spec + w_trans;
        if total > 0.0 { c.p_upper = vec4(0.0, 0.0, 0.0, w_spec / total); c.p_lower = vec4(w_trans / total, 0.0, 0.0, 0.0); }
        return c;
    }
    // Fuzz
    c.fuzz_weight = s.fuzz_weight; c.fuzz_color = s.fuzz_color;
    var fuzz_albedo = 0.0;
    if c.fuzz_weight > 0.0 {
        c.fuzz_roughness = clamp(s.fuzz_roughness, FUZZ_ROUGHNESS_MIN, 1.0);
        let e = single_table(mu, c.fuzz_roughness).z;
        c.fuzz_norm = 1.0 / max(e, 1.0);
        fuzz_albedo = min(e, 1.0);
        c.above_fuzz = 1.0 - c.fuzz_weight * fuzz_albedo;
    }
    // Coat
    c.metalness = clamp(s.metallic, 0.0, 1.0);
    c.metal_f0 = clamp(s.color * s.base_weight, vec3(0.0), vec3(1.0));
    c.coat_weight = s.coat_weight;
    var r_base = s.roughness;
    var eta_opaque = eta_s;
    if c.coat_weight > 0.0 {
        c.coat_eta = max(s.coat_ior, 1.01); c.coat_color = s.coat_color;
        c.coat_alpha = roughness_alpha(s.coat_roughness, s.coat_roughness_anisotropy);
        c.coat_albedo = dielectric_table(mu, alpha_roughness(c.coat_alpha), c.coat_eta).x;
        // Light trapped under the coat darkens and saturates the base.
        let k = 1.0 - (1.0 - dielectric_fresnel_average(c.coat_eta)) / (c.coat_eta * c.coat_eta);
        let base_albedo = mix(clamp(s.color * s.base_weight, vec3(0.0), vec3(1.0)), c.metal_f0, c.metalness);
        let delta = (1.0 - k) / (vec3(1.0) - k * base_albedo);
        c.darkening = mix(vec3(1.0), delta, s.coat_darkening);
        // The coat roughens the base, which now meets the coat, not air.
        let rc = s.coat_roughness;
        r_base = mix(s.roughness, min(1.0, pow(pow(s.roughness, 4.0) + 2.0 * pow(rc, 4.0), 0.25)), c.coat_weight);
        var relative = eta_s / c.coat_eta;
        if relative < 1.0 { relative = 1.0 / relative; }
        eta_opaque = mix(eta_s, max(relative, 1.0), c.coat_weight);
        c.alpha = roughness_alpha(r_base, s.specular_roughness_anisotropy);
    }
    c.eta = eta_s; c.opaque_eta = eta_opaque;
    let r_eff = alpha_roughness(c.alpha);
    c.film_weight = s.thin_film_weight; c.film_thickness = s.thin_film_thickness * 1000.0; c.film_ior = s.thin_film_ior;
    // Metal: F82-tint with Kulla-Conty multiple scattering.
    c.metal_b = metal_f82_b(c.metal_f0, s.specular_color);
    var metal_energy = 0.0;
    if c.metalness > 0.0 {
        let e = single_table(mu, r_eff).x;
        let e_avg = average_table(r_eff).x;
        let f_avg = clamp(c.metal_f0 + (vec3(1.0) - c.metal_f0) / 21.0 - c.metal_b / 126.0, vec3(0.0), vec3(1.0));
        let f_ms = f_avg * f_avg * e_avg / (vec3(1.0) - f_avg * (1.0 - e_avg));
        c.metal_ms = f_ms * (1.0 - e) * INV_PI_F * c.specular_weight;
        let f_view = film_mix(f82_fresnel(mu, c.metal_f0, c.metal_b), c, mu, c.metal_f0);
        metal_energy = c.specular_weight * (luminance(f_view) * e + luminance(f_ms) * (1.0 - e));
    }
    // Dielectric specular layer
    let opaque = dielectric_table(mu, r_eff, eta_opaque);
    var e_r = vec3(opaque.x);
    if c.film_weight > 0.0 {
        let f = max(dielectric_fresnel(mu, eta_opaque), 1e-4);
        let film = thin_film_fresnel(mu, c.film_ior, c.film_thickness, vec3(dielectric_f0(eta_opaque)));
        e_r = clamp(e_r * mix(vec3(1.0), film / f, c.film_weight), vec3(0.0), vec3(1.0));
    }
    c.opaque_albedo = e_r;
    c.transmission = clamp(s.transmission_weight, 0.0, 1.0);
    var translucent_reflect = 0.0;
    if c.thin {
        c.interface_norm = 1.0 / max(single_table(mu, r_eff).x, 1e-3);
        let f = dielectric_fresnel(mu, eta_s);
        translucent_reflect = 2.0 * f / (1.0 + f);
    } else if c.transmission > 0.0 {
        let e = dielectric_table(mu, r_eff, eta_s).xy;
        c.interface_norm = 1.0 / max(e.x + e.y, 1e-3);
        translucent_reflect = e.x * c.interface_norm;
    }
    // Diffuse: energy-preserving Oren-Nayar.
    c.diffuse_color = clamp(s.color * s.base_weight, vec3(0.0), vec3(1.0));
    c.diffuse_sigma = clamp(s.base_diffuse_roughness, 0.0, 1.0);
    if c.diffuse_sigma > 1e-4 {
        c.fon_albedo = single_table(mu, c.diffuse_sigma).w;
        c.fon_average = average_table(c.diffuse_sigma).y;
    }
    c.subsurface = clamp(s.subsurface_weight, 0.0, 1.0); c.subsurface_color = s.subsurface_color;
    // Lobe selection from albedos seen from wo.
    let coat_pass = c.above_fuzz * ((1.0 - c.coat_weight)
        + c.coat_weight * (1.0 - c.coat_albedo) * coat_transmittance(c, mu, mu) * c.darkening);
    let w_fuzz = c.fuzz_weight * fuzz_albedo * luminance(c.fuzz_color);
    let w_coat = c.above_fuzz * c.coat_weight * c.coat_albedo;
    let w_metal = luminance(coat_pass) * c.metalness * metal_energy;
    let dielectric = luminance(coat_pass) * (1.0 - c.metalness);
    let w_spec = dielectric * luminance(c.specular_tint)
        * ((1.0 - c.transmission) * luminance(e_r) + c.transmission * translucent_reflect);
    let w_trans = dielectric * c.transmission * (1.0 - translucent_reflect) * luminance(c.transmission_tint);
    let under = dielectric * (1.0 - c.transmission) * (1.0 - luminance(e_r));
    let w_diffuse = under * (1.0 - c.subsurface) * luminance(c.diffuse_color);
    let w_sss = under * c.subsurface * luminance(c.subsurface_color);
    c.subsurface_entry = coat_pass * (1.0 - c.metalness) * (1.0 - c.transmission) * c.subsurface * (vec3(1.0) - e_r);
    let total = w_fuzz + w_coat + w_metal + w_spec + w_trans + w_diffuse + w_sss;
    if total > 0.0 {
        c.p_upper = vec4(w_fuzz, w_coat, w_metal, w_spec) / total;
        c.p_lower = vec4(w_trans, w_diffuse, w_sss, 0.0) / total;
    }
    return c;
}

struct ClosureEval { f: vec3<f32>, pdf: f32 }

fn closure_eval(c: Closure, wi_world: vec3<f32>) -> ClosureEval {
    var result = ClosureEval(vec3(0.0), 0.0);
    let wi = vec3(dot(wi_world, c.t), dot(wi_world, c.b), dot(wi_world, c.n));
    // Shading and geometric normals must agree on the side of wi.
    if wi.z * dot(c.ng, wi_world) <= 0.0 || abs(wi.z) < 1e-6 { return result; }
    let wo = c.wo;
    if wi.z > 0.0 {
        let h = normalize(wo + wi);
        let oh = max(dot(wo, h), 0.0);
        let spec_value = ggx_reflection_value(wo, wi, c.alpha);
        let spec_pdf = ggx_reflection_pdf(wo, wi, c.alpha);
        if c.inside {
            let f = dielectric_fresnel(oh, c.eta);
            result.f = c.specular_tint * (f * spec_value * c.interface_norm);
            result.pdf = c.p_upper.w * spec_pdf;
            return result;
        }
        if c.fuzz_weight > 0.0 {
            result.f += c.fuzz_weight * c.fuzz_color * (charlie_value(wo, wi, c.fuzz_roughness) * c.fuzz_norm);
            result.pdf += c.p_upper.x * INV_TWO_PI;
        }
        if c.coat_weight > 0.0 {
            let f = dielectric_fresnel(oh, c.coat_eta);
            result.f += vec3(c.above_fuzz * c.coat_weight * f * ggx_reflection_value(wo, wi, c.coat_alpha));
            result.pdf += c.p_upper.y * ggx_reflection_pdf(wo, wi, c.coat_alpha);
        }
        let base = c.above_fuzz * ((1.0 - c.coat_weight)
            + c.coat_weight * (1.0 - c.coat_albedo) * coat_transmittance(c, wo.z, wi.z) * c.darkening);
        if c.metalness > 0.0 {
            let f = film_mix(f82_fresnel(oh, c.metal_f0, c.metal_b), c, oh, c.metal_f0);
            result.f += base * c.metalness * (c.specular_weight * f * spec_value + c.metal_ms);
            result.pdf += c.p_upper.z * spec_pdf;
        }
        let dielectric = 1.0 - c.metalness;
        if dielectric > 0.0 {
            let f_opaque = film_mix(vec3(dielectric_fresnel(oh, c.opaque_eta)), c, oh, vec3(dielectric_f0(c.opaque_eta)));
            var f_translucent = vec3(0.0);
            if c.transmission > 0.0 {
                let fd = dielectric_fresnel(oh, c.eta);
                if c.thin { f_translucent = vec3(2.0 * fd / (1.0 + fd) * c.interface_norm); }
                else { f_translucent = film_mix(vec3(fd), c, oh, vec3(dielectric_f0(c.eta))) * c.interface_norm; }
            }
            let reflect_f = (1.0 - c.transmission) * f_opaque + c.transmission * f_translucent;
            result.f += base * dielectric * c.specular_tint * reflect_f * spec_value;
            result.pdf += c.p_upper.w * spec_pdf;
            let under = base * dielectric * (1.0 - c.transmission) * (vec3(1.0) - c.opaque_albedo);
            if c.subsurface < 1.0 {
                var diffuse = fon_value(wo, wi, c.diffuse_sigma);
                if c.diffuse_sigma > 1e-4 {
                    let e_i = single_table(wi.z, c.diffuse_sigma).w;
                    let rho = c.diffuse_color;
                    let rho_ms = rho * rho * c.fon_average / (vec3(1.0) - rho * (1.0 - c.fon_average));
                    let ms = rho_ms * INV_PI_F * (1.0 - c.fon_albedo) * (1.0 - e_i) / max(1.0 - c.fon_average, 1e-4);
                    result.f += under * (1.0 - c.subsurface) * (rho * diffuse + ms);
                } else {
                    result.f += under * (1.0 - c.subsurface) * c.diffuse_color * diffuse;
                }
                result.pdf += c.p_lower.y * wi.z * INV_PI_F;
            }
            if c.thin && c.subsurface > 0.0 {
                result.f += under * c.subsurface * c.subsurface_color * (0.5 * INV_PI_F);
                result.pdf += c.p_lower.z * 0.5 * wi.z * INV_PI_F;
            }
        }
        return result;
    }
    // wi below the surface: transmission.
    if c.inside {
        let rf = ggx_refraction(wo, wi, c.alpha, c.eta);
        let f = dielectric_fresnel(rf.cos_oh, c.eta);
        result.f = c.transmission_tint * ((1.0 - f) * rf.value * c.interface_norm);
        result.pdf = c.p_lower.x * rf.pdf;
        return result;
    }
    let base = c.above_fuzz * ((1.0 - c.coat_weight)
        + c.coat_weight * (1.0 - c.coat_albedo) * coat_transmittance(c, wo.z, -wi.z));
    let dielectric = 1.0 - c.metalness;
    if dielectric <= 0.0 { return result; }
    if c.transmission > 0.0 {
        if c.thin {
            let wm = vec3(wi.xy, -wi.z);
            let h = normalize(wo + wm);
            let fd = dielectric_fresnel(dot(wo, h), c.eta);
            let slab = 2.0 * fd / (1.0 + fd);
            result.f += base * dielectric * c.transmission * c.transmission_tint
                * ((1.0 - slab) * ggx_reflection_value(wo, wm, c.alpha) * c.interface_norm);
            result.pdf += c.p_lower.x * ggx_reflection_pdf(wo, wm, c.alpha);
        } else {
            let rf = ggx_refraction(wo, wi, c.alpha, c.eta);
            if rf.pdf > 0.0 {
                let f = film_mix(vec3(dielectric_fresnel(rf.cos_oh, c.eta)), c, rf.cos_oh, vec3(dielectric_f0(c.eta)));
                result.f += base * dielectric * c.transmission * c.transmission_tint
                    * (vec3(1.0) - f) * (rf.value * c.interface_norm);
                result.pdf += c.p_lower.x * rf.pdf;
            }
        }
    }
    if c.thin && c.subsurface > 0.0 {
        result.f += base * dielectric * (1.0 - c.transmission) * (vec3(1.0) - c.opaque_albedo)
            * c.subsurface * c.subsurface_color * (0.5 * INV_PI_F);
        result.pdf += c.p_lower.z * 0.5 * (-wi.z) * INV_PI_F;
    }
    return result;
}

struct ClosureSample { direction: vec3<f32>, weight: vec3<f32>, pdf: f32, lobe: u32 }

fn sample_closure(c: Closure, rng: ptr<function, u32>) -> ClosureSample {
    var result = ClosureSample(vec3(0.0, 1.0, 0.0), vec3(0.0), 0.0, LOBE_NONE);
    let choice = random_float(rng); let u = random_pair(rng);
    var p = array<f32, 7>(c.p_upper.x, c.p_upper.y, c.p_upper.z, c.p_upper.w, c.p_lower.x, c.p_lower.y, c.p_lower.z);
    var lobe = LOBE_NONE; var cumulative = 0.0;
    for (var i = 0u; i < 7u; i += 1u) {
        cumulative += p[i];
        if choice < cumulative && p[i] > 0.0 { lobe = i; break; }
    }
    if lobe == LOBE_NONE { return result; }
    let wo = c.wo;
    var wi = vec3(0.0, 0.0, 1.0);
    switch lobe {
        case 0u: {
            let z = u.x; let r = sqrt(max(0.0, 1.0 - z * z)); let phi = 2.0 * PI_F * u.y;
            wi = vec3(r * cos(phi), r * sin(phi), z);
        }
        case 1u: { wi = sample_ggx_reflection(wo, c.coat_alpha, u); }
        case 2u, 3u: { wi = sample_ggx_reflection(wo, c.alpha, u); }
        case 4u: {
            if c.thin {
                let wr = sample_ggx_reflection(wo, c.alpha, u);
                wi = vec3(wr.xy, -wr.z);
            } else {
                let h = sample_ggx_normal(wo, c.alpha, u);
                wi = refract(-wo, h, 1.0 / c.eta);
                if dot(wi, wi) < 1e-8 { return result; }
            }
        }
        case 5u: {
            let r = sqrt(u.x); let phi = 2.0 * PI_F * u.y;
            wi = vec3(r * cos(phi), r * sin(phi), sqrt(max(0.0, 1.0 - u.x)));
        }
        default: {
            if !c.thin {
                // The random walk produces the outgoing path; see path_trace.
                result.lobe = LOBE_SUBSURFACE;
                result.weight = c.subsurface_entry / p[6];
                result.pdf = 1.0;
                return result;
            }
            let r = sqrt(u.x); let phi = 2.0 * PI_F * u.y;
            wi = vec3(r * cos(phi), r * sin(phi), sqrt(max(0.0, 1.0 - u.x)));
            if random_float(rng) < 0.5 { wi.z = -wi.z; }
        }
    }
    // closure_eval sums only the lobes that can reach each side, so a lobe's
    // sample on the other side (a microfacet reflection below the horizon or
    // a refraction above it) must be dropped or it would be counted twice.
    let transmits = lobe == LOBE_TRANSMISSION;
    if lobe != LOBE_SUBSURFACE && (wi.z < 0.0) != transmits { return result; }
    let world = c.t * wi.x + c.b * wi.y + c.n * wi.z;
    let e = closure_eval(c, world);
    if !(e.pdf > 0.0) { return result; }
    result.direction = world; result.pdf = e.pdf; result.lobe = select(lobe, LOBE_DIFFUSE, lobe == LOBE_SUBSURFACE);
    result.weight = e.f * (abs(wi.z) / e.pdf);
    return result;
}

// ----------------------------------------------------------------------------
// Volumes and subsurface scattering
fn sample_hg(forward: vec3<f32>, g: f32, u: vec2<f32>) -> vec3<f32> {
    var cos_t: f32;
    if abs(g) < 1e-3 { cos_t = 1.0 - 2.0 * u.x; }
    else {
        let s = (1.0 - g * g) / (1.0 - g + 2.0 * g * u.x);
        cos_t = clamp((1.0 + g * g - s * s) / (2.0 * g), -1.0, 1.0);
    }
    let sin_t = sqrt(max(0.0, 1.0 - cos_t * cos_t)); let phi = 2.0 * PI_F * u.y;
    return local_to_world(vec3(sin_t * cos(phi), sin_t * sin(phi), cos_t), forward);
}
fn channel_probabilities(throughput: vec3<f32>) -> vec3<f32> {
    let t = max(throughput, vec3(0.0));
    let sum = t.x + t.y + t.z;
    if sum <= 0.0 { return vec3(1.0 / 3.0); }
    return t / sum;
}
fn pick_channel(p: vec3<f32>, u: f32) -> u32 {
    if u < p.x { return 0u; }
    if u < p.x + p.y { return 1u; }
    return 2u;
}
struct Walk { ok: bool, position: vec3<f32>, normal: vec3<f32>, geometric: vec3<f32>, weight: vec3<f32> }
// Random walk inside a closed mesh, after Cycles: albedo inversion and
// distances from Chiang, Kutz and Burley 2016, spectral MIS free flights.
fn subsurface_walk(s: Surface, rng: ptr<function, u32>) -> Walk {
    var walk = Walk(false, s.position, s.normal, s.geometric_normal, vec3(1.0));
    let a = clamp(s.subsurface_color, vec3(0.0), vec3(1.0));
    // The fit reaches 0.99889 at white; lift it to exactly 1 so a white walk
    // conserves energy, changing albedos below 0.9 by under 2e-4.
    let a4 = a * a * a * a;
    let alpha = vec3(1.0) - exp(a * (-5.09406 + a * (2.61188 - a * 4.31805))) + 0.0011126 * a4 * a4;
    let scale = vec3(1.9) - a + 3.5 * (a - vec3(0.8)) * (a - vec3(0.8));
    let reduced_t = 1.0 / max(s.subsurface_radius * scale, vec3(1e-5));
    let g = clamp(s.subsurface_scatter_anisotropy, -0.9, 0.9);
    let sigma_s = min(alpha, vec3(1.0)) * reduced_t / (1.0 - g);
    let sigma_a = (vec3(1.0) - min(alpha, vec3(1.0))) * reduced_t;
    let sigma_t = sigma_s + sigma_a;
    var direction = cosine_sample(random_pair(rng), -s.geometric_normal);
    var position = offset_origin(s.position, s.geometric_normal, direction);
    var weight = vec3(1.0);
    for (var step = 0u; step < 256u; step += 1u) {
        let probs = channel_probabilities(weight);
        let channel = pick_channel(probs, random_float(rng));
        let t = -log(max(1.0 - random_float(rng), 1e-10)) / sigma_t[channel];
        let ray = Ray(position, direction);
        let hit = trace(ray, t, false);
        if hit.triangle != NO_HIT {
            let tr = exp(-sigma_t * hit.distance);
            weight *= tr / max(dot(probs, tr), 1e-20);
            let exit = surface_at(ray, hit);
            walk.ok = true; walk.position = exit.position;
            walk.normal = -exit.normal; walk.geometric = -exit.geometric_normal;
            walk.weight = weight;
            return walk;
        }
        let tr = exp(-sigma_t * t);
        weight *= sigma_s * tr / max(dot(probs, sigma_t * tr), 1e-20);
        position += direction * t;
        direction = sample_hg(direction, g, random_pair(rng));
        if step >= 8u {
            let survive = clamp(max_component(weight), 0.05, 1.0);
            if random_float(rng) >= survive { return walk; }
            weight /= survive;
        }
    }
    return walk;
}
fn lambert_exit(position: vec3<f32>, normal: vec3<f32>, geometric: vec3<f32>) -> Surface {
    var s = default_surface();
    s.position = position; s.normal = normal; s.geometric_normal = geometric;
    s.color = vec3(1.0); s.specular_weight = 0.0; s.roughness = 1.0;
    s.tangent = basis(normal).tangent;
    return s;
}

// ----------------------------------------------------------------------------
// Spectral sampling for dispersion: one wavelength per path from the first
// dispersive vertex on (the hero wavelength; its companions terminate at the
// dispersive interface as in Wilkie et al. 2014).
fn cie_lobe(l: f32, mu: f32, s1: f32, s2: f32) -> f32 {
    let t = (l - mu) / select(s2, s1, l < mu);
    return exp(-0.5 * t * t);
}
// Wyman, Sloan and Shirley 2013 CIE 1931 fit, to linear sRGB, normalized so
// the mean over 380-720 nm is white.
fn wavelength_rgb(l: f32) -> vec3<f32> {
    let x = 1.056 * cie_lobe(l, 599.8, 37.9, 31.0) + 0.362 * cie_lobe(l, 442.0, 16.0, 26.7) - 0.065 * cie_lobe(l, 501.1, 20.4, 26.2);
    let y = 0.821 * cie_lobe(l, 568.8, 46.9, 40.5) + 0.286 * cie_lobe(l, 530.9, 16.3, 31.1);
    let z = 1.217 * cie_lobe(l, 437.0, 11.8, 36.0) + 0.681 * cie_lobe(l, 459.0, 26.0, 13.8);
    return (XYZ_TO_SRGB * vec3(x, y, z)) * vec3(2.6488192, 3.3488457, 3.5027654);
}

// ----------------------------------------------------------------------------
// Next event estimation
fn shadow_transmittance(origin: vec3<f32>, direction: vec3<f32>, distance: f32) -> f32 {
    if (lt_u32(LT_FLAGS) & FLAG_TRANSPARENT) == 0u {
        return select(0.0, 1.0, trace(Ray(origin, direction), distance, true).triangle == NO_HIT);
    }
    var o = origin; var remaining = distance; var transmittance = 1.0;
    for (var i = 0u; i < 8u; i += 1u) {
        let hit = trace(Ray(o, direction), remaining, false);
        if hit.triangle == NO_HIT { return transmittance; }
        let tri = triangles[hit.triangle];
        let opacity = materials[u32(tri.generated0.w)].emission.w;
        if opacity >= 1.0 { return 0.0; }
        transmittance *= 1.0 - opacity;
        let n = cross(tri.v1.xyz - tri.v0.xyz, tri.v2.xyz - tri.v0.xyz);
        o = offset_origin(o + direction * hit.distance, safe_normalize(n, direction), direction);
        remaining -= hit.distance;
    }
    return 0.0;
}
fn direct_light(s: Surface, c: Closure, rng: ptr<function, u32>) -> vec3<f32> {
    let entries = lt_u32(LT_ENTRIES);
    let choice = random_float(rng); let u = random_pair(rng);
    if entries == 0u { return vec3(0.0); }
    let entry = search_cdf(lt_u32(LT_CDF), entries, choice);
    let analytic = lt_u32(LT_ANALYTIC);
    var ls = no_light();
    if entry < analytic {
        let light = analytic_light(entry);
        ls = sample_analytic(light, s.position, u);
        ls.pdf *= light.pmf;
    } else if entry == lt_u32(LT_ENV_ENTRY) {
        ls.direction = sample_environment(s.normal, u);
        ls.distance = FAR;
        ls.pdf = lt_f32(LT_ENV_PMF) * environment_pdf(ls.direction, s.normal);
        if ls.pdf > 0.0 { ls.radiance = environment_radiance(ls.direction); }
    } else {
        let index = lt_u32(lt_u32(LT_TRIANGLES) + entry - analytic);
        let tri = triangles[index];
        let r = sqrt(u.x);
        let bary = vec2(r * (1.0 - u.y), r * u.y);
        let y = tri.v0.xyz * (1.0 - r) + tri.v1.xyz * bary.x + tri.v2.xyz * bary.y;
        let delta = y - s.position; let d2 = dot(delta, delta);
        if d2 > 1e-12 {
            ls.distance = sqrt(d2); ls.direction = delta / ls.distance;
            ls.pdf = triangle_light_pdf(index, s.position, y);
            if ls.pdf > 0.0 {
                let probe = Ray(s.position, ls.direction);
                ls.radiance = evaluate_surface(probe, Hit(ls.distance, bary, index)).emission;
                ls.distance *= 1.0 - 1e-4;
            }
        }
    }
    if !(ls.pdf > 0.0) || max_component(ls.radiance) <= 0.0 { return vec3(0.0); }
    let e = closure_eval(c, ls.direction);
    if max_component(e.f) <= 0.0 { return vec3(0.0); }
    let origin = offset_origin(s.position, s.geometric_normal, ls.direction);
    var limit = ls.distance;
    if limit < FAR { limit = max(0.0, length(s.position + ls.direction * ls.distance - origin) * (1.0 - 1e-5)); }
    let visible = shadow_transmittance(origin, ls.direction, limit);
    if visible <= 0.0 { return vec3(0.0); }
    var weight = 1.0;
    if !ls.delta { weight = power_heuristic(ls.pdf, e.pdf); }
    return e.f * abs(dot(c.n, ls.direction)) * ls.radiance * (visible * weight / ls.pdf);
}
// Cycles-style clamp of contributions that took at least one indirect bounce.
fn clamp_indirect(v: vec3<f32>, bounces: u32) -> vec3<f32> {
    let limit = lt_f32(LT_CLAMP);
    if bounces == 0u || limit <= 0.0 { return v; }
    let m = max_component(v);
    if m > limit { return v * (limit / m); }
    return v;
}
fn denoise_albedo(s: Surface) -> vec3<f32> {
    let base = clamp(s.color * s.base_weight, vec3(0.0), vec3(1.0));
    let dielectric = mix(mix(base, s.subsurface_color, s.subsurface_weight), vec3(1.0), s.transmission_weight);
    return mix(dielectric, base, s.metallic);
}

// ----------------------------------------------------------------------------
fn path_trace(initial_ray: Ray, primary: Hit, rng: ptr<function, u32>) -> vec3<f32> {
    var ray = initial_ray; var hit = primary; var traced = true;
    var radiance = vec3(0.0); var throughput = vec3(1.0);
    var prev_pdf = 0.0; var prev_position = initial_ray.origin; var prev_normal = vec3(0.0, 1.0, 0.0);
    var medium = 0u; var wavelength = 0.0;
    var depth = 0u; var transparent = 0u; var volume_events = 0u;
    var exit_pending = false; var exit_surface = default_surface();
    let max_depth = clamp(u.scene.w, 1u, 32u);
    loop {
        var s: Surface; var wo: vec3<f32>;
        if exit_pending {
            s = exit_surface; wo = s.normal; exit_pending = false;
        } else {
            if !traced { hit = trace(ray, FAR, false); }
            traced = false;
            let segment = select(FAR, hit.distance, hit.triangle != NO_HIT);
            if medium != 0u {
                if hit.triangle == NO_HIT { break; }
                let m = materials[medium - 1u];
                let medium_depth = max(m.transmission_medium.w, 1e-6);
                let sigma_a = -log(max(m.transmission.xyz, vec3(1e-4))) / medium_depth;
                let sigma_s = max(m.transmission_medium.xyz, vec3(0.0)) / medium_depth;
                let sigma_t = sigma_a + sigma_s;
                if max_component(sigma_s) > 0.0 {
                    let probs = channel_probabilities(throughput);
                    let channel = pick_channel(probs, random_float(rng));
                    let t = -log(max(1.0 - random_float(rng), 1e-10)) / max(sigma_t[channel], 1e-10);
                    if t < segment {
                        let tr = exp(-sigma_t * t);
                        throughput *= sigma_s * tr / max(dot(probs, sigma_t * tr), 1e-20);
                        volume_events += 1u;
                        if volume_events > 256u || !finite3(throughput) { break; }
                        let g = clamp(m.transmission_extra.x, -0.9, 0.9);
                        ray = Ray(ray.origin + ray.direction * t, sample_hg(ray.direction, g, random_pair(rng)));
                        prev_pdf = 0.0;
                        continue;
                    }
                    let tr = exp(-sigma_t * segment);
                    throughput *= tr / max(dot(probs, tr), 1e-20);
                } else {
                    throughput *= exp(-sigma_a * segment);
                }
            }
            if depth > 0u {
                radiance += clamp_indirect(throughput * analytic_light_hits(ray, segment, prev_pdf), depth - 1u);
            }
            if hit.triangle == NO_HIT {
                let light = escaped_radiance(ray.direction, prev_pdf, prev_normal, depth == 0u);
                radiance += clamp_indirect(throughput * light, max(depth, 1u) - 1u);
                break;
            }
            mm_ray_depth = depth;
            s = evaluate_surface(ray, hit);
            if depth == 0u && transparent == 0u { record_primary_guides(s); }
            if s.opacity < 1.0 && random_float(rng) >= s.opacity {
                transparent += 1u;
                if transparent > 32u { break; }
                ray = Ray(offset_origin(s.position, s.geometric_normal, ray.direction), ray.direction);
                continue;
            }
            if max_component(s.emission) > 0.0 {
                var weight = 1.0;
                if prev_pdf > 0.0 { weight = power_heuristic(prev_pdf, triangle_light_pdf(hit.triangle, prev_position, s.position)); }
                radiance += clamp_indirect(throughput * s.emission * weight, max(depth, 1u) - 1u);
            }
            wo = -ray.direction;
        }
        if depth >= max_depth { break; }
        if wavelength == 0.0 && is_dispersive(s) {
            wavelength = 380.0 + 340.0 * random_float(rng);
            throughput *= wavelength_rgb(wavelength);
        }
        let c = make_closure(s, wo, wavelength);
        radiance += clamp_indirect(throughput * direct_light(s, c, rng), depth);
        let bs = sample_closure(c, rng);
        if bs.lobe == LOBE_SUBSURFACE {
            let walk = subsurface_walk(s, rng);
            if !walk.ok { break; }
            throughput *= bs.weight * walk.weight;
            if !finite3(throughput) || max_component(throughput) <= 0.0 { break; }
            exit_surface = lambert_exit(walk.position, walk.normal, walk.geometric);
            exit_pending = true;
            depth += 1u;
            continue;
        }
        if !(bs.pdf > 0.0) || max_component(bs.weight) <= 0.0 { break; }
        throughput *= bs.weight;
        if !finite3(throughput) { break; }
        if bs.lobe == LOBE_TRANSMISSION && !c.thin {
            if s.front_face {
                if materials[s.material].transmission_medium.w > 0.0 { medium = s.material + 1u; }
            } else { medium = 0u; }
        }
        prev_pdf = bs.pdf; prev_position = s.position; prev_normal = s.normal;
        ray = Ray(offset_origin(s.position, s.geometric_normal, bs.direction), bs.direction);
        depth += 1u;
        if depth >= 3u {
            let survive = min(max_component(throughput), 1.0);
            if survive < 1.0 {
                if random_float(rng) >= max(survive, 0.05) { break; }
                throughput /= max(survive, 0.05);
            }
        }
    }
    // Spectral paths may carry negative sRGB weights; only their mean is meaningful.
    if finite3(radiance) { return radiance; }
    return vec3(0.0);
}

// ----------------------------------------------------------------------------
// Albedo table bake: 32 x 32 x 18, one invocation per texel.
@group(3) @binding(0) var bsdf_table_out: texture_storage_2d_array<rgba32float, write>;

fn dielectric_energy(wo: vec3<f32>, h: vec3<f32>, alpha: vec2<f32>, eta: f32) -> vec2<f32> {
    let oh = dot(wo, h);
    if oh <= 0.0 { return vec2(0.0); }
    let f = dielectric_fresnel(oh, eta);
    let g1 = ggx_g1(wo, alpha);
    var result = vec2(0.0);
    let wr = reflect(-wo, h);
    if wr.z > 0.0 { result.x = f * ggx_g2(wo, wr, alpha) / g1; }
    if f < 1.0 {
        let wt = refract(-wo, h, 1.0 / eta);
        if wt.z < 0.0 && dot(wt, wt) > 0.5 { result.y = (1.0 - f) * ggx_g2(wo, wt, alpha) / g1; }
    }
    return result;
}
fn grid_sample(index: u32, side: u32) -> vec2<f32> {
    return vec2((f32(index % side) + 0.5) / f32(side), (f32(index / side) + 0.5) / f32(side));
}
fn single_lobe_albedos(wo: vec3<f32>, roughness: f32, side: u32) -> vec4<f32> {
    let alpha = vec2(max(roughness * roughness, ALPHA_MIN));
    let fuzz_r = max(roughness, FUZZ_ROUGHNESS_MIN);
    let g1 = ggx_g1(wo, alpha);
    var acc = vec4(0.0);
    let count = side * side;
    for (var i = 0u; i < count; i += 1u) {
        let u = grid_sample(i, side);
        let h = sample_ggx_normal(wo, alpha, u);
        let wr = reflect(-wo, h);
        if wr.z > 0.0 && dot(wo, h) > 0.0 { acc.x += ggx_g2(wo, wr, alpha) / g1; }
        let z = u.x; let r = sqrt(max(0.0, 1.0 - z * z)); let phi = 2.0 * PI_F * u.y;
        let wu = vec3(r * cos(phi), r * sin(phi), z);
        if z > 0.0 { acc.z += charlie_value(wo, wu, fuzz_r) * z * 2.0 * PI_F; }
        let rc = sqrt(u.x); let wc = vec3(rc * cos(phi), rc * sin(phi), sqrt(max(0.0, 1.0 - u.x)));
        if wc.z > 0.0 { acc.w += fon_value(wo, wc, roughness) * PI_F; }
    }
    return acc / f32(count);
}
@compute @workgroup_size(8, 8)
fn bake_bsdf_tables(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x >= TABLE_SIZE || id.y >= TABLE_SIZE || id.z > 17u { return; }
    let mu = table_mu(id.x);
    let roughness = f32(id.y) / f32(TABLE_SIZE - 1u);
    let wo = vec3(sqrt(max(0.0, 1.0 - mu * mu)), 0.0, mu);
    var value = vec4(0.0);
    if id.z < TABLE_ETAS {
        let eta = table_eta(id.z);
        let alpha = vec2(max(roughness * roughness, ALPHA_MIN));
        let side = 64u;
        for (var i = 0u; i < side * side; i += 1u) {
            let h = sample_ggx_normal(wo, alpha, grid_sample(i, side));
            value += vec4(dielectric_energy(wo, h, alpha, eta), dielectric_energy(wo, h, alpha, 1.0 / eta));
        }
        value /= f32(side * side);
    } else if id.z == 16u {
        value = single_lobe_albedos(wo, roughness, 64u);
    } else {
        // 2 * integral of E(mu) mu dmu over 64 strata.
        var acc = vec4(0.0);
        for (var k = 0u; k < 64u; k += 1u) {
            let m = (f32(k) + 0.5) / 64.0;
            let w = vec3(sqrt(max(0.0, 1.0 - m * m)), 0.0, m);
            acc += single_lobe_albedos(w, roughness, 16u) * (2.0 * m / 64.0);
        }
        value = vec4(acc.x, acc.w, acc.z, 0.0);
    }
    textureStore(bsdf_table_out, vec2<i32>(id.xy), i32(id.z), value);
}
