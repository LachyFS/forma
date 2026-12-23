// Scatter a live mesh patch into the scene arrays: rewrite the positions,
// normals, UV lanes and mask of changed triangles (12 vectors each, the first
// 7 replaced, live.rs PATCHED) and the boxes of refitted BVH nodes (3 vectors
// each, the first 2 replaced).
struct PatchCounts { triangles: u32, nodes: u32, pad0: u32, pad1: u32 }

@group(0) @binding(0) var<uniform> counts: PatchCounts;
@group(0) @binding(1) var<storage, read_write> triangles: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read_write> nodes: array<vec4<f32>>;
@group(0) @binding(3) var<storage, read> triangle_slots: array<u32>;
@group(0) @binding(4) var<storage, read> triangle_data: array<vec4<f32>>;
@group(0) @binding(5) var<storage, read> node_slots: array<u32>;
@group(0) @binding(6) var<storage, read> node_data: array<vec4<f32>>;

@compute @workgroup_size(64)
fn patch_main(@builtin(global_invocation_id) id: vec3<u32>) {
    let i = id.x + id.y * 4194240u; // 65535 workgroups of 64 per row
    if i < counts.triangles {
        let base = triangle_slots[i] * 12u;
        for (var k = 0u; k < 7u; k += 1u) {
            triangles[base + k] = triangle_data[i * 7u + k];
        }
    }
    if i < counts.nodes {
        let base = node_slots[i] * 3u;
        nodes[base] = node_data[i * 2u];
        nodes[base + 1u] = node_data[i * 2u + 1u];
    }
}
