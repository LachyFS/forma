//! Geometry and scene data shared by the native editor and renderer.
//! Coordinates are right handed, +Y is up, and material colors are linear RGB.
//!
//! The crate builds for the browser (`wasm32-unknown-unknown`). There is no
//! filesystem there, so path-based I/O (`Scene::save`/`load`, OBJ, STL and
//! glTF import and export by path) is compiled out on that target; the
//! byte-based forms (`Scene::to_bytes`/`from_bytes`, `import_obj_bytes`,
//! `export_stl_bytes`, `import_gltf_bytes` and so on) work everywhere and
//! produce exactly the bytes the path-based forms write.

pub mod animation;
pub mod attributes;
mod bevel;
mod boolean;
mod builder;
mod camera;
mod decimate;
mod dissolve;
mod edit;
pub mod expression;
mod extrude_ops;
mod fill_ops;
pub mod geometry_nodes;
mod gltf;
mod history;
mod knife;
pub mod lighting;
mod loop_ops;
mod material;
mod material_slots;
mod merge_ops;
mod mesh;
mod mesh_tools;
mod misc_ops;
pub mod modifiers;
mod obj;
mod object_mesh_ops;
mod object_ops;
pub mod ops;
pub mod params;
mod part;
pub mod print_check;
mod print_mesh;
mod proportional;
mod remesh;
mod render_settings;
mod scene;
mod scene_modifiers;
mod scene_parameters;
pub mod sculpt;
mod section;
mod select_ops;
mod selection;
pub mod shader_code;
pub mod shader_graph;
mod shared_mesh;
mod sketch;
mod smooth;
mod spin;
mod stl;
pub mod studio;
mod surface_query;
pub mod threemf;
mod topology;
pub mod units;
mod uv;
mod weld;
pub use animation::{Action, Animation, Easing, FCurve, HandleType, Interpolation, Keyframe};
pub use attributes::{
    MAX_MATERIAL_SLOTS, MeshAttributes, UvMap, WeightLayer, decode_normal, edge_key, encode_normal,
};
pub use bevel::{BevelAffect, BevelMiter, BevelOptions, BevelWidthMode, MAX_BEVEL_SEGMENTS};
pub use boolean::{BooleanOperation, BooleanOptions, EmptyResult};
pub use builder::{CornerSource, MeshBuilder, mean_value_weights};
pub use decimate::{DecimateAxis, DecimateOptions};
pub use expression::{ExprError, Expression, Quantity};
pub use extrude_ops::{ExtrudeAlongNormalsOptions, InsetOptions, MAX_EVEN_OFFSET_SCALE};
pub use fill_ops::{FillHolesOptions, GridFillOptions};
pub use loop_ops::{BridgeConnect, BridgeOptions, LoopCutOptions, LoopCutPreview};
pub use params::{Parameter, ParameterKind, Parameters};
pub use part::{
    BaseBody, BaseBodyFeature, CapEnd, ChamferFeature, CombineFeature, EdgeRef, EdgeShape,
    ExtrudeExtent, ExtrudeFeature, FaceRef, Feature, FeatureField, FeatureGeometry, FeatureIssue,
    FeatureKind, FeatureOperation, FeaturesGeometry, FieldKey, FilletFeature, HoleExtent,
    HoleFeature, HolePositions, HoleStyle, HoleTip, KERNEL_VERSION, MAX_FEATURE_REFERENCES,
    MAX_PART_FEATURES, MAX_PART_LENGTH, MAX_PART_STEP_BYTES, MAX_PATTERN_COPIES, MAX_PATTERN_COUNT,
    MAX_REPEATED_FEATURES, MAX_TOOL_DEPTH, MIN_PART_LENGTH, MISSING_FEATURE, MirrorFeature,
    PartData, PartEvaluation, PatternAxis, PatternFeature, PatternLayout, Placement, PlaneDef,
    PlaneFeature, PlaneRef, PrimitiveFeature, PrimitiveShape, PushPullFeature, RepeatTarget,
    RevolveFeature, ShellFeature, TessellationQuality, ToolBody, all_features, fields,
    remap_feature_ids, renumber_features,
};
pub use proportional::ProportionalFalloff;
pub use remesh::VoxelRemeshOptions;
pub use scene_parameters::{FormulaIssue, FormulaSource, ParameterReport};
pub use section::SectionView;
pub use select_ops::{
    PathMetric, SelectLinkedOptions, SelectNonManifoldOptions, SelectSimilarOptions,
    ShortestPathOptions, SimilarCompare, SimilarKind,
};
pub use selection::{MeshSelection, SelectMode};
pub use shared_mesh::SharedMesh;
pub use sketch::constraints::{
    ConstraintKind, CurveRef, DimensionKind, FaceSupport, FixedTarget, MAX_SKETCH_CONSTRAINTS,
    MAX_SKETCH_DIMENSIONS, PointRef, Projection, ProjectionSource, SketchConstraint,
    SketchDimension, SketchId, SketchPoint,
};
pub use sketch::{
    MAX_SKETCH_COORDINATE, MAX_SKETCH_ENTITIES, Profile, ProfileLoop, SKETCH_JOIN_TOLERANCE,
    SKETCH_TOLERANCE, Sketch, SketchCurve, SketchEntity, SketchPlane, TrimPiece,
};
pub use smooth::{LaplacianSmoothOptions, MAX_SMOOTH_ITERATIONS, SmoothVerticesOptions};
pub use spin::{MAX_SCREW_TURNS, MAX_SPIN_STEPS, MAX_SWEEP_STEPS, ScrewOptions, SpinOptions};
pub use surface_query::{InstanceTree, MeshTree, SurfaceQuery, TreeHit};
pub use threemf::{ThreeMfExport, ThreeMfOptions};
pub use topology::{FxHashMap, FxHasher, MeshTopology};
pub use units::{LengthUnit, Units};
pub use uv::{
    ChartReport, ChartSolver, CubeProjectOptions, PackOptions, ProjectionAxis, SmartProjectOptions,
    UnwrapMethod, UnwrapOptions, UnwrapReport, WrapProjectOptions,
};
pub use weld::WeldMap;

