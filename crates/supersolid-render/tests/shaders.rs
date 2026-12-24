//! Validate every portable kernel and generate all three native shader languages
//! without requiring a GPU or a macOS/Windows host. Hardware behavior is covered
//! by the separate GPU and material-preview integration suites.
use naga::{
    AddressSpace, ShaderStage, StorageAccess, TypeInner,
    back::{hlsl, msl, spv},
    valid::{Capabilities, ValidationFlags, Validator},
};

const SHADER: &str = include_str!("../src/shader.wgsl");
const PATH_TRACER: &str = include_str!("../src/pathtrace.wgsl");
const IBL: &str = include_str!("../src/ibl.wgsl");
/// The reference traversal, which the environment bake module appends.
const BINARY: &str = include_str!("../src/traverse_binary.wgsl");
/// The fast viewport denoiser, which the built-in render module appends.
const DENOISER: &str = include_str!("../src/gpu_denoise.wgsl");

/// Translate `source` with every path tracer feature on, and with every
/// feature off as the portable renderer compiles it for simple scenes.
fn validate_and_translate(source: &str, expected_entries: &[&str]) {
    let mut lean = source.to_string();
    for name in ["MM_MEDIA", "MM_THIN_WALLS", "MM_SUBSURFACE", "MM_THIN_FILM"] {
        let line = format!("const {name}: bool = true;");
        assert!(lean.contains(&line), "{name}");
        lean = lean.replace(&line, &format!("const {name}: bool = false;"));
    }
    translate(source, expected_entries);
    translate(&lean, expected_entries);
}

fn translate(source: &str, expected_entries: &[&str]) {
    // Hardware traversal needs ray queries: Metal 2.4 and Shader Model 6.5.
    let ray_query = source.contains("enable wgpu_ray_query;");
    let module = naga::front::wgsl::parse_str(source)
        .unwrap_or_else(|error| panic!("{}", error.emit_to_string(source)));
    let capabilities = if ray_query {
        Capabilities::RAY_QUERY
    } else {
        Capabilities::empty()
    };
    translate_module(&module, source, ray_query, capabilities, expected_entries);
    // What Metal compiles: the same kernels with every call expanded.
    let expanded = supersolid_render::inlined_module(source).expect("the kernels expand");
    assert!(expanded.functions.is_empty(), "a function call is left");
    translate_module(&expanded, source, ray_query, capabilities, expected_entries);
}

fn translate_module(
    module: &naga::Module,
    source: &str,
    ray_query: bool,
    capabilities: Capabilities,
    expected_entries: &[&str],
) {
    let info = Validator::new(ValidationFlags::all(), capabilities)
        .validate(module)
        .unwrap_or_else(|error| panic!("{}", error.emit_to_string(source)));
    let mut msl_options = msl::Options {
        lang_version: if ray_query { (2, 4) } else { (2, 1) },
        fake_missing_bindings: false,
        ..Default::default()
    };
    let mut hlsl_options = hlsl::Options {
        fake_missing_bindings: false,
        shader_model: if ray_query {
            hlsl::ShaderModel::V6_5
        } else {
            hlsl::Options::default().shader_model
        },
        ..Default::default()
    };
    let mut resources = msl::EntryPointResources {
        sizes_buffer: Some(30),
        ..Default::default()
    };
    for (_, global) in module.global_variables.iter() {
        let Some(binding) = global.binding else {
            continue;
        };
        let slot = (binding.group * 16 + binding.binding) as u8;
        let is_image = matches!(module.types[global.ty].inner, TypeInner::Image { .. });
        resources.resources.insert(
            binding,
            msl::BindTarget {
                buffer: (!is_image).then_some(slot),
                texture: is_image.then_some(slot),
                mutable: matches!(global.space, AddressSpace::Storage { access } if access.contains(StorageAccess::STORE)),
                ..Default::default()
            },
        );
        hlsl_options.binding_map.insert(
            binding,
            hlsl::BindTarget {
                space: binding.group as u8,
                register: binding.binding,
                binding_array_size: None,
                dynamic_storage_buffer_offsets_index: None,
                restrict_indexing: true,
            },
        );
    }
    for entry in &module.entry_points {
        msl_options
            .per_entry_point_map
            .insert(entry.name.clone(), resources.clone());
    }
    let actual: Vec<_> = module
        .entry_points
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    assert_eq!(actual, expected_entries);
    for entry in &module.entry_points {
        assert_eq!(entry.stage, ShaderStage::Compute);
        assert_eq!(entry.workgroup_size, [8, 8, 1]);
        let spv_words = spv::write_vec(
            module,
            &info,
            &spv::Options::default(),
            Some(&spv::PipelineOptions {
                shader_stage: ShaderStage::Compute,
                entry_point: entry.name.clone(),
            }),
        )
        .unwrap_or_else(|error| panic!("SPIR-V {}: {error}", entry.name));
        assert_eq!(spv_words[0], 0x0723_0203);
        let (metal_source, metal_info) = msl::write_string(
            module,
            &info,
            &msl_options,
            &msl::PipelineOptions {
                entry_point: Some((ShaderStage::Compute, entry.name.clone())),
                ..Default::default()
            },
        )
        .unwrap_or_else(|error| panic!("MSL {}: {error}", entry.name));
        assert!(!metal_source.is_empty());
        assert!(metal_info.entry_point_names.iter().all(Result::is_ok));
        let mut hlsl_source = String::new();
        let hlsl_pipeline = hlsl::PipelineOptions {
            entry_point: Some((ShaderStage::Compute, entry.name.clone())),
            multisampled: false,
        };
        let hlsl_info = hlsl::Writer::new(&mut hlsl_source, &hlsl_options, &hlsl_pipeline)
            .write(module, &info, None)
            .unwrap_or_else(|error| panic!("HLSL {}: {error}", entry.name));
        assert!(!hlsl_source.is_empty());
        assert!(hlsl_info.entry_point_names.iter().all(Result::is_ok));
    }
}

