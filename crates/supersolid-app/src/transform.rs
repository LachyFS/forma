//! Pure input math for modal modelling tools, independent of window dispatch.
use glam::{EulerRot, Mat3, Mat4, Quat, Vec2, Vec3};
use std::f32::consts::{PI, TAU};
use supersolid_core::Transform;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Orientation {
    #[default]
    Global,
    Local,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Constraint {
    pub axis: Option<usize>,
    pub plane: bool,
    pub orientation: Orientation,
}

impl Constraint {
    pub fn cycle(&mut self, axis: usize, plane: bool) {
        if self.axis != Some(axis) || self.plane != plane {
            *self = Self {
                axis: Some(axis),
                plane,
                orientation: Orientation::Global,
            };
        } else if self.orientation == Orientation::Global {
            self.orientation = Orientation::Local;
        } else {
            *self = Self::default();
        }
    }

    pub fn label(self) -> String {
        self.axis
            .map(|axis| {
                format!(
                    "{:?} {}{}",
                    self.orientation,
                    if self.plane { "plane excluding " } else { "" },
                    ["X", "Y", "Z"][axis]
                )
            })
            .unwrap_or_else(|| "Free".into())
    }
}

/// Integrating precision motion prevents the selection jumping when Shift is
/// pressed or released halfway through a drag.
#[derive(Clone, Copy, Debug)]
pub struct PointerMotion {
    pub start: Vec2,
    pub previous: Vec2,
    pub effective: Vec2,
    pub angle: f32,
    /// `start` is only where the pointer was last seen; the next move says
    /// where it really is and becomes the start.
    unplaced: bool,
}

impl PointerMotion {
    pub fn new(start: Vec2) -> Self {
        Self {
            start,
            previous: start,
            effective: start,
            angle: 0.,
            unplaced: false,
        }
    }
    /// Motion begun while the pointer was away from the viewport, for example
    /// over a panel: the way back does not count.
    pub fn unplaced(last_seen: Vec2) -> Self {
        Self {
            unplaced: true,
            ..Self::new(last_seen)
        }
    }
    pub fn update(&mut self, pointer: Vec2, pivot: Vec2, precise: bool) {
        if self.unplaced && pointer != self.previous {
            *self = Self::new(pointer);
            return;
        }
        let previous = self.effective - pivot;
        self.effective += (pointer - self.previous) * if precise { 0.1 } else { 1. };
        self.previous = pointer;
        let next = self.effective - pivot;
        if previous.length() > 4. && next.length() > 4. {
            self.angle += -previous.perp_dot(next).atan2(previous.dot(next));
        }
    }
    pub fn scale(self, pivot: Vec2) -> f32 {
        let initial = self.start - pivot;
        if initial.length() < 8. {
            ((self.effective.x - self.start.x - self.effective.y + self.start.y) * 0.007).exp()
        } else {
            let current = self.effective - pivot;
            current.length() / initial.length() * if current.dot(initial) < 0. { -1. } else { 1. }
        }
    }
}

/// `transform` after `operation` (world space) on an object whose parent has
/// the world matrix `parent`. Only the fields the operation changes are
/// rewritten: a move keeps the rotation and scale as they were typed, a turn
/// keeps the scale, and scaling along an axis the object is not aligned with
/// keeps the rotation, because the shear that would really cause cannot be
/// stored.
pub fn moved_transform(transform: Transform, parent: Mat4, operation: Mat4) -> Transform {
    let origin = parent.transform_point3(transform.translation);
    let travel = operation.transform_point3(origin) - origin;
    Transform {
        translation: transform.translation + parent.inverse().transform_vector3(travel),
        ..transform
    }
}

/// [`moved_transform`] for turning by `angle` about `axis` (world space)
/// through a pivot. Turns past half way round keep their direction.
pub fn turned_transform(
    transform: Transform,
    parent: Mat4,
    operation: Mat4,
    axis: Vec3,
    angle: f32,
) -> Transform {
    let axes = parent_axes(parent);
    let start = rotation_quat(transform.rotation);
    let at = |angle: f32| {
        let turn = Mat3::from_quat(Quat::from_axis_angle(axis, angle));
        Quat::from_mat3(&(axes.transpose() * turn * axes)).normalize() * start
    };
    Transform {
        rotation: turned_euler(transform.rotation, angle, at),
        ..moved_transform(transform, parent, operation)
    }
}

/// [`moved_transform`] for scaling by `factors` along the columns of `basis`
/// (orthonormal, world space).
pub fn scaled_transform(
    transform: Transform,
    parent: Mat4,
    operation: Mat4,
    basis: Mat3,
    factors: Vec3,
) -> Transform {
    if factors == Vec3::splat(factors.x) {
        // The same in every direction, so no parent can turn or shear it.
        return Transform {
            scale: transform.scale * factors.x,
            ..moved_transform(transform, parent, operation)
        };
    }
    let along = |diagonal: Vec3| basis * Mat3::from_diagonal(diagonal) * basis.transpose();
    let axes = parent_axes(parent);
    let linear = Mat3::from_mat4(parent);
    let rotation = Mat3::from_quat(rotation_quat(transform.rotation));
    // Mirroring is exact: it flips the signs of local axes and turns the
    // object to its mirrored pose. Of the sign choices that amount to the
    // same pose, take the one that turns it least.
    let mirror = if factors.min_element() < 0. {
        axes.transpose() * along(factors.signum()) * axes
    } else {
        Mat3::IDENTITY
    };
    let mirrored = mirror * rotation;
    let facing = Vec3::from_array(std::array::from_fn(|i| {
        mirrored.col(i).dot(rotation.col(i))
    }));
    let mut signs = Vec3::from_array(std::array::from_fn(
        |i| if facing[i] < 0. { -1. } else { 1. },
    ));
    if (signs.element_product() < 0.) != (mirror.determinant() < 0.) {
        let weakest = facing.abs().min_position();
        signs[weakest] = -signs[weakest];
    }
    let turned = mirrored * Mat3::from_diagonal(signs);
    let stretch = linear.inverse() * along(factors.abs()) * linear;
    let stretched: [f32; 3] = std::array::from_fn(|i| (stretch * turned.col(i)).length());
    Transform {
        rotation: if turned.abs_diff_eq(rotation, 1e-6) {
            transform.rotation
        } else {
            nearest_euler(Quat::from_mat3(&turned).normalize(), transform.rotation)
        },
        scale: transform.scale * signs * Vec3::from_array(stretched),
        ..moved_transform(transform, parent, operation)
    }
}

fn rotation_quat(euler: Vec3) -> Quat {
    Quat::from_euler(EulerRot::XYZ, euler.x, euler.y, euler.z)
}

/// The directions of a parent's axes in world space, without its scale, at
/// right angles to each other. The world matrix of a turned object inside an
/// unevenly scaled one is sheared and has no such axes; this is then the
/// rotation closest to it.
fn parent_axes(parent: Mat4) -> Mat3 {
    let linear = Mat3::from_mat4(parent);
    let columns = Mat3::from_cols(
        linear.x_axis.normalize_or_zero(),
        linear.y_axis.normalize_or_zero(),
        linear.z_axis.normalize_or_zero(),
    );
    let square = columns.transpose() * columns;
    if square.abs_diff_eq(Mat3::IDENTITY, 1e-6) {
        return columns;
    }
    // Newton's iteration for the orthogonal part of a polar decomposition.
    let mut axes = linear.as_dmat3();
    for _ in 0..64 {
        let next = (axes + axes.inverse().transpose()) * 0.5;
        if !next.is_finite() {
            return columns;
        }
        let settled = next.abs_diff_eq(axes, 1e-12);
        axes = next;
        if settled {
            break;
        }
    }
    axes.as_mat3()
}

/// Whether the pointer is still on its way in, for a value that grows with
/// its distance from `center`. A tool often starts at a button, in the
/// palette or beside the viewport, and counting the way from there to the
/// model would shrink the value to nothing. So while `arriving` the nearest
/// point reached becomes the new `start`, until the pointer clearly turns
/// back out; from then on the value follows it both ways.
pub fn arrive(arriving: bool, start: &mut Vec2, center: Vec2, pointer: Vec2) -> bool {
    let nearest = start.distance(center);
    let out = pointer.distance(center) - nearest;
    if arriving && out <= 0. {
        *start = pointer;
    }
    // A hand does not move in a straight line, less so on a long way.
    arriving && out <= (nearest / 8.).max(8.)
}

pub fn snap(value: f32, increment: f32) -> f32 {
    (value / increment).round() * increment
}

/// The XYZ angles of `rotation` closest to the angles `near`. A quaternion
/// decomposes into Y within a quarter turn only, so 120 degrees about Y comes
/// back as (180, 60, 180): the same pose, but keys on it would tumble through
/// all three axes.
pub(crate) fn nearest_euler(rotation: Quat, near: Vec3) -> Vec3 {
    let (x, y, z) = rotation.to_euler(EulerRot::XYZ);
    // With Y at a quarter turn X and Z turn about one axis and only their
    // combination is defined: leave Z where it was.
    let (x, z) = if y.cos().abs() < 1.0e-4 {
        (x + y.signum() * (z - near.z), near.z)
    } else {
        (x, z)
    };
    let unwrap = |angles: Vec3| angles + ((near - angles) / TAU).round() * TAU;
    let direct = unwrap(Vec3::new(x, y, z));
    let flipped = unwrap(Vec3::new(x + PI, PI - y, z + PI));
    if flipped.distance_squared(near) < direct.distance_squared(near) {
        flipped
    } else {
        direct
    }
}

/// The XYZ angles reached by turning through `angle` from the angles `from`,
/// where `at` gives the rotation part of the way through. Following the turn
/// in steps keeps its direction and its whole turns, which the final rotation
/// alone cannot tell.
pub(crate) fn turned_euler(from: Vec3, angle: f32, at: impl Fn(f32) -> Quat) -> Vec3 {
    // Under a quarter turn a step, so the nearest angles are never ambiguous.
    // The limit bounds the work of a typed angle of many turns.
    let steps = (angle.abs() / (PI / 5.)).ceil().clamp(1., 1024.) as u32;
    (1..=steps).fold(from, |near, step| {
        nearest_euler(at(angle * (step as f32 / steps as f32)), near)
    })
}

/// Numeric input accepts unit suffixes without treating them as tool shortcuts.
/// Axis keys remain reserved for constraints during modal operations.
pub fn numeric_input_char(c: char) -> bool {
    c.is_ascii_digit() || ".+-*/() °".contains(c) || "eEmMcCiInNfFtTdDgGrRaA".contains(c)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NumericContext {
    Scalar,
    Distance,
    Angle,
}

#[derive(Clone, Copy, Debug)]
struct Quantity {
    value: f64,
    // Dimensions are carried through multiplication and division so expressions
    // such as `2cm * 3cm` cannot accidentally become a linear distance.
    length: i16,
    angle: i16,
}

impl Quantity {
    fn scalar(value: f64) -> Self {
        Self {
            value,
            length: 0,
            angle: 0,
        }
    }
    fn finite(self) -> Option<Self> {
        self.value.is_finite().then_some(self)
    }
}

struct NumericParser<'a> {
    bytes: &'a [u8],
    cursor: usize,
    context: NumericContext,
    has_units: bool,
}

impl NumericParser<'_> {
    fn skip_space(&mut self) {
        while self
            .bytes
            .get(self.cursor)
            .is_some_and(u8::is_ascii_whitespace)
        {
            self.cursor += 1;
        }
    }

    fn consume(&mut self, c: u8) -> bool {
        self.skip_space();
        if self.bytes.get(self.cursor) == Some(&c) {
            self.cursor += 1;
            true
        } else {
            false
        }
    }

    fn expression(&mut self, depth: usize) -> Option<Quantity> {
        let mut value = self.product(depth)?;
        loop {
            let subtract = if self.consume(b'+') {
                false
            } else if self.consume(b'-') {
                true
            } else {
                break;
            };
            let rhs = self.product(depth)?;
            if (value.length, value.angle) != (rhs.length, rhs.angle) {
                return None;
            }
            value.value += if subtract { -rhs.value } else { rhs.value };
            value = value.finite()?;
        }
        Some(value)
    }

    fn product(&mut self, depth: usize) -> Option<Quantity> {
        let mut value = self.primary(depth)?;
        loop {
            let divide = if self.consume(b'*') {
                false
            } else if self.consume(b'/') {
                true
            } else {
                break;
            };
            let rhs = self.primary(depth)?;
            if divide {
                value.value /= rhs.value;
                value.length = value.length.checked_sub(rhs.length)?;
                value.angle = value.angle.checked_sub(rhs.angle)?;
            } else {
                value.value *= rhs.value;
                value.length = value.length.checked_add(rhs.length)?;
                value.angle = value.angle.checked_add(rhs.angle)?;
            }
            value = value.finite()?;
        }
        Some(value)
    }

    fn primary(&mut self, depth: usize) -> Option<Quantity> {
        if depth > 32 {
            return None;
        }
        self.skip_space();
        let mut sign = 1.;
        loop {
            if self.consume(b'-') {
                sign = -sign;
            } else if !self.consume(b'+') {
                break;
            }
        }
        let mut value = if self.consume(b'(') {
            let value = self.expression(depth + 1)?;
            if !self.consume(b')') {
                return None;
            }
            value
        } else {
            self.skip_space();
            let start = self.cursor;
            while self.bytes.get(self.cursor).is_some_and(u8::is_ascii_digit) {
                self.cursor += 1;
            }
            if self.bytes.get(self.cursor) == Some(&b'.') {
                self.cursor += 1;
                while self.bytes.get(self.cursor).is_some_and(u8::is_ascii_digit) {
                    self.cursor += 1;
                }
            }
            if self
                .bytes
                .get(self.cursor)
                .is_some_and(|c| *c == b'e' || *c == b'E')
            {
                self.cursor += 1;
                if self
                    .bytes
                    .get(self.cursor)
                    .is_some_and(|c| *c == b'+' || *c == b'-')
                {
                    self.cursor += 1;
                }
                let exponent_start = self.cursor;
                while self.bytes.get(self.cursor).is_some_and(u8::is_ascii_digit) {
                    self.cursor += 1;
                }
                if exponent_start == self.cursor {
                    return None;
                }
            }
            Quantity::scalar(
                std::str::from_utf8(&self.bytes[start..self.cursor])
                    .ok()?
                    .parse()
                    .ok()?,
            )
        };
        self.skip_space();
        let unit_start = self.cursor;
        while self
            .bytes
            .get(self.cursor)
            .is_some_and(u8::is_ascii_alphabetic)
        {
            self.cursor += 1;
        }
        if unit_start != self.cursor {
            let unit = std::str::from_utf8(&self.bytes[unit_start..self.cursor])
                .ok()?
                .to_ascii_lowercase();
            let (factor, dimension) = unit_info(&unit)?;
            if dimension != self.context || value.length != 0 || value.angle != 0 {
                return None;
            }
            self.has_units = true;
            value.value *= factor;
            value.length = i16::from(dimension == NumericContext::Distance);
            value.angle = i16::from(dimension == NumericContext::Angle);
        }
        value.value *= sign;
        value.finite()
    }
}

