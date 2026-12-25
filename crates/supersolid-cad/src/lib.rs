//! Supersolid's CAD kernel layer on the [truck] B-rep kernel.
//!
//! The crate turns pure [`supersolid_core::PartData`] feature histories into
//! solids, tessellates them into ordinary Supersolid meshes with per-face groups,
//! converts parts to and from editable meshes, and reads and writes STEP.
//! Kernel calls can panic, abort or hang on hard inputs, so applications run
//! them through [`host::CadHost`], which drives an isolated worker process
//! (`supersolid --cad-worker`) with timeouts and automatic restarts.
//!
//! The crate also builds for the browser (`wasm32-unknown-unknown`), which
//! has no processes or threads. There the same protocol runs in process;
//! [`backend::CadBackend`] is the API both share and
//! [`backend::default_backend`] picks one per target.
//!
//! [truck]: https://github.com/ricosjp/truck
#![forbid(unsafe_code)]

// Blends, holes and shells are built on `analytic` and `brep`, which provide
// for all of them.
#[allow(dead_code)]
mod analytic;
pub mod backend;
mod body;
mod boolean;
#[allow(dead_code)]
mod brep;
mod chamfer;
mod connect;
mod convert;
mod facets;
mod features;
mod geom;
pub mod host;
mod imported;
mod polyhedron;
pub mod preview;
pub mod protocol;
pub mod regions;
mod slide;
mod step;
mod tessellate;
mod trace;
mod units;
pub mod worker;

pub use backend::{CadBackend, InProcessHost, default_backend};
pub use convert::{check_closed_manifold, face_ref_from_pick, part_from_mesh};
pub use features::{RegenCache, regenerate};
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
pub use host::CadHost;
pub use host::{HostConfig, HostEvent, Job, WorkerMode};
pub use preview::{PartPreview, Recipe};
pub use protocol::{
    EdgeInfo, EdgeKind, FaceInfo, FaceShape, FeatureLimit, MassProperties, RegenRequest,
    RegenResult, RegenStats, ResolvedPlane, StepPart, SurfaceKind,
};
pub use step::{export_step, import_step, part_to_mesh};

/// A user-facing kernel failure: what went wrong and what to try instead.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KernelError {
    pub message: String,
    pub suggestion: String,
}

impl KernelError {
    pub fn new(message: impl Into<String>, suggestion: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            suggestion: suggestion.into(),
        }
    }
}

impl std::fmt::Display for KernelError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.suggestion.is_empty() {
            write!(f, "{}", self.message)
        } else {
            write!(f, "{} · {}", self.message, self.suggestion)
        }
    }
}

impl std::error::Error for KernelError {}
