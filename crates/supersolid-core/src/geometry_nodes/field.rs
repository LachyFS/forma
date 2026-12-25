//! Fields: per-element values computed lazily, as in Blender.
//!
//! A [`Field`] is an expression tree over inputs such as Position, Normal,
//! Index and ID. Nodes that change geometry evaluate their field inputs on
//! the elements they touch (mesh vertices, faces, points or instances)
//! through a [`FieldContext`]. Trees without inputs fold into constants as
//! they are built, so constant values cost nothing per element.
//!
//! Scalars carry floats, integers and booleans alike (integers are whole
//! floats, booleans 0 or 1). Vectors become scalars by averaging their
//! components and scalars become vectors by repeating, as in Blender.
use super::geometry::{Instances, PointCloud};
use super::kinds::{CompareOp, CompareType, RandomType};
use crate::Mesh;
use crate::modifiers::{NoiseKind, NoiseTexture, vertex_normals};
use crate::shader_graph::eval::{hash_u32, math, vector_math};
use crate::shader_graph::{MapRangeMode, MathOp, VectorOp};
use glam::{EulerRot, Quat, Vec3};
use std::cell::{OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// Built-in per-element inputs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldInput {
    Position,
    Normal,
    Index,
    Id,
    /// The rotation Distribute Points on Faces stores on its points (XYZ
    /// Euler, degrees); zero elsewhere.
    Rotation,
}

impl FieldInput {
    pub fn label(self) -> &'static str {
        match self {
            Self::Position => "Position",
            Self::Normal => "Normal",
            Self::Index => "Index",
            Self::Id => "ID",
            Self::Rotation => "Rotation",
        }
    }
    fn is_vector(self) -> bool {
        matches!(self, Self::Position | Self::Normal | Self::Rotation)
    }
}

/// A lazily evaluated per-element value.
#[derive(Clone, Debug)]
pub struct Field(Arc<Expr>);

#[derive(Debug)]
enum Expr {
    Scalar(f32),
    Vector(Vec3),
    Input(FieldInput),
    /// Vector to scalar (component mean).
    Mean(Field),
    /// Scalar to vector (all components).
    Splat(Field),
    Component(Field, usize),
    Combine([Field; 3]),
    Math {
        op: MathOp,
        clamp: bool,
        args: [Field; 3],
    },
    /// `scalar` selects the Value output (dot, length, distance).
    VectorMath {
        op: VectorOp,
        args: [Field; 3],
        scalar: bool,
    },
    Compare {
        op: CompareOp,
        ty: CompareType,
        args: [Field; 3],
    },
    Random {
        ty: RandomType,
        /// min, max, probability, id, seed.
        args: [Field; 5],
    },
    Noise {
        texture: NoiseTexture,
        vector: Field,
        color: bool,
    },
    MapRange {
        mode: MapRangeMode,
        clamp: bool,
        /// value, from min, from max, to min, to max, steps.
        args: [Field; 6],
    },
}

/// A column of evaluated values.
#[derive(Clone)]
enum Column {
    Scalar(Vec<f32>),
    Vector(Vec<Vec3>),
}

impl Field {
    pub fn scalar(value: f32) -> Self {
        Self(Arc::new(Expr::Scalar(value)))
    }
    pub fn vector(value: Vec3) -> Self {
        Self(Arc::new(Expr::Vector(value)))
    }
    pub fn input(input: FieldInput) -> Self {
        Self(Arc::new(Expr::Input(input)))
    }

    /// Whether the field produces vectors.
    pub fn is_vector(&self) -> bool {
        match &*self.0 {
            Expr::Vector(_) | Expr::Splat(_) | Expr::Combine(_) => true,
            Expr::Input(input) => input.is_vector(),
            Expr::VectorMath { scalar, .. } => !scalar,
            Expr::Random { ty, .. } => *ty == RandomType::Vector,
            Expr::Noise { color, .. } => *color,
            _ => false,
        }
    }