fn unit_info(unit: &str) -> Option<(f64, NumericContext)> {
    Some(match unit {
        "mm" => (0.001, NumericContext::Distance),
        "cm" => (0.01, NumericContext::Distance),
        "m" => (1., NumericContext::Distance),
        "in" => (0.0254, NumericContext::Distance),
        "ft" => (0.3048, NumericContext::Distance),
        "deg" => (std::f64::consts::PI / 180., NumericContext::Angle),
        "rad" => (1., NumericContext::Angle),
        _ => return None,
    })
}

fn finite_f32(value: f64) -> Option<f32> {
    let result = value as f32;
    (result.is_finite() && (value == 0. || result != 0.)).then_some(result)
}

fn parse_numeric(input: &str, context: NumericContext) -> Option<f32> {
    if input.len() > 4096 {
        return None;
    }
    // CAD-style fractional entry: a sole trailing unit qualifies the entire
    // unitless expression, so `1/8in` is an eighth of an inch. Expressions
    // containing multiple unit suffixes use dimensional arithmetic below.
    let trimmed = input.trim_end();
    let suffix_start = trimmed
        .trim_end_matches(|c: char| c.is_ascii_alphabetic())
        .len();
    if context != NumericContext::Scalar && suffix_start < trimmed.len() {
        let suffix = trimmed[suffix_start..].to_ascii_lowercase();
        if let Some((factor, dimension)) = unit_info(&suffix) {
            let prefix = &trimmed[..suffix_start];
            let mut scalar = NumericParser {
                bytes: prefix.as_bytes(),
                cursor: 0,
                context: NumericContext::Scalar,
                has_units: false,
            };
            if let Some(value) = scalar.expression(0) {
                scalar.skip_space();
                if scalar.cursor == prefix.len() && !scalar.has_units {
                    return (dimension == context)
                        .then(|| finite_f32(value.value * factor))
                        .flatten();
                }
            }
        }
    }
    let mut parser = NumericParser {
        bytes: input.as_bytes(),
        cursor: 0,
        context,
        has_units: false,
    };
    let mut result = parser.expression(0)?;
    parser.skip_space();
    if parser.cursor != input.len() {
        return None;
    }
    if parser.has_units {
        let expected = match context {
            NumericContext::Scalar => (0, 0),
            NumericContext::Distance => (1, 0),
            NumericContext::Angle => (0, 1),
        };
        if (result.length, result.angle) != expected {
            return None;
        }
    } else if context == NumericContext::Angle {
        // Bare rotation entries retain the application's degree convention.
        result.value = result.value.to_radians();
    }
    finite_f32(result.value)
}

