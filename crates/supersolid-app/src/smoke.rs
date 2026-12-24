//! Opt-in runtime regression: exercises the real GPUI window, input dispatch and GPU worker.
use crate::app::{Command, EditMode, Field, Studio};
use crate::cad::CadCommand;
use crate::platform_shortcut;
use crate::props::Prop;
use crate::ui::material_tab::MaterialProp;
use anyhow::{Result, ensure};
use glam::Vec2;
use gpui::{
    AnyWindowHandle, App, AsyncApp, EntityInputHandler, KeyDownEvent, KeyUpEvent, Keystroke,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, WindowHandle, point, px, size,
};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};
use supersolid_core::{Primitive, Scene};
use supersolid_render::{RenderMode, StudioLight};

pub fn start(window: WindowHandle<Studio>, output: PathBuf, cx: &mut App) {
    cx.spawn(async move |cx| match run(window, output, cx).await {
        Ok(()) => {
            println!("SUPERSOLID_NATIVE_SMOKE_PASS");
            cx.update(|cx| cx.quit());
        }
        Err(error) => {
            eprintln!("SUPERSOLID_NATIVE_SMOKE_FAIL: {error:#}");
            exit_after_failure(window, cx);
        }
    })
    .detach();
}

/// Ends an unattended run with a failure status. `process::exit` skips the
/// app-quit observers, so stop the GPU and CAD workers here first: a render
/// thread still inside the Vulkan driver during exit teardown can crash.
pub(crate) fn exit_after_failure(window: WindowHandle<Studio>, cx: &mut AsyncApp) -> ! {
    let _ = window.update(cx, |s, _, _| {
        s.shutdown_renderer();
        s.shutdown_cad();
    });
    std::process::exit(1);
}

pub(crate) async fn settle(window: WindowHandle<Studio>, cx: &mut AsyncApp) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        cx.background_executor()
            .timer(Duration::from_millis(60))
            .await;
        let ready = window.update(cx, |s, w, _| {
            let expected = crate::viewport::render_dimensions(
                s.bounds.get().size,
                w.scale_factor(),
                s.settings.mode,
            );
            s.samples > 0
                && s.render_error.is_none()
                && (s.settings.width, s.settings.height) == expected
                && s.frame
                    .as_ref()
                    .is_some_and(|frame| (frame.width(), frame.height()) == expected)
        })?;
        if ready {
            return Ok(());
        }
        ensure!(
            Instant::now() < deadline,
            "viewport did not produce a valid current frame within 20 seconds"
        );
    }
}

pub(crate) async fn keys(
    window: WindowHandle<Studio>,
    sequence: &[&str],
    cx: &mut AsyncApp,
) -> Result<()> {
    for key in sequence {
        let key = if cfg!(target_os = "macos") {
            (*key).to_owned()
        } else {
            key.replace("cmd-", "ctrl-")
        };
        let os = cx.update(|cx| cx.platform_info().os);
        let key = Keystroke::parse_with_os(&key, os)?;
        let handle: AnyWindowHandle = window.into();
        handle.update(cx, |_, window, cx| {
            window.dispatch_keystroke(key, cx);
        })?;
        cx.background_executor()
            .timer(Duration::from_millis(24))
            .await;
    }
    Ok(())
}

pub(crate) async fn wait_for(
    window: WindowHandle<Studio>,
    cx: &mut AsyncApp,
    ready: impl Fn(&Studio) -> bool,
) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        cx.background_executor()
            .timer(Duration::from_millis(30))
            .await;
        let (done, status) = window.update(cx, |s, _, _| (ready(s), s.status.clone()))?;
        if done {
            return Ok(());
        }
        ensure!(
            Instant::now() < deadline,
            "background document operation timed out (status: {status})"
        );
    }
}

async fn preview_field(
    window: WindowHandle<Studio>,
    field: Field,
    value: &str,
    cx: &mut AsyncApp,
) -> Result<()> {
    window.update(cx, |s, w, cx| s.begin_field(field, w, cx))?;
    let characters: Vec<String> = value.chars().map(|value| value.to_string()).collect();
    let mut sequence: Vec<&str> = characters.iter().map(String::as_str).collect();
    sequence.push("enter");
    keys(window, &sequence, cx).await
}

async fn check_preview_workflow(
    window: WindowHandle<Studio>,
    output: &std::path::Path,
    cx: &mut AsyncApp,
) -> Result<()> {
    let (scene, selected, dirty, undo, redo, settings) = window.update(cx, |s, _, _| {
        (
            s.scene.clone(),
            s.selected,
            s.dirty,
            s.history.can_undo(),
            s.history.can_redo(),
            s.settings.clone(),
        )
    })?;
    keys(window, &["c"], cx).await?;
    settle(window, cx).await?;
    prepare_capture(window, cx).await?;
    window.update(cx, |s, w, cx| -> Result<()> {
        ensure!(
            s.samples == 1 && !s.settings.mode.progressive(),
            "material preview did not complete in one deterministic frame"
        );
        capture_window(s, w, &output.join("material-preview.png"))?;
        println!(
            "preview_resolution={}x{} logical={:.0}x{:.0} backing_scale={}",
            s.settings.width,
            s.settings.height,
            f32::from(s.bounds.get().size.width),
            f32::from(s.bounds.get().size.height),
            w.scale_factor()
        );
        s.execute(Command::TogglePreviewSettings, w, cx);
        ensure!(s.preview_open, "preview lighting popover did not open");
        s.execute(Command::SetPreviewStudio(StudioLight::Courtyard), w, cx);
        Ok(())
    })??;
    preview_field(window, Field::PreviewRotation, "35", cx).await?;
    preview_field(window, Field::PreviewStrength, "1.2", cx).await?;
    preview_field(window, Field::PreviewOpacity, "40", cx).await?;
    preview_field(window, Field::PreviewBlur, "65", cx).await?;
    settle(window, cx).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        let preview = &s.settings.preview;
        ensure!(
            preview.studio == StudioLight::Courtyard
                && (preview.rotation.to_degrees() - 35.).abs() < 0.001
                && (preview.strength - 1.2).abs() < 0.001
                && (preview.world_opacity - 0.4).abs() < 0.001
                && (preview.background_blur - 0.65).abs() < 0.001
                && s.active_field.is_none(),
            "preview lighting fields did not apply their displayed units"
        );
        ensure!(s.preview_open, "numeric preview input closed its popover");
        Ok(())
    })??;
    prepare_capture(window, cx).await?;
    window.update(cx, |s, w, _| {
        capture_window(s, w, &output.join("material-preview-lighting.png"))
    })??;
    window.update(cx, |s, w, cx| {
        s.execute(Command::TogglePreviewWorld, w, cx);
        s.execute(Command::TogglePreviewAo, w, cx);
    })?;
    settle(window, cx).await?;
    window.update(cx, |s, w, cx| -> Result<()> {
        ensure!(
            s.settings.preview.use_scene_world
                && !s.settings.preview.ambient_occlusion
                && s.samples == 1,
            "scene-world / contact-shadow toggles did not produce a preview frame"
        );
        s.execute(Command::SetPreviewStudio(StudioLight::Sunset), w, cx);
        ensure!(
            !s.settings.preview.use_scene_world,
            "choosing a studio did not restore studio lighting"
        );
        Ok(())
    })??;
    settle(window, cx).await?;

    // Exercise the asynchronous decoder without depending on installed assets.
    let hdri = output.join("preview-fixture.hdr");
    let mut radiance = vec![image::Rgb([0.12f32, 0.18, 0.3]); 16 * 8];
    for y in 1..4 {
        for x in 3..7 {
            radiance[y * 16 + x] = image::Rgb([6., 4., 2.]);
        }
    }
    image::codecs::hdr::HdrEncoder::new(std::fs::File::create(&hdri)?).encode(&radiance, 16, 8)?;
    window.update(cx, |s, _, cx| s.load_preview_hdri(hdri.clone(), cx))?;
    wait_for(window, cx, |s| !s.preview_loading).await?;
    settle(window, cx).await?;
    let (loaded_settings, loaded_surface) = window.update(cx, |s, _, _| -> Result<_> {
        ensure!(
            s.settings.preview.hdri_path.as_ref() == Some(&hdri)
                && s.status.starts_with("HDR environment ·")
                && s.samples == 1,
            "valid HDR environment did not reach the native preview"
        );
        Ok((
            s.settings.preview.clone(),
            s.frame.as_ref().unwrap().clone(),
        ))
    })??;
    let invalid = output.join("invalid-preview.hdr");
    std::fs::write(&invalid, b"not a Radiance image")?;
    window.update(cx, |s, _, cx| s.load_preview_hdri(invalid, cx))?;
    wait_for(window, cx, |s| !s.preview_loading).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(
            s.settings.preview == loaded_settings
                && s.frame
                    .as_ref()
                    .is_some_and(|frame| frame.same_surface(&loaded_surface))
                && s.status.starts_with("HDR environment:")
                && s.render_error.is_none(),
            "invalid HDR input replaced a working preview or became a renderer error"
        );
        Ok(())
    })??;
    // Both actions occur in the same UI turn, so a decode completion cannot
    // install its result before the newer built-in selection is recorded.
    window.update(cx, |s, w, cx| {
        s.load_preview_hdri(hdri.clone(), cx);
        s.execute(Command::SetPreviewStudio(StudioLight::Studio), w, cx);
    })?;
    settle(window, cx).await?;
    cx.background_executor()
        .timer(Duration::from_millis(250))
        .await;
    window.update(cx, |s, w, cx| -> Result<()> {
        ensure!(
            !s.preview_loading
                && s.settings.preview.hdri_path.is_none()
                && s.settings.preview.studio == StudioLight::Studio,
            "stale HDR completion replaced a newer studio selection"
        );
        s.load_preview_hdri(hdri.clone(), cx);
        s.execute(Command::TogglePreviewWorld, w, cx);
        Ok(())
    })??;
    cx.background_executor()
        .timer(Duration::from_millis(250))
        .await;
    window.update(cx, |s, w, cx| -> Result<()> {
        ensure!(
            !s.preview_loading
                && s.settings.preview.use_scene_world
                && s.settings.preview.hdri_path.is_none(),
            "stale HDR completion overrode a newer Scene World selection"
        );
        s.execute(Command::ResetPreview, w, cx);
        s.execute(Command::TogglePreviewSettings, w, cx);
        ensure!(!s.preview_open, "preview popover did not close");
        ensure!(
            s.settings.preview == crate::app::default_preview(),
            "reset did not restore default preview lighting"
        );
        Ok(())
    })??;
    settle(window, cx).await?;

    // A large path-tracing target must not turn a preview export into thousands
    // of redundant single-frame renders or prevent its worker from finishing.
    let png_path = output.join("material-preview-export.png");
    let started = Instant::now();
    let dimensions = window.update(cx, |s, _, cx| {
        s.settings.max_samples = 4096;
        s.settings.max_bounces = 32;
        s.export_image_to(png_path.clone(), cx);
        (s.settings.width, s.settings.height)
    })?;
    wait_for(window, cx, |s| s.status.starts_with("Image saved")).await?;
    ensure!(
        started.elapsed() < Duration::from_secs(10),
        "single-frame preview export took more than ten seconds"
    );
    ensure!(
        image::image_dimensions(&png_path)? == dimensions,
        "preview export dimensions differ from its viewport snapshot"
    );
    println!(
        "material_preview_export_ms={:.1}",
        started.elapsed().as_secs_f64() * 1000.
    );

    let (origin, mut surface) = window.update(cx, |s, _, _| {
        let bounds = s.bounds.get();
        (
            bounds.origin + point(bounds.size.width * 0.5, bounds.size.height * 0.5),
            s.frame.as_ref().unwrap().clone(),
        )
    })?;
    window.update(cx, |s, w, cx| {
        s.mouse_down(
            &MouseDownEvent {
                button: MouseButton::Middle,
                position: origin,
                ..Default::default()
            },
            w,
            cx,
        );
    })?;
    let mut presentations = 0;
    for index in 1..=20 {
        window.update(cx, |s, w, cx| {
            s.mouse_move(
                &MouseMoveEvent {
                    position: origin + point(px(index as f32 * 1.4), px(0.)),
                    pressed_button: Some(MouseButton::Middle),
                    ..Default::default()
                },
                w,
                cx,
            );
        })?;
        cx.background_executor()
            .timer(Duration::from_millis(16))
            .await;
        window.update(cx, |s, _, _| {
            if let Some(frame) = &s.frame
                && !frame.same_surface(&surface)
            {
                presentations += 1;
                surface = frame.clone();
            }
        })?;
    }
    ensure!(
        presentations >= 2,
        "material preview orbit starved native frame presentation ({presentations} frames)"
    );
    // Measure input-handler to adoption of its completed native surface. This
    // includes dispatch, GPU work and UI wakeup; it excludes compositor scanout.
    let mut latencies = Vec::new();
    let mut render_times = Vec::new();
    for index in 21..=32 {
        let started = Instant::now();
        window.update(cx, |s, w, cx| {
            s.mouse_move(
                &MouseMoveEvent {
                    position: origin + point(px(index as f32 * 1.4), px(0.)),
                    pressed_button: Some(MouseButton::Middle),
                    ..Default::default()
                },
                w,
                cx,
            );
        })?;
        loop {
            cx.background_executor()
                .timer(Duration::from_millis(1))
                .await;
            if let Some(render_ms) = window.update(cx, |s, _, _| {
                (s.samples > 0 && s.render_error.is_none()).then_some(s.render_ms)
            })? {
                latencies.push(started.elapsed().as_secs_f64() * 1000.);
                render_times.push(render_ms);
                break;
            }
            ensure!(
                started.elapsed() < Duration::from_secs(2),
                "preview input failed to produce a current frame"
            );
        }
    }
    latencies.sort_by(f64::total_cmp);
    render_times.sort_by(f64::total_cmp);
    println!(
        "preview_navigation input_to_surface_median_ms={:.2} input_to_surface_p95_ms={:.2} render_median_ms={:.2}",
        latencies[6], latencies[11], render_times[6]
    );
    window.update(cx, |s, _, cx| -> Result<()> {
        s.navigation = None;
        ensure!(
            (s.scene.camera.yaw - scene.camera.yaw).abs() > 0.05,
            "material preview orbit did not respond to pointer input"
        );
        s.scene.camera = scene.camera;
        s.settings.max_samples = settings.max_samples;
        s.settings.max_bounces = settings.max_bounces;
        ensure!(
            s.scene == scene
                && s.selected == selected
                && s.dirty == dirty
                && s.history.can_undo() == undo
                && s.history.can_redo() == redo,
            "preview lighting modified the document, selection, dirty flag, or undo history"
        );
        s.invalidate(false, cx);
        Ok(())
    })??;
    settle(window, cx).await?;
    let original_size = window.update(cx, |_, w, _| {
        let size = w.viewport_size();
        w.resize(gpui::size(px(1000.), px(650.)));
        size
    })?;
    prepare_capture(window, cx).await?;
    settle(window, cx).await?;
    window.update(cx, |s, w, cx| {
        s.execute(Command::TogglePreviewSettings, w, cx)
    })?;
    prepare_capture(window, cx).await?;
    window.update(cx, |s, w, _| -> Result<()> {
        ensure!(
            s.preview_open,
            "lighting popover closed at minimum window size"
        );
        capture_window(s, w, &output.join("material-preview-lighting-small.png"))
    })??;
    window.update(cx, |s, w, cx| {
        s.execute(Command::TogglePreviewSettings, w, cx);
        w.resize(original_size);
    })?;
    prepare_capture(window, cx).await?;
    settle(window, cx).await?;
    println!(
        "material_preview=lighting_fields,studio_world_ao,valid_invalid_stale_hdr,one_frame_export PASS navigation_presentations={presentations}"
    );
    Ok(())
}

