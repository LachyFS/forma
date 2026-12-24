//! CAD kernel work run in-process through the worker's request handler
//! (`supersolid_cad::worker::handle`), which catches kernel panics and
//! reports them as errors. The editor isolates the kernel in a child
//! process because it must survive aborts and hangs; a one-shot CLI command
//! simply fails instead.
use anyhow::{Result, anyhow, bail};
use serde::Serialize;
use std::cell::RefCell;
use supersolid_cad::RegenCache;
use supersolid_cad::protocol::{RegenRequest, Request, Response, StepPart};
use supersolid_core::units::show_lengths;
use supersolid_core::{PartData, Scene, Units};

thread_local! {
    static CACHE: RefCell<RegenCache> = RefCell::new(RegenCache::default());
}

/// The result of regenerating one part.
#[derive(Clone, Debug, Serialize)]
pub struct PartReport {
    pub name: String,
    pub triangles: usize,
    pub milliseconds: f64,
    /// Feature issues, as "feature: message · suggestion".
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub issues: Vec<String>,
    /// No geometry was produced.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub failed: bool,
}

fn request(request: Request) -> Result<Response> {
    let previous = std::panic::take_hook();
    // Kernel panics are caught and reported per request; keep stderr quiet.
    std::panic::set_hook(Box::new(|_| {}));
    let mut last = None;
    CACHE.with(|cache| {
        supersolid_cad::worker::handle(request, &mut cache.borrow_mut(), false, &mut |response| {
            if !matches!(response, Response::Progress { .. }) {
                last = Some(response);
            }
        });
    });
    std::panic::set_hook(previous);
    match last {
        Some(Response::Error { message, .. }) => bail!(message),
        Some(response) => Ok(response),
        None => bail!("The CAD kernel gave no answer"),
    }
}

/// Regenerate every used part whose cached tessellation is stale.
pub fn regenerate_pending(scene: &mut Scene) -> Result<Vec<PartReport>> {
    let pending: Vec<(u64, PartData)> = scene
        .parts
        .iter()
        .filter(|part| part.is_pending() && scene.part_users(part.id) > 0)
        .map(|part| (part.id, part.clone()))
        .collect();
    let mut reports = Vec::new();
    for (part_id, part) in pending {
        let name = scene
            .objects
            .iter()
            .find(|object| object.part_id() == Some(part_id))
            .map_or_else(|| part.name.clone(), |object| object.name.clone());
        let stamp = part.stamp;
        let response = request(Request::Regenerate {
            id: part_id,
            regen: RegenRequest {
                part_id,
                part,
                skip: Vec::new(),
            },
        });
        let result = match response {
            Ok(Response::Regenerated { result, .. }) => result,
            Ok(_) => bail!("Unexpected CAD kernel reply for part `{name}`"),
            Err(error) => {
                reports.push(PartReport {
                    name,
                    triangles: 0,
                    milliseconds: 0.0,
                    issues: vec![show_lengths(&error.to_string(), scene.units)],
                    failed: true,
                });
                continue;
            }
        };
        let issues: Vec<String> = result
            .issues
            .iter()
            .map(|issue| {
                let issue = issue.shown(scene.units);
                let feature = scene
                    .part(part_id)
                    .and_then(|part| part.feature(issue.feature))
                    .map_or_else(|| format!("feature {}", issue.feature), |f| f.name.clone());
                if issue.suggestion.is_empty() {
                    format!("{feature}: {}", issue.message)
                } else {
                    format!("{feature}: {} · {}", issue.message, issue.suggestion)
                }
            })
            .collect();
        let failed = result.mesh.is_none();
        let report = PartReport {
            name,
            triangles: result.stats.triangles,
            milliseconds: (result.stats.total_ms * 10.0).round() / 10.0,
            issues,
            failed,
        };
        scene
            .set_part_tessellation(part_id, stamp, result.mesh, result.issues)
            .map_err(|error| anyhow!("Part `{}`: {error:#}", report.name))?;
        reports.push(report);
    }
    Ok(reports)
}

pub fn import_step(name: &str, text: String) -> Result<PartData> {
    match request(Request::ImportStep {
        id: 1,
        name: name.into(),
        text,
    })? {
        Response::Imported { result, .. } => result.map_err(|error| anyhow!(error)),
        _ => bail!("Unexpected CAD kernel reply to a STEP import"),
    }
}

/// The parts as a STEP file. Lengths in an error are in `units`.
pub fn export_step(parts: Vec<StepPart>, units: Units) -> Result<String> {
    match request(Request::ExportStep {
        id: 1,
        parts,
        skips: Vec::new(),
    })? {
        Response::Step { result, .. } => {
            result.map_err(|error| anyhow!(show_lengths(&error, units)))
        }
        _ => bail!("Unexpected CAD kernel reply to a STEP export"),
    }
}