/// Exact dimensionless arithmetic, including parentheses and scientific notation.
/// Explicit units are rejected in scalar fields such as scale and roughness.
pub fn numeric_value(input: &str) -> Option<f32> {
    parse_numeric(input, NumericContext::Scalar)
}

/// Exact distance in metres. Bare expressions are metres; explicit terms must
/// use compatible distance units, e.g. `1/8in`, `(2 + 3)cm`, `1ft + 6in`.
pub fn distance_value(input: &str) -> Option<f32> {
    parse_numeric(input, NumericContext::Distance)
}

/// Exact angle in radians. Bare expressions are degrees; `deg`, or `°` as
/// fields show it, and `rad` can be mixed in an explicitly dimensioned
/// expression, e.g. `90deg + 1rad`.
pub fn angle_value(input: &str) -> Option<f32> {
    parse_numeric(&input.replace('°', "deg"), NumericContext::Angle)
}

/// Compact inspector text. Editing uses the original value separately, so
/// rounding here never changes a transform and tiny distances remain visible.
pub fn format_precision_value(value: f32) -> String {
    if !value.is_finite() {
        return "—".into();
    }
    if value == 0. {
        return "0".into();
    }
    let trim = |text: &str| text.trim_end_matches('0').trim_end_matches('.').to_owned();
    if value.abs() < 0.0001 || value.abs() >= 1_000_000. {
        let scientific = format!("{value:.4e}");
        let (mantissa, exponent) = scientific.split_once('e').unwrap();
        format!("{}e{exponent}", trim(mantissa))
    } else {
        trim(&format!("{value:.4}"))
    }
}

