//! The WGSL custom-surface contract shared by hand-written code, node graphs,
//! the renderer and the editor: the built-in `ss_` library, `@ui` parameter
//! annotations and the preset bodies.
//!
//! A custom surface is a WGSL function body. The renderer wraps it as
//! `fn(initial: Surface, input: ShaderInput) -> Surface { var surface = initial; ... }`
//! and inserts [`WGSL_LIBRARY`] and the `@ui` parameter prelude
//! ([`param_prelude`]) in front of it.
use std::collections::BTreeMap;

/// The `ss_` function library available to every WGSL custom surface.
pub const WGSL_LIBRARY: &str = include_str!("shader_library.wgsl");

/// Values a material can hold for `@ui` parameters: 4 vec4 lanes.
pub const MAX_PARAM_LANES: usize = 16;
/// Upper bound on stored parameter values per material.
pub const MAX_PARAM_VALUES: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParamKind {
    Float,
    Int,
    Bool,
    Color,
}

impl ParamKind {
    pub fn lanes(self) -> usize {
        match self {
            Self::Color => 3,
            _ => 1,
        }
    }
    fn keyword(self) -> &'static str {
        match self {
            Self::Float => "float",
            Self::Int => "int",
            Self::Bool => "bool",
            Self::Color => "color",
        }
    }
}

/// One `// @ui` annotation, such as `// @ui float scale 1..20 = 8`.
#[derive(Clone, Debug, PartialEq)]
pub struct UiParam {
    pub kind: ParamKind,
    pub name: String,
    pub min: f32,
    pub max: f32,
    /// One value for scalars, three for colors.
    pub default: Vec<f32>,
    /// One-based source line of the annotation.
    pub line: usize,
    /// First lane in `input.params`, or `None` once the 16 lanes are used.
    pub lane: Option<usize>,
}

impl UiParam {
    /// "corner_radius" becomes "Corner radius".
    pub fn label(&self) -> String {
        let mut label = self.name.replace('_', " ");
        if let Some(first) = label.get_mut(0..1) {
            first.make_ascii_uppercase();
        }
        label
    }
    /// The material's stored value, clamped, or the default.
    pub fn value(&self, stored: &BTreeMap<String, Vec<f32>>) -> Vec<f32> {
        match stored.get(&self.name) {
            Some(v) if v.len() == self.default.len() && v.iter().all(|x| x.is_finite()) => v
                .iter()
                .map(|x| match self.kind {
                    ParamKind::Color => x.clamp(0.0, 1.0),
                    ParamKind::Bool => {
                        if *x > 0.5 {
                            1.0
                        } else {
                            0.0
                        }
                    }
                    ParamKind::Int => x.round().clamp(self.min, self.max),
                    ParamKind::Float => x.clamp(self.min, self.max),
                })
                .collect(),
            _ => self.default.clone(),
        }
    }
}

/// A problem in an annotation, reported by the editor like a compiler error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParamIssue {
    pub line: usize,
    pub message: String,
}

/// WGSL's keywords and reserved words, none of which can name a value. A test
/// in `supersolid-render` holds the list against the shader compiler's own.
const RESERVED: &str = "\
    alias break case const const_assert continue continuing default diagnostic discard else \
    enable false fn for if let loop override requires return struct switch true var while \
    NULL Self abstract active alignas alignof as asm asm_fragment async attribute auto await \
    become cast catch class co_await co_return co_yield coherent column_major common compile \
    compile_fragment concept const_cast consteval constexpr constinit crate debugger \
    decltype delete demote demote_to_helper do dynamic_cast enum explicit export extends \
    extern external fallthrough filter final finally friend from fxgroup get goto \
    groupshared highp impl implements import inline instanceof interface layout lowp macro \
    macro_rules match mediump meta mod module move mut mutable namespace new nil noexcept \
    noinline nointerpolation non_coherent noncoherent noperspective null nullptr of operator \
    package packoffset partition pass patch pixelfragment precise precision premerge priv \
    protected pub public readonly ref regardless register reinterpret_cast require resource \
    restrict self set shared sizeof smooth snorm static static_assert static_cast std \
    subroutine super target template this thread_local throw trait try type typedef typeid \
    typename typeof union unless unorm unsafe unsized use using varying virtual volatile \
    wgsl where with writeonly yield";

