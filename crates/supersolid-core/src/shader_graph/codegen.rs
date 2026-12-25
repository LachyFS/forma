//! Node graph to WGSL. Each node becomes `let` bindings named after its id
//! and output (`n4_fac`), emitted once per evaluation context in dependency
//! order, followed by assignments to the linked `surface` fields. Bump nodes
//! evaluate their height input in two extra contexts whose coordinates are
//! offset along the surface tangent and bitangent.
use super::*;
use std::collections::HashSet;

/// World-space step of the Bump node's finite differences.
const BUMP_STEP: f32 = 0.002;

/// The `ShaderInput` value an expression reads (`input`, or a Bump offset
/// copy) and the suffix that keeps its bindings apart.
#[derive(Clone)]
struct Ctx {
    input: String,
    suffix: String,
}

struct Gen<'a> {
    graph: &'a ShaderGraph,
    lines: Vec<String>,
    done: HashSet<(u32, String)>,
}

pub(super) fn generate(graph: &ShaderGraph) -> String {
    let mut generator = Gen {
        graph,
        lines: Vec::new(),
        done: HashSet::new(),
    };
    let main = Ctx {
        input: "input".into(),
        suffix: String::new(),
    };
    if let Some(surface) = graph.surface_node() {
        generator.surface(surface, &main);
    }
    let mut code = format!(
        "{GENERATED_MARKER}\n// Edit it in the Nodes tab. Applying edited code here detaches the graph.\n"
    );
    for line in generator.lines {
        code.push_str(&line);
        code.push('\n');
    }
    code
}

pub(super) fn float_literal(v: f32) -> String {
    let v = if v.is_finite() { v } else { 0.0 };
    let text = format!("{v:?}");
    if v < 0.0 { format!("({text})") } else { text }
}

fn vec3_literal(v: [f32; 3]) -> String {
    format!(
        "vec3<f32>({}, {}, {})",
        float_literal(v[0]),
        float_literal(v[1]),
        float_literal(v[2])
    )
}

fn convert(expr: String, from: SocketType, to: SocketType) -> String {
    use SocketType::*;
    match (from, to) {
        (a, b) if a == b => expr,
        (Float, Color | Vector) => format!("vec3<f32>({expr})"),
        (Color, Float) => format!("ss_luminance({expr})"),
        (Vector, Float) => format!("dot({expr}, vec3<f32>(1.0 / 3.0))"),
        _ => expr,
    }
}

fn var(node: u32, ctx: &Ctx, output: &str) -> String {
    format!("n{node}{}_{output}", ctx.suffix)
}

/// The renderer's surface field for an OpenPBR input with a direct mapping.
fn surface_field(name: &str) -> &str {
    match name {
        "base_color" => "color",
        "base_metalness" => "metallic",
        "specular_roughness" => "roughness",
        "specular_ior" => "ior",
        "geometry_opacity" => "opacity",
        other => other,
    }
}

