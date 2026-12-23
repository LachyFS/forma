// Traversal of the compressed 8-wide BVH of wide_bvh.rs (Ylitie, Karras and
// Laine 2017, after tinybvh's traverse_cwbvh), Traversal::Wide. Concatenated
// after shader.wgsl in place of traverse_binary.wgsl.
//
// Binding 2 holds u.scene.y nodes of five words and then u.scene.x
// triangles of three words, stored in the order of `triangles`: the first
// vertex with the object ID in w, the first edge with triangle_hit's
// degeneracy threshold in w, and the second edge.
@group(0) @binding(2) var<storage, read> wide_bvh: array<vec4<u32>>;

// Node groups pending: one per level of the wide tree at most. A deeper
// tree (never seen from wide_bvh.rs) falls back to testing every triangle.
const WIDE_STACK: u32 = 24u;

// triangle_hit with the edges and threshold read from the BVH.
fn wide_triangle_hit(ray: Ray, word: u32, hit: ptr<function, Hit>, index: u32) -> bool {
    let a = wide_bvh[word]; let b = wide_bvh[word + 1u]; let c = wide_bvh[word + 2u];
    let e1 = bitcast<vec3<f32>>(b.xyz); let e2 = bitcast<vec3<f32>>(c.xyz);
    let p = cross(ray.direction, e2);
    let determinant = dot(e1, p);
    if abs(determinant) <= bitcast<f32>(b.w) { return false; }
    let inv = 1.0 / determinant;
    let t = ray.origin - bitcast<vec3<f32>>(a.xyz);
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
fn wide_bytes(w: u32) -> vec4<f32> {
    return vec4<f32>(vec4(w, w >> 8u, w >> 16u, w >> 24u) & vec4(255u));
}
// Hit bits of four children: their quantized slabs against the ray. lo and
// hi are the packed near and far planes per axis, already swapped for the
// ray's direction signs.
fn wide_children(child_meta: u32, octinv4: u32, lo: vec3<u32>, hi: vec3<u32>, scale: vec3<f32>, offset: vec3<f32>, limit: f32) -> u32 {
    let tmin = max(max(wide_bytes(lo.x) * scale.x + offset.x, wide_bytes(lo.y) * scale.y + offset.y),
                   max(wide_bytes(lo.z) * scale.z + offset.z, vec4(0.0)));
    let tmax = min(min(wide_bytes(hi.x) * scale.x + offset.x, wide_bytes(hi.y) * scale.y + offset.y),
                   min(wide_bytes(hi.z) * scale.z + offset.z, vec4(limit)));
    // Interior children (byte 0b001_11sss) map to bit 24 + (slot ^ octant):
    // the octant reorders them near to far. Leaf children set one bit per
    // triangle from their offset.
    let inner = (((child_meta & (child_meta << 1u)) & 0x10101010u) >> 4u) * 255u;
    let bit_index = (child_meta ^ (octinv4 & inner)) & 0x1f1f1f1fu;
    let child_bits = (child_meta >> 5u) & 0x07070707u;
    let shifts = vec4(0u, 8u, 16u, 24u);
    let bits = ((vec4(child_bits) >> shifts) & vec4(7u)) << ((vec4(bit_index) >> shifts) & vec4(31u));
    let hits = select(vec4(0u), bits, tmin <= tmax);
    return hits.x | hits.y | hits.z | hits.w;
}
fn trace_scene(ray: Ray, limit: f32, any_hit: bool, selected_only: bool) -> Hit {
    var hit = Hit(limit, vec2(0.0), NO_HIT);
    if u.scene.x == 0u || u.scene.y == 0u { return hit; }
    let inverse_dir = vec3(inverse_component(ray.direction.x), inverse_component(ray.direction.y), inverse_component(ray.direction.z));
    let negative = inverse_dir < vec3(0.0);
    let octinv4 = (7u - (select(0u, 4u, negative.x) | select(0u, 2u, negative.y) | select(0u, 1u, negative.z))) * 0x01010101u;
    let triangle_words = u.scene.y * 5u;
    var stack: array<vec2<u32>, WIDE_STACK>;
    var stack_size = 0u;
    // A node group: the base index of a node's interior children, their
    // hit bits in 24-31 and the node's interior-slot mask in 0-7. The root
    // is the only child of a virtual group.
    var group = vec2(0u, 0x80000000u);
    var overflow = false;
    loop {
        // Triangle group: base index and one bit per triangle to test.
        var triangles_left = vec2(0u, 0u);
        if group.y > 0x00ffffffu {
            let child_bit = firstLeadingBit(group.y);
            let slot = (child_bit - 24u) ^ (octinv4 & 255u);
            let node = (group.x + countOneBits(group.y & ~(0xffffffffu << slot))) * 5u;
            group.y &= ~(1u << child_bit);
            if group.y > 0x00ffffffu {
                if stack_size >= WIDE_STACK { overflow = true; break; }
                stack[stack_size] = group; stack_size += 1u;
            }
            let n0 = wide_bvh[node]; let n1 = wide_bvh[node + 1u];
            let n2 = wide_bvh[node + 2u]; let n3 = wide_bvh[node + 3u]; let n4 = wide_bvh[node + 4u];
            // 2^e per axis from the signed exponent bytes.
            let e = vec3<i32>(vec3(i32(n0.w << 24u), i32(n0.w << 16u), i32(n0.w << 8u)) >> vec3(24u));
            let scale = bitcast<vec3<f32>>(vec3<u32>(e + vec3(127)) << vec3(23u)) * inverse_dir;
            let offset = (bitcast<vec3<f32>>(n0.xyz) - ray.origin) * inverse_dir;
            let lo_a = vec3(select(n2.x, n3.z, negative.x), select(n2.z, n4.x, negative.y), select(n3.x, n4.z, negative.z));
            let hi_a = vec3(select(n3.z, n2.x, negative.x), select(n4.x, n2.z, negative.y), select(n4.z, n3.x, negative.z));
            let lo_b = vec3(select(n2.y, n3.w, negative.x), select(n2.w, n4.y, negative.y), select(n3.y, n4.w, negative.z));
            let hi_b = vec3(select(n3.w, n2.y, negative.x), select(n4.y, n2.w, negative.y), select(n4.w, n3.y, negative.z));
            let hits = wide_children(n1.z, octinv4, lo_a, hi_a, scale, offset, hit.distance)
                | wide_children(n1.w, octinv4, lo_b, hi_b, scale, offset, hit.distance);
            group = vec2(n1.x, (hits & 0xff000000u) | (n0.w >> 24u));
            triangles_left = vec2(n1.y, hits & 0x00ffffffu);
        }
        while triangles_left.y != 0u {
            let bit = firstLeadingBit(triangles_left.y);
            triangles_left.y &= ~(1u << bit);
            let index = triangles_left.x + bit;
            let word = triangle_words + index * 3u;
            if selected_only && abs(bitcast<f32>(wide_bvh[word].w) - u.settings.z) >= 0.25 { continue; }
            if wide_triangle_hit(ray, word, &hit, index) && any_hit { return hit; }
        }
        if group.y <= 0x00ffffffu {
            if stack_size == 0u { break; }
            stack_size -= 1u;
            group = stack[stack_size];
        }
    }
    if overflow {
        for (var i = 0u; i < u.scene.x; i += 1u) {
            let word = triangle_words + i * 3u;
            if selected_only && abs(bitcast<f32>(wide_bvh[word].w) - u.settings.z) >= 0.25 { continue; }
            if wide_triangle_hit(ray, word, &hit, i) && any_hit { break; }
        }
    }
    return hit;
}
