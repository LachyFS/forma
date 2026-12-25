// Marble: sine veins bent by five octaves of value-noise turbulence in
// world space, under a glossy coat.
let p = input.position * 2.5;
var turbulence = 0.0;
var amplitude = 0.5;
var q = p;
for (var octave = 0; octave < 5; octave++) {
    let cell = floor(q);
    let f = fract(q);
    let w = f * f * (3.0 - 2.0 * f);
    var n = 0.0;
    for (var corner = 0; corner < 8; corner++) {
        let o = vec3<f32>(f32(corner & 1), f32((corner >> 1u) & 1), f32((corner >> 2u) & 1));
        let h = fract(sin(dot(cell + o, vec3<f32>(127.1, 311.7, 74.7))) * 43758.5453);
        let k = mix(vec3<f32>(1.0) - w, w, o);
        n += h * k.x * k.y * k.z;
    }
    turbulence += abs(2.0 * n - 1.0) * amplitude;
    amplitude *= 0.5;
    q *= 2.03;
}
let veins = 0.5 + 0.5 * sin(dot(p, vec3<f32>(0.8, 0.5, 0.3)) * 3.0 + 7.0 * turbulence);
let v = pow(veins, 0.4);
surface.color = mix(vec3<f32>(0.20, 0.21, 0.24), vec3<f32>(0.90, 0.88, 0.84), v);
surface.roughness = 0.1;
surface.coat_weight = 1.0;
surface.coat_roughness = 0.03;
