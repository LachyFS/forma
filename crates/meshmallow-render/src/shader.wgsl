// Portable counterpart of shader.metal. Keep the scene-linear shading model,
// sample sequence, original polygon edges and display transform in sync.
struct Triangle {
    v0: vec4<f32>, v1: vec4<f32>, v2: vec4<f32>,
    n0: vec4<f32>, n1: vec4<f32>, n2: vec4<f32>,
    base_color: vec4<f32>, emission: vec4<f32>, params: vec4<f32>,
    generated0: vec4<f32>, generated1: vec4<f32>, generated2: vec4<f32>,
}
struct Uniforms {
    cam_origin: vec4<f32>, cam_right: vec4<f32>, cam_up: vec4<f32>, cam_forward: vec4<f32>,
    world: vec4<f32>, camera: vec4<f32>, image: vec4<u32>, scene: vec4<u32>,
    settings: vec4<f32>, preview_lighting: vec4<f32>, preview_display: vec4<f32>,
    // Custom surfaces: animation time in seconds, frame number.
    shader: vec4<f32>,
    // Pixels to draw (x0, y0, x1, y1); the film keeps the rest.
    region: vec4<u32>,
}
struct Ray { origin: vec3<f32>, direction: vec3<f32> }
struct Hit { distance: f32, bary: vec2<f32>, triangle: u32 }
// Shading inputs of one hit. color, metallic, roughness, ior and emission
// keep their original names for custom shaders; they are OpenPBR's
// base_color, base_metalness, specular_roughness, specular_ior and the
// emitted radiance (emission_luminance * emission_color). Every other OpenPBR
// Surface 1.1 parameter uses its specification name. glass is the legacy
// transmission switch: custom code that toggles it sets transmission_weight.
struct Surface {
    position: vec3<f32>, normal: vec3<f32>, geometric_normal: vec3<f32>,
    color: vec3<f32>, emission: vec3<f32>, metallic: f32, roughness: f32,
    ior: f32, front_face: bool, glass: bool,
    tangent: vec3<f32>,
    base_weight: f32, base_diffuse_roughness: f32,
    specular_weight: f32, specular_color: vec3<f32>, specular_roughness_anisotropy: f32,
    transmission_weight: f32, transmission_color: vec3<f32>, transmission_depth: f32,
    transmission_scatter: vec3<f32>, transmission_scatter_anisotropy: f32,
    transmission_dispersion_scale: f32, transmission_dispersion_abbe_number: f32,
    // subsurface_radius already multiplied by subsurface_radius_scale.
    subsurface_weight: f32, subsurface_color: vec3<f32>, subsurface_radius: vec3<f32>,
    subsurface_scatter_anisotropy: f32,
    coat_weight: f32, coat_color: vec3<f32>, coat_roughness: f32, coat_roughness_anisotropy: f32,
    coat_ior: f32, coat_darkening: f32,
    fuzz_weight: f32, fuzz_color: vec3<f32>, fuzz_roughness: f32,
    // thin_film_thickness is in micrometres, as in the material.
    thin_film_weight: f32, thin_film_thickness: f32, thin_film_ior: f32,
    opacity: f32, thin_walled: bool, material: u32,
}
struct BsdfSample { direction: vec3<f32>, value: vec3<f32>, pdf: f32 }
struct BsdfValue { value: vec3<f32>, pdf: f32 }
struct Basis { tangent: vec3<f32>, bitangent: vec3<f32> }

@group(0) @binding(0) var<uniform> u: Uniforms;
@group(0) @binding(1) var<storage, read> triangles: array<Triangle>;
// Binding 2 (the acceleration structure) and trace_scene come from the
// traversal source the renderer appends: traverse_wide.wgsl,
// traverse_hardware.wgsl or the reference traverse_binary.wgsl.
// Light table for Rendered; see lights.rs for its layout.
@group(0) @binding(3) var<storage, read> light_data: array<u32>;
@group(0) @binding(4) var<storage, read_write> accumulation: array<vec4<f32>>;
// Pack both guides into one binding to stay within the portable limit of eight
// storage buffers alongside geometry, materials, image textures and beauty.
struct DenoiseGuide { albedo: vec4<f32>, normal: vec4<f32> }
@group(0) @binding(9) var<storage, read_write> denoise_guides: array<DenoiseGuide>;
@group(0) @binding(5) var output: texture_storage_2d<rgba8unorm, write>;
// Directional albedo tables baked at startup (bake_bsdf_tables).
@group(0) @binding(10) var bsdf_tables: texture_2d_array<f32>;
// Equirectangular environment radiance for Rendered; 1x1 when unused.
@group(0) @binding(11) var render_environment: texture_2d<f32>;

const PI_F: f32 = 3.14159265358979323846;
const INV_PI_F: f32 = 0.31830988618379067154;
const NO_HIT: u32 = 0xffffffffu;
// WGSL deliberately excludes infinity literals. This finite sentinel also
// makes BVH traversal independent of the backend's infinity optimizations.
const FAR: f32 = 3.402823466e38;
// Scene-linear selection outline, and the inward band width in render pixels
// at a 2x backing scale: 2 points. Rendered renders at 1x and halves it. A
// soft wash, SELECTION_HALO strong, reaches HALO_REACH band widths in from
// the silhouette. Both shaders, and the denoised viewport image, use the
// same values.
const SELECTION_COLOR = vec3(0.055, 0.40, 0.95);
const SELECTION_WIDTH: f32 = 4.0;
const SELECTION_HALO: f32 = 0.3;
const HALO_REACH: f32 = 2.25;

