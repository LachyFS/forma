// Deterministic PBR and glass look development. All object lighting comes from the
// cached environment; scene emitters remain visible but do not illuminate peers.
// Diffuse E/pi, GGX-prefiltered reflection and the Smith GGX split-sum LUT remain
// scene-linear until the shared display transform at the end of the pixel.
// The independent switch lets native regression/benchmark tests retain the
// previous selection path while using identical accelerated primary/AO rays.
#ifndef SUPERSOLID_PREVIEW_SELECTION_ACCELERATED
#define SUPERSOLID_PREVIEW_SELECTION_ACCELERATED SUPERSOLID_PREVIEW_ACCELERATED
#endif
#if SUPERSOLID_PREVIEW_ACCELERATED
#define PREVIEW_ACCEL_PARAM , raytracing::primitive_acceleration_structure acceleration
#define PREVIEW_ACCEL_ARG , acceleration
#else
#define PREVIEW_ACCEL_PARAM
#define PREVIEW_ACCEL_ARG
#endif

Hit preview_trace(Ray r, float limit, device const Triangle *triangles,
                  device const BvhNode *nodes, constant Uniforms &u PREVIEW_ACCEL_PARAM) {
#if SUPERSOLID_PREVIEW_ACCELERATED
    Hit hit = { limit, float2(0), NO_HIT };
    if (u.scene.x == 0u) return hit;
    raytracing::ray ray;
    ray.origin = r.origin;
    ray.direction = r.direction;
    ray.min_distance = 1.0000001e-7f;
    ray.max_distance = limit;
    raytracing::intersector<raytracing::triangle_data> intersector;
    intersector.assume_geometry_type(raytracing::geometry_type::triangle);
    intersector.force_opacity(raytracing::forced_opacity::opaque);
    intersector.set_triangle_cull_mode(raytracing::triangle_cull_mode::none);
    intersector.accept_any_intersection(false);
    auto intersection = intersector.intersect(ray, acceleration);
    if (intersection.type != raytracing::intersection_type::none && intersection.distance < limit) {
        hit.distance = intersection.distance;
        hit.bary = intersection.triangle_barycentric_coord;
        hit.triangle = intersection.primitive_id;
    }
    return hit;
#else
    return trace(r, limit, triangles, nodes, u);
#endif
}

#if SUPERSOLID_PREVIEW_SELECTION_ACCELERATED
bool preview_selected_hit(Ray r, raytracing::primitive_acceleration_structure selected) {
    raytracing::ray ray;
    ray.origin = r.origin;
    ray.direction = r.direction;
    ray.min_distance = 1.0000001e-7f;
    ray.max_distance = INFINITY;
    raytracing::intersector<raytracing::triangle_data> intersector;
    intersector.assume_geometry_type(raytracing::geometry_type::triangle);
    intersector.force_opacity(raytracing::forced_opacity::opaque);
    intersector.set_triangle_cull_mode(raytracing::triangle_cull_mode::none);
    intersector.accept_any_intersection(true);
    return intersector.intersect(ray, selected).type != raytracing::intersection_type::none;
}
float preview_selection_coverage(float2 pixel, Hit hit, device const Triangle *triangles,
                                 constant Uniforms &u,
                                 raytracing::primitive_acceleration_structure selected) {
    if (u.settings.z <= 0.0f || hit.triangle == NO_HIT || u.cam_origin.w >= 0.5f) return 0.0f;
    if (!is_selected(hit, triangles, u) && !preview_selected_hit(camera_ray(pixel, u), selected)) return 0.0f;
    // The selected-only structure preserves holes and silhouettes through
    // occluders, without bringing a software BVH stack into this kernel.
    const float2 offsets[8] = {
        float2(-1, 0), float2(1, 0), float2(0, -1), float2(0, 1),
        float2(-0.70710678f, -0.70710678f), float2(0.70710678f, -0.70710678f),
        float2(-0.70710678f, 0.70710678f), float2(0.70710678f, 0.70710678f),
    };
    for (uint i = 0u; i < 8u; ++i) {
        if (!preview_selected_hit(camera_ray(pixel + offsets[i] * SELECTION_WIDTH, u), selected)) return 0.92f;
    }
    // The halo: a soft wash just inside the band.
    for (uint i = 0u; i < 8u; ++i) {
        if (!preview_selected_hit(camera_ray(pixel + offsets[i] * SELECTION_WIDTH * HALO_REACH, u), selected)) {
            return SELECTION_HALO * 0.92f;
        }
    }
    return 0.0f;
}
float preview_smooth_selection(float coverage, float2 pixel, constant Uniforms &u,
                               raytracing::primitive_acceleration_structure selected) {
    if (coverage <= 0.0f) return coverage;
    float share = 0.0f;
    for (uint i = 0u; i < 4u; ++i) {
        if (preview_selected_hit(camera_ray(pixel + SOLID_OFFSETS[i], u), selected)) share += 0.25f;
    }
    return coverage * share;
}
#endif

