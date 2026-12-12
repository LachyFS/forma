//! A CPU preview of a scene for the web proof: visible mesh polygons
//! projected through the scene camera, flat shaded, and sorted far to near
//! for a painter's-algorithm canvas. It stands in for the real renderer
//! until `meshmallow-render` has a WebGPU path, and is plain math so it is
//! tested natively.
use glam::{Mat4, Vec2, Vec3, Vec4};
use meshmallow_core::{Camera, Material, Scene};

/// Longest world-space edge a facet may keep. Longer ones are split so
/// depth sorting stays local (a large floor polygon would otherwise be
/// painted over the objects standing on it).
const MAX_EDGE: f32 = 0.35;
/// Most pieces one polygon may be split into.
const MAX_PIECES: usize = 512;

/// One polygon in viewport pixels, top-left origin.
#[derive(Clone, Debug, PartialEq)]
pub struct Facet {
    pub points: Vec<Vec2>,
    /// Display (sRGB-encoded) colour, each channel 0 to 1.
    pub color: [f32; 3],
    /// View-space distance of the centroid, for sorting.
    pub depth: f32,
}

/// The scene's visible meshes as seen by `camera` in a `size` viewport,
/// sorted back to front. Back faces are culled.
pub fn facets(scene: &Scene, camera: &Camera, size: Vec2) -> Vec<Facet> {
    if !(size.x > 1.0 && size.y > 1.0) {
        return Vec::new();
    }
    let view = camera.view_matrix();
    let clip = camera.projection_matrix(size.x / size.y) * view;
    let eye = camera.position();
    let key = Vec3::new(-0.35, 0.85, 0.4).normalize();
    let mut facets = Vec::new();
    let mut world = Vec::new();
    for instance in scene.mesh_instances() {
        if !scene.is_effectively_visible(instance.id) {
            continue;
        }
        let matrix = instance.world_transform;
        let mirrored = matrix.determinant() < 0.0;
        world.clear();
        world.extend(
            instance
                .mesh
                .positions
                .iter()
                .map(|&p| matrix.transform_point3(p)),
        );
        for (triangle, _) in instance.mesh.triangles_with_faces() {
            let mut corners = triangle.map(|i| world[i as usize]);
            if mirrored {
                corners.swap(1, 2);
            }
            let normal = (corners[1] - corners[0]).cross(corners[2] - corners[0]);
            let centroid = (corners[0] + corners[1] + corners[2]) / 3.0;
            if !normal.is_finite()
                || normal.length_squared() == 0.0
                || normal.dot(eye - centroid) <= 0.0
            {
                continue;
            }
            let color = shade(instance.material, normal.normalize(), key, eye - centroid);
            split(corners, &mut |piece| {
                if let Some(facet) = project(piece, color, &clip, &view, size) {
                    facets.push(facet);
                }
            });
        }
    }
    facets.sort_by(|a, b| b.depth.total_cmp(&a.depth));
    facets
}

/// Halve the longest edge until every edge is short enough.
fn split(corners: [Vec3; 3], emit: &mut dyn FnMut([Vec3; 3])) {
    let mut stack = vec![corners];
    let mut pieces = 0;
    while let Some([a, b, c]) = stack.pop() {
        let edges = [a.distance(b), b.distance(c), c.distance(a)];
        let longest = edges.iter().copied().fold(0.0, f32::max);
        if longest <= MAX_EDGE || pieces + stack.len() >= MAX_PIECES {
            emit([a, b, c]);
            pieces += 1;
        } else if edges[0] == longest {
            let m = (a + b) * 0.5;
            stack.extend([[a, m, c], [m, b, c]]);
        } else if edges[1] == longest {
            let m = (b + c) * 0.5;
            stack.extend([[a, b, m], [a, m, c]]);
        } else {
            let m = (c + a) * 0.5;
            stack.extend([[a, b, m], [m, b, c]]);
        }
    }
}

fn project(
    corners: [Vec3; 3],
    color: [f32; 3],
    clip: &Mat4,
    view: &Mat4,
    size: Vec2,
) -> Option<Facet> {
    let mut points = Vec::with_capacity(3);
    for corner in corners {
        let p: Vec4 = *clip * corner.extend(1.0);
        // Skip anything reaching behind the near plane rather than clip it.
        if p.w <= 1.0e-4 || p.z < 0.0 {
            return None;
        }
        let ndc = p.truncate() / p.w;
        points.push(Vec2::new(
            (ndc.x * 0.5 + 0.5) * size.x,
            (0.5 - ndc.y * 0.5) * size.y,
        ));
    }
    let centroid = (corners[0] + corners[1] + corners[2]) / 3.0;
    let depth = -view.transform_point3(centroid).z;
    Some(Facet {
        points,
        color,
        depth,
    })
}