fn hash_u32(input: u32) -> u32 {
    var x = input;
    x ^= x >> 16u; x *= 0x7feb352du;
    x ^= x >> 15u; x *= 0x846ca68bu;
    return x ^ (x >> 16u);
}
fn random_float(state: ptr<function, u32>) -> f32 {
    *state = *state * 747796405u + 2891336453u;
    let word = ((*state >> ((*state >> 28u) + 4u)) ^ *state) * 277803737u;
    return f32(((word >> 22u) ^ word) >> 8u) * (1.0 / 16777216.0);
}
fn random_pair(state: ptr<function, u32>) -> vec2<f32> {
    let x = random_float(state);
    return vec2(x, random_float(state));
}
fn luminance(v: vec3<f32>) -> f32 { return dot(v, vec3(0.2126, 0.7152, 0.0722)); }
fn max_component(v: vec3<f32>) -> f32 { return max(v.x, max(v.y, v.z)); }
fn finite3(v: vec3<f32>) -> bool { return all(abs(v) <= vec3(FAR)); }
fn safe_normalize(v: vec3<f32>, fallback: vec3<f32>) -> vec3<f32> {
    let len2 = dot(v, v);
    if len2 > 1e-20 { return v * inverseSqrt(len2); }
    return fallback;
}
fn basis(n: vec3<f32>) -> Basis {
    let axis = select(vec3(1.0, 0.0, 0.0), vec3(0.0, 1.0, 0.0), abs(n.y) < 0.999);
    let t = safe_normalize(cross(axis, n), vec3(1.0, 0.0, 0.0));
    return Basis(t, cross(n, t));
}
fn local_to_world(v: vec3<f32>, n: vec3<f32>) -> vec3<f32> {
    let frame = basis(n);
    return frame.tangent * v.x + frame.bitangent * v.y + n * v.z;
}
fn cosine_sample(uv: vec2<f32>, n: vec3<f32>) -> vec3<f32> {
    let r = sqrt(uv.x); let phi = 2.0 * PI_F * uv.y;
    return local_to_world(vec3(r * cos(phi), r * sin(phi), sqrt(max(0.0, 1.0 - uv.x))), n);
}
fn power_heuristic(a: f32, b: f32) -> f32 {
    if a <= 0.0 { return 0.0; }
    let ratio = b / a;
    return 1.0 / (1.0 + ratio * ratio);
}
fn offset_component(p: f32, n: f32) -> f32 {
    let offset = i32(256.0 * n);
    let shifted = bitcast<f32>(bitcast<i32>(p) + select(offset, -offset, p < 0.0));
    return select(shifted, p + n * (1.0 / 65536.0), abs(p) < (1.0 / 32.0));
}
fn offset_origin(p: vec3<f32>, normal: vec3<f32>, outgoing: vec3<f32>) -> vec3<f32> {
    let n = select(-normal, normal, dot(normal, outgoing) >= 0.0);
    return vec3(offset_component(p.x, n.x), offset_component(p.y, n.y), offset_component(p.z, n.z));
}
fn inverse_component(v: f32) -> f32 {
    if abs(v) < 1e-30 { return select(1e30, -1e30, v < 0.0); }
    return 1.0 / v;
}
fn triangle_hit(ray: Ray, tri: Triangle, hit: ptr<function, Hit>, index: u32) -> bool {
    let e1 = tri.v1.xyz - tri.v0.xyz; let e2 = tri.v2.xyz - tri.v0.xyz;
    let p = cross(ray.direction, e2);
    let determinant = dot(e1, p);
    let scale = sqrt(dot(e1, e1) * dot(e2, e2));
    if abs(determinant) <= max(1e-30, scale * 1e-8) { return false; }
    let inv = 1.0 / determinant;
    let t = ray.origin - tri.v0.xyz;
    let bary_u = dot(t, p) * inv;
    if bary_u < 0.0 || bary_u > 1.0 { return false; }
    let q = cross(t, e1);
    let bary_v = dot(ray.direction, q) * inv;
    if bary_v < 0.0 || bary_u + bary_v > 1.0 { return false; }
    let distance = dot(e2, q) * inv;
    if distance <= 1e-7 || distance >= (*hit).distance { return false; }
    *hit = Hit(distance, vec2(bary_u, bary_v), index);
    return true;
}
fn trace(ray: Ray, limit: f32, any_hit: bool) -> Hit {
    return trace_scene(ray, limit, any_hit, false);
}
fn surface_at(ray: Ray, hit: Hit) -> Surface {
    let tri = triangles[hit.triangle];
    let weights = vec3(1.0 - hit.bary.x - hit.bary.y, hit.bary.x, hit.bary.y);
    var geometric = safe_normalize(cross(tri.v1.xyz - tri.v0.xyz, tri.v2.xyz - tri.v0.xyz), vec3(0.0, 1.0, 0.0));
    var normal = safe_normalize(weights.x * tri.n0.xyz + weights.y * tri.n1.xyz + weights.z * tri.n2.xyz, geometric);
    if dot(normal, geometric) < 0.0 { geometric = -geometric; }
    let front_face = dot(geometric, ray.direction) < 0.0;
    if dot(geometric, ray.direction) > 0.0 { geometric = -geometric; normal = -normal; }
    if dot(normal, -ray.direction) < 1e-4 { normal = geometric; }
    var s = default_surface();
    // From the barycentrics, not origin + t * direction: its error then scales
    // with the vertices, not with the ray length, so offset_origin's
    // integer-ulp offset (Wächter and Binder 2019) clears the surface even on
    // long thin triangles seen from afar.
    s.position = tri.v0.xyz * weights.x + tri.v1.xyz * weights.y + tri.v2.xyz * weights.z;
    s.normal = normal; s.geometric_normal = geometric;
    s.color = clamp(tri.base_color.xyz, vec3(0.0), vec3(1.0));
    s.emission = max(tri.emission.xyz, vec3(0.0));
    s.metallic = clamp(tri.params.x, 0.0, 1.0); s.roughness = clamp(tri.params.y, 0.025, 1.0);
    s.front_face = front_face; s.material = u32(tri.generated0.w);
    return s;
}
fn default_surface() -> Surface {
    var s: Surface;
    s.normal = vec3(0.0, 1.0, 0.0); s.geometric_normal = s.normal; s.tangent = vec3(1.0, 0.0, 0.0);
    s.color = vec3(0.8); s.roughness = 0.5; s.ior = 1.5; s.front_face = true;
    s.base_weight = 1.0; s.specular_weight = 1.0; s.specular_color = vec3(1.0);
    s.transmission_color = vec3(1.0); s.transmission_dispersion_abbe_number = 20.0;
    s.subsurface_color = vec3(0.8); s.subsurface_radius = vec3(1.0);
    s.coat_color = vec3(1.0); s.coat_ior = 1.6; s.coat_darkening = 1.0;
    s.fuzz_color = vec3(1.0); s.fuzz_roughness = 0.5;
    s.thin_film_thickness = 0.5; s.thin_film_ior = 1.4; s.opacity = 1.0;
    return s;
}
// Radial tangent around world up, as Blender's default anisotropy tangent is
// radial; flat horizontal faces fall back to a fixed direction.
fn default_tangent(n: vec3<f32>) -> vec3<f32> {
    let radial = cross(vec3(0.0, 1.0, 0.0), n);
    if dot(radial, radial) > 1e-6 { return normalize(radial); }
    return basis(n).tangent;
}
fn read_openpbr(s: ptr<function, Surface>, m: GpuMaterial) {
    (*s).color = m.color.xyz; (*s).emission = m.emission.xyz;
    (*s).metallic = m.params.x; (*s).roughness = m.params.y; (*s).ior = m.params.z;
    // Custom surfaces (kind 2) preview as glass when mostly transmissive.
    (*s).glass = m.info.x == 1u || (m.info.x == 2u && m.transmission.w >= 0.5);
    (*s).base_weight = m.color.w;
    (*s).specular_color = m.specular.xyz; (*s).specular_weight = m.specular.w;
    (*s).specular_roughness_anisotropy = m.specular_extra.x;
    (*s).base_diffuse_roughness = m.specular_extra.z; (*s).fuzz_roughness = m.specular_extra.w;
    (*s).transmission_color = m.transmission.xyz; (*s).transmission_weight = m.transmission.w;
    (*s).transmission_scatter = m.transmission_medium.xyz; (*s).transmission_depth = m.transmission_medium.w;
    (*s).transmission_scatter_anisotropy = m.transmission_extra.x;
    (*s).transmission_dispersion_scale = m.transmission_extra.y;
    (*s).transmission_dispersion_abbe_number = m.transmission_extra.z;
    (*s).subsurface_color = m.subsurface.xyz; (*s).subsurface_weight = m.subsurface.w;
    (*s).subsurface_radius = m.subsurface_radius.xyz; (*s).subsurface_scatter_anisotropy = m.subsurface_radius.w;
    (*s).coat_color = m.coat.xyz; (*s).coat_weight = m.coat.w;
    (*s).coat_roughness = m.coat_params.x; (*s).coat_roughness_anisotropy = m.coat_params.y;
    (*s).coat_ior = m.coat_params.z; (*s).coat_darkening = m.coat_params.w;
    (*s).fuzz_color = m.fuzz.xyz; (*s).fuzz_weight = m.fuzz.w;
    (*s).thin_film_weight = m.thin_film.x; (*s).thin_film_thickness = m.thin_film.y; (*s).thin_film_ior = m.thin_film.z;
    (*s).opacity = m.emission.w; (*s).thin_walled = (m.info.w & 1u) != 0u;
    let rotation = m.specular_extra.y;
    let t = default_tangent((*s).normal);
    (*s).tangent = t * cos(rotation) + cross((*s).normal, t) * sin(rotation);
}
fn sane(value: f32, fallback: f32, lo: f32, hi: f32) -> f32 {
    return select(fallback, clamp(value, lo, hi), abs(value) <= FAR);
}
fn sane3(value: vec3<f32>, fallback: vec3<f32>, lo: f32, hi: f32) -> vec3<f32> {
    return select(fallback, clamp(value, vec3(lo), vec3(hi)), finite3(value));
}
// Custom code may write anything; keep every lobe parameter in its valid range.
fn sanitize_openpbr(s: ptr<function, Surface>, before: Surface) {
    (*s).base_weight = sane((*s).base_weight, before.base_weight, 0.0, 1.0);
    (*s).base_diffuse_roughness = sane((*s).base_diffuse_roughness, before.base_diffuse_roughness, 0.0, 1.0);
    (*s).specular_weight = sane((*s).specular_weight, before.specular_weight, 0.0, 1.0);
    (*s).specular_color = sane3((*s).specular_color, before.specular_color, 0.0, 1.0);
    (*s).specular_roughness_anisotropy = sane((*s).specular_roughness_anisotropy, before.specular_roughness_anisotropy, 0.0, 1.0);
    if (*s).glass != before.glass { (*s).transmission_weight = select(0.0, 1.0, (*s).glass); }
    (*s).transmission_weight = sane((*s).transmission_weight, before.transmission_weight, 0.0, 1.0);
    (*s).transmission_color = sane3((*s).transmission_color, before.transmission_color, 0.0, 1.0);
    (*s).transmission_depth = sane((*s).transmission_depth, before.transmission_depth, 0.0, 1e6);
    (*s).transmission_scatter = sane3((*s).transmission_scatter, before.transmission_scatter, 0.0, 1.0);
    (*s).transmission_scatter_anisotropy = sane((*s).transmission_scatter_anisotropy, before.transmission_scatter_anisotropy, -0.99, 0.99);
    (*s).transmission_dispersion_scale = sane((*s).transmission_dispersion_scale, before.transmission_dispersion_scale, 0.0, 1.0);
    (*s).transmission_dispersion_abbe_number = sane((*s).transmission_dispersion_abbe_number, before.transmission_dispersion_abbe_number, 1.0, 1000.0);
    (*s).subsurface_weight = sane((*s).subsurface_weight, before.subsurface_weight, 0.0, 1.0);
    (*s).subsurface_color = sane3((*s).subsurface_color, before.subsurface_color, 0.0, 1.0);
    (*s).subsurface_radius = sane3((*s).subsurface_radius, before.subsurface_radius, 0.0, 1e6);
    (*s).subsurface_scatter_anisotropy = sane((*s).subsurface_scatter_anisotropy, before.subsurface_scatter_anisotropy, -0.99, 0.99);
    (*s).coat_weight = sane((*s).coat_weight, before.coat_weight, 0.0, 1.0);
    (*s).coat_color = sane3((*s).coat_color, before.coat_color, 0.0, 1.0);
    (*s).coat_roughness = sane((*s).coat_roughness, before.coat_roughness, 0.0, 1.0);
    (*s).coat_roughness_anisotropy = sane((*s).coat_roughness_anisotropy, before.coat_roughness_anisotropy, 0.0, 1.0);
    (*s).coat_ior = sane((*s).coat_ior, before.coat_ior, 1.01, 3.0);
    (*s).coat_darkening = sane((*s).coat_darkening, before.coat_darkening, 0.0, 1.0);
    (*s).fuzz_weight = sane((*s).fuzz_weight, before.fuzz_weight, 0.0, 1.0);
    (*s).fuzz_color = sane3((*s).fuzz_color, before.fuzz_color, 0.0, 1.0);
    (*s).fuzz_roughness = sane((*s).fuzz_roughness, before.fuzz_roughness, 0.0, 1.0);
    (*s).thin_film_weight = sane((*s).thin_film_weight, before.thin_film_weight, 0.0, 1.0);
    (*s).thin_film_thickness = sane((*s).thin_film_thickness, before.thin_film_thickness, 0.0, 5.0);
    (*s).thin_film_ior = sane((*s).thin_film_ior, before.thin_film_ior, 1.0, 3.0);
    (*s).opacity = sane((*s).opacity, before.opacity, 0.0, 1.0);
    (*s).tangent = select(before.tangent, safe_normalize((*s).tangent, before.tangent), finite3((*s).tangent));
    (*s).material = before.material;
}
// OpenPBR Surface 1.1 record; see GpuOpenPbr in material.rs for each lane.
struct GpuMaterial {
    color: vec4<f32>, emission: vec4<f32>, params: vec4<f32>, mapping: vec4<f32>,
    info: vec4<u32>, textures: array<u32, 8>,
    specular: vec4<f32>, specular_extra: vec4<f32>,
    transmission: vec4<f32>, transmission_medium: vec4<f32>, transmission_extra: vec4<f32>,
    subsurface: vec4<f32>, subsurface_radius: vec4<f32>,
    coat: vec4<f32>, coat_params: vec4<f32>, fuzz: vec4<f32>, thin_film: vec4<f32>,
    emission_source: vec4<f32>, subsurface_source: vec4<f32>, custom: array<vec4<f32>, 4>,
}
// The custom surface contract; docs/MATERIALS.md describes each field.
struct ShaderInput {
    uv: vec2<f32>, generated: vec3<f32>, position: vec3<f32>, normal: vec3<f32>, view_direction: vec3<f32>,
    time: f32, frame: u32, object_id: u32, material: u32, ray_depth: u32, random: f32, footprint: f32,
    smooth_normal: vec3<f32>, tangent: vec3<f32>, bitangent: vec3<f32>,
    generated_dt: vec3<f32>, generated_db: vec3<f32>, uv_dt: vec2<f32>, uv_db: vec2<f32>,
    params: array<vec4<f32>, 4>,
}
// Bounces before the current shading point; the integrators set it.
var<private> mm_ray_depth: u32;
@group(0) @binding(6) var<storage, read> materials: array<GpuMaterial>;
@group(0) @binding(7) var<storage, read> texture_pixels: array<vec4<f32>>;
@group(0) @binding(8) var<storage, read> texture_levels: array<vec4<u32>>;

