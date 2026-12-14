// Reference traversal: the binary BVH of bvh.rs, as the renderer traced
// before the wide BVH (Traversal::Binary). Native Metal's shader.metal
// keeps the same layout. Concatenated after shader.wgsl.
struct BvhNode { minimum: vec4<f32>, maximum: vec4<f32>, data: vec4<u32> }
@group(0) @binding(2) var<storage, read> nodes: array<BvhNode>;
fn box_distance(ray: Ray, inverse_dir: vec3<f32>, node: BvhNode, limit: f32) -> f32 {
    let a = (node.minimum.xyz - ray.origin) * inverse_dir;
    let b = (node.maximum.xyz - ray.origin) * inverse_dir;
    let lo = min(a, b); let hi = max(a, b);
    let near_t = max(0.0, max_component(lo));
    let far_t = min(hi.x, min(hi.y, hi.z));
    return select(FAR, near_t, far_t >= near_t && near_t < limit);
}
fn trace_scene(ray: Ray, limit: f32, any_hit: bool, selected_only: bool) -> Hit {
    var hit = Hit(limit, vec2(0.0), NO_HIT);
    if u.scene.x == 0u || u.scene.y == 0u { return hit; }
    let inverse_dir = vec3(inverse_component(ray.direction.x), inverse_component(ray.direction.y), inverse_component(ray.direction.z));
    var stack: array<u32, 64>;
    var stack_size = 1u; stack[0] = 0u;
    var overflow = false;
    while stack_size > 0u {
        stack_size -= 1u;
        let index = stack[stack_size];
        if index >= u.scene.y { continue; }
        let node = nodes[index];
        if box_distance(ray, inverse_dir, node, hit.distance) == FAR { continue; }
        if node.data.z != 0u {
            let end = min(u.scene.x, node.data.x + node.data.y);
            for (var i = node.data.x; i < end; i += 1u) {
                if selected_only && abs(triangles[i].params.z - u.settings.z) >= 0.25 { continue; }
                if triangle_hit(ray, triangles[i], &hit, i) && any_hit { return hit; }
            }
        } else {
            let left = node.data.x; let right = node.data.y;
            var dl = FAR; var dr = FAR;
            if left < u.scene.y { dl = box_distance(ray, inverse_dir, nodes[left], hit.distance); }
            if right < u.scene.y { dr = box_distance(ray, inverse_dir, nodes[right], hit.distance); }
            let near_node = select(right, left, dl < dr); let far_node = select(left, right, dl < dr);
            let near_dist = min(dl, dr); let far_dist = max(dl, dr);
            let needed = u32(near_dist != FAR) + u32(far_dist != FAR);
            if stack_size + needed > 64u { overflow = true; break; }
            if far_dist != FAR { stack[stack_size] = far_node; stack_size += 1u; }
            if near_dist != FAR { stack[stack_size] = near_node; stack_size += 1u; }
        }
    }
    if overflow {
        for (var i = 0u; i < u.scene.x; i += 1u) {
            if selected_only && abs(triangles[i].params.z - u.settings.z) >= 0.25 { continue; }
            if triangle_hit(ray, triangles[i], &hit, i) && any_hit { break; }
        }
    }
    return hit;
}
