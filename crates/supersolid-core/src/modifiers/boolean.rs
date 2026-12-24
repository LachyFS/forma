//! Boolean modifier, on [`Mesh::boolean`].
use super::ModifierContext;
use crate::{BooleanOperation, BooleanOptions, EmptyResult, Mesh};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// Blender's Boolean modifier (Exact solver, Object operand): union,
/// difference or intersection with another mesh object's evaluated mesh,
/// placed by the two objects' world transforms. Without an object the input
/// passes through unchanged, as in Blender.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BooleanModifier {
    pub operation: BooleanOperation,
    /// The mesh object to combine with.
    pub object: Option<u64>,
    /// Weigh every triangle when telling inside from outside, for damaged
    /// operands. Slower.
    pub hole_tolerant: bool,
}

impl BooleanModifier {
    pub fn validate(&self) -> Result<()> {
        Ok(())
    }

    pub(crate) fn apply(&self, mesh: &Mesh, context: &ModifierContext) -> Result<Mesh> {
        let Some(object) = self.object else {
            return Ok(mesh.clone());
        };
        let transform = context.relative_transform(object)?;
        let source = context.evaluated_mesh(object)?;
        if source.faces.is_empty() {
            // Its own modifiers left nothing of it.
            return match self.operation {
                BooleanOperation::Intersect => Err(EmptyResult.into()),
                BooleanOperation::Union | BooleanOperation::Difference => Ok(mesh.clone()),
            };
        }
        // Bring the operand into this object's space; reflections keep its
        // faces outward.
        let mut operand = Mesh::default();
        operand
            .append(source, transform)
            .context("The boolean object cannot be placed in this object's space")?;
        mesh.boolean(
            &operand,
            self.operation,
            &BooleanOptions {
                hole_tolerant: self.hole_tolerant,
            },
        )
    }
}
