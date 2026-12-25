// Hardware ray queries (Traversal::Hardware): wgpu's ray-query extension on
// devices with ray tracing units (Apple M3 and later through Metal, RTX and
// RDNA2+ through Vulkan or DirectX 12). The module starts with
// `enable wgpu_ray_query;`, which the renderer prepends. Concatenated after
// shader.wgsl in place of traverse_binary.wgsl.
//
// Binding 2 has an instance per object, of its mesh's structure. `triangles`
// holds each object's triangles in world space from the index its instance
// carries as custom data, in the order of the mesh's structure
// (hardware_scene.rs).
@group(0) @binding(2) var scene_tlas: acceleration_structure;

fn trace_scene(ray: Ray, limit: f32, any_hit: bool, selected_only: bool) -> Hit {
    var hit = Hit(limit, vec2(0.0), NO_HIT);
    // triangle_hit's minimum distance; a shorter interval holds no hit.
    if u.scene.x == 0u || !(limit > 1e-7) { return hit; }
    // Queries skip an invalid ray, and the variable would still hold the hit
    // of the ray before it once calls are expanded (inline.rs).
    let infinite = vec3(0x7f800000u);
    if any((bitcast<vec3<u32>>(ray.origin) & infinite) == infinite)
        || any((bitcast<vec3<u32>>(ray.direction) & infinite) == infinite)
        || all(ray.direction == vec3(0.0)) { return hit; }
    var flags = select(RAY_FLAG_FORCE_OPAQUE, RAY_FLAG_FORCE_NO_OPAQUE, selected_only);
    if any_hit { flags |= RAY_FLAG_TERMINATE_ON_FIRST_HIT; }
    var query: ray_query;
    rayQueryInitialize(&query, scene_tlas, RayDesc(flags, 0xffu, 1e-7, min(limit, FAR), ray.origin, ray.direction));
    // Only selection rays see candidates: they keep the selected object's.
    while rayQueryProceed(&query) {
        let candidate = rayQueryGetCandidateIntersection(&query);
        if abs(triangles[candidate.instance_custom_data + candidate.primitive_index].params.z - u.settings.z) < 0.25 {
            rayQueryConfirmIntersection(&query);
        }
    }
    let found = rayQueryGetCommittedIntersection(&query);
    if found.kind == RAY_QUERY_INTERSECTION_TRIANGLE {
        hit = Hit(found.t, found.barycentrics, found.instance_custom_data + found.primitive_index);
    }
    return hit;
}
