// Wood: growth rings around a vertical axis just off the object's centre,
// wobbling with height and angle, with fine grain and a satin coat.
// `generated` spans the object's bounds; the shot's ball is 0.8 m across.
let c = (input.generated - vec3<f32>(0.5)) * 0.8;
let axis = c.xz - vec2<f32>(0.12, -0.08);
let r = length(axis);
let wobble = 0.03 * sin(c.y * 9.0 + atan2(axis.y, axis.x) * 3.0) + 0.02 * sin(c.y * 23.0);
let rings = fract((r + wobble) * 18.0);
let band = smoothstep(0.0, 0.35, rings) * (1.0 - smoothstep(0.6, 1.0, rings));
let grain = 0.5 + 0.5 * sin(c.y * 220.0 + r * 40.0);
surface.color = mix(vec3<f32>(0.30, 0.14, 0.05), vec3<f32>(0.62, 0.38, 0.17), band)
    * (0.9 + 0.1 * grain);
surface.roughness = mix(0.55, 0.38, band);
surface.coat_weight = 0.6;
surface.coat_roughness = 0.12;