/// Names the wrapper around the body uses, and types the body needs.
const USED: &str = "\
    surface input initial f32 i32 u32 bool vec2 vec3 vec4 mat2x2 mat3x3 mat4x4 array ptr";

fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !name.starts_with("ss_")
        && !name.starts_with("__")
        && name != "_"
        && name.len() <= 48
}

/// Rewrite code saved by Meshmallow development builds for the current library:
/// `mm_`, `Mm` and `MM_` names became `ss_`, `Ss` and `SS_`, and the comment
/// that marks a node graph's output carries the app's name.
pub(crate) fn migrate_meshmallow_code(code: &str) -> String {
    let code = code.replace(
        "// Generated by the Meshmallow node graph.",
        crate::shader_graph::GENERATED_MARKER,
    );
    let identifier = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut result = String::with_capacity(code.len());
    let mut rest = code.as_str();
    while let Some(start) = rest.find(identifier) {
        let (before, tail) = rest.split_at(start);
        let (word, after) = tail.split_at(tail.find(|c| !identifier(c)).unwrap_or(tail.len()));
        result.push_str(before);
        let renamed = [("mm_", "ss_"), ("MmVoronoi", "SsVoronoi"), ("MM_", "SS_")]
            .iter()
            .find_map(|(old, new)| Some((new, word.strip_prefix(old)?)));
        match renamed {
            Some((prefix, name)) => {
                result.push_str(prefix);
                result.push_str(name);
            }
            None => result.push_str(word),
        }
        rest = after;
    }
    result.push_str(rest);
    result
}

fn number(text: &str) -> Option<f32> {
    text.trim().parse::<f32>().ok().filter(|v| v.is_finite())
}

/// Parse every `// @ui` line. Annotations accept:
///
/// - `// @ui float name MIN..MAX = DEFAULT` (the range is optional, default 0..1)
/// - `// @ui int name MIN..MAX = DEFAULT`
/// - `// @ui bool name = true`
/// - `// @ui color name = R, G, B` (linear 0..1) or `= #rrggbb` (sRGB hex)
pub fn parse_params(code: &str) -> (Vec<UiParam>, Vec<ParamIssue>) {
    let mut params: Vec<UiParam> = Vec::new();
    let mut issues = Vec::new();
    let mut lane = 0;
    for (index, line) in code.lines().enumerate() {
        let line_number = index + 1;
        let Some(rest) = line.trim_start().strip_prefix("//") else {
            continue;
        };
        let Some(rest) = rest.trim_start().strip_prefix("@ui") else {
            continue;
        };
        match parse_one(rest) {
            Ok(mut param) => {
                if params.iter().any(|p| p.name == param.name) {
                    issues.push(ParamIssue {
                        line: line_number,
                        message: format!("Parameter '{}' is declared twice", param.name),
                    });
                    continue;
                }
                param.line = line_number;
                if lane + param.kind.lanes() <= MAX_PARAM_LANES {
                    param.lane = Some(lane);
                    lane += param.kind.lanes();
                } else {
                    issues.push(ParamIssue {
                        line: line_number,
                        message: format!(
                            "'{}' does not fit in the 16 parameter values; it is fixed at its default",
                            param.name
                        ),
                    });
                }
                params.push(param);
            }
            Err(message) => issues.push(ParamIssue {
                line: line_number,
                message,
            }),
        }
    }
    (params, issues)
}

