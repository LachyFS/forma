//! Procedural noise textures for the Displace modifier.
use super::util;
use anyhow::{Result, ensure};
use glam::Vec3;
use serde::{Deserialize, Serialize};

/// Most noise octaves.
pub const MAX_NOISE_OCTAVES: u32 = 16;

/// How octaves of gradient noise are combined.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoiseKind {
    /// Fractal Brownian motion, smooth clouds (Blender Clouds, soft).
    #[default]
    Fbm,
    /// Sum of absolute octaves, billowy (Blender Clouds, hard).
    Turbulence,
    /// Inverted absolute octaves, sharp ridges.
    Ridged,
}

/// A seeded 3D Perlin gradient noise texture in the range 0 to 1, sampled
/// at texture coordinates (by default the vertex's local position).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NoiseTexture {
    pub kind: NoiseKind,
    /// Feature size in coordinate units (Blender's "Size"); coordinates are
    /// divided by it.
    pub size: f32,
    /// Number of octaves (1 to 16; Blender's "Depth" plus one).
    pub octaves: u32,
    /// Frequency multiplier between octaves.
    pub lacunarity: f32,
    /// Amplitude multiplier between octaves.
    pub gain: f32,
    pub seed: u32,
    /// Added to coordinates before scaling, to slide the pattern.
    pub offset: Vec3,
}

impl Default for NoiseTexture {
    fn default() -> Self {
        Self {
            kind: NoiseKind::Fbm,
            size: 0.25,
            octaves: 3,
            lacunarity: 2.0,
            gain: 0.5,
            seed: 0,
            offset: Vec3::ZERO,
        }
    }
}

impl NoiseTexture {
    pub fn validate(&self) -> Result<()> {
        util::check_range(self.size, 1.0e-4, 1.0e6, "Noise size")?;
        ensure!(
            (1..=MAX_NOISE_OCTAVES).contains(&self.octaves),
            "Noise octaves must be between 1 and {MAX_NOISE_OCTAVES}"
        );
        util::check_range(self.lacunarity, 1.0, 16.0, "Noise lacunarity")?;
        util::check_range(self.gain, 0.0, 1.0, "Noise gain")?;
        for value in self.offset.to_array() {
            util::check_range(value, -1.0e6, 1.0e6, "Noise offset")?;
        }
        Ok(())
    }

    /// A sampler with this texture's permutation table built once.
    pub fn sampler(&self) -> NoiseSampler<'_> {
        NoiseSampler {
            texture: self,
            permutation: permutation(self.seed),
        }
    }

    /// Sample once (builds the permutation table; use [`NoiseTexture::sampler`]
    /// for many samples).
    pub fn sample(&self, point: Vec3) -> f32 {
        self.sampler().sample(point)
    }
}

/// A [`NoiseTexture`] ready to sample.
pub struct NoiseSampler<'a> {
    texture: &'a NoiseTexture,
    permutation: [u8; 512],
}