// Bridge from the shader library (shader_library.wgsl) to this renderer.
fn mm_image(input: ShaderInput, slot: u32, uv: vec2<f32>) -> vec4<f32> {
    return image_texture(materials[input.material].textures[min(slot, 7u)], uv, input.footprint);
}
fn mm_default_tangent(n: vec3<f32>) -> vec3<f32> { return default_tangent(n); }
fn mm_material_emission(input: ShaderInput) -> vec4<f32> { return materials[input.material].emission_source; }
fn mm_material_subsurface(input: ShaderInput) -> vec4<f32> { return materials[input.material].subsurface_source; }
// Inputs of a custom surface: coordinates, the UV tangent frame, the change
// of generated and UV coordinates per world unit along it (for Bump), and
// per-frame values. e1/e2 are triangle edges, d1/d2 and g1/g2 their UV and
// generated deltas.
fn custom_input(ray: Ray, hit: Hit, tri: Triangle, m: GpuMaterial, s: Surface, smooth_normal: vec3<f32>,
                uv: vec2<f32>, generated: vec3<f32>, footprint: f32, d1: vec2<f32>, d2: vec2<f32>,
                e1: vec3<f32>, e2: vec3<f32>, g1: vec3<f32>, g2: vec3<f32>) -> ShaderInput {
    let n = smooth_normal;
    let fallback = basis(n);
    var t = fallback.tangent; var b = fallback.bitangent;
    let det = d1.x * d2.y - d1.y * d2.x;
    if abs(det) > 1e-8 {
        let along_u = (e1 * d2.y - e2 * d1.y) / det;
        t = safe_normalize(along_u - n * dot(along_u, n), fallback.tangent);
        b = cross(n, t);
        let dpdv = (e2 * d1.x - e1 * d2.x) / det;
        if dot(b, dpdv) > 0.0 { b = -b; }
    }
    let a1 = dot(e1, t); let b1 = dot(e1, b); let a2 = dot(e2, t); let b2 = dot(e2, b);
    let jacobian = a1 * b2 - a2 * b1;
    var gdt = vec3(0.0); var gdb = vec3(0.0); var udt = vec2(0.0); var udb = vec2(0.0);
    if abs(jacobian) > 1e-12 {
        gdt = (g1 * b2 - g2 * b1) / jacobian; gdb = (g2 * a1 - g1 * a2) / jacobian;
        udt = (d1 * b2 - d2 * b1) / jacobian; udb = (d2 * a1 - d1 * a2) / jacobian;
    }
    let seed = hash_u32(hit.triangle ^ hash_u32(bitcast<u32>(hit.bary.x) ^ hash_u32(u.image.z * 7919u + mm_ray_depth)));
    return ShaderInput(uv, generated, s.position, s.normal, -ray.direction,
        u.shader.x, u32(max(u.shader.y, 0.0)), u32(max(tri.params.z, 1.0)) - 1u, u32(tri.generated0.w),
        mm_ray_depth, f32(seed >> 8u) * (1.0 / 16777216.0), footprint,
        smooth_normal, t, b, gdt, gdb, udt, udb, m.custom);
}
// MESHMALLOW_CUSTOM_FUNCTIONS
fn meshmallow_custom(index: u32, surface: Surface, input: ShaderInput) -> Surface { return surface; }