fn parse_one(text: &str) -> Result<UiParam, String> {
    const USAGE: &str =
        "Write '// @ui float name 0..1 = 0.5', '// @ui int', '// @ui bool' or '// @ui color'";
    let (head, default) = match text.split_once('=') {
        Some((head, default)) => (head, Some(default.trim())),
        None => (text, None),
    };
    let mut words = head.split_whitespace();
    let kind = match words.next() {
        Some("float" | "f32" | "slider") => ParamKind::Float,
        Some("int" | "i32") => ParamKind::Int,
        Some("bool" | "toggle") => ParamKind::Bool,
        Some("color" | "colour") => ParamKind::Color,
        _ => return Err(USAGE.into()),
    };
    let name = words.next().ok_or(USAGE)?.to_string();
    if RESERVED
        .split(' ')
        .chain(USED.split(' '))
        .any(|word| word == name)
    {
        return Err(format!(
            "'{name}' is reserved in shader code; choose another name"
        ));
    }
    if !valid_name(&name) {
        return Err(format!(
            "'{name}' cannot be a parameter name; use letters, digits and underscores"
        ));
    }
    let (mut min, mut max) = (0.0, 1.0);
    if let Some(range) = words.next() {
        if !matches!(kind, ParamKind::Float | ParamKind::Int) {
            return Err(format!("A {} parameter has no range", kind.keyword()));
        }
        let (lo, hi) = range
            .split_once("..")
            .ok_or_else(|| format!("Write the range as MIN..MAX, not '{range}'"))?;
        min = number(lo).ok_or("The range minimum is not a number")?;
        max = number(hi).ok_or("The range maximum is not a number")?;
        if min >= max {
            return Err("The range minimum must be below its maximum".into());
        }
    } else if kind == ParamKind::Int {
        max = 10.0;
    }
    if words.next().is_some() {
        return Err(USAGE.into());
    }
    let default = match (kind, default) {
        (ParamKind::Color, Some(text)) => parse_color(text)?.to_vec(),
        (ParamKind::Color, None) => vec![0.8, 0.8, 0.8],
        (ParamKind::Bool, Some(text)) => match text {
            "true" | "1" | "on" => vec![1.0],
            "false" | "0" | "off" => vec![0.0],
            _ => return Err("A bool default is true or false".into()),
        },
        (ParamKind::Bool, None) => vec![0.0],
        (_, Some(text)) => {
            let value = number(text).ok_or_else(|| format!("'{text}' is not a number"))?;
            vec![if kind == ParamKind::Int {
                value.round()
            } else {
                value
            }]
        }
        (_, None) => vec![min],
    };
    if matches!(kind, ParamKind::Float | ParamKind::Int) && !(min..=max).contains(&default[0]) {
        return Err(format!(
            "The default {} is outside {min}..{max}",
            default[0]
        ));
    }
    Ok(UiParam {
        kind,
        name,
        min,
        max,
        default,
        line: 0,
        lane: None,
    })
}

fn parse_color(text: &str) -> Result<[f32; 3], String> {
    if let Some(hex) = text.strip_prefix('#') {
        if hex.len() != 6 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err("Write a hex color as #rrggbb".into());
        }
        let channel = |i: usize| {
            let v = u8::from_str_radix(&hex[i..i + 2], 16).unwrap() as f32 / 255.0;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        return Ok([channel(0), channel(2), channel(4)]);
    }
    let values: Vec<f32> = text
        .split(',')
        .map(|v| number(v).filter(|v| (0.0..=1.0).contains(v)))
        .collect::<Option<_>>()
        .ok_or("A color default is three numbers from 0 to 1, or #rrggbb")?;
    match values[..] {
        [r, g, b] => Ok([r, g, b]),
        [v] => Ok([v, v, v]),
        _ => Err("A color default is three numbers from 0 to 1, or #rrggbb".into()),
    }
}

fn lane(index: usize) -> String {
    format!(
        "input.params[{}].{}",
        index / 4,
        ["x", "y", "z", "w"][index % 4]
    )
}

/// WGSL `let` bindings for the parameters, on one line, so the body's own line
/// numbers stay unchanged when the renderer inserts it before the body.
pub fn param_prelude(params: &[UiParam]) -> String {
    let mut out = String::new();
    for p in params {
        let value = match p.lane {
            Some(i) => match p.kind {
                ParamKind::Float => lane(i),
                ParamKind::Int => format!("i32(round({}))", lane(i)),
                ParamKind::Bool => format!("({} > 0.5)", lane(i)),
                ParamKind::Color => {
                    format!("vec3<f32>({}, {}, {})", lane(i), lane(i + 1), lane(i + 2))
                }
            },
            None => match p.kind {
                ParamKind::Float => format!("{:?}", p.default[0]),
                ParamKind::Int => format!("{}i", p.default[0] as i32),
                ParamKind::Bool => (p.default[0] > 0.5).to_string(),
                ParamKind::Color => format!(
                    "vec3<f32>({:?}, {:?}, {:?})",
                    p.default[0], p.default[1], p.default[2]
                ),
            },
        };
        out.push_str(&format!("let {} = {value}; ", p.name));
    }
    out
}

/// The 16 parameter lanes a material uploads for `code`.
pub fn param_lanes(code: &str, stored: &BTreeMap<String, Vec<f32>>) -> [[f32; 4]; 4] {
    let mut lanes = [[0.0; 4]; 4];
    for p in parse_params(code).0 {
        if let Some(first) = p.lane {
            for (i, v) in p.value(stored).into_iter().enumerate() {
                let index = first + i;
                lanes[index / 4][index % 4] = v;
            }
        }
    }
    lanes
}

