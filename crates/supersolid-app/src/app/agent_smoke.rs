//! Native regression checks for an agent and the user working at once.
use super::{Command, EditMode, Studio, agent::StudioHandle};
use crate::smoke::{keys, settle};
use anyhow::{Result, ensure};
use gpui::{AsyncApp, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, WindowHandle};
use gpui::{point, px};
use supersolid_core::ops::{AddOp, Op, RemoveOp};
use supersolid_core::{Primitive, Vec3};

fn positions(s: &Studio, id: u64) -> Vec<Vec3> {
    s.scene
        .object_mesh(id)
        .map(|mesh| mesh.positions.clone())
        .unwrap_or_default()
}

/// Press at the viewport's centre and drag, keeping the button down.
fn press_and_drag(s: &mut Studio, w: &mut gpui::Window, cx: &mut gpui::Context<Studio>) {
    let center = s.bounds.get().center();
    let press = MouseDownEvent {
        button: MouseButton::Left,
        position: center,
        ..Default::default()
    };
    s.mouse_down(&press, w, cx);
    for step in 1..=8 {
        let drag = MouseMoveEvent {
            position: point(center.x + px(5. * step as f32), center.y),
            pressed_button: Some(MouseButton::Left),
            ..Default::default()
        };
        s.mouse_move(&drag, w, cx);
    }
}

fn release(s: &mut Studio, cx: &mut gpui::Context<Studio>) {
    let up = MouseUpEvent {
        button: MouseButton::Left,
        position: s.bounds.get().center(),
        ..Default::default()
    };
    s.sculpt_mouse_up(&up, cx);
}

pub(crate) async fn check(window: WindowHandle<Studio>, cx: &mut AsyncApp) -> Result<()> {
    let agent = StudioHandle::new(window);
    let add = || [Op::Add(AddOp::default())];
    let refused = |result: Result<_>, doing: &str| -> Result<()> {
        let error = result.err().map(|error| error.to_string());
        ensure!(
            error.as_deref().is_some_and(|text| text.contains(doing)),
            "an agent's edit was not refused while the user was {doing}: {error:?}"
        );
        Ok(())
    };
    let add_object =
        |s: &mut Studio, w: &mut gpui::Window, cx: &mut gpui::Context<Studio>, kind| {
            s.execute(Command::SetEditMode(EditMode::Object), w, cx);
            s.execute(Command::Add(kind), w, cx);
            s.selected.expect("the new object is selected")
        };

    // Esc puts back the scene from before the width drag.
    window.update(cx, |s, w, cx| add_object(s, w, cx, Primitive::Cube))?;
    settle(window, cx).await?;
    keys(window, &["cmd-b"], cx).await?;
    refused(
        cx.update(|cx| agent.apply(cx, &add())),
        "setting a bevel width",
    )?;
    keys(window, &["escape"], cx).await?;
    let count = window.update(cx, |s, _, _| s.scene.objects.len())?;
    cx.update(|cx| agent.apply(cx, &add()))?;
    ensure!(
        window.update(cx, |s, _, _| s.scene.objects.len())? == count + 1,
        "an agent's edit after the width drag was lost"
    );

    // A mesh tool writes into the object it started on at every move.
    let cube = window.update(cx, |s, w, cx| add_object(s, w, cx, Primitive::Cube))?;
    keys(window, &["tab", "3", "a", "i"], cx).await?;
    let running = window.update(cx, |s, _, _| {
        s.model.tool.is_some() || s.transform_drag.is_some()
    })?;
    ensure!(running, "I did not start an inset");
    let remove = [Op::Remove(RemoveOp {
        target: cube.to_string(),
        ..Default::default()
    })];
    refused(cx.update(|cx| agent.apply(cx, &remove)), "")?;
    keys(window, &["escape", "tab"], cx).await?;
    cx.update(|cx| agent.apply(cx, &remove))?;

    // Sculpt mode works on a copy of the mesh in the scene.
    let clay = window.update(cx, |s, w, cx| add_object(s, w, cx, Primitive::Sphere))?;
    keys(window, &["f", "ctrl-tab"], cx).await?;
    settle(window, cx).await?;
    let round = window.update(cx, |s, w, cx| {
        let round = positions(s, clay);
        press_and_drag(s, w, cx);
        round
    })?;
    refused(cx.update(|cx| agent.apply(cx, &add())), "sculpting")?;
    let undone = cx.update(|cx| agent.undo(cx));
    refused(undone.map(|_| Vec::new()), "sculpting")?;
    window.update(cx, |s, _, cx| release(s, cx))?;
    ensure!(
        window.update(cx, |s, _, _| positions(s, clay))? != round,
        "the stroke did not change the mesh"
    );
    ensure!(
        cx.update(|cx| agent.undo(cx))?,
        "undo said that taking back a stroke changed nothing"
    );
    ensure!(
        window.update(cx, |s, _, _| positions(s, clay))? == round,
        "undo did not take the stroke back"
    );
    let mut moved = cx.update(|cx| agent.read_scene(cx, Clone::clone))?;
    moved.object_mut(clay).unwrap().transform.translation.x += 3.;
    cx.update(|cx| agent.commit_scene(cx, moved, &[clay], "Moved"))?;
    window.update(cx, |s, _, _| -> Result<()> {
        let session = s.sculpt.session.as_ref();
        ensure!(
            session.map(|session| session.transform) == s.scene.world_transform(clay),
            "brushes still aim where the object was before the agent moved it"
        );
        Ok(())
    })??;
    cx.update(|cx| agent.new_scene(cx, false))?;
    ensure!(
        !window.update(cx, |s, _, _| s.is_sculpting())?,
        "Sculpt mode outlived its scene"
    );
    keys(window, &["d"], cx).await?;
    ensure!(
        window.update(cx, |s, _, _| s.is_drawing())?,
        "D did not enter Draw mode"
    );
    cx.update(|cx| agent.new_scene(cx, true))?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(
            !s.is_drawing() && s.scene.objects.is_empty(),
            "Draw mode outlived its scene"
        );
        Ok(())
    })??;
    println!("agents=wait_for_gestures,sculpt_undo_reported,sculpt_and_draw_follow_the_scene PASS");
    Ok(())
}
