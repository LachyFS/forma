//! Native smoke workflow for the edit tools, through real keystrokes: ⌘B
//! adds a Bevel modifier as one undo step, Edit mode draws and picks the
//! cage, the Selection median moves the selection, O toggles proportional editing, U unwraps, ⌘R starts and Esc
//! cancels a loop cut without touching the mesh.
use crate::app::{Command, EditMode, Studio};
use crate::smoke::{keys, settle, wait_for};
use anyhow::{Result, ensure};
use gpui::{AsyncApp, WindowHandle};
use meshmallow_core::Primitive;

fn modifier_count(s: &Studio, id: u64) -> usize {
    s.scene.object_modifiers(id).map_or(0, |stack| stack.len())
}

pub(crate) async fn check_edit_tools_workflow(
    window: WindowHandle<Studio>,
    cx: &mut AsyncApp,
) -> Result<()> {
    let id = window.update(cx, |s, w, cx| {
        s.execute(Command::SetEditMode(EditMode::Object), w, cx);
        s.execute(Command::Add(Primitive::Cube), w, cx);
        s.selected
    })?;
    let id = id.ok_or_else(|| anyhow::anyhow!("the new cube was not selected"))?;
    settle(window, cx).await?;

    // ⌘B in Object mode: a Bevel modifier with a live width drag; Return
    // keeps it and one undo removes it.
    keys(window, &["cmd-b"], cx).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(
            modifier_count(s, id) == 1,
            "⌘B did not add a Bevel modifier"
        );
        ensure!(
            s.model.modifiers.width_drag.is_some(),
            "⌘B did not start the width drag"
        );
        Ok(())
    })??;
    keys(window, &["enter"], cx).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(
            s.model.modifiers.width_drag.is_none(),
            "Return did not keep the bevel"
        );
        ensure!(modifier_count(s, id) == 1, "Return lost the Bevel modifier");
        Ok(())
    })??;
    keys(window, &["cmd-z"], cx).await?;
    wait_for(window, cx, |s| modifier_count(s, id) == 0).await?;
    keys(window, &["cmd-shift-z"], cx).await?;
    wait_for(window, cx, |s| modifier_count(s, id) == 1).await?;
    println!("edit_modifier_undo_pass");

    // Edit mode on the cage: the selection indexes the 8-vertex cube even
    // though the bevelled result has more.
    keys(window, &["tab", "3", "a"], cx).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(s.edit_mode == EditMode::Face, "3 did not enter face mode");
        ensure!(s.cage_overlay_active(), "the modifier cage is not drawn");
        let cage = s.selected_cage().map(|cage| cage.mesh.faces.len());
        ensure!(cage == Some(6), "edit mode is not on the cage: {cage:?}");
        Ok(())
    })??;

    // Selection: the median of the selected vertices, typed, moves them
    // as one undo step.
    let start = window
        .update(cx, |s, _, _| s.selection_center())?
        .ok_or_else(|| anyhow::anyhow!("no selection median in Edit mode"))?;
    window.update(cx, |s, _, cx| s.move_selection_median(0, start.x + 0.5, cx))?;
    window.update(cx, |s, _, _| -> Result<()> {
        let moved = s.selection_center().unwrap_or(start);
        ensure!(
            (moved.x - start.x - 0.5).abs() < 1e-4 && (moved.y - start.y).abs() < 1e-4,
            "the median did not move the selection: {start} to {moved}"
        );
        Ok(())
    })??;
    keys(window, &["cmd-z"], cx).await?;
    wait_for(window, cx, |s| {
        s.selection_center()
            .is_some_and(|center| (center - start).length() < 1e-4)
    })
    .await?;
    println!("edit_selection_median_pass");

    // O toggles proportional editing and back.
    let before = window.update(cx, |s, _, _| s.model.proportional.enabled)?;
    keys(window, &["o"], cx).await?;
    let toggled = window.update(cx, |s, _, _| s.model.proportional.enabled)?;
    ensure!(toggled != before, "O did not toggle proportional editing");
    keys(window, &["o"], cx).await?;

    // U opens the UV menu; its first entry unwraps the selected faces.
    keys(window, &["u"], cx).await?;
    ensure!(
        window.update(cx, |s, _, _| s.model.menu.is_some())?,
        "U did not open the UV menu"
    );
    keys(window, &["enter"], cx).await?;
    wait_for(window, cx, |s| {
        s.model.menu.is_none()
            && s.scene
                .object_mesh(id)
                .is_some_and(|mesh| mesh.active_uv_map().is_some())
    })
    .await?;
    println!("edit_uv_unwrap_pass");

    // ⌘R starts a loop cut; Esc leaves the mesh as it was.
    let faces = window.update(cx, |s, _, _| s.scene.object_mesh(id).map(|m| m.faces.len()))?;
    keys(window, &["cmd-r"], cx).await?;
    ensure!(
        window.update(cx, |s, _, _| s.model.tool.is_some())?,
        "⌘R did not start the loop cut"
    );
    keys(window, &["escape"], cx).await?;
    window.update(cx, |s, _, _| -> Result<()> {
        ensure!(s.model.tool.is_none(), "Esc did not cancel the loop cut");
        let after = s.scene.object_mesh(id).map(|m| m.faces.len());
        ensure!(after == faces, "a cancelled loop cut changed the mesh");
        Ok(())
    })??;
    keys(window, &["tab"], cx).await?;
    window.update(cx, |s, w, cx| {
        s.execute(Command::SetEditMode(EditMode::Object), w, cx);
        s.scene.remove(id);
        s.select_objects(Default::default(), None);
        s.invalidate(true, cx);
    })?;
    println!("edit_tools_workflow_pass");
    Ok(())
}
