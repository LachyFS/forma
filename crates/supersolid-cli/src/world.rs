//! `--world`: the light arriving from outside the scene, shared by
//! `solid render` and `solid blender` so both renderers see the same sky.
//!
//! * `constant` (or `scene`): the scene's `world.color` times
//!   `world.strength`, the renderer's default.
//! * `studio`, `courtyard`, `sunset`: Supersolid's procedural environments,
//!   importance sampled in Rendered and visible to the camera.
//! * `hdri:PATH` (or any path ending in `.hdr`): a Radiance HDR panorama.
//!
//! Environments rotate about +Y by `--world-rotation` degrees and scale by
//! `--world-strength`. `.supersolid` files have no saved environment setting
//! yet, so scripts pass these flags (see `scripts/shots/`).
use anyhow::{Result, ensure};
use clap::Args;
use serde::Serialize;
use std::path::PathBuf;
use supersolid_render::{PreviewSettings, RenderEnvironment, StudioLight};

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum World {
    /// The scene's constant world color and strength.
    Constant,
    /// A built-in procedural environment.
    Builtin { name: Builtin },
    /// A Radiance HDR panorama.
    Hdri { path: PathBuf },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Builtin {
    Studio,
    Courtyard,
    Sunset,
}

impl Builtin {
    pub fn studio_light(self) -> StudioLight {
        match self {
            Self::Studio => StudioLight::Studio,
            Self::Courtyard => StudioLight::Courtyard,
            Self::Sunset => StudioLight::Sunset,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Studio => "studio",
            Self::Courtyard => "courtyard",
            Self::Sunset => "sunset",
        }
    }
}

impl World {
    pub fn label(&self) -> String {
        match self {
            Self::Constant => "constant".into(),
            Self::Builtin { name } => name.name().into(),
            Self::Hdri { path } => format!("hdri:{}", path.display()),
        }
    }
}

/// Parse `constant|scene|studio|courtyard|sunset|hdri:PATH|PATH.hdr`.
pub fn parse_world(value: &str) -> Result<World, String> {
    let trimmed = value.trim();
    match trimmed.to_ascii_lowercase().as_str() {
        "constant" | "scene" => return Ok(World::Constant),
        "studio" => {
            return Ok(World::Builtin {
                name: Builtin::Studio,
            });
        }
        "courtyard" => {
            return Ok(World::Builtin {
                name: Builtin::Courtyard,
            });
        }
        "sunset" => {
            return Ok(World::Builtin {
                name: Builtin::Sunset,
            });
        }
        _ => {}
    }
    let path = trimmed
        .strip_prefix("hdri:")
        .map(str::to_owned)
        .or_else(|| {
            trimmed
                .to_ascii_lowercase()
                .ends_with(".hdr")
                .then(|| trimmed.to_owned())
        })
        .ok_or_else(|| {
            format!("unknown world `{value}` · constant, studio, courtyard, sunset or hdri:PATH")
        })?;
    if path.is_empty() {
        return Err("`hdri:` needs a path to a Radiance .hdr file".into());
    }
    Ok(World::Hdri {
        path: PathBuf::from(path),
    })
}

/// The `--world` flags of `render` and `blender`.
#[derive(Args, Clone, Debug)]
pub struct WorldOptions {
    /// constant (the scene's world color), studio, courtyard, sunset or
    /// hdri:PATH. Default: constant for rendered, studio for preview.
    #[arg(long, value_parser = parse_world)]
    pub world: Option<World>,
    /// Environment rotation about +Y, in degrees.
    #[arg(long, default_value_t = 0.0, allow_hyphen_values = true)]
    pub world_rotation: f32,
    /// Environment strength (radiance multiplier).
    #[arg(long, default_value_t = 1.0)]
    pub world_strength: f32,
}

impl Default for WorldOptions {
    fn default() -> Self {
        Self {
            world: None,
            world_rotation: 0.0,
            world_strength: 1.0,
        }
    }
}

impl WorldOptions {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.world_rotation.is_finite(),
            "--world-rotation must be a finite number of degrees"
        );
        ensure!(
            self.world_strength.is_finite() && self.world_strength >= 0.0,
            "--world-strength must be 0 or more"
        );
        if let Some(World::Hdri { path }) = &self.world {
            ensure!(
                path.is_file(),
                "HDR environment {} does not exist",
                path.display()
            );
            supersolid_render::validate_hdri(path)?;
        }
        Ok(())
    }

    /// The world, defaulting to `fallback` when `--world` was not given.
    pub fn resolved(&self, fallback: World) -> World {
        self.world.clone().unwrap_or(fallback)
    }

    /// Path tracing environment for Rendered; `None` is the constant world.
    pub fn environment(&self, world: &World) -> Option<RenderEnvironment> {
        let base = RenderEnvironment {
            rotation: self.world_rotation.to_radians(),
            strength: self.world_strength,
            ..RenderEnvironment::default()
        };
        match world {
            World::Constant => None,
            World::Builtin { name } => Some(RenderEnvironment {
                studio: name.studio_light(),
                ..base
            }),
            World::Hdri { path } => Some(RenderEnvironment {
                hdri_path: Some(path.clone()),
                ..base
            }),
        }
    }

    /// Material Preview lighting.
    pub fn preview(&self, world: &World) -> PreviewSettings {
        let base = PreviewSettings {
            rotation: self.world_rotation.to_radians(),
            strength: self.world_strength,
            ..PreviewSettings::default()
        };
        match world {
            World::Constant => PreviewSettings {
                use_scene_world: true,
                ..base
            },
            World::Builtin { name } => PreviewSettings {
                studio: name.studio_light(),
                ..base
            },
            World::Hdri { path } => PreviewSettings {
                hdri_path: Some(path.clone()),
                ..base
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worlds_parse() {
        assert_eq!(parse_world("constant"), Ok(World::Constant));
        assert_eq!(parse_world("scene"), Ok(World::Constant));
        assert_eq!(
            parse_world("Studio"),
            Ok(World::Builtin {
                name: Builtin::Studio
            })
        );
        assert_eq!(
            parse_world("hdri:/tmp/sky.hdr"),
            Ok(World::Hdri {
                path: "/tmp/sky.hdr".into()
            })
        );
        assert_eq!(
            parse_world("skies/noon.HDR"),
            Ok(World::Hdri {
                path: "skies/noon.HDR".into()
            })
        );
        assert!(parse_world("moon").is_err());
        assert!(parse_world("hdri:").is_err());
        let options = WorldOptions {
            world_rotation: 90.0,
            world_strength: 2.0,
            ..WorldOptions::default()
        };
        let env = options
            .environment(&World::Builtin {
                name: Builtin::Sunset,
            })
            .unwrap();
        assert_eq!(env.studio, StudioLight::Sunset);
        assert!((env.rotation - std::f32::consts::FRAC_PI_2).abs() < 1e-6);
        assert_eq!(env.strength, 2.0);
        assert!(options.environment(&World::Constant).is_none());
    }
}
