//! The geometry node types: sockets, settings, categories and search words.
//!
//! Socket names are stable snake_case identifiers (scripts and the CLI use
//! them); labels follow Blender. Rotations are XYZ Euler angles in degrees
//! and +Y is up, as everywhere in Supersolid.
use crate::shader_graph::{
    Category, Coord, Fallback, GraphInput, GraphKind, MapRangeMode, MathOp, SocketDef, SocketType,
    Value, VectorOp,
};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;

macro_rules! choice_enum {
    ($(#[$meta:meta])* $name:ident { $($variant:ident => $label:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name {
            #[default]
            $($variant),+
        }
        impl $name {
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];
            pub fn label(self) -> &'static str {
                match self { $(Self::$variant => $label),+ }
            }
            pub fn index(self) -> usize {
                Self::ALL.iter().position(|v| *v == self).unwrap_or(0)
            }
            fn pick(index: usize, current: Self) -> Self {
                Self::ALL.get(index).copied().unwrap_or(current)
            }
            fn labels() -> Vec<&'static str> {
                Self::ALL.iter().map(|v| v.label()).collect()
            }
        }
    };
}

choice_enum!(
    /// How Compare relates its inputs.
    CompareOp {
        LessThan => "Less than",
        LessEqual => "Less than or equal",
        GreaterThan => "Greater than",
        GreaterEqual => "Greater than or equal",
        Equal => "Equal",
        NotEqual => "Not equal",
    }
);
choice_enum!(
    /// What Compare compares. Vectors compare element-wise.
    CompareType { Float => "Float", Integer => "Integer", Vector => "Vector" }
);
choice_enum!(
    /// What Random Value produces.
    RandomType { Float => "Float", Integer => "Integer", Vector => "Vector", Boolean => "Boolean" }
);
choice_enum!(
    /// How cylinder and cone caps are filled.
    FillType { NGon => "N-Gon", TriangleFan => "Triangle fan", None => "None" }
);
choice_enum!(
    /// Whether Mesh Line's second vector is the step or the last point.
    LineMode { Offset => "Offset", EndPoints => "End points" }
);
choice_enum!(
    /// What Delete Geometry's selection is evaluated on.
    DeleteDomain { Point => "Point", Face => "Face", Instance => "Instance" }
);
choice_enum!(
    /// Merge by Distance: any close points, or only the ends of short edges.
    MergeMode { All => "All", Connected => "Connected" }
);
choice_enum!(
    /// How Distribute Points on Faces scatters.
    DistributeMethod { Random => "Random", Poisson => "Poisson disk" }
);
choice_enum!(
    /// Object Info geometry: in the other object's own space, or placed
    /// where it sits relative to this object.
    TransformSpace { Original => "Original", Relative => "Relative" }
);

/// A geometry node type with its settings. Serialized with a `type` tag:
/// `{"type": "math", "operation": "multiply"}`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum GeoNodeKind {
    GroupInput,
    GroupOutput,
    Value,
    Integer,
    Vector,
    Boolean,
    Math {
        #[serde(default)]
        operation: MathOp,
        #[serde(default)]
        clamp: bool,
    },
    VectorMath {
        #[serde(default)]
        operation: VectorOp,
    },
    Compare {
        #[serde(default)]
        operation: CompareOp,
        #[serde(default)]
        data_type: CompareType,
    },
    RandomValue {
        #[serde(default)]
        data_type: RandomType,
    },
    NoiseTexture,
    CombineXyz,
    SeparateXyz,
    MapRange {
        #[serde(default)]
        mode: MapRangeMode,
        #[serde(default = "yes")]
        clamp: bool,
    },
    Position,
    Normal,
    Index,
    Id,
    MeshCube,
    UvSphere,
    IcoSphere,
    Cylinder {
        #[serde(default)]
        fill: FillType,
    },
    Cone {
        #[serde(default)]
        fill: FillType,
    },
    Grid,
    MeshLine {
        #[serde(default)]
        mode: LineMode,
    },
    TransformGeometry,
    JoinGeometry,
    SetPosition,
    DeleteGeometry {
        #[serde(default)]
        domain: DeleteDomain,
    },
    /// Assigns the selected faces to the slot that holds `material` on the
    /// object being modified.
    SetMaterial {
        /// The material (data-block id) the faces take.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        material: Option<u64>,
    },
    MergeByDistance {
        #[serde(default)]
        mode: MergeMode,
    },
    SubdivisionSurface,
    ExtrudeMesh,
    DistributePointsOnFaces {
        #[serde(default)]
        method: DistributeMethod,
    },
    InstanceOnPoints,
    RealizeInstances,
    ObjectInfo {
        /// The object whose evaluated mesh this node reads.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        object: Option<u64>,
        #[serde(default)]
        space: TransformSpace,
    },
}

