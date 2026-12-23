//! Displace modifier.
use super::{NoiseTexture, util};
use crate::Mesh;
use anyhow::{Result, ensure};
use glam::{Vec2, Vec3};
use serde::{Deserialize, Serialize};

/// Direction vertices move in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DisplaceDirection {
    /// Along the angle-weighted vertex normal.
    #[default]
    Normal,
    X,
    Y,
    Z,
}

/// Where the texture is sampled.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextureCoordinates {
    /// The vertex's local position.
    #[default]
    Local,
    /// The vertex's UV in the active map (from its first face corner),
    /// sampled in the plane z = 0. Falls back to local coordinates without
    /// a UV map.
    Uv,
}

/// Blender's Displace modifier: move each vertex by
/// `(texture - midlevel) * strength * weight` along a direction.
/// Without a texture the value is 1 everywhere, so the whole mesh shifts
/// by `(1 - midlevel) * strength` as in Blender.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DisplaceModifier {
    pub strength: f32,
    /// Texture value that causes no displacement.
    pub midlevel: f32,
    pub direction: DisplaceDirection,
    /// Built-in procedural noise (Supersolid has no image textures in
    /// modifiers yet).
    pub texture: Option<NoiseTexture>,
    pub texture_coordinates: TextureCoordinates,
    /// Scale displacement per vertex by this weight layer.
    pub vertex_group: Option<String>,
    pub invert_vertex_group: bool,
}

impl Default for DisplaceModifier {
    fn default() -> Self {
        Self {
            strength: 1.0,
            midlevel: 0.5,
            direction: DisplaceDirection::Normal,
            texture: Some(NoiseTexture::default()),
            texture_coordinates: TextureCoordinates::Local,
            vertex_group: None,
            invert_vertex_group: false,
        }
    }
}

impl DisplaceModifier {
    pub fn validate(&self) -> Result<()> {
        util::check_range(self.strength, -1.0e4, 1.0e4, "Strength")?;
        util::check_range(self.midlevel, -1.0e4, 1.0e4, "Midlevel")?;
        if let Some(texture) = &self.texture {
            texture.validate()?;
        }
        util::check_group_name(&self.vertex_group)
    }

    pub(crate) fn apply(&self, mesh: &Mesh) -> Result<Mesh> {
        self.validate()?;
        let weights = util::vertex_group_weights(
            mesh,
            self.vertex_group.as_deref(),
            self.invert_vertex_group,
        )?;
        let normals = match self.direction {
            DisplaceDirection::Normal => util::vertex_normals(mesh),
            _ => Vec::new(),
        };
        let coordinates = self.coordinates(mesh);
        let sampler = self.texture.as_ref().map(NoiseTexture::sampler);
        let mut output = mesh.clone();
        for (vertex, position) in output.positions.iter_mut().enumerate() {
            let value = sampler
                .as_ref()
                .map_or(1.0, |sampler| sampler.sample(coordinates[vertex]));
            let weight = weights.as_ref().map_or(1.0, |weights| weights[vertex]);
            let amount = (value - self.midlevel) * self.strength * weight;
            let direction = match self.direction {
                DisplaceDirection::Normal => normals[vertex],
                DisplaceDirection::X => Vec3::X,
                DisplaceDirection::Y => Vec3::Y,
                DisplaceDirection::Z => Vec3::Z,
            };
            *position += direction * amount;
        }
        ensure!(
            output
                .positions
                .iter()
                .all(|p| p.is_finite() && p.abs().max_element() <= 1.0e8),
            "Displacement moved vertices out of range"
        );
        output.validate()?;
        Ok(output)
    }

    fn coordinates(&self, mesh: &Mesh) -> Vec<Vec3> {
        match (self.texture_coordinates, mesh.active_uv_map()) {
            (TextureCoordinates::Uv, Some(map)) => {
                let mut uv = vec![None::<Vec2>; mesh.positions.len()];
                for (face, uvs) in mesh.faces.iter().zip(&map.uvs) {
                    for (&vertex, &corner) in face.iter().zip(uvs) {
                        let slot = &mut uv[vertex as usize];
                        if slot.is_none() {
                            *slot = Some(corner);
                        }
                    }
                }
                uv.into_iter()
                    .map(|uv| uv.map_or(Vec3::ZERO, |uv| uv.extend(0.0)))
                    .collect()
            }
            _ => mesh.positions.clone(),
        }
    }
}
