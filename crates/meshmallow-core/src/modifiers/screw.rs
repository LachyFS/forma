//! Screw modifier, on [`Mesh::screwed`].
use super::{EvalMode, ModifierContext, util};
use crate::{MAX_SCREW_TURNS, MAX_SPIN_STEPS, Mesh, ScrewOptions};
use anyhow::{Result, ensure};
use glam::{Mat4, Vec3};
use serde::{Deserialize, Serialize};
use std::f32::consts::TAU;

/// Blender's Screw modifier: sweep the mesh's open boundary edges around an
/// axis into a surface of revolution (or a helix with `screw_offset`),
/// keeping the mesh's faces as end caps so profiles with faces become
/// solids. See [`Mesh::screwed`] for the exact topology rules.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScrewModifier {
    /// Local axis to revolve around (0 = X, 1 = Y, 2 = Z). Meshmallow is
    /// +Y up, so the default is Y where Blender's is Z.
    pub axis: usize,
    /// Revolve around this object's origin and axis instead.
    pub axis_object: Option<u64>,
    /// Angle of one turn in radians (up to a full revolution).
    pub angle: f32,
    /// Translation along the axis per turn.
    pub screw_offset: f32,
    /// Number of turns (Blender's "Iterations").
    pub iterations: u32,
    /// Steps per turn in the viewport.
    pub steps: u32,
    /// Steps per turn for render evaluation.
    pub render_steps: u32,
    /// Weld the end onto the start of a full, unoffset turn.
    pub merge: bool,
}

impl Default for ScrewModifier {
    fn default() -> Self {
        Self {
            axis: 1,
            axis_object: None,
            angle: TAU,
            screw_offset: 0.0,
            iterations: 1,
            steps: 16,
            render_steps: 16,
            merge: true,
        }
    }
}

impl ScrewModifier {
    pub fn validate(&self) -> Result<()> {
        ensure!(self.axis < 3, "Screw axis must be X, Y or Z");
        util::check_range(self.angle, -TAU, TAU, "Screw angle")?;
        ensure!(self.angle.abs() > 1.0e-6, "Screw angle must be nonzero");
        util::check_range(self.screw_offset, -1.0e6, 1.0e6, "Screw offset")?;
        ensure!(
            (1..=MAX_SCREW_TURNS).contains(&self.iterations),
            "Screw iterations must be between 1 and {MAX_SCREW_TURNS}"
        );
        for steps in [self.steps, self.render_steps] {
            ensure!(
                (1..=MAX_SPIN_STEPS).contains(&steps),
                "Screw steps must be between 1 and {MAX_SPIN_STEPS}"
            );
        }
        Ok(())
    }

    pub(crate) fn apply(&self, mesh: &Mesh, context: &ModifierContext) -> Result<Mesh> {
        self.validate()?;
        let frame = match self.axis_object {
            Some(object) => context.relative_transform(object)?,
            None => Mat4::IDENTITY,
        };
        let axis = frame
            .transform_vector3(Vec3::AXES[self.axis])
            .normalize_or_zero();
        ensure!(axis != Vec3::ZERO, "The screw axis is degenerate");
        let steps = match context.mode {
            EvalMode::Viewport => self.steps,
            EvalMode::Render => self.render_steps,
        };
        // `screwed` bounds its own output before allocating.
        mesh.screwed(&ScrewOptions {
            axis_origin: frame.transform_point3(Vec3::ZERO),
            axis,
            angle: self.angle,
            steps,
            duplicate: false,
            merge_ends: self.merge,
            offset_per_turn: self.screw_offset,
            turns: self.iterations,
        })
    }
}
