//! Review shots paired with Blender references (docs/design/SHOTS-UI.md):
//! `shot-u1-default` (B01) and `shot-u4-render` (B04), and
//! `shot-outliner-render-hidden`: the spheres in Rendered with the glass
//! sphere hidden from renders, its camera toggle showing in the outliner.
use crate::app::{Command, Studio};
use crate::capture::{Scenario, select_named};
use crate::ui::InspectorTab;
use glam::Vec3;
use supersolid_core::{
    AreaShape, Light, LightKind, Material, Primitive, Scene, WorldSource, lighting::aim_rotation,
};
use supersolid_render::RenderMode;

thread_local! {
    /// The scene and mode a shot replaced, restored when it leaves.
    static SAVED: std::cell::RefCell<Option<(Scene, RenderMode, String)>> = const {
        std::cell::RefCell::new(None)
    };
}

fn stash(s: &Studio) {
    SAVED.with(|saved| {
        *saved.borrow_mut() = Some((s.scene.clone(), s.settings.mode, s.project_name.clone()))
    });
}

fn restore(s: &mut Studio, w: &mut gpui::Window, cx: &mut gpui::Context<Studio>) {
    if let Some((scene, mode, name)) = SAVED.with(|saved| saved.borrow_mut().take()) {
        s.scene = scene;
        s.project_name = name;
        s.dirty = false;
        s.restore_render_preferences();
        s.execute(Command::SetMode(mode), w, cx);
        crate::capture::select_hero(s, cx);
        s.panels.tab = InspectorTab::Object;
        s.invalidate(true, cx);
    }
}

/// Blender's Z-up coordinates in Supersolid's Y-up frame.
fn from_blender(v: Vec3) -> Vec3 {
    Vec3::new(v.x, v.z, -v.y)
}

/// Direction a Blender object with XYZ Euler `degrees` points its local -Z.
fn blender_down_axis(degrees: Vec3) -> Vec3 {
    let r = degrees * (std::f32::consts::PI / 180.);
    let rotation = glam::Mat3::from_rotation_z(r.z)
        * glam::Mat3::from_rotation_y(r.y)
        * glam::Mat3::from_rotation_x(r.x);
    from_blender(rotation * Vec3::NEG_Z)
}

fn sphere(scene: &mut Scene, name: &str, x: f32, material: Material) {
    let id = scene.add(Primitive::Sphere);
    let object = scene.object_mut(id).expect("added");
    object.name = name.into();
    object.transform.translation = from_blender(Vec3::new(x, 0., 0.7));
    object.transform.scale = Vec3::splat(0.7);
    *scene
        .object_material_mut(id)
        .expect("a mesh has a material") = material;
}

/// The five-sphere scene of `build_spheres` in cook/refs/blender_capture.py.
pub(crate) fn spheres() -> Scene {
    let mut scene = Scene::empty();
    let pbr = |color: Vec3, roughness: f32| Material {
        base_color: color,
        specular_roughness: roughness,
        ..Material::default()
    };
    sphere(
        &mut scene,
        "Red plastic",
        -3.2,
        pbr(Vec3::new(0.65, 0.05, 0.04), 0.3),
    );
    sphere(
        &mut scene,
        "Gold",
        -1.6,
        Material {
            base_metalness: 1.,
            ..pbr(Vec3::new(1., 0.71, 0.29), 0.18)
        },
    );
    sphere(
        &mut scene,
        "Glass",
        0.,
        Material {
            transmission_weight: 1.,
            specular_ior: 1.5,
            ..pbr(Vec3::ONE, 0.)
        },
    );
    sphere(
        &mut scene,
        "Car paint",
        1.6,
        Material {
            coat_weight: 1.,
            coat_roughness: 0.03,
            ..pbr(Vec3::new(0.02, 0.12, 0.45), 0.45)
        },
    );
    sphere(
        &mut scene,
        "Velvet",
        3.2,
        Material {
            fuzz_weight: 1.,
            ..pbr(Vec3::new(0.25, 0.45, 0.2), 0.8)
        },
    );
    let floor = scene.add(Primitive::Plane);
    if let Some(object) = scene.object_mut(floor) {
        object.name = "Floor".into();
        object.transform.scale = Vec3::new(12., 1., 12.);
    }
    *scene
        .object_material_mut(floor)
        .expect("a mesh has a material") = pbr(Vec3::splat(0.55), 0.6);
    let key = scene
        .add_light(
            "Key",
            Light {
                kind: LightKind::Area,
                energy: 900.,
                shape: AreaShape::Rectangle,
                width: 4.,
                height: 4.,
                ..Light::default()
            },
        )
        .expect("the key light is valid");
    if let Some(object) = scene.object_mut(key) {
        object.transform.translation = from_blender(Vec3::new(3., -4., 6.));
        object.transform.rotation = aim_rotation(blender_down_axis(Vec3::new(40., 0., 35.)));
    }
    scene.world.color = Vec3::new(0.32, 0.34, 0.38);
    scene.world.strength = 0.6;
    scene.world.source = WorldSource::Color;
    supersolid_core::RenderQuality::Final.apply(&mut scene.render);
    scene
}

