//! Smooth and Laplacian Smooth modifiers, on [`Mesh::smoothed`] and
//! [`Mesh::laplacian_smoothed`].
use super::util;
use crate::{LaplacianSmoothOptions, MAX_SMOOTH_ITERATIONS, Mesh, SmoothVerticesOptions};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

/// Blender's Smooth modifier: uniform Laplacian smoothing of every vertex.
/// Only positions change.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SmoothModifier {
    /// Fraction of the way to the neighbour average per pass, -10 to 10.
    pub factor: f32,
    /// Number of passes (Blender's "Repeat"), 0 to 1000.
    pub iterations: u32,
    /// Which coordinates may change.
    pub axes: [bool; 3],
    /// Scale each vertex's movement by this weight layer.
    pub vertex_group: Option<String>,
    pub invert_vertex_group: bool,
}

impl Default for SmoothModifier {
    fn default() -> Self {
        Self {
            factor: 0.5,
            iterations: 1,
            axes: [true; 3],
            vertex_group: None,
            invert_vertex_group: false,
        }
    }
}

impl SmoothModifier {
    pub fn validate(&self) -> Result<()> {
        util::check_range(self.factor, -10.0, 10.0, "Smoothing factor")?;
        ensure!(
            self.iterations <= MAX_SMOOTH_ITERATIONS,
            "Smoothing repeats at most {MAX_SMOOTH_ITERATIONS} times"
        );
        util::check_group_name(&self.vertex_group)
    }

    pub(crate) fn apply(&self, mesh: &Mesh) -> Result<Mesh> {
        self.validate()?;
        let weights = util::vertex_group_weights(
            mesh,
            self.vertex_group.as_deref(),
            self.invert_vertex_group,
        )?;
        mesh.smoothed(
            weights.as_deref(),
            &SmoothVerticesOptions {
                factor: self.factor,
                iterations: self.iterations,
                axes: self.axes,
                preserve_boundary: false,
            },
        )
    }
}

/// Blender's Laplacian Smooth modifier: implicit cotangent-weighted
/// smoothing with optional volume preservation. `lambda` is normalized
/// (1 moves a vertex about halfway to its weighted neighbour average), so it
/// is not on Blender's scale.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LaplacianSmoothModifier {
    /// Strength of each implicit step, 0 to 1000.
    pub lambda: f32,
    /// Number of steps, 0 to 1000.
    pub iterations: u32,
    pub preserve_volume: bool,
    /// Cotangent weights (shape aware) instead of uniform ones.
    pub cotangent_weights: bool,
    /// Keep open boundary vertices in place.
    pub preserve_boundary: bool,
    pub axes: [bool; 3],
    pub vertex_group: Option<String>,
    pub invert_vertex_group: bool,
}

impl Default for LaplacianSmoothModifier {
    fn default() -> Self {
        let options = LaplacianSmoothOptions::default();
        Self {
            lambda: options.lambda,
            iterations: options.iterations,
            preserve_volume: options.preserve_volume,
            cotangent_weights: options.cotangent_weights,
            preserve_boundary: options.preserve_boundary,
            axes: options.axes,
            vertex_group: None,
            invert_vertex_group: false,
        }
    }
}

impl LaplacianSmoothModifier {
    pub fn validate(&self) -> Result<()> {
        util::check_range(self.lambda, 0.0, 1000.0, "Lambda")?;
        ensure!(
            self.iterations <= MAX_SMOOTH_ITERATIONS,
            "Smoothing repeats at most {MAX_SMOOTH_ITERATIONS} times"
        );
        util::check_group_name(&self.vertex_group)
    }

    pub(crate) fn apply(&self, mesh: &Mesh) -> Result<Mesh> {
        self.validate()?;
        let weights = util::vertex_group_weights(
            mesh,
            self.vertex_group.as_deref(),
            self.invert_vertex_group,
        )?;
        mesh.laplacian_smoothed(
            weights.as_deref(),
            &LaplacianSmoothOptions {
                lambda: self.lambda,
                iterations: self.iterations,
                preserve_volume: self.preserve_volume,
                cotangent_weights: self.cotangent_weights,
                preserve_boundary: self.preserve_boundary,
                axes: self.axes,
            },
        )
    }
}