impl NoiseSampler<'_> {
    /// The texture value at `point`, in 0 to 1.
    pub fn sample(&self, point: Vec3) -> f32 {
        let texture = self.texture;
        let mut position = (point + texture.offset) / texture.size;
        let mut amplitude = 1.0;
        let mut total = 0.0;
        let mut norm = 0.0;
        for _ in 0..texture.octaves {
            let value = self.perlin(position);
            total += amplitude
                * match texture.kind {
                    NoiseKind::Fbm => value,
                    NoiseKind::Turbulence => value.abs(),
                    NoiseKind::Ridged => (1.0 - value.abs()).powi(2),
                };
            norm += amplitude;
            amplitude *= texture.gain;
            position *= texture.lacunarity;
        }
        if norm <= 0.0 {
            return 0.5;
        }
        let value = total / norm;
        let value = match texture.kind {
            NoiseKind::Fbm => 0.5 + 0.5 * value,
            NoiseKind::Turbulence | NoiseKind::Ridged => value,
        };
        if value.is_finite() {
            value.clamp(0.0, 1.0)
        } else {
            0.5
        }
    }

    /// Improved Perlin noise, roughly in -1 to 1.
    fn perlin(&self, point: Vec3) -> f32 {
        let p = &self.permutation;
        // Wrap the lattice to keep integer conversion in range; the pattern
        // repeats every 256 units, far beyond typical feature sizes.
        let floor = point.floor();
        let wrap = |value: f32| (value.rem_euclid(256.0) as usize) & 255;
        let (xi, yi, zi) = (wrap(floor.x), wrap(floor.y), wrap(floor.z));
        let f = point - floor;
        let (u, v, w) = (fade(f.x), fade(f.y), fade(f.z));
        let a = p[xi] as usize + yi;
        let aa = p[a] as usize + zi;
        let ab = p[a + 1] as usize + zi;
        let b = p[xi + 1] as usize + yi;
        let ba = p[b] as usize + zi;
        let bb = p[b + 1] as usize + zi;
        let (x, y, z) = (f.x, f.y, f.z);
        lerp(
            w,
            lerp(
                v,
                lerp(u, grad(p[aa], x, y, z), grad(p[ba], x - 1.0, y, z)),
                lerp(
                    u,
                    grad(p[ab], x, y - 1.0, z),
                    grad(p[bb], x - 1.0, y - 1.0, z),
                ),
            ),
            lerp(
                v,
                lerp(
                    u,
                    grad(p[aa + 1], x, y, z - 1.0),
                    grad(p[ba + 1], x - 1.0, y, z - 1.0),
                ),
                lerp(
                    u,
                    grad(p[ab + 1], x, y - 1.0, z - 1.0),
                    grad(p[bb + 1], x - 1.0, y - 1.0, z - 1.0),
                ),
            ),
        )
    }
}

fn fade(t: f32) -> f32 {
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}

fn lerp(t: f32, a: f32, b: f32) -> f32 {
    a + t * (b - a)
}

fn grad(hash: u8, x: f32, y: f32, z: f32) -> f32 {
    let h = hash & 15;
    let u = if h < 8 { x } else { y };
    let v = if h < 4 {
        y
    } else if h == 12 || h == 14 {
        x
    } else {
        z
    };
    (if h & 1 == 0 { u } else { -u }) + (if h & 2 == 0 { v } else { -v })
}

/// A seeded permutation of 0..256, repeated twice.
fn permutation(seed: u32) -> [u8; 512] {
    let mut values: [u8; 256] = std::array::from_fn(|i| i as u8);
    let mut state = u64::from(seed) ^ 0x9e37_79b9_7f4a_7c15;
    let mut next = || {
        // SplitMix64.
        state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    };
    for i in (1..256).rev() {
        let j = (next() % (i as u64 + 1)) as usize;
        values.swap(i, j);
    }
    let mut table = [0u8; 512];
    for (i, slot) in table.iter_mut().enumerate() {
        *slot = values[i & 255];
    }
    table
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noise_is_deterministic_bounded_and_seeded() {
        let texture = NoiseTexture::default();
        let other = NoiseTexture {
            seed: 7,
            ..NoiseTexture::default()
        };
        let sampler = texture.sampler();
        let mut differs = false;
        let mut min = f32::MAX;
        let mut max = f32::MIN;
        for i in 0..2000 {
            let p = Vec3::new(
                i as f32 * 0.137,
                (i as f32 * 0.071).sin(),
                i as f32 * -0.033,
            );
            let value = sampler.sample(p);
            assert!((0.0..=1.0).contains(&value));
            assert_eq!(value, texture.sample(p));
            min = min.min(value);
            max = max.max(value);
            differs |= (value - other.sample(p)).abs() > 1.0e-4;
        }
        assert!(differs, "seed must change the pattern");
        assert!(max - min > 0.3, "noise must vary: {min}..{max}");
        for kind in [NoiseKind::Turbulence, NoiseKind::Ridged] {
            let texture = NoiseTexture {
                kind,
                ..NoiseTexture::default()
            };
            let value = texture.sample(Vec3::new(0.3, 0.7, 0.1));
            assert!((0.0..=1.0).contains(&value));
        }
        // Far coordinates stay finite.
        assert!(texture.sample(Vec3::splat(1.0e7)).is_finite());
    }
}