    /// The value, if the field is the same everywhere.
    pub fn constant_scalar(&self) -> Option<f32> {
        match &*self.0 {
            Expr::Scalar(v) => Some(*v),
            Expr::Vector(v) => Some((v.x + v.y + v.z) / 3.0),
            _ => None,
        }
    }
    pub fn constant_vector(&self) -> Option<Vec3> {
        match &*self.0 {
            Expr::Scalar(v) => Some(Vec3::splat(*v)),
            Expr::Vector(v) => Some(*v),
            _ => None,
        }
    }
    pub fn is_constant(&self) -> bool {
        matches!(&*self.0, Expr::Scalar(_) | Expr::Vector(_))
    }

    /// The first built-in input this field reads, for error messages.
    pub fn first_input(&self) -> Option<FieldInput> {
        match &*self.0 {
            Expr::Scalar(_) | Expr::Vector(_) => None,
            Expr::Input(input) => Some(*input),
            _ => self.children().iter().find_map(|c| c.first_input()),
        }
    }

    fn children(&self) -> Vec<&Field> {
        match &*self.0 {
            Expr::Scalar(_) | Expr::Vector(_) | Expr::Input(_) => Vec::new(),
            Expr::Mean(f) | Expr::Splat(f) | Expr::Component(f, _) => vec![f],
            Expr::Combine(args)
            | Expr::Math { args, .. }
            | Expr::VectorMath { args, .. }
            | Expr::Compare { args, .. } => args.iter().collect(),
            Expr::Random { args, .. } => args.iter().collect(),
            Expr::MapRange { args, .. } => args.iter().collect(),
            Expr::Noise { vector, .. } => vec![vector],
        }
    }

    /// Build a node, folding it to a constant when it reads no inputs.
    fn build(expr: Expr) -> Self {
        let field = Self(Arc::new(expr));
        if field.children().iter().all(|c| c.is_constant()) {
            let context = FieldContext::single();
            return match context.eval(&field) {
                Column::Scalar(values) => Self::scalar(values[0]),
                Column::Vector(values) => Self::vector(values[0]),
            };
        }
        field
    }

    /// This field as a scalar field (vectors average their components).
    pub fn to_scalar(self) -> Self {
        if self.is_vector() {
            Self::build(Expr::Mean(self))
        } else {
            self
        }
    }
    /// This field as a vector field (scalars fill every component).
    pub fn to_vector(self) -> Self {
        if self.is_vector() {
            self
        } else {
            Self::build(Expr::Splat(self))
        }
    }

    pub fn component(self, axis: usize) -> Self {
        Self::build(Expr::Component(self.to_vector(), axis.min(2)))
    }
    pub fn combine(x: Self, y: Self, z: Self) -> Self {
        Self::build(Expr::Combine([x.to_scalar(), y.to_scalar(), z.to_scalar()]))
    }
    pub fn math(op: MathOp, clamp: bool, a: Self, b: Self, c: Self) -> Self {
        Self::build(Expr::Math {
            op,
            clamp,
            args: [a.to_scalar(), b.to_scalar(), c.to_scalar()],
        })
    }
    pub fn vector_math(op: VectorOp, scalar: bool, a: Self, b: Self, scale: Self) -> Self {
        Self::build(Expr::VectorMath {
            op,
            args: [a.to_vector(), b.to_vector(), scale.to_scalar()],
            scalar,
        })
    }
    pub fn compare(op: CompareOp, ty: CompareType, a: Self, b: Self, epsilon: Self) -> Self {
        let (a, b) = if ty == CompareType::Vector {
            (a.to_vector(), b.to_vector())
        } else {
            (a.to_scalar(), b.to_scalar())
        };
        Self::build(Expr::Compare {
            op,
            ty,
            args: [a, b, epsilon.to_scalar()],
        })
    }
    /// Random values: `min`/`max` are vectors for vector output and
    /// scalars otherwise.
    pub fn random(
        ty: RandomType,
        min: Self,
        max: Self,
        probability: Self,
        id: Self,
        seed: Self,
    ) -> Self {
        let (min, max) = if ty == RandomType::Vector {
            (min.to_vector(), max.to_vector())
        } else {
            (min.to_scalar(), max.to_scalar())
        };
        Self::build(Expr::Random {
            ty,
            args: [
                min,
                max,
                probability.to_scalar(),
                id.to_scalar(),
                seed.to_scalar(),
            ],
        })
    }
    pub fn noise(texture: NoiseTexture, vector: Self, color: bool) -> Self {
        Self::build(Expr::Noise {
            texture,
            vector: vector.to_vector(),
            color,
        })
    }
    pub fn map_range(mode: MapRangeMode, clamp: bool, args: [Self; 6]) -> Self {
        Self::build(Expr::MapRange {
            mode,
            clamp,
            args: args.map(Self::to_scalar),
        })
    }
}