/// Local mesh bounding-box dimensions after the object's own scale. Rotation,
/// parenting and the parent's transform do not affect these inspector values.
pub fn local_dimensions(positions: &[Vec3], scale: Vec3) -> Option<Vec3> {
    if positions.is_empty() || !scale.is_finite() || positions.iter().any(|p| !p.is_finite()) {
        return None;
    }
    let min = positions
        .iter()
        .copied()
        .fold(Vec3::splat(f32::INFINITY), Vec3::min);
    let max = positions
        .iter()
        .copied()
        .fold(Vec3::splat(f32::NEG_INFINITY), Vec3::max);
    let dimensions = (max - min) * scale.abs();
    dimensions.is_finite().then_some(dimensions)
}

/// Return the signed scale needed to reach an exact positive local dimension.
/// No mutation occurs on failure, including planar/empty geometry and scales
/// that cannot be represented by a valid scene transform.
pub fn scale_for_dimension(
    positions: &[Vec3],
    scale: Vec3,
    axis: usize,
    dimension: f32,
) -> Result<f32, &'static str> {
    if axis > 2 || !dimension.is_finite() || dimension <= 0. {
        return Err("Dimension must be a positive distance");
    }
    let extent =
        local_dimensions(positions, Vec3::ONE).ok_or("The mesh has no finite dimensions")?[axis];
    if extent <= 0. {
        return Err("This axis has no thickness; edit the mesh to add geometry first");
    }
    let magnitude = dimension / extent;
    if !magnitude.is_finite()
        || !(1e-5..=1e6).contains(&magnitude)
        || !scale[axis].is_finite()
        || scale[axis] == 0.
    {
        return Err("Dimension would exceed the supported object scale range (0.00001 to 1000000)");
    }
    Ok(magnitude.copysign(scale[axis]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn near(a: Vec3, b: Vec3) -> bool {
        a.abs_diff_eq(b, 2.0e-3)
    }

    fn quat(angles: Vec3) -> Quat {
        Quat::from_euler(EulerRot::XYZ, angles.x, angles.y, angles.z)
    }

    #[test]
    fn rotations_decompose_to_the_angles_nearest_the_old_ones() {
        // Past a quarter turn about Y, where the decomposition flips.
        let turned = quat(degrees(0., 120., 0.));
        assert!(near(
            nearest_euler(turned, degrees(0., 100., 0.)),
            degrees(0., 120., 0.)
        ));
        // Whole turns stay with the angles they are near.
        assert!(near(
            nearest_euler(quat(degrees(0., 0., 350.)), degrees(0., 0., 0.)),
            degrees(0., 0., -10.)
        ));
        assert!(near(
            nearest_euler(quat(degrees(0., 0., 10.)), degrees(0., 0., 700.)),
            degrees(0., 0., 730.)
        ));
        // Any angles come back as themselves, a quarter turn about Y included.
        for x in [-170., -60., 0., 35., 200.] {
            for y in [-135., -90., -20., 0., 45., 90., 160., 300.] {
                for z in [-90., 0., 15., 180., 400.] {
                    let angles = degrees(x, y, z);
                    let found = nearest_euler(quat(angles), angles);
                    assert!(near(found, angles), "{angles} came back as {found}");
                }
            }
        }
    }

    #[test]
    fn turns_keep_their_direction_and_whole_turns() {
        for (from, typed) in [
            (Vec3::ZERO, 120.),
            (Vec3::ZERO, 180.),
            (Vec3::ZERO, 270.),
            (Vec3::ZERO, -270.),
            (Vec3::ZERO, 720.),
            (degrees(0., 40., 0.), 360.),
            (degrees(0., 0., 25.), 90.),
        ] {
            let angle = f32::to_radians(typed);
            let at = |part: f32| Quat::from_rotation_y(part) * quat(from);
            let turned = turned_euler(from, angle, at);
            let expected = from + Vec3::Y * angle;
            assert!(near(turned, expected), "{from} by {typed}: {turned}");
        }
    }

    #[test]
    fn axis_cycles_global_local_free_and_plane_restarts_cycle() {
        let mut c = Constraint::default();
        c.cycle(0, false);
        assert_eq!(c.axis, Some(0));
        c.cycle(0, false);
        assert_eq!(c.orientation, Orientation::Local);
        c.cycle(0, false);
        assert_eq!(c.axis, None);
        c.cycle(2, true);
        assert!(c.plane);
        c.cycle(1, false);
        assert!(!c.plane);
        assert_eq!(c.orientation, Orientation::Global);
    }
    #[test]
    fn motion_begun_elsewhere_starts_at_the_first_move() {
        let mut p = PointerMotion::unplaced(Vec2::new(1200., 0.));
        // A key pressed before any move refreshes with the same position.
        p.update(Vec2::new(1200., 0.), Vec2::ZERO, false);
        p.update(Vec2::new(900., 40.), Vec2::ZERO, false);
        assert_eq!(p.effective - p.start, Vec2::ZERO);
        p.update(Vec2::new(890., 40.), Vec2::ZERO, false);
        assert_eq!(p.effective - p.start, Vec2::new(-10., 0.));
    }

    fn close(a: Mat4, b: Mat4) -> bool {
        a.abs_diff_eq(b, 1e-4)
    }

    fn degrees(x: f32, y: f32, z: f32) -> Vec3 {
        Vec3::new(x, y, z) * PI / 180.
    }

    #[test]
    fn a_move_or_turn_matches_the_operation_under_a_parent() {
        let object = Transform {
            translation: Vec3::new(1., 2., 3.),
            rotation: degrees(20., 120., -30.),
            scale: Vec3::new(1., -2., 0.5),
        };
        let parent = Transform {
            translation: Vec3::new(-4., 0., 1.),
            rotation: degrees(10., 50., 70.),
            scale: Vec3::splat(-3.),
        }
        .matrix();
        let shift = Mat4::from_translation(Vec3::new(5., -1., 2.));
        let after = moved_transform(object, parent, shift);
        assert_eq!(
            (after.rotation, after.scale),
            (object.rotation, object.scale)
        );
        assert!(close(
            parent * after.matrix(),
            shift * parent * object.matrix()
        ));

        let axis = Vec3::new(1., 2., 3.).normalize();
        let pivot = Mat4::from_translation(Vec3::new(2., 2., 0.));
        let operation = pivot * Mat4::from_axis_angle(axis, 0.7) * pivot.inverse();
        let after = turned_transform(object, parent, operation, axis, 0.7);
        assert_eq!(after.scale, object.scale);
        assert!(close(
            parent * after.matrix(),
            operation * parent * object.matrix()
        ));
    }

    #[test]
    fn a_turn_changes_only_its_own_angle() {
        let object = Transform {
            rotation: degrees(0., 120., 0.),
            ..Default::default()
        };
        for angle in [10_f32, 80., -300., 720.] {
            let turn = angle.to_radians();
            let after = turned_transform(
                object,
                Mat4::IDENTITY,
                Mat4::from_rotation_y(turn),
                Vec3::Y,
                turn,
            );
            let expected = degrees(0., 120. + angle, 0.);
            assert!(after.rotation.distance(expected) < 1e-3, "{angle}");
        }
    }

    fn scaled(object: Transform, basis: Mat3, factors: Vec3) -> (Transform, Mat4) {
        let operation = Mat4::from_mat3(basis * Mat3::from_diagonal(factors) * basis.transpose());
        (
            scaled_transform(object, Mat4::IDENTITY, operation, basis, factors),
            operation,
        )
    }

    #[test]
    fn scaling_keeps_the_rotation_and_does_not_drift() {
        let object = Transform {
            translation: Vec3::new(1., 0., 0.),
            rotation: degrees(0., 45., 0.),
            scale: Vec3::new(1., 2., 1.),
        };
        let along = 2.5_f32.sqrt();
        let (once, _) = scaled(object, Mat3::IDENTITY, Vec3::new(2., 1., 1.));
        assert_eq!(once.rotation, object.rotation);
        assert!(once.scale.distance(Vec3::new(along, 2., along)) < 1e-5);
        assert_eq!(once.translation, Vec3::new(2., 0., 0.));
        // Along its own axis the result is exact.
        let own = Mat3::from_quat(rotation_quat(object.rotation));
        let (after, operation) = scaled(object, own, Vec3::new(3., 1., 1.));
        assert_eq!(after.rotation, object.rotation);
        assert!(close(after.matrix(), operation * object.matrix()));
    }

    #[test]
    fn a_sheared_parent_does_not_change_proportions() {
        // Turned inside an unevenly scaled group.
        let parent =
            Mat4::from_scale(Vec3::new(3., 1., 1.)) * Mat4::from_rotation_y(45_f32.to_radians());
        let apply = |object: Transform, basis: Mat3, factors: Vec3| {
            let along = basis * Mat3::from_diagonal(factors) * basis.transpose();
            scaled_transform(object, parent, Mat4::from_mat3(along), basis, factors)
        };
        let turned = Mat3::from_rotation_y(0.3);
        for y in [0., 40., 130.] {
            let object = Transform {
                rotation: degrees(10., y, 0.),
                scale: Vec3::new(1., -2., 3.),
                ..Default::default()
            };
            for basis in [Mat3::IDENTITY, turned] {
                for factor in [1.01, 2., -1., -3.] {
                    let after = apply(object, basis, Vec3::splat(factor));
                    assert_eq!(after.scale, object.scale * factor);
                    assert_eq!(after.rotation, object.rotation);
                }
            }
        }
        // The group does not touch Y, so neither does scaling along it.
        let upright = Transform {
            rotation: degrees(0., 40., 0.),
            ..Default::default()
        };
        let after = apply(upright, Mat3::IDENTITY, Vec3::new(1., 1.01, 1.));
        assert!(after.scale.distance(Vec3::new(1., 1.01, 1.)) < 1e-5);
        assert_eq!(after.rotation, upright.rotation);
        let after = apply(upright, Mat3::IDENTITY, Vec3::new(1., -1., 1.));
        assert!(after.scale.distance(Vec3::new(1., -1., 1.)) < 1e-5);
        assert!(after.rotation.distance(upright.rotation) < 1e-5);
        // A turn of nothing leaves it alone, and the axes stay a rotation.
        let after = turned_transform(upright, parent, Mat4::IDENTITY, Vec3::X, 0.);
        assert!(after.rotation.distance(upright.rotation) < 1e-5);
        let axes = parent_axes(parent);
        assert!((axes.transpose() * axes).abs_diff_eq(Mat3::IDENTITY, 1e-6));
        assert!(axes.abs_diff_eq(Mat3::from_rotation_y(45_f32.to_radians()), 1e-6));
    }

    #[test]
    fn the_way_in_does_not_count_until_the_pointer_turns_out() {
        let center = Vec2::new(500., 400.);
        let mut start = Vec2::new(30., 300.);
        let mut arriving = true;
        // A wobble outwards on a long way in is still the way in.
        for (x, y) in [(60., 310.), (40., 280.), (200., 340.), (420., 390.)] {
            arriving = arrive(arriving, &mut start, center, Vec2::new(x, y));
            assert!(arriving, "{x} {y}");
        }
        assert_eq!(start, Vec2::new(420., 390.));
        arriving = arrive(arriving, &mut start, center, Vec2::new(380., 390.));
        assert!(!arriving, "it turned back out");
        arrive(arriving, &mut start, center, Vec2::new(490., 400.));
        assert_eq!(start, Vec2::new(420., 390.), "both ways count now");
    }

    #[test]
    fn a_negative_factor_mirrors_exactly() {
        let straight = Transform::default();
        let (after, _) = scaled(straight, Mat3::IDENTITY, Vec3::new(1., -1., 1.));
        assert_eq!(after.scale, Vec3::new(1., -1., 1.));
        assert_eq!(after.rotation, Vec3::ZERO);
        let (after, _) = scaled(straight, Mat3::IDENTITY, Vec3::splat(-2.));
        assert_eq!(
            (after.scale, after.rotation),
            (Vec3::splat(-2.), Vec3::ZERO)
        );
        for y in [30., 45., 80., 120.] {
            let object = Transform {
                rotation: degrees(15., y, 0.),
                scale: Vec3::new(1., 2., 3.),
                ..Default::default()
            };
            for factors in [
                Vec3::new(-1., 1., 1.),
                Vec3::new(1., 1., -1.),
                Vec3::new(1., -1., -1.),
                Vec3::splat(-1.),
            ] {
                let (after, operation) = scaled(object, Mat3::IDENTITY, factors);
                assert!(
                    close(after.matrix(), operation * object.matrix()),
                    "{y} {factors}"
                );
            }
        }
    }

    #[test]
    fn precision_motion_is_continuous_and_rotation_tracks_pivot() {
        let mut p = PointerMotion::new(Vec2::new(100., 0.));
        p.update(Vec2::new(120., 0.), Vec2::ZERO, false);
        p.update(Vec2::new(120., 0.), Vec2::ZERO, true);
        assert_eq!(p.effective, Vec2::new(120., 0.));
        p.update(Vec2::new(130., 0.), Vec2::ZERO, true);
        assert_eq!(p.effective, Vec2::new(121., 0.));
        p.update(Vec2::new(130., 0.), Vec2::ZERO, false);
        assert_eq!(p.effective, Vec2::new(121., 0.));
        let mut p = PointerMotion::new(Vec2::X * 100.);
        p.update(Vec2::Y * -100., Vec2::ZERO, false);
        assert!((p.angle - std::f32::consts::FRAC_PI_2).abs() < 1e-6);
        assert!((p.scale(Vec2::ZERO).abs() - 1.).abs() < 1e-6);
    }
    #[test]
    fn arithmetic_obeys_precedence_and_rejects_invalid_input() {
        for (input, value) in [
            ("1/8", 0.125),
            ("2+3*4", 14.),
            ("-2*-3", 6.),
            (".25", 0.25),
            (" 2 * (3 + 4) / 7 ", 2.),
            ("-(2+3)*-2", 10.),
            ("1e-3 + 2E-3", 0.003),
            ("(1 + 2) / (4 - 2)", 1.5),
        ] {
            assert_eq!(numeric_value(input), Some(value));
        }
        for input in [
            "", "-", "2/", "1/0", "2..3", "2a", "1e999", "1e", "1e-", "(2+3", "2+3)", "2(3)",
            "1 2", "NaN", "inf", "2cm", "90deg", "1e-50",
        ] {
            assert_eq!(numeric_value(input), None);
        }
    }
    #[test]
    fn distances_convert_units_and_preserve_dimensional_arithmetic() {
        for (input, expected) in [
            ("25mm", 0.025),
            ("2.5 cm", 0.025),
            ("1m/8", 0.125),
            ("(2+3)cm", 0.05),
            ("2 * (3cm + 4mm)", 0.068),
            ("1ft + 6in", 0.4572),
            ("1/8in", 0.003175),
            ("2+3cm", 0.05),
            ("2E2MM", 0.2),
            ("1m / 2m * 4cm", 0.02),
            ("-2.5e-2m", -0.025),
            ("1 / 8", 0.125),
        ] {
            assert!(
                (distance_value(input).unwrap() - expected).abs() < 1e-6,
                "{input}"
            );
        }
        for input in [
            "2rad",
            "90deg",
            "1m + 2",
            "2cm * 3cm",
            "1m / 2m",
            "2mcm",
            "1m / (2cm)",
            "(2cm)m",
        ] {
            assert_eq!(distance_value(input), None, "{input}");
        }
    }

    #[test]
    fn angles_default_to_degrees_but_allow_explicit_radians() {
        for (input, expected) in [
            ("90", std::f32::consts::FRAC_PI_2),
            ("(180 / 2)deg", std::f32::consts::FRAC_PI_2),
            ("1.57079632679rad", std::f32::consts::FRAC_PI_2),
            ("180deg + 1rad", std::f32::consts::PI + 1.),
            ("-2 * 45deg", -std::f32::consts::FRAC_PI_2),
            ("90°", std::f32::consts::FRAC_PI_2),
            ("180 / 2 °", std::f32::consts::FRAC_PI_2),
            ("45° + 45deg", std::f32::consts::FRAC_PI_2),
        ] {
            assert!(
                (angle_value(input).unwrap() - expected).abs() < 1e-6,
                "{input}"
            );
        }
        for input in ["1m", "1in", "90deg + 2", "2rad * 3rad", "°", "90°m", "90°5"] {
            assert_eq!(angle_value(input), None, "{input}");
        }
        assert_eq!(numeric_value("90°"), None);
        assert_eq!(distance_value("90°"), None);
    }

    #[test]
    fn numeric_input_supports_every_documented_expression_and_reserves_axes() {
        assert!(
            "(2.5e-3m + 4cm) / 2 90deg 90° 1RAD 6in 1ft"
                .chars()
                .all(numeric_input_char)
        );
        for c in "xyzXYZ;\n".chars() {
            assert!(!numeric_input_char(c));
        }
        assert_eq!(
            numeric_value(&format!("{}1{}", "(".repeat(34), ")".repeat(34))),
            None
        );
    }

    #[test]
    fn inspector_precision_does_not_hide_tiny_distances_or_signs() {
        assert_eq!(format_precision_value(69.900856), "69.9009");
        assert_eq!(format_precision_value(-13.17803), "-13.178");
        assert_eq!(format_precision_value(0.025), "0.025");
        assert_eq!(format_precision_value(2.), "2");
        assert_eq!(format_precision_value(-0.), "0");
        for value in [0.00001, -0.00001, 1e-12, -1e-12, 1e8] {
            let display = format_precision_value(value);
            let parsed = numeric_value(&display).unwrap();
            assert_ne!(parsed, 0., "Tiny dimensions must not appear as zero");
            assert_eq!(parsed.is_sign_negative(), value.is_sign_negative());
            assert!((parsed - value).abs() <= value.abs() * 0.0001);
            assert!(display.len() <= 12);
        }
    }

    #[test]
    fn exact_dimensions_preserve_mirrors_and_handle_offset_meshes() {
        let positions = [Vec3::new(10., -3., 2.), Vec3::new(12., 1., 3.)];
        let scale = Vec3::new(-2., 0.5, 3.);
        assert_eq!(
            local_dimensions(&positions, scale),
            Some(Vec3::new(4., 2., 3.))
        );
        let x = scale_for_dimension(&positions, scale, 0, 0.25).unwrap();
        assert_eq!(x, -0.125);
        let updated = Vec3::new(x, scale.y, scale.z);
        assert_eq!(local_dimensions(&positions, updated).unwrap().x, 0.25);
        assert_eq!(scale_for_dimension(&positions, scale, 1, 8.), Ok(2.));
    }

    #[test]
    fn exact_dimensions_reject_flat_invalid_or_unrepresentable_targets() {
        let positions = [Vec3::ZERO, Vec3::new(1., 1., 0.)];
        assert!(scale_for_dimension(&positions, Vec3::ONE, 2, 1.).is_err());
        for dimension in [0., -1., f32::NAN, f32::INFINITY, 1e-8, 1e8] {
            assert!(scale_for_dimension(&positions, Vec3::ONE, 0, dimension).is_err());
        }
        assert!(scale_for_dimension(&positions, Vec3::ONE, 3, 1.).is_err());
        assert!(scale_for_dimension(&[], Vec3::ONE, 0, 1.).is_err());
        assert_eq!(local_dimensions(&[Vec3::NAN], Vec3::ONE), None);
        assert_eq!(local_dimensions(&[], Vec3::ONE), None);
    }
}