async fn check_shading_pie(
    window: WindowHandle<Studio>,
    output: &std::path::Path,
    cx: &mut AsyncApp,
) -> Result<()> {
    let release = KeyUpEvent {
        keystroke: Keystroke::parse("z")?,
    };
    let (scene, selected, dirty, center) = window.update(cx, |s, _, _| {
        let bounds = s.bounds.get();
        (
            s.scene.clone(),
            s.selected,
            s.dirty,
            Vec2::new(
                f32::from(bounds.left() + bounds.size.width * 0.5),
                f32::from(bounds.top() + bounds.size.height * 0.5),
            ),
        )
    })?;
    for (shortcut, expected) in [
        ("4", RenderMode::Wireframe),
        ("6", RenderMode::Solid),
        ("2", RenderMode::MaterialPreview),
        ("8", RenderMode::Rendered),
    ] {
        let previous = window.update(cx, |s, _, _| s.settings.mode)?;
        keys(window, &["z"], cx).await?;
        window.update(cx, |s, w, cx| -> Result<()> {
            ensure!(
                s.shading_pie.is_some() && s.settings.mode == previous && s.scene == scene,
                "Z did not open the shading pie without changing the scene or mode"
            );
            s.on_key_up(&release, w, cx);
            ensure!(
                s.shading_pie.as_ref().is_some_and(|p| !p.trigger_held),
                "neutral Z release did not latch the shading pie"
            );
            Ok(())
        })??;
        keys(window, &[shortcut], cx).await?;
        settle(window, cx).await?;
        window.update(cx, |s, _, _| -> Result<()> {
            ensure!(
                s.settings.mode == expected && s.shading_pie.is_none(),
                "shading pie key {shortcut} did not commit {expected:?}"
            );
            ensure!(
                s.scene == scene,
                "shading choice changed scene geometry or camera"
            );
            println!(
                "pie_mode={expected:?} samples={} render_ms={:.2} device={}",
                s.samples, s.render_ms, s.device_name
            );
            Ok(())
        })??;
    }

    keys(window, &["x"], cx).await?;
    settle(window, cx).await?;
    window.update(cx, |s, w, cx| {
        s.open_shading_pie(center, cx);
        s.on_key_up(&release, w, cx);
        s.mouse_move(
            &MouseMoveEvent {
                position: point(px(center.x), px(center.y - 103.0)),
                ..Default::default()
            },
            w,
            cx,
        );
    })?;
    prepare_capture(window, cx).await?;
    window.update(cx, |s, w, _| -> Result<()> {
        ensure!(
            s.shading_pie.as_ref().and_then(|p| p.hovered) == Some(RenderMode::Rendered)
                && s.settings.mode == RenderMode::Solid,
            "hover changed the renderer before selection"
        );
        capture_window(s, w, &output.join("shading-pie.png"))?;
        Ok(())
    })??;
    keys(window, &["escape"], cx).await?;

    for button in [MouseButton::Right, MouseButton::Left] {
        window.update(cx, |s, w, cx| -> Result<()> {
            s.open_shading_pie(center, cx);
            s.on_key_up(&release, w, cx);
            s.mouse_down(
                &MouseDownEvent {
                    button,
                    position: point(px(center.x), px(center.y)),
                    ..Default::default()
                },
                w,
                cx,
            );
            ensure!(
                s.shading_pie.is_none(),
                "pie cancellation left an overlay open"
            );
            Ok(())
        })??;
    }
    window.update(cx, |s, w, cx| -> Result<()> {
        let bounds = s.bounds.get();
        let corner = Vec2::new(
            f32::from(bounds.left()) + 1.0,
            f32::from(bounds.top()) + 1.0,
        );
        s.open_shading_pie(corner, cx);
        s.on_key_up(&release, w, cx);
        ensure!(
            s.shading_pie
                .as_ref()
                .is_some_and(|p| p.hovered.is_none() && !p.trigger_held),
            "opening near a viewport edge selected a mode without movement"
        );
        Ok(())
    })??;
    prepare_capture(window, cx).await?;
    window.update(cx, |s, w, _| {
        capture_window(s, w, &output.join("shading-pie-edge.png"))
    })??;
    keys(window, &["escape"], cx).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(
            s.shading_pie.is_none()
                && s.settings.mode == RenderMode::Solid
                && s.scene == scene
                && s.selected == selected
                && s.dirty == dirty
                && s.navigation.is_none(),
            "pie hover or cancellation changed the document, selection, or camera"
        );
        Ok(())
    })??;

    // A latched hover must survive subsequent key releases until clicked.
    window.update(cx, |s, w, cx| -> Result<()> {
        s.open_shading_pie(center, cx);
        s.on_key_up(&release, w, cx);
        let position = point(px(center.x), px(center.y + 103.0));
        s.mouse_move(
            &MouseMoveEvent {
                position,
                ..Default::default()
            },
            w,
            cx,
        );
        s.on_key_up(&release, w, cx);
        ensure!(
            s.shading_pie.is_some(),
            "a later Z release committed a latched hover"
        );
        s.mouse_down(
            &MouseDownEvent {
                button: MouseButton::Left,
                position,
                ..Default::default()
            },
            w,
            cx,
        );
        ensure!(
            s.settings.mode == RenderMode::MaterialPreview && s.shading_pie.is_none(),
            "clicking a latched pie card did not select its render mode"
        );
        Ok(())
    })??;
    settle(window, cx).await?;
    window.update(cx, |s, w, cx| -> Result<()> {
        let samples = s.samples;
        ensure!(samples == 1, "preview has no completed deterministic frame");
        s.open_shading_pie(center, cx);
        s.mouse_move(
            &MouseMoveEvent {
                position: point(px(center.x + 142.0), px(center.y)),
                ..Default::default()
            },
            w,
            cx,
        );
        ensure!(
            s.samples == samples,
            "pie hover invalidated the preview frame"
        );
        s.close_shading_pie(cx);
        s.execute(Command::SetMode(RenderMode::MaterialPreview), w, cx);
        ensure!(
            s.samples == samples,
            "choosing the current mode invalidated the preview frame"
        );
        s.open_shading_pie(center, cx);
        s.mouse_move(
            &MouseMoveEvent {
                position: point(px(center.x), px(center.y - 100.0)),
                ..Default::default()
            },
            w,
            cx,
        );
        s.on_key_up(&release, w, cx);
        ensure!(
            s.settings.mode == RenderMode::Rendered && s.shading_pie.is_none(),
            "held Z directional release did not commit Rendered"
        );
        // A number or click may commit while Z is still physically held.
        s.open_shading_pie(center, cx);
        s.on_key(
            &KeyDownEvent {
                keystroke: Keystroke::parse("8")?,
                is_held: false,
                prefer_character_input: false,
            },
            w,
            cx,
        );
        s.on_key(
            &KeyDownEvent {
                keystroke: release.keystroke.clone(),
                is_held: true,
                prefer_character_input: false,
            },
            w,
            cx,
        );
        ensure!(
            s.shading_pie.is_none(),
            "held Z auto-repeat reopened a committed pie"
        );
        s.on_key_up(&release, w, cx);
        ensure!(
            s.scene == scene && s.selected == selected,
            "pie selection leaked into modelling"
        );
        Ok(())
    })??;
    settle(window, cx).await?;
    println!("shading_pie=all_modes_latch_flick_click_cancel_edges_pass");
    Ok(())
}

async fn check_denoise_workflow(
    window: WindowHandle<Studio>,
    output: &std::path::Path,
    cx: &mut AsyncApp,
) -> Result<()> {
    window.update(cx, |s, w, cx| {
        // Component overlays intentionally pause viewport denoising. Earlier
        // smoke checks may leave Face mode active, so start this workflow clean.
        s.execute(Command::SetEditMode(EditMode::Object), w, cx);
        s.scene = Scene::default();
        s.selected = s.scene.objects.first().map(|object| object.id);
        s.settings.mode = RenderMode::Rendered;
        s.settings.exposure = 0.0;
        s.settings.max_samples = 16;
        s.scene.render.max_samples = 16;
        s.settings.denoise = Default::default();
        s.invalidate(true, cx);
    })?;
    wait_for(window, cx, |s| {
        s.denoised_generation.is_some() && s.frame.as_ref().is_some_and(|f| f.samples == 16)
    })
    .await?;
    window.update(cx, |s, w, cx| -> Result<()> {
        ensure!(
            s.samples == 16 && s.frame.as_ref().unwrap().denoised,
            "Viewport did not denoise its final sample"
        );
        capture_window(s, w, &output.join("ai-denoised.png"))?;
        s.execute(Command::ToggleViewportDenoise, w, cx);
        Ok(())
    })??;
    settle(window, cx).await?;
    window.update(cx, |s, w, cx| -> Result<()> {
        ensure!(
            s.samples == 16 && !s.frame.as_ref().unwrap().denoised,
            "Disabling denoising did not restore the capped raw film"
        );
        s.execute(Command::Undo, w, cx);
        ensure!(
            s.settings.denoise.viewport && s.scene.render.denoise.viewport,
            "Denoising preferences did not follow undo"
        );
        s.execute(
            Command::SetDenoiseQuality(supersolid_core::DenoiseQuality::High),
            w,
            cx,
        );
        Ok(())
    })??;
    wait_for(window, cx, |s| s.denoised_generation.is_some()).await?;
    // Changes made while denoising may finish out of order; only the current
    // request may replace the view. Resize also checks snapshot dimensions.
    for _ in 0..8 {
        window.update(cx, |s, _, cx| {
            s.scene.camera.orbit(Vec2::new(0.04, 0.0));
            s.invalidate(false, cx);
            assert!(s.denoised_generation.is_none());
        })?;
        cx.background_executor()
            .timer(Duration::from_millis(20))
            .await;
    }
    wait_for(window, cx, |s| {
        s.denoised_generation.is_some() && s.frame.as_ref().is_some_and(|f| f.samples == 16)
    })
    .await?;
    let path = output.join("ai-denoised-export.png");
    window.update(cx, |s, _, cx| s.export_image_to(path.clone(), cx))?;
    wait_for(window, cx, |s| {
        s.status.starts_with("Image saved") || s.status.starts_with("Image export failed")
    })
    .await?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(
            s.status.starts_with("Image saved"),
            "Denoised export failed: {}",
            s.status
        );
        ensure!(
            image::image_dimensions(&path)? == (s.settings.width, s.settings.height),
            "Denoised export dimensions differ"
        );
        Ok(())
    })??;
    println!(
        "ai_denoising=viewport,final_sample,toggle_raw_without_restart,undo,quality,navigation,export PASS"
    );
    Ok(())
}

async fn check_theme_workflow(
    window: WindowHandle<Studio>,
    output: &std::path::Path,
    cx: &mut AsyncApp,
) -> Result<()> {
    use crate::theme::Theme;
    let (scene, selected, dirty, undo, redo, original, settings) =
        window.update(cx, |s, _, _| {
            (
                s.scene.clone(),
                s.selected,
                s.dirty,
                s.history.can_undo(),
                s.history.can_redo(),
                s.theme,
                s.settings.clone(),
            )
        })?;
    let shortcut = platform_shortcut("cmd-shift-t", "ctrl-shift-t");
    keys(window, &[shortcut, "down"], cx).await?;
    prepare_capture(window, cx).await?;
    window.update(cx, |s, w, _| {
        capture_window(s, w, &output.join("theme-picker-all.png"))
    })??;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(
            s.theme_picker
                .as_ref()
                .is_some_and(|picker| picker.preview() != original),
            "arrow navigation did not preview a new theme"
        );
        ensure!(
            s.theme == original && s.navigation_blocked(),
            "browsing committed the theme or left viewport navigation enabled"
        );
        Ok(())
    })??;
    keys(window, &["escape"], cx).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(
            s.theme_picker.is_none() && s.theme == original,
            "Escape did not restore the saved theme"
        );
        Ok(())
    })??;
    // The regular command palette is another entry point, and search keystrokes
    // (including transform/shading shortcuts) must stay inside the theme picker.
    keys(
        window,
        &[
            platform_shortcut("cmd-k", "ctrl-k"),
            "t",
            "h",
            "e",
            "m",
            "e",
            "enter",
            "s",
            "y",
            "n",
            "t",
            "h",
        ],
        cx,
    )
    .await?;
    prepare_capture(window, cx).await?;
    window.update(cx, |s, w, _| -> Result<()> {
        ensure!(
            s.theme_picker.as_ref().and_then(|picker| picker.selected()) == Some(Theme::Synthwave),
            "theme command/search did not select Synthwave"
        );
        capture_window(s, w, &output.join("theme-picker.png"))?;
        Ok(())
    })??;
    keys(window, &["enter"], cx).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(
            s.theme == Theme::Synthwave && s.theme_picker.is_none(),
            "Return did not commit the theme"
        );
        ensure!(
            Theme::load(s.theme_path.as_deref().unwrap())? == Theme::Synthwave,
            "theme preference did not persist"
        );
        Ok(())
    })??;
    keys(window, &[shortcut, "z", "z", "z", "enter"], cx).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(
            s.theme_picker
                .as_ref()
                .is_some_and(|picker| picker.selected().is_none())
                && s.theme == Theme::Synthwave,
            "empty search committed a theme"
        );
        Ok(())
    })??;
    keys(window, &["escape"], cx).await?;
    for theme in Theme::ALL {
        window.update(cx, |s, _, cx| s.apply_theme(theme, cx))?;
        prepare_capture(window, cx).await?;
        window.update(cx, |s, w, _| {
            capture_window(s, w, &output.join(format!("theme-{}.png", theme.id())))
        })??;
        if matches!(theme, Theme::Paper | Theme::Synthwave) {
            window.update(cx, |s, w, cx| -> Result<()> {
                s.execute(Command::EditShader, w, cx);
                let editor = s.shader_editor.as_ref().unwrap().read(cx);
                let colors = s.theme_colors();
                ensure!(
                    editor.colors.text == colors.text
                        && editor.colors.sunken == colors.sunken
                        && editor.colors.accent_soft == colors.accent_soft,
                    "shader editor did not inherit the selected theme"
                );
                Ok(())
            })??;
            prepare_capture(window, cx).await?;
            window.update(cx, |s, w, cx| -> Result<()> {
                capture_window(
                    s,
                    w,
                    &output.join(format!("theme-{}-shader.png", theme.id())),
                )?;
                s.execute(Command::CloseShader, w, cx);
                Ok(())
            })??;
        }
    }
    window.update(cx, |s, _, cx| -> Result<()> {
        ensure!(
            s.scene == scene
                && s.selected == selected
                && s.dirty == dirty
                && s.history.can_undo() == undo
                && s.history.can_redo() == redo,
            "theme changes modified the document or undo history"
        );
        // The viewport backdrop and selection outline follow the theme, so
        // a theme change may re-render the frame; no other render setting
        // may change.
        let mut expected = settings.clone();
        expected.light_viewport = s.settings.light_viewport;
        expected.selection_rgb = s.settings.selection_rgb;
        ensure!(
            s.settings == expected,
            "theme changes altered render settings beyond the backdrop and selection color"
        );
        s.apply_theme(original, cx);
        Ok(())
    })??;
    prepare_capture(window, cx).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(
            s.settings == settings,
            "restoring the theme did not restore the viewport backdrop and selection color"
        );
        Ok(())
    })??;
    let original_size = window.update(cx, |s, w, cx| {
        let size = w.bounds().size;
        w.resize(gpui::size(px(1000.), px(650.)));
        s.execute(Command::ToggleTheme, w, cx);
        size
    })?;
    prepare_capture(window, cx).await?;
    window.update(cx, |s, w, _| {
        capture_window(s, w, &output.join("theme-picker-minimum.png"))
    })??;
    keys(window, &["l", "i", "g", "h", "t", "down"], cx).await?;
    window.update(cx, |s, w, cx| -> Result<()> {
        ensure!(
            s.theme_picker.as_ref().and_then(|picker| picker.selected()) == Some(Theme::Matcha),
            "filtered arrow navigation did not select Matcha"
        );
        s.mouse_down(
            &MouseDownEvent {
                button: MouseButton::Left,
                position: s.bounds.get().center(),
                modifiers: Default::default(),
                click_count: 1,
                first_mouse: false,
            },
            w,
            cx,
        );
        ensure!(
            s.theme_picker.is_none() && s.theme == original && s.selected == selected,
            "outside click did not cancel the theme preview without selecting an object"
        );
        Ok(())
    })??;
    window.update(cx, |_, w, _| w.resize(original_size))?;
    settle(window, cx).await?;
    println!("editor_themes=search_preview_cancel_commit_persistence_document_isolation_pass");
    Ok(())
}

async fn check_panel_resize(window: WindowHandle<Studio>, cx: &mut AsyncApp) -> Result<()> {
    let (scene, selected, dirty, undo, redo, initial_width) = window.update(cx, |s, _, _| {
        (
            s.scene.clone(),
            s.selected,
            s.dirty,
            s.history.can_undo(),
            s.history.can_redo(),
            s.bounds.get().size.width,
        )
    })?;
    // Exercise the same pointer handlers as the divider, including large jumps
    // beyond its bounds and a release outside the window.
    let default = crate::ui::SIDEBAR_DEFAULT_WIDTH;
    for (delta, expected) in [
        (-120., default + 120.),
        (140., default - 20.),
        (-2000., 560.),
        (2000., 240.),
    ] {
        let start = window.update(cx, |s, _, _| {
            point(s.bounds.get().right() + px(4.), px(120.))
        })?;
        let end = point(start.x + px(delta), start.y);
        window.update(cx, |s, w, cx| {
            s.begin_sidebar_resize(
                &MouseDownEvent {
                    button: MouseButton::Left,
                    position: start,
                    click_count: 1,
                    ..Default::default()
                },
                w,
                cx,
            );
            s.move_sidebar_resize(
                &MouseMoveEvent {
                    position: end,
                    pressed_button: Some(MouseButton::Left),
                    ..Default::default()
                },
                w,
                cx,
            );
        })?;
        wait_for(window, cx, |s| {
            (f32::from(s.bounds.get().size.width - initial_width) - (default - expected)).abs() < 1.
        })
        .await?;
        settle(window, cx).await?;
        window.update(cx, |s, w, _| -> Result<()> {
            ensure!(
                (s.panels.sidebar_width(w.viewport_size().width.into()) - expected).abs() < 1.,
                "panel drag did not produce the expected sidebar width {expected}"
            );
            ensure!(
                (f32::from(s.bounds.get().size.width - initial_width) - (default - expected)).abs()
                    < 1.,
                "viewport layout did not follow the sidebar width: initial {}, actual {}, sidebar {expected}",
                f32::from(initial_width),
                f32::from(s.bounds.get().size.width),
            );
            Ok(())
        })??;
        window.update(cx, |s, w, cx| {
            s.end_sidebar_resize(
                &MouseUpEvent {
                    button: MouseButton::Left,
                    position: point(px(-20.), px(-20.)),
                    ..Default::default()
                },
                w,
                cx,
            );
            s.move_sidebar_resize(
                &MouseMoveEvent {
                    position: start,
                    ..Default::default()
                },
                w,
                cx,
            );
        })?;
        window.update(cx, |s, w, _| -> Result<()> {
            ensure!(
                !s.panels.finish_sidebar_resize()
                    && (s.panels.sidebar_width(w.viewport_size().width.into()) - expected).abs()
                        < 1.,
                "releasing outside the window left panel resizing active"
            );
            Ok(())
        })??;
        cx.background_executor()
            .timer(Duration::from_millis(60))
            .await;
    }
    let divider = window.update(cx, |s, _, _| {
        point(s.bounds.get().right() + px(4.), px(120.))
    })?;
    window.update(cx, |s, w, cx| {
        s.begin_sidebar_resize(
            &MouseDownEvent {
                button: MouseButton::Left,
                position: divider,
                click_count: 2,
                ..Default::default()
            },
            w,
            cx,
        );
        s.end_sidebar_resize(
            &MouseUpEvent {
                button: MouseButton::Left,
                position: divider,
                click_count: 2,
                ..Default::default()
            },
            w,
            cx,
        );
    })?;
    wait_for(window, cx, |s| {
        f32::from(s.bounds.get().size.width - initial_width).abs() < 1.
    })
    .await?;
    settle(window, cx).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(
            (f32::from(s.bounds.get().size.width - initial_width)).abs() < 1.,
            "double-click did not restore the original panel widths"
        );
        ensure!(
            s.scene == scene
                && s.selected == selected
                && s.dirty == dirty
                && s.history.can_undo() == undo
                && s.history.can_redo() == redo,
            "panel resizing changed the scene, selection or undo history"
        );
        Ok(())
    })??;
    println!("panel_resize=drag_limits_viewport_release_reset_document_isolation_pass");
    Ok(())
}