impl Gen<'_> {
    fn push(&mut self, line: String) {
        self.lines.push(line);
    }

    /// The expression for `input` of `node`, of that input's socket type.
    fn input(&mut self, node: &Node, name: &str, ctx: &Ctx) -> String {
        let def = node
            .kind
            .input(name)
            .expect("generator reads declared inputs");
        let graph = self.graph;
        if let Some(link) = graph.link_into(node.id, name)
            && let Some(from) = graph.node(link.from)
            && let Some(out) = from.kind.output(&link.output)
        {
            self.emit(from, ctx);
            return convert(var(from.id, ctx, &link.output), out.ty, def.ty);
        }
        let i = &ctx.input;
        match def.fallback {
            Fallback::Value(default) => {
                // A `let` keeps the value a runtime expression: WGSL
                // evaluates expressions of literals while compiling, and a
                // Divide or Power of two literals that overflows would then
                // fail to compile instead of producing a value.
                let binding = format!("n{}{}_in_{name}", node.id, ctx.suffix);
                if self
                    .done
                    .insert((node.id, format!("{}:in:{name}", ctx.suffix)))
                {
                    let value = node.value(name).unwrap_or(default);
                    let literal = match def.ty {
                        SocketType::Float => float_literal(value.float()),
                        _ => vec3_literal(value.vec3()),
                    };
                    self.push(format!("let {binding} = {literal};"));
                }
                binding
            }
            Fallback::Coord(Coord::Generated) => format!("{i}.generated"),
            Fallback::Coord(Coord::Uv) => format!("vec3<f32>({i}.uv, 0.0)"),
            Fallback::Coord(Coord::Normal) => format!("{i}.normal"),
            // Geometry node fields; shader graphs never use them.
            Fallback::Coord(Coord::Position | Coord::Id) => "0.0".into(),
            // Shader graphs have no geometry sockets.
            Fallback::Material | Fallback::None => "0.0".into(),
        }
    }

    fn surface(&mut self, surface: u32, ctx: &Ctx) {
        let graph = self.graph;
        let Some(node) = graph.node(surface) else {
            return;
        };
        let linked = |name: &str| graph.link_into(surface, name).is_some();
        // The normal comes first so a linked tangent rotation turns around it.
        let mut names: Vec<&str> = vec!["normal"];
        names.extend(
            OPENPBR_INPUTS
                .iter()
                .map(|d| d.name)
                .filter(|n| *n != "normal"),
        );
        let mut emission_done = false;
        let mut subsurface_done = false;
        for name in names {
            if !linked(name) {
                continue;
            }
            match name {
                "emission_luminance" | "emission_color" => {
                    if std::mem::replace(&mut emission_done, true) {
                        continue;
                    }
                    let l = if linked("emission_luminance") {
                        self.input(node, "emission_luminance", ctx)
                    } else {
                        format!("ss_material_emission({}).w", ctx.input)
                    };
                    let c = if linked("emission_color") {
                        self.input(node, "emission_color", ctx)
                    } else {
                        format!("ss_material_emission({}).xyz", ctx.input)
                    };
                    self.push(format!("surface.emission = ({c}) * ({l});"));
                }
                "subsurface_radius" | "subsurface_radius_scale" => {
                    if std::mem::replace(&mut subsurface_done, true) {
                        continue;
                    }
                    let r = if linked("subsurface_radius") {
                        self.input(node, "subsurface_radius", ctx)
                    } else {
                        format!("ss_material_subsurface({}).w", ctx.input)
                    };
                    let s = if linked("subsurface_radius_scale") {
                        self.input(node, "subsurface_radius_scale", ctx)
                    } else {
                        format!("ss_material_subsurface({}).xyz", ctx.input)
                    };
                    self.push(format!("surface.subsurface_radius = ({s}) * ({r});"));
                }
                "geometry_thin_walled" => {
                    let e = self.input(node, name, ctx);
                    self.push(format!("surface.thin_walled = ({e}) > 0.5;"));
                }
                "geometry_tangent_rotation" => {
                    let e = self.input(node, name, ctx);
                    self.push(format!(
                        "{{ let t = ss_default_tangent(surface.normal); let a = {e}; surface.tangent = t * cos(a) + cross(surface.normal, t) * sin(a); }}"
                    ));
                }
                _ => {
                    let e = self.input(node, name, ctx);
                    self.push(format!("surface.{} = {e};", surface_field(name)));
                }
            }
        }
    }

    /// Emit `node`'s bindings in `ctx`, after the nodes it reads.
    fn emit(&mut self, node: &Node, ctx: &Ctx) {
        if !self.done.insert((node.id, ctx.suffix.clone())) {
            return;
        }
        // Upstream nodes first, so each node's comment heads its own lines.
        let graph = self.graph;
        for def in node.kind.inputs() {
            if node.kind.input_visible(def.name)
                && let Some(link) = graph.link_into(node.id, def.name)
                && let Some(from) = graph.node(link.from)
            {
                self.emit(from, ctx);
            }
        }
        let id = node.id;
        let v = |output: &str| var(id, ctx, output);
        let i = ctx.input.clone();
        macro_rules! inp {
            ($name:literal) => {
                self.input(node, $name, ctx)
            };
        }
        self.push(format!("// {} {id}", node.kind.label()));
        match &node.kind {
            NodeKind::TextureCoordinate => {
                for (output, expr) in [
                    ("generated", format!("{i}.generated")),
                    ("uv", format!("vec3<f32>({i}.uv, 0.0)")),
                    ("object", format!("{i}.generated * 2.0 - vec3<f32>(1.0)")),
                    ("position", format!("{i}.position")),
                    ("normal", format!("{i}.normal")),
                    (
                        "reflection",
                        format!("reflect(-{i}.view_direction, {i}.normal)"),
                    ),
                ] {
                    self.push(format!("let {} = {expr};", v(output)));
                }
            }
            NodeKind::Mapping { mode } => {
                let (vector, location, rotation, scale) = (
                    inp!("vector"),
                    inp!("location"),
                    inp!("rotation"),
                    inp!("scale"),
                );
                let s = v("s");
                self.push(format!(
                    "let {s} = select({scale}, vec3<f32>(1.0), {scale} == vec3<f32>(0.0));"
                ));
                let expr = match mode {
                    MappingMode::Point => {
                        format!("ss_rotate_euler({vector} * {scale}, {rotation}) + {location}")
                    }
                    MappingMode::Texture => {
                        format!("ss_rotate_euler_inverse({vector} - {location}, {rotation}) / {s}")
                    }
                    MappingMode::Vector => {
                        format!("ss_rotate_euler({vector} * {scale}, {rotation})")
                    }
                    MappingMode::Normal => {
                        format!("normalize(ss_rotate_euler({vector} / {s}, {rotation}))")
                    }
                };
                self.push(format!("let {} = {expr};", v("vector")));
            }
            NodeKind::Noise => {
                let args = format!(
                    "{}, {}, {}, {}, {}",
                    inp!("vector"),
                    inp!("scale"),
                    inp!("detail"),
                    inp!("roughness"),
                    inp!("distortion")
                );
                self.push(format!("let {} = ss_noise({args});", v("fac")));
                self.push(format!("let {} = ss_noise_color({args});", v("color")));
            }
            NodeKind::Voronoi { feature } => {
                let (p, scale, randomness) = (inp!("vector"), inp!("scale"), inp!("randomness"));
                if *feature == VoronoiFeature::Edge {
                    self.push(format!(
                        "let {} = ss_voronoi_edge({p}, {scale}, {randomness});",
                        v("distance")
                    ));
                    self.push(format!(
                        "let {} = vec3<f32>({});",
                        v("color"),
                        v("distance")
                    ));
                    self.push(format!("let {} = {p};", v("position")));
                } else {
                    let cell = v("cell");
                    let second = *feature == VoronoiFeature::F2;
                    self.push(format!(
                        "let {cell} = ss_voronoi({p}, {scale}, {randomness}, {second});"
                    ));
                    for output in ["distance", "color", "position"] {
                        self.push(format!("let {} = {cell}.{output};", v(output)));
                    }
                }
            }
            NodeKind::Wave {
                wave,
                direction,
                profile,
            } => {
                let args = format!(
                    "{}, {}u, {}u, {}u, {}, {}, {}, {}, {}, {}",
                    inp!("vector"),
                    wave.index(),
                    direction.index(),
                    profile.index(),
                    inp!("scale"),
                    inp!("distortion"),
                    inp!("detail"),
                    inp!("detail_scale"),
                    inp!("detail_roughness"),
                    inp!("phase")
                );
                self.push(format!("let {} = ss_wave({args});", v("fac")));
                self.push(format!("let {} = vec3<f32>({});", v("color"), v("fac")));
            }
            NodeKind::Checker => {
                let (p, c1, c2, scale) = (
                    inp!("vector"),
                    inp!("color1"),
                    inp!("color2"),
                    inp!("scale"),
                );
                self.push(format!("let {} = ss_checker({p}, {scale});", v("fac")));
                self.push(format!(
                    "let {} = mix({c2}, {c1}, {});",
                    v("color"),
                    v("fac")
                ));
            }
            NodeKind::Gradient { gradient } => {
                let p = inp!("vector");
                self.push(format!(
                    "let {} = clamp(ss_gradient({p}, {}u), 0.0, 1.0);",
                    v("fac"),
                    gradient.index()
                ));
                self.push(format!("let {} = vec3<f32>({});", v("color"), v("fac")));
            }
            NodeKind::Brick => {
                let args = format!(
                    "{}, {}, {}, {}, {}, {}, {}, {}",
                    inp!("vector"),
                    inp!("scale"),
                    inp!("mortar_size"),
                    inp!("mortar_smooth"),
                    inp!("bias"),
                    inp!("brick_width"),
                    inp!("row_height"),
                    inp!("offset")
                );
                let (c1, c2, mortar) = (inp!("color1"), inp!("color2"), inp!("mortar"));
                let b = v("b");
                self.push(format!("let {b} = ss_brick({args});"));
                self.push(format!(
                    "let {} = mix(mix({c1}, {c2}, {b}.x), {mortar}, {b}.y);",
                    v("color")
                ));
                self.push(format!("let {} = {b}.y;", v("fac")));
            }
            NodeKind::Ridged => {
                let args = format!(
                    "{}, {}, {}, {}, {}, {}, {}",
                    inp!("vector"),
                    inp!("scale"),
                    inp!("detail"),
                    inp!("dimension"),
                    inp!("lacunarity"),
                    inp!("offset"),
                    inp!("gain")
                );
                self.push(format!("let {} = ss_ridged({args});", v("fac")));
            }
            NodeKind::ImageTexture { slot } => {
                let p = inp!("vector");
                let t = v("t");
                self.push(format!(
                    "let {t} = ss_image({i}, {}u, ({p}).xy);",
                    slot.index()
                ));
                self.push(format!("let {} = {t}.xyz;", v("color")));
                self.push(format!("let {} = {t}.w;", v("alpha")));
            }
            NodeKind::ColorRamp {
                interpolation,
                stops,
            } => {
                let fac = inp!("fac");
                let (t, c) = (v("t"), v("c"));
                let stop = |s: &RampStop| {
                    format!(
                        "vec4<f32>({}, {}, {}, {})",
                        float_literal(s.color[0]),
                        float_literal(s.color[1]),
                        float_literal(s.color[2]),
                        float_literal(s.color[3])
                    )
                };
                self.push(format!("let {t} = clamp({fac}, 0.0, 1.0);"));
                let first = stops.first().copied().unwrap_or(RampStop {
                    position: 0.0,
                    color: [0.0, 0.0, 0.0, 1.0],
                });
                self.push(format!("var {c} = {};", stop(&first)));
                for pair in stops.windows(2) {
                    let (a, b) = (pair[0].position, pair[1].position);
                    let factor = format!(
                        "clamp(({t} - {}) / {}, 0.0, 1.0)",
                        float_literal(a),
                        float_literal((b - a).max(1e-6))
                    );
                    let line = match interpolation {
                        RampInterpolation::Linear => {
                            format!("{c} = mix({c}, {}, {factor});", stop(&pair[1]))
                        }
                        RampInterpolation::Ease => format!(
                            "{{ let f = {factor}; {c} = mix({c}, {}, f * f * (3.0 - 2.0 * f)); }}",
                            stop(&pair[1])
                        ),
                        RampInterpolation::Constant => format!(
                            "{c} = select({c}, {}, {t} >= {});",
                            stop(&pair[1]),
                            float_literal(b)
                        ),
                    };
                    self.push(line);
                }
                self.push(format!("let {} = {c}.xyz;", v("color")));
                self.push(format!("let {} = {c}.w;", v("alpha")));
            }
            NodeKind::Mix { blend, clamp } => {
                let (fac, a, b) = (inp!("fac"), inp!("a"), inp!("b"));
                let mut expr = format!("ss_blend({}u, {fac}, {a}, {b})", blend.index());
                if *clamp {
                    expr = format!("clamp({expr}, vec3<f32>(0.0), vec3<f32>(1.0))");
                }
                self.push(format!("let {} = {expr};", v("result")));
            }
            NodeKind::Math { op, clamp } => {
                let a = inp!("a");
                let b = if op.arity() >= 2 {
                    inp!("b")
                } else {
                    "0.0".into()
                };
                let c = if op.arity() >= 3 {
                    inp!("c")
                } else {
                    "0.0".into()
                };
                let mut expr = math_expr(*op, &a, &b, &c);
                if *clamp {
                    expr = format!("clamp({expr}, 0.0, 1.0)");
                }
                self.push(format!("let {} = {expr};", v("value")));
            }
            NodeKind::VectorMath { op } => {
                let a = inp!("a");
                let b = if op.arity() >= 2 && *op != VectorOp::Scale {
                    inp!("b")
                } else {
                    "vec3<f32>(0.0)".into()
                };
                let s = if *op == VectorOp::Scale {
                    inp!("scale")
                } else {
                    "1.0".into()
                };
                let expr = vector_expr(*op, &a, &b, &s);
                if op.scalar_result() {
                    self.push(format!("let {} = {expr};", v("value")));
                    self.push(format!("let {} = vec3<f32>({});", v("vector"), v("value")));
                } else {
                    self.push(format!("let {} = {expr};", v("vector")));
                    self.push(format!("let {} = length({});", v("value"), v("vector")));
                }
            }
            NodeKind::MapRange { mode, clamp } => {
                let (x, a, b, c, d) = (
                    inp!("value"),
                    inp!("from_min"),
                    inp!("from_max"),
                    inp!("to_min"),
                    inp!("to_max"),
                );
                let f = v("f");
                self.push(format!(
                    "var {f} = select(0.0, ({x} - {a}) / ({b} - {a}), {b} != {a});"
                ));
                match mode {
                    MapRangeMode::Linear => {}
                    MapRangeMode::Stepped => {
                        let steps = inp!("steps");
                        self.push(format!(
                            "{f} = select(0.0, floor({f} * ({steps} + 1.0)) / {steps}, {steps} > 0.0);"
                        ));
                    }
                    MapRangeMode::Smoothstep => {
                        self.push(format!(
                            "{f} = clamp({f}, 0.0, 1.0); {f} = {f} * {f} * (3.0 - 2.0 * {f});"
                        ));
                    }
                }
                let mut expr = format!("{c} + {f} * ({d} - {c})");
                if *clamp && *mode != MapRangeMode::Smoothstep {
                    expr = format!("clamp({expr}, min({c}, {d}), max({c}, {d}))");
                }
                self.push(format!("let {} = {expr};", v("result")));
            }
            NodeKind::SeparateXyz => {
                let p = inp!("vector");
                for axis in ["x", "y", "z"] {
                    self.push(format!("let {} = ({p}).{axis};", v(axis)));
                }
            }
            NodeKind::CombineXyz => {
                let (x, y, z) = (inp!("x"), inp!("y"), inp!("z"));
                self.push(format!("let {} = vec3<f32>({x}, {y}, {z});", v("vector")));
            }
            NodeKind::SeparateColor { model } => {
                let c = inp!("color");
                let h = v("h");
                match model {
                    ColorModel::Rgb => self.push(format!("let {h} = {c};")),
                    ColorModel::Hsv => self.push(format!("let {h} = ss_rgb_to_hsv({c});")),
                }
                for (output, lane) in [("r", "x"), ("g", "y"), ("b", "z")] {
                    self.push(format!("let {} = {h}.{lane};", v(output)));
                }
            }
            NodeKind::CombineColor { model } => {
                let (r, g, b) = (inp!("r"), inp!("g"), inp!("b"));
                let expr = match model {
                    ColorModel::Rgb => format!("vec3<f32>({r}, {g}, {b})"),
                    ColorModel::Hsv => format!("ss_hsv_to_rgb(vec3<f32>({r}, {g}, {b}))"),
                };
                self.push(format!("let {} = {expr};", v("color")));
            }
            NodeKind::Value => {
                let x = inp!("value");
                self.push(format!("let {} = {x};", v("value")));
            }
            NodeKind::Rgb => {
                let c = inp!("color");
                self.push(format!("let {} = {c};", v("color")));
            }
            NodeKind::Bump { invert } => {
                let (strength, distance, normal) =
                    (inp!("strength"), inp!("distance"), inp!("normal"));
                let height = inp!("height");
                let step = float_literal(BUMP_STEP);
                let mut offsets = Vec::new();
                for (axis, along, shift, uv) in [
                    ("t", "tangent", "generated_dt", "uv_dt"),
                    ("b", "bitangent", "generated_db", "uv_db"),
                ] {
                    let name = format!("bump{id}{}_{axis}", ctx.suffix);
                    self.push(format!(
                        "var {name} = {i}; {name}.position += {i}.{along} * {step}; {name}.generated += {i}.{shift} * {step}; {name}.uv += {i}.{uv} * {step};"
                    ));
                    let offset = Ctx {
                        input: name,
                        suffix: format!("{}b{id}{axis}", ctx.suffix),
                    };
                    offsets.push(self.input(node, "height", &offset));
                }
                let sign = if *invert { "-" } else { "" };
                self.push(format!(
                    "let {} = ss_bump({normal}, {i}.tangent, {i}.bitangent, {height}, {}, {}, {step}, {strength}, {sign}{distance});",
                    v("normal"),
                    offsets[0],
                    offsets[1]
                ));
            }
            NodeKind::NormalMap => {
                let (strength, color) = (inp!("strength"), inp!("color"));
                self.push(format!(
                    "let {} = ss_normal_map({i}.smooth_normal, {i}.tangent, {i}.bitangent, {color}, {strength});",
                    v("normal")
                ));
            }
            NodeKind::Fresnel => {
                let (ior, normal) = (inp!("ior"), inp!("normal"));
                self.push(format!(
                    "let {} = ss_fresnel_dielectric(dot({i}.view_direction, {normal}), max({ior}, 1.0001));",
                    v("fac")
                ));
            }
            NodeKind::LayerWeight => {
                let (blend, normal) = (inp!("blend"), inp!("normal"));
                let (d, b) = (v("d"), v("b"));
                self.push(format!("let {d} = dot({i}.view_direction, {normal});"));
                self.push(format!("let {b} = clamp({blend}, 0.0, 0.99999);"));
                self.push(format!(
                    "let {} = ss_fresnel_dielectric({d}, 1.0 / max(1.0 - {b}, 1e-5));",
                    v("fresnel")
                ));
                self.push(format!(
                    "let {} = 1.0 - pow(abs({d}), select(0.5 / (1.0 - {b}), 2.0 * {b}, {b} < 0.5));",
                    v("facing")
                ));
            }
            NodeKind::OpenPbrSurface | NodeKind::MaterialOutput => {}
        }
    }
}

