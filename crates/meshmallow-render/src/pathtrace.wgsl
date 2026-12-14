// Rendered mode: an OpenPBR Surface 1.1 path tracer. Concatenated after
// shader.wgsl. Native Metal keeps its own frozen integrator in shader.metal.
//
// Light transport: next event estimation with one light per vertex, chosen
// from a power-proportional distribution over analytic lights, emissive
// triangles and the environment, combined with BSDF sampling by the power
// heuristic. Lights are transparent to rays and hidden from camera rays.

const INV_TWO_PI: f32 = 0.15915494309189535;
const ALPHA_MIN: f32 = 2.0e-4;
// Scene features. portable.rs sets these to false in the source it compiles
// for a scene without the feature (ShaderFeatures in material.rs), so that
// code compiles away and the path tracer keeps its register use and speed.
// Participating media inside transmissive solids.
const MM_MEDIA: bool = true;
// Thin walls that transmit, which light and paths cross straight through.
const MM_THIN_WALLS: bool = true;
// Subsurface random walks.
const MM_SUBSURFACE: bool = true;
// Thin-film iridescence.
const MM_THIN_FILM: bool = true;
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
fn uniform_sphere(u: vec2<f32>) -> vec3<f32> {
    let z = 1.0 - 2.0 * u.x; let r = sqrt(max(0.0, 1.0 - z * z)); let phi = 2.0 * PI_F * u.y;
    return vec3(r * cos(phi), r * sin(phi), z);
}
// Point and spot lights of nonzero radius are spheres of uniform radiance,
// as Cycles' sphere lights (soft falloff off). A spot masks every emitted
// ray by that ray's own direction, so its cone leaves the whole sphere and
// its edge softens with the radius; inside the sphere it is not masked.
fn sample_analytic(light: AnalyticLight, p: vec3<f32>, u: vec2<f32>) -> LightSample {
    var ls = no_light();
    if light.kind == LIGHT_POINT || light.kind == LIGHT_SPOT {
        let d = light.position - p; let d2 = dot(d, d);
        if d2 <= 1e-12 { return ls; }
        if light.radius <= 0.0 {
            let axis = d * inverseSqrt(d2);
            let attenuation = spot_attenuation(light, -axis);
            if attenuation <= 0.0 { return ls; }
            ls.direction = axis; ls.distance = sqrt(d2);
            ls.radiance = light.radiance * attenuation / d2;
            ls.pdf = 1.0; ls.delta = true;
            return ls;
        }
        let r2 = light.radius * light.radius;
        if d2 <= r2 {
            ls.direction = uniform_sphere(u);
            let b = dot(d, ls.direction);
            ls.distance = b + sqrt(max(0.0, r2 - (d2 - b * b)));
            ls.radiance = light.radiance;
            ls.pdf = 0.25 * INV_PI_F;
            return ls;
        }
        let one_minus = sphere_one_minus_cos(d2, r2);
        ls.direction = cone_direction(d * inverseSqrt(d2), one_minus, u);
        let attenuation = spot_attenuation(light, -ls.direction);
        if attenuation <= 0.0 { return ls; }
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
// against the BSDF density bsdf_pdf (0 for unweighted). Light sampling
// densities are those of the path vertex `vertex`, which differs from the
// ray origin after transparent surfaces. In a medium of extinction sigma_t
// each hit is weighted by its transmittance over the probability that the
// free flight (channel mixture probs) passed it; probs of zero mean a
// deterministic, absorbing-only medium.
fn analytic_light_hits(ray: Ray, t_max: f32, bsdf_pdf: f32, vertex: vec3<f32>,
                       sigma_t: vec3<f32>, probs: vec3<f32>) -> vec3<f32> {
    var sum = vec3(0.0);
    let count = lt_u32(LT_ANALYTIC);
    for (var i = 0u; i < count; i += 1u) {
        let light = analytic_light(i);
        var t = -1.0; var pdf = 0.0; var radiance = light.radiance;
        if light.kind == LIGHT_POINT || light.kind == LIGHT_SPOT {
            if light.radius <= 0.0 { continue; }
            let r2 = light.radius * light.radius;
            let oc = ray.origin - light.position;
            let b = dot(oc, ray.direction); let c = dot(oc, oc) - r2;
            let disc = b * b - c;
            if disc < 0.0 { continue; }
            // The near side from outside, the far side from inside.
            t = select(-b + sqrt(disc), -b - sqrt(disc), c > 0.0);
            if t <= 1e-5 { continue; }
            let d = light.position - vertex; let d2 = dot(d, d);
            if d2 > r2 {
                radiance *= spot_attenuation(light, -ray.direction);
                pdf = 1.0 / (2.0 * PI_F * sphere_one_minus_cos(d2, r2));
            } else {
                pdf = 0.25 * INV_PI_F;
            }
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
            pdf = area_light_pdf(light, vertex, ray.origin + ray.direction * t);
        } else { continue; }
        if t >= t_max { continue; }
        var weight = 1.0;
        if bsdf_pdf > 0.0 { weight = power_heuristic(bsdf_pdf, pdf * light.pmf); }
        sum += radiance * weight * medium_hit_weight(t, sigma_t, probs);
    }
    return sum;
}
fn medium_hit_weight(t: f32, sigma_t: vec3<f32>, probs: vec3<f32>) -> vec3<f32> {
    let tr = exp(-sigma_t * t);
    if all(probs == vec3(0.0)) { return tr; }
    return tr / max(dot(probs, tr), 1e-20);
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
// Layer 16: GGX with F = 1, unused, unused, Fujii Oren-Nayar.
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
// Belcour and Barla 2017 Airy summation as Cycles evaluates it: polarized
// Fresnel at both interfaces with the signs of their amplitudes as phase
// shifts, three orders. The sensitivity is the real part of the Fourier
// transform of the CIE observer (the Gaussian fit from the Khronos
// KHR_materials_iridescence reference) in linear sRGB, scaled so zero path
// difference is white, as Cycles' table is.
fn iridescence_sensitivity(opd: f32) -> vec3<f32> {
    let phase = 2.0 * PI_F * opd * 1.0e-9;
    let val = vec3(5.4856e-13, 4.4201e-13, 5.2481e-13);
    let pos = vec3(1.6810e+06, 1.7953e+06, 2.2084e+06);
    let spread = vec3(4.3278e+09, 9.3046e+09, 6.6121e+09);
    var xyz = val * sqrt(2.0 * PI_F * spread) * cos(pos * phase) * exp(-phase * phase * spread);
    xyz.x += 9.7470e-14 * sqrt(2.0 * PI_F * 4.5282e+09) * cos(2.2399e+06 * phase) * exp(-4.5282e+09 * phase * phase);
    return (XYZ_TO_SRGB * (xyz / 1.0685e-7)) / vec3(1.2053688, 0.9483195, 0.9100097);
}
// Reflectances (s, p) of a dielectric interface at relative IOR eta, the
// signs of their amplitudes and the (negative) cosine of the refracted ray.
struct Polarized { r: vec2<f32>, sign: vec2<f32>, cos_t: f32 }
fn fresnel_polarized(cos_i: f32, eta: f32) -> Polarized {
    let e = eta * eta - (1.0 - cos_i * cos_i);
    if e <= 0.0 { return Polarized(vec2(1.0), vec2(1.0), 0.0); }
    let ci = abs(cos_i);
    let ct = -sqrt(e) / eta;
    let a = vec2((ci + eta * ct) / (ci - eta * ct), (ct + eta * ci) / (eta * ci - ct));
    return Polarized(a * a, select(vec2(-1.0), vec2(1.0), a >= vec2(0.0)), ct);
}
// s1, s2, s3: sensitivities at 1, 2 and 3 times the path difference.
fn airy_sum(r12: f32, r23: vec3<f32>, phasor: vec3<f32>, s1: vec3<f32>, s2: vec3<f32>, s3: vec3<f32>) -> vec3<f32> {
    let t121 = 1.0 - r12;
    let r123 = r12 * r23;
    let sr = sqrt(r123);
    let rs = t121 * t121 * r23 / max(vec3(1.0) - r123, vec3(1e-6));
    // Phasors are +-1, so odd orders take the phasor and even ones do not.
    let c1 = (rs - vec3(t121)) * sr;
    let c2 = c1 * sr;
    let c3 = c2 * sr;
    return rs + vec3(r12) + 2.0 * (c1 * phasor * s1 + c2 * s2 + c3 * phasor * s3);
}
fn thin_film_fresnel(cos1: f32, film_ior: f32, thickness_nm: f32, base_f0: vec3<f32>) -> vec3<f32> {
    // Below 1 nm the film fades into the ambient medium.
    let eta2 = mix(1.0, film_ior, smoothstep(0.0, 1.0, thickness_nm));
    let top = fresnel_polarized(cos1, eta2);
    if top.cos_t == 0.0 { return vec3(1.0); }
    let sqrt_f0 = sqrt(clamp(base_f0, vec3(0.0), vec3(0.9999)));
    let base_ior = (vec3(1.0) + sqrt_f0) / (vec3(1.0) - sqrt_f0);
    var r23_s = vec3(0.0); var r23_p = vec3(0.0); var sign_s = vec3(1.0); var sign_p = vec3(1.0);
    var tir = vec3(false);
    for (var i = 0; i < 3; i += 1) {
        let bottom = fresnel_polarized(-top.cos_t, base_ior[i] / eta2);
        r23_s[i] = bottom.r.x; r23_p[i] = bottom.r.y;
        sign_s[i] = bottom.sign.x; sign_p[i] = bottom.sign.y;
        tir[i] = bottom.cos_t == 0.0;
    }
    let opd = -2.0 * eta2 * thickness_nm * top.cos_t;
    let s1 = iridescence_sensitivity(opd);
    let s2 = iridescence_sensitivity(2.0 * opd);
    let s3 = iridescence_sensitivity(3.0 * opd);
    let rs = airy_sum(top.r.x, r23_s, -top.sign.x * sign_s, s1, s2, s3);
    let rp = airy_sum(top.r.y, r23_p, -top.sign.y * sign_p, s1, s2, s3);
    return select(clamp(0.5 * (rs + rp), vec3(0.0), vec3(1.0)), vec3(1.0), tir);
}
// Kulla and Conty 2017 average dielectric Fresnel fit.
fn dielectric_fresnel_average(eta: f32) -> f32 { return (eta - 1.0) / (4.08567 + 1.00071 * eta); }

// ----------------------------------------------------------------------------
// Fuzz: the microfiber sheen of Zeltner, Burley and Chiang 2022, the model
// OpenPBR and Cycles use. An LTC of a clamped cosine, its inverse matrix
// [[a, 0, b], [0, a, 0], [0, 0, 1]] in the frame whose x axis is wo projected
// on the surface; the directional albedo scales it. Coefficients are the
// rational and Gaussian fits MaterialX makes to the authors' tables.
fn fuzz_albedo(mu: f32, r: f32) -> f32 {
    let s = r * (0.0206607 + 1.58491 * r) / (0.0379424 + r * (1.32227 + r));
    let m = r * (-0.193854 + r * (-1.14885 + r * (1.7932 - 0.95943 * r * r))) / (0.046391 + r);
    let o = r * (0.000654023 + (-0.0207818 + 0.119681 * r) * r) / (1.26264 + r * (-1.92021 + r));
    let x = (mu - m) / s;
    return clamp(exp(-0.5 * x * x) / (s * sqrt(2.0 * PI_F)) + o, 0.0, 1.0);
}
fn fuzz_ltc(mu: f32, r: f32) -> vec2<f32> {
    let a = (2.58126 * mu + 0.813703 * r) * r / (1.0 + 0.310327 * mu * mu + 2.60994 * mu * r);
    let b = sqrt(max(1.0 - mu, 0.0)) * (r - 1.0) * r * r * r
        / (0.0000254053 + 1.71228 * mu - 1.71506 * mu * r + 1.34174 * r * r);
    return vec2(a, b);
}
// Unit x axis of the fuzz frame: wo's direction on the surface.
fn fuzz_axis(wo: vec3<f32>) -> vec2<f32> {
    let l = length(wo.xy);
    return select(vec2(1.0, 0.0), wo.xy / l, l > 1e-6);
}
// Distribution of wi (local frame), which integrates to one.
fn fuzz_distribution(wo: vec3<f32>, wi: vec3<f32>, ltc: vec2<f32>) -> f32 {
    let x = fuzz_axis(wo);
    let w = vec3(dot(wi.xy, x), wi.y * x.x - wi.x * x.y, wi.z);
    let v = vec3(ltc.x * w.x + ltc.y * w.z, ltc.x * w.y, w.z);
    let len2 = dot(v, v);
    return max(v.z, 0.0) * INV_PI_F * (ltc.x / len2) * (ltc.x / len2);
}
fn sample_fuzz(wo: vec3<f32>, ltc: vec2<f32>, u: vec2<f32>) -> vec3<f32> {
    let r = sqrt(u.x); let phi = 2.0 * PI_F * u.y;
    let v = vec3(r * cos(phi), r * sin(phi), sqrt(max(0.0, 1.0 - u.x)));
    let w = normalize(vec3((v.x - v.z * ltc.y) / ltc.x, v.y / ltc.x, v.z));
    let x = fuzz_axis(wo);
    return vec3(w.x * x.x - w.y * x.y, w.x * x.y + w.y * x.x, w.z);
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
// Specular thin-walled transmission: the ray passes straight through, as
// through Cycles' Transparent BSDF, without becoming a path vertex.
const LOBE_TRANSPARENT: u32 = 8u;
// Thin walls at most this smooth (GGX alpha; roughness 0.05) transmit as a
// transparent slab; rougher ones keep the mirrored microfacet lobe.
const THIN_SPECULAR_ALPHA: f32 = 0.0025;

struct Closure {
    n: vec3<f32>, t: vec3<f32>, b: vec3<f32>, ng: vec3<f32>, wo: vec3<f32>,
    inside: bool, thin: bool, thin_transparent: bool,
    // Lobe selection probabilities: fuzz, coat, metal, specular; transmission,
    // diffuse, subsurface.
    p_upper: vec4<f32>, p_lower: vec4<f32>,
    fuzz_weight: f32, fuzz_color: vec3<f32>, fuzz_ltc: vec2<f32>, fuzz_albedo: f32, above_fuzz: f32,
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
    if !MM_THIN_FILM || c.film_weight <= 0.0 { return f; }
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
    c.coat_alpha = vec2(1.0); c.fuzz_ltc = vec2(1.0, 0.0);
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
    if c.fuzz_weight > 0.0 {
        let r = clamp(s.fuzz_roughness, FUZZ_ROUGHNESS_MIN, 1.0);
        c.fuzz_ltc = fuzz_ltc(mu, r);
        c.fuzz_albedo = fuzz_albedo(mu, r);
        c.above_fuzz = 1.0 - c.fuzz_weight * c.fuzz_albedo;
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
    if MM_THIN_FILM && c.film_weight > 0.0 {
        let f = max(dielectric_fresnel(mu, eta_opaque), 1e-4);
        let film = thin_film_fresnel(mu, c.film_ior, c.film_thickness, vec3(dielectric_f0(eta_opaque)));
        e_r = clamp(e_r * mix(vec3(1.0), film / f, c.film_weight), vec3(0.0), vec3(1.0));
    }
    c.opaque_albedo = e_r;
    c.transmission = clamp(s.transmission_weight, 0.0, 1.0);
    c.thin_transparent = MM_THIN_WALLS && c.thin && c.transmission > 0.0 && max(c.alpha.x, c.alpha.y) <= THIN_SPECULAR_ALPHA;
    var translucent_reflect = 0.0;
    if c.thin {
        c.interface_norm = 1.0 / max(single_table(mu, r_eff).x, 1e-3);
        translucent_reflect = luminance(thin_reflectance(c, mu));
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
    c.subsurface = select(0.0, clamp(s.subsurface_weight, 0.0, 1.0), MM_SUBSURFACE);
    c.subsurface_color = s.subsurface_color;
    // Lobe selection from albedos seen from wo.
    let coat_pass = c.above_fuzz * ((1.0 - c.coat_weight)
        + c.coat_weight * (1.0 - c.coat_albedo) * coat_transmittance(c, mu, mu) * c.darkening);
    let w_fuzz = c.fuzz_weight * c.fuzz_albedo * luminance(c.fuzz_color);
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
            let d = fuzz_distribution(wo, wi, c.fuzz_ltc);
            result.f += c.fuzz_weight * c.fuzz_color * (c.fuzz_albedo * d / wi.z);
            result.pdf += c.p_upper.x * d;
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
                if c.thin { f_translucent = thin_reflectance(c, oh) * c.interface_norm; }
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
    // A transparent thin wall transmits only straight through (a delta).
    if c.transmission > 0.0 && !c.thin_transparent {
        if c.thin {
            let wm = vec3(wi.xy, -wi.z);
            let h = normalize(wo + wm);
            result.f += base * dielectric * c.transmission * c.transmission_tint
                * (vec3(1.0) - thin_reflectance(c, dot(wo, h))) * (ggx_reflection_value(wo, wm, c.alpha) * c.interface_norm);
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

// Reflectance of a thin wall at cos theta mu: a slab whose two faces each
// reflect R (the Fresnel F, or the thin film's reflectance where there is
// one) reflects 2R / (1 + R) with its interreflections and transmits the
// rest, so a film as dense as the wall leaves the plain slab.
fn thin_reflectance(c: Closure, mu: f32) -> vec3<f32> {
    let r = film_mix(vec3(dielectric_fresnel(mu, c.eta)), c, mu, vec3(dielectric_f0(c.eta)));
    return 2.0 * r / (vec3(1.0) + r);
}
// Straight-through transmittance of a transparent thin wall at wo, under
// fuzz and coat: without a film the slab's (1 - F) / (1 + F). Shadow rays
// use the same weight, so light sampling and transparent paths agree.
fn thin_pass(c: Closure) -> vec3<f32> {
    if !c.thin_transparent { return vec3(0.0); }
    let mu = c.wo.z;
    let base = c.above_fuzz * ((1.0 - c.coat_weight)
        + c.coat_weight * (1.0 - c.coat_albedo) * coat_transmittance(c, mu, mu));
    return base * (1.0 - c.metalness) * c.transmission * c.transmission_tint * (vec3(1.0) - thin_reflectance(c, mu));
}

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
        case 0u: { wi = sample_fuzz(wo, c.fuzz_ltc, u); }
        case 1u: { wi = sample_ggx_reflection(wo, c.coat_alpha, u); }
        case 2u, 3u: { wi = sample_ggx_reflection(wo, c.alpha, u); }
        case 4u: {
            if c.thin_transparent {
                // The caller continues the ray unchanged.
                result.lobe = LOBE_TRANSPARENT;
                result.weight = thin_pass(c) / p[4];
                result.pdf = 1.0;
                return result;
            }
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
// The homogeneous interior medium of a transmissive material with a depth:
// Beer-Lambert absorption reaching transmission_color at the depth, and
// Henyey-Greenstein scattering of transmission_scatter per depth.
struct Medium { sigma_a: vec3<f32>, sigma_s: vec3<f32>, g: f32 }
fn no_medium() -> Medium { return Medium(vec3(0.0), vec3(0.0), 0.0); }
// `medium` is a material index plus one; zero is outside every medium.
fn medium_at(medium: u32) -> Medium {
    if !MM_MEDIA || medium == 0u { return no_medium(); }
    let m = materials[medium - 1u];
    let depth = max(m.transmission_medium.w, 1e-6);
    return Medium(-log(max(m.transmission.xyz, vec3(1e-4))) / depth,
        max(m.transmission_medium.xyz, vec3(0.0)) / depth, clamp(m.transmission_extra.x, -0.9, 0.9));
}
// Henyey-Greenstein density over the sphere; cos_theta between the travel
// directions before and after scattering (sample_hg's convention).
fn hg_phase(cos_theta: f32, g: f32) -> f32 {
    let denom = max(1.0 + g * g - 2.0 * g * cos_theta, 1e-6);
    return 0.25 * INV_PI_F * (1.0 - g * g) / (denom * sqrt(denom));
}
// Kulla and Fajardo 2012: distances on [lo, hi] with density proportional
// to 1 / (h^2 + (t - delta)^2), the inverse square falloff of a light at
// distance h from the ray.
struct Equiangular { delta: f32, h: f32, theta_a: f32, theta_b: f32, lo: f32, hi: f32 }
fn equiangular(ray: Ray, lo: f32, hi: f32, center: vec3<f32>) -> Equiangular {
    let delta = dot(center - ray.origin, ray.direction);
    let h = max(length(center - ray.origin - ray.direction * delta), 1e-4);
    return Equiangular(delta, h, atan2(lo - delta, h), atan2(hi - delta, h), lo, hi);
}
fn equiangular_sample(e: Equiangular, u: f32) -> f32 {
    return clamp(e.delta + e.h * tan(mix(e.theta_a, e.theta_b, u)), e.lo, e.hi);
}
fn equiangular_pdf(e: Equiangular, t: f32) -> f32 {
    if t < e.lo || t > e.hi { return 0.0; }
    let x = t - e.delta;
    return e.h / (max(e.theta_b - e.theta_a, 1e-12) * (e.h * e.h + x * x));
}
// The point equi-angular distances gather around: a point on the light seen
// from the ray origin, as Cycles' ls->P, not the light's centre. A ray
// through a sphere light's centre would otherwise put nearly every distance
// at that centre, where the light is no brighter than along the rest of the
// chord, and under the indirect clamp the lamp gets a dark dot.
fn equiangular_center(light: AnalyticLight, origin: vec3<f32>, u: vec2<f32>) -> vec3<f32> {
    if light.kind == LIGHT_POINT || light.kind == LIGHT_SPOT {
        if light.radius <= 0.0 { return light.position; }
        let d = light.position - origin; let d2 = dot(d, d);
        let r2 = light.radius * light.radius;
        if d2 <= r2 { return light.position + light.radius * uniform_sphere(u); }
        let direction = cone_direction(d * inverseSqrt(d2), sphere_one_minus_cos(d2, r2), u);
        let b = dot(d, direction);
        return origin + direction * (b - sqrt(max(0.0, r2 - (d2 - b * b))));
    }
    if light.kind == LIGHT_RECT {
        return light.position + light.axis_u * (2.0 * u.x - 1.0) + light.axis_v * (2.0 * u.y - 1.0);
    }
    if light.kind == LIGHT_DISK {
        let r = sqrt(u.x); let phi = 2.0 * PI_F * u.y;
        return light.position + light.axis_u * (r * cos(phi)) + light.axis_v * (r * sin(phi));
    }
    return light.position;
}
// The part of [0, span] along the ray inside the cone that holds all of a
// spot light's emission: the spot's half angle with the apex moved back so
// the cone also holds the light's sphere, as Cycles'
// spot_light_valid_ray_segment. x >= y when the ray misses it.
fn spot_segment(ray: Ray, light: AnalyticLight, span: f32) -> vec2<f32> {
    let cos2 = light.cos_angle * light.cos_angle;
    if cos2 < 1e-4 { return vec2(0.0, span); }
    let apex = light.position - light.direction * (light.radius / sqrt(1.0 - cos2));
    let p = ray.origin - apex;
    let ad = dot(light.direction, ray.direction); let ap = dot(light.direction, p);
    let a = ad * ad - cos2;
    let b = 2.0 * (ad * ap - cos2 * dot(ray.direction, p));
    let c = ap * ap - cos2 * dot(p, p);
    var t0 = 0.0; var t1 = 0.0; var valid = false;
    if a == 0.0 {
        if b != 0.0 { t0 = -c / b; t1 = t0; valid = true; }
    } else {
        let disc = b * b - 4.0 * a * c;
        if disc > -1e-5 {
            let q = -0.5 * (b + select(-1.0, 1.0, b >= 0.0) * sqrt(max(disc, 0.0)));
            if q != 0.0 {
                let r1 = q / a; let r2 = c / q;
                t0 = min(r1, r2); t1 = max(r1, r2);
            }
            valid = true;
        }
    }
    // Keep the roots on the forward nappe.
    let front0 = ap + t0 * ad > 0.0; let front1 = ap + t1 * ad > 0.0;
    if !valid || !(front0 || front1) { return vec2(1.0, 0.0); }
    if !front1 { t1 = t0; t0 = 0.0; } else if !front0 { t0 = t1; t1 = span; }
    return vec2(max(t0, 0.0), min(t1, span));
}
// Free flights truncated to [0, span] over the channel mixture probs; a
// channel whose optical depth is negligible samples uniformly.
fn flight_truncated_sample(sigma_t: vec3<f32>, probs: vec3<f32>, span: f32, u: vec2<f32>) -> f32 {
    let s = sigma_t[pick_channel(probs, u.x)];
    if s * span < 1e-3 { return u.y * span; }
    return -log(1.0 - u.y * (1.0 - exp(-s * span))) / s;
}
fn flight_truncated_pdf(sigma_t: vec3<f32>, probs: vec3<f32>, span: f32, t: f32) -> f32 {
    var pdf = 0.0;
    for (var i = 0u; i < 3u; i += 1u) {
        let s = sigma_t[i];
        if s * span < 1e-3 { pdf += probs[i] / span; }
        else { pdf += probs[i] * s * exp(-s * t) / (1.0 - exp(-s * span)); }
    }
    return pdf;
}
struct Walk { ok: bool, position: vec3<f32>, normal: vec3<f32>, geometric: vec3<f32>, weight: vec3<f32> }
// The walk starts as Cycles' does: refracted through a GGX interface at the
// specular roughness and IOR, a direction only (the entry weight is the
// closure's). A cosine-weighted entry scatters nearer the surface and gives
// back more light.
fn subsurface_entry(s: Surface, wo: vec3<f32>, u: vec2<f32>) -> vec3<f32> {
    let frame = basis(s.normal);
    let local = vec3(dot(wo, frame.tangent), dot(wo, frame.bitangent), dot(wo, s.normal));
    if local.z > 0.0 {
        let alpha = vec2(max(s.roughness * s.roughness, ALPHA_MIN));
        let h = sample_ggx_normal(local, alpha, u);
        let wi = refract(-local, h, 1.0 / clamp(s.ior, 1.01, 3.8));
        let world = frame.tangent * wi.x + frame.bitangent * wi.y + s.normal * wi.z;
        if dot(world, world) > 0.5 && dot(world, s.geometric_normal) < 0.0 { return normalize(world); }
    }
    return cosine_sample(u, -s.geometric_normal);
}
// Random walk inside a closed mesh, after Cycles: albedo inversion and
// distances from Chiang, Kutz and Burley 2016, spectral MIS free flights,
// and Cycles' Dwivedi guiding: half the directions (fewer under strong
// anisotropy) are drawn toward the entry surface, or toward the opposite
// one when the first segment found it close, with distances stretched to
// match, all combined by the balance heuristic. Guided walks reach the
// surface in fewer steps with less variance. After ten steps the walk turns
// isotropic by the similarity relation, as in Cycles.
// Free-flight pdf of a segment of length t under sigma_t, ending in a
// scattering event or (hit) at the surface.
fn walk_pdf(sigma_t: vec3<f32>, t: f32, hit: bool) -> vec3<f32> {
    let tr = exp(-sigma_t * t);
    return select(sigma_t * tr, tr, hit);
}
fn subsurface_walk(s: Surface, wo: vec3<f32>, rng: ptr<function, u32>) -> Walk {
    var walk = Walk(false, s.position, s.normal, s.geometric_normal, vec3(1.0));
    let a = clamp(s.subsurface_color, vec3(0.0), vec3(1.0));
    // The fit reaches 0.99889 at white; lift it to exactly 1 so a white walk
    // conserves energy, changing albedos below 0.9 by under 2e-4.
    let a4 = a * a * a * a;
    let alpha = vec3(1.0) - exp(a * (-5.09406 + a * (2.61188 - a * 4.31805))) + 0.0011126 * a4 * a4;
    let scale = vec3(1.9) - a + 3.5 * (a - vec3(0.8)) * (a - vec3(0.8));
    let reduced_t = 1.0 / max(s.subsurface_radius * scale, vec3(1e-5));
    let g_org = clamp(s.subsurface_scatter_anisotropy, -0.9, 0.9);
    let sigma_s_org = min(alpha, vec3(1.0)) * reduced_t / (1.0 - g_org);
    let sigma_a = (vec3(1.0) - min(alpha, vec3(1.0))) * reduced_t;
    let sigma_t_org = sigma_s_org + sigma_a;
    // Dwivedi's diffusion length for the highest single-scattering albedo
    // (d'Eon and Krivanek 2020, eq. 67).
    let albedo = max_component(sigma_s_org / sigma_t_org);
    let v = 1.0 / sqrt(max(1.0 - pow(albedo, 2.44294 - 0.0215813 * albedo + 0.578637 / max(albedo, 1e-4)), 1e-12));
    // A medium that barely scatters has no useful diffusion length.
    let guiding = v > 1.0001 && v < 1e6;
    let phase_log = select(1.0, log((v + 1.0) / (v - 1.0)), guiding);
    let guided_org = select(0.0, 1.0 - max(0.5, pow(abs(g_org), 0.125)), guiding);
    let n = s.geometric_normal;
    var direction = subsurface_entry(s, wo, random_pair(rng));
    let start = offset_origin(s.position, n, direction);
    var position = start;
    var weight = vec3(1.0);
    var opposite = -1.0;
    for (var step = 0u; step < 256u; step += 1u) {
        var g = g_org; var sigma_s = sigma_s_org; var sigma_t = sigma_t_org; var guided_fraction = guided_org;
        if step > 9u {
            g = 0.0; sigma_s = sigma_s_org * (1.0 - g_org); sigma_t = sigma_a + sigma_s;
            guided_fraction = select(0.0, 0.75, guiding);
        }
        let probs = channel_probabilities(weight);
        let channel = pick_channel(probs, random_float(rng));
        let u_distance = random_float(rng);
        var sample_sigma = sigma_t[channel];
        var backward = 0.0; var forward_factor = 0.0; var backward_factor = 0.0;
        var forward_stretch = 1.0; var backward_stretch = 1.0;
        if step > 0u {
            let guided = random_float(rng) < guided_fraction;
            if opposite >= 0.0 {
                let x = clamp(dot(position - start, -n), 0.0, opposite);
                backward = 1.0 / (1.0 + exp((opposite - 2.0 * x) / v));
            }
            let guide_backward = random_float(rng) < backward;
            let u = random_pair(rng);
            var cos_n: f32; var next: vec3<f32>;
            if guided {
                cos_n = v - (v + 1.0) * exp(-u.x * phase_log);
                if guide_backward { cos_n = -cos_n; }
                let sin_n = sqrt(max(0.0, 1.0 - cos_n * cos_n)); let phi = 2.0 * PI_F * u.y;
                next = local_to_world(vec3(sin_n * cos(phi), sin_n * sin(phi), cos_n), n);
            } else {
                next = sample_hg(direction, g, u);
                cos_n = dot(next, n);
            }
            let hg = max(hg_phase(dot(direction, next), g), 1e-20);
            direction = next;
            forward_factor = INV_TWO_PI / ((v - cos_n) * phase_log) / hg;
            backward_factor = INV_TWO_PI / ((v + cos_n) * phase_log) / hg;
            forward_stretch = 1.0 - cos_n / v;
            backward_stretch = 1.0 + cos_n / v;
            if guided { sample_sigma *= select(forward_stretch, backward_stretch, guide_backward); }
        }
        var t = -log(max(1.0 - u_distance, 1e-10)) / sample_sigma;
        // The first segment looks further, for a nearby opposite surface
        // that backward guiding can aim at.
        var reach = t;
        if step == 0u { reach = max(t, 10.0 / min(sigma_t.x, min(sigma_t.y, sigma_t.z))); }
        let ray = Ray(position, direction);
        let found = trace(ray, reach, false);
        if step == 0u && found.triangle != NO_HIT {
            opposite = dot(direction * found.distance + position - start, -n);
        }
        let hit = found.triangle != NO_HIT && found.distance < t;
        if hit { t = found.distance; }
        var pdf = walk_pdf(sigma_t, t, hit);
        if step > 0u && guided_fraction > 0.0 {
            var guided_pdf = walk_pdf(forward_stretch * sigma_t, t, hit) * forward_factor;
            if opposite >= 0.0 {
                guided_pdf = mix(guided_pdf, walk_pdf(backward_stretch * sigma_t, t, hit) * backward_factor, backward);
            }
            pdf = mix(pdf, guided_pdf, guided_fraction);
        }
        let tr = exp(-sigma_t * t);
        weight *= select(sigma_s * tr, tr, hit) / max(dot(probs, pdf), 1e-20);
        if hit {
            let exit = surface_at(ray, found);
            walk.ok = true; walk.position = exit.position;
            walk.normal = -exit.normal; walk.geometric = -exit.geometric_normal;
            walk.weight = weight;
            return walk;
        }
        if !finite3(weight) { return walk; }
        position += direction * t;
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
// What a shadow ray keeps crossing one surface: the share not cut out by
// opacity, plus the straight-through slab of a transparent thin wall.
// Everything else blocks it, refracting glass included, as in Cycles.
fn shadow_pass(ray: Ray, hit: Hit) -> vec3<f32> {
    let m = materials[u32(triangles[hit.triangle].generated0.w)];
    if !shadow_crosses(m) { return vec3(max(1.0 - m.emission.w, 0.0)); }
    let s = evaluate_surface(ray, hit);
    let c = make_closure(s, -ray.direction, 0.0);
    return vec3(1.0 - s.opacity) + s.opacity * thin_pass(c);
}
// Whether a shadow ray can cross a surface of material m: a transparent
// thin wall, or one cut out by opacity.
fn shadow_crosses(m: GpuMaterial) -> bool {
    let thin = (m.info.w & 1u) != 0u && m.transmission.w > 0.0;
    return (MM_THIN_WALLS && thin) || m.emission.w < 1.0;
}
// Transmittance toward a light `distance` away, starting in `medium`.
// Shadow rays cross only surfaces that leave the medium unchanged.
fn shadow_transmittance(origin: vec3<f32>, direction: vec3<f32>, distance: f32, medium: u32) -> vec3<f32> {
    var transmittance = vec3(1.0);
    if medium != 0u {
        let md = medium_at(medium);
        transmittance = exp(-(md.sigma_a + md.sigma_s) * distance);
        if max_component(transmittance) <= 0.0 { return vec3(0.0); }
    }
    // A cheap any-hit test first: no hit leaves the light visible, and a
    // surface no shadow ray crosses blocks it whatever else is on the way.
    // Only a crossable first hit needs the surfaces stepped through in order.
    let first = trace(Ray(origin, direction), distance, true);
    if first.triangle == NO_HIT { return transmittance; }
    if (lt_u32(LT_FLAGS) & FLAG_TRANSPARENT) == 0u
        || !shadow_crosses(materials[u32(triangles[first.triangle].generated0.w)]) {
        return vec3(0.0);
    }
    var o = origin; var remaining = distance;
    for (var i = 0u; i < 16u; i += 1u) {
        let ray = Ray(o, direction);
        let hit = trace(ray, remaining, false);
        if hit.triangle == NO_HIT { return transmittance; }
        transmittance *= shadow_pass(ray, hit);
        if max_component(transmittance) <= 0.0 { return vec3(0.0); }
        let tri = triangles[hit.triangle];
        let w = vec3(1.0 - hit.bary.x - hit.bary.y, hit.bary.x, hit.bary.y);
        let p = tri.v0.xyz * w.x + tri.v1.xyz * w.y + tri.v2.xyz * w.z;
        let n = cross(tri.v1.xyz - tri.v0.xyz, tri.v2.xyz - tri.v0.xyz);
        o = offset_origin(p, safe_normalize(n, direction), direction);
        remaining -= hit.distance;
    }
    return vec3(0.0);
}
// The medium a ray leaving surface s along `direction` travels in, given
// the medium the path arrived in: crossing a transmissive solid's surface
// enters or leaves its interior, as the path tracer's transmission does.
fn medium_after(s: Surface, medium: u32, direction: vec3<f32>) -> u32 {
    if dot(direction, s.geometric_normal) >= 0.0 || s.thin_walled || s.transmission_weight <= 0.0 { return medium; }
    if !s.front_face { return 0u; }
    return select(0u, s.material + 1u, materials[s.material].transmission_medium.w > 0.0);
}
fn pick_light(choice: f32) -> u32 { return search_cdf(lt_u32(LT_CDF), lt_u32(LT_ENTRIES), choice); }
// One sample of light `entry` seen from p; its pdf includes the selection
// probability. `normal` orients the constant world's cosine sampling: the
// shading normal on surfaces, the ray direction in a medium.
fn sample_light_entry(entry: u32, p: vec3<f32>, normal: vec3<f32>, u: vec2<f32>) -> LightSample {
    let analytic = lt_u32(LT_ANALYTIC);
    var ls = no_light();
    if entry < analytic {
        let light = analytic_light(entry);
        ls = sample_analytic(light, p, u);
        ls.pdf *= light.pmf;
    } else if entry == lt_u32(LT_ENV_ENTRY) {
        ls.direction = sample_environment(normal, u);
        ls.distance = FAR;
        ls.pdf = lt_f32(LT_ENV_PMF) * environment_pdf(ls.direction, normal);
        if ls.pdf > 0.0 { ls.radiance = environment_radiance(ls.direction); }
    } else {
        let index = lt_u32(lt_u32(LT_TRIANGLES) + entry - analytic);
        let tri = triangles[index];
        let r = sqrt(u.x);
        let bary = vec2(r * (1.0 - u.y), r * u.y);
        let y = tri.v0.xyz * (1.0 - r) + tri.v1.xyz * bary.x + tri.v2.xyz * bary.y;
        let delta = y - p; let d2 = dot(delta, delta);
        if d2 > 1e-12 {
            ls.distance = sqrt(d2); ls.direction = delta / ls.distance;
            ls.pdf = triangle_light_pdf(index, p, y);
            if ls.pdf > 0.0 {
                let probe = Ray(p, ls.direction);
                ls.radiance = evaluate_surface(probe, Hit(ls.distance, bary, index)).emission;
                ls.distance *= 1.0 - 1e-4;
            }
        }
    }
    return ls;
}
fn direct_light(s: Surface, c: Closure, medium: u32, rng: ptr<function, u32>) -> vec3<f32> {
    let entries = lt_u32(LT_ENTRIES);
    let choice = random_float(rng); let u = random_pair(rng);
    if entries == 0u { return vec3(0.0); }
    let ls = sample_light_entry(pick_light(choice), s.position, s.normal, u);
    if !(ls.pdf > 0.0) || max_component(ls.radiance) <= 0.0 { return vec3(0.0); }
    let e = closure_eval(c, ls.direction);
    if max_component(e.f) <= 0.0 { return vec3(0.0); }
    let origin = offset_origin(s.position, s.geometric_normal, ls.direction);
    var limit = ls.distance;
    if limit < FAR { limit = max(0.0, length(s.position + ls.direction * ls.distance - origin) * (1.0 - 1e-5)); }
    let visible = shadow_transmittance(origin, ls.direction, limit, medium_after(s, medium, ls.direction));
    if max_component(visible) <= 0.0 { return vec3(0.0); }
    var weight = 1.0;
    if !ls.delta { weight = power_heuristic(ls.pdf, e.pdf); }
    return e.f * abs(dot(c.n, ls.direction)) * ls.radiance * visible * (weight / ls.pdf);
}
// Light scattered toward the ray by the medium along [0, span], from one
// light sample: the distance by one-sample MIS of equi-angular sampling
// (toward the chosen light, when it is local) and truncated free flights;
// the direction by light sampling, MIS weighted against phase sampling,
// whose light hits the continuing path counts. Per unit path throughput
// at the segment start.
fn medium_direct(ray: Ray, span: f32, md: Medium, medium: u32, probs: vec3<f32>, rng: ptr<function, u32>) -> vec3<f32> {
    let entries = lt_u32(LT_ENTRIES);
    let choice = random_float(rng); let u = random_pair(rng);
    let u_distance = random_pair(rng); let u_technique = random_float(rng);
    let u_center = random_pair(rng);
    if entries == 0u || !(span > 0.0) { return vec3(0.0); }
    let entry = pick_light(choice);
    let sigma_t = md.sigma_a + md.sigma_s;
    var local = false;
    var e = Equiangular(0.0, 1.0, 0.0, 0.0, 0.0, span);
    if entry < lt_u32(LT_ANALYTIC) {
        let light = analytic_light(entry);
        if light.kind != LIGHT_SUN {
            // Equi-angular distances only where the light can shine: a spot
            // lights the part of the ray inside its cone, and none if the ray
            // misses it.
            var range = vec2(0.0, span);
            if light.kind == LIGHT_SPOT { range = spot_segment(ray, light, span); }
            if !(range.y > range.x) { return vec3(0.0); }
            local = true;
            e = equiangular(ray, range.x, range.y, equiangular_center(light, ray.origin, u_center));
        }
    }
    // One distance per segment from either technique, weighted by the power
    // heuristic as Cycles does: a distance the other technique favours
    // carries little, which keeps samples small under the indirect clamp.
    let equi = local && u_technique < 0.5;
    var t: f32;
    if equi { t = equiangular_sample(e, u_distance.y); }
    else { t = flight_truncated_sample(sigma_t, probs, span, u_distance); }
    t = clamp(t, 0.0, span);
    let pdf_flight = flight_truncated_pdf(sigma_t, probs, span, t);
    var pdf_t = pdf_flight;
    if local {
        let pdf_equi = equiangular_pdf(e, t);
        pdf_t = 0.5 * (pdf_equi * pdf_equi + pdf_flight * pdf_flight) / select(pdf_flight, pdf_equi, equi);
    }
    if !(pdf_t > 0.0) { return vec3(0.0); }
    let x = ray.origin + ray.direction * t;
    let ls = sample_light_entry(entry, x, ray.direction, u);
    if !(ls.pdf > 0.0) || max_component(ls.radiance) <= 0.0 { return vec3(0.0); }
    let phase = hg_phase(dot(ray.direction, ls.direction), md.g);
    let visible = shadow_transmittance(x, ls.direction, ls.distance, medium);
    if max_component(visible) <= 0.0 { return vec3(0.0); }
    var weight = 1.0;
    if !ls.delta { weight = power_heuristic(ls.pdf, phase); }
    return exp(-sigma_t * t) * md.sigma_s * phase * ls.radiance * visible * (weight / (ls.pdf * pdf_t));
}
// Cycles' Clamp Indirect on contributions that took at least one bounce:
// the mean of the channels is limited, so hue is kept. (Blender hands
// Cycles three times the setting, which its kernel compares to the sum.)
fn clamp_indirect(v: vec3<f32>, bounces: u32) -> vec3<f32> {
    let limit = 3.0 * lt_f32(LT_CLAMP);
    if bounces == 0u || limit <= 0.0 { return v; }
    let sum = abs(v.x) + abs(v.y) + abs(v.z);
    if sum > limit { return v * (limit / sum); }
    return v;
}
fn denoise_albedo(s: Surface) -> vec3<f32> {
    let base = clamp(s.color * s.base_weight, vec3(0.0), vec3(1.0));
    let dielectric = mix(mix(base, s.subsurface_color, s.subsurface_weight), vec3(1.0), s.transmission_weight);
    return mix(dielectric, base, s.metallic);
}

// Sample dimensions a path vertex draws at most, subsurface walks aside.
const SOBOL_VERTEX_DIMENSIONS: u32 = 16u;
// ----------------------------------------------------------------------------
fn path_trace(initial_ray: Ray, primary: Hit, rng: ptr<function, u32>) -> vec3<f32> {
    var ray = initial_ray; var hit = primary; var traced = true;
    var radiance = vec3(0.0); var throughput = vec3(1.0);
    var prev_pdf = 0.0; var prev_position = initial_ray.origin; var prev_normal = vec3(0.0, 1.0, 0.0);
    var medium = 0u; var wavelength = 0.0;
    var depth = 0u; var transparent = 0u; var volume_events = 0u;
    var exit_pending = false; var exit_surface = default_surface();
    let max_depth = clamp(u.scene.w, 1u, 32u);
    var iteration = 0u;
    loop {
        // Each vertex starts at its own block of sample dimensions, so its
        // decisions draw the same dimensions in every sample of the pixel;
        // a block a long subsurface walk overran is skipped.
        if mm_sobol { *rng = max(*rng, 1u + iteration * SOBOL_VERTEX_DIMENSIONS); }
        iteration += 1u;
        var s: Surface; var wo: vec3<f32>;
        if exit_pending {
            s = exit_surface; wo = s.normal; exit_pending = false;
        } else {
            if !traced { hit = trace(ray, FAR, false); }
            traced = false;
            let segment = select(FAR, hit.distance, hit.triangle != NO_HIT);
            if medium != 0u && hit.triangle == NO_HIT { break; }
            let md = medium_at(medium);
            let sigma_t = md.sigma_a + md.sigma_s;
            // Free flight in a scattering medium (spectral MIS over channels),
            // with the medium's direct light estimated along the segment for a
            // scattering vertex at this depth.
            var probs = vec3(0.0); var flight = FAR;
            if max_component(md.sigma_s) > 0.0 {
                probs = channel_probabilities(throughput);
                if depth < max_depth {
                    radiance += clamp_indirect(throughput * medium_direct(ray, segment, md, medium, probs, rng), depth);
                }
                let channel = pick_channel(probs, random_float(rng));
                flight = -log(max(1.0 - random_float(rng), 1e-10)) / max(sigma_t[channel], 1e-10);
            }
            if depth > 0u {
                let reach = min(flight, segment);
                radiance += clamp_indirect(throughput * analytic_light_hits(ray, reach, prev_pdf, prev_position, sigma_t, probs), depth - 1u);
            }
            if MM_MEDIA && flight < segment {
                // Scattering: a path vertex that counts as a bounce, as in Cycles.
                let tr = exp(-sigma_t * flight);
                throughput *= md.sigma_s * tr / max(dot(probs, sigma_t * tr), 1e-20);
                volume_events += 1u;
                if volume_events > 256u || !finite3(throughput) || depth >= max_depth { break; }
                let x = ray.origin + ray.direction * flight;
                let direction = sample_hg(ray.direction, md.g, random_pair(rng));
                prev_pdf = hg_phase(dot(ray.direction, direction), md.g);
                prev_position = x; prev_normal = ray.direction;
                ray = Ray(x, direction);
                depth += 1u;
                if depth >= 3u {
                    let survive = min(max_component(throughput), 1.0);
                    if survive < 1.0 {
                        if random_float(rng) >= max(survive, 0.05) { break; }
                        throughput /= max(survive, 0.05);
                    }
                }
                continue;
            }
            if max_component(md.sigma_s) > 0.0 {
                let tr = exp(-sigma_t * segment);
                throughput *= tr / max(dot(probs, tr), 1e-20);
            } else if MM_MEDIA && medium != 0u {
                throughput *= exp(-md.sigma_a * segment);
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
        radiance += clamp_indirect(throughput * direct_light(s, c, medium, rng), depth);
        let bs = sample_closure(c, rng);
        if MM_THIN_WALLS && bs.lobe == LOBE_TRANSPARENT {
            // Straight through a transparent thin wall, which is no path
            // vertex: depth and the MIS state of the last vertex stay.
            throughput *= bs.weight;
            transparent += 1u;
            if transparent > 32u || !finite3(throughput) || max_component(throughput) <= 0.0 { break; }
            ray = Ray(offset_origin(s.position, s.geometric_normal, ray.direction), ray.direction);
            continue;
        }
        if MM_SUBSURFACE && bs.lobe == LOBE_SUBSURFACE {
            let walk = subsurface_walk(s, -ray.direction, rng);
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
                if MM_MEDIA && materials[s.material].transmission_medium.w > 0.0 { medium = s.material + 1u; }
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
    let g1 = ggx_g1(wo, alpha);
    var acc = vec4(0.0);
    let count = side * side;
    for (var i = 0u; i < count; i += 1u) {
        let u = grid_sample(i, side);
        let h = sample_ggx_normal(wo, alpha, u);
        let wr = reflect(-wo, h);
        if wr.z > 0.0 && dot(wo, h) > 0.0 { acc.x += ggx_g2(wo, wr, alpha) / g1; }
        let phi = 2.0 * PI_F * u.y;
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