/// The elements a field is evaluated on.
pub enum Domain<'a> {
    /// One element and no geometry (constant folding).
    Single,
    MeshVertices(&'a Mesh),
    MeshFaces(&'a Mesh),
    Points(&'a PointCloud),
    Instances(&'a Instances),
}

/// Evaluates fields over the elements of one [`Domain`], computing each
/// built-in input and each expression with several users at most once.
pub struct FieldContext<'a> {
    domain: Domain<'a>,
    len: usize,
    positions: OnceCell<Vec<Vec3>>,
    normals: OnceCell<Vec<Vec3>>,
    /// Expressions used more than once by the fields asked for so far. A
    /// node that squares its input reads it twice, so evaluating such a
    /// chain without remembering doubles the work at every step.
    shared: RefCell<HashSet<*const Expr>>,
    /// The columns of those expressions. The field is kept with its column:
    /// once dropped, its address could belong to another expression.
    columns: RefCell<HashMap<*const Expr, (Field, Column)>>,
}

impl<'a> FieldContext<'a> {
    pub fn new(domain: Domain<'a>) -> Self {
        let len = match &domain {
            Domain::Single => 1,
            Domain::MeshVertices(mesh) => mesh.positions.len(),
            Domain::MeshFaces(mesh) => mesh.faces.len(),
            Domain::Points(points) => points.positions.len(),
            Domain::Instances(instances) => instances.instances.len(),
        };
        Self {
            domain,
            len,
            positions: OnceCell::new(),
            normals: OnceCell::new(),
            shared: RefCell::default(),
            columns: RefCell::default(),
        }
    }
    fn single() -> Self {
        Self::new(Domain::Single)
    }

    pub fn len(&self) -> usize {
        self.len
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn scalars(&self, field: &Field) -> Vec<f32> {
        self.find_shared(field);
        self.scalar_column(field)
    }
    pub fn vectors(&self, field: &Field) -> Vec<Vec3> {
        self.find_shared(field);
        self.vector_column(field)
    }

    /// Note which expressions below `field` are used more than once.
    fn find_shared(&self, field: &Field) {
        fn walk(field: &Field, seen: &mut HashSet<*const Expr>, shared: &mut HashSet<*const Expr>) {
            for child in field.children() {
                if child.is_constant() {
                    continue;
                }
                let key = Arc::as_ptr(&child.0);
                if seen.insert(key) {
                    walk(child, seen, shared);
                } else {
                    shared.insert(key);
                }
            }
        }
        walk(field, &mut HashSet::new(), &mut self.shared.borrow_mut());
    }

    fn scalar_column(&self, field: &Field) -> Vec<f32> {
        if let Some(value) = field.constant_scalar() {
            return vec![value; self.len];
        }
        match self.column(field) {
            Column::Scalar(values) => values,
            Column::Vector(values) => values.iter().map(|v| (v.x + v.y + v.z) / 3.0).collect(),
        }
    }
    fn vector_column(&self, field: &Field) -> Vec<Vec3> {
        if let Some(value) = field.constant_vector() {
            return vec![value; self.len];
        }
        match self.column(field) {
            Column::Scalar(values) => values.into_iter().map(Vec3::splat).collect(),
            Column::Vector(values) => values,
        }
    }

    /// The values of `field`, from memory when it is shared and known.
    fn column(&self, field: &Field) -> Column {
        let key = Arc::as_ptr(&field.0);
        if !self.shared.borrow().contains(&key) {
            return self.eval(field);
        }
        if let Some((_, column)) = self.columns.borrow().get(&key) {
            return column.clone();
        }
        let column = self.eval(field);
        self.columns
            .borrow_mut()
            .insert(key, (field.clone(), column.clone()));
        column
    }

    /// A boolean per element (`value > 0`, Blender's float to boolean).
    pub fn booleans(&self, field: &Field) -> Vec<bool> {
        if let Some(value) = field.constant_scalar() {
            return vec![value > 0.0; self.len];
        }
        self.scalars(field).into_iter().map(|v| v > 0.0).collect()
    }

    fn positions(&self) -> &[Vec3] {
        self.positions.get_or_init(|| match &self.domain {
            Domain::Single => vec![Vec3::ZERO],
            Domain::MeshVertices(mesh) => mesh.positions.clone(),
            Domain::MeshFaces(mesh) => mesh
                .faces
                .iter()
                .map(|face| {
                    let sum: Vec3 = face
                        .iter()
                        .filter_map(|&v| mesh.positions.get(v as usize))
                        .sum();
                    sum / face.len().max(1) as f32
                })
                .collect(),
            Domain::Points(points) => points.positions.clone(),
            Domain::Instances(instances) => instances
                .instances
                .iter()
                .map(|i| i.transform.w_axis.truncate())
                .collect(),
        })
    }

    fn normals(&self) -> &[Vec3] {
        self.normals.get_or_init(|| match &self.domain {
            Domain::Single => vec![Vec3::Y],
            Domain::MeshVertices(mesh) => vertex_normals(mesh),
            Domain::MeshFaces(mesh) => (0..mesh.faces.len())
                .map(|face| mesh.face_normal(face).normalize_or_zero())
                .collect(),
            Domain::Points(points) if points.normals.len() == points.positions.len() => {
                points.normals.clone()
            }
            Domain::Points(points) => vec![Vec3::Y; points.positions.len()],
            Domain::Instances(instances) => instances
                .instances
                .iter()
                .map(|i| i.transform.transform_vector3(Vec3::Y).normalize_or_zero())
                .collect(),
        })
    }

    fn input(&self, input: FieldInput) -> Column {
        match input {
            FieldInput::Position => Column::Vector(self.positions().to_vec()),
            FieldInput::Normal => Column::Vector(self.normals().to_vec()),
            FieldInput::Index => Column::Scalar((0..self.len).map(|i| i as f32).collect()),
            FieldInput::Id => Column::Scalar(match &self.domain {
                Domain::Points(points) if points.ids.len() == points.positions.len() => {
                    points.ids.iter().map(|&id| id as f32).collect()
                }
                Domain::Instances(instances) => {
                    instances.instances.iter().map(|i| i.id as f32).collect()
                }
                _ => (0..self.len).map(|i| i as f32).collect(),
            }),
            FieldInput::Rotation => Column::Vector(match &self.domain {
                Domain::Points(points) if points.rotations.len() == points.positions.len() => {
                    points.rotations.clone()
                }
                Domain::Instances(instances) => instances
                    .instances
                    .iter()
                    .map(|i| {
                        let (_, rotation, _) = i.transform.to_scale_rotation_translation();
                        euler_degrees(rotation)
                    })
                    .collect(),
                _ => vec![Vec3::ZERO; self.len],
            }),
        }
    }

    /// Evaluate `field` on every element.
    fn eval(&self, field: &Field) -> Column {
        let n = self.len;
        match &*field.0 {
            Expr::Scalar(v) => Column::Scalar(vec![*v; n]),
            Expr::Vector(v) => Column::Vector(vec![*v; n]),
            Expr::Input(input) => self.input(*input),
            Expr::Mean(f) => Column::Scalar(self.scalar_column(f)),
            Expr::Splat(f) => Column::Vector(self.vector_column(f)),
            Expr::Component(f, axis) => {
                Column::Scalar(self.vector_column(f).iter().map(|v| v[*axis]).collect())
            }
            Expr::Combine([x, y, z]) => {
                let (x, y, z) = (
                    self.scalar_column(x),
                    self.scalar_column(y),
                    self.scalar_column(z),
                );
                Column::Vector((0..n).map(|i| Vec3::new(x[i], y[i], z[i])).collect())
            }
            Expr::Math { op, clamp, args } => {
                let [a, b, c] = args.each_ref().map(|f| self.scalar_column(f));
                Column::Scalar(
                    (0..n)
                        .map(|i| {
                            let v = finite(math(*op, a[i], b[i], c[i]));
                            if *clamp { v.clamp(0.0, 1.0) } else { v }
                        })
                        .collect(),
                )
            }
            Expr::VectorMath { op, args, scalar } => {
                let (a, b) = (self.vector_column(&args[0]), self.vector_column(&args[1]));
                let s = self.scalar_column(&args[2]);
                let values = (0..n).map(|i| vector_math(*op, a[i], b[i], s[i]));
                if *scalar {
                    Column::Scalar(values.map(|v| finite(v.x)).collect())
                } else {
                    Column::Vector(values.map(finite_vector).collect())
                }
            }
            Expr::Compare { op, ty, args } => {
                let epsilon = self.scalar_column(&args[2]);
                let result: Vec<f32> = if *ty == CompareType::Vector {
                    let (a, b) = (self.vector_column(&args[0]), self.vector_column(&args[1]));
                    (0..n)
                        .map(|i| f32::from(compare_vector(*op, a[i], b[i], epsilon[i])))
                        .collect()
                } else {
                    let (mut a, mut b) =
                        (self.scalar_column(&args[0]), self.scalar_column(&args[1]));
                    if *ty == CompareType::Integer {
                        a.iter_mut()
                            .chain(b.iter_mut())
                            .for_each(|v| *v = v.trunc());
                    }
                    (0..n)
                        .map(|i| f32::from(compare(*op, a[i], b[i], epsilon[i])))
                        .collect()
                };
                Column::Scalar(result)
            }
            Expr::Random { ty, args } => self.random(*ty, args),
            Expr::Noise {
                texture,
                vector,
                color,
            } => {
                let points = self.vector_column(vector);
                if *color {
                    let samplers: Vec<NoiseTexture> = (1..=3)
                        .map(|seed| NoiseTexture {
                            seed,
                            ..texture.clone()
                        })
                        .collect();
                    let samplers: Vec<_> = samplers.iter().map(NoiseTexture::sampler).collect();
                    Column::Vector(
                        points
                            .iter()
                            .map(|&p| {
                                Vec3::new(
                                    samplers[0].sample(p),
                                    samplers[1].sample(p),
                                    samplers[2].sample(p),
                                )
                            })
                            .collect(),
                    )
                } else {
                    let sampler = texture.sampler();
                    Column::Scalar(points.iter().map(|&p| finite(sampler.sample(p))).collect())
                }
            }
            Expr::MapRange { mode, clamp, args } => {
                let [v, a, b, c, d, steps] = args.each_ref().map(|f| self.scalar_column(f));
                Column::Scalar(
                    (0..n)
                        .map(|i| map_range(*mode, *clamp, v[i], a[i], b[i], c[i], d[i], steps[i]))
                        .collect(),
                )
            }
        }
    }

    fn random(&self, ty: RandomType, args: &[Field; 5]) -> Column {
        let ids = self.scalar_column(&args[3]);
        let seeds = self.scalar_column(&args[4]);
        let key = |i: usize, channel: u32| {
            unit(hash3(ids[i] as i64 as u32, seeds[i] as i64 as u32, channel))
        };
        let n = self.len;
        match ty {
            RandomType::Vector => {
                let (min, max) = (self.vector_column(&args[0]), self.vector_column(&args[1]));
                Column::Vector(
                    (0..n)
                        .map(|i| {
                            let r = Vec3::new(key(i, 0), key(i, 1), key(i, 2));
                            min[i] + (max[i] - min[i]) * r
                        })
                        .collect(),
                )
            }
            RandomType::Float => {
                let (min, max) = (self.scalar_column(&args[0]), self.scalar_column(&args[1]));
                Column::Scalar(
                    (0..n)
                        .map(|i| min[i] + (max[i] - min[i]) * key(i, 0))
                        .collect(),
                )
            }
            RandomType::Integer => {
                let (min, max) = (self.scalar_column(&args[0]), self.scalar_column(&args[1]));
                Column::Scalar(
                    (0..n)
                        .map(|i| {
                            let (lo, hi) = (min[i].trunc(), max[i].trunc());
                            if hi <= lo {
                                return lo;
                            }
                            (lo + ((hi - lo + 1.0) * key(i, 0)).floor()).min(hi)
                        })
                        .collect(),
                )
            }
            RandomType::Boolean => {
                let probability = self.scalar_column(&args[2]);
                Column::Scalar(
                    (0..n)
                        .map(|i| f32::from(key(i, 0) < probability[i]))
                        .collect(),
                )
            }
        }
    }
}

fn finite(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}
fn finite_vector(v: Vec3) -> Vec3 {
    Vec3::new(finite(v.x), finite(v.y), finite(v.z))
}

fn compare(op: CompareOp, a: f32, b: f32, epsilon: f32) -> bool {
    match op {
        CompareOp::LessThan => a < b,
        CompareOp::LessEqual => a <= b,
        CompareOp::GreaterThan => a > b,
        CompareOp::GreaterEqual => a >= b,
        CompareOp::Equal => (a - b).abs() <= epsilon,
        CompareOp::NotEqual => (a - b).abs() > epsilon,
    }
}

/// Element-wise: every component must satisfy the comparison (Blender's
/// "Element-Wise" mode).
fn compare_vector(op: CompareOp, a: Vec3, b: Vec3, epsilon: f32) -> bool {
    match op {
        CompareOp::NotEqual => (0..3).any(|k| compare(op, a[k], b[k], epsilon)),
        _ => (0..3).all(|k| compare(op, a[k], b[k], epsilon)),
    }
}

#[allow(clippy::too_many_arguments)]
fn map_range(
    mode: MapRangeMode,
    clamp: bool,
    v: f32,
    a: f32,
    b: f32,
    c: f32,
    d: f32,
    steps: f32,
) -> f32 {
    let mut f = if b != a { (v - a) / (b - a) } else { 0.0 };
    match mode {
        MapRangeMode::Linear => {}
        MapRangeMode::Stepped => {
            f = if steps > 0.0 {
                (f * (steps + 1.0)).floor() / steps
            } else {
                0.0
            };
        }
        MapRangeMode::Smoothstep => {
            f = f.clamp(0.0, 1.0);
            f = f * f * (3.0 - 2.0 * f);
        }
    }
    let mut r = c + f * (d - c);
    if clamp && mode != MapRangeMode::Smoothstep {
        r = r.clamp(c.min(d), c.max(d));
    }
    finite(r)
}

/// A well-mixed hash of three integers.
pub fn hash3(a: u32, b: u32, c: u32) -> u32 {
    hash_u32(a ^ hash_u32(b.wrapping_add(0x9e37_79b9) ^ hash_u32(c.wrapping_add(0x85eb_ca6b))))
}

/// A hash mapped to `[0, 1)`.
pub fn unit(hash: u32) -> f32 {
    (hash >> 8) as f32 * (1.0 / 16_777_216.0)
}

/// XYZ Euler angles in degrees, the convention of every rotation socket.
pub fn euler_degrees(rotation: Quat) -> Vec3 {
    let (x, y, z) = rotation.to_euler(EulerRot::XYZ);
    Vec3::new(x.to_degrees(), y.to_degrees(), z.to_degrees())
}

/// The rotation of XYZ Euler angles in degrees.
pub fn rotation_from_degrees(degrees: Vec3) -> Quat {
    Quat::from_euler(
        EulerRot::XYZ,
        degrees.x.to_radians(),
        degrees.y.to_radians(),
        degrees.z.to_radians(),
    )
}

/// A noise texture with Blender's Noise Texture parameters: `scale` is a
/// frequency, `detail` the number of extra octaves and `roughness` the
/// gain between them.
pub fn noise_texture(scale: f32, detail: f32, roughness: f32, lacunarity: f32) -> NoiseTexture {
    let scale = if scale.is_finite() { scale } else { 1.0 };
    NoiseTexture {
        kind: NoiseKind::Fbm,
        size: (1.0 / scale.abs().max(1.0e-6)).clamp(1.0e-4, 1.0e6),
        octaves: (finite(detail).clamp(0.0, 15.0) as u32) + 1,
        lacunarity: finite(lacunarity).clamp(1.0, 16.0),
        gain: finite(roughness).clamp(0.0, 1.0),
        seed: 0,
        offset: Vec3::ZERO,
    }
}