fn direction_uv(direction: vec3<f32>) -> vec2<f32> {
    // Longitude is arbitrary at either pole. atan2(0, 0) is not portable and
    // can turn a horizontal surface's environment lookup into a black texel.
    var longitude = 0.0;
    if direction.x != 0.0 || direction.z != 0.0 {
        longitude = atan2(direction.z, direction.x);
    }
    return vec2(longitude / (2.0 * PI_F) + 0.5, acos(clamp(direction.y, -1.0, 1.0)) / PI_F);
}
fn generated_uv(p: vec3<f32>, face_normal: vec3<f32>, mapping: u32) -> vec2<f32> {
    if mapping == 1u {
        let d = safe_normalize(p - vec3(0.5), vec3(0.0, 1.0, 0.0));
        return direction_uv(d);
    }
    if mapping == 2u { return vec2(p.x, 1.0 - p.z); }
    let a = abs(face_normal);
    if a.x >= a.y && a.x >= a.z { return vec2(select(p.z, 1.0 - p.z, face_normal.x >= 0.0), 1.0 - p.y); }
    if a.y >= a.z { return vec2(p.x, select(p.z, 1.0 - p.z, face_normal.y >= 0.0)); }
    return vec2(select(1.0 - p.x, p.x, face_normal.z >= 0.0), 1.0 - p.y);
}
// Mesh UVs: bvh.rs stores corner i's active UV map coordinate in vi.w and
// ni.w, and flags triangles that have them in generated2.w.
fn has_mesh_uvs(tri: Triangle) -> bool { return tri.generated2.w > 0.5; }
fn mesh_corner_uvs(tri: Triangle) -> array<vec2<f32>, 3> {
    return array(vec2(tri.v0.w, tri.n0.w), vec2(tri.v1.w, tri.n1.w), vec2(tri.v2.w, tri.n2.w));
}
// UV mapping (3) on a mesh with a UV map; without one it falls back to Box.
fn uses_mesh_uvs(tri: Triangle, mapping: u32) -> bool { return mapping == 3u && has_mesh_uvs(tri); }
fn interpolate_uv(corners: array<vec2<f32>, 3>, weights: vec3<f32>) -> vec2<f32> {
    return corners[0] * weights.x + corners[1] * weights.y + corners[2] * weights.z;
}
// Unscaled texture coordinates of the triangle's corners, for derivatives.
fn texture_corner_uvs(tri: Triangle, face: vec3<f32>, mapping: u32) -> array<vec2<f32>, 3> {
    if uses_mesh_uvs(tri, mapping) { return mesh_corner_uvs(tri); }
    let uv0 = generated_uv(tri.generated0.xyz, face, mapping);
    var uv1 = generated_uv(tri.generated1.xyz, face, mapping); var uv2 = generated_uv(tri.generated2.xyz, face, mapping);
    if mapping == 1u { uv1.x -= round(uv1.x - uv0.x); uv2.x -= round(uv2.x - uv0.x); }
    return array(uv0, uv1, uv2);
}
// Material Preview's UV checker (the UV editor's Checker option): 8 x 8
// cells per unit square on the selected object's UV-mapped surface. It only
// shows in Edit mode, under the selection, so it stays low in contrast and
// selected faces read over it.
fn uv_checker_enabled() -> bool { return (u32(u.cam_up.w + 0.5) & 128u) != 0u; }
fn uv_checker(s: Surface, hit: Hit) -> Surface {
    let tri = triangles[hit.triangle];
    if !uv_checker_enabled() || !has_mesh_uvs(tri) || (u.settings.z > 0.0 && tri.params.z != u.settings.z) { return s; }
    let weights = vec3(1.0 - hit.bary.x - hit.bary.y, hit.bary.x, hit.bary.y);
    let cell = vec2<i32>(floor(interpolate_uv(mesh_corner_uvs(tri), weights) * 8.0));
    var c = default_surface();
    c.position = s.position; c.normal = s.normal; c.geometric_normal = s.geometric_normal;
    c.front_face = s.front_face; c.tangent = s.tangent; c.material = s.material;
    c.color = select(vec3(0.4), vec3(0.22), ((cell.x + cell.y) & 1) != 0);
    c.roughness = 0.6; c.specular_weight = 0.5;
    return c;
}
fn wrap_texel(p: i32, size: u32) -> u32 { let n = i32(size); return u32((p % n + n) % n); }
fn bilinear_texture(desc: vec4<u32>, uv: vec2<f32>) -> vec4<f32> {
    let p = fract(uv) * vec2<f32>(desc.yz) - vec2(0.5);
    let a = vec2<i32>(floor(p)); let f = fract(p);
    let x0 = wrap_texel(a.x, desc.y); let x1 = wrap_texel(a.x + 1, desc.y);
    let y0 = wrap_texel(a.y, desc.z); let y1 = wrap_texel(a.y + 1, desc.z);
    return mix(mix(texture_pixels[desc.x + y0 * desc.y + x0], texture_pixels[desc.x + y0 * desc.y + x1], f.x),
               mix(texture_pixels[desc.x + y1 * desc.y + x0], texture_pixels[desc.x + y1 * desc.y + x1], f.x), f.y);
}
fn image_texture(index: u32, uv: vec2<f32>, footprint: f32) -> vec4<f32> {
    if index == NO_HIT { return vec4(1.0); }
    let desc = texture_levels[index];
    let lod = clamp(log2(max(1.0, footprint * f32(max(desc.y, desc.z)))), 0.0, f32(desc.w - 1u));
    let lo = u32(floor(lod)); let hi = min(lo + 1u, desc.w - 1u);
    return mix(bilinear_texture(texture_levels[index + lo], uv), bilinear_texture(texture_levels[index + hi], uv), fract(lod));
}
fn evaluate_surface(ray: Ray, hit: Hit) -> Surface {
    var s = surface_at(ray, hit);
    let tri = triangles[hit.triangle]; let m = materials[u32(tri.generated0.w)];
    read_openpbr(&s, m);
    var before = s;
    // Plain materials need neither generated UVs nor texture derivatives.
    // Custom shaders still receive the complete ShaderInput without textures.
    if m.info.x == 2u || m.textures[0] != NO_HIT || m.textures[1] != NO_HIT
        || m.textures[2] != NO_HIT || m.textures[3] != NO_HIT || m.textures[4] != NO_HIT {
        let weights = vec3(1.0 - hit.bary.x - hit.bary.y, hit.bary.x, hit.bary.y);
        let q0 = tri.generated0.xyz; let q1 = tri.generated1.xyz; let q2 = tri.generated2.xyz;
        let generated = q0 * weights.x + q1 * weights.y + q2 * weights.z;
        let face = safe_normalize(cross(q1 - q0, q2 - q0), vec3(0.0, 1.0, 0.0));
        let corners = texture_corner_uvs(tri, face, m.info.y);
        var uv = generated_uv(generated, face, m.info.y);
        if uses_mesh_uvs(tri, m.info.y) { uv = interpolate_uv(corners, weights); }
        uv = uv * m.mapping.xy + m.mapping.zw;
        let d1 = (corners[1] - corners[0]) * m.mapping.xy; let d2 = (corners[2] - corners[0]) * m.mapping.xy;
        let e1 = tri.v1.xyz - tri.v0.xyz; let e2 = tri.v2.xyz - tri.v0.xyz;
        let density = max(length(d1) / max(length(e1), 1e-6), length(d2) / max(length(e2), 1e-6));
        let pixel_width = 2.0 * select(hit.distance * u.camera.x, u.camera.z, u.camera.w > 0.5) / f32(u.image.y);
        let footprint = density * pixel_width / max(0.15, abs(dot(s.normal, ray.direction)));
        s.color = m.color.xyz * image_texture(m.textures[0], uv, footprint).xyz;
        s.emission = m.emission.xyz * image_texture(m.textures[4], uv, footprint).xyz;
        s.metallic = m.params.x; s.roughness = m.params.y;
        if m.textures[2] != NO_HIT { s.metallic = image_texture(m.textures[2], uv, footprint).x; }
        if m.textures[1] != NO_HIT { s.roughness = image_texture(m.textures[1], uv, footprint).x; }
        let determinant = d1.x * d2.y - d1.y * d2.x;
        let smooth_normal = s.normal;
        if m.textures[3] != NO_HIT && abs(determinant) > 1e-8 {
            var t = (e1 * d2.y - e2 * d1.y) / determinant;
            t = safe_normalize(t - s.normal * dot(t, s.normal), vec3(1.0, 0.0, 0.0));
            var b = cross(s.normal, t);
            let dpdv = (e2 * d1.x - e1 * d2.x) / determinant;
            if dot(b, dpdv) > 0.0 { b = -b; }
            var map = image_texture(m.textures[3], uv, footprint).xyz * 2.0 - vec3(1.0);
            map.x *= m.params.w; map.y *= m.params.w;
            s.normal = safe_normalize(t * map.x + b * map.y + s.normal * map.z, s.normal);
            let rotation = m.specular_extra.y; let radial = default_tangent(s.normal);
            s.tangent = radial * cos(rotation) + cross(s.normal, radial) * sin(rotation);
        }
        before = s;
        if m.info.x == 2u {
            let input = custom_input(ray, hit, tri, m, s, smooth_normal, uv, generated, footprint, d1, d2, e1, e2, q1 - q0, q2 - q0);
            s = meshmallow_custom(m.info.z, s, input);
        }
    }
    // Protect geometry and film from malformed numerical output.
    s.position = before.position; s.geometric_normal = before.geometric_normal; s.front_face = before.front_face;
    s.color = select(before.color, clamp(s.color, vec3(0.0), vec3(1.0)), finite3(s.color));
    s.emission = select(before.emission, clamp(s.emission, vec3(0.0), vec3(1e6)), finite3(s.emission));
    s.metallic = select(m.params.x, clamp(s.metallic, 0.0, 1.0), abs(s.metallic) <= FAR);
    s.roughness = select(max(0.025, m.params.y), clamp(s.roughness, 0.025, 1.0), abs(s.roughness) <= FAR);
    s.ior = select(m.params.z, clamp(s.ior, 1.01, 3.0), abs(s.ior) <= FAR);
    s.normal = select(s.geometric_normal, safe_normalize(s.normal, s.geometric_normal), finite3(s.normal));
    if dot(s.normal, s.geometric_normal) < 1e-4 || dot(s.normal, -ray.direction) < 1e-4 { s.normal = s.geometric_normal; }
    sanitize_openpbr(&s, before);
    return s;
}
fn dielectric_f0(ior: f32) -> f32 { let r = (ior - 1.0) / (ior + 1.0); return r * r; }
fn dielectric_fresnel(cosine: f32, eta: f32) -> f32 {
    let c = clamp(abs(cosine), 0.0, 1.0); let sin2_t = (1.0 - c * c) / (eta * eta);
    if sin2_t >= 1.0 { return 1.0; }
    let ct = sqrt(max(0.0, 1.0 - sin2_t));
    let rs = (c - eta * ct) / max(1e-12, c + eta * ct);
    let rp = (eta * c - ct) / max(1e-12, eta * c + ct);
    return 0.5 * (rs * rs + rp * rp);
}
fn ggx_D(n_dot_h: f32, alpha: f32) -> f32 {
    let a2 = alpha * alpha;
    let d = n_dot_h * n_dot_h * (a2 - 1.0) + 1.0;
    return a2 / (PI_F * d * d);
}
fn ggx_G1(n_dot_v: f32, alpha: f32) -> f32 {
    let a2 = alpha * alpha;
    return (2.0 * n_dot_v) / max(1e-12, n_dot_v + sqrt(a2 + (1.0 - a2) * n_dot_v * n_dot_v));
}
fn sample_visible_ggx(wo: vec3<f32>, n: vec3<f32>, alpha: f32, uv: vec2<f32>) -> vec3<f32> {
    let frame = basis(n); let t = frame.tangent; let b = frame.bitangent;
    let v = vec3(dot(wo, t), dot(wo, b), dot(wo, n));
    let vh = safe_normalize(vec3(alpha * v.x, alpha * v.y, v.z), vec3(0.0, 0.0, 1.0));
    let len2 = vh.x * vh.x + vh.y * vh.y;
    var t1 = vec3(1.0, 0.0, 0.0);
    if len2 > 0.0 { t1 = vec3(-vh.y, vh.x, 0.0) * inverseSqrt(len2); }
    let t2 = cross(vh, t1);
    let r = sqrt(uv.x); let phi = 2.0 * PI_F * uv.y;
    let p1 = r * cos(phi); var p2 = r * sin(phi);
    let blend = 0.5 * (1.0 + vh.z);
    p2 = (1.0 - blend) * sqrt(max(0.0, 1.0 - p1 * p1)) + blend * p2;
    let nh = p1 * t1 + p2 * t2 + sqrt(max(0.0, 1.0 - p1 * p1 - p2 * p2)) * vh;
    let h = safe_normalize(vec3(alpha * nh.x, alpha * nh.y, max(0.0, nh.z)), vec3(0.0, 0.0, 1.0));
    return reflect(-wo, t * h.x + b * h.y + n * h.z);
}
fn camera_ray(pixel: vec2<f32>) -> Ray {
    let ndc = vec2(2.0 * pixel.x / f32(u.image.x) - 1.0, 1.0 - 2.0 * pixel.y / f32(u.image.y));
    if u.camera.w > 0.5 {
        let origin = u.cam_origin.xyz + u.cam_right.xyz * (ndc.x * u.camera.y * u.camera.z) + u.cam_up.xyz * (ndc.y * u.camera.z);
        return Ray(origin, normalize(u.cam_forward.xyz));
    }
    let direction = u.cam_forward.xyz + u.cam_right.xyz * (ndc.x * u.camera.y * u.camera.x) + u.cam_up.xyz * (ndc.y * u.camera.x);
    return Ray(u.cam_origin.xyz, normalize(direction));
}
fn light_viewport() -> bool { return (u32(u.cam_up.w + 0.5) & 1u) != 0u; }
fn ghost_scene() -> bool { return (u32(u.cam_up.w + 0.5) & 2u) != 0u; }
fn sculpt_matcap() -> bool { return (u32(u.cam_up.w + 0.5) & 32u) != 0u; }
fn show_mask() -> bool { return (u32(u.cam_up.w + 0.5) & 64u) != 0u; }
// The sculpt mask rides in base_color.w, a byte per corner (bvh.rs
// `pack_mask`): the normal lanes carry the UV map's V.
fn mask_at(hit: Hit) -> f32 {
    // An exact integer below 2^24: adding 0.5 would round the top value up.
    let bits = u32(triangles[hit.triangle].base_color.w);
    let corners = vec3(f32(bits & 255u), f32((bits >> 8u) & 255u), f32((bits >> 16u) & 255u)) / 255.0;
    let w = vec3(1.0 - hit.bary.x - hit.bary.y, hit.bary.x, hit.bary.y);
    return clamp(dot(w, corners), 0.0, 1.0);
}
fn viewport_background(ray: Ray) -> vec3<f32> {
    let t = smoothstep(-0.5, 0.7, ray.direction.y);
    // Deeper toward the horizon, so light models separate from the backdrop.
    if light_viewport() { return mix(vec3(0.44, 0.455, 0.48), vec3(0.8, 0.815, 0.84), t); }
    return mix(vec3(0.029, 0.034, 0.043), vec3(0.018, 0.023, 0.032), t);
}
fn project_to_pixels(point: vec3<f32>) -> vec2<f32> {
    let delta = point - u.cam_origin.xyz;
    let half_height = select(u.camera.x * max(1e-5, dot(delta, u.cam_forward.xyz)), u.camera.z, u.camera.w > 0.5);
    return vec2(dot(delta, u.cam_right.xyz), dot(delta, u.cam_up.xyz))
        * vec2(f32(u.image.x) / u.camera.y, f32(u.image.y)) / (2.0 * half_height);
}
fn projected_edge_distance(position: vec3<f32>, start: vec3<f32>, end: vec3<f32>) -> f32 {
    var a = start; var b = end;
    if u.camera.w < 0.5 {
        let da = dot(a - u.cam_origin.xyz, u.cam_forward.xyz);
        let db = dot(b - u.cam_origin.xyz, u.cam_forward.xyz);
        let near_plane = 1e-4;
        if da < near_plane && db < near_plane { return FAR; }
        if da < near_plane { a = mix(a, b, (near_plane - da) / (db - da)); }
        else if db < near_plane { b = mix(b, a, (near_plane - db) / (da - db)); }
    }
    let pa = project_to_pixels(a); let pb = project_to_pixels(b);
    let point = project_to_pixels(position); let edge = pb - pa;
    let t = clamp(dot(point - pa, edge) / max(1e-12, dot(edge, edge)), 0.0, 1.0);
    return length(point - pa - t * edge);
}
// Pixel distance to a vertex, or FAR when it is behind a perspective camera.
fn projected_point_distance(position: vec3<f32>, vertex: vec3<f32>) -> f32 {
    if u.camera.w < 0.5 && dot(vertex - u.cam_origin.xyz, u.cam_forward.xyz) < 1e-4 { return FAR; }
    return length(project_to_pixels(position) - project_to_pixels(vertex));
}
fn edge_coverage(ray: Ray, hit: Hit, tri: Triangle, thickness: f32) -> f32 {
    let position = ray.origin + hit.distance * ray.direction;
    let mask = u32(tri.params.w + 0.5);
    var distance = FAR;
    if (mask & 1u) != 0u { distance = min(distance, projected_edge_distance(position, tri.v1.xyz, tri.v2.xyz)); }
    if (mask & 2u) != 0u { distance = min(distance, projected_edge_distance(position, tri.v2.xyz, tri.v0.xyz)); }
    if (mask & 4u) != 0u { distance = min(distance, projected_edge_distance(position, tri.v0.xyz, tri.v1.xyz)); }
    return 1.0 - smoothstep(thickness * 0.45, thickness * 1.45, distance);
}
// B-rep edges of parts and creases of meshes, from the mask in generated1.w.
fn feature_coverage(ray: Ray, hit: Hit, tri: Triangle, thickness: f32) -> f32 {
    let mask = u32(tri.generated1.w + 0.5);
    if mask == 0u { return 0.0; }
    let position = ray.origin + hit.distance * ray.direction;
    var distance = FAR;
    if (mask & 1u) != 0u { distance = min(distance, projected_edge_distance(position, tri.v1.xyz, tri.v2.xyz)); }
    if (mask & 2u) != 0u { distance = min(distance, projected_edge_distance(position, tri.v2.xyz, tri.v0.xyz)); }
    if (mask & 4u) != 0u { distance = min(distance, projected_edge_distance(position, tri.v0.xyz, tri.v1.xyz)); }
    // Corners on a line: a round join, so triangles that meet a curved line
    // at one vertex do not leave a gap there.
    if (mask & 8u) != 0u { distance = min(distance, projected_point_distance(position, tri.v0.xyz)); }
    if (mask & 16u) != 0u { distance = min(distance, projected_point_distance(position, tri.v1.xyz)); }
    if (mask & 32u) != 0u { distance = min(distance, projected_point_distance(position, tri.v2.xyz)); }
    // A box-filtered line 1.6 px wide once composite_features applies its
    // 1.6 gain: the linear one pixel ramp keeps the ink per pixel row the
    // same wherever the line crosses the pixel grid, so curves do not bead.
    return clamp(thickness * 0.8 + 0.5 - distance, 0.0, 1.0) * 0.625;
}
// Object-mode CAD feature lines. Kernels average this over their spatial
// samples so lines stay antialiased along silhouettes, then ink once in
// display space at the opacity in cam_right.w (0 = off).
fn feature_ink(ray: Ray, hit: Hit) -> f32 {
    if u.cam_right.w <= 0.0 || hit.triangle == NO_HIT { return 0.0; }
    // While editing components, the edited object shows its wire instead;
    // everything else keeps its CAD lines.
    if u.cam_origin.w >= 0.5 && is_selected(hit) { return 0.0; }
    return feature_coverage(ray, hit, triangles[hit.triangle], 1.0);
}
// Silhouettes: a spatial sample that lands on another object, on the
// backdrop, or across a depth jump of the same object (the torus's inner rim)
// is on an outline. Kernels average this with feature_ink.
fn outline_ink(center: Hit, hit: Hit) -> f32 {
    if u.cam_origin.w >= 0.5 || u.cam_right.w <= 0.0 { return 0.0; }
    if center.triangle == NO_HIT && hit.triangle == NO_HIT { return 0.0; }
    // The selection outline already marks the selected object's boundary;
    // inking it too leaves a dashed dark band beside the outline.
    if is_selected(center) != is_selected(hit) { return 0.0; }
    if center.triangle == NO_HIT || hit.triangle == NO_HIT { return 1.0; }
    if triangles[hit.triangle].params.z != triangles[center.triangle].params.z { return 1.0; }
    // Soft ramp: grazing views of one smooth surface stay unmarked, while real
    // occlusion jumps (the far side of a torus) ink fully.
    return clamp((abs(hit.distance - center.distance) / center.distance - 0.06) * 12.0, 0.0, 1.0);
}
// Lines darken what is under them rather than paint a fixed grey, so they
// keep the surface's hue and never lift a black pixel.
// Outline coverage from the pixel's four corners. Any silhouette crossing
// the pixel separates the centre from at least one corner, so lines stay
// continuous where centre-clustered samples would leave gaps and beads.
fn outline_probe(pixel: vec2<f32>, center: Hit) -> f32 {
    if u.cam_origin.w >= 0.5 || u.cam_right.w <= 0.0 { return 0.0; }
    let corners = array<vec2<f32>, 4>(vec2(-0.5, -0.5), vec2(0.5, -0.5), vec2(-0.5, 0.5), vec2(0.5, 0.5));
    var ink = 0.0;
    for (var i = 0u; i < 4u; i += 1u) {
        ink += outline_ink(center, trace(camera_ray(pixel + corners[i]), FAR, false)) * 0.25;
    }
    return ink;
}
// Feature ink for one spatial sample of a pixel. The selected object's own
// edges are left out at the outline's outer fringe (pixels centred off it),
// where the outline already draws its boundary.
fn sample_ink(ray: Ray, hit: Hit, center: Hit) -> f32 {
    if is_selected(hit) && !is_selected(center) { return 0.0; }
    return feature_ink(ray, hit);
}
fn composite_features(display: vec3<f32>, coverage: f32) -> vec3<f32> {
    let strength = select(0.9, 0.8, light_viewport());
    // Spatial coverage of a 1px line rarely reaches 1 with four samples; the
    // gain keeps lines crisp while their antialiased falloff survives.
    return display * (1.0 - clamp(coverage * 1.6, 0.0, 1.0) * u.cam_right.w * strength);
}
fn composite_edit(color: vec3<f32>, ray: Ray, hit: Hit, pixel: vec2<f32>) -> vec3<f32> {
    if hit.triangle == NO_HIT { return color; }
    let tri = triangles[hit.triangle];
    if u.cam_origin.w < 0.5 { return color; }
    // The mesh being edited carries the wire; other meshes keep a faint
    // cage for context, and only the edited mesh shows vertex markers.
    let editing = is_selected(hit);
    var result = mix(color, vec3(0.10, 0.13, 0.16), edge_coverage(ray, hit, tri, 1.0) * select(0.05, 0.85, editing));
    if u.cam_origin.w > 1.5 && editing {
        let marker_pixel = vec2(pixel.x - f32(u.image.x) * 0.5, f32(u.image.y) * 0.5 - pixel.y);
        let distance = min(length(marker_pixel - project_to_pixels(tri.v0.xyz)), min(length(marker_pixel - project_to_pixels(tri.v1.xyz)), length(marker_pixel - project_to_pixels(tri.v2.xyz))));
        result = mix(result, vec3(0.38, 0.46, 0.52), 1.0 - smoothstep(2.0, 3.0, distance));
    }
    return result;
}
fn is_selected(hit: Hit) -> bool {
    return hit.triangle != NO_HIT && u.settings.z > 0.0
        && abs(triangles[hit.triangle].params.z - u.settings.z) < 0.25;
}
fn selection_silhouette(pixel: vec2<f32>, width: f32) -> f32 {
    // Trace only the selected object so its silhouette and holes continue
    // through occluders without outlining the occluders themselves. Eight
    // directions keep the inward band equally wide along diagonal edges.
    let offsets = array<vec2<f32>, 8>(
        vec2(-1.0, 0.0), vec2(1.0, 0.0), vec2(0.0, -1.0), vec2(0.0, 1.0),
        vec2(-0.70710678, -0.70710678), vec2(0.70710678, -0.70710678),
        vec2(-0.70710678, 0.70710678), vec2(0.70710678, 0.70710678));
    for (var i = 0u; i < 8u; i += 1u) {
        let neighbor = trace_scene(camera_ray(pixel + offsets[i] * width), FAR, true, true);
        if neighbor.triangle == NO_HIT { return 1.0; }
    }
    // The halo: a soft wash just inside the band.
    for (var i = 0u; i < 8u; i += 1u) {
        let neighbor = trace_scene(camera_ray(pixel + offsets[i] * width * HALO_REACH), FAR, true, true);
        if neighbor.triangle == NO_HIT { return SELECTION_HALO; }
    }
    return 0.0;
}
fn selection_coverage(pixel: vec2<f32>, hit: Hit, width: f32) -> f32 {
    // Component editing marks the object with its wire, not an outline.
    if u.settings.z <= 0.0 || hit.triangle == NO_HIT || u.cam_origin.w >= 0.5 { return 0.0; }
    if !is_selected(hit) {
        let selected = trace_scene(camera_ray(pixel), FAR, true, true);
        if selected.triangle == NO_HIT { return 0.0; }
    }
    return selection_silhouette(pixel, width) * 0.92;
}
// Antialias the outline: a band pixel is covered by the share of its spatial
// samples that land on the selected object. Selected-only rays ignore
// occluders, so the outline never depends on what stands in front of it.
fn smooth_selection(coverage: f32, pixel: vec2<f32>) -> f32 {
    if coverage <= 0.0 { return coverage; }
    let offsets = array<vec2<f32>, 4>(vec2(-0.125, -0.375), vec2(0.375, -0.125), vec2(-0.375, 0.125), vec2(0.125, 0.375));
    var share = 0.0;
    for (var i = 0u; i < 4u; i += 1u) {
        if trace_scene(camera_ray(pixel + offsets[i]), FAR, true, true).triangle != NO_HIT { share += 0.25; }
    }
    return coverage * share;
}
// Sculpt matcap: a studio material lit in view space, so a form reads the
// same from every side. A broad wrapped key from the upper left, a low cool
// fill, a rim that separates the silhouette and a soft highlight. Bits 8-9
// pick the material: 0 mid grey clay that keeps small creases visible, 1 red
// wax, 2 metal, 3 slate.
fn matcap_style() -> u32 { return (u32(u.cam_up.w + 0.5) >> 8u) & 3u; }
fn matcap_shading(s: Surface, ray: Ray) -> vec3<f32> {
    let n = vec3(dot(s.normal, u.cam_right.xyz), dot(s.normal, u.cam_up.xyz), dot(s.normal, -ray.direction));
    let key = normalize(vec3(-0.5, 0.7, 0.55));
    let style = matcap_style();
    // Mid grey clay: the brightest highlight stays well short of white, so
    // shallow strokes still read on the lit side.
    var base = select(vec3(0.46, 0.465, 0.48), vec3(0.5, 0.505, 0.52), light_viewport());
    var ambient = 0.2; var wrap_amount = 0.3; var rim_amount = 0.22;
    var rim_color = vec3(1.0); var spec_amount = 0.12; var spec_power = 24.0;
    if style == 1u {
        base = vec3(0.52, 0.15, 0.11); ambient = 0.16; wrap_amount = 0.55; rim_amount = 0.2;
        rim_color = vec3(1.0, 0.72, 0.62); spec_amount = 0.2; spec_power = 36.0;
    } else if style == 2u {
        // Metal: the view reflected into a bright sky over a dark floor,
        // with a sharp horizon that follows every change of curvature.
        let r = 2.0 * n.z * n - vec3(0.0, 0.0, 1.0);
        let sky = mix(vec3(0.36, 0.38, 0.42), vec3(0.92, 0.93, 0.96), smoothstep(0.15, 0.85, r.y));
        let env = mix(vec3(0.035, 0.037, 0.042), sky, smoothstep(-0.06, 0.12, r.y));
        let glint = pow(max(0.0, dot(n, normalize(key + vec3(0.0, 0.0, 1.0)))), 80.0) * 0.7;
        return env * (0.6 + 0.4 * clamp(n.z, 0.0, 1.0)) + vec3(glint);
    } else if style == 3u {
        base = vec3(0.13, 0.15, 0.19); ambient = 0.24; rim_amount = 0.55;
        rim_color = vec3(0.62, 0.76, 1.0); spec_amount = 0.14; spec_power = 30.0;
    }
    let wrap = max(0.0, (dot(n, key) + wrap_amount) / (1.0 + wrap_amount));
    let fill = max(0.0, dot(n, normalize(vec3(0.75, -0.25, 0.45)))) * 0.14;
    let facing = clamp(n.z, 0.0, 1.0);
    let rim = pow(1.0 - facing, 3.0) * rim_amount * smoothstep(-0.4, 0.5, n.y);
    let specular = pow(max(0.0, dot(n, normalize(key + vec3(0.0, 0.0, 1.0)))), spec_power) * spec_amount;
    return base * (ambient + 0.86 * wrap * wrap + fill) + rim * rim_color + vec3(specular);
}
// The sculpt mask as an overlay, never as shading: protected surface turns
// dark and cool with fine diagonal hatching in screen space, and its edge
// sharpens where the mask passes one half, so a soft brush edge does not
// read as a shadow.
fn mask_overlay(color: vec3<f32>, mask: f32, pixel: vec2<f32>) -> vec3<f32> {
    if mask <= 0.002 { return color; }
    let amount = smoothstep(0.2, 0.6, mask) * 0.85 + mask * 0.15;
    let stripe = step(0.5, fract((pixel.x - pixel.y) / 6.0));
    let covered = color * mix(0.3, 0.46, stripe) * vec3(0.9, 0.95, 1.08);
    return mix(color, covered, amount);
}
fn solid_shading(s: Surface, ray: Ray) -> vec3<f32> {
    if sculpt_matcap() { return matcap_shading(s, ray); }
    let key = normalize(-u.cam_forward.xyz * 0.6 - u.cam_right.xyz * 0.45 + u.cam_up.xyz * 0.85);
    let fill = normalize(u.cam_right.xyz * 0.8 + u.cam_up.xyz * 0.2 - u.cam_forward.xyz * 0.25);
    let rim = normalize(u.cam_forward.xyz * 0.8 + u.cam_up.xyz * 0.6);
    // Clay: a sky/ground hemisphere, a soft key and fill, a broad highlight
    // and a faint grazing rim, so curvature reads without color. Each surface
    // keeps its material's lightness and a trace of its hue, so a dark stand
    // and a bright part stay apart.
    let ambient = mix(0.15, 0.30, s.normal.y * 0.5 + 0.5);
    let shade = ambient + 0.62 * max(0.0, dot(s.normal, key)) + 0.16 * max(0.0, dot(s.normal, fill));
    let specular = pow(max(0.0, dot(s.normal, normalize(key - ray.direction))), 40.0) * 0.16;
    let facing = 1.0 - max(0.0, dot(s.normal, -ray.direction));
    let rim_light = pow(max(0.0, dot(s.normal, rim)), 3.0) * 0.05 + pow(facing, 4.0) * 0.06;
    let luminance = max(dot(s.color, vec3(0.2126, 0.7152, 0.0722)), 1e-3);
    let hue = mix(vec3(1.0), clamp(s.color / luminance, vec3(0.0), vec3(2.0)), 0.12);
    let value = mix(0.3, 1.2, pow(min(luminance, 1.0), 0.75));
    let base = select(vec3(0.43, 0.445, 0.465), vec3(0.52, 0.53, 0.55), light_viewport()) * hue * value;
    return base * shade + vec3(specular + rim_light);
}
fn grid_line(coordinate: f32, spacing: f32, width: f32) -> f32 {
    let nearest = abs(coordinate - round(coordinate / spacing) * spacing);
    return 1.0 - smoothstep(width * 0.45, width * 1.35, nearest);
}
fn add_grid(initial_color: vec3<f32>, ray: Ray, hit: Hit, pixel: vec2<f32>) -> vec3<f32> {
    var color = initial_color;
    if u.settings.y < 0.5 || abs(ray.direction.y) < 1e-5 { return color; }
    let distance = -ray.origin.y / ray.direction.y;
    if distance <= 0.0 || distance > 10000.0 { return color; }
    let forward_depth = distance * max(0.01, dot(ray.direction, u.cam_forward.xyz));
    let pixel_world = 2.0 * select(forward_depth * u.camera.x, u.camera.z, u.camera.w > 0.5) / f32(u.image.y);
    let depth_tolerance = max(2e-5 * max(1.0, distance), pixel_world * 0.05 / max(0.1, abs(ray.direction.y)));
    if distance + depth_tolerance >= hit.distance { return color; }
    // The ground grid is a floor: geometry that reaches below it (a plinth
    // whose top sits on the grid) hides the grid instead of wearing it.
    if hit.triangle != NO_HIT && ray.origin.y + hit.distance * ray.direction.y < -1e-4 * max(1.0, distance) { return color; }
    let p = ray.origin + distance * ray.direction;
    let rx = camera_ray(pixel + vec2(1.0, 0.0)); let ry = camera_ray(pixel + vec2(0.0, 1.0));
    if abs(rx.direction.y) < 1e-5 || abs(ry.direction.y) < 1e-5 { return color; }
    let px = rx.origin - rx.direction * (rx.origin.y / rx.direction.y);
    let py = ry.origin - ry.direction * (ry.origin.y / ry.direction.y);
    let wx = max(1e-6, length(vec2(px.x - p.x, py.x - p.x)));
    let wz = max(1e-6, length(vec2(px.z - p.z, py.z - p.z)));
    let footprint = max(wx, wz);
    // Blend adjacent density levels instead of snapping per pixel: a hard
    // decade switch makes perspective bands and flashes during orthographic
    // zoom. Fade the finest lines before their spacing approaches a few pixels.
    let level = log2(max(0.001, footprint * 35.0)) / log2(10.0);
    let spacing = pow(10.0, floor(level));
    let blend = smoothstep(0.0, 1.0, fract(level));
    let minor = max(grid_line(p.x, spacing, wx), grid_line(p.z, spacing, wz));
    let major = max(grid_line(p.x, spacing * 10.0, wx), grid_line(p.z, spacing * 10.0, wz));
    let coarse = max(grid_line(p.x, spacing * 100.0, wx), grid_line(p.z, spacing * 100.0, wz));
    let fade = (1.0 / (1.0 + distance * 0.025)) * smoothstep(0.015, 0.12, abs(ray.direction.y));
    // At blend=1 the major/coarse pair exactly matches the next level's
    // minor/major pair, including their contrast at shared grid intersections.
    let opacity = mix(0.11 * minor + 0.13 * major, 0.11 * major + 0.13 * coarse, blend) * fade;
    let light = light_viewport();
    color = mix(color, select(vec3(0.13, 0.15, 0.18), vec3(0.16, 0.17, 0.19), light), opacity * select(1.0, 3.0, light));
    let x_axis = 1.0 - smoothstep(wz * 0.5, wz * 1.6, abs(p.z));
    let z_axis = 1.0 - smoothstep(wx * 0.5, wx * 1.6, abs(p.x));
    color = mix(color, select(vec3(0.23, 0.055, 0.06), vec3(0.72, 0.05, 0.06), light), x_axis * fade * 0.55);
    return mix(color, select(vec3(0.055, 0.12, 0.29), vec3(0.04, 0.16, 0.72), light), z_axis * fade * 0.55);
}
// Contact shading for Solid: eight fixed directions within SOLID_AO_RADIUS,
// traced once per pixel from the centre hit, so objects sit on what they
// touch and creases read without a light rig.
const SOLID_AO_RADIUS: f32 = 0.5;
fn solid_ao(s: Surface) -> f32 {
    var occlusion = 0.0;
    for (var i = 0u; i < 8u; i += 1u) {
        let phi = fract(f32(i) * 0.61803398875 + 0.125);
        let direction = cosine_sample(vec2((f32(i) + 0.5) / 8.0, phi), s.normal);
        if dot(direction, s.geometric_normal) <= 0.0 { continue; }
        let ray = Ray(offset_origin(s.position, s.geometric_normal, direction), direction);
        let hit = trace(ray, SOLID_AO_RADIUS, false);
        if hit.triangle != NO_HIT { occlusion += 1.0 - smoothstep(0.0, SOLID_AO_RADIUS, hit.distance); }
    }
    return max(0.25, 1.0 - 0.95 * occlusion / 8.0);
}
fn solid_sample(p: vec2<f32>, ray: Ray, hit: Hit, ao: f32) -> vec3<f32> {
    var color = viewport_background(ray);
    if hit.triangle != NO_HIT {
        color = solid_shading(surface_at(ray, hit), ray) * ao;
        if show_mask() { color = mask_overlay(color, mask_at(hit), p); }
    }
    return add_grid(color, ray, hit, p);
}
// Four rotated-grid samples: smooth silhouettes and edges at Solid's low cost.
// Returns the color, and the averaged feature line coverage in w. Samples on
// the centre hit's object share its contact shading.
// Color, line coverage, and the summed color and share of the samples off
// the selected object, which a partial outline pixel blends over (see
// outline_base) so it never shows the selected object's own dark sides.
struct SolidSample { color: vec3<f32>, ink: f32, outside: vec4<f32> }
fn solid_supersampled(pixel: vec2<f32>, center: Hit) -> SolidSample {
    var ao = 1.0;
    if center.triangle != NO_HIT { ao = solid_ao(surface_at(camera_ray(pixel), center)); }
    let offsets = array<vec2<f32>, 4>(vec2(-0.125, -0.375), vec2(0.375, -0.125), vec2(-0.375, 0.125), vec2(0.125, 0.375));
    var result = SolidSample(vec3(0.0), 0.0, vec4(0.0));
    for (var i = 0u; i < 4u; i += 1u) {
        let p = pixel + offsets[i]; let r = camera_ray(p); let h = trace(r, FAR, false);
        let same = center.triangle != NO_HIT && h.triangle != NO_HIT
            && triangles[h.triangle].params.z == triangles[center.triangle].params.z;
        let c = solid_sample(p, r, h, select(1.0, ao, same));
        result.color += c * 0.25;
        result.ink += sample_ink(r, h, center) * 0.25;
        if !is_selected(h) { result.outside += vec4(c, 1.0) * 0.25; }
    }
    result.ink = max(result.ink, outline_probe(pixel, center));
    return result;
}
// Where the selection outline covers only part of a pixel, blend it over the
// samples off the selected object rather than over the whole pixel.
fn outline_base(display: vec3<f32>, band: f32, outside: vec4<f32>, exposure: f32, ink: f32) -> vec3<f32> {
    if band <= 0.0 || outside.w <= 0.0 { return display; }
    return composite_features(view_display(outside.xyz / outside.w, exposure), ink * (1.0 - band));
}
fn display_transform(linear: vec3<f32>, exposure: f32) -> vec3<f32> {
    let x = max(linear, vec3(0.0)) * exp2(clamp(exposure, -20.0, 20.0));
    let mapped = clamp((x * (2.51 * x + vec3(0.03))) / (x * (2.43 * x + vec3(0.59)) + vec3(0.14)), vec3(0.0), vec3(1.0));
    return select(1.055 * pow(mapped, vec3(1.0 / 2.4)) - vec3(0.055), 12.92 * mapped, mapped <= vec3(0.0031308));
}
// The scene's view transform for Material Preview and Rendered, in sync with
// view_transform.rs. Its code rides in bits 2-3 of cam_up.w: 0 the ACES fit
// above (also Solid and Wireframe), 1 Standard, 2 Blender's AgX Base.
fn view_transform_code() -> u32 { return (u32(u.cam_up.w + 0.5) >> 2u) & 3u; }
fn srgb_encode(linear: vec3<f32>) -> vec3<f32> {
    let c = clamp(linear, vec3(0.0), vec3(1.0));
    return select(1.055 * pow(c, vec3(1.0 / 2.4)) - vec3(0.055), 12.92 * c, c <= vec3(0.0031308));
}
// AgX power sigmoid on the log encoding, through (0, 0), its pivot at 0.18
// and (1, 1); the result is a 2.4-power encoding.
fn agx_sigmoid(x: vec3<f32>) -> vec3<f32> {
    let d = 2.4 * (x - vec3(10.0 / 16.5));
    let scale = select(vec3(0.7151982862790444), vec3(0.5656756066543747), d < vec3(0.0));
    return vec3(0.4894370895738783) + d / pow(vec3(1.0) + pow(abs(d) / scale, vec3(1.5)), vec3(1.0 / 1.5));
}
fn agx_hue(c: vec3<f32>) -> f32 {
    let top = max(c.r, max(c.g, c.b));
    let delta = top - min(c.r, min(c.g, c.b));
    if delta <= 0.0 { return 0.0; }
    var h: f32;
    if top == c.r { h = (c.g - c.b) / delta; if h < 0.0 { h += 6.0; } }
    else if top == c.g { h = (c.b - c.r) / delta + 2.0; }
    else { h = (c.r - c.g) / delta + 4.0; }
    return h / 6.0;
}
fn agx_with_hue(c: vec3<f32>, h: f32) -> vec3<f32> {
    let v = max(c.r, max(c.g, c.b));
    if v <= 0.0 { return vec3(0.0); }
    let s = (v - min(c.r, min(c.g, c.b))) / v;
    let k = (vec3(5.0, 3.0, 1.0) + vec3(h * 6.0)) % vec3(6.0);
    return vec3(v) - v * s * clamp(min(k, vec3(4.0) - k), vec3(0.0), vec3(1.0));
}
fn agx_display(x: vec3<f32>) -> vec3<f32> {
    // Rec.709 to Rec.2020 and the AgX inset; then the outset and Rec.2020 to
    // Rec.709. Columns, as WGSL matrices are column-major.
    let inset = mat3x3<f32>(
        vec3(0.5448148158838267, 0.14041675882690663, 0.0888105397580592),
        vec3(0.3737864660846888, 0.7541371002874192, 0.17887152236561357),
        vec3(0.08139819451206926, 0.10544469543469456, 0.7323175926176142));
    let outset = mat3x3<f32>(
        vec3(1.9648865734731156, -0.29931300596717303, -0.16435319848747504),
        vec3(-0.8559858717811577, 1.3263977763316406, -0.2381837525316096),
        vec3(-0.1089011098165509, -0.02708278263418931, 1.402536986462909));
    let c = inset * x;
    let before = agx_hue(c);
    // log2(0.18) - 10 to log2(0.18) + 6.5 stops.
    let encoded = clamp((log2(max(c, vec3(1e-10))) + vec3(12.473931188332411)) / 16.5, vec3(0.0), vec3(1.0));
    let formed = pow(max(agx_sigmoid(encoded), vec3(0.0)), vec3(2.4));
    // Keep 40 percent of the per-channel hue shift, as Blender's AgX does.
    let shift = fract(agx_hue(formed) - before + 0.5) - 0.5;
    return srgb_encode(outset * agx_with_hue(formed, fract(before + shift * 0.4)));
}
fn view_display(linear: vec3<f32>, exposure: f32) -> vec3<f32> {
    let code = view_transform_code();
    if code == 0u { return display_transform(linear, exposure); }
    let x = min(max(linear, vec3(0.0)) * exp2(clamp(exposure, -20.0, 20.0)), vec3(65504.0));
    if code == 1u { return srgb_encode(x); }
    return agx_display(x);
}
// Composited after the tone curve so exposure neither dims nor blows out the
// overlay, and so the outline never enters the film the exports read.
// The outline is the UI accent, packed as display-space 0xRRGGBB in
// cam_forward.w; zero keeps the built-in blue.
fn selection_display() -> vec3<f32> {
    let packed = u32(u.cam_forward.w + 0.5);
    if packed == 0u { return display_transform(SELECTION_COLOR, 0.0); }
    return vec3(f32((packed >> 16u) & 255u), f32((packed >> 8u) & 255u), f32(packed & 255u)) / 255.0;
}
fn composite_selection(display: vec3<f32>, coverage: f32) -> vec3<f32> {
    return mix(display, selection_display(), coverage);
}
fn wireframe_shading(ray: Ray, pixel: vec2<f32>, primary: Hit) -> vec3<f32> {
    var color = viewport_background(ray) * 1.10;
    color = add_grid(color, ray, Hit(FAR, vec2(0.0), NO_HIT), pixel);
    var march = ray; var hit = primary;
    for (var layer = 0u; layer < 4u; layer += 1u) {
        if layer > 0u { hit = trace(march, FAR, false); }
        if hit.triangle == NO_HIT { break; }
        let tri = triangles[hit.triangle];
        let edge = edge_coverage(march, hit, tri, 1.0);
        if edge > 0.0 {
            let selected = is_selected(hit);
            let line = select(vec3(0.82, 0.86, 0.92), vec3(0.055, 0.40, 0.95), selected);
            var alpha = select(edge * 0.35, edge, layer == 0u);
            if selected { alpha = select(edge * 0.45, edge * 0.92, layer == 0u); }
            color = mix(color, line, clamp(alpha, 0.0, 1.0));
        }
        let position = march.origin + march.direction * hit.distance;
        let step = max(1e-4, hit.distance * 1e-4);
        march.origin = position + ray.direction * step;
    }
    return color;
}
// Film pixel of the current Rendered sample, for its denoising guides.
var<private> mm_guide_pixel: u32;
// Accumulate one sample of the denoising guides at mm_guide_pixel.
fn record_guides(albedo: vec3<f32>, normal: vec3<f32>) {
    var a = vec4(albedo, 1.0); var n = vec4(normal, 1.0);
    if u.image.z != 0u {
        a += denoise_guides[mm_guide_pixel].albedo;
        n += vec4(denoise_guides[mm_guide_pixel].normal.xyz, 1.0);
    }
    denoise_guides[mm_guide_pixel].albedo = a;
    denoise_guides[mm_guide_pixel].normal = n;
}
// path_trace calls this with the camera ray's first evaluated surface.
fn record_primary_guides(s: Surface) { record_guides(denoise_albedo(s), s.normal); }
@compute @workgroup_size(8, 8)
fn render_main(@builtin(global_invocation_id) global_id: vec3<u32>) {
    let gid = global_id.xy;
    if gid.x >= u.image.x || gid.y >= u.image.y { return; }
    if any(gid < u.region.xy) || any(gid >= u.region.zw) { return; }
    let index = gid.y * u.image.x + gid.x;
    var rng = hash_u32(index ^ hash_u32(u.image.z + 0x9e3779b9u));
    let progressive = u.image.w == 3u;
    // A refresh redraws the overlay over a film that already reached its sample
    // target. Selecting an object therefore costs neither a sample nor the film.
    let refresh = u.settings.w > 0.5;
    var jitter = vec2(0.5);
    if progressive && !refresh { jitter = random_pair(&rng); }
    let pixel = vec2<f32>(gid) + jitter;
    let ray = camera_ray(pixel); let primary = trace(ray, FAR, false);
    var color: vec3<f32>;
    var ink = 0.0;
    var outside = vec4(0.0);
    if refresh {
        let total = accumulation[index];
        color = total.xyz / max(1.0, total.w);
    } else if progressive {
        // Use the beauty ray's jitter, hit and weight for antialiased OIDN
        // guides. path_trace records a surface hit's guides from the surface
        // it evaluates anyway (record_primary_guides).
        mm_guide_pixel = index;
        if primary.triangle == NO_HIT { record_guides(vec3(1.0), vec3(0.0)); } // environment has no surface normal
        var total = vec4(path_trace(ray, primary, &rng), 1.0);
        if u.image.z != 0u { total += accumulation[index]; }
        accumulation[index] = total;
        color = total.xyz / max(1.0, total.w);
    } else {
        if u.image.w == 0u { color = wireframe_shading(ray, pixel, primary); }
        else if u.image.w == 1u { let solid = solid_supersampled(pixel, primary); color = solid.color; ink = solid.ink; outside = solid.outside; }
        else if primary.triangle != NO_HIT { color = solid_shading(surface_at(ray, primary), ray); }
        else { color = viewport_background(ray); }
        accumulation[index] = vec4(color, 1.0);
    }
    // Use a stable pixel-center ray so the overlay does not shimmer with path
    // tracing jitter. The same silhouette band is visible in every mode.
    let overlay_pixel = vec2<f32>(gid) + vec2(0.5);
    var overlay_hit = primary;
    if progressive && (u.settings.z > 0.0 || u.cam_origin.w > 0.0) {
        overlay_hit = trace(camera_ray(overlay_pixel), FAR, false);
    }
    // Line work yields to the whole band; the outline itself is antialiased.
    let band = selection_coverage(overlay_pixel, overlay_hit, select(SELECTION_WIDTH, SELECTION_WIDTH * 0.5, progressive));
    var coverage = band;
    if u.image.w == 1u { coverage = smooth_selection(band, overlay_pixel); }
    // Denoising replaces every displayed pixel, so the overlay travels to it in
    // the guide weight both guides share.
    if progressive { denoise_guides[index].normal.w = coverage; }
    let exposure = select(0.0, u.settings.x, progressive);
    let display = composite_edit(composite_features(view_display(color, exposure), ink * (1.0 - band)), camera_ray(overlay_pixel), overlay_hit, overlay_pixel);
    let base = outline_base(display, band, outside, exposure, ink);
    textureStore(output, vec2<i32>(gid), vec4(composite_selection(base, coverage), 1.0));
}