/// What the menu bar and the bound keys send arrives while the window itself
/// is handing it on.
async fn check_menu_bar(window: WindowHandle<Studio>, cx: &mut AsyncApp) -> Result<()> {
    window.update(cx, |_, w, cx| {
        w.dispatch_action(Box::new(crate::actions::Commands), cx)
    })?;
    cx.background_executor()
        .timer(Duration::from_millis(24))
        .await;
    ensure!(
        window.update(cx, |s, _, _| s.palette_open)?,
        "View > Commands did not open the commands"
    );
    keys(window, &["escape"], cx).await
}

async fn check_export_formats(window: WindowHandle<Studio>, cx: &mut AsyncApp) -> Result<()> {
    window.update(cx, |s, w, cx| -> Result<()> {
        s.execute(Command::TogglePalette, w, cx);
        s.palette_exports_only = true;
        let items = s.palette_items();
        ensure!(
            s.palette_open
                && s.palette_query.is_empty()
                && items.len() == 5
                && [
                    Command::ExportObj,
                    Command::ExportStl,
                    Command::ExportGltf,
                    Command::ExportImage,
                    Command::Cad(CadCommand::ExportStep),
                ]
                .iter()
                .all(|expected| items.iter().any(|(_, _, command)| command == expected)),
            "Formats did not show exactly OBJ, STL, glTF, STEP and image export"
        );
        ensure!(
            items
                .iter()
                .all(|(_, _, command)| s.command_unavailable(*command).is_none()),
            "the startup scene could not export every format"
        );
        cx.notify();
        Ok(())
    })??;
    keys(window, &["p", "n", "g"], cx).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        let items = s.palette_items();
        ensure!(
            items.len() == 1 && items[0].2 == Command::ExportImage,
            "Formats did not find PNG image export by extension"
        );
        Ok(())
    })??;
    keys(
        window,
        &["backspace", "backspace", "backspace", "s", "t", "e", "p"],
        cx,
    )
    .await?;
    // STEP writes parts only: with every part hidden it stays listed, says
    // why, and Return explains instead of opening a save dialog.
    let parts = window.update(cx, |s, _, _| -> Result<Vec<u64>> {
        let items = s.palette_items();
        ensure!(
            items.len() == 1 && items[0].2 == Command::Cad(CadCommand::ExportStep),
            "Formats did not find STEP export by extension"
        );
        let parts: Vec<u64> = s
            .scene
            .objects
            .iter()
            .filter(|object| object.is_part() && object.visible)
            .map(|object| object.id)
            .collect();
        ensure!(!parts.is_empty(), "the startup scene has no visible part");
        for id in &parts {
            s.scene.object_mut(*id).unwrap().visible = false;
        }
        Ok(parts)
    })??;
    keys(window, &["enter"], cx).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        let reason = s.command_unavailable(Command::Cad(CadCommand::ExportStep));
        ensure!(
            s.palette_open && reason.is_some() && Some(s.status.as_str()) == reason,
            "unavailable STEP export did not explain itself (status: {})",
            s.status
        );
        for id in &parts {
            s.scene.object_mut(*id).unwrap().visible = true;
        }
        ensure!(
            s.command_unavailable(Command::Cad(CadCommand::ExportStep))
                .is_none(),
            "STEP export stayed unavailable with a visible part"
        );
        Ok(())
    })??;
    keys(
        window,
        &[
            "backspace",
            "backspace",
            "backspace",
            "backspace",
            "s",
            "t",
            "l",
        ],
        cx,
    )
    .await?;
    window.update(cx, |s, _, _| -> Result<()> {
        let items = s.palette_items();
        ensure!(
            items.len() == 1 && items[0].2 == Command::ExportStl,
            "Formats search did not stay scoped to STL export"
        );
        Ok(())
    })??;
    keys(window, &["enter"], cx).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(
            !s.palette_open
                && s.stl_dialog.is_some_and(|dialog| {
                    dialog.direction == crate::exchange::StlDirection::Export
                }),
            "Formats keyboard selection did not open STL export options"
        );
        Ok(())
    })??;
    keys(
        window,
        &["escape", platform_shortcut("cmd-k", "ctrl-k")],
        cx,
    )
    .await?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(
            s.palette_open
                && !s.palette_exports_only
                && s.palette_query.is_empty()
                && s.palette_items().len() > 4,
            "Commands did not restore the unrestricted palette after Formats"
        );
        Ok(())
    })??;
    keys(window, &["escape"], cx).await?;
    println!(
        "export_formats=four_formats_scoped_search_step_unavailable_reason_keyboard_dispatch_normal_reset_pass"
    );
    Ok(())
}

/// The startup scene mixes meshes with a parametric part, which is selected
/// so its timeline shows on first launch, and regenerates without issues.
async fn check_startup_scene(window: WindowHandle<Studio>, cx: &mut AsyncApp) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !window.update(cx, |s, _, _| s.cad_idle())? {
        ensure!(
            Instant::now() < deadline,
            "the startup part did not regenerate within 20 seconds"
        );
        cx.background_executor()
            .timer(Duration::from_millis(30))
            .await;
    }
    window.update(cx, |s, _, _| -> Result<()> {
        let selected = s.selected.and_then(|id| s.scene.object(id));
        ensure!(
            selected
                .is_some_and(|object| object.is_part() && object.name == crate::startup::HERO_PART),
            "the startup scene did not select its part"
        );
        let (object, part) = s
            .timeline_part()
            .ok_or_else(|| anyhow::anyhow!("the startup part's timeline is not shown"))?;
        ensure!(
            part.features.len() >= 5
                && part
                    .features
                    .iter()
                    .filter(|feature| crate::timeline::feature_sketch(feature).is_some())
                    .count()
                    >= 4,
            "the startup part has no sketch-based history"
        );
        ensure!(
            part.is_evaluated() && part.issues().is_empty(),
            "the startup part regenerated with issues: {:?}",
            part.issues()
        );
        ensure!(
            s.scene
                .object_mesh(object)
                .is_some_and(|mesh| !mesh.faces.is_empty()),
            "the startup part has no tessellation"
        );
        ensure!(
            s.scene
                .objects
                .iter()
                .filter(|object| object.data.is_editable_mesh())
                .count()
                >= 3,
            "the startup scene lost its mesh objects"
        );
        ensure!(
            s.status == "Ready" && !s.dirty && !s.history.can_undo(),
            "the startup scene is not a clean document (status: {})",
            s.status
        );
        Ok(())
    })??;
    println!("startup_scene=hybrid_meshes_part_selected_timeline_regenerated_clean PASS");
    Ok(())
}

async fn run(window: WindowHandle<Studio>, output: PathBuf, cx: &mut AsyncApp) -> Result<()> {
    std::fs::create_dir_all(&output)?;
    settle(window, cx).await?;
    check_startup_scene(window, cx).await?;
    let device = window.update(cx, |s, _, _| s.device_name.clone())?;
    println!("renderer={device}");
    cx.background_executor().timer(Duration::from_secs(1)).await;
    prepare_capture(window, cx).await?;
    window.update(cx, |s, window, _| {
        match capture_window(s, window, &output.join("workspace.png")) {
            Ok(()) => println!("workspace_capture=ok"),
            Err(error) => println!("workspace_capture=unavailable ({error:#})"),
        }
    })?;
    check_panel_resize(window, cx).await?;
    check_theme_workflow(window, &output, cx).await?;
    crate::app::update_smoke::check(window, &output, cx).await?;
    check_preview_workflow(window, &output, cx).await?;
    check_shader_workflow(window, cx).await?;
    check_menu_bar(window, cx).await?;
    check_export_formats(window, cx).await?;
    let palette_key = platform_shortcut("cmd-k", "ctrl-k");
    keys(window, &[palette_key, palette_key], cx).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(
            !s.palette_open,
            "platform shortcut did not close the command palette"
        );
        Ok(())
    })??;
    keys(
        window,
        &[platform_shortcut("cmd-k", "ctrl-k"), "w", "i", "r", "e"],
        cx,
    )
    .await?;
    prepare_capture(window, cx).await?;
    window.update(cx, |s, w, _| -> Result<()> {
        ensure!(
            s.palette_open && s.palette_query == "wire",
            "command search leaked keys into editing"
        );
        let _ = capture_window(s, w, &output.join("commands.png"));
        Ok(())
    })??;
    keys(window, &["enter"], cx).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(
            s.settings.mode == RenderMode::Wireframe && !s.palette_open,
            "command palette did not execute selection"
        );
        Ok(())
    })??;
    check_shading_pie(window, &output, cx).await?;
    // A render must be presented throughout a 120 Hz input stream, even when
    // pointer events are newer than the most recently completed GPU sample.
    let (origin, yaw, mut surface) = window.update(cx, |s, _, _| {
        let b = s.bounds.get();
        (
            b.origin + point(b.size.width * 0.5, b.size.height * 0.5),
            s.scene.camera.yaw,
            s.frame.as_ref().unwrap().clone(),
        )
    })?;
    window.update(cx, |s, w, cx| {
        s.mouse_down(
            &MouseDownEvent {
                button: MouseButton::Middle,
                position: origin,
                ..Default::default()
            },
            w,
            cx,
        );
    })?;
    let mut presentations = 0;
    for index in 1..=80 {
        let position = origin + point(px(index as f32 * 0.7), px(0.));
        window.update(cx, |s, w, cx| {
            s.mouse_move(
                &MouseMoveEvent {
                    position,
                    pressed_button: Some(MouseButton::Middle),
                    ..Default::default()
                },
                w,
                cx,
            );
        })?;
        cx.background_executor()
            .timer(Duration::from_millis(8))
            .await;
        window.update(cx, |s, _, _| {
            if let Some(frame) = &s.frame
                && !frame.same_surface(&surface)
            {
                presentations += 1;
                surface = frame.clone();
            }
        })?;
    }
    window.update(cx, |s, _, _| s.navigation = None)?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(
            (s.scene.camera.yaw - yaw).abs() > 0.1,
            "native orbit events did not reach viewport"
        );
        Ok(())
    })??;
    ensure!(
        presentations >= 5,
        "continuous orbit starved GPU frame presentation ({presentations} frames)"
    );
    println!("continuous_navigation_presentations={presentations}");
    // Exercise high-resolution trackpad input through the viewport's handler.
    let before_trackpad = window.update(cx, |s, _, _| s.scene.camera)?;
    let mut trackpad_presentations = 0;
    for _ in 0..80 {
        window.update(cx, |s, _, cx| {
            s.scroll_wheel(
                &gpui::ScrollEvent {
                    position: origin,
                    delta: gpui::ScrollDelta::Pixels(point(px(0.7), px(0.15))),
                    ..Default::default()
                },
                cx,
            );
        })?;
        cx.background_executor()
            .timer(Duration::from_millis(8))
            .await;
        window.update(cx, |s, _, _| {
            if let Some(frame) = &s.frame
                && !frame.same_surface(&surface)
            {
                trackpad_presentations += 1;
                surface = frame.clone();
            }
        })?;
    }
    ensure!(
        trackpad_presentations >= 5,
        "trackpad orbit starved frame presentation"
    );
    println!("trackpad_navigation_presentations={trackpad_presentations}");
    settle(window, cx).await?;
    window.update(cx, |s, _, cx| -> Result<()> {
        ensure!(
            (s.scene.camera.yaw - before_trackpad.yaw).abs() > 0.1,
            "fractional trackpad input did not orbit"
        );
        ensure!(
            s.scene.camera.distance == before_trackpad.distance,
            "trackpad orbit unexpectedly zoomed"
        );
        let event = gpui::ScrollEvent {
            position: origin,
            delta: gpui::ScrollDelta::Pixels(point(px(12.), px(8.))),
            modifiers: gpui::Modifiers {
                shift: true,
                ..Default::default()
            },
            ..Default::default()
        };
        s.scroll_wheel(&event, cx);
        ensure!(
            s.scene.camera.target != before_trackpad.target,
            "trackpad pan did not move target"
        );
        let before = s.scene.camera;
        s.help_open = true;
        s.scroll_wheel(&event, cx);
        s.help_open = false;
        ensure!(
            s.scene.camera == before,
            "trackpad moved camera behind help overlay"
        );
        s.scroll_wheel(
            &gpui::ScrollEvent {
                modifiers: gpui::Modifiers {
                    control: true,
                    ..Default::default()
                },
                ..event
            },
            cx,
        );
        ensure!(
            s.scene.camera.distance < before.distance,
            "trackpad zoom did not dolly in"
        );
        Ok(())
    })??;
    window.update(cx, |s, _, cx| -> Result<()> {
        let before = s.scene.camera;
        s.magnify(point(px(-1.), px(-1.)), 0.1, cx);
        ensure!(
            s.scene.camera == before,
            "pinch outside viewport changed camera"
        );
        s.preview_open = true;
        s.magnify(origin, 0.1, cx);
        s.preview_open = false;
        ensure!(
            s.scene.camera == before,
            "pinch changed camera behind popup"
        );
        s.magnify(origin, 0.1, cx);
        ensure!(
            s.scene.camera.distance < before.distance,
            "spread gesture did not zoom in"
        );
        s.magnify(origin, -0.1, cx);
        ensure!(
            (s.scene.camera.distance - before.distance).abs() < 0.0001,
            "inverse pinch did not restore distance"
        );
        Ok(())
    })??;
    println!("trackpad_navigation_pass");
    check_modelling_workflow(window, cx).await?;
    check_precision_finishing_workflow(window, cx).await?;
    check_exchange_object_workflow(window, &output, cx).await?;
    check_numeric_entry_workflow(window, cx).await?;
    check_draw_workflow(window, cx).await?;
    check_cad_workflow(window, &output, cx).await?;
    crate::timeline::smoke::check_timeline_workflow(window, cx).await?;
    crate::cad_tools::smoke::check_cad_tools_workflow(window, cx).await?;
    crate::cad_tools::smoke::check_cad_tools_regressions(window, &output, cx).await?;
    crate::edit_tools::smoke::check_edit_tools_workflow(window, cx).await?;
    crate::sculpt::smoke::check_sculpt_workflow(window, cx).await?;
    keys(window, &["0"], cx).await?;
    let (id, before_x) = window.update(cx, |s, w, cx| {
        s.execute(Command::Add(Primitive::Cube), w, cx);
        let object = s.selected_object().unwrap();
        (object.id, object.transform.translation.x)
    })?;
    settle(window, cx).await?;
    keys(window, &["g", "z"], cx).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(
            s.shading_pie.is_none()
                && s.transform_drag
                    .as_ref()
                    .is_some_and(|drag| drag.constraint.axis == Some(2)),
            "Z opened shading instead of constraining the active transform"
        );
        Ok(())
    })??;
    keys(window, &["escape"], cx).await?;
    keys(window, &["g", "x", "2", "enter"], cx).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(
            (s.scene.object(id).unwrap().transform.translation.x - before_x - 2.).abs() < 0.001,
            "numeric constrained transform failed"
        );
        Ok(())
    })??;
    keys(window, &[platform_shortcut("cmd-z", "ctrl-z")], cx).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(
            (s.scene.object(id).unwrap().transform.translation.x - before_x).abs() < 0.001,
            "undo transform failed"
        );
        Ok(())
    })??;
    keys(
        window,
        &[
            platform_shortcut("cmd-shift-z", "ctrl-shift-z"),
            "g",
            "x",
            "4",
            "escape",
        ],
        cx,
    )
    .await?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(
            (s.scene.object(id).unwrap().transform.translation.x - before_x - 2.).abs() < 0.001,
            "redo / cancel transform failed"
        );
        Ok(())
    })??;
    // Exercise every component transform through real keyboard dispatch, including
    // repeated numeric updates, mode switching and history.
    for mode in [EditMode::Vertex, EditMode::Edge, EditMode::Face] {
        let (before, selected, transform) = window.update(cx, |s, w, cx| {
            s.execute(Command::SetEditMode(mode), w, cx);
            match mode {
                EditMode::Vertex => s.selected_vertex = Some(0),
                EditMode::Edge => s.selected_edge = Some([0, 1]),
                EditMode::Face => s.selected_face = Some(0),
                EditMode::Object => unreachable!(),
            }
            (
                s.scene.object_mesh(id).unwrap().clone(),
                s.component_vertices(),
                s.scene.object(id).unwrap().transform,
            )
        })?;
        keys(window, &["g", "x", ".", "2", "5", "enter"], cx).await?;
        window.update(cx, |s, _, _| -> Result<()> {
            ensure!(
                s.scene.object(id).unwrap().transform == transform,
                "component move changed object transform"
            );
            let mesh = s.scene.object_mesh(id).unwrap();
            for (i, p) in mesh.positions.iter().enumerate() {
                let delta = if selected.contains(&(i as u32)) {
                    glam::Vec3::X * 0.25
                } else {
                    glam::Vec3::ZERO
                };
                ensure!(
                    p.distance(before.positions[i] + delta) < 0.001,
                    "{mode:?} moved the wrong vertices"
                );
            }
            Ok(())
        })??;
        keys(window, &[platform_shortcut("cmd-z", "ctrl-z")], cx).await?;
        window.update(cx, |s, w, cx| -> Result<()> {
            ensure!(
                *s.scene.object_mesh(id).unwrap() == before,
                "component undo did not restore mesh"
            );
            // The mesh has the same faces, so they are still the ones chosen.
            ensure!(
                s.component_vertices() == selected,
                "undo changed the component selection"
            );
            s.execute(Command::ToggleEdit, w, cx);
            ensure!(
                s.edit_mode == EditMode::Object && !s.settings.edit_wireframe,
                "Object mode retained wireframe"
            );
            s.execute(Command::ToggleEdit, w, cx);
            ensure!(
                s.edit_mode == mode && s.settings.edit_wireframe,
                "Tab did not restore component mode"
            );
            Ok(())
        })??;
    }
    window.update(cx, |s, w, cx| {
        s.execute(Command::SetEditMode(EditMode::Object), w, cx)
    })?;
    keys(window, &["tab"], cx).await?;
    window.update(cx, |s, _, _| {
        s.selected_face = Some(0);
    })?;
    keys(window, &["e", ".", "3", "enter"], cx).await?;
    window.update(cx, |s, w, cx| -> Result<()> {
        ensure!(
            s.scene.object_mesh(id).unwrap().faces.len() == 10,
            "face extrusion did not add four side faces"
        );
        s.scene.validate()?;
        s.execute(Command::Undo, w, cx);
        s.execute(Command::Subdivide, w, cx);
        ensure!(
            s.scene.object_mesh(id).unwrap().faces.len() == 24,
            "subdivision did not create 24 faces"
        );
        s.begin_field(Field::Exposure, w, cx);
        Ok(())
    })??;
    keys(window, &["1", ".", "2", "5", "enter"], cx).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(
            s.scene.render.exposure == 1.25,
            "render exposure not persisted in scene"
        );
        Ok(())
    })??;
    window.update(cx, |s, w, cx| s.begin_field(Field::Name, w, cx))?;
    keys(window, &["z"], cx).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(
            s.shading_pie.is_none()
                && s.active_field
                    .as_ref()
                    .is_some_and(|(field, text)| *field == Field::Name && text == "z"),
            "typing Z in the name field opened shading or lost the character"
        );
        Ok(())
    })??;
    keys(window, &["escape"], cx).await?;
    window.update(cx, |s, w, cx| s.begin_field(Field::Name, w, cx))?;
    keys(window, &["h", "e", "r", "o", "enter"], cx).await?;
    window.update(cx, |s, w, cx| -> Result<()> {
        ensure!(
            s.selected_object().unwrap().name == "hero",
            "object rename input failed"
        );
        s.begin_field(Field::Color(0), w, cx);
        Ok(())
    })??;
    keys(window, &["0", ".", "5", "enter"], cx).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(
            (s.selected_object().unwrap().material.base_color.x - 0.214041).abs() < 0.0001,
            "sRGB field was not decoded into linear material color"
        );
        Ok(())
    })??;
    keys(window, &["7"], cx).await?;
    let scene_path = output.join("native-smoke.supersolid");
    let obj_path = output.join("native-smoke.obj");
    window.update(cx, |s, w, cx| -> Result<()> {
        s.scene.save(&scene_path)?;
        let loaded = Scene::load(&scene_path)?;
        ensure!(
            loaded.render.exposure == 1.25 && loaded.camera.orthographic,
            "project roundtrip lost settings"
        );
        s.scene.export_obj(&obj_path)?;
        s.execute(Command::Duplicate, w, cx);
        s.execute(Command::Delete, w, cx);
        s.execute(Command::Undo, w, cx);
        s.scene.validate()?;
        w.resize(size(px(1120.), px(760.)));
        Ok(())
    })??;
    settle(window, cx).await?;
    cx.background_executor()
        .timer(Duration::from_millis(180))
        .await;
    prepare_capture(window, cx).await?;
    window.update(cx, |s, w, _| -> Result<()> {
        ensure!(
            s.settings.width >= 100 && s.settings.height >= 100,
            "viewport collapsed on resize"
        );
        ensure!(
            s.bounds.get().size.width > px(100.),
            "viewport layout has no width"
        );
        println!(
            "resized_viewport={}x{}",
            s.settings.width, s.settings.height
        );
        let _ = capture_window(s, w, &output.join("workspace-small.png"));
        s.dirty = false;
        Ok(())
    })??;
    let async_path = output.join("async-save.supersolid");
    let count = window.update(cx, |s, w, cx| {
        let count = s.scene.objects.len();
        s.save_to(async_path.clone(), cx);
        s.execute(Command::Add(Primitive::Plane), w, cx);
        count
    })?;
    wait_for(window, cx, |s| s.status.starts_with("Project saved")).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(s.dirty, "async save cleared edits made while writing");
        ensure!(
            Scene::load(&async_path)?.objects.len() == count,
            "save did not use an immutable snapshot"
        );
        Ok(())
    })??;
    window.update(cx, |s, _, cx| s.save_to(async_path.clone(), cx))?;
    wait_for(window, cx, |s| !s.dirty).await?;
    window.update(cx, |s, w, cx| {
        s.open_from(scene_path.clone(), false, cx);
        s.execute(Command::Add(Primitive::Cube), w, cx);
    })?;
    wait_for(window, cx, |s| s.status.starts_with("Open skipped")).await?;
    window.update(cx, |s, _, cx| s.open_from(scene_path.clone(), false, cx))?;
    wait_for(window, cx, |s| s.status == "Project opened").await?;
    let import_count = window.update(cx, |s, _, cx| {
        let count = s.scene.objects.len();
        s.open_from(obj_path.clone(), true, cx);
        count
    })?;
    wait_for(window, cx, |s| s.status.starts_with("Imported ")).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(
            s.scene.objects.len() == import_count + 1,
            "background import did not add exactly one object"
        );
        s.scene.validate()
    })??;
    let async_obj = output.join("async-export.obj");
    window.update(cx, |s, _, cx| s.export_obj_to(async_obj.clone(), cx))?;
    wait_for(window, cx, |s| s.status.starts_with("OBJ exported")).await?;
    ensure!(
        std::fs::metadata(&async_obj)?.len() > 100,
        "background OBJ export is empty"
    );
    println!("background_documents=save_snapshot,dirty_guard,stale_open,open,import,export PASS");
    let png_path = output.join("async-render.png");
    let dimensions = window.update(cx, |s, w, cx| {
        s.settings.max_samples = 8;
        s.export_image_to(png_path.clone(), cx);
        s.execute(Command::Add(Primitive::Plane), w, cx);
        (s.settings.width, s.settings.height)
    })?;
    wait_for(window, cx, |s| s.status.starts_with("Image saved")).await?;
    ensure!(
        image::image_dimensions(&png_path)? == dimensions,
        "image export dimensions did not match the snapshot"
    );
    println!("background_image_export=PASS");
    if std::env::var_os("SUPERSOLID_SMOKE_DENOISE").is_some() {
        check_denoise_workflow(window, &output, cx).await?;
    }
    crate::app::agent_smoke::check(window, cx).await?;
    window.update(cx, |s, _, _| s.dirty = false)?;
    std::fs::write(
        output.join("native-smoke.txt"),
        format!(
            "PASS: real GPUI window; deterministic material preview; studio/world/contact lighting; preview numeric input without document or history mutation; valid/invalid/stale HDR loading; preview export with a 4096-sample path target; material-preview orbit; searchable command palette; four mode keyboard shortcuts and GPU frames; continuous orbit through pointer handlers at 8ms intervals ({presentations} frames presented); constrained numeric move; undo/redo; cancel; face extrusion; subdivision; numeric exposure; object rename; sRGB material input; exact top view; project/OBJ persistence; duplicate/delete/undo; resize; background save snapshot and dirty guard; stale-open rejection; background open/import/export; concurrent PNG export.\nPrecision: contextual units and arithmetic; dimensions; bevel including mirrored winding; triangulation and normals; framing and measurements; object scale/rotation/origin transactions; STL units, selected scope, immutable export, atomic import beside newer edits; exact clipboard input; Tab/Shift+Tab validation and minimal scrolling at minimum window size.\nRenderer: {device}. Native file-picker and OS pointer routing are separate manual checks.\n"
        ),
    )?;
    Ok(())
}