fn yes() -> bool {
    true
}

const fn def(
    name: &'static str,
    label: &'static str,
    ty: SocketType,
    fallback: Fallback,
    min: f32,
    max: f32,
) -> SocketDef {
    SocketDef {
        name,
        label,
        ty,
        fallback,
        min,
        max,
        group: None,
    }
}
const fn float(name: &'static str, label: &'static str, v: f32, min: f32, max: f32) -> SocketDef {
    def(
        name,
        label,
        SocketType::Float,
        Fallback::Value(Value::Float(v)),
        min,
        max,
    )
}
const fn int(name: &'static str, label: &'static str, v: f32, min: f32, max: f32) -> SocketDef {
    def(
        name,
        label,
        SocketType::Integer,
        Fallback::Value(Value::Float(v)),
        min,
        max,
    )
}
const fn boolean(name: &'static str, label: &'static str, v: bool) -> SocketDef {
    def(
        name,
        label,
        SocketType::Boolean,
        Fallback::Value(Value::Float(if v { 1.0 } else { 0.0 })),
        0.0,
        1.0,
    )
}
const fn vector(name: &'static str, label: &'static str, v: [f32; 3]) -> SocketDef {
    def(
        name,
        label,
        SocketType::Vector,
        Fallback::Value(Value::Vec3(v)),
        -1.0e4,
        1.0e4,
    )
}
const fn implicit(name: &'static str, label: &'static str, ty: SocketType, c: Coord) -> SocketDef {
    def(name, label, ty, Fallback::Coord(c), 0.0, 0.0)
}
const fn geometry(name: &'static str, label: &'static str) -> SocketDef {
    def(name, label, SocketType::Geometry, Fallback::None, 0.0, 0.0)
}
const fn out(name: &'static str, label: &'static str, ty: SocketType) -> SocketDef {
    def(name, label, ty, Fallback::None, 0.0, 0.0)
}

use SocketType::{Boolean as B, Color as C, Float as F, Integer as I, Vector as V};

/// Largest count an integer input of a primitive takes.
pub const MAX_RESOLUTION: f32 = 100_000.0;
const BIG: f32 = 1.0e4;

