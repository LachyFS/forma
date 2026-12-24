//! The real Studio in GPUI's test window: its layout, hit testing, event
//! dispatch and CAD kernel, without a GPU, an updater or a worker process.
//! Tests drive it with the events a platform sends and read the outcome.
use crate::app::Studio;
use crate::viewport::{mouse_point, project};
use glam::{Vec2, Vec3};
use gpui::{
    Entity, InputEvent, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    Pixels, Point, TestAppContext, VisualTestContext, Window, point, px, size,
};
use supersolid_core::Scene;

pub(crate) const CTRL: Modifiers = Modifiers {
    control: true,
    alt: false,
    shift: false,
    platform: false,
    function: false,
};
pub(crate) const NONE: Modifiers = Modifiers {
    control: false,
    ..CTRL
};
/// ⌘ on macOS, Ctrl elsewhere.
pub(crate) const COMMAND: Modifiers = Modifiers {
    control: cfg!(not(target_os = "macos")),
    platform: cfg!(target_os = "macos"),
    ..CTRL
};

pub(crate) struct TestStudio {
    window: VisualTestContext,
    studio: Entity<Studio>,
}

impl TestStudio {
    /// A Studio showing `scene` with nothing selected.
    pub(crate) fn open(scene: Scene) -> Self {
        let mut cx = TestAppContext::single();
        // The render thread reports from outside the test's event loop.
        cx.executor().allow_parking();
        let handle = cx.open_window(size(px(1512.), px(960.)), |window, cx| {
            // No native build has the browser's backend, so the render
            // thread gives up before it touches a GPU.
            Studio::new(supersolid_render::Backend::WebGpu, None, window, cx)
        });
        let studio = handle.root(&mut cx).unwrap();
        let window = VisualTestContext::from_window(handle.into(), &cx);
        let mut test = Self { window, studio };
        while test.update(|s, _, _| s.render_error.is_none()) {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        test.update(|s, _, cx| {
            s.scene = scene;
            s.select_objects(Default::default(), None);
            s.status.clear();
            s.invalidate(true, cx);
        });
        test
    }

    pub(crate) fn update<R>(
        &mut self,
        change: impl FnOnce(&mut Studio, &mut Window, &mut gpui::Context<Studio>) -> R,
    ) -> R {
        let studio = self.studio.clone();
        let result = self
            .window
            .update(|window, cx| studio.update(cx, |s, cx| change(s, window, cx)));
        self.window.run_until_parked();
        result
    }

    pub(crate) fn status(&mut self) -> String {
        self.update(|s, _, _| s.status.clone())
    }

    /// Where a world point is drawn, in window coordinates.
    pub(crate) fn at(&mut self, world: Vec3) -> Vec2 {
        self.update(|s, _, _| {
            mouse_point(project(world, s.view_projection(), s.bounds.get()).unwrap())
        })
    }

    /// Where the element with this `debug_selector` is drawn, if it is.
    pub(crate) fn bounds(&mut self, selector: &'static str) -> Option<gpui::Bounds<Pixels>> {
        self.window.debug_bounds(selector)
    }

    pub(crate) fn keys(&mut self, keys: &str) {
        self.window.simulate_keystrokes(keys);
    }

    pub(crate) fn event(&mut self, event: impl InputEvent) {
        self.window.simulate_event(event);
    }

    pub(crate) fn hold(&mut self, modifiers: Modifiers) {
        self.window.simulate_modifiers_change(modifiers);
    }

    pub(crate) fn press(&mut self, at: Vec2, button: MouseButton, modifiers: Modifiers) {
        self.event(MouseDownEvent {
            button,
            position: position(at),
            modifiers,
            click_count: 1,
            first_mouse: false,
        });
    }

    pub(crate) fn drag(&mut self, to: Vec2, button: Option<MouseButton>, modifiers: Modifiers) {
        self.event(MouseMoveEvent {
            position: position(to),
            pressed_button: button,
            modifiers,
        });
    }

    pub(crate) fn release(&mut self, at: Vec2, button: MouseButton, modifiers: Modifiers) {
        self.event(MouseUpEvent {
            button,
            position: position(at),
            modifiers,
            click_count: 1,
        });
    }

    /// Press a button of the open question.
    pub(crate) fn answer(&mut self, button: &str) {
        self.window.simulate_prompt_answer(button);
        self.window.run_until_parked();
    }

    /// Answer the open file dialog.
    pub(crate) fn choose_paths(&mut self, paths: Vec<std::path::PathBuf>) {
        self.window.simulate_path_prompt_response(|_| Some(paths));
        self.window.run_until_parked();
    }

    pub(crate) fn click(&mut self, at: Vec2) {
        self.press(at, MouseButton::Left, NONE);
        self.release(at, MouseButton::Left, NONE);
    }
}

fn position(at: Vec2) -> Point<Pixels> {
    point(px(at.x), px(at.y))
}