/// AppKit may suspend display-link ticks for a background smoke window. Ask its
/// own layer to display before capture, without activating or focusing the app.
#[cfg(target_os = "macos")]
pub(crate) async fn prepare_capture(window: WindowHandle<Studio>, cx: &mut AsyncApp) -> Result<()> {
    use objc2::{msg_send, runtime::AnyObject};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let handle: AnyWindowHandle = window.into();
    let view = handle.update(cx, |_, w, _| -> Result<*mut AnyObject> {
        let RawWindowHandle::AppKit(handle) = HasWindowHandle::window_handle(w)
            .map_err(|e| anyhow::anyhow!("window handle: {e:?}"))?
            .as_raw()
        else {
            anyhow::bail!("macOS window required");
        };
        w.refresh();
        Ok(handle.ns_view.as_ptr().cast())
    })??;
    // SAFETY: This foreground task is on AppKit's main thread. There is no await
    // between borrowing the live NSView and using it. Crucially the GPUI window
    // borrow has ended before displayIfNeeded calls back into GPUI to draw.
    unsafe {
        let layer: *mut AnyObject = msg_send![view, layer];
        let _: () = msg_send![layer, setNeedsDisplay];
        let _: () = msg_send![layer, displayIfNeeded];
    }
    cx.background_executor()
        .timer(Duration::from_millis(100))
        .await;
    Ok(())
}

/// Captures only this application's own window. Never requests screen recording access.
#[cfg(target_os = "macos")]
pub(crate) fn capture_window(
    _studio: &Studio,
    window: &gpui::Window,
    path: &std::path::Path,
) -> Result<()> {
    use core_graphics::{
        color_space::CGColorSpace,
        context::CGContext,
        geometry::{CGPoint, CGRect, CGSize},
        image::CGImageAlphaInfo,
        window::*,
    };
    use objc2::{msg_send, runtime::AnyObject};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let RawWindowHandle::AppKit(handle) = HasWindowHandle::window_handle(window)
        .map_err(|e| anyhow::anyhow!("window handle: {e:?}"))?
        .as_raw()
    else {
        anyhow::bail!("macOS window required");
    };
    // SAFETY: GPUI lends its live NSView on the main thread for this call. The
    // borrowed NSWindow remains alive throughout capture and is never released here.
    let number: i64 = unsafe {
        let view = handle.ns_view.as_ptr() as *mut AnyObject;
        let native: *mut AnyObject = msg_send![view, window];
        msg_send![native, windowNumber]
    };
    let null_rect = CGRect::new(
        &CGPoint::new(f64::INFINITY, f64::INFINITY),
        &CGSize::new(0., 0.),
    );
    let image = create_image(
        null_rect,
        kCGWindowListOptionIncludingWindow,
        number as u32,
        kCGWindowImageBoundsIgnoreFraming | kCGWindowImageBestResolution,
    )
    .ok_or_else(|| anyhow::anyhow!("window compositor did not provide an image"))?;
    let width = image.width();
    let height = image.height();
    let mut context = CGContext::create_bitmap_context(
        None,
        width,
        height,
        8,
        width * 4,
        &CGColorSpace::create_device_rgb(),
        CGImageAlphaInfo::CGImageAlphaPremultipliedLast as u32 | (4 << 12),
    );
    context.draw_image(
        CGRect::new(
            &CGPoint::new(0., 0.),
            &CGSize::new(width as f64, height as f64),
        ),
        &image,
    );
    image::save_buffer(
        path,
        context.data(),
        width as u32,
        height as u32,
        image::ColorType::Rgba8,
    )?;
    Ok(())
}

async fn check_shader_workflow(window: WindowHandle<Studio>, cx: &mut AsyncApp) -> Result<()> {
    let (before, history, dirty) = window.update(cx, |s, w, cx| {
        let before = s.scene.clone();
        let history = std::mem::take(&mut s.history);
        let dirty = s.dirty;
        s.execute(
            Command::SetShader(supersolid_core::ShaderKind::Glass),
            w,
            cx,
        );
        (before, history, dirty)
    })?;
    window.update(cx, |s, w, cx| -> Result<()> {
        ensure!(
            s.selected_object().unwrap().material.shader == supersolid_core::ShaderKind::Glass,
            "Glass shader was not selected"
        );
        s.execute(Command::Undo, w, cx);
        ensure!(s.scene == before, "Glass shader change was not undoable");
        s.execute(Command::EditShader, w, cx);
        Ok(())
    })??;
    let source = window.update(cx, |s, _, cx| {
        s.shader_editor.as_ref().unwrap().read(cx).text.clone()
    })?;
    cx.background_executor()
        .timer(Duration::from_millis(100))
        .await;
    keys(
        window,
        &[
            platform_shortcut("cmd-a", "ctrl-a"),
            "a",
            "enter",
            "b",
            "left",
            "delete",
            "tab",
            "x",
        ],
        cx,
    )
    .await?;
    window.update(cx, |s, _, cx| -> Result<()> {
        ensure!(
            s.shader_editor.as_ref().unwrap().read(cx).text == "a\n    x",
            "Shader multiline input/selection failed"
        );
        ensure!(s.scene == before, "Draft shader text modified the document");
        Ok(())
    })??;
    keys(
        window,
        &[
            platform_shortcut("cmd-z", "ctrl-z"),
            platform_shortcut("cmd-z", "ctrl-z"),
        ],
        cx,
    )
    .await?;
    window.update(cx, |s, _, cx| -> Result<()> {
        ensure!(
            s.shader_editor.as_ref().unwrap().read(cx).text == "a\n",
            "Shader undo affected scene history instead of text"
        );
        Ok(())
    })??;
    keys(
        window,
        &[
            platform_shortcut("cmd-shift-z", "ctrl-shift-z"),
            platform_shortcut("cmd-shift-z", "ctrl-shift-z"),
            platform_shortcut("cmd-enter", "ctrl-enter"),
        ],
        cx,
    )
    .await?;
    wait_for(window, cx, |s| !s.shader_compiling).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(s.scene == before, "Failed compilation changed the scene");
        ensure!(
            s.shader_message
                .as_ref()
                .is_some_and(|m| m.contains("Compilation failed")),
            "Missing shader compiler diagnostics"
        );
        Ok(())
    })??;
    keys(window, &[platform_shortcut("cmd-a", "ctrl-a")], cx).await?;
    window.update(cx, |s, w, cx| {
        let editor = s.shader_editor.as_ref().unwrap().clone();
        editor.update(cx, |editor, cx| {
            editor.replace_text_in_range(None, &source, w, cx)
        });
    })?;
    keys(window, &[platform_shortcut("cmd-enter", "ctrl-enter")], cx).await?;
    wait_for(window, cx, |s| !s.shader_compiling).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(
            s.selected_object().unwrap().material.shader == supersolid_core::ShaderKind::Custom,
            "Valid shader was not applied"
        );
        ensure!(
            s.shader_message
                .as_ref()
                .is_some_and(|m| m.starts_with("Compiled and applied")),
            "Valid shader did not compile"
        );
        Ok(())
    })??;
    keys(
        window,
        &["escape", platform_shortcut("cmd-z", "ctrl-z")],
        cx,
    )
    .await?;
    window.update(cx, |s, w, cx| -> Result<()> {
        ensure!(
            !s.code_editor_focused(w, cx),
            "Escape did not leave the shader editor"
        );
        ensure!(
            s.scene == before,
            "Applying shader code was not one undo transaction"
        );
        Ok(())
    })??;
    window.update(cx, |s, _, cx| {
        s.history = history;
        s.dirty = dirty;
        cx.notify();
    })?;
    settle(window, cx).await?;
    println!("shader_editor=multiline,local_undo,compiler_diagnostics,atomic_apply,scene_undo");
    Ok(())
}

/// A portable run still exercises the actual GPUI window and event handlers.
/// Frame captures are explicitly labelled because GPUI does not expose a portable
/// window screenshot API; compositor routing remains a platform manual check.
#[cfg(not(target_os = "macos"))]
pub(crate) async fn prepare_capture(window: WindowHandle<Studio>, cx: &mut AsyncApp) -> Result<()> {
    window.update(cx, |_, window, _| {
        // An obscured X11 window gets no frames; keep it on top so it draws.
        #[cfg(target_os = "linux")]
        if let Err(error) = crate::capture::raise_x11(window) {
            println!("window_raise_unavailable={error:#}");
        }
        window.refresh();
    })?;
    // Unoptimised builds can take most of 100 ms to draw one frame.
    cx.background_executor()
        .timer(Duration::from_millis(250))
        .await;
    Ok(())
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn capture_window(
    studio: &Studio,
    window: &gpui::Window,
    path: &std::path::Path,
) -> Result<()> {
    #[cfg(target_os = "linux")]
    match crate::capture::capture_x11(window, path) {
        Ok(()) => return Ok(()),
        Err(error) => println!("window_capture_unavailable={error:#}"),
    }
    #[cfg(not(target_os = "linux"))]
    let _ = window;
    let frame = studio
        .frame
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("no completed viewport frame"))?;
    let rgba = frame
        .rgba()
        .ok_or_else(|| anyhow::anyhow!("viewport frame has no portable pixels"))?;
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let path = path.with_file_name(format!("{stem}-viewport.png"));
    image::save_buffer(
        &path,
        rgba,
        frame.width(),
        frame.height(),
        image::ColorType::Rgba8,
    )?;
    println!(
        "viewport_capture={} (full-window capture needs macOS or an X11 session)",
        path.display()
    );
    Ok(())
}