fn math_expr(op: MathOp, a: &str, b: &str, c: &str) -> String {
    use MathOp::*;
    match op {
        Add => format!("{a} + {b}"),
        Subtract => format!("{a} - {b}"),
        Multiply => format!("{a} * {b}"),
        Divide => format!("ss_safe_divide({a}, {b})"),
        MultiplyAdd => format!("{a} * {b} + {c}"),
        Power => format!("pow(max({a}, 0.0), {b})"),
        Logarithm => format!(
            "select(0.0, log(max({a}, 1e-30)) / log(max({b}, 1e-30)), {a} > 0.0 && {b} > 0.0 && {b} != 1.0)"
        ),
        Sqrt => format!("sqrt(max({a}, 0.0))"),
        Absolute => format!("abs({a})"),
        Exponent => format!("exp(min({a}, 80.0))"),
        Minimum => format!("min({a}, {b})"),
        Maximum => format!("max({a}, {b})"),
        LessThan => format!("select(0.0, 1.0, {a} < {b})"),
        GreaterThan => format!("select(0.0, 1.0, {a} > {b})"),
        Sign => format!("sign({a})"),
        SmoothMin => format!("ss_smooth_min({a}, {b}, {c})"),
        SmoothMax => format!("-ss_smooth_min(-({a}), -({b}), {c})"),
        Round => format!("floor({a} + 0.5)"),
        Floor => format!("floor({a})"),
        Ceil => format!("ceil({a})"),
        Fraction => format!("({a} - floor({a}))"),
        Modulo => format!("ss_safe_mod({a}, {b})"),
        Wrap => format!("ss_wrap({a}, {c}, {b})"),
        Snap => format!("ss_snap({a}, {b})"),
        PingPong => format!("ss_pingpong({a}, {b})"),
        Sine => format!("sin({a})"),
        Cosine => format!("cos({a})"),
        Tangent => format!("tan({a})"),
        Arctan2 => format!("atan2({a}, {b})"),
        Smoothstep => format!("ss_smoothstep({b}, {c}, {a})"),
    }
}

