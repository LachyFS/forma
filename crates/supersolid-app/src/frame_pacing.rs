//! How large to render while the view moves, and how long a draw may wait.
//!
//! An input is on time when the next display refresh shows its result. Two
//! rules make that hold (docs/PERFORMANCE.md has the budgets):
//!
//! - **A draw waits for a frame that is nearly done.** The render worker
//!   starts as soon as an input changes something, on average half a refresh
//!   before the window is drawn. A frame that needs a little longer than that
//!   would be shown one refresh late, so the draw gives it until
//!   [`FRAME_WAIT`] after it began, and only when the worker expects to make
//!   it (`RenderWorker::wait_frame`). Overlays and geometry then move
//!   together.
//! - **A moving view costs no more than the budget.** When a full-size frame
//!   takes the GPU longer than [`GPU_BUDGET_MS`], frames are drawn at a half,
//!   third or quarter of the size while input keeps changing the view, and at
//!   full size again [`SETTLE`] after the last change. A renderer that fits
//!   the budget is never scaled, and nothing at rest ever is.
use crate::platform::Instant;
use std::time::Duration;
use supersolid_render::RenderMode;

/// How long after a draw begins it still waits for the frame it wants. The
/// rest of the refresh (8.3 ms at 120 Hz) belongs to painting the overlays
/// and to the compositor.
pub(crate) const FRAME_WAIT: Duration = Duration::from_micros(4500);

/// GPU time a frame may take while the view moves.
pub(crate) const GPU_BUDGET_MS: f64 = 4.5;

/// Changes no further apart than this are one motion.
const MOTION_GAP: Duration = Duration::from_millis(60);

/// Rest after the last change before the view is drawn at full size.
pub(crate) const SETTLE: Duration = Duration::from_millis(70);

/// The same while a button holds a drag that is likely to go on. A full-size
/// frame that takes longer than a refresh would delay its next change.
pub(crate) const SETTLE_HELD: Duration = Duration::from_millis(250);

/// Most the view shrinks by in each direction.
const MAX_DIVISOR: u32 = 4;

#[derive(Default)]
pub(crate) struct FramePacing {
    last_change: Option<Instant>,
    /// What each side of the frame is divided by; 0 between motions.
    divisor: u32,
    /// GPU milliseconds per pixel in each render mode, as last measured.
    cost: [Option<f64>; 4],
    /// The render mode, and the first generation rendered in it.
    mode: Option<(RenderMode, u64)>,
    /// A task waits for the motion to end.
    settling: bool,
    /// How long the last draw waited for its frame.
    pub(crate) waited: Duration,
}

impl FramePacing {
    /// Records a change of the view at `now`. `held` says that a drag or
    /// scroll is known to be under way, so even its first change is motion.
    /// Returns whether a motion began or goes on.
    pub(crate) fn change(
        &mut self,
        now: Instant,
        held: bool,
        mode: RenderMode,
        pixels: u64,
    ) -> bool {
        let moving = held
            || self
                .last_change
                .is_some_and(|last| now.saturating_duration_since(last) <= MOTION_GAP);
        self.last_change = Some(now);
        if moving {
            // Never sharper again within a motion: a size that flickers with
            // the measurements reads worse than a steady one.
            self.divisor = self.divisor.max(self.fitting(mode, pixels));
        } else {
            self.divisor = 0;
        }
        moving
    }

    /// The change about to be recorded is part of a continuous gesture (a
    /// scroll or pinch), even if it is the first one.
    pub(crate) fn begin_motion(&mut self) {
        self.last_change = Some(Instant::now());
    }

    /// The smallest divisor that keeps `pixels` within the GPU budget.
    fn fitting(&self, mode: RenderMode, pixels: u64) -> u32 {
        let Some(cost) = self.cost[mode as usize] else {
            return 1;
        };
        let full = cost * pixels as f64;
        (1..MAX_DIVISOR)
            .find(|d| full / f64::from(d * d) <= GPU_BUDGET_MS)
            .unwrap_or(MAX_DIVISOR)
    }

