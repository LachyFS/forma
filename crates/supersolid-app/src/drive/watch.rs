//! When an input becomes visible, told from the frames that were drawn.
//!
//! The clock is the bench's: a virtual display at 120 Hz. A frame is on
//! screen at the first refresh after the GPU finished it, and an input is on
//! time when its result is there at the second refresh after it: the first
//! draws it and the next one shows it.
use crate::latency::{PERIOD, refresh_after};
use gpui_platform_apple::metal_renderer::driven::Frame;
use std::time::Instant;

/// Frames without any change after which an input is said to do nothing. A
/// hover or a press shows in the first.
const PATIENCE: u32 = 4;

/// What the 3D view shows, as the Studio knows it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct View {
    /// Counts the changes to the scene, the camera and what is selected.
    pub wanted: u64,
    /// The newest change the picture on screen includes.
    pub painted: u64,
}

#[derive(Debug)]
struct Waiting {
    name: &'static str,
    at: Instant,
    /// What the scene had come to before the input.
    before: u64,
    /// The change the 3D view has to show, if the input made one.
    wanted: Option<u64>,
    refreshes: u32,
    /// The pixels of the 3D view when the input came.
    surfaces: u64,
    /// The first frame that looked different, and the one with everything.
    first: Option<u64>,
    done: Option<Option<u64>>,
}

/// When one input was visible.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Shown {
    pub name: &'static str,
    /// `None` when the picture did not change.
    pub result: Option<Seen>,
    /// The time ran out with the 3D view still behind.
    pub gave_up: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Seen {
    pub ms: f64,
    /// Refreshes after the one it was due at.
    pub late_by: u64,
    /// The first change, when the 3D view followed later.
    pub first_ms: f64,
}

#[derive(Default)]
pub(super) struct Watch {
    waiting: Vec<Waiting>,
    frame: u64,
    picture: u64,
    surfaces: u64,
    /// Refreshes since anything looked different.
    pub still_for: u32,
    /// The last frame that looked different.
    pub changed_at: Option<u64>,
}

impl Watch {
    pub(super) fn last_frame(&self) -> u64 {
        self.frame
    }

    /// An input is about to be sent. `at` is when it happened, which can be
    /// a moment ago if the app was busy.
    pub(super) fn input(&mut self, name: &'static str, at: Instant, view: View) {
        self.waiting.push(Waiting {
            name,
            at,
            before: view.wanted,
            wanted: None,
            refreshes: 0,
            surfaces: self.surfaces,
            first: None,
            done: None,
        });
    }

    /// The app had a turn, and may draw next. What changes in the scene until
    /// the first refresh after an input is that input's doing; what comes
    /// later, such as a solid from the kernel, is not.
    pub(super) fn before_drawing(&mut self, view: View) {
        for input in &mut self.waiting {
            if input.refreshes == 0 && view.wanted != input.before {
                input.wanted = Some(view.wanted);
            }
        }
    }

    /// Takes in the frames drawn since the last call.
    pub(super) fn frames(&mut self, frames: &[Frame], view: View) {
        for frame in frames {
            let new = frame.picture != self.picture || frame.surfaces != self.surfaces;
            self.picture = frame.picture;
            self.surfaces = frame.surfaces;
            self.frame = frame.number;
            if new {
                self.still_for = 0;
                self.changed_at = Some(frame.number);
            }
            for input in &mut self.waiting {
                if input.done.is_some() || frame.drawn < input.at {
                    continue;
                }
                if new && input.first.is_none() {
                    input.first = Some(frame.number);
                }
                match input.wanted {
                    Some(wanted) if view.painted < wanted => {}
                    // The 3D view was drawn again and came out the same.
                    Some(_) if frame.surfaces == input.surfaces => {
                        input.done = Some(input.first);
                    }
                    Some(_) => input.done = Some(Some(frame.number)),
                    None if input.first.is_some() => input.done = Some(input.first),
                    None => {}
                }
            }
        }
    }

    /// A refresh has passed, whether or not it drew anything.
    pub(super) fn after_refresh(&mut self) {
        self.still_for = self.still_for.saturating_add(1);
        for input in &mut self.waiting {
            input.refreshes += 1;
            if input.wanted.is_none() && input.refreshes >= PATIENCE && input.done.is_none() {
                input.done = Some(None);
            }
        }
    }

    pub(super) fn is_waiting(&self) -> bool {
        self.waiting.iter().any(|input| input.done.is_none())
    }