#[test]
fn render_and_preview_compile_for_vulkan_metal_and_dx12() {
    use supersolid_render::Traversal;
    for traversal in [Traversal::Binary, Traversal::Wide, Traversal::Hardware] {
        validate_and_translate(
            &supersolid_render::wgsl_kernels(&[], traversal),
            &["render_main", "bake_bsdf_tables", "preview_main"],
        );
    }
    // wgpu fixes the a-trous spacing per pipeline; translate one of them.
    let denoiser = DENOISER.replace("override DENOISE_STEP", "const DENOISE_STEP");
    validate_and_translate(
        &format!(
            "{}\n{denoiser}",
            supersolid_render::wgsl_kernels(&[], Traversal::Binary)
        ),
        &[
            "render_main",
            "bake_bsdf_tables",
            "preview_main",
            "denoise_prepare",
            "denoise_variance",
            "denoise_atrous",
            "denoise_finish",
        ],
    );
}

#[test]
fn environment_bake_compiles_for_vulkan_metal_and_dx12() {
    validate_and_translate(
        &format!("{SHADER}\n{PATH_TRACER}\n{IBL}\n{BINARY}"),
        &[
            "render_main",
            "bake_bsdf_tables",
            "bake_diffuse",
            "bake_specular",
            "bake_brdf",
        ],
    );
}

#[test]
fn shader_structs_preserve_native_scene_buffer_layouts() {
    let module =
        naga::front::wgsl::parse_str(&format!("{SHADER}\n{PATH_TRACER}\n{BINARY}")).unwrap();
    for (name, expected_span, expected_offsets) in [
        ("Triangle", 192, (0..12).map(|i| i * 16).collect::<Vec<_>>()),
        (
            "GpuMaterial",
            384,
            [0, 16, 32, 48, 64, 80]
                .into_iter()
                .chain((0..13).map(|i| 112 + i * 16))
                .chain([320])
                .collect(),
        ),
        ("BvhNode", 48, vec![0, 16, 32]),
        ("Uniforms", 208, (0..13).map(|i| i * 16).collect()),
    ] {
        let ty = module
            .types
            .iter()
            .find_map(|(_, ty)| (ty.name.as_deref() == Some(name)).then_some(ty))
            .unwrap();
        let TypeInner::Struct { members, span } = &ty.inner else {
            panic!("{name} must be a struct");
        };
        assert_eq!(*span, expected_span, "{name}");
        assert_eq!(
            members
                .iter()
                .map(|member| member.offset)
                .collect::<Vec<_>>(),
            expected_offsets,
            "{name}"
        );
    }
}

