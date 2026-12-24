//! glTF TRS animation channels to Supersolid F-curves and back.
//!
//! Supersolid animates XYZ Euler angles; glTF animates quaternions. Rotation
//! keys therefore become Euler keys chosen continuous with their neighbours,
//! and a LINEAR (slerp) segment is subdivided wherever interpolating the
//! Euler angles would leave the slerp path by more than a hundredth of a
//! degree. Translation and scale map one-to-one: LINEAR to linear keys, STEP
//! to constant keys and CUBICSPLINE to Bezier keys with free handles a third
//! of the way along each segment, which is exactly the cubic Hermite curve.
//!
//! On export, keys that glTF can carry exactly are written as they are; any
//! other curve (automatic Bezier handles, easing presets, rotations whose
//! Euler interpolation is not a slerp) is sampled at every frame, as
//! Blender's exporter does.
use crate::animation::{FCurve, HandleType, Interpolation, Keyframe, MAX_KEYS_PER_CURVE};
use anyhow::{Result, ensure};
use glam::{EulerRot, Quat, Vec3};
use std::f32::consts::{PI, TAU};

/// Largest angle between the Euler-interpolated and the slerped rotation
/// accepted without subdividing, in radians (0.01 degrees).
const SLERP_TOLERANCE: f32 = 1.75e-4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Interp {
    Linear,
    Step,
    CubicSpline,
}

impl Interp {
    pub fn parse(name: Option<&str>) -> Option<Self> {
        Some(match name.unwrap_or("LINEAR") {
            "LINEAR" => Self::Linear,
            "STEP" => Self::Step,
            "CUBICSPLINE" => Self::CubicSpline,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Linear => "LINEAR",
            Self::Step => "STEP",
            Self::CubicSpline => "CUBICSPLINE",
        }
    }
}

pub(super) fn euler(q: Quat) -> Vec3 {
    let (x, y, z) = q.to_euler(EulerRot::XYZ);
    Vec3::new(x, y, z)
}

pub(super) fn quat(e: Vec3) -> Quat {
    Quat::from_euler(EulerRot::XYZ, e.x, e.y, e.z)
}

/// The angle between two rotations, accurate near zero. `angle_between`
/// takes the arccosine of a dot product, whose f32 rounding alone reads
/// as several tenths of a milliradian.
fn angle(a: Quat, b: Quat) -> f32 {
    let d = b * a.inverse();
    2.0 * d.xyz().length().atan2(d.w.abs())
}

fn wrap_near(value: f32, target: f32) -> f32 {
    value + TAU * ((target - value) / TAU).round()
}

/// The Euler angles of `q` closest to `previous`: either of the two XYZ
/// solutions, each shifted by whole turns.
pub(super) fn compatible_euler(q: Quat, previous: Vec3) -> Vec3 {
    let a = euler(q);
    let b = Vec3::new(a.x + PI, PI - a.y, a.z + PI);
    let fit = |e: Vec3| {
        Vec3::new(
            wrap_near(e.x, previous.x),
            wrap_near(e.y, previous.y),
            wrap_near(e.z, previous.z),
        )
    };
    let (a, b) = (fit(a), fit(b));
    if (a - previous).abs().element_sum() <= (b - previous).abs().element_sum() {
        a
    } else {
        b
    }
}

/// A sampler's keys: times in seconds and `width` values per key (three
/// per key, in-tangent, value, out-tangent, for CUBICSPLINE).
pub(super) struct Track {
    pub times: Vec<f32>,
    pub values: Vec<f64>,
    pub width: usize,
    pub interpolation: Interp,
}

impl Track {
    fn value(&self, key: usize) -> &[f64] {
        let stride = if self.interpolation == Interp::CubicSpline {
            3
        } else {
            1
        };
        let start = (key * stride + usize::from(stride == 3)) * self.width;
        &self.values[start..start + self.width]
    }

    fn tangent(&self, key: usize, out: bool) -> &[f64] {
        let start = (key * 3 + if out { 2 } else { 0 }) * self.width;
        &self.values[start..start + self.width]
    }

    fn quat(&self, key: usize) -> Quat {
        let v = self.value(key);
        Quat::from_xyzw(v[0] as f32, v[1] as f32, v[2] as f32, v[3] as f32).normalize()
    }