    /// The results so far, once `finished` knows when the GPU was done with
    /// each frame. `None` if it does not yet.
    pub(super) fn results(
        &mut self,
        start: Instant,
        finished: impl Fn(u64) -> Option<Instant>,
    ) -> Option<Vec<Shown>> {
        let shown_at = |frame: u64| {
            let refresh = refresh_after(finished(frame)?, start);
            Some((refresh, start + PERIOD * refresh as u32))
        };
        let results = self
            .waiting
            .iter()
            .map(|input| {
                let gave_up = input.done.is_none();
                let result = match input.done.flatten().or(input.first) {
                    Some(frame) => {
                        let (refresh, at) = shown_at(frame)?;
                        let (_, first) = shown_at(input.first.unwrap_or(frame))?;
                        let since = |at: Instant| {
                            at.saturating_duration_since(input.at).as_secs_f64() * 1000.0
                        };
                        Some(Seen {
                            ms: since(at),
                            late_by: refresh.saturating_sub(refresh_after(input.at, start) + 1),
                            first_ms: since(first),
                        })
                    }
                    None => None,
                };
                Some(Shown {
                    name: input.name,
                    result,
                    gave_up,
                })
            })
            .collect::<Option<Vec<_>>>()?;
        self.waiting.clear();
        Some(results)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// A display whose refresh `k` is at `start + k * PERIOD`, and an app that
    /// draws at a refresh and is done with it after `gpu`.
    struct Bench {
        start: Instant,
        watch: Watch,
        frames: Vec<Frame>,
        view: View,
    }

    impl Bench {
        fn new() -> Self {
            Self {
                start: Instant::now(),
                watch: Watch::default(),
                frames: Vec::new(),
                view: View {
                    wanted: 7,
                    painted: 7,
                },
            }
        }

        fn at(&self, refreshes: f64) -> Instant {
            self.start + PERIOD.mul_f64(refreshes)
        }

        fn input(&mut self, at: f64) {
            self.watch.input("move", self.at(at), self.view);
        }

        fn draw(&mut self, refresh: f64, gpu: f64, picture: u64, surfaces: u64) {
            self.watch.before_drawing(self.view);
            let drawn = self.at(refresh);
            let frame = Frame {
                number: self.frames.len() as u64 + 1,
                drawn,
                finished: Some(drawn + PERIOD.mul_f64(gpu)),
                picture,
                surfaces,
            };
            self.frames.push(frame);
            self.watch.frames(&[frame], self.view);
            self.watch.after_refresh();
        }

        fn results(&mut self) -> Vec<Shown> {
            let frames = self.frames.clone();
            self.watch
                .results(self.start, |number| frames[number as usize - 1].finished)
                .unwrap()
        }
    }

    fn close(a: f64, refreshes: f64) -> bool {
        (a - PERIOD.as_secs_f64() * 1000.0 * refreshes).abs() < 0.01
    }

    #[test]
    fn the_next_refresh_draws_it_and_the_one_after_shows_it() {
        let mut bench = Bench::new();
        bench.draw(1.0, 0.2, 1, 1);
        bench.input(1.5);
        bench.draw(2.0, 0.3, 2, 1);
        assert!(!bench.watch.is_waiting());
        let shown = bench.results()[0];
        let seen = shown.result.unwrap();
        assert!(close(seen.ms, 1.5), "{seen:?}");
        assert_eq!((seen.late_by, shown.gave_up), (0, false));
        assert!(
            bench
                .watch
                .results(bench.start, |_| None)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn a_frame_the_gpu_holds_on_to_is_late_by_every_refresh_it_misses() {
        let mut bench = Bench::new();
        bench.draw(1.0, 0.2, 1, 1);
        bench.input(1.5);
        bench.draw(2.0, 1.4, 2, 1);
        let seen = bench.results()[0].result.unwrap();
        assert!(close(seen.ms, 2.5), "{seen:?}");
        assert_eq!(seen.late_by, 1);
    }

    #[test]
    fn a_change_to_the_scene_is_shown_when_the_3d_view_has_it() {
        let mut bench = Bench::new();
        bench.draw(1.0, 0.2, 1, 1);
        bench.input(1.5);
        bench.view.wanted = 8;
        // The panel answers first, with the old picture beside it.
        bench.draw(2.0, 0.2, 2, 1);
        assert!(bench.watch.is_waiting());
        // Another change of the panel is not the result either.
        bench.draw(3.0, 0.2, 3, 1);
        bench.view.painted = 8;
        bench.draw(4.0, 0.2, 3, 2);
        let seen = bench.results()[0].result.unwrap();
        assert!(close(seen.ms, 3.5) && close(seen.first_ms, 1.5), "{seen:?}");
        assert_eq!(seen.late_by, 2);
    }

    #[test]
    fn a_change_the_3d_view_does_not_show_counts_where_it_does_show() {
        let mut bench = Bench::new();
        bench.draw(1.0, 0.2, 1, 1);
        bench.input(1.5);
        bench.view.wanted = 8;
        bench.draw(2.0, 0.2, 2, 1);
        bench.view.painted = 8;
        bench.draw(3.0, 0.2, 2, 1);
        let seen = bench.results()[0].result.unwrap();
        assert!(close(seen.ms, 1.5), "{seen:?}");
    }

    #[test]
    fn an_input_that_changes_nothing_is_said_to_change_nothing() {
        let mut bench = Bench::new();
        bench.draw(1.0, 0.2, 1, 1);
        bench.input(1.5);
        for refresh in 2..=5 {
            assert!(bench.watch.is_waiting());
            bench.draw(f64::from(refresh), 0.2, 1, 1);
        }
        assert!(!bench.watch.is_waiting());
        assert_eq!(
            bench.results(),
            [Shown {
                name: "move",
                result: None,
                gave_up: false
            }]
        );
        assert_eq!(bench.watch.still_for, 4 + 1);
    }

    #[test]
    fn frames_from_before_the_input_do_not_count() {
        let mut bench = Bench::new();
        bench.draw(1.0, 0.2, 1, 1);
        bench.input(2.5);
        bench.draw(2.0, 0.2, 2, 1);
        assert!(bench.watch.is_waiting());
        bench.draw(3.0, 0.2, 3, 1);
        assert!(close(bench.results()[0].result.unwrap().ms, 1.5));
    }

    #[test]
    fn results_wait_for_the_gpu() {
        let mut bench = Bench::new();
        bench.input(0.5);
        bench.draw(1.0, 0.2, 1, 1);
        assert_eq!(bench.watch.results(bench.start, |_| None), None);
        assert!(!bench.results().is_empty());
        assert!(bench.start.elapsed() < Duration::from_secs(60));
    }
}