async fn check_precision_finishing_workflow(
    window: WindowHandle<Studio>,
    cx: &mut AsyncApp,
) -> Result<()> {
    use glam::Vec3;
    let saved = window.update(cx, |s, _, cx| {
        let saved = (
            s.scene.clone(),
            std::mem::take(&mut s.history),
            s.selected,
            s.edit_mode,
            s.component_elements(),
            s.settings.clone(),
            s.tool,
            s.dirty,
            s.objects_selected.clone(),
            s.show_measurements,
        );
        s.scene = Scene::empty();
        s.selected = Some(s.scene.add(Primitive::Cube));
        s.objects_selected.clear();
        s.clear_components();
        s.edit_mode = EditMode::Object;
        s.settings.mode = RenderMode::Solid;
        s.invalidate(true, cx);
        saved
    })?;
    let before_invalid = window.update(cx, |s, _, _| s.scene.clone())?;
    preview_field(window, Field::Dimensions(0), "0mm", cx).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(
            s.scene == before_invalid && !s.history.can_undo() && s.active_field.is_some(),
            "Invalid dimension changed geometry/history or discarded editable input"
        );
        Ok(())
    })??;
    keys(window, &["escape"], cx).await?;
    preview_field(window, Field::Dimensions(0), "250mm", cx).await?;
    window.update(cx, |s, w, cx| -> Result<()> {
        let object = s.selected_object().unwrap();
        ensure!(
            (object.transform.scale.x - 0.125).abs() < 1e-6,
            "Dimension in millimetres was not applied exactly"
        );
        ensure!(
            (s.selection_dimensions().unwrap().x - 0.25).abs() < 1e-6,
            "World measurement did not update after an exact dimension edit"
        );
        s.execute(Command::Undo, w, cx);
        ensure!(
            (s.selected_object().unwrap().transform.scale.x - 1.).abs() < 1e-6,
            "Dimensions did not undo in one step"
        );
        ensure!(
            (s.selection_dimensions().unwrap().x - 2.).abs() < 1e-6,
            "World measurement retained stale dimensions after undo"
        );
        Ok(())
    })??;
    preview_field(window, Field::Translation(0), "1/8in", cx).await?;
    window.update(cx, |s, w, cx| -> Result<()> {
        ensure!(
            (s.selected_object().unwrap().transform.translation.x - 0.003175).abs() < 1e-7,
            "Fractional inch expression failed in inspector"
        );
        s.execute(Command::Undo, w, cx);
        Ok(())
    })??;
    keys(
        window,
        &["g", "x", "cmd-c", "cmd-z", "2", "5", "m", "m", "enter"],
        cx,
    )
    .await?;
    window.update(cx, |s, w, cx| -> Result<()> {
        ensure!(
            (s.selected_object().unwrap().transform.translation.x - 0.025).abs() < 1e-6,
            "Modal transform did not accept distance units"
        );
        s.execute(Command::Undo, w, cx);
        Ok(())
    })??;
    keys(window, &["r", "z", "1", "r", "a", "d", "enter"], cx).await?;
    window.update(cx, |s, w, cx| -> Result<()> {
        ensure!(
            (s.selected_object().unwrap().transform.rotation.z - 1.).abs() < 1e-5,
            "Modal rotation did not accept radians"
        );
        s.execute(Command::Undo, w, cx);
        Ok(())
    })??;
    let original = window.update(cx, |s, _, _| s.scene.clone())?;
    // ⌘B in Object mode adds a Bevel modifier (covered by the edit tools
    // walk); the destructive chamfer runs from its menu command.
    window.update(cx, |s, w, cx| s.execute(Command::Bevel, w, cx))?;
    keys(window, &["5", "0", "m", "m", "enter"], cx).await?;
    window.update(cx, |s, w, cx| -> Result<()> {
        ensure!(s.transform_drag.is_none(), "Valid bevel remained modal");
        let faces = s.selected_object().unwrap().mesh.faces.len();
        ensure!(
            faces == 26,
            "Cube bevel topology is incorrect: {faces} faces, status {:?}",
            s.status
        );
        s.scene.validate()?;
        s.execute(Command::Undo, w, cx);
        ensure!(s.scene == original, "Bevel did not undo as one transaction");
        s.execute(Command::Redo, w, cx);
        ensure!(
            s.selected_object().unwrap().mesh.faces.len() == 26,
            "Bevel redo failed"
        );
        s.execute(Command::Undo, w, cx);
        Ok(())
    })??;
    window.update(cx, |s, _, cx| {
        s.scene
            .object_mut(s.selected.unwrap())
            .unwrap()
            .transform
            .scale
            .x = -1.;
        s.invalidate(true, cx);
    })?;
    window.update(cx, |s, w, cx| s.execute(Command::Bevel, w, cx))?;
    keys(window, &["5", "0", "m", "m", "enter"], cx).await?;
    window.update(cx, |s, w, cx| -> Result<()> {
        let mesh = s.scene.object_mesh(s.selected.unwrap()).unwrap();
        ensure!(
            mesh.faces.len() == 26
                && mesh.faces.iter().enumerate().all(|(index, face)| {
                    let center = face
                        .iter()
                        .map(|&vertex| mesh.positions[vertex as usize])
                        .sum::<Vec3>()
                        / face.len() as f32;
                    mesh.face_normal(index).dot(center) > 0.
                }),
            "Mirrored bevel inverted local winding and rendered surface normals"
        );
        s.execute(Command::Undo, w, cx);
        s.scene
            .object_mut(s.selected.unwrap())
            .unwrap()
            .transform
            .scale
            .x = 1.;
        s.invalidate(true, cx);
        ensure!(
            s.scene == original,
            "Mirrored bevel undo lost the source geometry"
        );
        Ok(())
    })??;
    window.update(cx, |s, w, cx| s.execute(Command::Bevel, w, cx))?;
    keys(window, &["9", "9", "m", "enter"], cx).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(s.transform_drag.is_some(), "Oversized bevel was committed");
        ensure!(s.scene == original, "Rejected bevel changed the scene");
        Ok(())
    })??;
    keys(window, &["escape"], cx).await?;
    window.update(cx, |s, w, cx| -> Result<()> {
        ensure!(
            s.scene == original,
            "Bevel cancellation failed to restore original"
        );
        s.execute(Command::SetEditMode(EditMode::Face), w, cx);
        s.set_components(
            [supersolid_core::MeshElement::Face(0)]
                .into_iter()
                .collect(),
        );
        s.execute(Command::Triangulate, w, cx);
        ensure!(
            s.selected_object().unwrap().mesh.faces.len() == 7 && s.component_elements().len() == 2,
            "Triangulation failed to preserve selected replacement faces"
        );
        s.execute(Command::Undo, w, cx);
        s.set_components(
            [supersolid_core::MeshElement::Face(0)]
                .into_iter()
                .collect(),
        );
        let before = s.selected_object().unwrap().mesh.face_normal(0);
        s.execute(Command::FlipNormals, w, cx);
        ensure!(
            s.selected_object().unwrap().mesh.face_normal(0).dot(before) < -0.99,
            "Flip normals did not reverse selected face"
        );
        s.execute(Command::RecalculateNormals, w, cx);
        ensure!(
            s.selected_object().unwrap().mesh.face_normal(0).dot(before) > 0.99,
            "Normals repair did not orient cube outward"
        );
        s.execute(Command::SetEditMode(EditMode::Object), w, cx);
        s.execute(Command::Triangulate, w, cx);
        ensure!(
            s.component_elements().is_empty(),
            "Object triangulation retained stale component selections"
        );
        s.execute(Command::Undo, w, cx);
        let hidden = s.scene.add(Primitive::Cube);
        s.scene.object_mut(hidden).unwrap().transform.translation = Vec3::splat(10000.);
        s.scene.object_mut(hidden).unwrap().visible = false;
        s.execute(Command::FrameAll, w, cx);
        ensure!(
            s.scene.camera.target.length() < 1e-4 && s.scene.camera.distance < 20.,
            "Frame all included hidden geometry"
        );
        Ok(())
    })??;
    keys(window, &["alt-1"], cx).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(
            (s.scene.camera.yaw - std::f32::consts::PI).abs() < 1e-5,
            "Back view shortcut failed"
        );
        ensure!(
            (s.selection_dimensions().unwrap() - Vec3::splat(2.)).length() < 1e-5,
            "Camera changes altered world dimensions"
        );
        Ok(())
    })??;
    keys(window, &["alt-7"], cx).await?;
    window.update(cx, |s, w, cx| -> Result<()> {
        ensure!(
            (s.scene.camera.pitch + std::f32::consts::FRAC_PI_2).abs() < 1e-5,
            "Bottom view shortcut failed"
        );
        let scene = s.scene.clone();
        let samples = s.samples;
        let dirty = s.dirty;
        let frame = s.frame_image.clone();
        let enabled = s.show_measurements;
        s.execute(Command::ToggleMeasurements, w, cx);
        ensure!(
            s.show_measurements != enabled
                && s.scene == scene
                && s.samples == samples
                && s.dirty == dirty,
            "Measurement overlay mutated the document or reset rendering"
        );
        ensure!(
            match (&frame, &s.frame_image) {
                (Some(a), Some(b)) => std::sync::Arc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            },
            "Measurements replaced the rendered frame"
        );
        Ok(())
    })??;
    // Let the real GPUI overlay paint once before restoring the prior document.
    cx.background_executor()
        .timer(Duration::from_millis(120))
        .await;
    window.update(cx, |s, _, cx| {
        s.scene = saved.0;
        s.history = saved.1;
        s.selected = saved.2;
        s.edit_mode = saved.3;
        s.set_components(saved.4);
        s.settings = saved.5;
        s.tool = saved.6;
        s.dirty = saved.7;
        s.objects_selected = saved.8;
        s.show_measurements = saved.9;
        s.active_field = None;
        s.invalidate(true, cx);
    })?;
    println!(
        "precision_finishing=units,dimensions,bevel,undo,redo,cancel,triangulate,normals,views,measurements PASS"
    );
    Ok(())
}

async fn check_numeric_entry_workflow(
    window: WindowHandle<Studio>,
    cx: &mut AsyncApp,
) -> Result<()> {
    let saved = window.update(cx, |s, w, cx| {
        let saved = (
            s.scene.clone(),
            std::mem::take(&mut s.history),
            s.selected,
            s.edit_mode,
            s.component_elements(),
            s.settings.clone(),
            s.tool,
            s.dirty,
            s.objects_selected.clone(),
            cx.read_from_clipboard(),
        );
        s.scene = Scene::empty();
        s.selected = Some(s.scene.add(Primitive::Cube));
        s.objects_selected.clear();
        s.clear_components();
        s.edit_mode = EditMode::Object;
        s.settings.mode = RenderMode::Solid;
        s.active_field = None;
        s.invalidate(true, cx);
        s.begin_field(Field::Translation(0), w, cx);
        cx.write_to_clipboard(gpui::ClipboardItem::new_string("1/8in".into()));
        saved
    })?;
    keys(window, &["cmd-v", "cmd-c", "cmd-a", "tab"], cx).await?;
    window.update(cx, |s, w, cx| -> Result<()> {
        ensure!(
            cx.read_from_clipboard()
                .and_then(|item| item.text())
                .as_deref()
                == Some("1/8in"),
            "Copy did not preserve the exact inspector expression"
        );
        ensure!(
            s.field_is_active(Field::Translation(1))
                && (s.selected_object().unwrap().transform.translation.x - 0.003175).abs() < 1e-7,
            "Tab failed to commit a changed expression after Select All"
        );
        s.execute(Command::Undo, w, cx);
        ensure!(
            s.selected_object().unwrap().transform.translation.x == 0. && !s.history.can_undo(),
            "Inspector Tab did not create exactly one undo step"
        );
        s.begin_field(Field::Rotation(0), w, cx);
        Ok(())
    })??;
    keys(window, &["cmd-a", "tab", "shift-tab"], cx).await?;
    window.update(cx, |s, w, cx| -> Result<()> {
        ensure!(
            s.field_is_active(Field::Rotation(0)) && !s.history.can_undo(),
            "Untouched Tab/Shift+Tab created history or navigated incorrectly"
        );
        s.begin_field(Field::Scale(0), w, cx);
        cx.write_to_clipboard(gpui::ClipboardItem::new_string("0".into()));
        Ok(())
    })??;
    keys(window, &["cmd-v", "tab", "shift-tab"], cx).await?;
    window.update(cx, |s, _, cx| -> Result<()> {
        ensure!(
            s.field_is_active(Field::Scale(0))
                && s.field_value(Field::Scale(0)) == "0"
                && s.selected_object().unwrap().transform.scale.x == 1.
                && !s.history.can_undo(),
            "Invalid Tab lost editable input, advanced focus or changed history"
        );
        cx.write_to_clipboard(gpui::ClipboardItem::new_string("2".into()));
        Ok(())
    })??;
    keys(window, &["cmd-a", "cmd-v", "shift-tab"], cx).await?;
    window.update(cx, |s, w, cx| -> Result<()> {
        ensure!(
            s.field_is_active(Field::Rotation(2))
                && s.selected_object().unwrap().transform.scale.x == 2.,
            "Shift+Tab did not commit corrected scale and focus the preceding field"
        );
        s.execute(Command::Undo, w, cx);
        ensure!(
            !s.history.can_undo(),
            "Corrected inspector input committed more than once"
        );
        s.begin_field(Field::Name, w, cx);
        cx.write_to_clipboard(gpui::ClipboardItem::new_string("x".repeat(129)));
        Ok(())
    })??;
    keys(window, &["cmd-v"], cx).await?;
    window.update(cx, |s, _, cx| -> Result<()> {
        ensure!(
            s.field_value(Field::Name) == "Cube" && s.field_selection_active(Field::Name),
            "Oversized replacement paste cleared the original text or selection"
        );
        cx.write_to_clipboard(gpui::ClipboardItem::new_string("é".repeat(64)));
        Ok(())
    })??;
    keys(window, &["cmd-v"], cx).await?;
    window.update(cx, |s, _, cx| -> Result<()> {
        ensure!(
            s.field_value(Field::Name) == "é".repeat(64),
            "128-byte Unicode paste was not retained exactly"
        );
        cx.write_to_clipboard(gpui::ClipboardItem::new_string("a".into()));
        Ok(())
    })??;
    keys(window, &["cmd-v", "cmd-c"], cx).await?;
    window.update(cx, |s, _, cx| -> Result<()> {
        ensure!(
            s.field_value(Field::Name) == "é".repeat(64)
                && cx.read_from_clipboard().and_then(|item| item.text()) == Some("é".repeat(64)),
            "Oversized append truncated UTF-8 text or copy changed it"
        );
        Ok(())
    })??;
    keys(window, &["escape"], cx).await?;
    window.update(cx, |s, w, cx| {
        s.begin_field(Field::Translation(0), w, cx);
        cx.write_to_clipboard(gpui::ClipboardItem::new_string("1m;\n2m".into()));
    })?;
    keys(window, &["cmd-v"], cx).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(
            s.field_value(Field::Translation(0)) == "0"
                && s.field_selection_active(Field::Translation(0)),
            "Partially invalid paste mutated the selected expression"
        );
        Ok(())
    })??;
    keys(window, &["2", "cmd-a", "delete"], cx).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(
            s.field_value(Field::Translation(0)).is_empty()
                && !s.field_selection_active(Field::Translation(0)),
            "Delete did not remove and clear the whole-text selection"
        );
        Ok(())
    })??;
    keys(window, &["escape"], cx).await?;
    window.update(cx, |s, w, cx| {
        let id = s.selected.unwrap();
        s.scene.object_material_mut(id).unwrap().specular_roughness = 1.;
        s.invalidate(true, cx);
        s.begin_field(material_field(MaterialProp::Roughness), w, cx);
        cx.write_to_clipboard(gpui::ClipboardItem::new_string("2".into()));
    })?;
    keys(window, &["cmd-v", "tab"], cx).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(
            s.field_is_active(material_field(MaterialProp::Anisotropy))
                && !s.history.can_undo()
                && s.selected_object().unwrap().material.specular_roughness == 1.,
            "A clamped no-op edit created an undo step or prevented Tab navigation"
        );
        Ok(())
    })??;
    keys(window, &["escape", "g", "x"], cx).await?;
    window.update(cx, |_, _, cx| {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string("25mm".into()))
    })?;
    keys(window, &["cmd-v", "cmd-c"], cx).await?;
    window.update(cx, |s, _, cx| -> Result<()> {
        ensure!(
            (s.selected_object().unwrap().transform.translation.x - 0.025).abs() < 1e-7
                && cx
                    .read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref()
                    == Some("25mm"),
            "Modal paste/copy did not preserve and preview the exact expression"
        );
        cx.write_to_clipboard(gpui::ClipboardItem::new_string("+5mm".into()));
        Ok(())
    })??;
    keys(window, &["cmd-v"], cx).await?;
    window.update(cx, |s, _, cx| -> Result<()> {
        ensure!(
            s.transform_drag.as_ref().unwrap().numeric == "25mm+5mm"
                && (s.selected_object().unwrap().transform.translation.x - 0.03).abs() < 1e-7,
            "Modal paste without selection failed to append"
        );
        cx.write_to_clipboard(gpui::ClipboardItem::new_string("1/8in".into()));
        Ok(())
    })??;
    keys(window, &["cmd-a", "cmd-v", "enter"], cx).await?;
    window.update(cx, |s, w, cx| -> Result<()> {
        ensure!(
            s.transform_drag.is_none()
                && (s.selected_object().unwrap().transform.translation.x - 0.003175).abs() < 1e-7,
            "Modal Select All/paste did not replace and commit the expression"
        );
        s.execute(Command::Undo, w, cx);
        ensure!(
            !s.history.can_undo(),
            "Modal text editing created more than one undo checkpoint"
        );
        cx.write_to_clipboard(gpui::ClipboardItem::new_string("1".repeat(129)));
        Ok(())
    })??;
    keys(window, &["g", "x", "2", "cmd-a", "cmd-v"], cx).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        let drag = s.transform_drag.as_ref().unwrap();
        ensure!(
            drag.numeric == "2" && drag.numeric_replace,
            "Oversized modal paste lost the previous expression or selection"
        );
        Ok(())
    })??;
    keys(window, &["delete"], cx).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        let drag = s.transform_drag.as_ref().unwrap();
        ensure!(
            drag.numeric.is_empty() && !drag.numeric_replace,
            "Modal Delete did not clear text and selection together"
        );
        Ok(())
    })??;
    keys(window, &["escape"], cx).await?;
    let original_size = window.update(cx, |s, w, cx| {
        let original = w.viewport_size();
        w.resize(size(px(1000.), px(650.)));
        s.begin_field(Field::Name, w, cx);
        original
    })?;
    keys(window, &["tab"], cx).await?;
    wait_for(window, cx, |s| {
        s.field_is_active(Field::Translation(0))
            && s.panels.active_field_is_visible(Field::Translation(0))
    })
    .await?;
    let visible_offset = window.update(cx, |s, _, _| s.panels.inspector_scroll_offset())?;
    keys(window, &["tab"], cx).await?;
    wait_for(window, cx, |s| {
        s.panels.active_field_is_visible(Field::Translation(1))
    })
    .await?;
    cx.background_executor()
        .timer(Duration::from_millis(80))
        .await;
    window.update(cx, |s, w, cx| -> Result<()> {
        ensure!(
            s.panels.inspector_scroll_offset() == visible_offset,
            "Tab unnecessarily scrolled an already-visible inspector field"
        );
        s.begin_field(material_field(MaterialProp::Metalness), w, cx);
        Ok(())
    })??;
    keys(window, &["tab"], cx).await?;
    wait_for(window, cx, |s| {
        let roughness = material_field(MaterialProp::Roughness);
        s.field_is_active(roughness) && s.panels.active_field_is_visible(roughness)
    })
    .await?;
    window.update(cx, |s, w, cx| -> Result<()> {
        ensure!(
            s.panels.tab == crate::ui::InspectorTab::Material,
            "Editing a material value did not show the Material page"
        );
        s.begin_field(Field::Name, w, cx);
        Ok(())
    })??;
    keys(window, &["shift-tab"], cx).await?;
    wait_for(window, cx, |s| {
        s.field_is_active(Field::Dimensions(2))
            && s.panels.active_field_is_visible(Field::Dimensions(2))
    })
    .await?;
    let settled_offset = window.update(cx, |s, w, cx| {
        s.begin_field(Field::Name, w, cx);
        s.panels.inspector_scroll_offset()
    })?;
    let handle: AnyWindowHandle = window.into();
    handle.update(cx, |_, w, cx| -> Result<()> {
        // Both focus changes occur before layout. The older pending reveal must
        // not move the inspector after focus has returned to the fixed name row.
        for key in ["shift-tab", "tab"] {
            w.dispatch_keystroke(Keystroke::parse(key)?, cx);
        }
        Ok(())
    })??;
    cx.background_executor()
        .timer(Duration::from_millis(120))
        .await;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(
            s.field_is_active(Field::Name) && s.panels.inspector_scroll_offset() == settled_offset,
            "A stale Tab callback scrolled after focus moved elsewhere"
        );
        ensure!(
            !s.history.can_undo(),
            "Field navigation created an undo checkpoint"
        );
        Ok(())
    })??;
    keys(window, &["escape"], cx).await?;
    window.update(cx, |s, w, cx| {
        w.resize(original_size);
        s.scene = saved.0;
        s.history = saved.1;
        s.selected = saved.2;
        s.edit_mode = saved.3;
        s.set_components(saved.4);
        s.settings = saved.5;
        s.tool = saved.6;
        s.dirty = saved.7;
        s.objects_selected = saved.8;
        cx.write_to_clipboard(
            saved
                .9
                .unwrap_or_else(|| gpui::ClipboardItem::new_string(String::new())),
        );
        s.invalidate(true, cx);
    })?;
    println!(
        "numeric_entry=clipboard,select_all,tab,shift_tab,invalid,noop,limits,unicode,modal_paste,minimal_scroll,stale_focus PASS"
    );
    Ok(())
}

