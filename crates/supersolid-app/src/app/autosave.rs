//! When the browser build autosaves and how much it has to store, without
//! the browser calls (those are in `web`), so native tests can cover it.
use supersolid_core::Scene;

/// Ticks a change may wait when the document never settles, or when the last
/// attempt to store it failed. `web` ticks once a second.
const LONGEST_WAIT: u32 = 30;

/// What moves when the document may have changed.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Activity {
    /// Anything that draws the viewport again: most edits, but also camera
    /// moves and selection.
    pub redraws: u64,
    /// Counted edits and undo steps, some of which redraw nothing.
    pub edits: (u64, u64),
    pub project: u64,
    pub name: String,
    pub unsaved: bool,
}

/// Decides when to store. A save waits for a quiet tick, so dragging or
/// orbiting does not store every step, but steady work is stored too.
pub(super) struct Pace {
    seen: Activity,
    stored: Activity,
    failed: Option<Activity>,
    waited: u32,
}

impl Pace {
    /// `now` is what storage already holds.
    pub(super) fn new(now: Activity) -> Self {
        Self {
            seen: now.clone(),
            stored: now,
            failed: None,
            waited: 0,
        }
    }

    /// Whether to store on this tick. `editing` says that an edit is not
    /// finished: the scene may show a value the user is still choosing.
    pub(super) fn due(&mut self, now: &Activity, editing: bool) -> bool {
        let quiet = self.seen == *now;
        self.seen = now.clone();
        if self.stored == *now {
            self.waited = 0;
            return false;
        }
        self.waited += 1;
        let overdue = self.waited >= LONGEST_WAIT;
        if self.failed.as_ref() == Some(now) {
            return overdue;
        }
        // Playback redraws all the time. Without an edit to store it is not
        // worth interrupting.
        let edited = self.stored.edits != now.edits;
        quiet && !editing || overdue && (quiet || edited)
    }

    pub(super) fn stored(&mut self, now: Activity) {
        self.stored = now;
        self.failed = None;
        self.waited = 0;
    }

    pub(super) fn failed(&mut self, now: Activity) {
        self.failed = Some(now);
        self.waited = 0;
    }
}

/// Whether two scenes differ at most in the view of the camera, which is
/// stored on its own: writing the whole scene after every orbit would stop
/// the page for as long as it takes.
pub(super) fn same_document(stored: &mut Scene, scene: &Scene) -> bool {
    let camera = std::mem::replace(&mut stored.camera, scene.camera);
    let same = *stored == *scene;
    stored.camera = camera;
    same
}

#[cfg(test)]
mod tests {
    use super::{Activity, LONGEST_WAIT, Pace, same_document};
    use supersolid_core::{Primitive, Scene};

    /// Tick until something is stored, for at most `ticks`.
    fn wait(
        pace: &mut Pace,
        ticks: u32,
        editing: bool,
        mut now: impl FnMut() -> Activity,
    ) -> Option<u32> {
        (1..=ticks).find(|_| {
            let now = now();
            let due = pace.due(&now, editing);
            if due {
                pace.stored(now);
            }
            due
        })
    }

    #[test]
    fn sketch_edits_are_stored_although_they_redraw_nothing() {
        let mut now = Activity::default();
        let mut pace = Pace::new(now.clone());
        assert_eq!(wait(&mut pace, 100, false, || now.clone()), None);
        now.edits.1 += 1;
        assert_eq!(wait(&mut pace, 3, false, || now.clone()), Some(2));
        now.edits.0 += 1;
        assert_eq!(wait(&mut pace, 3, false, || now.clone()), Some(2));
    }

    #[test]
    fn saving_a_file_updates_what_is_stored_without_an_edit() {
        let mut now = Activity {
            unsaved: true,
            ..Default::default()
        };
        let mut pace = Pace::new(now.clone());
        now.unsaved = false;
        now.name = "bracket".into();
        assert_eq!(wait(&mut pace, 3, false, || now.clone()), Some(2));
    }

    #[test]
    fn steady_work_is_stored_every_half_minute() {
        let mut now = Activity::default();
        let mut pace = Pace::new(now.clone());
        for _ in 0..3 {
            let waited = wait(&mut pace, 100, false, || {
                now.redraws += 1;
                now.edits.0 += 1;
                now.clone()
            });
            assert_eq!(waited, Some(LONGEST_WAIT));
        }
        // Playback alone is left to run.
        pace.stored(now.clone());
        let waited = wait(&mut pace, 100, false, || {
            now.redraws += 1;
            now.clone()
        });
        assert_eq!(waited, None);
        assert_eq!(wait(&mut pace, 2, false, || now.clone()), Some(1));
    }

    #[test]
    fn an_unfinished_edit_waits_but_not_for_ever() {
        let mut now = Activity::default();
        let mut pace = Pace::new(now.clone());
        now.edits.0 += 1;
        now.redraws += 1;
        assert_eq!(wait(&mut pace, 10, true, || now.clone()), None);
        assert_eq!(wait(&mut pace, 1, false, || now.clone()), Some(1));
        now.redraws += 1;
        let waited = wait(&mut pace, 100, true, || now.clone());
        assert_eq!(waited, Some(LONGEST_WAIT));
    }

    #[test]
    fn a_failure_is_tried_again_after_the_next_change_and_now_and_then() {
        let mut now = Activity::default();
        let mut pace = Pace::new(now.clone());
        now.edits.0 += 1;
        assert!(!pace.due(&now, false));
        assert!(pace.due(&now, false));
        pace.failed(now.clone());
        let mut tries = 0;
        for _ in 0..LONGEST_WAIT * 2 {
            if pace.due(&now, false) {
                pace.failed(now.clone());
                tries += 1;
            }
        }
        assert_eq!(tries, 2);
        now.edits.0 += 1;
        assert_eq!(wait(&mut pace, 3, false, || now.clone()), Some(2));
    }

    #[test]
    fn only_the_view_may_differ_between_two_versions_of_a_document() {
        let mut scene = Scene::empty();
        let cube = scene.add(Primitive::Cube);
        let mut stored = scene.clone();
        scene.camera.yaw += 1.;
        assert!(same_document(&mut stored, &scene));
        assert_ne!(stored.camera, scene.camera);
        scene.object_mut(cube).unwrap().transform.translation.x += 1.;
        assert!(!same_document(&mut stored, &scene));
        assert_ne!(stored.camera, scene.camera);
        stored = scene.clone();
        scene.object_mesh_mut(cube).unwrap().positions[0].x += 0.5;
        assert!(!same_document(&mut stored, &scene));
    }
}
