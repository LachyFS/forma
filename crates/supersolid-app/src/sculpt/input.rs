//! Pointer input for Sculpt mode: the brush cursor, strokes as evenly spaced
//! dabs, Grab drags, and the F / ⇧ F radius and strength adjustments.
use super::Session;
use crate::app::Studio;
use crate::gesture_modifier;
use crate::viewport::{NavigationMode, mouse_point};
use glam::{Mat4, Vec2, Vec3};
use gpui::{Context, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Window};
use supersolid_core::sculpt::{Brush, BrushSettings, Dab, SculptHit};

/// Most dabs one pointer move may place (a fast flick across a big view).
const MAX_DABS_PER_MOVE: usize = 256;
/// Screen distance that maps to full strength while adjusting it.
pub(crate) const STRENGTH_SPAN: f32 = 200.0;

/// Where the brush is, for the cursor.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Hover {
    pub screen: Vec2,
    /// The surface under the pointer, in world space.
    pub hit: Option<HoverHit>,
    /// ⌘ or Ctrl is held: the brush works in its second direction.
    pub invert: bool,
    /// ⇧ is held: the brush smooths.
    pub smooth: bool,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct HoverHit {
    pub center: Vec3,
    pub normal: Vec3,
    /// Brush radius in world units at this depth.
    pub radius: f32,
}

/// A stroke in progress.
pub(crate) struct Stroke {
    /// The settings the stroke started with (⌘ or Ctrl, and ⇧, applied).
    pub settings: BrushSettings,
    /// Screen position of the last dab.
    last: Vec2,
    /// Where the last dab hit the working copy, for the stroke direction.
    last_center: Option<Vec3>,
    grab: Option<Grab>,
}

/// A Grab stroke follows the pointer across the plane through its start,
/// facing the camera.
#[derive(Clone, Copy)]
struct Grab {
    anchor: Vec3,
    normal: Vec3,
}

/// F (radius) or ⇧ F (strength) being dragged.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Adjust {
    pub strength: bool,
    /// Screen centre of the preview ring, once the pointer is over the
    /// viewport: its way back from a panel does not count.
    pub center: Option<Vec2>,
    /// Value before the adjustment, restored by Esc or a right click.
    pub start: f32,
}

/// A hit on the working copy with its world-space counterparts.
struct Pick {
    hit: SculptHit,
    /// Direction from the surface towards the viewer, in the working copy.
    view: Vec3,
    world: Vec3,
    world_normal: Vec3,
}

/// Uniform scale estimate of `matrix` (working copy units per world unit
/// when given the session's inverse transform, which is even when a stroke
/// starts: an uneven scale and shear are in the working copy).
fn scale_of(matrix: Mat4) -> f32 {
    let lengths = [
        matrix.x_axis.truncate().length(),
        matrix.y_axis.truncate().length(),
        matrix.z_axis.truncate().length(),
    ];
    (lengths[0] + lengths[1] + lengths[2]) / 3.0
}

impl Session {
    fn pick(&self, origin: Vec3, direction: Vec3) -> Option<Pick> {
        let local_origin = self.inverse.transform_point3(origin);
        let local_direction = self
            .inverse
            .transform_vector3(direction)
            .normalize_or_zero();
        if local_direction == Vec3::ZERO {
            return None;
        }
        let hit = self.mesh.raycast(local_origin, local_direction)?;
        let world = self.transform.transform_point3(hit.position);
        let world_normal = self
            .inverse
            .transpose()
            .transform_vector3(hit.normal)
            .normalize_or(Vec3::Y);
        Some(Pick {
            hit,
            view: -local_direction,
            world,
            world_normal,
        })
    }
}

impl Studio {
    fn sculpt_pick(&self, screen: Vec2) -> Option<Pick> {
        let ray = self.pointer_ray(screen)?;
        self.sculpt
            .session
            .as_ref()?
            .pick(ray.origin, ray.direction)
    }

    /// The brush radius in world units at `world`.
    fn sculpt_world_radius(&self, world: Vec3) -> f32 {
        self.sculpt.radius_px * self.world_per_pixel(world)
    }

    /// The settings a stroke starting now uses.
    fn stroke_settings(&self, invert: bool, smooth: bool) -> BrushSettings {
        let mut settings = if smooth && self.sculpt.brush != Brush::Smooth {
            self.sculpt.settings(Brush::Smooth)
        } else {
            self.sculpt.current()
        };
        if invert {
            settings.subtract = !settings.subtract;
        }
        settings
    }

    pub(crate) fn update_sculpt_hover(&mut self, screen: Vec2, modifiers: gpui::Modifiers) {
        let inside = self.pointer_ray(screen).is_some();
        let hit = self.sculpt_pick(screen).map(|pick| HoverHit {
            center: pick.world,
            normal: pick.world_normal,
            radius: self.sculpt_world_radius(pick.world),
        });
        if let Some(session) = self.sculpt.session.as_mut() {
            session.hover = inside.then_some(Hover {
                screen,
                hit,
                invert: gesture_modifier(modifiers),
                smooth: modifiers.shift,
            });
        }
    }