const GEOMETRY_IN: &[SocketDef] = &[geometry("geometry", "Geometry")];
const GEOMETRY_OUT: &[SocketDef] = &[out("geometry", "Geometry", SocketType::Geometry)];
const MESH_OUT: &[SocketDef] = &[out("mesh", "Mesh", SocketType::Geometry)];
const VALUE_IN: &[SocketDef] = &[float("value", "Value", 0.5, -BIG, BIG)];
const VALUE_OUT: &[SocketDef] = &[out("value", "Value", F)];
const INTEGER_IN: &[SocketDef] = &[int("integer", "Integer", 0.0, -1.0e6, 1.0e6)];
const INTEGER_OUT: &[SocketDef] = &[out("integer", "Integer", I)];
const VECTOR_IN: &[SocketDef] = &[vector("vector", "Vector", [0.0; 3])];
const VECTOR_OUT: &[SocketDef] = &[out("vector", "Vector", V)];
const BOOLEAN_IN: &[SocketDef] = &[boolean("boolean", "Boolean", false)];
const BOOLEAN_OUT: &[SocketDef] = &[out("boolean", "Boolean", B)];
const MATH_IN: &[SocketDef] = &[
    float("a", "Value", 0.5, -BIG, BIG),
    float("b", "Value", 0.5, -BIG, BIG),
    float("c", "Value", 0.5, -BIG, BIG),
];
const VMATH_IN: &[SocketDef] = &[
    vector("a", "Vector", [0.0; 3]),
    vector("b", "Vector", [0.0; 3]),
    float("scale", "Scale", 1.0, -BIG, BIG),
];
const VMATH_OUT: &[SocketDef] = &[out("vector", "Vector", V), out("value", "Value", F)];
const COMPARE_IN: &[SocketDef] = &[
    float("a", "A", 0.0, -BIG, BIG),
    float("b", "B", 0.0, -BIG, BIG),
    vector("a_vector", "A", [0.0; 3]),
    vector("b_vector", "B", [0.0; 3]),
    float("epsilon", "Epsilon", 0.001, 0.0, BIG),
];
const COMPARE_OUT: &[SocketDef] = &[out("result", "Result", B)];
const RANDOM_IN: &[SocketDef] = &[
    float("min", "Min", 0.0, -BIG, BIG),
    float("max", "Max", 1.0, -BIG, BIG),
    vector("min_vector", "Min", [0.0; 3]),
    vector("max_vector", "Max", [1.0; 3]),
    int("min_integer", "Min", 0.0, -1.0e6, 1.0e6),
    int("max_integer", "Max", 100.0, -1.0e6, 1.0e6),
    float("probability", "Probability", 0.5, 0.0, 1.0),
    implicit("id", "ID", I, Coord::Id),
    int("seed", "Seed", 0.0, -1.0e6, 1.0e6),
];
const RANDOM_OUT: &[SocketDef] = &[
    out("value", "Value", F),
    out("vector", "Value", V),
    out("integer", "Value", I),
    out("boolean", "Value", B),
];
const NOISE_IN: &[SocketDef] = &[
    implicit("vector", "Vector", V, Coord::Position),
    float("scale", "Scale", 5.0, 0.0, 1000.0),
    float("detail", "Detail", 2.0, 0.0, 15.0),
    float("roughness", "Roughness", 0.5, 0.0, 1.0),
    float("lacunarity", "Lacunarity", 2.0, 1.0, 16.0),
];
const NOISE_OUT: &[SocketDef] = &[out("fac", "Fac", F), out("color", "Color", C)];
const COMBINE_IN: &[SocketDef] = &[
    float("x", "X", 0.0, -BIG, BIG),
    float("y", "Y", 0.0, -BIG, BIG),
    float("z", "Z", 0.0, -BIG, BIG),
];
const XYZ_OUT: &[SocketDef] = &[out("x", "X", F), out("y", "Y", F), out("z", "Z", F)];
const MAP_RANGE_IN: &[SocketDef] = &[
    float("value", "Value", 1.0, -BIG, BIG),
    float("from_min", "From min", 0.0, -BIG, BIG),
    float("from_max", "From max", 1.0, -BIG, BIG),
    float("to_min", "To min", 0.0, -BIG, BIG),
    float("to_max", "To max", 1.0, -BIG, BIG),
    float("steps", "Steps", 4.0, 1.0, 1000.0),
];
const RESULT_OUT: &[SocketDef] = &[out("result", "Result", F)];
const POSITION_OUT: &[SocketDef] = &[out("position", "Position", V)];
const NORMAL_OUT: &[SocketDef] = &[out("normal", "Normal", V)];
const INDEX_OUT: &[SocketDef] = &[out("index", "Index", I)];
const ID_OUT: &[SocketDef] = &[out("id", "ID", I)];
const CUBE_IN: &[SocketDef] = &[
    vector("size", "Size", [1.0; 3]),
    int("vertices_x", "Vertices X", 2.0, 2.0, 1000.0),
    int("vertices_y", "Vertices Y", 2.0, 2.0, 1000.0),
    int("vertices_z", "Vertices Z", 2.0, 2.0, 1000.0),
];
const UV_SPHERE_IN: &[SocketDef] = &[
    int("segments", "Segments", 32.0, 3.0, 1024.0),
    int("rings", "Rings", 16.0, 2.0, 1024.0),
    float("radius", "Radius", 1.0, 0.0, BIG),
];
const ICO_SPHERE_IN: &[SocketDef] = &[
    float("radius", "Radius", 1.0, 0.0, BIG),
    int("subdivisions", "Subdivisions", 1.0, 1.0, 8.0),
];
const CYLINDER_IN: &[SocketDef] = &[
    int("vertices", "Vertices", 32.0, 3.0, 4096.0),
    int("side_segments", "Side segments", 1.0, 1.0, 1000.0),
    int("fill_segments", "Fill segments", 1.0, 1.0, 1000.0),
    float("radius", "Radius", 1.0, 0.0, BIG),
    float("depth", "Depth", 2.0, 0.0, BIG),
];
const CONE_IN: &[SocketDef] = &[
    int("vertices", "Vertices", 32.0, 3.0, 4096.0),
    int("side_segments", "Side segments", 1.0, 1.0, 1000.0),
    int("fill_segments", "Fill segments", 1.0, 1.0, 1000.0),
    float("radius_top", "Radius top", 0.0, 0.0, BIG),
    float("radius_bottom", "Radius bottom", 1.0, 0.0, BIG),
    float("depth", "Depth", 2.0, 0.0, BIG),
];
const GRID_IN: &[SocketDef] = &[
    float("size_x", "Size X", 1.0, 0.0, BIG),
    float("size_y", "Size Y", 1.0, 0.0, BIG),
    int("vertices_x", "Vertices X", 3.0, 1.0, 10_000.0),
    int("vertices_y", "Vertices Y", 3.0, 1.0, 10_000.0),
];
const LINE_IN: &[SocketDef] = &[
    int("count", "Count", 10.0, 1.0, MAX_RESOLUTION),
    vector("start", "Start location", [0.0; 3]),
    vector("offset", "Offset", [0.0, 1.0, 0.0]),
    vector("end", "End location", [0.0, 1.0, 0.0]),
];
const TRANSFORM_IN: &[SocketDef] = &[
    geometry("geometry", "Geometry"),
    vector("translation", "Translation", [0.0; 3]),
    vector("rotation", "Rotation °", [0.0; 3]),
    vector("scale", "Scale", [1.0; 3]),
];
const SET_POSITION_IN: &[SocketDef] = &[
    geometry("geometry", "Geometry"),
    boolean("selection", "Selection", true),
    implicit("position", "Position", V, Coord::Position),
    vector("offset", "Offset", [0.0; 3]),
];
const SELECTION_IN: &[SocketDef] = &[
    geometry("geometry", "Geometry"),
    boolean("selection", "Selection", true),
];
const MERGE_IN: &[SocketDef] = &[
    geometry("geometry", "Geometry"),
    boolean("selection", "Selection", true),
    float("distance", "Distance", 0.001, 0.0, BIG),
];
const SUBDIVIDE_IN: &[SocketDef] = &[
    geometry("mesh", "Mesh"),
    int("level", "Level", 1.0, 0.0, 6.0),
];
const EXTRUDE_IN: &[SocketDef] = &[
    geometry("mesh", "Mesh"),
    boolean("selection", "Selection", true),
    implicit("offset", "Offset", V, Coord::Normal),
    float("offset_scale", "Offset scale", 1.0, -BIG, BIG),
    boolean("individual", "Individual", true),
];
const DISTRIBUTE_IN: &[SocketDef] = &[
    geometry("mesh", "Mesh"),
    boolean("selection", "Selection", true),
    float("distance_min", "Distance min", 0.0, 0.0, BIG),
    float("density_max", "Density max", 10.0, 0.0, 1.0e6),
    float("density", "Density", 10.0, 0.0, 1.0e6),
    float("density_factor", "Density factor", 1.0, 0.0, 1.0),
    int("seed", "Seed", 0.0, -1.0e6, 1.0e6),
];
const DISTRIBUTE_OUT: &[SocketDef] = &[
    out("points", "Points", SocketType::Geometry),
    out("normal", "Normal", V),
    out("rotation", "Rotation °", V),
];
const INSTANCE_IN: &[SocketDef] = &[
    geometry("points", "Points"),
    boolean("selection", "Selection", true),
    geometry("instance", "Instance"),
    vector("rotation", "Rotation °", [0.0; 3]),
    vector("scale", "Scale", [1.0; 3]),
    boolean("align_to_normal", "Align to normal", false),
];
const INSTANCES_OUT: &[SocketDef] = &[out("instances", "Instances", SocketType::Geometry)];
const OBJECT_INFO_OUT: &[SocketDef] = &[
    out("location", "Location", V),
    out("rotation", "Rotation °", V),
    out("scale", "Scale", V),
    out("geometry", "Geometry", SocketType::Geometry),
];

