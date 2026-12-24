//! Register pressure of the portable kernels on this Mac: expand their calls
//! as the renderer does for Metal, translate them to MSL as wgpu does,
//! compile them with Metal and print each pipeline's maximum threads per
//! threadgroup (1024 means no occupancy limit from registers; lower values
//! mean the kernel holds more live state).
//! cargo test -p supersolid-render --test kernel_stats -- --ignored --nocapture
#![cfg(target_os = "macos")]
use naga::{
    AddressSpace, TypeInner,
    back::msl,
    valid::{Capabilities, ValidationFlags, Validator},
};
use supersolid_render::{Traversal, wgsl_kernels};

fn msl_source(wgsl: &str) -> String {
    let module = supersolid_render::inlined_module(wgsl).expect("the kernels expand");
    let info = Validator::new(ValidationFlags::all(), Capabilities::all())
        .validate(&module)
        .unwrap_or_else(|error| panic!("{}", error.emit_to_string(wgsl)));
    let mut options = msl::Options {
        lang_version: (3, 1),
        fake_missing_bindings: false,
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
                mutable: matches!(global.space, AddressSpace::Storage { access } if access.contains(naga::StorageAccess::STORE)),
                ..Default::default()
            },
        );
    }
    for entry in &module.entry_points {
        options
            .per_entry_point_map
            .insert(entry.name.clone(), resources.clone());
    }
    let pipeline = msl::PipelineOptions::default();
    let (source, _) = msl::write_string(&module, &info, &options, &pipeline).unwrap();
    source
}

#[test]
#[ignore = "prints Metal pipeline statistics; no thresholds"]
fn kernel_register_pressure() {
    let device = metal::Device::system_default().expect("Metal device");
    for traversal in [Traversal::Binary, Traversal::Wide, Traversal::Hardware] {
        // naga caps each kernel at its workgroup size; lift the cap so the
        // pipeline reports what its registers allow.
        let source = msl_source(&wgsl_kernels(&[], traversal))
            .replace("[[max_total_threads_per_threadgroup(64)]] ", "");
        if std::env::var_os("KERNEL_STATS_DUMP").is_some() {
            std::fs::write(format!("/tmp/kernels-{traversal}.metal"), &source).unwrap();
        }
        let library = device
            .new_library_with_source(&source, &metal::CompileOptions::new())
            .unwrap_or_else(|error| panic!("{traversal}: {error}"));
        for entry in ["render_main", "preview_main"] {
            let function = library.get_function(entry, None).unwrap();
            let pipeline = device
                .new_compute_pipeline_state_with_function(&function)
                .unwrap();
            println!(
                "{traversal:8} {entry:14} max threads/threadgroup {:4}  SIMD width {}",
                pipeline.max_total_threads_per_threadgroup(),
                pipeline.thread_execution_width()
            );
        }
    }
}