    /// Place one dab at `screen`. Returns false when the pointer is off the
    /// mesh.
    fn sculpt_dab(&mut self, screen: Vec2) -> bool {
        let Some(pick) = self.sculpt_pick(screen) else {
            return false;
        };
        let radius = self.sculpt_world_radius(pick.world);
        let Some(session) = self.sculpt.session.as_mut() else {
            return false;
        };
        let Some(stroke) = session.stroke.as_mut() else {
            return false;
        };
        let local_radius = radius * scale_of(session.inverse);
        let mut dab = Dab::new(pick.hit.position, local_radius, pick.hit.normal, pick.view);
        if let Some(last) = stroke.last_center {
            dab.tangent = (pick.hit.position - last).normalize_or_zero();
        }
        stroke.last_center = Some(pick.hit.position);
        session.mesh.apply_dab(&stroke.settings, &dab);
        true
    }

    pub(crate) fn sculpt_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.is_sculpting() {
            return false;
        }
        if self.sculpt.falloff_menu || self.sculpt.matcap_menu {
            // The click only dismisses the list.
            self.sculpt.close_menus();
            cx.notify();
            return true;
        }
        let position = mouse_point(event.position);
        if self
            .sculpt
            .session
            .as_ref()
            .is_some_and(|s| s.adjust.is_some())
        {
            self.end_sculpt_adjust(event.button != MouseButton::Left, cx);
            return true;
        }
        if event.button != MouseButton::Left || event.modifiers.alt {
            return false;
        }
        let session = self.sculpt.session.as_ref();
        if let Some(label) = session.and_then(Session::busy_label) {
            self.status = label.into();
            cx.notify();
            return true;
        }
        self.finish_sculpt_stroke(cx);
        if let Some(session) = self.sculpt.session.as_mut() {
            session.restretch(&self.scene);
        }
        let Some(pick) = self.sculpt_pick(position) else {
            // Off the mesh, a drag turns the view (⇧ pans, Ctrl zooms).
            self.navigation = Some((
                MouseButton::Left,
                NavigationMode::from_modifiers(event.modifiers),
            ));
            return true;
        };
        let settings =
            self.stroke_settings(gesture_modifier(event.modifiers), event.modifiers.shift);
        let radius = self.sculpt_world_radius(pick.world);
        let forward = self.scene.camera.target - self.scene.camera.position();
        let Some(session) = self.sculpt.session.as_mut() else {
            return true;
        };
        let local_radius = radius * scale_of(session.inverse);
        let grab = (settings.brush == Brush::Grab).then(|| Grab {
            anchor: pick.world,
            normal: forward.normalize_or(Vec3::NEG_Z),
        });
        let dab = Dab::new(pick.hit.position, local_radius, pick.hit.normal, pick.view);
        session.mesh.begin_stroke();
        if grab.is_some() {
            session.mesh.begin_grab(&settings, &dab);
        } else {
            session.mesh.apply_dab(&settings, &dab);
        }
        session.stroke = Some(Stroke {
            settings,
            last: position,
            last_center: Some(pick.hit.position),
            grab,
        });
        self.update_sculpt_hover(position, event.modifiers);
        self.sync_sculpt_view(cx);
        cx.notify();
        true
    }

    pub(crate) fn sculpt_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.is_sculpting() {
            return false;
        }
        let position = mouse_point(event.position);
        if let Some(adjust) = self.sculpt.session.as_ref().and_then(|s| s.adjust) {
            let Some(center) = adjust.center else {
                let center = position - Vec2::new(self.adjust_span(adjust.strength), 0.0);
                if let Some(session) = self.sculpt.session.as_mut() {
                    session.adjust = Some(Adjust {
                        center: Some(center),
                        ..adjust
                    });
                }
                cx.notify();
                return true;
            };
            let distance = position.distance(center);
            if adjust.strength {
                self.sculpt.brush_mut().strength = (distance / STRENGTH_SPAN).clamp(0.0, 1.0);
            } else {
                self.sculpt.radius_px = distance.clamp(4.0, 600.0);
            }
            cx.notify();
            return true;
        }
        let stroking = self
            .sculpt
            .session
            .as_ref()
            .is_some_and(|s| s.stroke.is_some());
        if stroking && event.pressed_button != Some(MouseButton::Left) {
            // The button came up outside the window.
            self.finish_sculpt_stroke(cx);
        } else if stroking {
            self.continue_sculpt_stroke(position, cx);
            self.update_sculpt_hover(position, event.modifiers);
            cx.notify();
            return true;
        }
        if self.navigation.is_some() {
            if let Some(session) = self.sculpt.session.as_mut() {
                session.hover = None;
            }
            return false;
        }
        self.update_sculpt_hover(position, event.modifiers);
        cx.notify();
        false
    }

    fn continue_sculpt_stroke(&mut self, position: Vec2, cx: &mut Context<Self>) {
        let Some(stroke) = self.sculpt.session.as_ref().and_then(|s| s.stroke.as_ref()) else {
            return;
        };
        if let Some(grab) = stroke.grab {
            let Some(ray) = self.pointer_ray(position) else {
                return;
            };
            let denominator = ray.direction.dot(grab.normal);
            if denominator.abs() < 1.0e-6 {
                return;
            }
            let t = (grab.anchor - ray.origin).dot(grab.normal) / denominator;
            let offset = ray.origin + ray.direction * t - grab.anchor;
            if let Some(session) = self.sculpt.session.as_mut() {
                let local = session.inverse.transform_vector3(offset);
                session.mesh.grab_to(local);
            }
            self.sync_sculpt_view(cx);
            return;
        }
        let step = (stroke.settings.spacing * self.sculpt.radius_px).max(1.0);
        let mut last = stroke.last;
        let mut dabs = 0;
        while last.distance(position) >= step && dabs < MAX_DABS_PER_MOVE {
            last += (position - last).normalize() * step;
            self.sculpt_dab(last);
            dabs += 1;
        }
        if dabs == MAX_DABS_PER_MOVE {
            last = position;
        }
        if let Some(stroke) = self.sculpt.session.as_mut().and_then(|s| s.stroke.as_mut()) {
            stroke.last = last;
        }
        if dabs > 0 {
            self.sync_sculpt_view(cx);
        }
    }

    pub(crate) fn sculpt_mouse_up(&mut self, event: &MouseUpEvent, cx: &mut Context<Self>) {
        if event.button != MouseButton::Left {
            return;
        }
        if self
            .sculpt
            .session
            .as_ref()
            .is_some_and(|s| s.stroke.is_some())
        {
            self.finish_sculpt_stroke(cx);
            cx.notify();
        }
    }

    /// How far from the ring's centre the pointer stands for the value now.
    fn adjust_span(&self, strength: bool) -> f32 {
        if strength {
            self.sculpt.current().strength * STRENGTH_SPAN
        } else {
            self.sculpt.radius_px
        }
    }

    /// F (radius) or ⇧ F (strength): drag to size, click to keep.
    pub(crate) fn begin_sculpt_adjust(&mut self, strength: bool, cx: &mut Context<Self>) {
        let pointer = self.last_mouse;
        let start = if strength {
            self.sculpt.current().strength
        } else {
            self.sculpt.radius_px
        };
        let center = self
            .bounds
            .get()
            .contains(&crate::sketch::overlay::to_point(pointer))
            .then(|| pointer - Vec2::new(self.adjust_span(strength), 0.0));
        let Some(session) = self.sculpt.session.as_mut() else {
            return;
        };
        if session.stroke.is_some() {
            return;
        }
        session.adjust = Some(Adjust {
            strength,
            center,
            start,
        });
        self.status = if strength {
            crate::platform_shortcut(
                "Strength · Move to set · Click or Return applies · Esc cancels",
                "Strength · Move to set · Click or Enter applies · Esc cancels",
            )
        } else {
            crate::platform_shortcut(
                "Radius · Move to set · Click or Return applies · Esc cancels",
                "Radius · Move to set · Click or Enter applies · Esc cancels",
            )
        }
        .into();
        cx.notify();
    }

    fn end_sculpt_adjust(&mut self, cancel: bool, cx: &mut Context<Self>) {
        let Some(adjust) = self.sculpt.session.as_mut().and_then(|s| s.adjust.take()) else {
            return;
        };
        if cancel {
            if adjust.strength {
                self.sculpt.brush_mut().strength = adjust.start;
            } else {
                self.sculpt.radius_px = adjust.start;
            }
        }
        self.status = if adjust.strength {
            format!("Strength {:.2}", self.sculpt.current().strength)
        } else {
            format!("Radius {} px", self.sculpt.radius_px.round())
        };
        let position = self.last_mouse;
        self.update_sculpt_hover(position, gpui::Modifiers::default());
        cx.notify();
    }

    /// Keys while adjusting the radius or strength. Returns true if handled.
    pub(crate) fn sculpt_adjust_key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        if !self
            .sculpt
            .session
            .as_ref()
            .is_some_and(|s| s.adjust.is_some())
        {
            return false;
        }
        match key {
            "escape" => self.end_sculpt_adjust(true, cx),
            "enter" | "f" | "space" => self.end_sculpt_adjust(false, cx),
            _ => {}
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::scale_of;
    use glam::{Mat4, Vec3};

    #[test]
    fn scale_estimate_reads_uniform_scale() {
        let m = Mat4::from_scale(Vec3::splat(2.0)) * Mat4::from_rotation_y(0.7);
        assert!((scale_of(m) - 2.0).abs() < 1.0e-5);
        assert!((scale_of(m.inverse()) - 0.5).abs() < 1.0e-5);
    }
}
