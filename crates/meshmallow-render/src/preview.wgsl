// Concatenate after shader.wgsl. Deterministic PBR and glass material preview.
@group(1) @binding(0) var environment_texture: texture_2d<f32>;
@group(1) @binding(1) var diffuse_texture: texture_2d<f32>;
@group(1) @binding(2) var specular_texture: texture_2d_array<f32>;
@group(1) @binding(3) var brdf_texture: texture_2d<f32>;

fn preview_direction(direction: vec3<f32>) -> vec3<f32> {
    let c = u.preview_lighting.x; let s = u.preview_lighting.y;
    return vec3(c * direction.x - s * direction.z, direction.y, s * direction.x + c * direction.z);
}
fn preview_uv(direction: vec3<f32>) -> vec2<f32> {
    return direction_uv(direction);
}
fn preview_world(direction: vec3<f32>, blur: f32) -> vec3<f32> {
    if u.preview_lighting.w > 0.5 { return max(u.world.xyz, vec3(0.0)) * max(u.world.w, 0.0); }
    let lod = blur * f32(textureNumLevels(environment_texture) - 1u);
    return sample_env(environment_texture, preview_uv(preview_direction(direction)), lod).xyz * u.preview_lighting.z;
}
fn preview_contact_ao(s: Surface) -> f32 {
    if u.preview_display.z < 0.5 { return 1.0; }
    let sample_count = 8u; var occlusion = 0.0; let radius = u.preview_display.w;
    for (var i = 0u; i < sample_count; i += 1u) {
        let phi = fract(f32(i) * 0.61803398875 + 0.125);
        let direction = cosine_sample(vec2((f32(i) + 0.5) / f32(sample_count), phi), s.normal);
        if dot(direction, s.geometric_normal) <= 0.0 { continue; }
        let ray = Ray(offset_origin(s.position, s.geometric_normal, direction), direction);
        let hit = trace(ray, radius, false);
        if hit.triangle != NO_HIT { occlusion += 1.0 - smoothstep(0.0, radius, hit.distance); }
    }
    return max(0.15, 1.0 - occlusion / f32(sample_count));
}
fn preview_reflection(direction: vec3<f32>, roughness: f32) -> vec3<f32> {
    if u.preview_lighting.w > 0.5 { return max(u.world.xyz, vec3(0.0)) * max(u.world.w, 0.0); }
    let last = i32(textureNumLayers(specular_texture)) - 1;
    let layer = clamp(roughness, 0.0, 1.0) * f32(last); let lo = i32(floor(layer)); let hi = min(lo + 1, last);
    let uv = preview_uv(preview_direction(direction));
    return mix(sample_env_array(specular_texture, uv, lo).xyz,
               sample_env_array(specular_texture, uv, hi).xyz, fract(layer)) * u.preview_lighting.z;
}
// Scene lights (flag 16 of cam_up.w): direct light from the path tracer's
// analytic lights through the full OpenPBR closure, with one shadow ray per
// light for each antialiasing sample. The four samples of a pixel take the
// four strata of an area or sphere light, rotated per pixel, so penumbrae
// soften without noise building up. Emissive meshes and the world are not
// sampled; the image-based lighting stands in for them.
var<private> preview_light_u: vec2<f32>;
fn preview_scene_lights_enabled() -> bool { return (u32(u.cam_up.w + 0.5) & 16u) != 0u; }
fn preview_scene_lights(s: Surface, ray: Ray) -> vec3<f32> {
    let count = min(lt_u32(LT_ANALYTIC), 32u);
    if count == 0u { return vec3(0.0); }
    let c = make_closure(s, -ray.direction, 0.0);
    var total = vec3(0.0);
    for (var i = 0u; i < count; i += 1u) {
        let ls = sample_analytic(analytic_light(i), s.position, preview_light_u);
        if !(ls.pdf > 0.0) || max_component(ls.radiance) <= 0.0 { continue; }
        let e = closure_eval(c, ls.direction);
        if max_component(e.f) <= 0.0 { continue; }
        let origin = offset_origin(s.position, s.geometric_normal, ls.direction);
        var limit = ls.distance;
        if limit < FAR { limit = max(0.0, length(s.position + ls.direction * ls.distance - origin) * (1.0 - 1e-5)); }
        let visible = shadow_transmittance(origin, ls.direction, limit);
        total += e.f * abs(dot(c.n, ls.direction)) * ls.radiance * (visible / ls.pdf);
    }
    return total;
}
// Split-sum directional albedo of a GGX lobe with Schlick Fresnel from f0.
fn preview_albedo(f0: vec3<f32>, nv: f32, roughness: f32) -> vec3<f32> {
    let ab = sample_lut(brdf_texture, vec2(nv, roughness)).xy;
    return f0 * ab.x + vec3(ab.y);
}
// Realtime OpenPBR: the Rendered lobes collapsed to image-based split sums.
// Fuzz and coat scale what lies below them by their albedo, as the path
// tracer's layering does; anisotropy bends the reflection vector (Filament);
// thin film replaces F0 with the Belcour-Barla film reflectance at the view
// angle; subsurface shades as diffuse in its own colour.
fn preview_pbr(s: Surface, ray: Ray, ao: f32) -> vec3<f32> {
    let v = -ray.direction;
    let nv = max(0.0001, dot(s.normal, v));
    var irradiance: vec3<f32>;
    if u.preview_lighting.w > 0.5 {
        irradiance = max(u.world.xyz, vec3(0.0)) * max(u.world.w, 0.0);
    } else {
        irradiance = sample_env_level(diffuse_texture, preview_uv(preview_direction(s.normal)), 0).xyz * u.preview_lighting.z;
    }
    // Fuzz on top.
    var top = vec3(0.0); var below = vec3(1.0);
    if s.fuzz_weight > 0.0 {
        let e = min(single_table(nv, clamp(s.fuzz_roughness, FUZZ_ROUGHNESS_MIN, 1.0)).z, 1.0);
        top += s.fuzz_weight * e * s.fuzz_color * irradiance;
        below *= 1.0 - s.fuzz_weight * e;
    }
    // Coat: its reflection, the light it keeps from the base, its tint along
    // the refracted path, and the base roughening OpenPBR prescribes.
    var roughness = s.roughness;
    let base_color = clamp(s.color * s.base_weight, vec3(0.0), vec3(1.0));
    let metal_f0 = base_color;
    var diffuse_color = mix(base_color, s.subsurface_color, s.subsurface_weight);
    if s.coat_weight > 0.0 {
        let coat_e = preview_albedo(vec3(dielectric_f0(s.coat_ior)), nv, s.coat_roughness);
        top += below * s.coat_weight * coat_e * preview_reflection(reflect(ray.direction, s.normal), s.coat_roughness);
        let sin2 = (1.0 - nv * nv) / (s.coat_ior * s.coat_ior);
        let path = 1.0 / sqrt(max(1.0 - sin2, 1e-3));
        let tint = pow(max(s.coat_color, vec3(1e-4)), vec3(path));
        let k = 1.0 - (1.0 - dielectric_fresnel_average(s.coat_ior)) / (s.coat_ior * s.coat_ior);
        let base_albedo = mix(diffuse_color, metal_f0, s.metallic);
        let darkening = mix(vec3(1.0), (1.0 - k) / (vec3(1.0) - k * base_albedo), s.coat_darkening);
        below *= mix(vec3(1.0), (vec3(1.0) - coat_e) * tint * darkening, s.coat_weight);
        let coated = min(1.0, pow(pow(roughness, 4.0) + 2.0 * pow(s.coat_roughness, 4.0), 0.25));
        roughness = mix(roughness, coated, s.coat_weight);
    }
    // Base specular: dielectric F0 scaled by specular weight and colour, or
    // the metal colour with the F82 tint on the grazing term.
    var reflected = reflect(ray.direction, s.normal);
    let anisotropy = s.specular_roughness_anisotropy;
    if anisotropy > 0.0 {
        let t = safe_normalize(s.tangent - s.normal * dot(s.tangent, s.normal), basis(s.normal).tangent);
        let b = cross(s.normal, t);
        let bent = normalize(mix(s.normal, cross(cross(b, v), b), anisotropy * clamp(5.0 * roughness, 0.0, 1.0)));
        reflected = reflect(ray.direction, bent);
    }
    let reflection = preview_reflection(reflected, roughness);
    var f0 = mix(vec3(dielectric_f0(s.ior) * s.specular_weight) * s.specular_color, metal_f0, s.metallic);
    if s.thin_film_weight > 0.0 {
        let film = thin_film_fresnel(nv, s.thin_film_ior, s.thin_film_thickness * 1000.0, f0);
        f0 = mix(f0, film, s.thin_film_weight);
    }
    let ab = sample_lut(brdf_texture, vec2(nv, roughness)).xy;
    let edge = mix(vec3(1.0), s.specular_color, s.metallic) * mix(1.0, s.specular_weight, s.metallic);
    // Multiple scattering compensation (Fdez-Aguera 2019, as in Filament).
    let compensation = vec3(1.0) + f0 * (1.0 / max(ab.x + ab.y, 1e-3) - 1.0);
    let specular = reflection * (f0 * ab.x + edge * ab.y) * compensation;
    let x = 1.0 - nv; let x2 = x * x;
    let F = f0 + (max(vec3(1.0 - roughness), f0) - f0) * (x2 * x2 * x);
    let diffuse = (vec3(1.0) - F) * (1.0 - s.metallic) * diffuse_color * irradiance;
    var lights = vec3(0.0);
    if preview_scene_lights_enabled() { lights = preview_scene_lights(s, ray); }
    return max((top + below * (diffuse + specular)) * ao + lights + s.emission, vec3(0.0));
}
fn preview_surface(initial_ray: Ray, initial_hit: Hit, ao: f32) -> vec3<f32> {
    var ray = initial_ray; var hit = initial_hit;
    var color = vec3(0.0); var throughput = vec3(1.0); var blur = u.preview_display.y;
    var inside = false;
    for (var depth = 0u; depth < 8u; depth += 1u) {
        if hit.triangle == NO_HIT {
            let background = mix(viewport_background(ray), preview_world(ray.direction, blur), u.preview_display.x);
            return color + throughput * background;
        }
        mm_ray_depth = depth;
        let s = uv_checker(evaluate_surface(ray, hit), hit);
        let surface_ao = select(1.0, ao, depth == 0u);
        if !s.glass { return color + throughput * preview_pbr(s, ray, surface_ao); }
        // Transmission tint: Beer-Lambert over the distance travelled inside
        // when the material has a depth, otherwise a tint at each crossing.
        if inside && s.transmission_depth > 0.0 {
            throughput *= pow(max(s.transmission_color, vec3(1e-4)), vec3(hit.distance / s.transmission_depth));
        }
        let tint = select(s.transmission_color, vec3(1.0), s.transmission_depth > 0.0);
        // The non-transmissive remainder of a mostly transmissive material.
        let opaque = 1.0 - s.transmission_weight;
        if s.front_face && opaque > 0.0 {
            color += throughput * opaque * preview_pbr(s, ray, surface_ao);
            throughput *= s.transmission_weight;
        }
        let eta = select(1.0 / s.ior, s.ior, s.front_face || s.thin_walled);
        var F = dielectric_fresnel(dot(s.normal, -ray.direction), eta);
        var transmitted = refract(ray.direction, s.normal, 1.0 / eta);
        if s.thin_walled {
            // A thin slab: both faces reflect, the ray passes straight on.
            F = 2.0 * F / (1.0 + F);
            transmitted = ray.direction;
        }
        color += throughput * s.emission;
        if dot(transmitted, transmitted) < 1e-8 {
            let reflected = reflect(ray.direction, s.normal);
            ray = Ray(offset_origin(s.position, s.geometric_normal, reflected), reflected);
        } else {
            color += throughput * F * s.specular_color * preview_reflection(reflect(ray.direction, s.normal), s.roughness);
            throughput *= (1.0 - F) * tint;
            ray = Ray(offset_origin(s.position, s.geometric_normal, transmitted), transmitted);
            if !s.thin_walled { inside = s.front_face; }
        }
        blur = max(blur, s.roughness);
        hit = trace(ray, FAR, false);
    }
    return color + throughput * preview_reflection(ray.direction, blur);
}

