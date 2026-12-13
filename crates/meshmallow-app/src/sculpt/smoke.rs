//! Native smoke workflow for Sculpt mode, through real keys and pointer
//! events: Ctrl Tab enters on the selected sphere, Remesh makes it dense,
//! a drag sculpts one undo step that restores exactly, the mask brush paints
//! and ⌥ A clears, F sizes the brush, and Ctrl Tab leaves.
use super::SculptCommand;
use crate::app::{Command, EditMode, Studio};
use crate::smoke::{keys, settle, wait_for};
use anyhow::{Result, ensure};
use gpui::{
    AsyncApp, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, WindowHandle, point, px,
};
use meshmallow_core::Primitive;
use meshmallow_core::sculpt::{Brush, MASK_LAYER};
use meshmallow_render::RenderMode;

fn positions(s: &Studio, id: u64) -> Vec<meshmallow_core::Vec3> {
    s.scene
        .object_mesh(id)
        .map(|mesh| mesh.positions.clone())
        .unwrap_or_default()
}

fn mask_total(s: &Studio, id: u64) -> f32 {
    s.scene
        .object_mesh(id)
        .and_then(|mesh| mesh.weight_layer(MASK_LAYER))
        .map_or(0.0, |layer| layer.weights.iter().sum())
}

/// Press at the viewport centre, drag `dx` pixels right, release.
fn drag(s: &mut Studio, w: &mut gpui::Window, cx: &mut gpui::Context<Studio>, dx: f32) {
    let bounds = s.bounds.get();
    let center = bounds.center();
    s.mouse_down(
        &MouseDownEvent {
            button: MouseButton::Left,
            position: center,
            ..Default::default()
        },
        w,
        cx,
    );
    for step in 1..=8 {
        s.mouse_move(
            &MouseMoveEvent {
                position: point(center.x + px(dx * step as f32 / 8.0), center.y),
                pressed_button: Some(MouseButton::Left),
                ..Default::default()
            },
            w,
            cx,
        );
    }
    s.sculpt_mouse_up(
        &MouseUpEvent {
            button: MouseButton::Left,
            position: point(center.x + px(dx), center.y),
            ..Default::default()
        },
        cx,
    );
}

pub(crate) async fn check_sculpt_workflow(
    window: WindowHandle<Studio>,
    cx: &mut AsyncApp,
) -> Result<()> {
    let (id, mode) = window.update(cx, |s, w, cx| {
        s.execute(Command::SetEditMode(EditMode::Object), w, cx);
        s.execute(Command::Add(Primitive::Sphere), w, cx);
        (s.selected, s.settings.mode)
    })?;
    let id = id.ok_or_else(|| anyhow::anyhow!("the new sphere was not selected"))?;
    settle(window, cx).await?;

    // Ctrl Tab enters on the selection, in matcap Solid shading.
    keys(window, &["ctrl-tab"], cx).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(
            s.sculpt_object() == Some(id),
            "Ctrl Tab did not enter Sculpt mode"
        );
        ensure!(
            s.settings.mode == RenderMode::Solid && s.settings.sculpt_matcap,
            "Sculpt mode did not switch to the matcap"
        );
        ensure!(
            s.sculpt
                .session
                .as_ref()
                .is_some_and(|session| session.is_coarse()),
            "a 512-face sphere should be offered a remesh"
        );
        Ok(())
    })??;
    println!("sculpt_enter_pass");

    // Remesh runs in the background and lands as one step.
    window.update(cx, |s, w, cx| {
        s.execute(Command::Sculpt(SculptCommand::Remesh), w, cx)
    })?;
    wait_for(window, cx, |s| {
        s.sculpt
            .session
            .as_ref()
            .is_some_and(|session| session.busy.is_none() && !session.is_coarse())
    })
    .await?;
    window.update(cx, |s, w, cx| {
        s.execute(Command::FrameSelected, w, cx);
    })?;
    settle(window, cx).await?;
    println!("sculpt_remesh_pass");

    // A drag across the sphere sculpts one undo step that restores exactly.
    let before = window.update(cx, |s, _, _| positions(s, id))?;
    window.update(cx, |s, w, cx| drag(s, w, cx, 90.0))?;
    let after = window.update(cx, |s, _, _| -> Result<Vec<meshmallow_core::Vec3>> {
        let after = positions(s, id);
        ensure!(
            after.len() == before.len(),
            "a stroke changed the vertex count"
        );
        let moved = before.iter().zip(&after).filter(|(a, b)| a != b).count();
        ensure!(moved > 20, "the stroke moved only {moved} vertices");
        Ok(after)
    })??;
    keys(window, &["cmd-z"], cx).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(s.is_sculpting(), "undo left Sculpt mode");
        ensure!(
            positions(s, id) == before,
            "undo did not restore the stroke exactly"
        );
        Ok(())
    })??;
    keys(window, &["cmd-shift-z"], cx).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(positions(s, id) == after, "redo did not reapply the stroke");
        Ok(())
    })??;
    println!("sculpt_stroke_undo_pass");

    // 9 picks the mask brush; a drag paints, ⌥ A clears.
    keys(window, &["9"], cx).await?;
    window.update(cx, |s, w, cx| -> Result<()> {
        ensure!(
            s.sculpt.brush == Brush::Mask,
            "9 did not pick the mask brush"
        );
        drag(s, w, cx, 60.0);
        ensure!(mask_total(s, id) > 1.0, "the mask brush painted nothing");
        Ok(())
    })??;
    keys(window, &["alt-a"], cx).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(mask_total(s, id) == 0.0, "⌥ A did not clear the mask");
        Ok(())
    })??;
    println!("sculpt_mask_pass");

    // F sizes the brush from the pointer; Return keeps it.
    let radius = window.update(cx, |s, _, _| s.sculpt.radius_px)?;
    keys(window, &["1", "f"], cx).await?;
    window.update(cx, |s, w, cx| {
        let center = s.bounds.get().center();
        s.last_mouse = crate::viewport::mouse_point(center);
        s.mouse_move(
            &MouseMoveEvent {
                position: point(center.x + px(40.0), center.y),
                ..Default::default()
            },
            w,
            cx,
        );
    })?;
    keys(window, &["enter"], cx).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(
            (s.sculpt.radius_px - radius).abs() > 1.0,
            "F did not change the brush radius"
        );
        ensure!(
            s.sculpt
                .session
                .as_ref()
                .is_some_and(|session| session.adjust.is_none()),
            "Return did not finish the radius drag"
        );
        Ok(())
    })??;
    println!("sculpt_radius_pass");

    // Ctrl Tab leaves and restores the shading mode.
    keys(window, &["ctrl-tab"], cx).await?;
    window.update(cx, |s, w, cx| -> Result<()> {
        ensure!(!s.is_sculpting(), "Ctrl Tab did not leave Sculpt mode");
        ensure!(
            s.settings.mode == mode,
            "leaving did not restore the shading mode"
        );
        ensure!(!s.settings.sculpt_matcap, "the matcap stayed on");
        s.execute(Command::SetEditMode(EditMode::Object), w, cx);
        s.scene.remove(id);
        s.select_objects(Default::default(), None);
        s.invalidate(true, cx);
        Ok(())
    })??;
    settle(window, cx).await?;
    println!("sculpt_workflow_pass");
    Ok(())
}