/// A starting point offered by the Code tab's presets menu.
#[derive(Clone, Copy, Debug)]
pub struct ShaderPreset {
    pub name: &'static str,
    pub description: &'static str,
    pub code: &'static str,
}

/// Opening template: the contract in comments and one adjustable parameter.
pub const WGSL_TEMPLATE: &str = r#"// Surface function body, run at every shaded point.
// input: uv, generated, position, normal, view_direction, time, frame,
//        object_id, ray_depth, random, tangent, bitangent, params
// surface: color, roughness, metallic, ior, emission, normal and every
//          OpenPBR field (coat_weight, fuzz_color, ...). See docs/MATERIALS.md.
// @ui float scale 1..40 = 12
// @ui color tint = 0.85, 0.55, 0.2
let n = ss_noise(input.generated, scale, 4.0, 0.5, 0.0);
surface.color = mix(surface.color, tint, smoothstep(0.4, 0.6, n));
surface.roughness = mix(0.2, 0.6, n);
"#;

pub const PRESETS: &[ShaderPreset] = &[
    ShaderPreset {
        name: "Marble",
        description: "Veined stone from turbulent sine bands",
        code: r#"// Marble: sine bands bent by fBm turbulence, with darker veins.
// @ui float scale 0.5..12 = 3
// @ui float turbulence 0..12 = 5
// @ui color stone = 0.86, 0.89, 0.92
// @ui color vein = 0.18, 0.2, 0.24
let p = input.generated * scale;
let warp = ss_fbm(p, 6.0, 0.55, 2.0) * 2.0 - 1.0;
let bands = 0.5 + 0.5 * sin((p.x + p.y * 0.4 + warp * turbulence) * 3.0);
let veins = pow(1.0 - bands, 6.0);
let fine = ss_noise(input.generated, scale * 6.0, 3.0, 0.5, 0.0);
surface.color = mix(stone * (0.92 + 0.08 * fine), vein, veins);
surface.roughness = mix(0.12, 0.3, veins);
surface.coat_weight = 0.6;
surface.coat_roughness = 0.04;
surface.subsurface_weight = 0.25;
surface.subsurface_color = stone;
"#,
    },
    ShaderPreset {
        name: "Wood",
        description: "Growth rings around the Y axis with grain",
        code: r#"// Wood: rings around the object's Y axis, distorted by grain noise.
// @ui float rings 4..60 = 22
// @ui float grain 0..2 = 0.6
// @ui color light = 0.72, 0.46, 0.25
// @ui color dark = 0.36, 0.18, 0.08
let p = input.generated - vec3(0.5, 0.5, 0.5);
let warp = ss_noise(input.generated, 4.0, 4.0, 0.5, 0.0) - 0.5;
let radius = length(p.xz) + warp * 0.08 * grain;
let ring = fract(radius * rings);
let late = smoothstep(0.55, 0.95, ring);
let streak = ss_noise(vec3(p.x * 2.0, p.y * 60.0, p.z * 2.0), 1.0, 3.0, 0.6, 0.0);
surface.color = mix(light, dark, late) * (0.85 + 0.3 * streak);
surface.roughness = mix(0.45, 0.65, late);
surface.coat_weight = 0.35;
surface.coat_roughness = 0.12;
"#,
    },
    ShaderPreset {
        name: "Brushed metal",
        description: "Anisotropic streaks along the tangent",
        code: r#"// Brushed metal: anisotropic GGX with streaks stretched along one axis.
// @ui color tint = 0.91, 0.92, 0.92
// @ui float streaks 20..400 = 160
// @ui float roughness 0.05..0.6 = 0.28
let p = input.generated;
let streak = ss_noise(vec3(p.x * streaks, p.y * 2.0, p.z * streaks), 1.0, 2.0, 0.5, 0.0);
surface.metallic = 1.0;
surface.color = tint * (0.9 + 0.1 * streak);
surface.roughness = roughness * (0.8 + 0.4 * streak);
surface.specular_roughness_anisotropy = 0.8;
"#,
    },
    ShaderPreset {
        name: "Carbon fibre",
        description: "Twill weave under a glossy coat",
        code: r#"// Carbon fibre: a 2x2 twill weave of dark tows under a clear coat.
// @ui float weave 4..80 = 28
// @ui color fibre = 0.03, 0.032, 0.036
let uv = input.uv * weave;
let cell = floor(uv);
let along = (i32(cell.x + cell.y) & 3) < 2;
let f = fract(uv);
let thread = select(f.y, f.x, along);
let ridge = sin(thread * 3.14159);
surface.color = fibre * (0.6 + 0.8 * ridge);
surface.metallic = 0.0;
surface.roughness = mix(0.5, 0.3, ridge);
surface.specular_roughness_anisotropy = 0.7;
surface.tangent = select(input.bitangent, input.tangent, along);
surface.coat_weight = 1.0;
surface.coat_roughness = 0.02;
"#,
    },
    ShaderPreset {
        name: "Toon",
        description: "Flat bands of color with a rim, lit from a fixed direction",
        code: r#"// Toon: banded self-lit shading from a fixed key direction, plus a rim.
// @ui color base = 0.95, 0.42, 0.3
// @ui int bands 2..6 = 3
// @ui float rim 0..1 = 0.6
let key = normalize(vec3(0.4, 0.8, 0.45));
let lit = max(dot(input.normal, key), 0.0);
let level = floor(lit * f32(bands) + 0.5) / f32(bands);
let edge = pow(1.0 - max(dot(input.normal, input.view_direction), 0.0), 3.0);
surface.color = vec3(0.0);
surface.specular_weight = 0.0;
surface.emission = base * (0.25 + 0.75 * level) + vec3(rim * smoothstep(0.5, 0.6, edge));
"#,
    },
    ShaderPreset {
        name: "Hologram",
        description: "Scanlines and a Fresnel glow that scroll with time",
        code: r#"// Hologram: emissive scanlines that scroll with input.time, a Fresnel
// rim, and partial opacity.
// @ui color glow = 0.2, 0.85, 1.0
// @ui float lines 20..400 = 120
// @ui float speed 0..4 = 0.6
let rim = pow(1.0 - abs(dot(input.normal, input.view_direction)), 2.5);
let scan = 0.5 + 0.5 * sin((input.position.y + input.time * speed) * lines);
let flicker = 0.85 + 0.15 * ss_random(input.frame);
surface.color = vec3(0.0);
surface.specular_weight = 0.2;
surface.emission = glow * (0.15 + 1.6 * rim + 0.5 * scan) * flicker;
surface.opacity = clamp(0.25 + rim + 0.25 * scan, 0.0, 1.0);
"#,
    },
    ShaderPreset {
        name: "Tiles",
        description: "Glazed tiles with grout and per-tile color variation",
        code: r#"// Procedural tiles: a square grid with grout, per-tile tint and a
// slightly uneven glaze.
// @ui float tiles 2..40 = 8
// @ui float grout 0.01..0.2 = 0.06
// @ui color glaze = 0.16, 0.42, 0.52
// @ui color joint = 0.62, 0.6, 0.56
let uv = input.uv * tiles;
let cell = floor(uv);
let f = fract(uv);
let edge = min(min(f.x, f.y), min(1.0 - f.x, 1.0 - f.y));
let in_grout = 1.0 - smoothstep(grout * 0.5, grout * 0.5 + 0.02, edge);
let tint = 0.8 + 0.4 * ss_hash2(cell);
let wobble = ss_noise(input.generated, 30.0, 2.0, 0.5, 0.0);
surface.color = mix(glaze * tint, joint, in_grout);
surface.roughness = mix(0.08 + 0.1 * wobble, 0.85, in_grout);
surface.coat_weight = 1.0 - in_grout;
surface.coat_roughness = 0.03;
"#,
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meshmallow_code_uses_the_current_library_names() {
        let old = "// mm_fbm\nlet comm_a = mm_noise(p, MM_TAU);\nlet é: MmVoronoi = mm_voronoi(p, 2.0, 1.0, false);\nlet hmm_ = mm_x";
        let new = "// ss_fbm\nlet comm_a = ss_noise(p, SS_TAU);\nlet é: SsVoronoi = ss_voronoi(p, 2.0, 1.0, false);\nlet hmm_ = ss_x";
        assert_eq!(migrate_meshmallow_code(old), new);
        assert_eq!(migrate_meshmallow_code(new), new);
        assert_eq!(migrate_meshmallow_code(""), "");
    }

    #[test]
    fn annotations_parse_with_ranges_defaults_and_lanes() {
        let code = "// @ui float scale 1..20 = 8\n// @ui color tint = 0.8, 0.2, 0.1\n// @ui bool on = true\n// @ui int n 1..5 = 3\nlet x = 1.0;\n";
        let (params, issues) = parse_params(code);
        assert!(issues.is_empty(), "{issues:?}");
        assert_eq!(params.len(), 4);
        assert_eq!(params[0].name, "scale");
        assert_eq!(
            (params[0].min, params[0].max, params[0].default[0]),
            (1.0, 20.0, 8.0)
        );
        assert_eq!(params[0].lane, Some(0));
        assert_eq!(params[1].lane, Some(1));
        assert_eq!(params[1].default, vec![0.8, 0.2, 0.1]);
        assert_eq!(params[2].lane, Some(4));
        assert_eq!(params[3].line, 4);
        let prelude = param_prelude(&params);
        assert!(prelude.contains("let scale = input.params[0].x;"));
        assert!(prelude.contains(
            "let tint = vec3<f32>(input.params[0].y, input.params[0].z, input.params[0].w);"
        ));
        assert!(prelude.contains("let on = (input.params[1].x > 0.5);"));
        assert!(!prelude.contains('\n'));
        let mut stored = BTreeMap::new();
        stored.insert("scale".to_string(), vec![50.0]);
        stored.insert("tint".to_string(), vec![0.1, 0.2]);
        let lanes = param_lanes(code, &stored);
        assert_eq!(
            lanes[0],
            [20.0, 0.8, 0.2, 0.1],
            "clamped scale, default tint"
        );
        assert_eq!(lanes[1][0], 1.0);
        assert_eq!(lanes[1][1], 3.0);
    }

    #[test]
    fn bad_annotations_report_their_line() {
        let code = "let a = 1.0;\n// @ui float 9bad = 1\n// @ui float x 5..1 = 2\n// @ui float x = 2\n// @ui float x = 0.5\n// @ui wobble y\n// @ui float x = 0.25\n";
        let (params, issues) = parse_params(code);
        assert_eq!(params.len(), 1);
        let lines: Vec<_> = issues.iter().map(|i| i.line).collect();
        assert_eq!(lines, vec![2, 3, 4, 6, 7], "{issues:?}");
    }

    #[test]
    fn overflowing_parameters_fall_back_to_constants() {
        let code: String = (0..7)
            .map(|i| format!("// @ui color c{i} = 0.5, 0.5, 0.5\n"))
            .collect();
        let (params, issues) = parse_params(&code);
        assert_eq!(params.iter().filter(|p| p.lane.is_some()).count(), 5);
        assert_eq!(issues.len(), 2);
        assert!(param_prelude(&params).contains("let c6 = vec3<f32>(0.5, 0.5, 0.5);"));
    }

    #[test]
    fn hex_colors_are_srgb() {
        let (params, _) = parse_params("// @ui color c = #ff8000\n");
        let c = &params[0].default;
        assert_eq!(c[0], 1.0);
        assert!((c[1] - 0.2158).abs() < 1e-3);
        assert_eq!(c[2], 0.0);
    }

    #[test]
    fn presets_declare_valid_parameters() {
        for preset in PRESETS {
            let (params, issues) = parse_params(preset.code);
            assert!(issues.is_empty(), "{}: {issues:?}", preset.name);
            assert!(!params.is_empty(), "{}", preset.name);
            assert!(preset.code.len() < crate::MAX_SHADER_BYTES);
        }
        assert!(parse_params(WGSL_TEMPLATE).1.is_empty());
    }

    #[test]
    fn reserved_words_are_refused_on_their_own_line() {
        for name in [
            "smooth", "filter", "target", "static", "surface", "vec3", "let",
        ] {
            let (params, issues) = parse_params(&format!("\n// @ui float {name} 0..1 = 0.5\n"));
            assert!(params.is_empty(), "{name}");
            assert_eq!(issues.len(), 1);
            assert_eq!(issues[0].line, 2);
            assert!(
                issues[0].message.contains("choose another name"),
                "{issues:?}"
            );
        }
        assert_eq!(parse_params("// @ui float _ = 0.5").1.len(), 1);
        for name in ["smoothness", "_offset", "Filter"] {
            let (params, issues) = parse_params(&format!("// @ui float {name} = 0.5"));
            assert_eq!((params.len(), issues.len()), (1, 0), "{name}: {issues:?}");
        }
    }
}
