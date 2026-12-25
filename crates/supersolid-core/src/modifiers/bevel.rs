//! Bevel modifier, on [`Mesh::bevel`].
use super::util;
use crate::{
    BevelAffect, BevelMiter, BevelOptions, BevelWidthMode, Mesh, MeshSelection, MeshTopology,
};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Which edges or vertices the Bevel modifier rounds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BevelLimitMethod {
    /// Every edge (or every vertex of a face).
    None,
    /// Manifold edges whose faces meet at more than `angle_limit`, or their
    /// vertices.
    #[default]
    Angle,
    /// Edges with both vertices in `vertex_group` (weight above zero), or
    /// the vertices in it.
    VertexGroup,
}

/// Blender's Bevel modifier: round edges or corners chosen by angle or
/// vertex group, with sharp miters. Attributes follow the bevel operator:
/// UVs and weights are interpolated across the new faces.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BevelModifier {
    pub affect: BevelAffect,
    /// Bevel size in mesh units (a percentage for `Percent`). 0 leaves the
    /// mesh as it is.
    pub width: f32,
    pub width_mode: BevelWidthMode,
    /// Faces across each bevel, 1 to [`crate::MAX_BEVEL_SEGMENTS`].
    pub segments: u32,
    /// Profile shape: 0.5 is round, 0.25 a straight chamfer.
    pub profile: f32,
    pub limit_method: BevelLimitMethod,
    /// Radians, for [`BevelLimitMethod::Angle`]. Default 30 degrees.
    pub angle_limit: f32,
    /// Weight layer for [`BevelLimitMethod::VertexGroup`].
    pub vertex_group: Option<String>,
    pub invert_vertex_group: bool,
    /// Shrink the width so neighbouring bevels never overlap.
    pub clamp_overlap: bool,
    pub loop_slide: bool,
}

impl Default for BevelModifier {
    fn default() -> Self {
        let options = BevelOptions::default();
        Self {
            affect: options.affect,
            width: options.width,
            width_mode: options.width_mode,
            segments: options.segments,
            profile: options.profile,
            limit_method: BevelLimitMethod::Angle,
            angle_limit: 30f32.to_radians(),
            vertex_group: None,
            invert_vertex_group: false,
            clamp_overlap: options.clamp_overlap,
            loop_slide: options.loop_slide,
        }
    }
}

impl BevelModifier {
    fn options(&self) -> BevelOptions {
        BevelOptions {
            affect: self.affect,
            width: self.width,
            width_mode: self.width_mode,
            segments: self.segments,
            profile: self.profile,
            clamp_overlap: self.clamp_overlap,
            loop_slide: self.loop_slide,
            miter_outer: BevelMiter::Sharp,
            miter_inner: BevelMiter::Sharp,
        }
    }

    pub fn validate(&self) -> Result<()> {
        util::check_range(self.width, 0.0, 1.0e6, "Bevel width")?;
        let mut options = self.options();
        if options.width == 0.0 {
            // No bevel: fine for a modifier, though the operator rejects it.
            options.width = 1.0;
        }
        options.check()?;
        util::check_range(
            self.angle_limit,
            0.0,
            std::f32::consts::PI,
            "Bevel angle limit",
        )?;
        util::check_group_name(&self.vertex_group)?;
        ensure!(
            self.limit_method != BevelLimitMethod::VertexGroup || self.vertex_group.is_some(),
            "Choose a vertex group to limit the bevel"
        );
        Ok(())
    }

    pub(crate) fn apply(&self, mesh: &Mesh) -> Result<Mesh> {
        self.validate()?;
        mesh.validate()?;
        let selection = self.selection(mesh)?;
        if selection.is_empty() || self.width == 0.0 {
            return Ok(mesh.clone());
        }
        let mut output = mesh.clone();
        output.bevel(&selection, &self.options())?;
        Ok(output)
    }

    /// The edges or vertices to bevel.
    fn selection(&self, mesh: &Mesh) -> Result<MeshSelection> {
        let edges: BTreeSet<[u32; 2]> = match self.limit_method {
            BevelLimitMethod::Angle => mesh.edges_above_angle(self.angle_limit),
            BevelLimitMethod::None => {
                let topology = MeshTopology::new(mesh);
                (0..topology.edge_count())
                    .map(|edge| topology.edge(edge))
                    .collect()
            }
            BevelLimitMethod::VertexGroup => {
                let weights = util::vertex_group_weights(
                    mesh,
                    self.vertex_group.as_deref(),
                    self.invert_vertex_group,
                )?
                .unwrap_or_default();
                let inside = |v: u32| weights.get(v as usize).is_some_and(|&w| w > 0.0);
                if self.affect == BevelAffect::Vertices {
                    let mut used = vec![false; mesh.positions.len()];
                    for &v in mesh.faces.iter().flatten() {
                        used[v as usize] = true;
                    }
                    return Ok(MeshSelection::from_vertices(
                        (0..mesh.positions.len() as u32).filter(|&v| used[v as usize] && inside(v)),
                    ));
                }
                let topology = MeshTopology::new(mesh);
                (0..topology.edge_count())
                    .map(|edge| topology.edge(edge))
                    .filter(|&[a, b]| inside(a) && inside(b))
                    .collect()
            }
        };
        Ok(match self.affect {
            BevelAffect::Edges => MeshSelection::from_edges(edges),
            BevelAffect::Vertices => MeshSelection::from_vertices(edges.into_iter().flatten()),
        })
    }
}
