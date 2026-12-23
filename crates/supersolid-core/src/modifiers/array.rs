//! Array modifier.
use super::{ModifierContext, util};
use crate::{Mesh, MeshBuilder};
use anyhow::{Result, ensure};
use glam::{Mat4, Vec3};
use serde::{Deserialize, Serialize};

/// Most copies an array may make (the vertex and face limits usually bind
/// first).
pub const MAX_ARRAY_COUNT: u32 = 100_000;

/// Blender's Array modifier (fixed count): repeat the mesh `count` times,
/// each copy offset from the previous one by the combined relative,
/// constant and object offsets.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ArrayModifier {
    /// Total number of copies including the original (1 to 100,000).
    pub count: u32,
    /// Offset each copy by `relative_offset` times the mesh's bounding box
    /// size on each axis.
    pub use_relative_offset: bool,
    pub relative_offset: Vec3,
    /// Offset each copy by `constant_offset` in local units.
    pub use_constant_offset: bool,
    pub constant_offset: Vec3,
    /// Also apply `offset_object`'s transform relative to the modified
    /// object to each successive copy (rotating arrays around an empty).
    pub use_object_offset: bool,
    pub offset_object: Option<u64>,
    /// Weld vertices of neighbouring copies closer than `merge_distance`.
    pub merge: bool,
    /// With `merge`, also weld the last copy onto the first.
    pub merge_first_last: bool,
    pub merge_distance: f32,
    /// Added to the UVs of copy `i`, times `i`.
    pub uv_offset: [f32; 2],
}

impl Default for ArrayModifier {
    fn default() -> Self {
        Self {
            count: 2,
            use_relative_offset: true,
            relative_offset: Vec3::X,
            use_constant_offset: false,
            constant_offset: Vec3::X,
            use_object_offset: false,
            offset_object: None,
            merge: false,
            merge_first_last: false,
            merge_distance: 0.01,
            uv_offset: [0.0; 2],
        }
    }
}

impl ArrayModifier {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            (1..=MAX_ARRAY_COUNT).contains(&self.count),
            "Array count must be between 1 and {MAX_ARRAY_COUNT}"
        );
        for value in self
            .relative_offset
            .to_array()
            .into_iter()
            .chain(self.constant_offset.to_array())
        {
            util::check_range(value, -1.0e6, 1.0e6, "Array offsets")?;
        }
        util::check_range(self.merge_distance, 0.0, 1.0e4, "Merge distance")?;
        for offset in self.uv_offset {
            util::check_range(offset, -1.0e4, 1.0e4, "UV offset")?;
        }
        Ok(())
    }

    /// The transform from one copy to the next.
    fn step(&self, mesh: &Mesh, context: &ModifierContext) -> Result<Mat4> {
        let mut translation = Vec3::ZERO;
        if self.use_constant_offset {
            translation += self.constant_offset;
        }
        if self.use_relative_offset && !mesh.positions.is_empty() {
            let (min, max) = mesh.positions.iter().fold(
                (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
                |(min, max), &p| (min.min(p), max.max(p)),
            );
            translation += self.relative_offset * (max - min);
        }
        let object = match (self.use_object_offset, self.offset_object) {
            (true, Some(object)) => context.relative_transform(object)?,
            _ => Mat4::IDENTITY,
        };
        Ok(Mat4::from_translation(translation) * object)
    }

    pub(crate) fn apply(&self, mesh: &Mesh, context: &ModifierContext) -> Result<Mesh> {
        self.validate()?;
        let count = self.count as usize;
        let vertex_count = mesh.positions.len();
        let face_count = mesh.faces.len();
        util::ensure_budget(
            vertex_count as u128 * count as u128,
            face_count as u128 * count as u128,
        )?;
        let step = self.step(mesh, context)?;
        let mut transforms = Vec::with_capacity(count);
        let mut current = Mat4::IDENTITY;
        for _ in 0..count {
            transforms.push(current);
            current *= step;
        }
        let mut builder = MeshBuilder::new(mesh);
        let mut face = Vec::new();
        for transform in &transforms {
            let base = builder.vertex_count() as u32;
            for (vertex, &position) in mesh.positions.iter().enumerate() {
                builder.add_vertex(
                    transform.transform_point3(position),
                    &[(vertex as u32, 1.0)],
                );
            }
            let flip = transform.determinant() < 0.0;
            for (index, source) in mesh.faces.iter().enumerate() {
                face.clear();
                face.extend(source.iter().map(|&vertex| base + vertex));
                if flip {
                    face.reverse();
                }
                builder.add_face(face.clone(), Some(index));
            }
        }
        let mut output = builder.finish_unchecked();
        ensure!(
            output.positions.iter().all(|p| p.is_finite()),
            "The array offsets produce non-finite positions"
        );
        if self.uv_offset != [0.0; 2] {
            for map in &mut output.attributes.uv_maps {
                for (face, uvs) in map.uvs.iter_mut().enumerate() {
                    let copy = (face / face_count.max(1)) as f32;
                    for uv in uvs {
                        uv.x += self.uv_offset[0] * copy;
                        uv.y += self.uv_offset[1] * copy;
                    }
                }
            }
        }
        let mut target: Vec<u32> = (0..output.positions.len() as u32).collect();
        let mut merged = false;
        if self.merge && count > 1 {
            // Pairs are found once between the first two copies and reused
            // for every neighbouring pair, as in Blender.
            let grid = util::PointGrid::new(&mesh.positions, self.merge_distance);
            let pairs: Vec<Option<u32>> = mesh
                .positions
                .iter()
                .map(|&p| grid.nearest_within(step.transform_point3(p), self.merge_distance))
                .collect();
            for copy in 1..count {
                for (vertex, pair) in pairs.iter().enumerate() {
                    if let Some(other) = pair {
                        target[copy * vertex_count + vertex] =
                            ((copy - 1) * vertex_count) as u32 + other;
                        merged = true;
                    }
                }
            }
            if self.merge_first_last && count > 2 {
                let last = transforms[count - 1];
                for (vertex, &position) in mesh.positions.iter().enumerate() {
                    let index = (count - 1) * vertex_count + vertex;
                    if target[index] != index as u32 {
                        continue;
                    }
                    if let Some(other) =
                        grid.nearest_within(last.transform_point3(position), self.merge_distance)
                    {
                        target[index] = other;
                        merged = true;
                    }
                }
            }
        }
        if merged {
            output.weld_vertices(&target)?;
        } else {
            output.validate()?;
        }
        Ok(output)
    }
}