// Solid's contact shading through the preview acceleration structure; the
// same directions and falloff as solid_ao.
float preview_solid_ao(Surface s, device const Triangle *triangles,
                       device const BvhNode *nodes, constant Uniforms &u PREVIEW_ACCEL_PARAM) {
    float occlusion = 0.0f;
    for (uint i = 0u; i < 8u; ++i) {
        float phi = fract(float(i) * 0.61803398875f + 0.125f);
        float3 direction = cosine_sample(float2((float(i) + 0.5f) / 8.0f, phi), s.normal);
        if (dot(direction, s.geometric_normal) <= 0.0f) continue;
        Ray ray = { offset_origin(s.position, s.geometric_normal, direction), direction };
        Hit hit = preview_trace(ray, SOLID_AO_RADIUS, triangles, nodes, u PREVIEW_ACCEL_ARG);
        if (hit.triangle != NO_HIT) occlusion += 1.0f - smoothstep(0.0f, SOLID_AO_RADIUS, hit.distance);
    }
    return solid_occlusion(occlusion);
}
// outline_probe through the preview acceleration structure.
float preview_outline_probe(float2 pixel, Hit center, device const Triangle *triangles,
                            device const BvhNode *nodes, constant Uniforms &u PREVIEW_ACCEL_PARAM) {
    if (u.cam_origin.w >= 0.5f || u.cam_right.w <= 0.0f) return 0.0f;
    float ink = 0.0f;
    for (uint i = 0u; i < 4u; ++i) {
        Hit corner = preview_trace(camera_ray(pixel + PIXEL_CORNERS[i], u), INFINITY, triangles, nodes, u PREVIEW_ACCEL_ARG);
        ink += outline_ink(center, corner, triangles, u) * 0.25f;
    }
    return ink;
}
// Solid has no material evaluation or path-tracing state. Keep it in a small
// kernel so primary visibility and selection can share preview acceleration.
kernel void solid_main(device const Triangle *triangles [[buffer(0)]],
                       device const BvhNode *nodes [[buffer(1)]],
                       constant Uniforms &u [[buffer(2)]],
                       device float4 *accumulation [[buffer(3)]],
#if SUPERSOLID_PREVIEW_ACCELERATED
                       raytracing::primitive_acceleration_structure acceleration [[buffer(5)]],
#endif
#if SUPERSOLID_PREVIEW_SELECTION_ACCELERATED
                       raytracing::primitive_acceleration_structure selected_acceleration [[buffer(11)]],
#endif
                       texture2d<float, access::write> output [[texture(0)]],
                       uint2 gid [[thread_position_in_grid]]) {
    if (gid.x >= u.image.x || gid.y >= u.image.y) return;
    float2 pixel = float2(gid) + 0.5f;
    Ray ray = camera_ray(pixel, u);
    Hit hit = preview_trace(ray, INFINITY, triangles, nodes, u PREVIEW_ACCEL_ARG);
    float3 color = float3(0.0f);
    float ink = 0.0f;
    float4 outside = float4(0.0f);
    float ao = hit.triangle == NO_HIT ? 1.0f
        : preview_solid_ao(surface_at(ray, hit, triangles), triangles, nodes, u PREVIEW_ACCEL_ARG);
    for (uint i = 0u; i < 4u; ++i) {
        float2 p = pixel + SOLID_OFFSETS[i];
        Ray r = camera_ray(p, u);
        Hit h = preview_trace(r, INFINITY, triangles, nodes, u PREVIEW_ACCEL_ARG);
        float3 c = solid_sample(p, r, h, same_object(hit, h, triangles) ? ao : 1.0f, triangles, u);
        color += c * 0.25f;
        ink += sample_ink(r, h, hit, triangles, u) * 0.25f;
        if (!is_selected(h, triangles, u)) outside += float4(c, 1.0f) * 0.25f;
    }
    ink = max(ink, preview_outline_probe(pixel, hit, triangles, nodes, u PREVIEW_ACCEL_ARG));
    accumulation[gid.y * u.image.x + gid.x] = float4(color, 1.0f);
#if SUPERSOLID_PREVIEW_SELECTION_ACCELERATED
    float band = preview_selection_coverage(pixel, hit, triangles, u, selected_acceleration);
    float coverage = preview_smooth_selection(band, pixel, u, selected_acceleration);
#else
    float band = selection_coverage(pixel, hit, SELECTION_WIDTH, triangles, nodes, u);
    float coverage = smooth_selection(band, pixel, triangles, nodes, u);
#endif
    // The outline replaces the line work under it rather than mixing with it.
    float3 display = composite_edit(composite_features(display_transform(color, 0.0f), ink * (1.0f - band), u), ray, hit, pixel, triangles, u);
    float3 base = outline_base(display, band, outside, 0.0f, ink, u);
    output.write(float4(composite_selection(base, coverage, u), 1.0f), gid);
}