    /// The size to render a `width` by `height` viewport at now. Even, as
    /// the modelling modes' full sizes are.
    pub(crate) fn size(&self, width: u32, height: u32) -> (u32, u32) {
        let divisor = self.divisor.max(1);
        if divisor == 1 {
            return (width, height);
        }
        let part = |value: u32| (value.div_ceil(divisor).div_ceil(2) * 2).max(2);
        (part(width), part(height))
    }

    /// Whether frames are being drawn below full size.
    pub(crate) fn reduced(&self) -> bool {
        self.divisor > 1
    }

    /// Generation `generation` is rendered in `mode`.
    pub(crate) fn rendering(&mut self, mode: RenderMode, generation: u64) {
        if self.mode.is_none_or(|(current, _)| current != mode) {
            self.mode = Some((mode, generation));
        }
    }

    /// The mode a finished frame was rendered in, unless it predates the
    /// current one.
    pub(crate) fn mode_of(&self, generation: u64) -> Option<RenderMode> {
        self.mode
            .filter(|(_, since)| generation >= *since)
            .map(|(mode, _)| mode)
    }

    /// A frame of `pixels` in `mode` took the GPU `ms`.
    pub(crate) fn measured(&mut self, mode: RenderMode, pixels: u64, ms: f64) {
        if pixels == 0 || !ms.is_finite() || ms <= 0.0 {
            return;
        }
        let new = ms / pixels as f64;
        let cost = &mut self.cost[mode as usize];
        // Slower counts at once; faster has to prove itself.
        *cost = Some(match *cost {
            Some(old) if new < old => old * 0.8 + new * 0.2,
            _ => new,
        });
    }

    /// Claims the wait for the motion's end. False when a task has it.
    pub(crate) fn begin_settling(&mut self) -> bool {
        !std::mem::replace(&mut self.settling, true)
    }

    /// Whether changes are still coming in: false once the view has rested,
    /// even with the button down.
    pub(crate) fn is_moving(&self) -> bool {
        self.settling
    }

    /// How much longer the view has to rest, or `None` when it has settled,
    /// which ends the motion. `held` says a drag is still under way.
    pub(crate) fn settle(&mut self, now: Instant, held: bool) -> Option<Duration> {
        // At full size already, there is nothing to put off.
        let rest = if held && self.reduced() {
            SETTLE_HELD
        } else {
            SETTLE
        };
        let rested = self
            .last_change
            .map_or(rest, |last| now.saturating_duration_since(last));
        if rested < rest {
            // Letting go ends the drag's longer rest early.
            return Some((rest - rested).min(SETTLE));
        }
        self.settling = false;
        self.divisor = 0;
        self.last_change = None;
        None
    }
}

/// What the render worker is doing, for deciding whether a draw should wait.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Flight {
    /// The generation being rendered and when it should be done.
    pub running: Option<(u64, Instant)>,
    /// The generation requested behind it and when that should be done.
    pub waiting: Option<(u64, Instant)>,
}

