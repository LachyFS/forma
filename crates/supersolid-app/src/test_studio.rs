//! A whole Studio in GPUI's simulated window, for unit tests of what a
//! click, a key or a delay does to the project. It opens no GPU device and
//! starts no CAD worker (`cad.rs` answers from the test's event loop); time
//! passes only when a test advances the clock.
use crate::app::{Command, Studio};
use crate::ui::dock::DockCommand;
use gpui::{Entity, TestAppContext, VisualTestContext};
use std::time::Duration;
use supersolid_core::shader_graph::{NodeKind, ShaderGraph, Value};
use supersolid_core::{Material, Primitive, Scene};
use supersolid_render::Backend;

/// A renderer this platform does not have, so the viewport stays empty.
const NO_GPU: Backend = if cfg!(target_os = "macos") {
    Backend::Dx12
} else {
    Backend::Metal
};

/// Two cubes with a material each, the first selected.
pub(crate) struct Fixture<'a> {
    pub(crate) studio: Entity<Studio>,
    pub(crate) cx: &'a mut VisualTestContext,
    pub(crate) objects: [u64; 2],
    pub(crate) materials: [u64; 2],
}

pub(crate) fn two_cubes() -> (Scene, [u64; 2]) {
    let mut scene = Scene::empty();
    let objects = [scene.add(Primitive::Cube), scene.add(Primitive::Cube)];
    (scene, objects)
}

impl<'a> Fixture<'a> {
    pub(crate) fn new(cx: &'a mut TestAppContext) -> Self {
        // The render worker says from its own thread that it has no GPU.
        cx.executor().allow_parking();
        let (scene, objects) = two_cubes();
        let materials = objects.map(|id| scene.material_slots(id)[0]);
        let (studio, cx) = cx.add_window_view(|window, cx| {
            let mut studio = Studio::new(NO_GPU, None, window, cx);
            studio.scene = scene;
            studio.selected = Some(objects[0]);
            studio.dirty = false;
            studio
        });
        Self {
            studio,
            cx,
            objects,
            materials,
        }
    }

    pub(crate) fn update<R>(
        &mut self,
        update: impl FnOnce(&mut Studio, &mut gpui::Window, &mut gpui::Context<Studio>) -> R,
    ) -> R {
        let result = self.start(update);
        self.cx.run_until_parked();
        result
    }

    /// Like `update`, but work it starts, such as a compile, is still running
    /// afterwards.
    pub(crate) fn start<R>(
        &mut self,
        update: impl FnOnce(&mut Studio, &mut gpui::Window, &mut gpui::Context<Studio>) -> R,
    ) -> R {
        self.studio.update_in(self.cx, update)
    }

    pub(crate) fn read<R>(&self, read: impl FnOnce(&Studio) -> R) -> R {
        self.studio.read_with(self.cx, |s, _| read(s))
    }

    pub(crate) fn material(&self, id: u64) -> Material {
        self.read(|s| s.scene.material(id).unwrap().material.clone())
    }

    pub(crate) fn run(&mut self, command: Command) {
        self.update(|s, window, cx| s.execute(command, window, cx));
    }

    pub(crate) fn show(&mut self, tab: &'static str) {
        self.run(Command::Dock(DockCommand::Show(tab)));
    }

    /// Click `object` as in the viewport or the outliner: the selection
    /// moves without a command running.
    pub(crate) fn select(&mut self, object: u64) {
        self.update(|s, _, cx| {
            s.select_objects([object].into_iter().collect(), Some(object));
            s.invalidate(false, cx);
            cx.notify();
        });
    }

    pub(crate) fn wait(&mut self, milliseconds: u64) {
        self.cx
            .executor()
            .advance_clock(Duration::from_millis(milliseconds));
        self.cx.run_until_parked();
    }

    /// Give `material` a graph with a noise texture on its base color, and
    /// the code that goes with it. Returns the noise node.
    pub(crate) fn add_graph(&mut self, material: u64) -> u32 {
        self.update(|s, _, _| {
            let mut graph = ShaderGraph::new_default();
            let surface = graph.surface_node().unwrap();
            let noise = graph.add_node(NodeKind::Noise, [-400., 0.]);
            graph
                .connect(noise, "color", surface, "base_color")
                .unwrap();
            let material = &mut s.scene.material_mut(material).unwrap().material;
            material.graph = Some(graph);
            material.sync_graph().unwrap();
            noise
        })
    }

    /// Change the scale of a noise node, as one undo step.
    pub(crate) fn set_scale(&mut self, material: u64, noise: u32, scale: f32) {
        self.update(|s, _, cx| {
            s.edit_graph(material, true, cx, |graph, _| {
                graph.set_value(noise, "scale", Value::Float(scale));
            });
        });
    }
}

/// The code `material` has is the code its graph makes.
pub(crate) fn matches_graph(material: &Material) -> bool {
    let graph = material.graph.as_ref().unwrap();
    material.custom_code == graph.generate_wgsl().unwrap()
}