constant sampler preview_env_sampler(coord::normalized, s_address::repeat,
                                      t_address::clamp_to_edge, filter::linear,
                                      mip_filter::linear);
constant sampler preview_lut_sampler(coord::normalized, address::clamp_to_edge,
                                      filter::linear);
float3 preview_direction(float3 direction, constant Uniforms &u) {
    float c = u.preview_lighting.x, s = u.preview_lighting.y;
    return float3(c * direction.x - s * direction.z, direction.y,
                  s * direction.x + c * direction.z);
}
float2 preview_uv(float3 direction) {
    return float2(atan2(direction.z, direction.x) / (2.0f * PI_F) + 0.5f,
                  acos(clamp(direction.y, -1.0f, 1.0f)) / PI_F);
}
float3 preview_world(float3 direction, float blur, constant Uniforms &u,
                      texture2d<float, access::sample> environment) {
    if (u.preview_lighting.w > 0.5f) return max(u.world.xyz, 0.0f) * max(u.world.w, 0.0f);
    float lod = blur * float(environment.get_num_mip_levels() - 1u);
    return environment.sample(preview_env_sampler, preview_uv(preview_direction(direction, u)), level(lod)).xyz * u.preview_lighting.z;
}
float preview_contact_ao(Surface s, device const Triangle *triangles,
                         device const BvhNode *nodes, constant Uniforms &u PREVIEW_ACCEL_PARAM) {
    if (u.preview_display.z < 0.5f) return 1.0f;
    const uint sample_count = 8u;
    float occlusion = 0.0f;
    float radius = u.preview_display.w;
    for (uint i = 0u; i < sample_count; ++i) {
        // Fixed low-discrepancy directions avoid temporal noise and accumulation.
        float phi = fract(float(i) * 0.61803398875f + 0.125f);
        float3 direction = cosine_sample(float2((float(i) + 0.5f) / float(sample_count), phi), s.normal);
        if (dot(direction, s.geometric_normal) <= 0.0f) continue;
        Ray ray = { offset_origin(s.position, s.geometric_normal, direction), direction };
        Hit hit = preview_trace(ray, radius, triangles, nodes, u PREVIEW_ACCEL_ARG);
        if (hit.triangle != NO_HIT) occlusion += 1.0f - smoothstep(0.0f, radius, hit.distance);
    }
    return max(0.15f, 1.0f - occlusion / float(sample_count));
}
float3 preview_pbr(Surface s, Ray ray, float ao, constant Uniforms &u,
                   texture2d<float, access::sample> diffuse,
                   texture2d_array<float, access::sample> specular,
                   texture2d<float, access::sample> brdf) {
    float nv = max(0.0001f, dot(s.normal, -ray.direction));
    float3 f0 = mix(float3(dielectric_f0(s.ior)), s.color, s.metallic);
    float2 response = brdf.sample(preview_lut_sampler, float2(nv, s.roughness)).xy;
    float3 irradiance, reflection;
    if (u.preview_lighting.w > 0.5f) {
        irradiance = max(u.world.xyz, 0.0f) * max(u.world.w, 0.0f);
        reflection = irradiance;
    } else {
        float3 n = preview_direction(s.normal, u);
        float3 r = preview_direction(reflect(ray.direction, s.normal), u);
        irradiance = diffuse.sample(preview_env_sampler, preview_uv(n), level(0.0f)).xyz * u.preview_lighting.z;
        // Roughness is a separate texture-array dimension: even fully rough
        // metal retains the environment's directional hemispherical lighting.
        float layer = s.roughness * float(specular.get_array_size() - 1u);
        uint lower = uint(floor(layer)), upper = min(lower + 1u, specular.get_array_size() - 1u);
        float3 a = specular.sample(preview_env_sampler, preview_uv(r), lower, level(0.0f)).xyz;
        float3 b = specular.sample(preview_env_sampler, preview_uv(r), upper, level(0.0f)).xyz;
        reflection = mix(a, b, fract(layer)) * u.preview_lighting.z;
    }
    // Roughness-aware Fresnel partitions energy between opaque dielectric
    // diffuse and the single-scattering GGX reflection lobe.
    float x = 1.0f - nv, x2 = x * x;
    float3 F = f0 + (max(float3(1.0f - s.roughness), f0) - f0) * (x2 * x2 * x);
    float3 diffuse_energy = (1.0f - F) * (1.0f - s.metallic) * s.color * irradiance;
    float3 specular_energy = reflection * (f0 * response.x + response.y);
    return max((diffuse_energy + specular_energy) * ao + s.emission, 0.0f);
}