impl GeoNodeKind {
    /// Look a node type up by its identifier (`"uv_sphere"`), with
    /// default settings.
    pub fn from_id(id: &str) -> Option<Self> {
        let id = id.trim().to_lowercase().replace(['-', ' '], "_");
        <Self as GraphKind>::catalog()
            .into_iter()
            .chain([Self::GroupInput, Self::GroupOutput])
            .find(|kind| kind.id() == id)
    }

    /// Whether the node computes geometry (as opposed to a field).
    pub fn is_geometry_node(&self) -> bool {
        <Self as GraphKind>::inputs(self)
            .iter()
            .any(|d| d.ty == SocketType::Geometry)
            || matches!(
                self,
                Self::MeshCube
                    | Self::UvSphere
                    | Self::IcoSphere
                    | Self::Cylinder { .. }
                    | Self::Cone { .. }
                    | Self::Grid
                    | Self::MeshLine { .. }
                    | Self::ObjectInfo { .. }
            )
    }
}

impl GraphKind for GeoNodeKind {
    fn id(&self) -> &'static str {
        match self {
            Self::GroupInput => "group_input",
            Self::GroupOutput => "group_output",
            Self::Value => "value",
            Self::Integer => "integer",
            Self::Vector => "vector",
            Self::Boolean => "boolean",
            Self::Math { .. } => "math",
            Self::VectorMath { .. } => "vector_math",
            Self::Compare { .. } => "compare",
            Self::RandomValue { .. } => "random_value",
            Self::NoiseTexture => "noise_texture",
            Self::CombineXyz => "combine_xyz",
            Self::SeparateXyz => "separate_xyz",
            Self::MapRange { .. } => "map_range",
            Self::Position => "position",
            Self::Normal => "normal",
            Self::Index => "index",
            Self::Id => "id",
            Self::MeshCube => "mesh_cube",
            Self::UvSphere => "uv_sphere",
            Self::IcoSphere => "ico_sphere",
            Self::Cylinder { .. } => "cylinder",
            Self::Cone { .. } => "cone",
            Self::Grid => "grid",
            Self::MeshLine { .. } => "mesh_line",
            Self::TransformGeometry => "transform_geometry",
            Self::JoinGeometry => "join_geometry",
            Self::SetPosition => "set_position",
            Self::DeleteGeometry { .. } => "delete_geometry",
            Self::SetMaterial { .. } => "set_material",
            Self::MergeByDistance { .. } => "merge_by_distance",
            Self::SubdivisionSurface => "subdivision_surface",
            Self::ExtrudeMesh => "extrude_mesh",
            Self::DistributePointsOnFaces { .. } => "distribute_points_on_faces",
            Self::InstanceOnPoints => "instance_on_points",
            Self::RealizeInstances => "realize_instances",
            Self::ObjectInfo { .. } => "object_info",
        }
    }

    fn label(&self) -> &'static str {
        match self {
            Self::GroupInput => "Group input",
            Self::GroupOutput => "Group output",
            Self::Value => "Value",
            Self::Integer => "Integer",
            Self::Vector => "Vector",
            Self::Boolean => "Boolean",
            Self::Math { .. } => "Math",
            Self::VectorMath { .. } => "Vector math",
            Self::Compare { .. } => "Compare",
            Self::RandomValue { .. } => "Random value",
            Self::NoiseTexture => "Noise texture",
            Self::CombineXyz => "Combine XYZ",
            Self::SeparateXyz => "Separate XYZ",
            Self::MapRange { .. } => "Map range",
            Self::Position => "Position",
            Self::Normal => "Normal",
            Self::Index => "Index",
            Self::Id => "ID",
            Self::MeshCube => "Cube",
            Self::UvSphere => "UV sphere",
            Self::IcoSphere => "Ico sphere",
            Self::Cylinder { .. } => "Cylinder",
            Self::Cone { .. } => "Cone",
            Self::Grid => "Grid",
            Self::MeshLine { .. } => "Mesh line",
            Self::TransformGeometry => "Transform geometry",
            Self::JoinGeometry => "Join geometry",
            Self::SetPosition => "Set position",
            Self::DeleteGeometry { .. } => "Delete geometry",
            Self::SetMaterial { .. } => "Set material",
            Self::MergeByDistance { .. } => "Merge by distance",
            Self::SubdivisionSurface => "Subdivision surface",
            Self::ExtrudeMesh => "Extrude mesh",
            Self::DistributePointsOnFaces { .. } => "Distribute points on faces",
            Self::InstanceOnPoints => "Instance on points",
            Self::RealizeInstances => "Realize instances",
            Self::ObjectInfo { .. } => "Object info",
        }
    }

    fn keywords(&self) -> &'static str {
        match self {
            Self::GroupInput => "modifier input exposed parameters",
            Self::GroupOutput => "result output",
            Self::Value => "number float constant",
            Self::Integer => "whole number int count constant",
            Self::Vector => "xyz constant direction",
            Self::Boolean => "true false toggle switch",
            Self::Math { .. } => "add multiply divide power sine clamp",
            Self::VectorMath { .. } => "add scale dot cross normalize length",
            Self::Compare { .. } => "less greater equal threshold test",
            Self::RandomValue { .. } => "noise seed jitter random scatter vary",
            Self::NoiseTexture => "perlin fbm clouds displace",
            Self::CombineXyz | Self::SeparateXyz => "split join xyz components",
            Self::MapRange { .. } => "remap fit range",
            Self::Position => "location coordinates field",
            Self::Normal => "direction facing field",
            Self::Index => "number order field",
            Self::Id => "identifier stable field",
            Self::MeshCube => "box primitive",
            Self::UvSphere => "ball globe primitive",
            Self::IcoSphere => "ball geodesic primitive",
            Self::Cylinder { .. } => "tube pipe primitive",
            Self::Cone { .. } => "spike primitive",
            Self::Grid => "plane floor primitive",
            Self::MeshLine { .. } => "points row primitive",
            Self::TransformGeometry => "move rotate scale translate",
            Self::JoinGeometry => "merge combine append",
            Self::SetPosition => "move offset displace deform",
            Self::DeleteGeometry { .. } => "remove erase mask",
            Self::SetMaterial { .. } => "material slot assign faces colour color",
            Self::MergeByDistance { .. } => "weld remove doubles",
            Self::SubdivisionSurface => "smooth catmull clark subsurf",
            Self::ExtrudeMesh => "extrude push faces",
            Self::DistributePointsOnFaces { .. } => "scatter poisson random points surface",
            Self::InstanceOnPoints => "scatter copy instance points",
            Self::RealizeInstances => "make real bake instances",
            Self::ObjectInfo { .. } => "reference other object mesh",
        }
    }

    fn category(&self) -> Category {
        match self {
            Self::GroupInput
            | Self::Value
            | Self::Integer
            | Self::Vector
            | Self::Boolean
            | Self::Position
            | Self::Normal
            | Self::Index
            | Self::Id
            | Self::ObjectInfo { .. } => Category::Input,
            Self::GroupOutput => Category::Output,
            Self::Math { .. }
            | Self::Compare { .. }
            | Self::RandomValue { .. }
            | Self::MapRange { .. } => Category::Utilities,
            Self::VectorMath { .. } | Self::CombineXyz | Self::SeparateXyz => Category::Vector,
            Self::NoiseTexture => Category::Texture,
            Self::MeshCube
            | Self::UvSphere
            | Self::IcoSphere
            | Self::Cylinder { .. }
            | Self::Cone { .. }
            | Self::Grid
            | Self::MeshLine { .. } => Category::Primitive,
            Self::TransformGeometry
            | Self::JoinGeometry
            | Self::SetPosition
            | Self::DeleteGeometry { .. }
            | Self::SetMaterial { .. }
            | Self::MergeByDistance { .. } => Category::Geometry,
            Self::SubdivisionSurface | Self::ExtrudeMesh => Category::Mesh,
            Self::DistributePointsOnFaces { .. } => Category::Point,
            Self::InstanceOnPoints | Self::RealizeInstances => Category::Instances,
        }
    }

    fn inputs(&self) -> &'static [SocketDef] {
        match self {
            Self::GroupInput
            | Self::Position
            | Self::Normal
            | Self::Index
            | Self::Id
            | Self::ObjectInfo { .. } => &[],
            Self::GroupOutput => GEOMETRY_IN,
            Self::Value => VALUE_IN,
            Self::Integer => INTEGER_IN,
            Self::Vector => VECTOR_IN,
            Self::Boolean => BOOLEAN_IN,
            Self::Math { .. } => MATH_IN,
            Self::VectorMath { .. } => VMATH_IN,
            Self::Compare { .. } => COMPARE_IN,
            Self::RandomValue { .. } => RANDOM_IN,
            Self::NoiseTexture => NOISE_IN,
            Self::CombineXyz => COMBINE_IN,
            Self::SeparateXyz => VECTOR_IN,
            Self::MapRange { .. } => MAP_RANGE_IN,
            Self::MeshCube => CUBE_IN,
            Self::UvSphere => UV_SPHERE_IN,
            Self::IcoSphere => ICO_SPHERE_IN,
            Self::Cylinder { .. } => CYLINDER_IN,
            Self::Cone { .. } => CONE_IN,
            Self::Grid => GRID_IN,
            Self::MeshLine { .. } => LINE_IN,
            Self::TransformGeometry => TRANSFORM_IN,
            Self::JoinGeometry | Self::RealizeInstances => GEOMETRY_IN,
            Self::SetPosition => SET_POSITION_IN,
            Self::DeleteGeometry { .. } | Self::SetMaterial { .. } => SELECTION_IN,
            Self::MergeByDistance { .. } => MERGE_IN,
            Self::SubdivisionSurface => SUBDIVIDE_IN,
            Self::ExtrudeMesh => EXTRUDE_IN,
            Self::DistributePointsOnFaces { .. } => DISTRIBUTE_IN,
            Self::InstanceOnPoints => INSTANCE_IN,
        }
    }

    fn outputs_with(&self, interface: &[GraphInput]) -> Cow<'static, [SocketDef]> {
        Cow::Borrowed(match self {
            Self::GroupInput => {
                let mut outputs = GEOMETRY_OUT.to_vec();
                outputs.extend(
                    interface
                        .iter()
                        .enumerate()
                        .take(crate::shader_graph::MAX_GRAPH_INPUTS)
                        .map(|(index, input)| input.socket(index)),
                );
                return Cow::Owned(outputs);
            }
            Self::GroupOutput => &[],
            Self::Value | Self::Math { .. } => VALUE_OUT,
            Self::Integer => INTEGER_OUT,
            Self::Vector | Self::CombineXyz => VECTOR_OUT,
            Self::Boolean => BOOLEAN_OUT,
            Self::VectorMath { .. } => VMATH_OUT,
            Self::Compare { .. } => COMPARE_OUT,
            Self::RandomValue { .. } => RANDOM_OUT,
            Self::NoiseTexture => NOISE_OUT,
            Self::SeparateXyz => XYZ_OUT,
            Self::MapRange { .. } => RESULT_OUT,
            Self::Position => POSITION_OUT,
            Self::Normal => NORMAL_OUT,
            Self::Index => INDEX_OUT,
            Self::Id => ID_OUT,
            Self::MeshCube
            | Self::UvSphere
            | Self::IcoSphere
            | Self::Cylinder { .. }
            | Self::Cone { .. }
            | Self::Grid
            | Self::MeshLine { .. }
            | Self::SubdivisionSurface
            | Self::ExtrudeMesh => MESH_OUT,
            Self::TransformGeometry
            | Self::JoinGeometry
            | Self::SetPosition
            | Self::DeleteGeometry { .. }
            | Self::SetMaterial { .. }
            | Self::MergeByDistance { .. }
            | Self::RealizeInstances => GEOMETRY_OUT,
            Self::DistributePointsOnFaces { .. } => DISTRIBUTE_OUT,
            Self::InstanceOnPoints => INSTANCES_OUT,
            Self::ObjectInfo { .. } => OBJECT_INFO_OUT,
        })
    }

    fn input_visible(&self, name: &str) -> bool {
        match self {
            Self::Math { operation, .. } => match name {
                "b" => operation.arity() >= 2,
                "c" => operation.arity() >= 3,
                _ => true,
            },
            Self::VectorMath { operation } => match name {
                "b" => operation.arity() >= 2 && *operation != VectorOp::Scale,
                "scale" => *operation == VectorOp::Scale,
                _ => true,
            },
            Self::Compare {
                operation,
                data_type,
            } => match name {
                "a" | "b" => *data_type != CompareType::Vector,
                "a_vector" | "b_vector" => *data_type == CompareType::Vector,
                "epsilon" => matches!(operation, CompareOp::Equal | CompareOp::NotEqual),
                _ => true,
            },
            Self::RandomValue { data_type } => match name {
                "min" | "max" => *data_type == RandomType::Float,
                "min_vector" | "max_vector" => *data_type == RandomType::Vector,
                "min_integer" | "max_integer" => *data_type == RandomType::Integer,
                "probability" => *data_type == RandomType::Boolean,
                _ => true,
            },
            Self::MapRange { mode, .. } => name != "steps" || *mode == MapRangeMode::Stepped,
            Self::MeshLine { mode } => match name {
                "offset" => *mode == LineMode::Offset,
                "end" => *mode == LineMode::EndPoints,
                _ => true,
            },
            Self::DistributePointsOnFaces { method } => match name {
                "distance_min" | "density_max" | "density_factor" => {
                    *method == DistributeMethod::Poisson
                }
                "density" => *method == DistributeMethod::Random,
                _ => true,
            },
            _ => true,
        }
    }

    fn output_visible(&self, name: &str) -> bool {
        match self {
            Self::VectorMath { operation } => (name == "value") == operation.scalar_result(),
            Self::RandomValue { data_type } => match data_type {
                RandomType::Float => name == "value",
                RandomType::Vector => name == "vector",
                RandomType::Integer => name == "integer",
                RandomType::Boolean => name == "boolean",
            },
            _ => true,
        }
    }

    fn compact(&self) -> bool {
        matches!(
            self,
            Self::Value
                | Self::Integer
                | Self::Vector
                | Self::Boolean
                | Self::Position
                | Self::Normal
                | Self::Index
                | Self::Id
                | Self::CombineXyz
                | Self::SeparateXyz
                | Self::Math { .. }
                | Self::GroupOutput
                | Self::JoinGeometry
                | Self::RealizeInstances
        )
    }

    fn options(&self) -> Vec<(&'static str, Vec<&'static str>, usize)> {
        let on_off = |on: bool| ("Clamp", vec!["Off", "On"], usize::from(on));
        match self {
            Self::Math { operation, clamp } => vec![
                (
                    "Operation",
                    MathOp::ALL.iter().map(|o| o.label()).collect(),
                    operation.index(),
                ),
                on_off(*clamp),
            ],
            Self::VectorMath { operation } => vec![(
                "Operation",
                VectorOp::ALL.iter().map(|o| o.label()).collect(),
                operation.index(),
            )],
            Self::Compare {
                operation,
                data_type,
            } => vec![
                ("Type", CompareType::labels(), data_type.index()),
                ("Operation", CompareOp::labels(), operation.index()),
            ],
            Self::RandomValue { data_type } => {
                vec![("Type", RandomType::labels(), data_type.index())]
            }
            Self::MapRange { mode, clamp } => vec![
                (
                    "Interpolation",
                    MapRangeMode::ALL.iter().map(|m| m.label()).collect(),
                    mode.index(),
                ),
                on_off(*clamp),
            ],
            Self::Cylinder { fill } | Self::Cone { fill } => {
                vec![("Fill", FillType::labels(), fill.index())]
            }
            Self::MeshLine { mode } => vec![("Mode", LineMode::labels(), mode.index())],
            Self::DeleteGeometry { domain } => {
                vec![("Domain", DeleteDomain::labels(), domain.index())]
            }
            Self::MergeByDistance { mode } => vec![("Mode", MergeMode::labels(), mode.index())],
            Self::DistributePointsOnFaces { method } => {
                vec![("Method", DistributeMethod::labels(), method.index())]
            }
            Self::ObjectInfo { space, .. } => {
                vec![("Space", TransformSpace::labels(), space.index())]
            }
            _ => Vec::new(),
        }
    }

    fn set_option(&mut self, option: usize, choice: usize) {
        match (self, option) {
            (Self::Math { operation, .. }, 0) => {
                *operation = MathOp::ALL.get(choice).copied().unwrap_or(*operation)
            }
            (Self::VectorMath { operation }, 0) => {
                *operation = VectorOp::ALL.get(choice).copied().unwrap_or(*operation)
            }
            (Self::Compare { data_type, .. }, 0) => {
                *data_type = CompareType::pick(choice, *data_type)
            }
            (Self::Compare { operation, .. }, 1) => {
                *operation = CompareOp::pick(choice, *operation)
            }
            (Self::RandomValue { data_type }, 0) => {
                *data_type = RandomType::pick(choice, *data_type)
            }
            (Self::MapRange { mode, .. }, 0) => {
                *mode = MapRangeMode::ALL.get(choice).copied().unwrap_or(*mode)
            }
            (Self::Math { clamp, .. } | Self::MapRange { clamp, .. }, 1) => *clamp = choice == 1,
            (Self::Cylinder { fill } | Self::Cone { fill }, 0) => {
                *fill = FillType::pick(choice, *fill)
            }
            (Self::MeshLine { mode }, 0) => *mode = LineMode::pick(choice, *mode),
            (Self::DeleteGeometry { domain }, 0) => *domain = DeleteDomain::pick(choice, *domain),
            (Self::MergeByDistance { mode }, 0) => *mode = MergeMode::pick(choice, *mode),
            (Self::DistributePointsOnFaces { method }, 0) => {
                *method = DistributeMethod::pick(choice, *method)
            }
            (Self::ObjectInfo { space, .. }, 0) => *space = TransformSpace::pick(choice, *space),
            _ => {}
        }
    }

    fn multi_input(&self, name: &str) -> bool {
        matches!(self, Self::JoinGeometry) && name == "geometry"
    }

    fn singular(&self) -> bool {
        matches!(self, Self::GroupOutput)
    }

    fn socketless(&self, name: &str) -> bool {
        matches!(
            (self, name),
            (Self::Value, "value")
                | (Self::Integer, "integer")
                | (Self::Vector, "vector")
                | (Self::Boolean, "boolean")
        )
    }

    fn catalog() -> Vec<Self> {
        vec![
            Self::GroupInput,
            Self::Value,
            Self::Integer,
            Self::Vector,
            Self::Boolean,
            Self::Position,
            Self::Normal,
            Self::Index,
            Self::Id,
            Self::ObjectInfo {
                object: None,
                space: TransformSpace::Original,
            },
            Self::MeshCube,
            Self::UvSphere,
            Self::IcoSphere,
            Self::Cylinder {
                fill: FillType::NGon,
            },
            Self::Cone {
                fill: FillType::NGon,
            },
            Self::Grid,
            Self::MeshLine {
                mode: LineMode::Offset,
            },
            Self::TransformGeometry,
            Self::JoinGeometry,
            Self::SetPosition,
            Self::DeleteGeometry {
                domain: DeleteDomain::Point,
            },
            Self::SetMaterial { material: None },
            Self::MergeByDistance {
                mode: MergeMode::All,
            },
            Self::SubdivisionSurface,
            Self::ExtrudeMesh,
            Self::DistributePointsOnFaces {
                method: DistributeMethod::Random,
            },
            Self::InstanceOnPoints,
            Self::RealizeInstances,
            Self::Math {
                operation: MathOp::Add,
                clamp: false,
            },
            Self::VectorMath {
                operation: VectorOp::Add,
            },
            Self::Compare {
                operation: CompareOp::GreaterThan,
                data_type: CompareType::Float,
            },
            Self::RandomValue {
                data_type: RandomType::Float,
            },
            Self::MapRange {
                mode: MapRangeMode::Linear,
                clamp: true,
            },
            Self::CombineXyz,
            Self::SeparateXyz,
            Self::NoiseTexture,
        ]
    }
}