// Explicit filtering supports HDR textures on adapters without FLOAT32_FILTERABLE.
// Equirectangular maps repeat horizontally and clamp vertically at their poles.
fn env_texel_coord(pixel: vec2<i32>, size: vec2<u32>) -> vec2<i32> {
    let width = i32(size.x);
    return vec2(((pixel.x % width) + width) % width, clamp(pixel.y, 0, i32(size.y) - 1));
}
fn sample_env_level(tex: texture_2d<f32>, uv: vec2<f32>, level: i32) -> vec4<f32> {
    let size = textureDimensions(tex, level);
    let p = uv * vec2<f32>(size) - vec2(0.5);
    let base = vec2<i32>(floor(p)); let weight = fract(p);
    let a = textureLoad(tex, env_texel_coord(base, size), level);
    let b = textureLoad(tex, env_texel_coord(base + vec2(1, 0), size), level);
    let c = textureLoad(tex, env_texel_coord(base + vec2(0, 1), size), level);
    let d = textureLoad(tex, env_texel_coord(base + vec2(1, 1), size), level);
    return mix(mix(a, b, weight.x), mix(c, d, weight.x), weight.y);
}
fn sample_env(tex: texture_2d<f32>, uv: vec2<f32>, lod: f32) -> vec4<f32> {
    let last = i32(textureNumLevels(tex)) - 1;
    let level = clamp(lod, 0.0, f32(last)); let lower = i32(floor(level));
    return mix(sample_env_level(tex, uv, lower), sample_env_level(tex, uv, min(lower + 1, last)), fract(level));
}
fn sample_env_array(tex: texture_2d_array<f32>, uv: vec2<f32>, layer: i32) -> vec4<f32> {
    let size = textureDimensions(tex, 0);
    let p = uv * vec2<f32>(size) - vec2(0.5);
    let base = vec2<i32>(floor(p)); let weight = fract(p);
    let a = textureLoad(tex, env_texel_coord(base, size), layer, 0);
    let b = textureLoad(tex, env_texel_coord(base + vec2(1, 0), size), layer, 0);
    let c = textureLoad(tex, env_texel_coord(base + vec2(0, 1), size), layer, 0);
    let d = textureLoad(tex, env_texel_coord(base + vec2(1, 1), size), layer, 0);
    return mix(mix(a, b, weight.x), mix(c, d, weight.x), weight.y);
}
fn sample_lut(tex: texture_2d<f32>, uv: vec2<f32>) -> vec4<f32> {
    let size = textureDimensions(tex, 0);
    let p = uv * vec2<f32>(size) - vec2(0.5);
    let base = vec2<i32>(floor(p)); let weight = fract(p); let last = vec2<i32>(size) - vec2(1);
    let a = textureLoad(tex, clamp(base, vec2(0), last), 0);
    let b = textureLoad(tex, clamp(base + vec2(1, 0), vec2(0), last), 0);
    let c = textureLoad(tex, clamp(base + vec2(0, 1), vec2(0), last), 0);
    let d = textureLoad(tex, clamp(base + vec2(1, 1), vec2(0), last), 0);
    return mix(mix(a, b, weight.x), mix(c, d, weight.x), weight.y);
}
