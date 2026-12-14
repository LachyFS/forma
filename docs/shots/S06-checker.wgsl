// Checker: Blender's Checker Texture formula at scale 4 on world
// coordinates converted to Blender's axes, so the Cycles node matches.
let b = vec3<f32>(input.position.x, -input.position.z, input.position.y) * 4.0;
let q = (b + vec3<f32>(0.000001)) * 0.999999;
let xi = abs(i32(floor(q.x))) % 2;
let yi = abs(i32(floor(q.y))) % 2;
let zi = abs(i32(floor(q.z))) % 2;
let same = select(0, 1, xi == yi);
let first = same == zi;
surface.color = select(vec3<f32>(0.04, 0.045, 0.05), vec3<f32>(0.85, 0.82, 0.75), first);
surface.roughness = select(0.6, 0.25, first);