fn vector_expr(op: VectorOp, a: &str, b: &str, s: &str) -> String {
    use VectorOp::*;
    let zero = "vec3<f32>(0.0)";
    match op {
        Add => format!("{a} + {b}"),
        Subtract => format!("{a} - {b}"),
        Multiply => format!("{a} * {b}"),
        Divide => format!("select({zero}, {a} / {b}, {b} != {zero})"),
        Scale => format!("{a} * {s}"),
        Cross => format!("cross({a}, {b})"),
        Dot => format!("dot({a}, {b})"),
        Length => format!("length({a})"),
        Distance => format!("distance({a}, {b})"),
        Normalize => format!("select({zero}, normalize({a}), dot({a}, {a}) > 0.0)"),
        Reflect => format!("select({a}, reflect({a}, normalize({b})), dot({b}, {b}) > 0.0)"),
        Project => {
            format!("select({zero}, {b} * (dot({a}, {b}) / dot({b}, {b})), dot({b}, {b}) > 0.0)")
        }
        Minimum => format!("min({a}, {b})"),
        Maximum => format!("max({a}, {b})"),
        Absolute => format!("abs({a})"),
        Floor => format!("floor({a})"),
        Fraction => format!("({a} - floor({a}))"),
        Modulo => format!("select({zero}, {a} - {b} * floor({a} / {b}), {b} != {zero})"),
        Sine => format!("sin({a})"),
        Cosine => format!("cos({a})"),
    }
}