float3 preview_reflection(float3 direction, float roughness, constant Uniforms &u,
                          texture2d_array<float, access::sample> specular) {
    if (u.preview_lighting.w > 0.5f) return max(u.world.xyz, 0.0f) * max(u.world.w, 0.0f);
    float layer = roughness * float(specular.get_array_size() - 1u);
    uint lo = uint(floor(layer)), hi = min(lo + 1u, specular.get_array_size() - 1u);
    float2 uv = preview_uv(preview_direction(direction, u));
    return mix(specular.sample(preview_env_sampler, uv, lo, level(0.0f)).xyz,
               specular.sample(preview_env_sampler, uv, hi, level(0.0f)).xyz, fract(layer)) * u.preview_lighting.z;
}
float3 preview_surface(Ray ray, Hit hit, float ao, device const Triangle *triangles,
                       device const BvhNode *nodes, constant Uniforms &u, MATERIAL_ARGS,
                       texture2d<float, access::sample> environment,
                       texture2d<float, access::sample> diffuse,
                       texture2d_array<float, access::sample> specular,
                       texture2d<float, access::sample> brdf PREVIEW_ACCEL_PARAM) {
#if SUPERSOLID_PREVIEW_OPAQUE
    Surface s = evaluate_surface(ray, hit, triangles, u, MATERIAL_PASS);
    return preview_pbr(s, ray, ao, u, diffuse, specular, brdf);
#else
    float3 color(0), throughput(1);
    float blur = u.preview_display.y;
    // Follow glass interfaces deterministically. Reflections use the studio
    // environment; transmitted rays can reveal other scene objects.
    for (uint depth = 0u; depth < 8u; ++depth) {
        if (hit.triangle == NO_HIT) {
            float3 background = mix(viewport_background(ray, u), preview_world(ray.direction, blur, u, environment), u.preview_display.x);
            return color + throughput * background;
        }
        Surface s = evaluate_surface(ray, hit, triangles, u, MATERIAL_PASS);
        if (!s.glass) return color + throughput * preview_pbr(s, ray, depth == 0u ? ao : 1.0f, u, diffuse, specular, brdf);
        float eta = s.front_face ? s.ior : 1.0f / s.ior;
        float F = dielectric_fresnel(dot(s.normal, -ray.direction), eta);
        float3 transmitted = refract(ray.direction, s.normal, 1.0f / eta);
        color += throughput * s.emission;
        if (dot(transmitted, transmitted) < 1e-8f) {
            ray = { offset_origin(s.position, s.geometric_normal, reflect(ray.direction, s.normal)), reflect(ray.direction, s.normal) };
        } else {
            color += throughput * F * preview_reflection(reflect(ray.direction, s.normal), s.roughness, u, specular);
            throughput *= (1.0f - F) * s.color;
            ray = { offset_origin(s.position, s.geometric_normal, transmitted), transmitted };
        }
        blur = max(blur, s.roughness);
        hit = preview_trace(ray, INFINITY, triangles, nodes, u PREVIEW_ACCEL_ARG);
    }
    return color + throughput * preview_reflection(ray.direction, blur, u, specular);
#endif
}