async fn check_exchange_object_workflow(
    window: WindowHandle<Studio>,
    output: &std::path::Path,
    cx: &mut AsyncApp,
) -> Result<()> {
    use crate::exchange::{StlDirection, StlUnit};
    use glam::Vec3;
    let saved = window.update(cx, |s, _, cx| {
        let saved = (
            s.scene.clone(),
            std::mem::take(&mut s.history),
            s.selected,
            s.edit_mode,
            s.component_elements(),
            s.settings.clone(),
            s.tool,
            s.dirty,
            s.objects_selected.clone(),
            s.stl_unit,
        );
        s.scene = Scene::empty();
        let id = s.scene.add(Primitive::Cube);
        s.selected = Some(id);
        s.objects_selected.clear();
        s.clear_components();
        s.active_field = None;
        s.edit_mode = EditMode::Object;
        s.settings.mode = RenderMode::Solid;
        let object = s.scene.object_mut(id).unwrap();
        object.transform.translation = Vec3::new(1., 2., 3.);
        object.transform.rotation = Vec3::new(0.2, 0.4, -0.1);
        object.transform.scale = Vec3::new(-2., 3., 0.5);
        for point in &mut s.scene.object_mesh_mut(id).unwrap().positions {
            *point += Vec3::new(3., -2., 1.);
        }
        s.invalidate(true, cx);
        saved
    })?;
    window.update(cx, |s, w, cx| -> Result<()> {
        let original = s.scene.clone();
        let id = s.selected.unwrap();
        let original_dimensions = s.selection_dimensions().unwrap();
        let world_positions = |scene: &Scene| {
            let transform = scene.world_transform(id).unwrap();
            scene
                .object_mesh(id)
                .unwrap()
                .positions
                .iter()
                .map(|&point| transform.transform_point3(point))
                .collect::<Vec<_>>()
        };
        let expected = world_positions(&original);
        for command in [
            Command::ApplyScale,
            Command::ApplyRotationScale,
            Command::CenterOrigin,
        ] {
            s.execute(command, w, cx);
            ensure!(
                s.scene != original && s.history.can_undo(),
                "Object utility was not a document transaction"
            );
            ensure!(
                world_positions(&s.scene)
                    .iter()
                    .zip(&expected)
                    .all(|(a, b)| a.distance(*b) < 1e-4),
                "Object utility moved world geometry"
            );
            ensure!(
                s.selection_dimensions()
                    .unwrap()
                    .distance(original_dimensions)
                    < 1e-4,
                "Object utility left stale measurements"
            );
            if command != Command::CenterOrigin {
                ensure!(
                    s.selected_object().unwrap().transform.scale == Vec3::ONE,
                    "Apply scale kept local scale"
                );
            }
            if command == Command::ApplyRotationScale {
                ensure!(
                    s.selected_object().unwrap().transform.rotation == Vec3::ZERO,
                    "Apply rotation kept local rotation"
                );
                let applied = s.scene.clone();
                s.execute(Command::ApplyScale, w, cx);
                ensure!(s.scene == applied, "No-op apply scale changed the document");
            }
            let edited = s.scene.clone();
            s.execute(Command::Undo, w, cx);
            ensure!(
                s.scene == original,
                "Object utility did not undo in one step"
            );
            s.execute(Command::Redo, w, cx);
            ensure!(s.scene == edited, "Object utility redo changed its result");
            s.execute(Command::Undo, w, cx);
        }
        s.execute(Command::SetEditMode(EditMode::Face), w, cx);
        s.execute(Command::ApplyScale, w, cx);
        ensure!(
            s.scene == original,
            "Object utility bypassed component-mode guard"
        );
        s.execute(Command::SetEditMode(EditMode::Object), w, cx);
        s.scene = Scene::empty();
        let id = s.scene.add(Primitive::Cube);
        s.scene.object_mut(id).unwrap().transform.scale = Vec3::new(0.06, 0.04, 0.01);
        let other = s.scene.add(Primitive::Cube);
        s.scene.object_mut(other).unwrap().transform.translation.x = 10.;
        s.selected = Some(id);
        s.history = supersolid_core::History::default();
        s.dirty = false;
        s.invalidate(true, cx);
        s.execute(Command::ExportStl, w, cx);
        ensure!(
            s.stl_dialog.is_some_and(
                |dialog| dialog.direction == StlDirection::Export && dialog.selected_only
            ),
            "STL export did not default to selection"
        );
        Ok(())
    })??;
    let modal_scene = window.update(cx, |s, _, _| s.scene.clone())?;
    keys(window, &["g", "cmd-z", "right", "tab"], cx).await?;
    window.update(cx, |s, w, cx| -> Result<()> {
        let options = s.stl_dialog.unwrap();
        let selected = s.selected_ids();
        let last_mouse = s.last_mouse;
        let pointer = s.bounds.get().origin + point(px(40.), px(40.));
        for button in [MouseButton::Left, MouseButton::Middle] {
            s.mouse_down(
                &MouseDownEvent {
                    button,
                    position: pointer,
                    ..Default::default()
                },
                w,
                cx,
            );
        }
        s.mouse_move(
            &MouseMoveEvent {
                position: pointer + point(px(40.), px(20.)),
                pressed_button: Some(MouseButton::Middle),
                ..Default::default()
            },
            w,
            cx,
        );
        ensure!(
            s.selected_ids() == selected && s.navigation.is_none() && s.last_mouse == last_mouse,
            "STL options leaked pointer input to selection or viewport navigation"
        );
        ensure!(
            s.scene == modal_scene && s.transform_drag.is_none(),
            "STL options leaked shortcuts to editing"
        );
        ensure!(
            options.unit == StlUnit::Centimetres && !options.selected_only,
            "STL options keyboard navigation failed"
        );
        Ok(())
    })??;
    settle(window, cx).await?;
    prepare_capture(window, cx).await?;
    window.update(cx, |s, w, _| {
        capture_window(s, w, &output.join("stl-exchange.png"))
    })??;
    keys(window, &["escape"], cx).await?;
    let exported = output.join("precision-part-mm.stl");
    window.update(cx, |s, _, cx| {
        s.export_stl_to(
            exported.clone(),
            StlUnit::Millimetres,
            Some(s.selected_ids()),
            cx,
        );
        // A real document edit must not strand the snapshot export's completion.
        s.scene
            .object_mut(s.selected.unwrap())
            .unwrap()
            .transform
            .translation
            .x = 2.;
        s.dirty = true;
        s.invalidate(true, cx);
    })?;
    wait_for(window, cx, |s| s.status.starts_with("STL exported")).await?;
    let mut round_trip = Scene::empty();
    let imported = round_trip.import_stl(&exported, StlUnit::Millimetres.metres())?;
    let positions = &round_trip.object_mesh(imported).unwrap().positions;
    let low = positions
        .iter()
        .copied()
        .fold(Vec3::splat(f32::INFINITY), Vec3::min);
    let high = positions
        .iter()
        .copied()
        .fold(Vec3::splat(f32::NEG_INFINITY), Vec3::max);
    ensure!(
        (high - low).distance(Vec3::new(0.12, 0.08, 0.02)) < 1e-6 && (high + low).length() < 1e-6,
        "STL export lost units, selected scope, or the original snapshot"
    );
    let before_import = window.update(cx, |s, _, _| s.scene.clone())?;
    window.update(cx, |s, _, cx| {
        s.open_stl_from(exported.clone(), StlUnit::Millimetres, cx)
    })?;
    wait_for(window, cx, |s| s.status.starts_with("Imported")).await?;
    window.update(cx, |s, w, cx| -> Result<()> {
        ensure!(
            s.scene.objects.len() == before_import.objects.len() + 1 && s.history.can_undo(),
            "STL import did not add one undoable mesh"
        );
        ensure!(
            s.selection_dimensions()
                .unwrap()
                .distance(Vec3::new(0.12, 0.08, 0.02))
                < 1e-6,
            "STL import lost millimetre dimensions"
        );
        s.execute(Command::Undo, w, cx);
        ensure!(
            s.scene == before_import,
            "STL import did not undo atomically"
        );
        Ok(())
    })??;
    let bad_path = output.join("invalid.stl");
    std::fs::write(
        &bad_path,
        b"solid broken\nfacet normal 0 0 1\nendsolid broken",
    )?;
    let invalid_before = window.update(cx, |s, _, _| (s.scene.clone(), s.history.can_redo()))?;
    window.update(cx, |s, _, cx| {
        s.open_stl_from(bad_path, StlUnit::Millimetres, cx)
    })?;
    wait_for(window, cx, |s| s.status.starts_with("Import failed:")).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(
            s.scene == invalid_before.0 && s.history.can_redo() == invalid_before.1,
            "Failed STL import changed geometry or history"
        );
        Ok(())
    })??;
    window.update(cx, |s, _, cx| {
        s.open_stl_from(exported, StlUnit::Millimetres, cx);
        // Undoing the import above left nothing selected.
        let first = s.scene.objects[0].id;
        s.scene.object_mut(first).unwrap().transform.translation.y += 1.;
        s.invalidate(true, cx);
    })?;
    let changed = window.update(cx, |s, _, _| s.scene.clone())?;
    wait_for(window, cx, |s| s.status.starts_with("Imported")).await?;
    window.update(cx, |s, _, cx| -> Result<()> {
        ensure!(
            changed
                .objects
                .iter()
                .all(|object| s.scene.object(object.id) == Some(object)),
            "STL import replaced a newer edit"
        );
        ensure!(
            s.scene.objects.len() == changed.objects.len() + 1,
            "STL import was lost to a newer edit"
        );
        s.scene = saved.0;
        s.history = saved.1;
        s.selected = saved.2;
        s.edit_mode = saved.3;
        s.set_components(saved.4);
        s.settings = saved.5;
        s.tool = saved.6;
        s.dirty = saved.7;
        s.objects_selected = saved.8;
        s.stl_unit = saved.9;
        s.stl_dialog = None;
        s.active_field = None;
        s.invalidate(true, cx);
        Ok(())
    })??;
    println!(
        "exchange_object=apply_scale,apply_rotation,origin,undo,redo,stl_units,scope,snapshot,import,rollback,keeps_newer_edits PASS"
    );
    Ok(())
}

async fn check_modelling_workflow(window: WindowHandle<Studio>, cx: &mut AsyncApp) -> Result<()> {
    use crate::app::Tool;
    use glam::Vec3;
    let saved = window.update(cx, |s, w, cx| -> Result<_> {
        let saved = (
            s.scene.clone(),
            std::mem::take(&mut s.history),
            s.selected,
            s.edit_mode,
            s.component_elements(),
            s.settings.clone(),
            s.tool,
            s.dirty,
            s.objects_selected.clone(),
        );
        s.scene = Scene::empty();
        s.objects_selected.clear();
        s.selected = Some(s.scene.add(Primitive::Cube));
        s.clear_components();
        s.scene.camera.target = Vec3::ZERO;
        s.scene.camera.yaw = 0.;
        s.scene.camera.pitch = 0.;
        s.scene.camera.distance = 6.;
        s.scene.camera.orthographic = true;
        s.settings.mode = RenderMode::Solid;
        s.tool = Tool::Select;
        s.invalidate(true, cx);
        s.execute(Command::SetEditMode(EditMode::Vertex), w, cx);
        let ray = supersolid_core::Ray {
            origin: Vec3::Z * 3.,
            direction: Vec3::NEG_Z,
        };
        ensure!(
            s.visibility_query().occludes(ray, 2.5),
            "Initial visibility query missed the cube"
        );
        let camera = s.scene.camera;
        s.scene.camera.orbit(Vec2::new(1., 0.));
        s.invalidate(false, cx);
        ensure!(
            s.surface_query.get().is_some(),
            "Camera navigation discarded unchanged visibility geometry"
        );
        s.scene.camera = camera;
        let cube = s.selected.unwrap();
        s.execute(Command::ToggleVisible(cube), w, cx);
        ensure!(
            s.surface_query.get().is_none() && !s.visibility_query().occludes(ray, 2.5),
            "Hiding an object kept stale visibility geometry"
        );
        s.execute(Command::Undo, w, cx);
        ensure!(
            s.surface_query.get().is_none() && s.visibility_query().occludes(ray, 2.5),
            "Undo failed to rebuild visibility geometry"
        );
        s.execute(Command::Redo, w, cx);
        ensure!(
            s.surface_query.get().is_none() && !s.visibility_query().occludes(ray, 2.5),
            "Redo failed to rebuild visibility geometry"
        );
        s.execute(Command::Undo, w, cx);
        s.history = supersolid_core::History::default();
        Ok(saved)
    })??;
    println!("visibility_query_cache=camera_reuse,hide,undo,redo PASS");
    let original = window.update(cx, |s, _, _| s.scene.clone())?;
    let id = original.objects[0].id;
    window.update(cx, |s, w, cx| -> Result<()> {
        let bounds = s.bounds.get();
        let matrix = s
            .scene
            .camera
            .projection_matrix(f32::from(bounds.size.width) / f32::from(bounds.size.height))
            * s.scene.camera.view_matrix();
        let projected = |p: Vec3| {
            let p = matrix * p.extend(1.);
            let p = p.truncate() / p.w;
            bounds.origin
                + point(
                    bounds.size.width * (p.x * 0.5 + 0.5),
                    bounds.size.height * (0.5 - p.y * 0.5),
                )
        };
        for (p, shift) in [(Vec3::new(-1., 1., 1.), false), (Vec3::ONE, true)] {
            s.mouse_down(
                &MouseDownEvent {
                    button: MouseButton::Left,
                    position: projected(p),
                    modifiers: gpui::Modifiers {
                        shift,
                        ..Default::default()
                    },
                    ..Default::default()
                },
                w,
                cx,
            );
        }
        ensure!(
            s.component_vertices().len() == 2,
            "Shift-click did not extend selection"
        );
        s.mouse_down(
            &MouseDownEvent {
                button: MouseButton::Left,
                position: projected(Vec3::ONE),
                modifiers: gpui::Modifiers {
                    shift: true,
                    ..Default::default()
                },
                ..Default::default()
            },
            w,
            cx,
        );
        ensure!(
            s.component_vertices().len() == 1,
            "Shift-click did not toggle selected vertex"
        );
        Ok(())
    })??;
    keys(window, &["g", "x", "1", "/", "4", "enter"], cx).await?;
    window.update(cx, |s, w, cx| -> Result<()> {
        let mesh = s.scene.object_mesh(id).unwrap();
        ensure!(
            mesh.positions
                .iter()
                .any(|p| p.distance(Vec3::new(-0.75, 1., 1.)) < 1e-5),
            "arithmetic transform failed"
        );
        s.execute(Command::Undo, w, cx);
        ensure!(s.scene == original, "component move undo failed");
        Ok(())
    })??;
    keys(window, &["a"], cx).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(s.component_vertices().len() == 8, "Select all failed");
        Ok(())
    })??;
    keys(window, &["alt-a", "b"], cx).await?;
    window.update(cx, |s, w, cx| -> Result<()> {
        ensure!(s.component_vertices().is_empty(), "Deselect all failed");
        let bounds = s.bounds.get();
        s.mouse_down(
            &MouseDownEvent {
                button: MouseButton::Left,
                position: bounds.origin + point(px(1.), px(1.)),
                ..Default::default()
            },
            w,
            cx,
        );
        s.mouse_move(
            &MouseMoveEvent {
                position: bounds.origin
                    + point(bounds.size.width - px(1.), bounds.size.height - px(1.)),
                pressed_button: Some(MouseButton::Left),
                ..Default::default()
            },
            w,
            cx,
        );
        s.finish_box_select(cx);
        ensure!(
            s.component_vertices().len() == 4,
            "Box selection included hidden vertices or missed front vertices"
        );
        Ok(())
    })??;
    keys(window, &["2"], cx).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(
            s.component_elements().len() == 4,
            "Vertex to edge conversion lost selection"
        );
        Ok(())
    })??;
    keys(window, &["3", "e", ".", "2", "escape"], cx).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(
            s.scene == original,
            "Cancelled extrusion left topology behind"
        );
        ensure!(
            s.component_elements().len() == 1,
            "Cancelled extrusion lost selection"
        );
        Ok(())
    })??;
    keys(window, &["e", ".", "2", "enter"], cx).await?;
    window.update(cx, |s, w, cx| -> Result<()> {
        ensure!(
            s.scene.object_mesh(id).unwrap().faces.len() == 10,
            "Interactive extrusion failed"
        );
        s.execute(Command::Undo, w, cx);
        ensure!(s.scene == original, "Extrusion was not one undo step");
        s.set_components(
            [supersolid_core::MeshElement::Face(0)]
                .into_iter()
                .collect(),
        );
        Ok(())
    })??;
    keys(window, &["i", ".", "2", "enter"], cx).await?;
    window.update(cx, |s, w, cx| -> Result<()> {
        ensure!(
            s.scene.object_mesh(id).unwrap().faces.len() == 10,
            "Interactive inset failed"
        );
        s.execute(Command::Undo, w, cx);
        ensure!(s.scene == original, "Inset was not one undo step");
        s.set_components(
            [supersolid_core::MeshElement::Face(0)]
                .into_iter()
                .collect(),
        );
        Ok(())
    })??;
    keys(window, &["i", "9", "enter"], cx).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(s.transform_drag.is_some(), "Invalid inset was committed");
        Ok(())
    })??;
    keys(window, &["escape", "shift-d", "x", ".", "5", "enter"], cx).await?;
    window.update(cx, |s, w, cx| -> Result<()> {
        ensure!(
            s.scene.object_mesh(id).unwrap().faces.len() == 7,
            "Component duplicate failed"
        );
        s.execute(Command::Undo, w, cx);
        ensure!(
            s.scene == original,
            "Duplicate and move were not one undo step"
        );
        s.execute(Command::SetEditMode(EditMode::Object), w, cx);
        s.scene.object_mut(id).unwrap().transform.rotation.z = std::f32::consts::FRAC_PI_2;
        s.invalidate(true, cx);
        Ok(())
    })??;
    keys(window, &["g", "x", "x", "1", "enter"], cx).await?;
    window.update(cx, |s, w, cx| -> Result<()> {
        ensure!(
            s.scene
                .object(id)
                .unwrap()
                .transform
                .translation
                .distance(Vec3::Y)
                < 1e-5,
            "Local axis translation failed"
        );
        s.execute(Command::Undo, w, cx);
        Ok(())
    })??;
    keys(window, &["g", "shift-z", "1", "enter"], cx).await?;
    window.update(cx, |s, w, cx| -> Result<()> {
        ensure!(
            s.scene
                .object(id)
                .unwrap()
                .transform
                .translation
                .distance(Vec3::new(1., 1., 0.))
                < 1e-5,
            "Plane constraint failed"
        );
        s.execute(Command::Undo, w, cx);
        Ok(())
    })??;
    keys(window, &["g", "x", "1", "/", "enter"], cx).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(
            s.transform_drag.is_some(),
            "Incomplete numeric input was committed"
        );
        Ok(())
    })??;
    keys(window, &["escape", "shift-d", "escape"], cx).await?;
    let child = window.update(cx, |s, _, cx| -> Result<_> {
        ensure!(
            s.scene.objects.len() == 1 && s.selected == Some(id),
            "Cancelled duplicate lost original selection"
        );
        s.scene.object_mut(id).unwrap().transform = Default::default();
        let child = s.scene.add(Primitive::Cube);
        s.scene.object_mut(child).unwrap().parent = Some(id);
        s.scene.object_mut(child).unwrap().transform.translation.x = 3.;
        s.select_objects([id, child].into_iter().collect(), Some(id));
        s.invalidate(true, cx);
        Ok(child)
    })??;
    keys(window, &["g", "z", "1", "enter"], cx).await?;
    window.update(cx, |s, w, cx| -> Result<()> {
        ensure!(
            s.scene
                .world_transform(id)
                .unwrap()
                .transform_point3(Vec3::ZERO)
                .distance(Vec3::Z)
                < 1e-5,
            "Group move missed parent"
        );
        ensure!(
            s.scene
                .world_transform(child)
                .unwrap()
                .transform_point3(Vec3::ZERO)
                .distance(Vec3::new(3., 0., 1.))
                < 1e-5,
            "Group move transformed child twice"
        );
        s.execute(Command::Undo, w, cx);
        s.select_objects([id, child].into_iter().collect(), Some(id));
        Ok(())
    })??;
    keys(window, &["shift-d", "x", "2", "enter"], cx).await?;
    window.update(cx, |s, _, cx| -> Result<()> {
        ensure!(
            s.scene.objects.len() == 4 && s.selected_ids().len() == 2,
            "Group duplicate lost selection"
        );
        let positions: Vec<_> = s
            .selected_ids()
            .iter()
            .map(|id| {
                s.scene
                    .world_transform(*id)
                    .unwrap()
                    .transform_point3(Vec3::ZERO)
            })
            .collect();
        ensure!(
            positions.iter().any(|p| p.distance(Vec3::X * 2.) < 1e-5)
                && positions.iter().any(|p| p.distance(Vec3::X * 5.) < 1e-5),
            "Duplicating parent and child changed their relative positions"
        );
        (
            s.scene,
            s.history,
            s.selected,
            s.edit_mode,
            _,
            s.settings,
            s.tool,
            s.dirty,
        ) = (
            saved.0,
            saved.1,
            saved.2,
            saved.3,
            (),
            saved.5,
            saved.6,
            saved.7,
        );
        s.set_components(saved.4);
        s.objects_selected = saved.8;
        s.invalidate(true, cx);
        Ok(())
    })??;
    println!(
        "modelling_workflow=multi_select,box,mode_conversion,arithmetic,local_axes,plane_constraints,extrude,inset,duplicate,cancel,undo PASS"
    );
    Ok(())
}