/// Push every edge of a convex polygon `by` pixels outwards. Antialiased
/// neighbours each cover about half of the pixels on their shared edge, so
/// painted as is the background shows through as a hairline seam; grown,
/// they overlap and the later one wins.
pub fn dilate(points: &[Vec2], by: f32) -> Vec<Vec2> {
    let count = points.len();
    if count < 3 {
        return points.to_vec();
    }
    let centroid = points.iter().copied().sum::<Vec2>() / count as f32;
    let outward = |a: Vec2, b: Vec2| {
        let normal = (b - a).perp().normalize_or_zero();
        if normal.dot(centroid - a) > 0.0 {
            -normal
        } else {
            normal
        }
    };
    (0..count)
        .map(|index| {
            let point = points[index];
            let before = outward(points[(index + count - 1) % count], point);
            let after = outward(point, points[(index + 1) % count]);
            let miter = (before + after).normalize_or_zero();
            if miter == Vec2::ZERO {
                return point + (before + after) * by;
            }
            // Keep both edges `by` away; cap the spike at sharp corners.
            let cos = miter.dot(if before == Vec2::ZERO { after } else { before });
            point + miter * (by / cos.max(0.34))
        })
        .collect()
}

/// A studio look: a warm key light from the upper left, a sky/ground
/// ambient, and a metallic sheen, then sRGB encoding.
fn shade(material: &Material, normal: Vec3, key: Vec3, to_eye: Vec3) -> [f32; 3] {
    let base = material.base_color.clamp(Vec3::ZERO, Vec3::ONE);
    let diffuse = normal.dot(key).max(0.0);
    let sky = 0.5 + 0.5 * normal.y;
    let ambient = Vec3::new(0.16, 0.17, 0.19).lerp(Vec3::new(0.42, 0.44, 0.48), sky);
    let lit = base * (ambient + Vec3::new(1.0, 0.94, 0.86) * diffuse * 0.9);
    let to_eye = to_eye.normalize_or_zero();
    let half = (key + to_eye).normalize_or_zero();
    let gloss = 1.0 - material.specular_roughness.clamp(0.0, 1.0);
    let specular = normal.dot(half).max(0.0).powf(8.0 + 56.0 * gloss) * (0.08 + 0.5 * gloss);
    let tint = Vec3::ONE.lerp(base, material.base_metalness.clamp(0.0, 1.0));
    let sheen = base * sky * 0.35 * material.base_metalness.clamp(0.0, 1.0);
    let linear = lit + sheen + tint * specular + material.emission().min(Vec3::ONE);
    linear.to_array().map(encode_srgb)
}

fn encode_srgb(linear: f32) -> f32 {
    let linear = linear.clamp(0.0, 1.0);
    if linear <= 0.003_130_8 {
        linear * 12.92
    } else {
        1.055 * linear.powf(1.0 / 2.4) - 0.055
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use meshmallow_core::studio;

    #[test]
    fn the_studio_projects_inside_the_viewport_back_to_front() {
        let scene = studio::studio_scene();
        let size = Vec2::new(1280.0, 720.0);
        let facets = facets(&scene, &scene.camera, size);
        assert!(facets.len() > 1000, "{}", facets.len());
        assert!(facets.windows(2).all(|pair| pair[0].depth >= pair[1].depth));
        let inside = facets
            .iter()
            .flat_map(|facet| &facet.points)
            .filter(|p| p.x >= 0.0 && p.y >= 0.0 && p.x <= size.x && p.y <= size.y)
            .count();
        let total: usize = facets.iter().map(|facet| facet.points.len()).sum();
        assert!(inside * 10 > total * 9, "the studio is framed");
        assert!(
            facets
                .iter()
                .all(|facet| facet.color.iter().all(|c| (0.0..=1.0).contains(c)))
        );
    }

    #[test]
    fn long_edges_are_split() {
        let mut pieces = Vec::new();
        split([Vec3::ZERO, Vec3::X * 3.0, Vec3::Z * 3.0], &mut |piece| {
            pieces.push(piece)
        });
        assert!(pieces.len() > 16);
        for [a, b, c] in pieces {
            assert!(a.distance(b).max(b.distance(c)).max(c.distance(a)) <= MAX_EDGE + 1e-5);
        }
    }

    #[test]
    fn dilating_moves_every_edge_out_by_the_same_amount() {
        let square = [
            Vec2::ZERO,
            Vec2::new(10.0, 0.0),
            Vec2::new(10.0, 10.0),
            Vec2::new(0.0, 10.0),
        ];
        let grown = dilate(&square, 0.5);
        let expected = [
            Vec2::new(-0.5, -0.5),
            Vec2::new(10.5, -0.5),
            Vec2::new(10.5, 10.5),
            Vec2::new(-0.5, 10.5),
        ];
        for (point, expected) in grown.iter().zip(expected) {
            assert!(point.distance(expected) < 1e-5, "{point} vs {expected}");
        }
        // Winding does not matter, and a sliver grows across its width.
        let sliver = [Vec2::ZERO, Vec2::new(0.0, 100.0), Vec2::new(1.0, 0.0)];
        let grown = dilate(&sliver, 0.5);
        let width = |points: &[Vec2]| {
            points.iter().map(|p| p.x).fold(f32::MIN, f32::max)
                - points.iter().map(|p| p.x).fold(f32::MAX, f32::min)
        };
        assert!(width(&grown) > width(&sliver) + 0.9);
        assert!(grown.iter().all(|p| p.is_finite()));
    }

    #[test]
    fn an_empty_viewport_has_no_facets() {
        let scene = studio::studio_scene();
        assert!(facets(&scene, &scene.camera, Vec2::ZERO).is_empty());
    }
}
