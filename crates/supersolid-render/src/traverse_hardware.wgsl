// Hardware ray queries (Traversal::Hardware): wgpu's ray-query extension on
// devices with ray tracing units (Apple M3 and later through Metal, RTX and
// RDNA2+ through Vulkan or DirectX 12). The module starts with
// `enable wgpu_ray_query;`, which the renderer prepends. Concatenated after
// shader.wgsl in place of traverse_binary.wgsl.
//
// Binding 2 is one instance of one bottom-level structure holding every
// scene triangle in world space, in the order of `triangles`, so a hit's
// primitive index addresses its shading data.
@group(0) @binding(2) var scene_tlas: acceleration_structure;

fn trace_scene(ray: Ray, limit: f32, any_hit: bool, selected_only: bool) -> Hit {
    var hit = Hit(limit, vec2(0.0), NO_HIT);
    // triangle_hit's minimum distance; a shorter interval holds no hit.
    if u.scene.x == 0u || !(limit > 1e-7) { return hit; }
    var flags = select(RAY_FLAG_FORCE_OPAQUE, RAY_FLAG_FORCE_NO_OPAQUE, selected_only);
    if any_hit { flags |= RAY_FLAG_TERMINATE_ON_FIRST_HIT; }
    var query: ray_query;
    rayQueryInitialize(&query, scene_tlas, RayDesc(flags, 0xffu, 1e-7, min(limit, FAR), ray.origin, ray.direction));
    // Only selection rays see candidates: they keep the selected object's.
    while rayQueryProceed(&query) {
        let candidate = rayQueryGetCandidateIntersection(&query);
        if abs(triangles[candidate.primitive_index].params.z - u.settings.z) < 0.25 {
            rayQueryConfirmIntersection(&query);
        }
    }
    let found = rayQueryGetCommittedIntersection(&query);
    if found.kind == RAY_QUERY_INTERSECTION_TRIANGLE {
        hit = Hit(found.t, found.barycentrics, found.primitive_index);
    }
    return hit;
}