/// Pointer input through the viewport's own handlers (and the window's
/// left-button release handler), as the other checks drive input.
#[derive(Clone, Copy)]
enum Pointer {
    Move,
    Drag,
    Down(usize),
    Up,
}

async fn pointer(
    window: WindowHandle<Studio>,
    kind: Pointer,
    position: gpui::Point<gpui::Pixels>,
    modifiers: gpui::Modifiers,
    cx: &mut AsyncApp,
) -> Result<()> {
    window.update(cx, |s, w, cx| match kind {
        Pointer::Move | Pointer::Drag => s.mouse_move(
            &MouseMoveEvent {
                position,
                modifiers,
                pressed_button: matches!(kind, Pointer::Drag).then_some(MouseButton::Left),
            },
            w,
            cx,
        ),
        Pointer::Down(click_count) => s.mouse_down(
            &MouseDownEvent {
                button: MouseButton::Left,
                position,
                modifiers,
                click_count,
                ..Default::default()
            },
            w,
            cx,
        ),
        Pointer::Up => {
            s.draw_mouse_up(
                &MouseUpEvent {
                    button: MouseButton::Left,
                    position,
                    modifiers,
                    click_count: 1,
                },
                cx,
            );
            s.navigation = None;
        }
    })?;
    cx.background_executor()
        .timer(Duration::from_millis(16))
        .await;
    Ok(())
}

/// Window position of a point on the active sketch plane.
fn sketch_screen(s: &Studio, p: Vec2) -> Result<gpui::Point<gpui::Pixels>> {
    let frame = s
        .sketch_frame()
        .ok_or_else(|| anyhow::anyhow!("Draw mode is not active"))?;
    let v = s
        .plane_to_screen(&frame, p)
        .ok_or_else(|| anyhow::anyhow!("sketch point {p} is behind the camera"))?;
    Ok(point(px(v.x), px(v.y)))
}

/// Hovers, presses and releases at a sketch point, like a mouse click.
async fn sketch_click(
    window: WindowHandle<Studio>,
    p: Vec2,
    click_count: usize,
    cx: &mut AsyncApp,
) -> Result<()> {
    let position = window.update(cx, |s, _, _| sketch_screen(s, p))??;
    let none = gpui::Modifiers::default();
    pointer(window, Pointer::Move, position, none, cx).await?;
    pointer(window, Pointer::Down(click_count), position, none, cx).await?;
    pointer(window, Pointer::Up, position, none, cx).await
}

fn sketch_entities(s: &Studio) -> Vec<supersolid_core::SketchEntity> {
    s.active_sketch()
        .map(|active| active.sketch.entities)
        .unwrap_or_default()
}

/// Drives Draw mode through real keys and pointer events: entering on the
/// ground and on a face, numeric rectangles and circles, a polyline closed by
/// endpoint snapping with horizontal inference, trim, selection and delete,
/// undo inside Draw, Esc semantics, editing an existing sketch, Object mode
/// picking and the command palette entry.
async fn check_draw_workflow(window: WindowHandle<Studio>, cx: &mut AsyncApp) -> Result<()> {
    use crate::sketch::DrawTool;
    use supersolid_core::SketchCurve;
    let saved = window.update(cx, |s, _, cx| {
        let saved = (
            s.scene.clone(),
            std::mem::take(&mut s.history),
            s.selected,
            s.objects_selected.clone(),
            s.settings.clone(),
            s.tool,
            s.dirty,
            s.edit_mode,
        );
        s.scene = Scene::empty();
        let cube = s.scene.add(Primitive::Cube);
        s.select_objects(Default::default(), None);
        s.edit_mode = EditMode::Object;
        s.settings.mode = RenderMode::Solid;
        s.scene.camera = supersolid_core::Camera {
            target: glam::Vec3::ZERO,
            distance: 12.,
            ..Default::default()
        };
        s.invalidate(true, cx);
        (saved, cube)
    })?;
    let (saved, cube) = saved;
    settle(window, cx).await?;
    let none = gpui::Modifiers::default();
    // Point at empty ground near the viewport's top-left corner and press D.
    let corner = window.update(cx, |s, _, _| {
        s.bounds.get().origin + point(px(30.), px(30.))
    })?;
    pointer(window, Pointer::Move, corner, none, cx).await?;
    keys(window, &["d"], cx).await?;
    wait_for(window, cx, |s| s.is_drawing() && !s.sketch.animating()).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        let session = s.sketch.session.as_ref().unwrap();
        ensure!(session.label == "Ground plane", "D chose {}", session.label);
        ensure!(
            crate::sketch::plane::view_angle(
                s.scene.camera,
                &supersolid_core::SketchPlane::ground()
            ) < 1.0e-3,
            "entering Draw did not turn the camera to face the ground"
        );
        ensure!(
            !s.settings.show_grid,
            "the renderer's ground grid stayed visible under the sketch grid"
        );
        ensure!(
            session.tool == DrawTool::Line && s.active_sketch().unwrap().object.is_none(),
            "a new sketch should start with the Line tool and no scene object"
        );
        Ok(())
    })??;
    let objects_before = window.update(cx, |s, _, _| s.scene.objects.len())?;

    // Rectangle: first corner by click, size typed with units and Tab.
    keys(window, &["r"], cx).await?;
    sketch_click(window, Vec2::new(2.0, -1.0), 1, cx).await?;
    let quadrant = window.update(cx, |s, _, _| sketch_screen(s, Vec2::new(3.0, 0.0)))??;
    pointer(window, Pointer::Move, quadrant, none, cx).await?;
    let first = window.update(cx, |s, _, _| -> Result<Vec2> {
        match s.sketch.session.as_ref().unwrap().step {
            crate::sketch::tools::Step::Rectangle { first } => Ok(first),
            step => anyhow::bail!("rectangle click left the tool at {step:?}"),
        }
    })??;
    keys(
        window,
        &["1", "5", "0", "c", "m", "tab", "8", "0", "c", "m", "enter"],
        cx,
    )
    .await?;
    window.update(cx, |s, _, _| -> Result<()> {
        let entities = sketch_entities(s);
        ensure!(
            entities.len() == 4,
            "rectangle made {} curves",
            entities.len()
        );
        let (min, max) = entities
            .iter()
            .map(|e| e.curve.bounds())
            .reduce(|(a, b), (c, d)| (a.min(c), b.max(d)))
            .unwrap();
        ensure!(
            min.distance(first) < 1.0e-5 && max.distance(first + Vec2::new(1.5, 0.8)) < 1.0e-5,
            "typed 150cm × 80cm gave {min}..{max} from {first}"
        );
        ensure!(
            s.active_sketch().unwrap().object.is_some()
                && s.scene.objects.len() == objects_before + 1,
            "the first curve did not create one sketch object"
        );
        Ok(())
    })??;

    // Polyline: horizontal inference straightens a slightly-off second point;
    // clicking the chain start snaps to it and closes the loop.
    keys(window, &["l"], cx).await?;
    let wobble = window.update(cx, |s, _, _| {
        let frame = s.sketch_frame().unwrap();
        4.0 / s.pixels_per_unit(&frame, Vec2::new(-2.0, 1.0))
    })?;
    let start = Vec2::new(-3.0, 1.0);
    sketch_click(window, start, 1, cx).await?;
    let start = window.update(cx, |s, _, _| {
        match s.sketch.session.as_ref().unwrap().step {
            crate::sketch::tools::Step::Line { start, .. } => Some(start),
            _ => None,
        }
    })?;
    let start = start.ok_or_else(|| anyhow::anyhow!("line click did not start a chain"))?;
    sketch_click(window, start + Vec2::new(1.5, wobble), 1, cx).await?;
    sketch_click(window, start + Vec2::new(0.0, 1.5), 1, cx).await?;
    sketch_click(window, start, 1, cx).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        let entities = sketch_entities(s);
        ensure!(
            entities.len() == 7,
            "triangle chain made {} curves",
            entities.len() - 4
        );
        let second = entities[4].curve;
        ensure!(
            (second.end().y - start.y).abs() < 1.0e-6,
            "horizontal inference did not level the second point: {second:?}"
        );
        ensure!(
            entities[6].curve.end() == start,
            "clicking the chain start did not snap exactly onto it"
        );
        ensure!(
            !s.sketch.session.as_ref().unwrap().step.is_active(),
            "closing the loop did not end the chain"
        );
        let profiles = s
            .active_sketch()
            .unwrap()
            .sketch
            .profiles(supersolid_core::SKETCH_TOLERANCE);
        ensure!(
            profiles.len() == 2,
            "expected rectangle + triangle profiles, got {}",
            profiles.len()
        );
        Ok(())
    })??;

    // Circle with a typed radius.
    keys(window, &["c"], cx).await?;
    sketch_click(window, Vec2::new(-2.0, -2.0), 1, cx).await?;
    keys(window, &["2", "5", "c", "m", "enter"], cx).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        match sketch_entities(s).last().map(|e| e.curve) {
            Some(SketchCurve::Circle { radius, .. }) if (radius - 0.25).abs() < 1.0e-6 => Ok(()),
            other => anyhow::bail!("typed circle radius gave {other:?}"),
        }
    })??;

    // A line across the rectangle, then trim its overshoot on the left.
    keys(window, &["l"], cx).await?;
    let y = first.y + 0.4;
    sketch_click(window, Vec2::new(first.x - 0.5, y), 1, cx).await?;
    sketch_click(window, Vec2::new(first.x + 2.0, y), 1, cx).await?;
    keys(window, &["escape"], cx).await?;
    let chord_before = window.update(cx, |s, _, _| {
        ensure!(s.is_drawing(), "Esc during a step left Draw mode");
        ensure!(sketch_entities(s).len() == 9, "chord line missing");
        ensure!(s.history.can_undo(), "drawing created no undo steps");
        Ok::<_, anyhow::Error>(sketch_entities(s)[8].curve)
    })??;
    keys(window, &["t"], cx).await?;
    sketch_click(window, Vec2::new(first.x - 0.25, y), 1, cx).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        let chord = sketch_entities(s)[8].curve;
        // The drawn chord may have snapped to an edge midpoint near `y` (the
        // snap radius is in pixels, so it depends on the window size).
        let level = chord_before.start().y;
        ensure!(
            chord.start().distance(Vec2::new(first.x, level)) < 1.0e-5,
            "trim did not cut the chord back to the rectangle: {chord:?}"
        );
        let profiles = s
            .active_sketch()
            .unwrap()
            .sketch
            .profiles(supersolid_core::SKETCH_TOLERANCE);
        // Rectangle split in two by the chord, the triangle and the circle.
        ensure!(
            profiles.len() == 4,
            "expected 4 regions after trim, got {}",
            profiles.len()
        );
        Ok(())
    })??;
    // Undo and redo inside Draw.
    keys(window, &["cmd-z"], cx).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(
            sketch_entities(s)[8].curve == chord_before && s.is_drawing(),
            "undo did not restore the untrimmed chord inside Draw mode"
        );
        Ok(())
    })??;
    keys(
        window,
        &[platform_shortcut("cmd-shift-z", "ctrl-shift-z")],
        cx,
    )
    .await?;

    // Select a triangle edge and delete it; undo brings it back.
    keys(window, &["q"], cx).await?;
    sketch_click(window, start + Vec2::new(0.0, 0.75), 1, cx).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        let selection = &s.sketch.session.as_ref().unwrap().selection;
        ensure!(
            selection.len() == 1 && selection.contains(&6),
            "clicking the triangle's vertical edge selected {selection:?}"
        );
        Ok(())
    })??;
    keys(window, &["delete"], cx).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(
            sketch_entities(s).len() == 8,
            "Delete did not remove the selected curve"
        );
        Ok(())
    })??;
    keys(window, &["cmd-z"], cx).await?;
    // Drag the rectangle's far corner: both edges follow it.
    let corner = first + Vec2::new(1.5, 0.8);
    let target = corner + Vec2::new(0.5, 0.5);
    let (from, to, step_pixels) = window.update(cx, |s, _, _| -> Result<_> {
        Ok((sketch_screen(s, corner)?, sketch_screen(s, target)?, {
            let frame = s.sketch_frame().unwrap();
            s.pixels_per_unit(&frame, corner)
        }))
    })??;
    pointer(window, Pointer::Move, from, none, cx).await?;
    pointer(window, Pointer::Down(1), from, none, cx).await?;
    for i in 1..=6 {
        let t = i as f32 / 6.0;
        let position = point(from.x + (to.x - from.x) * t, from.y + (to.y - from.y) * t);
        pointer(window, Pointer::Drag, position, none, cx).await?;
    }
    pointer(window, Pointer::Up, to, none, cx).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        let entities = sketch_entities(s);
        let ends: Vec<Vec2> = entities
            .iter()
            .filter(|e| !e.curve.is_closed())
            .flat_map(|e| [e.curve.start(), e.curve.end()])
            .collect();
        ensure!(
            !ends.contains(&corner),
            "a rectangle edge stayed at the old corner"
        );
        // Both edges follow the grabbed corner to the (snapped) drop point.
        let dropped = ends
            .iter()
            .copied()
            .filter(|p| p.distance(target) < 14.0 / step_pixels)
            .collect::<Vec<_>>();
        ensure!(
            dropped.len() == 2 && dropped[0] == dropped[1],
            "dragging the corner moved {dropped:?}, expected two shared ends near {target}"
        );
        Ok(())
    })??;
    keys(window, &["cmd-z"], cx).await?;

    // A line continued by a tangent arc (A inside a chain), then a heptagon.
    keys(window, &["l"], cx).await?;
    let base = Vec2::new(-3.0, -3.0);
    sketch_click(window, base, 1, cx).await?;
    sketch_click(window, base + Vec2::new(1.0, 0.0), 1, cx).await?;
    keys(window, &["a"], cx).await?;
    sketch_click(window, base + Vec2::new(2.0, 1.0), 1, cx).await?;
    keys(window, &["escape", "p", "+"], cx).await?;
    sketch_click(window, Vec2::new(3.0, 3.0), 1, cx).await?;
    keys(window, &["0", ".", "3", "enter"], cx).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        let entities = sketch_entities(s);
        ensure!(
            entities.len() == 18,
            "line, arc and heptagon made {} curves",
            entities.len() - 9
        );
        let (line, arc) = (entities[9].curve, entities[10].curve);
        ensure!(
            matches!(arc, SketchCurve::Arc { .. })
                && arc.start().distance(line.end()) < 1.0e-5
                && arc.tangent_at(0.0).distance(line.tangent_at(1.0)) < 1.0e-3,
            "A did not continue the line with a tangent arc: {line:?} {arc:?}"
        );
        let sides = &entities[11..];
        ensure!(
            sides.len() == 7
                && sides
                    .iter()
                    .all(|e| (e.curve.start().distance(Vec2::new(3.0, 3.0)) - 0.3).abs() < 1.0e-4),
            "+ and a typed radius did not make a 0.3 m heptagon"
        );
        Ok(())
    })??;

    // Esc: cancels a step, then (with nothing selected) finishes the sketch.
    keys(window, &["l"], cx).await?;
    sketch_click(window, Vec2::new(4.0, 4.0), 1, cx).await?;
    keys(window, &["escape"], cx).await?;
    let sketch_id = window.update(cx, |s, _, _| -> Result<u64> {
        ensure!(
            s.is_drawing() && !s.sketch.session.as_ref().unwrap().step.is_active(),
            "Esc did not cancel only the active step"
        );
        Ok(s.active_sketch().unwrap().object.unwrap())
    })??;
    keys(window, &["escape"], cx).await?;
    wait_for(window, cx, |s| !s.is_drawing() && !s.sketch.animating()).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(
            s.selected == Some(sketch_id),
            "finishing did not select the sketch"
        );
        ensure!(
            s.settings.show_grid,
            "finishing did not restore the ground grid"
        );
        ensure!(
            s.scene.object_sketch(sketch_id).unwrap().entities.len() == 18,
            "finishing changed the committed curves"
        );
        Ok(())
    })??;

    // Object mode: Return edits the selected sketch; clicking its curves picks it.
    keys(window, &["enter"], cx).await?;
    wait_for(window, cx, |s| s.is_drawing() && !s.sketch.animating()).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(
            s.active_sketch().unwrap().object == Some(sketch_id),
            "Return did not re-enter the selected sketch"
        );
        ensure!(
            s.sketch.session.as_ref().unwrap().tool == DrawTool::Select,
            "editing should start with the Select tool"
        );
        Ok(())
    })??;
    let edge = window.update(cx, |s, _, _| sketch_screen(s, first + Vec2::new(0.75, 0.0)))??;
    keys(window, &["enter"], cx).await?;
    wait_for(window, cx, |s| !s.is_drawing() && !s.sketch.animating()).await?;
    window.update(cx, |s, w, cx| s.execute(Command::DeselectAll, w, cx))?;
    let edge = window.update(cx, |s, _, _| -> Result<_> {
        // The camera returned to its earlier view; re-project the edge.
        let display = s
            .scene
            .object_sketch(sketch_id)
            .map(|sketch| sketch.plane.to_world(first + Vec2::new(0.75, 0.0)))
            .unwrap();
        crate::viewport::project(display, s.view_projection(), s.bounds.get())
            .ok_or_else(|| anyhow::anyhow!("sketch edge is off screen ({edge:?})"))
    })??;
    pointer(window, Pointer::Move, edge, none, cx).await?;
    pointer(window, Pointer::Down(1), edge, none, cx).await?;
    pointer(window, Pointer::Up, edge, none, cx).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(
            s.selected == Some(sketch_id) && !s.is_drawing(),
            "clicking a sketch curve in Object mode did not select the sketch"
        );
        Ok(())
    })??;
    pointer(window, Pointer::Down(2), edge, none, cx).await?;
    pointer(window, Pointer::Up, edge, none, cx).await?;
    wait_for(window, cx, |s| s.is_drawing() && !s.sketch.animating()).await?;
    keys(window, &["d"], cx).await?;
    wait_for(window, cx, |s| !s.is_drawing() && !s.sketch.animating()).await?;

    // A sketch on the cube's top face.
    let top = window.update(cx, |s, _, _| {
        crate::viewport::project(
            glam::Vec3::new(0.3, 1.0, 0.2),
            s.view_projection(),
            s.bounds.get(),
        )
    })?;
    let top = top.ok_or_else(|| anyhow::anyhow!("cube top is off screen"))?;
    pointer(window, Pointer::Move, top, none, cx).await?;
    keys(window, &["d"], cx).await?;
    wait_for(window, cx, |s| s.is_drawing() && !s.sketch.animating()).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        let active = s.active_sketch().unwrap();
        let session = s.sketch.session.as_ref().unwrap();
        ensure!(
            session.label.starts_with("Face of"),
            "D over the cube chose {}",
            session.label
        );
        let plane = active.sketch.plane;
        ensure!(
            plane.normal().distance(glam::Vec3::Y) < 1.0e-4
                && (plane.origin.y - 1.0).abs() < 1.0e-4,
            "face plane is wrong: {plane:?}"
        );
        ensure!(session.reference.len() == 4, "face outline missing");
        Ok(())
    })??;
    keys(window, &["c"], cx).await?;
    sketch_click(window, Vec2::new(1.0, 1.0), 1, cx).await?;
    keys(window, &["0", ".", "5", "enter", "enter"], cx).await?;
    wait_for(window, cx, |s| !s.is_drawing()).await?;
    let face_sketch = window.update(cx, |s, _, _| -> Result<u64> {
        let id = s.selected.unwrap();
        let sketch = s.scene.object_sketch(id).unwrap();
        ensure!(
            id != sketch_id && sketch.entities.len() == 1 && s.scene.object(cube).is_some(),
            "face sketch was not committed as its own object"
        );
        let world = sketch
            .plane
            .to_world(sketch.entities[0].curve.center().unwrap());
        ensure!(
            (world.y - 1.0).abs() < 1.0e-4,
            "face circle is not on the face"
        );
        Ok(id)
    })??;

    // A sketch line passing behind the cube: its hidden part is not
    // clickable (the cube in front is picked), its visible end is.
    wait_for(window, cx, |s| !s.sketch.animating()).await?;
    let (hidden, visible_end, behind) = window.update(cx, |s, _, cx| -> Result<_> {
        let camera = s.scene.camera;
        let toward = (camera.position() - camera.target).with_y(0.0).normalize();
        let point = -toward * 1.6;
        let plane = supersolid_core::SketchPlane::from_point_normal(point, toward).unwrap();
        let mut sketch = supersolid_core::Sketch::new(plane);
        sketch.entities.push(
            SketchCurve::Line {
                start: Vec2::new(-5.0, 0.0),
                end: Vec2::new(5.0, 0.0),
            }
            .into(),
        );
        let id = s.scene.add_sketch("Behind", sketch).unwrap();
        s.sketch.revision += 1;
        s.invalidate(true, cx);
        let project = |p: glam::Vec3| {
            crate::viewport::project(p, s.view_projection(), s.bounds.get())
                .ok_or_else(|| anyhow::anyhow!("{p} is off screen"))
        };
        ensure!(
            !crate::viewport::visible_in_query(camera, s.visibility_query(), point),
            "the test line is not actually hidden by the cube"
        );
        Ok((
            project(point)?,
            project(plane.to_world(Vec2::new(4.5, 0.0)))?,
            id,
        ))
    })??;
    window.update(cx, |s, w, cx| s.execute(Command::DeselectAll, w, cx))?;
    pointer(window, Pointer::Move, hidden, none, cx).await?;
    pointer(window, Pointer::Down(1), hidden, none, cx).await?;
    pointer(window, Pointer::Up, hidden, none, cx).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(
            s.selected == Some(cube),
            "clicking a sketch curve hidden behind the cube picked {:?} instead of the cube",
            s.selected
        );
        Ok(())
    })??;
    pointer(window, Pointer::Down(1), visible_end, none, cx).await?;
    pointer(window, Pointer::Up, visible_end, none, cx).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(
            s.selected == Some(behind),
            "clicking the visible end of the sketch line did not pick the sketch"
        );
        Ok(())
    })??;

    // The palette entry; leaving without drawing creates nothing.
    let count = window.update(cx, |s, _, _| s.scene.objects.len())?;
    let palette = platform_shortcut("cmd-k", "ctrl-k");
    keys(
        window,
        &[palette, "d", "r", "a", "w", " ", "n", "e", "w", "enter"],
        cx,
    )
    .await?;
    wait_for(window, cx, |s| s.is_drawing() && !s.sketch.animating()).await?;
    keys(window, &["escape"], cx).await?;
    wait_for(window, cx, |s| !s.is_drawing()).await?;
    window.update(cx, |s, w, cx| -> Result<()> {
        ensure!(
            s.scene.objects.len() == count,
            "an empty Draw session left an object"
        );
        ensure!(
            s.scene.object_sketch(face_sketch).is_some(),
            "palette Draw lost the face sketch"
        );
        // Every committed edit is undoable back to the empty stage.
        while s.history.can_undo() {
            s.execute(Command::Undo, w, cx);
        }
        ensure!(
            s.scene
                .objects
                .iter()
                .all(|o| s.scene.object_sketch(o.id).is_none()),
            "undo history did not cover every sketch edit"
        );
        s.scene = saved.0;
        s.history = saved.1;
        s.objects_selected = saved.3;
        s.selected = saved.2;
        s.settings = saved.4;
        s.tool = saved.5;
        s.dirty = saved.6;
        s.edit_mode = saved.7;
        s.invalidate(true, cx);
        Ok(())
    })??;
    println!(
        "draw_workflow=ground,numeric_rectangle,inference_polyline,snap_close,circle,trim,undo_redo,select_delete,corner_drag,tangent_arc,polygon,esc,edit,object_pick,face,hidden_pick,palette PASS"
    );
    Ok(())
}