/// Blender's 45 mm lens on a 36 mm sensor, from the front and a little above
/// like its B04 camera, but pulled back so the whole row of spheres fits the
/// width of an `aspect` viewport with a margin at each side. The aim sits
/// just below the sphere centres, lifting the row above the floor in front.
fn spheres_camera(aspect: f32) -> supersolid_core::Camera {
    let half_width = 18. / 45.;
    // Half the row (outer centres at ±3.2, radius 0.7) plus a margin.
    let reach = 3.2 + 0.7 + 0.55;
    supersolid_core::Camera {
        target: Vec3::new(0., 0.5, 0.),
        yaw: 0.,
        pitch: 14f32.to_radians(),
        distance: reach / half_width,
        fov_y: 2. * (half_width / aspect.max(0.5)).atan(),
        orthographic: false,
    }
}

fn u1(s: &mut Studio, w: &mut gpui::Window, cx: &mut gpui::Context<Studio>) {
    stash(s);
    s.panels.tab = InspectorTab::Object;
    crate::capture::select_hero(s, cx);
    s.execute(Command::SetMode(RenderMode::Solid), w, cx);
}

fn u4(s: &mut Studio, w: &mut gpui::Window, cx: &mut gpui::Context<Studio>) {
    stash(s);
    s.scene = spheres();
    s.project_name = "Spheres".into();
    let bounds = s.bounds.get();
    let aspect = f32::from(bounds.size.width) / f32::from(bounds.size.height).max(1.);
    s.scene.camera = spheres_camera(if aspect.is_finite() { aspect } else { 1.4 });
    s.restore_render_preferences();
    select_named(s, "Key");
    s.panels.tab = InspectorTab::Render;
    s.execute(Command::SetMode(RenderMode::Rendered), w, cx);
    s.invalidate(true, cx);
}

fn render_hidden(s: &mut Studio, w: &mut gpui::Window, cx: &mut gpui::Context<Studio>) {
    u4(s, w, cx);
    if let Some(glass) = s.scene.objects.iter_mut().find(|o| o.name == "Glass") {
        glass.render_visible = false;
    }
    select_named(s, "Glass");
    s.panels.tab = InspectorTab::Object;
    s.invalidate(true, cx);
}

pub(crate) fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            name: "shot-u1-default",
            enter: u1,
            leave: restore,
        },
        Scenario {
            name: "shot-u4-render",
            enter: u4,
            leave: restore,
        },
        Scenario {
            name: "shot-outliner-render-hidden",
            enter: render_hidden,
            leave: restore,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_spheres_scene_matches_blender_in_y_up() {
        let scene = spheres();
        scene.validate().unwrap();
        let key = scene.objects.iter().find(|o| o.name == "Key").unwrap();
        assert_eq!(key.transform.translation, Vec3::new(3., 6., 4.));
        // The key shines down onto the spheres from the front right.
        let down = blender_down_axis(Vec3::new(40., 0., 35.));
        assert!(down.y < -0.7 && down.x < 0. && down.z < 0., "{down}");
        let camera = spheres_camera(16. / 9.);
        let half = (camera.fov_y / 2.).tan() * 16. / 9.;
        // The whole row fits across, outer edges at ±3.9, with a margin.
        assert!(camera.distance * half > 3.9 + 0.3);
        // 45 mm on a 36 mm sensor: 43.6° across a 16:9 frame.
        assert!(((2. * half.atan()).to_degrees() - 43.6).abs() < 0.2);
        assert_eq!(
            supersolid_core::RenderQuality::of(&scene.render),
            supersolid_core::RenderQuality::Final
        );
    }
}
