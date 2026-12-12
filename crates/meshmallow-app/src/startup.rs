//! The scene Meshmallow opens with lives in `meshmallow_core::studio`, so the
//! native app, the browser build and the CLI share it. This module re-exports
//! it and keeps the app-side checks that need the CAD worker.
pub(crate) use meshmallow_core::studio::*;

#[cfg(test)]
mod tests {
    use super::*;
    use meshmallow_core::Vec3;
    use std::collections::HashMap;

    #[test]
    fn the_startup_scene_mixes_meshes_and_a_parametric_part() {
        let scene = studio_scene();
        scene.validate().unwrap();
        let hero = hero(&scene).unwrap();
        let object = scene.object(hero).unwrap();
        assert!(object.is_part());
        assert_eq!(object.name, HERO_PART);
        assert!(scene.objects.iter().any(|o| o.data.is_editable_mesh()));
        let part = scene.object_part(hero).unwrap();
        // Sketch-based features make a meaningful timeline.
        assert!(part.features.len() >= 5);
        assert!(
            part.features
                .iter()
                .filter(|f| crate::timeline::feature_sketch(f).is_some())
                .count()
                >= 4
        );
    }

    #[test]
    fn the_rounded_box_is_a_closed_outward_quad_mesh() {
        let mesh = rounded_box(0.32, 6, 6);
        assert!(mesh.faces.iter().all(|face| face.len() == 4));
        // Closed: every edge is shared by exactly two quads.
        let mut uses = HashMap::<(u32, u32), u32>::new();
        for face in &mesh.faces {
            for k in 0..4 {
                let (a, b) = (face[k], face[(k + 1) % 4]);
                *uses.entry((a.min(b), a.max(b))).or_default() += 1;
            }
        }
        assert!(uses.values().all(|&count| count == 2));
        // Outward: each face normal points away from the centre, and the
        // flats stay flat at the full half-extent.
        for face in 0..mesh.faces.len() {
            let center = mesh.faces[face]
                .iter()
                .map(|&i| mesh.positions[i as usize])
                .sum::<Vec3>()
                / 4.0;
            assert!(mesh.face_normal(face).dot(center) > 0.0);
        }
        let extent = mesh
            .positions
            .iter()
            .fold(Vec3::ZERO, |m, p| m.max(p.abs()));
        assert!((extent - Vec3::ONE).abs().max_element() < 1e-5);
    }

    #[test]
    fn the_startup_bracket_regenerates_cleanly() {
        let part = bracket();
        part.validate().unwrap();
        let result = meshmallow_cad::regenerate(
            &meshmallow_cad::RegenRequest {
                part_id: 1,
                part: part.clone(),
                skip: Vec::new(),
            },
            &mut meshmallow_cad::RegenCache::default(),
            &mut |_| {},
        );
        // No warnings either: a fallback result would flag "Check" on launch.
        assert!(result.issues.is_empty(), "{:?}", result.issues);
        let mesh = result.mesh.expect("tessellation");
        mesh.validate().unwrap();
        assert!(mesh.has_groups());
        let (min, max) = mesh.positions.iter().fold(
            (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN)),
            |(min, max), &p| (min.min(p), max.max(p)),
        );
        assert!(
            (max - min - BRACKET_SIZE)
                .abs()
                .max_element()
                < 1.0e-3
        );
        assert!(min.y.abs() < 1.0e-4, "the bracket rests on the plinth");
        // Every feature changed the body: the L prism's 8 faces, the
        // gusset's 3, a wall per hole and a face per chamfered edge.
        assert!(
            result.faces.len() >= 8 + 3 + 4 + 4,
            "{} faces",
            result.faces.len()
        );
    }
}
