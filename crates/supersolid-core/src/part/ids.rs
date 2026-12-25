//! Following features when their ids change.
//!
//! Patterns, mirrors and planes name earlier features by id. Ids are unique
//! within a part, so features taken into another part get new ones, and every
//! reference has to follow.
use super::{
    ExtrudeExtent, Feature, FeatureKind, MISSING_FEATURE, PlaneDef, PlaneRef, RepeatTarget,
    edit_features,
};
use std::collections::BTreeMap;

/// Points references at features by their new ids: `map` goes from old to new.
/// Covers what patterns and mirrors repeat and the planes features are built
/// on or up to, in combine tools too. The features' own ids are left alone, and
/// so are references `map` does not mention.
pub fn remap_feature_ids(features: &mut [Feature], map: &BTreeMap<u64, u64>) {
    edit_references(features, &mut |id| {
        if let Some(&new) = map.get(id) {
            *id = new;
        }
    });
}

/// Gives every feature, in combine tools too, a new id from `next` and points
/// their references at the new ones. For taking a history into another part.
///
/// A reference to a feature the history no longer had becomes
/// [`MISSING_FEATURE`]. Left as it was, its number could turn out to be one
/// `next` hands to an unrelated feature.
pub fn renumber_features(features: &mut [Feature], next: &mut dyn FnMut() -> u64) {
    let mut map = BTreeMap::new();
    edit_features(features, &mut |feature| {
        let new = next();
        map.insert(feature.id, new);
        feature.id = new;
    });
    edit_references(features, &mut |id| {
        *id = map.get(id).copied().unwrap_or(MISSING_FEATURE);
    });
}

fn edit_references(features: &mut [Feature], edit: &mut dyn FnMut(&mut u64)) {
    edit_features(features, &mut |feature| {
        for plane in planes(&mut feature.kind).into_iter().flatten() {
            if let Some(id) = plane.feature_mut() {
                edit(id);
            }
        }
        let target = match &mut feature.kind {
            FeatureKind::Pattern(pattern) => &mut pattern.target,
            FeatureKind::Mirror(mirror) => &mut mirror.target,
            _ => return,
        };
        if let RepeatTarget::Features { ids } = target {
            ids.iter_mut().for_each(&mut *edit);
            // Several that are missing become the same id, and a target names
            // each feature once.
            let mut seen = Vec::with_capacity(ids.len());
            ids.retain(|id| {
                let new = !seen.contains(id);
                seen.push(*id);
                new
            });
        }
    });
}

/// The planes a feature names.
fn planes(kind: &mut FeatureKind) -> [Option<&mut PlaneRef>; 2] {
    match kind {
        FeatureKind::Extrude(extrude) => [
            extrude.on.as_mut(),
            match &mut extrude.extent {
                ExtrudeExtent::ToPlane { target } => Some(target),
                ExtrudeExtent::OneSide
                | ExtrudeExtent::Symmetric
                | ExtrudeExtent::TwoSides { .. }
                | ExtrudeExtent::ThroughAll => None,
            },
        ],
        FeatureKind::Revolve(revolve) => [revolve.on.as_mut(), None],
        FeatureKind::Hole(hole) => [hole.on.as_mut(), None],
        FeatureKind::Plane(plane) => match &mut plane.def {
            PlaneDef::Offset { from, .. } => [Some(from), None],
            PlaneDef::Midplane { a, b } => [Some(a), Some(b)],
        },
        FeatureKind::Primitive(_)
        | FeatureKind::Combine(_)
        | FeatureKind::PushPull(_)
        | FeatureKind::Chamfer(_)
        | FeatureKind::BaseBody(_)
        | FeatureKind::Fillet(_)
        | FeatureKind::Shell(_)
        | FeatureKind::Pattern(_)
        | FeatureKind::Mirror(_) => [None, None],
    }
}
