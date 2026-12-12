//! Decimate and Remesh modifiers, on [`Mesh::decimated`],
//! [`Mesh::limited_dissolve`] and [`Mesh::remeshed_voxel`].
use super::util;
use crate::{
    DecimateAxis, DecimateOptions, LimitedDissolveOptions, Mesh, MeshSelection, VoxelRemeshOptions,
};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::f32::consts::PI;

/// How the Decimate modifier reduces the mesh.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecimateMode {
    /// Quadric error edge collapse down to `ratio` of the triangles.
    #[default]
    Collapse,
    /// Limited dissolve: merge faces that meet at less than `angle_limit`.
    Planar,
}

/// Blender's Decimate modifier in Collapse or Planar mode. UVs, weights
/// and edge flags are kept on the surviving geometry.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DecimateModifier {
    pub mode: DecimateMode,
    /// Collapse: fraction of triangles to keep, 0 to 1 (a quad counts as
    /// two). 1 keeps the mesh.
    pub ratio: f32,
    /// Collapse: decimate symmetrically about this local axis plane.
    pub symmetry: Option<DecimateAxis>,
    /// Collapse: output triangles only instead of rejoining flat quads.
    pub triangulate: bool,
    /// Collapse: keep UV seams and UV island borders in shape.
    pub preserve_seams: bool,
    /// Collapse: weight layer restricting decimation (0 preserves).
    pub vertex_group: Option<String>,
    pub vertex_group_factor: f32,
    pub invert_vertex_group: bool,
    /// Planar: largest angle in radians between faces that merge.
    pub angle_limit: f32,
    /// Planar: do not merge across UV seams.
    pub delimit_seams: bool,
    /// Planar: do not merge across sharp edges.
    pub delimit_sharp: bool,
    /// Planar: do not merge across UV island borders.
    pub delimit_uvs: bool,
}

impl Default for DecimateModifier {
    fn default() -> Self {
        let collapse = DecimateOptions::default();
        let planar = LimitedDissolveOptions::default();
        Self {
            mode: DecimateMode::Collapse,
            ratio: collapse.ratio,
            symmetry: collapse.symmetry,
            triangulate: collapse.triangulate_result,
            preserve_seams: collapse.preserve_seams,
            vertex_group: None,
            vertex_group_factor: collapse.vertex_group_factor,
            invert_vertex_group: false,
            angle_limit: planar.angle_limit,
            delimit_seams: planar.delimit_seams,
            delimit_sharp: planar.delimit_sharp,
            delimit_uvs: planar.delimit_uvs,
        }
    }
}

impl DecimateModifier {
    pub fn validate(&self) -> Result<()> {
        util::check_range(self.ratio, 0.0, 1.0, "Decimate ratio")?;
        util::check_range(self.vertex_group_factor, 0.0, 1000.0, "Vertex group factor")?;
        util::check_range(self.angle_limit, 0.0, PI, "Decimate angle limit")?;
        util::check_group_name(&self.vertex_group)
    }

    pub(crate) fn apply(&self, mesh: &Mesh) -> Result<Mesh> {
        self.validate()?;
        match self.mode {
            DecimateMode::Collapse => mesh.decimated(&DecimateOptions {
                ratio: self.ratio,
                preserve_boundary: true,
                preserve_seams: self.preserve_seams,
                symmetry: self.symmetry,
                triangulate_result: self.triangulate,
                vertex_group: self.vertex_group.clone(),
                vertex_group_factor: self.vertex_group_factor,
                invert_vertex_group: self.invert_vertex_group,
            }),
            DecimateMode::Planar => {
                let mut output = mesh.clone();
                output.limited_dissolve(
                    &MeshSelection::new(),
                    &LimitedDissolveOptions {
                        angle_limit: self.angle_limit,
                        delimit_seams: self.delimit_seams,
                        delimit_sharp: self.delimit_sharp,
                        delimit_uvs: self.delimit_uvs,
                    },
                )?;
                Ok(output)
            }
        }
    }
}

/// Blender's Remesh modifier in Voxel mode: rebuild the surface as an even
/// quad mesh from a voxel grid. Bounded by `max_voxels`; UVs are dropped
/// and weights are copied from the nearest original vertex.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RemeshModifier {
    /// Edge length of a voxel in object units.
    pub voxel_size: f32,
    /// Simplify flat regions afterwards, 0 to 1 (fraction of a voxel the
    /// surface may move).
    pub adaptivity: f32,
    /// Most grid points the remesh may sample.
    pub max_voxels: u64,
    pub transfer_weights: bool,
}

impl Default for RemeshModifier {
    fn default() -> Self {
        let options = VoxelRemeshOptions::default();
        Self {
            voxel_size: options.voxel_size,
            adaptivity: options.adaptivity,
            max_voxels: options.max_voxels,
            transfer_weights: options.transfer_weights,
        }
    }
}

/// Largest voxel budget a remesh may use (2^27 grid points).
pub const MAX_REMESH_VOXELS: u64 = 1 << 27;

impl RemeshModifier {
    pub fn validate(&self) -> Result<()> {
        util::check_range(self.voxel_size, 1.0e-6, 1.0e6, "Voxel size")?;
        util::check_range(self.adaptivity, 0.0, 1.0, "Adaptivity")?;
        ensure!(
            (1..=MAX_REMESH_VOXELS).contains(&self.max_voxels),
            "The voxel budget must be between 1 and {MAX_REMESH_VOXELS}"
        );
        Ok(())
    }

    pub(crate) fn apply(&self, mesh: &Mesh) -> Result<Mesh> {
        self.validate()?;
        mesh.remeshed_voxel(&VoxelRemeshOptions {
            voxel_size: self.voxel_size,
            adaptivity: self.adaptivity,
            max_voxels: self.max_voxels,
            transfer_weights: self.transfer_weights,
        })
    }
}