@compute @workgroup_size(8, 8)
fn preview_main(@builtin(global_invocation_id) global_id: vec3<u32>) {
    let gid = global_id.xy;
    if gid.x >= u.image.x || gid.y >= u.image.y { return; }
    let pixel = vec2<f32>(gid) + vec2(0.5);
    let center_ray = camera_ray(pixel);
    let center_hit = trace(center_ray, FAR, false);
    var ao = 1.0;
    if center_hit.triangle != NO_HIT { ao = preview_contact_ao(surface_at(center_ray, center_hit)); }
    let offsets = array<vec2<f32>, 4>(vec2(-0.25, -0.25), vec2(0.25, -0.25), vec2(-0.25, 0.25), vec2(0.25, 0.25));
    // Interleaved gradient noise rotates the light strata from pixel to pixel.
    let rotation = fract(52.9829189 * fract(dot(pixel, vec2(0.06711056, 0.00583715))));
    var color = vec3(0.0); var ink = 0.0; var outside = vec4(0.0);
    for (var i = 0u; i < 4u; i += 1u) {
        preview_light_u = fract(offsets[i] + vec2(0.5) + vec2(rotation, fract(rotation * 7.0 + 0.37)));
        let p = pixel + offsets[i]; let ray = camera_ray(p); let hit = trace(ray, FAR, false);
        ink += sample_ink(ray, hit, center_hit) * 0.25;
        var sample_color: vec3<f32>;
        if hit.triangle == NO_HIT {
            sample_color = viewport_background(ray);
            if u.preview_display.x > 0.0 {
                sample_color = mix(sample_color, preview_world(ray.direction, u.preview_display.y), u.preview_display.x);
            }
        } else {
            let same_object = center_hit.triangle != NO_HIT && triangles[hit.triangle].params.z == triangles[center_hit.triangle].params.z;
            if ghost_scene() {
                // Drawing: matte clay, so reflections never compete with the sketch.
                sample_color = solid_shading(surface_at(ray, hit), ray) * select(1.0, ao, same_object);
            } else {
                sample_color = preview_surface(ray, hit, select(1.0, ao, same_object));
            }
        }
        let shaded = add_grid(sample_color, ray, hit, p);
        color += shaded * 0.25;
        if !is_selected(hit) { outside += vec4(shaded, 1.0) * 0.25; }
    }
    ink = max(ink, outline_probe(pixel, center_hit));
    accumulation[gid.y * u.image.x + gid.x] = vec4(color, 1.0);
    // The outline replaces the line work under it rather than mixing with it.
    let band = selection_coverage(pixel, center_hit, SELECTION_WIDTH);
    let coverage = smooth_selection(band, pixel);
    let display = composite_edit(composite_features(view_display(color, u.settings.x), ink * (1.0 - band)), center_ray, center_hit, pixel);
    let base = outline_base(display, band, outside, u.settings.x, ink);
    textureStore(output, vec2<i32>(gid), vec4(composite_selection(base, coverage), 1.0));
}