kernel void preview_main(device const Triangle *triangles [[buffer(0)]],
                          device const BvhNode *nodes [[buffer(1)]],
                          constant Uniforms &u [[buffer(2)]],
                          device float4 *accumulation [[buffer(3)]],
                          device const GpuMaterial *materials [[buffer(6)]],
                          device const float4 *texture_pixels [[buffer(7)]],
                          device const uint4 *texture_levels [[buffer(8)]],
#if SUPERSOLID_PREVIEW_ACCELERATED
                          raytracing::primitive_acceleration_structure acceleration [[buffer(5)]],
#endif
#if SUPERSOLID_PREVIEW_SELECTION_ACCELERATED
                          raytracing::primitive_acceleration_structure selected_acceleration [[buffer(11)]],
#endif
                          texture2d<float, access::write> output [[texture(0)]],
                          texture2d<float, access::sample> environment [[texture(1)]],
                          texture2d<float, access::sample> diffuse [[texture(2)]],
                          texture2d_array<float, access::sample> specular [[texture(3)]],
                          texture2d<float, access::sample> brdf [[texture(4)]],
                          uint2 gid [[thread_position_in_grid]]) {
    if (gid.x >= u.image.x || gid.y >= u.image.y) return;
    float2 pixel = float2(gid) + 0.5f;
    Ray center_ray = camera_ray(pixel, u);
    Hit center_hit = preview_trace(center_ray, INFINITY, triangles, nodes, u PREVIEW_ACCEL_ARG);
    float ao = center_hit.triangle == NO_HIT ? 1.0f
        : preview_contact_ao(surface_at(center_ray, center_hit, triangles), triangles, nodes, u PREVIEW_ACCEL_ARG);
    // Fixed 2x2 spatial AA resolves silhouettes in the first completed frame.
    const float2 offsets[4] = { float2(-0.25f, -0.25f), float2(0.25f, -0.25f),
                               float2(-0.25f, 0.25f), float2(0.25f, 0.25f) };
    float3 color(0);
    float ink = 0.0f;
    float4 outside = float4(0.0f);
    #pragma unroll
    for (uint i = 0u; i < 4u; ++i) {
        float2 p = pixel + offsets[i];
        Ray ray = camera_ray(p, u);
        Hit hit = preview_trace(ray, INFINITY, triangles, nodes, u PREVIEW_ACCEL_ARG);
        ink += sample_ink(ray, hit, center_hit, triangles, u) * 0.25f;
        float3 sample;
        if (hit.triangle == NO_HIT) {
            sample = viewport_background(ray, u);
            // The usual neutral background needs no environment lookup or
            // equirectangular trigonometry. Illumination is independent of this.
            if (u.preview_display.x > 0.0f) {
                sample = mix(sample, preview_world(ray.direction, u.preview_display.y, u, environment), u.preview_display.x);
            }
        } else {
            bool same_object = center_hit.triangle != NO_HIT && triangles[hit.triangle].params.z == triangles[center_hit.triangle].params.z;
            if (ghost_scene(u)) {
                // Drawing: matte clay, so reflections never compete with the sketch.
                sample = solid_shading(surface_at(ray, hit, triangles), ray, u) * (same_object ? ao : 1.0f);
            } else {
                sample = preview_surface(ray, hit, same_object ? ao : 1.0f, triangles, nodes, u, MATERIAL_PASS, environment, diffuse, specular, brdf PREVIEW_ACCEL_ARG);
            }
        }
        float3 shaded = add_grid(sample, ray, hit, p, u);
        color += shaded * 0.25f;
        if (!is_selected(hit, triangles, u)) outside += float4(shaded, 1.0f) * 0.25f;
    }
    ink = max(ink, preview_outline_probe(pixel, center_hit, triangles, nodes, u PREVIEW_ACCEL_ARG));
    accumulation[gid.y * u.image.x + gid.x] = float4(color, 1.0f);
#if SUPERSOLID_PREVIEW_SELECTION_ACCELERATED
    float band = preview_selection_coverage(pixel, center_hit, triangles, u, selected_acceleration);
    float coverage = preview_smooth_selection(band, pixel, u, selected_acceleration);
#else
    float band = selection_coverage(pixel, center_hit, SELECTION_WIDTH, triangles, nodes, u);
    float coverage = smooth_selection(band, pixel, triangles, nodes, u);
#endif
    // The outline replaces the line work under it rather than mixing with it.
    float3 display = composite_edit(composite_features(display_transform(color, u.settings.x), ink * (1.0f - band), u), center_ray, center_hit, pixel, triangles, u);
    float3 base = outline_base(display, band, outside, u.settings.x, ink, u);
    output.write(float4(composite_selection(base, coverage, u), 1.0f), gid);
}