/// CAD parts end to end through the real worker process: create, combine
/// (cut), guard polygon tools, STEP out and back in, part ↔ mesh, and undo.
async fn check_cad_workflow(
    window: WindowHandle<Studio>,
    output: &std::path::Path,
    cx: &mut AsyncApp,
) -> Result<()> {
    use crate::cad::{CadCommand, PartShape};
    use supersolid_core::FeatureOperation;
    let started = Instant::now();
    let saved = window.update(cx, |s, w, cx| {
        let saved = (
            s.scene.clone(),
            std::mem::take(&mut s.history),
            s.selected,
            s.objects_selected.clone(),
            s.settings.clone(),
            s.dirty,
        );
        s.execute(Command::SetEditMode(EditMode::Object), w, cx);
        s.scene = Scene::empty();
        s.select_objects(Default::default(), None);
        s.settings.mode = RenderMode::Solid;
        s.invalidate(true, cx);
        saved
    })?;
    let idle = |s: &Studio| s.cad_idle();
    let block = window.update(cx, |s, w, cx| {
        s.execute(Command::Cad(CadCommand::AddPart(PartShape::Box)), w, cx);
        s.selected.unwrap()
    })?;
    wait_for(window, cx, idle).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        let object = s.scene.object(block).unwrap();
        let mesh = s.scene.object_mesh(block);
        ensure!(
            object.kind() == "part",
            "Part: Box created a {}",
            object.kind()
        );
        ensure!(
            mesh.is_some_and(|mesh| mesh.has_groups()
                && mesh
                    .groups
                    .iter()
                    .collect::<std::collections::BTreeSet<_>>()
                    .len()
                    == 6),
            "a box part did not tessellate into six face groups"
        );
        ensure!(
            s.scene.object_part(block).unwrap().is_evaluated()
                && s.scene.object_part(block).unwrap().issues().is_empty(),
            "the box part has regeneration issues"
        );
        Ok(())
    })??;
    // A thin cylinder through the box, then Cut with the box active.
    let tool = window.update(cx, |s, w, cx| {
        s.execute(
            Command::Cad(CadCommand::AddPart(PartShape::Cylinder)),
            w,
            cx,
        );
        let tool = s.selected.unwrap();
        s.scene.object_mut(tool).unwrap().transform.scale = glam::Vec3::new(0.4, 1.5, 0.4);
        s.invalidate(true, cx);
        tool
    })?;
    wait_for(window, cx, idle).await?;
    window.update(cx, |s, w, cx| {
        s.select_objects([block, tool].into_iter().collect(), Some(block));
        s.execute(
            Command::Cad(CadCommand::Combine(FeatureOperation::Cut)),
            w,
            cx,
        );
    })?;
    wait_for(window, cx, idle).await?;
    settle(window, cx).await?;
    prepare_capture(window, cx).await?;
    window.update(cx, |s, w, _| -> Result<()> {
        let _ = capture_window(s, w, &output.join("cad-parts.png"));
        ensure!(
            s.scene.object(tool).is_none(),
            "the cut tool stayed in the scene"
        );
        let part = s.scene.object_part(block).unwrap();
        ensure!(
            part.features.len() == 2 && part.issues().is_empty(),
            "Cut did not add a clean combine feature: {:?}",
            part.issues()
        );
        let groups: std::collections::BTreeSet<_> =
            s.scene.object_mesh(block).unwrap().groups.iter().collect();
        ensure!(
            groups.len() == 7,
            "the drilled box has {} faces",
            groups.len()
        );
        Ok(())
    })??;
    // Component mode on a part edits B-rep faces and edges; polygon tools
    // refuse it instead of editing the cached tessellation.
    window.update(cx, |s, w, cx| -> Result<()> {
        s.execute(Command::SetEditMode(EditMode::Face), w, cx);
        ensure!(
            s.part_editing() == Some(block) && s.components.is_empty(),
            "Face mode on a part did not enter part editing: {}",
            s.status
        );
        s.execute(Command::Subdivide, w, cx);
        ensure!(
            s.status.contains("Convert to mesh"),
            "Subdivide reached a part"
        );
        s.execute(Command::SetEditMode(EditMode::Object), w, cx);
        ensure!(s.edit_mode == EditMode::Object, "part editing did not end");
        Ok(())
    })??;
    // STEP out and back in.
    let step = output.join("cad-part.step");
    let _ = std::fs::remove_file(&step);
    window.update(cx, |s, _, _| {
        let parts = vec![supersolid_cad::StepPart {
            name: "Drilled block".into(),
            part: s.scene.object_part(block).unwrap().clone(),
            transform: s.scene.world_transform(block).unwrap(),
        }];
        s.export_step_to(step.clone(), parts);
    })?;
    wait_for(window, cx, |s| s.status.starts_with("STEP export")).await?;
    let text = std::fs::read_to_string(&step)?;
    ensure!(
        text.starts_with("ISO-10303-21;") && text.contains("2000-01-01T00:00:00"),
        "STEP export is not a deterministic ISO 10303-21 file"
    );
    let objects = window.update(cx, |s, _, cx| {
        s.import_step_from(step.clone(), cx);
        s.scene.objects.len()
    })?;
    wait_for(window, cx, move |s| {
        s.scene.objects.len() > objects && s.cad_idle()
    })
    .await?;
    window.update(cx, |s, _, _| -> Result<()> {
        let imported = s.selected.unwrap();
        ensure!(
            s.scene.object(imported).unwrap().name == "cad-part"
                && s.scene
                    .object_mesh(imported)
                    .is_some_and(|mesh| mesh.has_groups()),
            "the STEP import did not render as a part"
        );
        Ok(())
    })??;
    // Part → mesh → part, then undo back to the mesh.
    window.update(cx, |s, w, cx| {
        s.select_objects([block].into_iter().collect(), Some(block));
        s.execute(Command::Cad(CadCommand::ConvertToMesh), w, cx);
    })?;
    wait_for(window, cx, move |s| {
        s.scene.object(block).is_some_and(|o| o.kind() == "mesh")
    })
    .await?;
    window.update(cx, |s, w, cx| -> Result<()> {
        let mesh = s.scene.object_mesh(block).unwrap();
        supersolid_cad::check_closed_manifold(mesh).map_err(anyhow::Error::msg)?;
        ensure!(
            mesh.groups.is_empty(),
            "the baked mesh kept part face groups"
        );
        s.execute(Command::Cad(CadCommand::ConvertToPart), w, cx);
        Ok(())
    })??;
    wait_for(window, cx, idle).await?;
    window.update(cx, |s, w, cx| -> Result<()> {
        let part = s.scene.object_part(block);
        ensure!(
            part.is_some_and(|p| p.is_evaluated() && p.issues().is_empty()),
            "the mesh did not convert back into a clean part: {:?}",
            part.map(|p| p.issues().to_vec())
        );
        s.execute(Command::Undo, w, cx);
        ensure!(
            s.scene.object(block).unwrap().kind() == "mesh",
            "undo did not restore the mesh"
        );
        s.execute(Command::Undo, w, cx);
        ensure!(
            s.scene.object(block).unwrap().kind() == "part",
            "undo did not restore the part"
        );
        Ok(())
    })??;
    wait_for(window, cx, idle).await?;
    window.update(cx, |s, _, cx| {
        let (scene, history, selected, objects, settings, dirty) = saved;
        s.scene = scene;
        s.history = history;
        s.select_objects(objects, selected);
        s.settings = settings;
        s.dirty = dirty;
        s.invalidate(true, cx);
    })?;
    settle(window, cx).await?;
    println!(
        "cad_workflow=part_cut_guard_step_round_trip_part_mesh_part_undo_pass ({:.1} s)",
        started.elapsed().as_secs_f32()
    );
    Ok(())
}

fn material_field(prop: MaterialProp) -> Field {
    Field::Prop(Prop::Material(prop))
}
