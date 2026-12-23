//! F-curve evaluation and handle calculation, ported from Blender
//! (`BKE_fcurve_handles_recalc_ex`, `BKE_nurb_handle_calc`,
//! `BKE_nurb_handle_smooth_fcurve`, `fcurve_eval_keyframes` and `BLI_easing`)
//! so a curve keyed here plays back exactly as the same keys do in Blender 5.
//! `tests.rs` checks both against values sampled from Blender 5.0.1.
use super::{Easing, Extrapolation, FCurve, HandleType, Interpolation, Keyframe, Smoothing};

/// Keys closer than this (in frames) count as the same frame.
pub const FRAME_EPSILON: f32 = 1.0e-4;

impl HandleType {
    fn is_auto(self) -> bool {
        matches!(self, Self::Auto | Self::AutoClamped)
    }
}

impl Keyframe {
    /// Both handles automatic (Blender's `BEZT_IS_AUTOH`).
    fn auto_both(&self) -> bool {
        self.left.kind.is_auto() && self.right.kind.is_auto()
    }
}

// ---------------------------------------------------------------- handles

impl FCurve {
    /// Sort the keys by frame and recompute automatic and vector handles,
    /// as Blender does after every key edit. Free and aligned handles keep
    /// their positions (aligned ones are straightened through their key).
    pub fn recalc_handles(&mut self) {
        self.keys.sort_by(|a, b| {
            a.frame
                .partial_cmp(&b.frame)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let total = self.keys.len();
        if total == 0 {
            return;
        }
        if total == 1 {
            let key = &mut self.keys[0];
            if key.left.kind != HandleType::Free {
                key.left.frame = key.frame - 1.0;
                key.left.value = key.value;
            }
            if key.right.kind != HandleType::Free {
                key.right.frame = key.frame + 1.0;
                key.right.value = key.value;
            }
            return;
        }
        let smoothing = self.smoothing;
        // Keys whose handles must not move in the smoothing pass
        // (Blender's `HD_AUTOTYPE_LOCKED_FINAL`).
        let mut locked = vec![false; total];
        for i in 0..total {
            let key = &mut self.keys[i];
            if key.left.frame > key.frame {
                key.left.frame = key.frame;
            }
            if key.right.frame < key.frame {
                key.right.frame = key.frame;
            }
            let prev = (i > 0).then(|| self.keys[i - 1]);
            let next = (i + 1 < total).then(|| self.keys[i + 1]);
            locked[i] = calc_handle(&mut self.keys[i], prev.as_ref(), next.as_ref(), smoothing);
            let key = &mut self.keys[i];
            // Automatic ease in and out at the ends of a held curve.
            if key.auto_both()
                && (i == 0 || i == total - 1)
                && self.extrapolation == Extrapolation::Constant
            {
                key.left.value = key.value;
                key.right.value = key.value;
                locked[i] = true;
            }
            // Duplicate frames (mid-drag) would make smoothing fail outright.
            if i > 0 && self.keys[i - 1].frame >= self.keys[i].frame {
                locked[i - 1] = true;
                locked[i] = true;
            }
        }
        if smoothing == Smoothing::ContinuousAcceleration {
            smooth_fcurve(&mut self.keys, &locked);
        }
    }
}

/// Blender's `calchandleNurb_intern` for F-curves. Returns whether the key's
/// automatic handles were locked flat at an extreme.
fn calc_handle(
    key: &mut Keyframe,
    prev: Option<&Keyframe>,
    next: Option<&Keyframe>,
    smoothing: Smoothing,
) -> bool {
    let mut locked = false;
    if key.left.kind == HandleType::Free && key.right.kind == HandleType::Free {
        return false;
    }
    let p2 = [key.frame, key.value];
    let (p1, p3) = match (prev, next) {
        (Some(prev), Some(next)) => ([prev.frame, prev.value], [next.frame, next.value]),
        (None, Some(next)) => {
            let p3 = [next.frame, next.value];
            ([2.0 * p2[0] - p3[0], 2.0 * p2[1] - p3[1]], p3)
        }
        (Some(prev), None) => {
            let p1 = [prev.frame, prev.value];
            (p1, [2.0 * p2[0] - p1[0], 2.0 * p2[1] - p1[1]])
        }
        (None, None) => return false,
    };
    let dvec_a = [p2[0] - p1[0], p2[1] - p1[1]];
    let dvec_b = [p3[0] - p2[0], p3[1] - p2[1]];
    let mut len_a = dvec_a[0];
    let mut len_b = dvec_b[0];
    if len_a == 0.0 {
        len_a = 1.0;
    }
    if len_b == 0.0 {
        len_b = 1.0;
    }
    let mut h1 = [key.left.frame, key.left.value];
    let mut h2 = [key.right.frame, key.right.value];
    if key.left.kind.is_auto() || key.right.kind.is_auto() {
        let tvec = [
            dvec_b[0] / len_b + dvec_a[0] / len_a,
            dvec_b[1] / len_b + dvec_a[1] / len_a,
        ];
        let mut len = if smoothing == Smoothing::None {
            tvec[0]
        } else {
            // A third of each interval, so x(t) of every segment is linear.
            6.0 / 2.5614
        };
        len *= 2.5614;
        if len != 0.0 {
            let mut left_violate = false;
            let mut right_violate = false;
            if smoothing == Smoothing::None {
                if len_a > 5.0 * len_b {
                    len_a = 5.0 * len_b;
                }
                if len_b > 5.0 * len_a {
                    len_b = 5.0 * len_a;
                }
            }
            if key.left.kind.is_auto() {
                len_a /= len;
                h1 = [p2[0] - tvec[0] * len_a, p2[1] - tvec[1] * len_a];
                if key.left.kind == HandleType::AutoClamped
                    && let (Some(prev), Some(next)) = (prev, next)
                {
                    let ydiff1 = prev.value - key.value;
                    let ydiff2 = next.value - key.value;
                    if (ydiff1 <= 0.0 && ydiff2 <= 0.0) || (ydiff1 >= 0.0 && ydiff2 >= 0.0) {
                        h1[1] = key.value;
                        locked = true;
                    } else if ydiff1 <= 0.0 {
                        if prev.value > h1[1] {
                            h1[1] = prev.value;
                            left_violate = true;
                        }
                    } else if prev.value < h1[1] {
                        h1[1] = prev.value;
                        left_violate = true;
                    }
                }
            }
            if key.right.kind.is_auto() {
                len_b /= len;
                h2 = [p2[0] + tvec[0] * len_b, p2[1] + tvec[1] * len_b];
                if key.right.kind == HandleType::AutoClamped
                    && let (Some(prev), Some(next)) = (prev, next)
                {
                    let ydiff1 = prev.value - key.value;
                    let ydiff2 = next.value - key.value;
                    if (ydiff1 <= 0.0 && ydiff2 <= 0.0) || (ydiff1 >= 0.0 && ydiff2 >= 0.0) {
                        h2[1] = key.value;
                        locked = true;
                    } else if ydiff1 <= 0.0 {
                        if next.value < h2[1] {
                            h2[1] = next.value;
                            right_violate = true;
                        }
                    } else if next.value > h2[1] {
                        h2[1] = next.value;
                        right_violate = true;
                    }
                }
            }
            if left_violate || right_violate {
                let h1_x = h1[0] - p2[0];
                let h2_x = p2[0] - h2[0];
                if left_violate {
                    h2[1] = p2[1] + ((p2[1] - h1[1]) / h1_x) * h2_x;
                } else {
                    h1[1] = p2[1] + ((p2[1] - h2[1]) / h2_x) * h1_x;
                }
            }
        }
    }
    if key.left.kind == HandleType::Vector {
        h1 = [p2[0] - dvec_a[0] / 3.0, p2[1] - dvec_a[1] / 3.0];
    }
    if key.right.kind == HandleType::Vector {
        h2 = [p2[0] + dvec_b[0] / 3.0, p2[1] + dvec_b[1] / 3.0];
    }
    let aligned = |kind: HandleType| kind == HandleType::Aligned;
    if !(key.left.kind == HandleType::Free
        || key.right.kind == HandleType::Free
        || !(aligned(key.left.kind) || aligned(key.right.kind)))
    {
        let distance = |h: [f32; 2]| ((h[0] - p2[0]).powi(2) + (h[1] - p2[1]).powi(2)).sqrt();
        let mut len_a = distance(h1);
        let mut len_b = distance(h2);
        if len_a == 0.0 {
            len_a = 1.0;
        }
        if len_b == 0.0 {
            len_b = 1.0;
        }
        let ratio = len_a / len_b;
        // The right handle follows the left one (Blender's order when the
        // left handle was the one edited).
        if aligned(key.right.kind) && len_a > 1.0e-5 {
            let len = 1.0 / ratio;
            h2 = [p2[0] + len * (p2[0] - h1[0]), p2[1] + len * (p2[1] - h1[1])];
        }
        if aligned(key.left.kind) && len_b > 1.0e-5 {
            let len = ratio;
            h1 = [p2[0] + len * (p2[0] - h2[0]), p2[1] + len * (p2[1] - h2[1])];
        }
    }
    key.left.frame = h1[0];
    key.left.value = h1[1];
    key.right.frame = h2[0];
    key.right.value = h2[1];
    locked
}

/// Blender's `is_free_auto_point`.
fn free_auto(key: &Keyframe, locked: bool) -> bool {
    key.auto_both() && !locked
}

/// Blender's `BKE_nurb_handle_smooth_fcurve` without cyclic extrapolation:
/// runs of free automatic keys get handle heights that keep acceleration
/// continuous across each key.
fn smooth_fcurve(keys: &mut [Keyframe], locked: &[bool]) {
    let total = keys.len();
    let mut start = 0;
    let mut count = 1;
    for j in 1..total {
        if !free_auto(&keys[j], locked[j]) {
            smooth_run(keys, locked, start, count + 1);
            start = j;
            count = 1;
        } else {
            count += 1;
        }
    }
    if count > 1 {
        smooth_run(keys, locked, start, count);
    }
}

fn solve_end_handle(kind: HandleType, end: bool, locked: bool) -> bool {
    kind == HandleType::Vector || (end && kind.is_auto() && !locked)
}

fn handle_adjust(size: &mut [f32; 2], dx: f32) -> f32 {
    let fac = dx / (size[0] + dx / 3.0);
    if fac < 1.0 {
        size[0] *= fac;
        size[1] *= fac;
    }
    1.0 - 3.0 * size[0] / dx
}

/// Blender's `bezier_handle_calc_smooth_fcurve` for one run of keys.
fn smooth_run(keys: &mut [Keyframe], locked: &[bool], start: usize, count: usize) {
    if count < 2 {
        return;
    }
    let total = keys.len();
    let last = start + count - 1;
    let solve_first = solve_end_handle(keys[start].right.kind, start == 0, locked[start]);
    let solve_last = solve_end_handle(keys[last].left.kind, start + count == total, locked[last]);
    if count == 2 && solve_first == solve_last {
        return;
    }
    let mut dx = vec![f32::NAN; count];
    let mut dy = vec![f32::NAN; count];
    for i in 1..count {
        let j = start + i;
        dx[i] = keys[j].frame - keys[j - 1].frame;
        dy[i] = keys[j].value - keys[j - 1].value;
    }
    let mut l = vec![1.0_f32; count];
    for i in 1..count - 1 {
        l[i] = dx[i + 1] / dx[i];
    }
    let mut hmax = vec![f32::MAX; count];
    let mut hmin = vec![-f32::MAX; count];
    let clamped = |key: &Keyframe| {
        key.left.kind == HandleType::AutoClamped || key.right.kind == HandleType::AutoClamped
    };
    let mut clamped_cur = clamped(&keys[start]);
    for i in 1..count {
        let clamped_prev = clamped_cur;
        clamped_cur = clamped(&keys[start + i]);
        clamp_handle(
            &mut hmax,
            &mut hmin,
            i - 1,
            dy[i],
            clamped_prev,
            clamped_prev,
        );
        clamp_handle(
            &mut hmax,
            &mut hmin,
            i,
            dy[i] * l[i],
            clamped_cur,
            clamped_cur,
        );
    }
    let (mut a, mut b, mut c, mut d) = (
        vec![0.0_f32; count],
        vec![0.0_f32; count],
        vec![0.0_f32; count],
        vec![0.0_f32; count],
    );
    let mut first_adjust = 0.0;
    let mut last_adjust = 0.0;
    if !solve_first {
        let key = &keys[start];
        let mut size = [key.right.frame - key.frame, key.right.value - key.value];
        first_adjust = handle_adjust(&mut size, dx[1]);
        lock_unknown(&mut a, &mut b, &mut c, &mut d, 0, size[1]);
    } else {
        // No acceleration at the start: a natural spline end.
        a[0] = 0.0;
        b[0] = 2.0;
        c[0] = 1.0 / l[1];
        d[0] = dy[1];
    }
    if !solve_last {
        let key = &keys[last];
        let mut size = [key.frame - key.left.frame, key.value - key.left.value];
        last_adjust = handle_adjust(&mut size, dx[count - 1]);
        lock_unknown(&mut a, &mut b, &mut c, &mut d, count - 1, size[1]);
    } else {
        let i = count - 1;
        a[i] = l[i] * l[i];
        b[i] = 2.0 * l[i];
        c[i] = 0.0;
        d[i] = dy[i] * l[i] * l[i];
    }
    for i in 1..count - 1 {
        // Continuous acceleration across key i.
        a[i] = l[i] * l[i];
        b[i] = 2.0 * (l[i] + 1.0);
        c[i] = 1.0 / l[i + 1];
        d[i] = dy[i] * l[i] * l[i] + dy[i + 1];
    }
    if count > 2 || solve_last {
        b[1] += l[1] * first_adjust;
    }
    if count > 2 || solve_first {
        b[count - 2] += last_adjust;
    }
    let mut h = vec![0.0_f32; count];
    if !solve_with_limits(&mut a, &mut b, &mut c, &mut d, &mut h, &hmin, &hmax) {
        return;
    }
    for i in 1..count - 1 {
        let j = start + i;
        let end = j == total - 1;
        output_handle(&mut keys[j], false, -h[i] / l[i], end);
        output_handle(&mut keys[j], true, h[i], end);
    }
    if solve_first {
        output_handle(&mut keys[start], true, h[0], start == 0);
    }
    if solve_last {
        output_handle(
            &mut keys[last],
            false,
            -h[count - 1] / l[count - 1],
            start + count == total,
        );
    }
}

fn clamp_handle(
    hmax: &mut [f32],
    hmin: &mut [f32],
    i: usize,
    dy: f32,
    no_reverse: bool,
    no_overshoot: bool,
) {
    if dy > 0.0 {
        if no_overshoot {
            hmax[i] = hmax[i].min(dy);
        }
        if no_reverse {
            hmin[i] = 0.0;
        }
    } else if dy < 0.0 {
        if no_reverse {
            hmax[i] = 0.0;
        }
        if no_overshoot {
            hmin[i] = hmin[i].max(dy);
        }
    } else if no_reverse || no_overshoot {
        hmax[i] = 0.0;
        hmin[i] = 0.0;
    }
}

fn lock_unknown(a: &mut [f32], b: &mut [f32], c: &mut [f32], d: &mut [f32], i: usize, value: f32) {
    a[i] = 0.0;
    c[i] = 0.0;
    b[i] = 1.0;
    d[i] = value;
}

/// Thomas algorithm in double precision (`BLI_tridiagonal_solve`).
fn tridiagonal_solve(a: &[f32], b: &[f32], c: &[f32], d: &[f32], x: &mut [f32]) -> bool {
    let count = a.len();
    if count == 0 {
        return false;
    }
    let mut c1 = vec![0.0_f64; count];
    let mut d1 = vec![0.0_f64; count];
    let mut c_prev = f64::from(c[0]) / f64::from(b[0]);
    let mut d_prev = f64::from(d[0]) / f64::from(b[0]);
    c1[0] = c_prev;
    d1[0] = d_prev;
    for i in 1..count {
        let denum = f64::from(b[i]) - f64::from(a[i]) * c_prev;
        c_prev = f64::from(c[i]) / denum;
        d_prev = (f64::from(d[i]) - f64::from(a[i]) * d_prev) / denum;
        c1[i] = c_prev;
        d1[i] = d_prev;
    }
    let mut x_prev = d_prev;
    x[count - 1] = x_prev as f32;
    for i in (0..count - 1).rev() {
        x_prev = d1[i] - c1[i] * x_prev;
        x[i] = x_prev as f32;
    }
    x_prev.is_finite()
}

/// Blender's `tridiagonal_solve_with_limits`: solve, lock handles that
/// overshoot their limits, and release locked ones that want to move back.
fn solve_with_limits(
    a: &mut [f32],
    b: &mut [f32],
    c: &mut [f32],
    d: &mut [f32],
    h: &mut [f32],
    hmin: &[f32],
    hmax: &[f32],
) -> bool {
    let count = a.len();
    let (a0, b0, c0, d0) = (a.to_vec(), b.to_vec(), c.to_vec(), d.to_vec());
    let mut is_locked = vec![false; count];
    let mut unlocks = vec![0_u8; count];
    // Every iteration locks or unlocks at least one handle, and each can
    // unlock at most twice; the bound only guards against float surprises.
    for _ in 0..(count * 8 + 8) {
        if !tridiagonal_solve(a, b, c, d, h) {
            return false;
        }
        let mut all = false;
        let mut locked = false;
        let mut overshoot;
        loop {
            overshoot = false;
            for i in 0..count {
                if h[i] >= hmin[i] && h[i] <= hmax[i] {
                    continue;
                }
                overshoot = true;
                let target = if h[i] > hmax[i] { hmax[i] } else { hmin[i] };
                // Prefer locking handles that move in the right direction.
                if target != 0.0 || all {
                    is_locked[i] = true;
                    lock_unknown(a, b, c, d, i, target);
                    locked = true;
                }
            }
            all = true;
            if !(overshoot && !locked) {
                break;
            }
        }
        let mut unlocked = false;
        if !locked {
            for i in 0..count {
                if !is_locked[i] || unlocks[i] >= 2 {
                    continue;
                }
                let before = if i > 0 { h[i - 1] } else { h[count - 1] };
                let after = if i + 1 < count { h[i + 1] } else { h[0] };
                let state = a0[i] * before + b0[i] * h[i] + c0[i] * after - d0[i];
                let relax = -state * b0[i];
                if (relax > 0.0 && h[i] < hmax[i]) || (relax < 0.0 && h[i] > hmin[i]) {
                    a[i] = a0[i];
                    b[i] = b0[i];
                    c[i] = c0[i];
                    d[i] = d0[i];
                    is_locked[i] = false;
                    unlocks[i] += 1;
                    unlocked = true;
                }
            }
        }
        if !(overshoot || unlocked) {
            return true;
        }
    }
    true
}

/// Blender's `bezier_output_handle`: move an automatic or vector handle to
/// `dy` above its key, keeping its frame.
fn output_handle(key: &mut Keyframe, right: bool, dy: f32, endpoint: bool) {
    let (target, other) = if right {
        (key.right, key.left)
    } else {
        (key.left, key.right)
    };
    if !matches!(
        target.kind,
        HandleType::Auto | HandleType::AutoClamped | HandleType::Vector
    ) {
        return;
    }
    let new = [target.frame, key.value + dy];
    let mut other_pos = [other.frame, other.value];
    if other.kind == HandleType::Aligned {
        let p = [key.frame, key.value];
        let hlen = ((p[0] - other_pos[0]).powi(2) + (p[1] - other_pos[1]).powi(2)).sqrt();
        let h2len = ((p[0] - new[0]).powi(2) + (p[1] - new[1]).powi(2)).sqrt();
        if h2len > 0.0 {
            let t = [p[0] - new[0], p[1] - new[1]];
            other_pos = [p[0] + t[0] * hlen / h2len, p[1] + t[1] * hlen / h2len];
        }
    } else if endpoint
        && matches!(
            other.kind,
            HandleType::Auto | HandleType::AutoClamped | HandleType::Vector
        )
    {
        other_pos = [2.0 * key.frame - new[0], 2.0 * key.value - new[1]];
    }
    let (target, other) = if right {
        (&mut key.right, &mut key.left)
    } else {
        (&mut key.left, &mut key.right)
    };
    target.frame = new[0];
    target.value = new[1];
    other.frame = other_pos[0];
    other.value = other_pos[1];
}

// ---------------------------------------------------------------- evaluation

impl FCurve {
    /// The curve's value at `frame` (Blender's `fcurve_eval_keyframes`).
    /// An empty curve evaluates to 0.
    pub fn evaluate(&self, frame: f32) -> f32 {
        let keys = &self.keys;
        let Some(first) = keys.first() else {
            return 0.0;
        };
        let last = keys.last().unwrap();
        if first.frame >= frame {
            return self.extrapolate(frame, 0, 1);
        }
        if last.frame <= frame {
            return self.extrapolate(frame, keys.len() - 1, -1);
        }
        // The first key after `frame`; the segment starts at the one before.
        let index = keys.partition_point(|key| key.frame <= frame);
        let next = &keys[index];
        let prev = &keys[index - 1];
        if (prev.frame - frame).abs() < FRAME_EPSILON {
            return prev.value;
        }
        if (next.frame - frame).abs() < 1.0e-8 {
            return next.value;
        }
        interpolate(prev, next, frame)
    }

    fn extrapolate(&self, frame: f32, endpoint: usize, direction: isize) -> f32 {
        let end = &self.keys[endpoint];
        if end.interpolation == Interpolation::Constant
            || self.extrapolation == Extrapolation::Constant
        {
            return end.value;
        }
        if end.interpolation == Interpolation::Linear {
            if self.keys.len() == 1 {
                return end.value;
            }
            let neighbor = &self.keys[(endpoint as isize + direction) as usize];
            let dx = end.frame - frame;
            let fac = neighbor.frame - end.frame;
            if fac == 0.0 {
                return end.value;
            }
            return end.value - (neighbor.value - end.value) / fac * dx;
        }
        // The slope of the endpoint's outer handle.
        let handle = if direction > 0 { end.left } else { end.right };
        let dx = end.frame - frame;
        let fac = end.frame - handle.frame;
        if fac == 0.0 {
            return end.value;
        }
        end.value - (end.value - handle.value) / fac * dx
    }
}

fn interpolate(prev: &Keyframe, next: &Keyframe, frame: f32) -> f32 {
    let begin = prev.value;
    let change = next.value - prev.value;
    let duration = next.frame - prev.frame;
    let time = frame - prev.frame;
    if prev.interpolation == Interpolation::Constant || duration == 0.0 {
        return prev.value;
    }
    let easing = prev.easing;
    use Easing::{Auto, In, InOut, Out};
    match prev.interpolation {
        Interpolation::Constant => prev.value,
        Interpolation::Linear => change * time / duration + begin,
        Interpolation::Bezier => bezier_segment(prev, next, frame),
        Interpolation::Back => {
            let s = prev.back;
            match easing {
                In => ease::back_in(time, begin, change, duration, s),
                InOut => ease::back_in_out(time, begin, change, duration, s),
                Auto | Out => ease::back_out(time, begin, change, duration, s),
            }
        }
        Interpolation::Bounce => match easing {
            In => ease::bounce_in(time, begin, change, duration),
            InOut => ease::bounce_in_out(time, begin, change, duration),
            Auto | Out => ease::bounce_out(time, begin, change, duration),
        },
        Interpolation::Circ => match easing {
            Auto | In => ease::circ_in(time, begin, change, duration),
            Out => ease::circ_out(time, begin, change, duration),
            InOut => ease::circ_in_out(time, begin, change, duration),
        },
        Interpolation::Cubic => match easing {
            Auto | In => ease::cubic_in(time, begin, change, duration),
            Out => ease::cubic_out(time, begin, change, duration),
            InOut => ease::cubic_in_out(time, begin, change, duration),
        },
        Interpolation::Elastic => {
            let (a, p) = (prev.amplitude, prev.period);
            match easing {
                In => ease::elastic_in(time, begin, change, duration, a, p),
                InOut => ease::elastic_in_out(time, begin, change, duration, a, p),
                Auto | Out => ease::elastic_out(time, begin, change, duration, a, p),
            }
        }
        Interpolation::Expo => match easing {
            Auto | In => ease::expo_in(time, begin, change, duration),
            Out => ease::expo_out(time, begin, change, duration),
            InOut => ease::expo_in_out(time, begin, change, duration),
        },
        Interpolation::Quad => match easing {
            Auto | In => ease::quad_in(time, begin, change, duration),
            Out => ease::quad_out(time, begin, change, duration),
            InOut => ease::quad_in_out(time, begin, change, duration),
        },
        Interpolation::Quart => match easing {
            Auto | In => ease::quart_in(time, begin, change, duration),
            Out => ease::quart_out(time, begin, change, duration),
            InOut => ease::quart_in_out(time, begin, change, duration),
        },
        Interpolation::Quint => match easing {
            Auto | In => ease::quint_in(time, begin, change, duration),
            Out => ease::quint_out(time, begin, change, duration),
            InOut => ease::quint_in_out(time, begin, change, duration),
        },
        Interpolation::Sine => match easing {
            Auto | In => ease::sine_in(time, begin, change, duration),
            Out => ease::sine_out(time, begin, change, duration),
            InOut => ease::sine_in_out(time, begin, change, duration),
        },
    }
}

/// One Bezier segment: solve x(t) = frame, then evaluate y(t).
fn bezier_segment(prev: &Keyframe, next: &Keyframe, frame: f32) -> f32 {
    let v1 = [prev.frame, prev.value];
    let mut v2 = [prev.right.frame, prev.right.value];
    let mut v3 = [next.left.frame, next.left.value];
    let v4 = [next.frame, next.value];
    if (v1[1] - v4[1]).abs() < f32::EPSILON
        && (v2[1] - v3[1]).abs() < f32::EPSILON
        && (v3[1] - v4[1]).abs() < f32::EPSILON
    {
        return v1[1];
    }
    correct_segment(v1, &mut v2, &mut v3, v4);
    match find_zero(frame, v1[0], v2[0], v3[0], v4[0]) {
        Some(t) => bezier_value(v1[1], v2[1], v3[1], v4[1], t),
        None => 0.0,
    }
}

/// Blender's `BKE_fcurve_correct_bezpart`: handles may not reach past the
/// neighbouring key in time, which would make the curve loop back.
fn correct_segment(v1: [f32; 2], v2: &mut [f32; 2], v3: &mut [f32; 2], v4: [f32; 2]) {
    let h1 = [v1[0] - v2[0], v1[1] - v2[1]];
    let h2 = [v4[0] - v3[0], v4[1] - v3[1]];
    let len = v4[0] - v1[0];
    let len1 = h1[0].abs();
    let len2 = h2[0].abs();
    if len1 + len2 == 0.0 {
        return;
    }
    if len1 > len {
        let fac = len / len1;
        *v2 = [v1[0] - fac * h1[0], v1[1] - fac * h1[1]];
    }
    if len2 > len {
        let fac = len / len2;
        *v3 = [v4[0] - fac * h2[0], v4[1] - fac * h2[1]];
    }
}

/// Blender's `findzero`: the curve parameter where x(t) equals `x`.
fn find_zero(x: f32, q0: f32, q1: f32, q2: f32, q3: f32) -> Option<f32> {
    let c0 = f64::from(q0 - x);
    let c1 = f64::from(3.0 * (q1 - q0));
    let c2 = f64::from(3.0 * (q0 - 2.0 * q1 + q2));
    let c3 = f64::from(q3 - q0 + 3.0 * (q1 - q2));
    solve_cubic(c0, c1, c2, c3)
}

fn bezier_value(f1: f32, f2: f32, f3: f32, f4: f32, t: f32) -> f32 {
    let c0 = f1;
    let c1 = 3.0 * (f2 - f1);
    let c2 = 3.0 * (f1 - 2.0 * f2 + f3);
    let c3 = f4 - f1 + 3.0 * (f2 - f3);
    c0 + t * c1 + t * t * c2 + t * t * t * c3
}

/// Blender's `solve_cubic`, returning the first root it finds in [0, 1].
fn solve_cubic(c0: f64, c1: f64, c2: f64, c3: f64) -> Option<f32> {
    const SMALL: f32 = -1.0e-10;
    let accept = |root: f32| (SMALL..=1.000_001).contains(&root);
    let first = |roots: &[f32]| roots.iter().copied().find(|root| accept(*root));
    if c3 != 0.0 {
        let mut a = c2 / c3;
        let b = c1 / c3;
        let c = c0 / c3;
        a /= 3.0;
        let p = b / 3.0 - a * a;
        let q = (2.0 * a * a * a - a * b + c) / 2.0;
        let d = q * q + p * p * p;
        if d > 0.0 {
            let t = d.sqrt();
            let root = ((-q + t).cbrt() + (-q - t).cbrt() - a) as f32;
            return accept(root).then_some(root);
        }
        if d == 0.0 {
            let t = (-q).cbrt();
            return first(&[(2.0 * t - a) as f32, (-t - a) as f32]);
        }
        let phi = (-q / (-(p * p * p)).sqrt()).acos();
        let t = (-p).sqrt();
        let p = (phi / 3.0).cos();
        let q = (3.0 - 3.0 * p * p).sqrt();
        return first(&[
            (2.0 * t * p - a) as f32,
            (-t * (p + q) - a) as f32,
            (-t * (p - q) - a) as f32,
        ]);
    }
    let (a, b, c) = (c2, c1, c0);
    if a != 0.0 {
        let p = b * b - 4.0 * a * c;
        if p > 0.0 {
            let p = p.sqrt();
            return first(&[((-b - p) / (2.0 * a)) as f32, ((-b + p) / (2.0 * a)) as f32]);
        }
        if p == 0.0 {
            let root = (-b / (2.0 * a)) as f32;
            return accept(root).then_some(root);
        }
        return None;
    }
    if b != 0.0 {
        let root = (-c / b) as f32;
        return accept(root).then_some(root);
    }
    (c == 0.0).then_some(0.0)
}

/// Robert Penner's easing equations as Blender implements them
/// (`BLI_easing.c`): `time` runs from 0 to `duration`, the value from
/// `begin` to `begin + change`.
pub(super) mod ease {
    use std::f32::consts::{FRAC_PI_2, PI};

    pub fn back_in(time: f32, begin: f32, change: f32, duration: f32, overshoot: f32) -> f32 {
        let t = time / duration;
        change * t * t * ((overshoot + 1.0) * t - overshoot) + begin
    }
    pub fn back_out(time: f32, begin: f32, change: f32, duration: f32, overshoot: f32) -> f32 {
        let t = time / duration - 1.0;
        change * (t * t * ((overshoot + 1.0) * t + overshoot) + 1.0) + begin
    }
    pub fn back_in_out(time: f32, begin: f32, change: f32, duration: f32, overshoot: f32) -> f32 {
        let s = overshoot * 1.525;
        let mut t = time / (duration / 2.0);
        if t < 1.0 {
            return change / 2.0 * (t * t * ((s + 1.0) * t - s)) + begin;
        }
        t -= 2.0;
        change / 2.0 * (t * t * ((s + 1.0) * t + s) + 2.0) + begin
    }

    pub fn bounce_out(time: f32, begin: f32, change: f32, duration: f32) -> f32 {
        let mut t = time / duration;
        if t < 1.0 / 2.75 {
            return change * (7.5625 * t * t) + begin;
        }
        if t < 2.0 / 2.75 {
            t -= 1.5 / 2.75;
            return change * ((7.5625 * t) * t + 0.75) + begin;
        }
        if t < 2.5 / 2.75 {
            t -= 2.25 / 2.75;
            return change * ((7.5625 * t) * t + 0.9375) + begin;
        }
        t -= 2.625 / 2.75;
        change * ((7.5625 * t) * t + 0.984_375) + begin
    }
    pub fn bounce_in(time: f32, begin: f32, change: f32, duration: f32) -> f32 {
        change - bounce_out(duration - time, 0.0, change, duration) + begin
    }
    pub fn bounce_in_out(time: f32, begin: f32, change: f32, duration: f32) -> f32 {
        if time < duration / 2.0 {
            return bounce_in(time * 2.0, 0.0, change, duration) * 0.5 + begin;
        }
        bounce_out(time * 2.0 - duration, 0.0, change, duration) * 0.5 + change * 0.5 + begin
    }

    pub fn circ_in(time: f32, begin: f32, change: f32, duration: f32) -> f32 {
        let t = time / duration;
        -change * ((1.0 - t * t).sqrt() - 1.0) + begin
    }
    pub fn circ_out(time: f32, begin: f32, change: f32, duration: f32) -> f32 {
        let t = time / duration - 1.0;
        change * (1.0 - t * t).sqrt() + begin
    }
    pub fn circ_in_out(time: f32, begin: f32, change: f32, duration: f32) -> f32 {
        let mut t = time / (duration / 2.0);
        if t < 1.0 {
            return -change / 2.0 * ((1.0 - t * t).sqrt() - 1.0) + begin;
        }
        t -= 2.0;
        change / 2.0 * ((1.0 - t * t).sqrt() + 1.0) + begin
    }

    pub fn cubic_in(time: f32, begin: f32, change: f32, duration: f32) -> f32 {
        let t = time / duration;
        change * t * t * t + begin
    }
    pub fn cubic_out(time: f32, begin: f32, change: f32, duration: f32) -> f32 {
        let t = time / duration - 1.0;
        change * (t * t * t + 1.0) + begin
    }
    pub fn cubic_in_out(time: f32, begin: f32, change: f32, duration: f32) -> f32 {
        let mut t = time / (duration / 2.0);
        if t < 1.0 {
            return change / 2.0 * t * t * t + begin;
        }
        t -= 2.0;
        change / 2.0 * (t * t * t + 2.0) + begin
    }

    /// Softens the jump when the amplitude is smaller than the change.
    fn elastic_blend(time: f32, change: f32, duration: f32, amplitude: f32, s: f32, f: f32) -> f32 {
        let mut f = f;
        if change != 0.0 {
            let t = s.abs();
            if amplitude != 0.0 {
                f *= amplitude / change.abs();
            } else {
                f = 0.0;
            }
            if (time * duration).abs() < t {
                let l = (time * duration).abs() / t;
                f = (f * l) + (1.0 - l);
            }
        }
        f
    }

    pub fn elastic_in(
        time: f32,
        begin: f32,
        change: f32,
        duration: f32,
        amplitude: f32,
        period: f32,
    ) -> f32 {
        let (mut amplitude, mut period, mut f) = (amplitude, period, 1.0);
        if time == 0.0 {
            return begin;
        }
        let mut t = time / duration;
        if t == 1.0 {
            return begin + change;
        }
        t -= 1.0;
        if period == 0.0 {
            period = duration * 0.3;
        }
        let s;
        if amplitude == 0.0 || amplitude < change.abs() {
            s = period / 4.0;
            f = elastic_blend(t, change, duration, amplitude, s, f);
            amplitude = change;
        } else {
            s = period / (2.0 * PI) * (change / amplitude).asin();
        }
        -f * (amplitude * 2.0_f32.powf(10.0 * t) * ((t * duration - s) * (2.0 * PI) / period).sin())
            + begin
    }
    pub fn elastic_out(
        time: f32,
        begin: f32,
        change: f32,
        duration: f32,
        amplitude: f32,
        period: f32,
    ) -> f32 {
        let (mut amplitude, mut period, mut f) = (amplitude, period, 1.0);
        if time == 0.0 {
            return begin;
        }
        let mut t = time / duration;
        if t == 1.0 {
            return begin + change;
        }
        t = -t;
        if period == 0.0 {
            period = duration * 0.3;
        }
        let s;
        if amplitude == 0.0 || amplitude < change.abs() {
            s = period / 4.0;
            f = elastic_blend(t, change, duration, amplitude, s, f);
            amplitude = change;
        } else {
            s = period / (2.0 * PI) * (change / amplitude).asin();
        }
        f * (amplitude * 2.0_f32.powf(10.0 * t) * ((t * duration - s) * (2.0 * PI) / period).sin())
            + change
            + begin
    }
    pub fn elastic_in_out(
        time: f32,
        begin: f32,
        change: f32,
        duration: f32,
        amplitude: f32,
        period: f32,
    ) -> f32 {
        let (mut amplitude, mut period, mut f) = (amplitude, period, 1.0);
        if time == 0.0 {
            return begin;
        }
        let mut t = time / (duration / 2.0);
        if t == 2.0 {
            return begin + change;
        }
        t -= 1.0;
        if period == 0.0 {
            period = duration * (0.3 * 1.5);
        }
        let s;
        if amplitude == 0.0 || amplitude < change.abs() {
            s = period / 4.0;
            f = elastic_blend(t, change, duration, amplitude, s, f);
            amplitude = change;
        } else {
            s = period / (2.0 * PI) * (change / amplitude).asin();
        }
        let wave = |t: f32| {
            amplitude * 2.0_f32.powf(10.0 * t) * ((t * duration - s) * (2.0 * PI) / period).sin()
        };
        if t < 0.0 {
            f *= -0.5;
            return f * wave(t) + begin;
        }
        t = -t;
        f *= 0.5;
        f * wave(t) + change + begin
    }

    const POW_MIN: f32 = 0.000_976_562_5;
    const POW_SCALE: f32 = 1.0 / (1.0 - POW_MIN);

    pub fn expo_in(time: f32, begin: f32, change: f32, duration: f32) -> f32 {
        if time == 0.0 {
            return begin;
        }
        change * (2.0_f32.powf(10.0 * (time / duration - 1.0)) - POW_MIN) * POW_SCALE + begin
    }
    pub fn expo_out(time: f32, begin: f32, change: f32, duration: f32) -> f32 {
        if time == 0.0 {
            return begin;
        }
        change * (1.0 - (2.0_f32.powf(-10.0 * time / duration) - POW_MIN) * POW_SCALE) + begin
    }
    pub fn expo_in_out(time: f32, begin: f32, change: f32, duration: f32) -> f32 {
        let duration = duration * 0.5;
        let change = change * 0.5;
        if time < duration {
            return expo_in(time, begin, change, duration);
        }
        expo_out(time - duration, begin + change, change, duration)
    }

    pub fn quad_in(time: f32, begin: f32, change: f32, duration: f32) -> f32 {
        let t = time / duration;
        change * t * t + begin
    }
    pub fn quad_out(time: f32, begin: f32, change: f32, duration: f32) -> f32 {
        let t = time / duration;
        -change * t * (t - 2.0) + begin
    }
    pub fn quad_in_out(time: f32, begin: f32, change: f32, duration: f32) -> f32 {
        let mut t = time / (duration / 2.0);
        if t < 1.0 {
            return change / 2.0 * t * t + begin;
        }
        t -= 1.0;
        -change / 2.0 * (t * (t - 2.0) - 1.0) + begin
    }

    pub fn quart_in(time: f32, begin: f32, change: f32, duration: f32) -> f32 {
        let t = time / duration;
        change * t * t * t * t + begin
    }
    pub fn quart_out(time: f32, begin: f32, change: f32, duration: f32) -> f32 {
        let t = time / duration - 1.0;
        -change * (t * t * t * t - 1.0) + begin
    }
    pub fn quart_in_out(time: f32, begin: f32, change: f32, duration: f32) -> f32 {
        let mut t = time / (duration / 2.0);
        if t < 1.0 {
            return change / 2.0 * t * t * t * t + begin;
        }
        t -= 2.0;
        -change / 2.0 * (t * t * t * t - 2.0) + begin
    }

    pub fn quint_in(time: f32, begin: f32, change: f32, duration: f32) -> f32 {
        let t = time / duration;
        change * t * t * t * t * t + begin
    }
    pub fn quint_out(time: f32, begin: f32, change: f32, duration: f32) -> f32 {
        let t = time / duration - 1.0;
        change * (t * t * t * t * t + 1.0) + begin
    }
    pub fn quint_in_out(time: f32, begin: f32, change: f32, duration: f32) -> f32 {
        let mut t = time / (duration / 2.0);
        if t < 1.0 {
            return change / 2.0 * t * t * t * t * t + begin;
        }
        t -= 2.0;
        change / 2.0 * (t * t * t * t * t + 2.0) + begin
    }

    pub fn sine_in(time: f32, begin: f32, change: f32, duration: f32) -> f32 {
        -change * (time / duration * FRAC_PI_2).cos() + change + begin
    }
    pub fn sine_out(time: f32, begin: f32, change: f32, duration: f32) -> f32 {
        change * (time / duration * FRAC_PI_2).sin() + begin
    }
    pub fn sine_in_out(time: f32, begin: f32, change: f32, duration: f32) -> f32 {
        -change / 2.0 * ((PI * time / duration).cos() - 1.0) + begin
    }
}