    /// The cubic Hermite spline of a CUBICSPLINE rotation at `time`.
    fn spline_quat(&self, time: f32) -> Quat {
        let last = self.times.len() - 1;
        let index = self
            .times
            .partition_point(|t| *t <= time)
            .clamp(1, last.max(1));
        if last == 0 || time <= self.times[0] {
            return self.quat(0);
        }
        if time >= self.times[last] {
            return self.quat(last);
        }
        let (k0, k1) = (index - 1, index);
        let dt = self.times[k1] - self.times[k0];
        let s = (time - self.times[k0]) / dt;
        let (s2, s3) = (s * s, s * s * s);
        let p0 = self.value(k0);
        let m0 = self.tangent(k0, true);
        let p1 = self.value(k1);
        let m1 = self.tangent(k1, false);
        let c: [f32; 4] = std::array::from_fn(|i| {
            (2.0 * s3 - 3.0 * s2 + 1.0) * p0[i] as f32
                + (s3 - 2.0 * s2 + s) * dt * m0[i] as f32
                + (-2.0 * s3 + 3.0 * s2) * p1[i] as f32
                + (s3 - s2) * dt * m1[i] as f32
        });
        Quat::from_array(c).normalize()
    }
}

fn key(frame: f32, value: f32, interpolation: Interpolation) -> Keyframe {
    let mut key = Keyframe::new(frame, value);
    key.interpolation = interpolation;
    if interpolation != Interpolation::Bezier {
        key.set_handles(HandleType::Vector);
    }
    key
}

/// Translation or scale keys, one list per axis. `axes[c]` is the glTF
/// component that drives Supersolid axis `c` (scale of a light swaps Y and
/// Z, see `import`).
pub(super) fn vec3_keys(
    track: &Track,
    fps: f32,
    origin: f32,
    axes: [usize; 3],
) -> [Vec<Keyframe>; 3] {
    let frames: Vec<f32> = track.times.iter().map(|t| origin + t * fps).collect();
    std::array::from_fn(|axis| {
        let c = axes[axis];
        let mut keys: Vec<Keyframe> = Vec::with_capacity(frames.len());
        for (k, &frame) in frames.iter().enumerate() {
            let value = track.value(k)[c] as f32;
            let mut out = match track.interpolation {
                Interp::Linear => key(frame, value, Interpolation::Linear),
                Interp::Step => key(frame, value, Interpolation::Constant),
                Interp::CubicSpline => key(frame, value, Interpolation::Bezier),
            };
            if track.interpolation == Interp::CubicSpline {
                out.set_handles(HandleType::Free);
                let at_third = |other: usize| (frames[other] - frame) / 3.0;
                let seconds = |other: usize| (track.times[other] - track.times[k]) / 3.0;
                if k > 0 {
                    let a = track.tangent(k, false)[c] as f32;
                    out.left.frame = frame + at_third(k - 1);
                    out.left.value = value + a * seconds(k - 1);
                } else {
                    out.left.frame = frame - 1.0;
                    out.left.value = value;
                }
                if k + 1 < frames.len() {
                    let b = track.tangent(k, true)[c] as f32;
                    out.right.frame = frame + at_third(k + 1);
                    out.right.value = value + b * seconds(k + 1);
                } else {
                    out.right.frame = frame + 1.0;
                    out.right.value = value;
                }
            }
            keys.push(out);
        }
        keys
    })
}

/// Rotation keys (XYZ Euler, one list per axis) for a quaternion track,
/// with `correction` applied on the right of every key. Fails when the
/// Euler curves need more keys than a curve holds.
pub(super) fn rotation_keys(
    track: &Track,
    fps: f32,
    origin: f32,
    correction: Quat,
    baked: &mut bool,
) -> Result<[Vec<Keyframe>; 3]> {
    let count = track.times.len();
    let mut samples: Vec<(f32, Quat, Interpolation)> = Vec::new();
    match track.interpolation {
        Interp::Step => {
            for (k, &time) in track.times.iter().enumerate() {
                samples.push((time, track.quat(k), Interpolation::Constant));
            }
        }
        Interp::Linear => {
            for (k, &time) in track.times.iter().enumerate() {
                let q = track.quat(k);
                samples.push((time, q, Interpolation::Linear));
                if k + 1 < count {
                    subdivide(
                        (time, q),
                        (track.times[k + 1], track.quat(k + 1)),
                        correction,
                        0,
                        &mut samples,
                    );
                }
            }
        }
        Interp::CubicSpline => {
            // Sample the spline at every frame between keys.
            *baked = true;
            for (k, &t0) in track.times.iter().enumerate() {
                samples.push((t0, track.quat(k), Interpolation::Linear));
                if k + 1 < count {
                    let t1 = track.times[k + 1];
                    let mut frame = (t0 * fps).floor() + 1.0;
                    while frame / fps < t1 - 1.0e-6 && samples.len() <= MAX_KEYS_PER_CURVE {
                        let t = frame / fps;
                        if t > t0 + 1.0e-6 {
                            samples.push((t, track.spline_quat(t), Interpolation::Linear));
                        }
                        frame += 1.0;
                    }
                }
            }
        }
    }
    ensure!(
        samples.len() <= MAX_KEYS_PER_CURVE,
        "its rotation needs more than {MAX_KEYS_PER_CURVE} keys"
    );
    let mut previous = Vec3::ZERO;
    let mut keys: [Vec<Keyframe>; 3] = Default::default();
    for (index, (time, q, interpolation)) in samples.into_iter().enumerate() {
        let q = (q * correction).normalize();
        let e = if index == 0 {
            euler(q)
        } else {
            compatible_euler(q, previous)
        };
        previous = e;
        let frame = origin + time * fps;
        for (axis, keys) in keys.iter_mut().enumerate() {
            keys.push(key(frame, e[axis], interpolation));
        }
    }
    Ok(keys)
}

/// Insert slerp samples between two keys until interpolating their Euler
/// angles stays on the slerp path. Stops once there are more samples than a
/// curve holds: one segment can ask for 255, and the track is refused then.
fn subdivide(
    (t0, q0): (f32, Quat),
    (t1, q1): (f32, Quat),
    correction: Quat,
    depth: u32,
    samples: &mut Vec<(f32, Quat, Interpolation)>,
) {
    if samples.len() > MAX_KEYS_PER_CURVE {
        return;
    }
    let e0 = euler((q0 * correction).normalize());
    let e1 = compatible_euler((q1 * correction).normalize(), e0);
    let deviation = [0.25_f32, 0.5, 0.75]
        .into_iter()
        .map(|s| {
            let slerp = (q0.slerp(q1, s) * correction).normalize();
            angle(quat(e0.lerp(e1, s)), slerp)
        })
        .fold(0.0_f32, f32::max);
    if deviation <= SLERP_TOLERANCE || depth >= 8 || t1 - t0 < 1.0e-5 {
        return;
    }
    let tm = 0.5 * (t0 + t1);
    let qm = q0.slerp(q1, 0.5);
    subdivide((t0, q0), (tm, qm), correction, depth + 1, samples);
    samples.push((tm, qm, Interpolation::Linear));
    subdivide((tm, qm), (t1, q1), correction, depth + 1, samples);
}

// ---------------------------------------------------------------- export

/// One exported glTF channel: times in seconds and flattened values.
pub(super) struct ChannelOut {
    pub path: &'static str,
    pub interpolation: Interp,
    pub times: Vec<f32>,
    pub values: Vec<f32>,
}

/// The animated transform curves of one object (muted and empty curves
/// count as absent) and its rest values.
#[derive(Clone, Copy)]
pub(super) struct TransformCurves<'a> {
    pub translation: [Option<&'a FCurve>; 3],
    pub rotation: [Option<&'a FCurve>; 3],
    pub scale: [Option<&'a FCurve>; 3],
    pub rest: crate::Transform,
}

impl<'a> TransformCurves<'a> {
    pub fn of(scene: &'a crate::Scene, object: &crate::Object) -> Self {
        let curve = |path: String| {
            scene
                .animation
                .curve(object.id, &path)
                .filter(|curve| !curve.muted && !curve.keys.is_empty())
        };
        let group = |name: &str| {
            std::array::from_fn(|i| curve(format!("transform.{name}.{}", ["x", "y", "z"][i])))
        };
        Self {
            translation: group("translation"),
            rotation: group("rotation"),
            scale: group("scale"),
            rest: object.transform,
        }
    }

    pub fn is_animated(&self) -> bool {
        self.curves().next().is_some()
    }

    pub fn curves(&self) -> impl Iterator<Item = &'a FCurve> + '_ {
        self.translation
            .iter()
            .chain(&self.rotation)
            .chain(&self.scale)
            .flatten()
            .copied()
    }

    pub fn at(&self, frame: f32) -> crate::Transform {
        let eval = |curves: &[Option<&FCurve>; 3], rest: Vec3| {
            Vec3::new(
                curves[0].map_or(rest.x, |c| c.evaluate(frame)),
                curves[1].map_or(rest.y, |c| c.evaluate(frame)),
                curves[2].map_or(rest.z, |c| c.evaluate(frame)),
            )
        };
        crate::Transform {
            translation: eval(&self.translation, self.rest.translation),
            rotation: eval(&self.rotation, self.rest.rotation),
            scale: eval(&self.scale, self.rest.scale),
        }
    }
}

/// Key frames shared by every present curve of a group, if they all key
/// the same frames.
fn shared_frames(curves: &[Option<&FCurve>; 3]) -> Option<Vec<f32>> {
    let mut present = curves.iter().flatten();
    let first = present.next()?;
    let frames: Vec<f32> = first.keys.iter().map(|k| k.frame).collect();
    present
        .all(|curve| {
            curve.keys.len() == frames.len()
                && curve
                    .keys
                    .iter()
                    .zip(&frames)
                    .all(|(k, f)| (k.frame - f).abs() < 1.0e-4)
        })
        .then_some(frames)
}

/// The interpolation every segment of every present curve uses, if one.
fn shared_interpolation(curves: &[Option<&FCurve>; 3]) -> Option<Interpolation> {
    let mut kinds = curves
        .iter()
        .flatten()
        .flat_map(|curve| curve.keys[..curve.keys.len().saturating_sub(1)].iter())
        .map(|key| key.interpolation);
    let first = kinds.next().unwrap_or(Interpolation::Linear);
    kinds.all(|kind| kind == first).then_some(first)
}

/// Whether Bezier handles sit a third of the way along each segment,
/// which makes the curve a cubic Hermite spline glTF can carry exactly.
fn hermite_handles(curve: &FCurve) -> bool {
    curve.keys.windows(2).all(|pair| {
        let span = pair[1].frame - pair[0].frame;
        let tolerance = 1.0e-3 * span.max(1.0);
        (pair[0].right.frame - (pair[0].frame + span / 3.0)).abs() < tolerance
            && (pair[1].left.frame - (pair[1].frame - span / 3.0)).abs() < tolerance
    })
}

/// Export translation or scale. `axes[c]` is the Supersolid axis written to
/// glTF component `c`. Returns the channel and whether it was sampled.
pub(super) fn vec3_channel(
    path: &'static str,
    curves: &[Option<&FCurve>; 3],
    rest: Vec3,
    axes: [usize; 3],
    fps: f32,
    origin: f32,
) -> Option<(ChannelOut, bool)> {
    curves.iter().flatten().next()?;
    let value = |axis: usize, frame: f32| curves[axis].map_or(rest[axis], |c| c.evaluate(frame));
    let time = |frame: f32| (frame - origin) / fps;
    if let (Some(frames), Some(kind)) = (shared_frames(curves), shared_interpolation(curves)) {
        let exact = match kind {
            Interpolation::Linear => Some(Interp::Linear),
            Interpolation::Constant => Some(Interp::Step),
            Interpolation::Bezier if curves.iter().flatten().all(|c| hermite_handles(c)) => {
                Some(Interp::CubicSpline)
            }
            _ => None,
        };
        if let Some(interpolation) = exact {
            let mut values = Vec::new();
            for (k, _) in frames.iter().enumerate() {
                let component = |axis: usize, part: usize| -> f32 {
                    let Some(curve) = curves[axis] else {
                        return if part == 1 { rest[axis] } else { 0.0 };
                    };
                    let key = &curve.keys[k];
                    match part {
                        1 => key.value,
                        // Tangents per second from the handles.
                        0 if k > 0 => {
                            let span = key.frame - key.left.frame;
                            if span > 0.0 {
                                (key.value - key.left.value) / span * fps
                            } else {
                                0.0
                            }
                        }
                        2 if k + 1 < frames.len() => {
                            let span = key.right.frame - key.frame;
                            if span > 0.0 {
                                (key.right.value - key.value) / span * fps
                            } else {
                                0.0
                            }
                        }
                        _ => 0.0,
                    }
                };
                let parts: &[usize] = if interpolation == Interp::CubicSpline {
                    &[0, 1, 2]
                } else {
                    &[1]
                };
                for &part in parts {
                    for &axis in &axes {
                        values.push(component(axis, part));
                    }
                }
            }
            return Some((
                ChannelOut {
                    path,
                    interpolation,
                    times: frames.iter().map(|f| time(*f)).collect(),
                    values,
                },
                false,
            ));
        }
    }
    let frames = sample_frames(curves.iter().flatten().copied());
    let mut values = Vec::with_capacity(frames.len() * 3);
    for &frame in &frames {
        for &axis in &axes {
            values.push(value(axis, frame));
        }
    }
    Some((
        ChannelOut {
            path,
            interpolation: Interp::Linear,
            times: frames.iter().map(|f| time(*f)).collect(),
            values,
        },
        true,
    ))
}

/// Export rotation as quaternions, with `correction` applied on the right.
pub(super) fn rotation_channel(
    curves: &[Option<&FCurve>; 3],
    rest: Vec3,
    correction: Quat,
    fps: f32,
    origin: f32,
) -> Option<(ChannelOut, bool)> {
    curves.iter().flatten().next()?;
    let euler_at = |frame: f32| {
        Vec3::new(
            curves[0].map_or(rest.x, |c| c.evaluate(frame)),
            curves[1].map_or(rest.y, |c| c.evaluate(frame)),
            curves[2].map_or(rest.z, |c| c.evaluate(frame)),
        )
    };
    let time = |frame: f32| (frame - origin) / fps;
    let exact = match (shared_frames(curves), shared_interpolation(curves)) {
        (Some(frames), Some(Interpolation::Constant)) => Some((frames, Interp::Step)),
        (Some(frames), Some(Interpolation::Linear)) => {
            // Linear Euler keys are a slerp only along a fixed axis.
            let slerps = frames.windows(2).all(|pair| {
                let (e0, e1) = (euler_at(pair[0]), euler_at(pair[1]));
                let (q0, q1) = (quat(e0), quat(e1));
                [0.25_f32, 0.5, 0.75]
                    .into_iter()
                    .all(|s| angle(quat(e0.lerp(e1, s)), q0.slerp(q1, s)) <= SLERP_TOLERANCE)
            });
            slerps.then_some((frames, Interp::Linear))
        }
        _ => None,
    };
    let (frames, interpolation, sampled) = match exact {
        Some((frames, interpolation)) => (frames, interpolation, false),
        None => (
            sample_frames(curves.iter().flatten().copied()),
            Interp::Linear,
            true,
        ),
    };
    let mut values = Vec::with_capacity(frames.len() * 4);
    let mut previous = Quat::IDENTITY;
    for &frame in &frames {
        let mut q = (quat(euler_at(frame)) * correction).normalize();
        // Keep neighbours in the same hemisphere so every slerp is short.
        if q.dot(previous) < 0.0 {
            q = -q;
        }
        previous = q;
        values.extend_from_slice(&q.to_array());
    }
    Some((
        ChannelOut {
            path: "rotation",
            interpolation,
            times: frames.iter().map(|f| time(*f)).collect(),
            values,
        },
        sampled,
    ))
}

/// Every whole frame between the first and last key of `curves`, plus the
/// keys themselves.
pub(super) fn sample_frames<'a>(curves: impl Iterator<Item = &'a FCurve>) -> Vec<f32> {
    let mut keys: Vec<f32> = curves
        .flat_map(|c| c.keys.iter().map(|k| k.frame))
        .collect();
    keys.sort_by(f32::total_cmp);
    let (Some(&first), Some(&last)) = (keys.first(), keys.last()) else {
        return Vec::new();
    };
    let mut frames = keys;
    let mut frame = first.ceil();
    while frame <= last {
        frames.push(frame);
        frame += 1.0;
    }
    frames.sort_by(f32::total_cmp);
    frames.dedup_by(|a, b| (*a - *b).abs() < 1.0e-3);
    frames
}