impl Flight {
    /// The newest generation past `shown` that should be done by `deadline`.
    pub(crate) fn worth_waiting_for(&self, shown: u64, deadline: Instant) -> Option<u64> {
        [self.waiting, self.running]
            .into_iter()
            .flatten()
            .find(|(generation, done)| *generation > shown && *done <= deadline)
            .map(|(generation, _)| generation)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FULL: u64 = 2362 * 1600;

    fn at(start: Instant, ms: u64) -> Instant {
        start + Duration::from_millis(ms)
    }

    #[test]
    fn a_single_change_renders_at_full_size() {
        let mut pacing = FramePacing::default();
        let start = Instant::now();
        pacing.measured(RenderMode::MaterialPreview, FULL, 50.0);
        assert!(!pacing.change(start, false, RenderMode::MaterialPreview, FULL));
        assert_eq!(pacing.size(2362, 1600), (2362, 1600));
        // A second one much later is again a change of its own.
        assert!(!pacing.change(at(start, 500), false, RenderMode::MaterialPreview, FULL));
        assert!(!pacing.reduced());
    }

    #[test]
    fn motion_shrinks_only_what_misses_the_budget() {
        let start = Instant::now();
        for (ms, divisor) in [(1.0, 1), (4.4, 1), (12.0, 2), (30.0, 3), (90.0, 4)] {
            let mut pacing = FramePacing::default();
            pacing.measured(RenderMode::Solid, FULL, ms);
            assert!(pacing.change(start, true, RenderMode::Solid, FULL));
            assert_eq!(pacing.divisor, divisor, "{ms} ms");
        }
        let mut pacing = FramePacing::default();
        // Nothing measured yet: full size, then as measured.
        assert!(pacing.change(start, true, RenderMode::Solid, FULL));
        assert_eq!(pacing.size(2362, 1600), (2362, 1600));
        pacing.measured(RenderMode::Solid, FULL, 12.0);
        pacing.change(at(start, 8), false, RenderMode::Solid, FULL);
        assert_eq!(pacing.size(2362, 1600), (1182, 800));
        // It stays down within the motion, whatever it measures.
        for _ in 0..50 {
            pacing.measured(RenderMode::Solid, FULL, 0.5);
        }
        pacing.change(at(start, 16), false, RenderMode::Solid, FULL);
        assert!(pacing.reduced());
        // Other modes have costs of their own.
        assert_eq!(pacing.fitting(RenderMode::Rendered, FULL), 1);
    }

    #[test]
    fn a_rested_view_settles_once_at_full_size() {
        let start = Instant::now();
        let mut pacing = FramePacing::default();
        pacing.measured(RenderMode::Solid, FULL, 40.0);
        pacing.change(start, true, RenderMode::Solid, FULL);
        assert!(pacing.begin_settling());
        assert!(!pacing.begin_settling(), "one task is enough");
        pacing.change(at(start, 50), false, RenderMode::Solid, FULL);
        let left = pacing.settle(at(start, 70), false).expect("still moving");
        assert_eq!(left, Duration::from_millis(50));
        // A drag that pauses with the button down is likely to go on.
        let left = pacing.settle(at(start, 121), true).expect("held");
        assert_eq!(left, SETTLE);
        assert_eq!(pacing.settle(at(start, 121), false), None);
        assert_eq!(pacing.size(2362, 1600), (2362, 1600));
        assert!(pacing.begin_settling());
    }

    #[test]
    fn frames_from_before_a_mode_change_do_not_count_for_the_new_mode() {
        let mut pacing = FramePacing::default();
        assert_eq!(pacing.mode_of(0), None);
        pacing.rendering(RenderMode::Solid, 3);
        pacing.rendering(RenderMode::Solid, 4);
        assert_eq!(pacing.mode_of(3), Some(RenderMode::Solid));
        pacing.rendering(RenderMode::Rendered, 5);
        assert_eq!(pacing.mode_of(4), None);
        assert_eq!(pacing.mode_of(5), Some(RenderMode::Rendered));
    }

    #[test]
    fn draws_wait_for_the_newest_frame_that_will_make_it() {
        let start = Instant::now();
        let deadline = at(start, 5);
        let flight = Flight {
            running: Some((7, at(start, 2))),
            waiting: Some((8, at(start, 4))),
        };
        assert_eq!(flight.worth_waiting_for(6, deadline), Some(8));
        assert_eq!(flight.worth_waiting_for(8, deadline), None);
        let slow = Flight {
            waiting: Some((8, at(start, 6))),
            ..flight
        };
        assert_eq!(slow.worth_waiting_for(6, deadline), Some(7));
        assert_eq!(slow.worth_waiting_for(7, deadline), None);
        assert_eq!(Flight::default().worth_waiting_for(0, deadline), None);
    }
}