pub use dissolve::{
    DissolveEdgesOptions, DissolveFacesOptions, DissolveReport, DissolveVerticesOptions,
    LimitedDissolveOptions,
};
pub use knife::{BisectOptions, KnifeOptions};
pub use merge_ops::MergeMode;
pub use misc_ops::{Axis, MirrorOptions, PokeCenter, PokeOptions};

pub use camera::{Camera, Ray};
pub use edit::MeshElement;
pub use glam::{Mat4, Vec2, Vec3};
pub use history::{History, Restored, VertexDelta};
pub use mesh::{Mesh, Primitive};
pub use modifiers::{
    EvalMode, Modifier, ModifierContext, ModifierIssue, ModifierKind, ObjectResolver,
    StackEvaluation, evaluate_modifier_stack, evaluate_modifiers, evaluate_modifiers_with,
};
pub use object_ops::ApplyTransform;
pub use render_settings::{ImageFormat, RenderOutput, RenderQuality, ViewTransform, WorldSource};
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
pub use scene::atomic_write;
pub use scene::{
    AreaShape, CameraData, CameraProjection, Collection, DenoiseQuality, DenoiseSettings, Hit,
    Light, LightKind, MAX_SCENE_PARTS, MaterialData, MeshData, MeshInstance, Object, ObjectData,
    Pass, RenderPreferences, Scene, Transform, World,
};

pub use gltf::{GltfExport, GltfExportOptions, GltfImport};
pub use material::{
    DEFAULT_SHADER_CODE, DEFAULT_WGSL_CODE, MAX_EMISSION_LUMINANCE, MAX_SCENE_TEXTURE_BYTES,
    MAX_SHADER_BYTES, MAX_TEXTURE_PIXELS, Material, MaterialPreset, ShaderKind, ShaderLanguage,
    TextureImage, TextureMapping, TextureSlot,
};
