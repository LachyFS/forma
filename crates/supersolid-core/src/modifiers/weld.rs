//! Weld modifier.
use super::util;
use crate::{Mesh, MeshTopology};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Which vertices may merge.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WeldMode {
    /// Any vertices closer than the distance (Merge by Distance).
    #[default]
    All,
    /// Only the two ends of an edge shorter than the distance (collapses
    /// short edges without joining separate parts).
    Connected,
}

/// Blender's Weld modifier: merge nearby vertices. Corner UVs stay per
/// face, weights average, and faces that collapse are removed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WeldModifier {
    pub merge_distance: f32,
    pub mode: WeldMode,
    /// Only vertices with a nonzero weight in this layer merge.
    pub vertex_group: Option<String>,
    pub invert_vertex_group: bool,
}

impl Default for WeldModifier {
    fn default() -> Self {
        Self {
            merge_distance: 0.001,
            mode: WeldMode::All,
            vertex_group: None,
            invert_vertex_group: false,
        }
    }
}

impl WeldModifier {
    pub fn validate(&self) -> Result<()> {
        util::check_range(self.merge_distance, 0.0, 1.0e4, "Merge distance")?;
        util::check_group_name(&self.vertex_group)
    }

    pub(crate) fn apply(&self, mesh: &Mesh) -> Result<Mesh> {
        self.validate()?;
        let weights = util::vertex_group_weights(
            mesh,
            self.vertex_group.as_deref(),
            self.invert_vertex_group,
        )?;
        let allowed = |vertex: u32| {
            weights
                .as_ref()
                .is_none_or(|weights| weights[vertex as usize] > 0.0)
        };
        let mut output = mesh.clone();
        match self.mode {
            WeldMode::All => {
                let subset: Option<BTreeSet<u32>> = weights.as_ref().map(|_| {
                    (0..mesh.positions.len() as u32)
                        .filter(|&v| allowed(v))
                        .collect()
                });
                output.merge_by_distance(subset.as_ref(), self.merge_distance)?;
            }
            WeldMode::Connected => {
                let topology = MeshTopology::new(mesh);
                let mut parent: Vec<u32> = (0..mesh.positions.len() as u32).collect();
                for &[a, b] in topology.edges() {
                    if !allowed(a) || !allowed(b) {
                        continue;
                    }
                    let length = mesh.positions[a as usize].distance(mesh.positions[b as usize]);
                    if length <= self.merge_distance {
                        let (ra, rb) = (find(&mut parent, a), find(&mut parent, b));
                        if ra != rb {
                            // The lowest index survives, like Merge by Distance.
                            let (low, high) = (ra.min(rb), ra.max(rb));
                            parent[high as usize] = low;
                        }
                    }
                }
                let target: Vec<u32> = (0..parent.len() as u32)
                    .map(|v| find(&mut parent, v))
                    .collect();
                if target.iter().enumerate().any(|(v, &t)| t as usize != v) {
                    output.weld_vertices(&target)?;
                }
            }
        }
        Ok(output)
    }
}

fn find(parent: &mut [u32], vertex: u32) -> u32 {
    let mut root = vertex;
    while parent[root as usize] != root {
        root = parent[root as usize];
    }
    let mut current = vertex;
    while parent[current as usize] != root {
        let next = parent[current as usize];
        parent[current as usize] = root;
        current = next;
    }
    root
}