/// Graphs that use every node kind with every option choice, a layered
/// graph, the code presets and the template, all as custom surfaces of one
/// module, must validate and translate for every native backend.
#[test]
fn node_graphs_and_code_presets_compile_for_vulkan_metal_and_dx12() {
    use supersolid_core::shader_code::{PRESETS, WGSL_TEMPLATE};
    use supersolid_core::shader_graph::{MathOp, NodeKind, ShaderGraph};
    let mut codes: Vec<String> = Vec::new();
    for kind in NodeKind::catalog() {
        if matches!(kind, NodeKind::OpenPbrSurface | NodeKind::MaterialOutput) {
            continue;
        }
        let mut variants = vec![kind.clone()];
        for (option, (_, choices, _)) in kind.options().iter().enumerate() {
            for choice in 0..choices.len() {
                let mut variant = kind.clone();
                variant.set_option(option, choice);
                variants.push(variant);
            }
        }
        let mut graph = ShaderGraph::new_default();
        let surface = graph.surface_node().unwrap();
        let mut previous: Option<u32> = None;
        for variant in variants {
            let outputs: Vec<_> = variant
                .outputs()
                .iter()
                .filter(|output| variant.output_visible(output.name))
                .map(|output| output.name)
                .collect();
            let id = graph.add_node(variant, [0.0; 2]);
            for output in outputs {
                let add = graph.add_node(
                    NodeKind::Math {
                        op: MathOp::Add,
                        clamp: false,
                    },
                    [0.0; 2],
                );
                graph.connect(id, output, add, "a").unwrap();
                if let Some(previous) = previous {
                    graph.connect(previous, "value", add, "b").unwrap();
                }
                previous = Some(add);
            }
        }
        graph
            .connect(previous.unwrap(), "value", surface, "base_weight")
            .unwrap();
        codes.push(
            graph
                .generate_wgsl()
                .unwrap_or_else(|error| panic!("{}: {error:#}", kind.label())),
        );
    }
    codes.push(layered_graph().generate_wgsl().unwrap());
    codes.extend(PRESETS.iter().map(|preset| preset.code.to_string()));
    codes.push(WGSL_TEMPLATE.to_string());
    codes.push(supersolid_core::DEFAULT_WGSL_CODE.to_string());
    let codes: Vec<&str> = codes.iter().map(String::as_str).collect();
    validate_and_translate(
        &supersolid_render::wgsl_source(&codes),
        &["render_main", "bake_bsdf_tables", "preview_main"],
    );
}

/// Noise through a color ramp into base color, Voronoi height through Bump
/// on top of an image Normal Map into the normal, Fresnel into coat weight.
fn layered_graph() -> supersolid_core::shader_graph::ShaderGraph {
    use supersolid_core::shader_graph::{ImageSlot, NodeKind, ShaderGraph};
    let kind = |id: &str| {
        NodeKind::catalog()
            .into_iter()
            .find(|kind| kind.id() == id)
            .unwrap()
    };
    let mut graph = ShaderGraph::new_default();
    let surface = graph.surface_node().unwrap();
    let noise = graph.add_node(kind("noise"), [0.0; 2]);
    let ramp = graph.add_node(kind("color_ramp"), [0.0; 2]);
    graph.connect(noise, "fac", ramp, "fac").unwrap();
    graph.connect(ramp, "color", surface, "base_color").unwrap();
    let voronoi = graph.add_node(kind("voronoi"), [0.0; 2]);
    let bump = graph.add_node(kind("bump"), [0.0; 2]);
    graph.connect(voronoi, "distance", bump, "height").unwrap();
    let image = graph.add_node(
        NodeKind::ImageTexture {
            slot: ImageSlot::Normal,
        },
        [0.0; 2],
    );
    let normal_map = graph.add_node(kind("normal_map"), [0.0; 2]);
    graph.connect(image, "color", normal_map, "color").unwrap();
    graph.connect(normal_map, "normal", bump, "normal").unwrap();
    graph.connect(bump, "normal", surface, "normal").unwrap();
    let fresnel = graph.add_node(kind("fresnel"), [0.0; 2]);
    graph
        .connect(fresnel, "fac", surface, "coat_weight")
        .unwrap();
    graph
}
