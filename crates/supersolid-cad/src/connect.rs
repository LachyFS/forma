//! Where the features the document can hold meet the ones the kernel builds.
//!
//! Fillets, shells, holes, patterns, mirrors and planes, and extrudes that
//! follow other geometry, are refused here until the kernel builds them. The
//! history keeps them and the body before them is shown, which is better than
//! a body that quietly leaves something out.
use crate::KernelError;
use crate::body::Body;
use supersolid_core::{ExtrudeExtent, Feature, FeatureKind};

/// Builds a feature that works on the body before it, or that names earlier
/// features.
pub(crate) fn build(_feature: &Feature, _body: Option<&Body>) -> Result<Body, KernelError> {
    Err(refused("build this feature"))
}

/// Refuses options of the older features that evaluation would otherwise not
/// look at, building something other than what was asked for.
pub(crate) fn check(kind: &FeatureKind) -> Result<(), KernelError> {
    let option = match kind {
        FeatureKind::Extrude(extrude) if extrude.on.is_some() => Some(FOLLOW),
        FeatureKind::Extrude(extrude) => match extrude.extent {
            ExtrudeExtent::ThroughAll => Some("extrude through everything"),
            ExtrudeExtent::ToPlane { .. } => Some("extrude up to a face"),
            ExtrudeExtent::OneSide | ExtrudeExtent::Symmetric | ExtrudeExtent::TwoSides { .. } => {
                None
            }
        },
        FeatureKind::Revolve(revolve) => revolve.on.map(|_| FOLLOW),
        FeatureKind::Chamfer(chamfer) if chamfer.second_distance.is_some() => {
            Some("make uneven chamfers")
        }
        FeatureKind::Chamfer(chamfer) => chamfer
            .tangent_chain
            .then_some("chamfer along smooth edges"),
        _ => None,
    };
    option.map_or(Ok(()), |option| Err(refused(option)))
}

const FOLLOW: &str = "move a sketch with the face it is on";

fn refused(what: &str) -> KernelError {
    KernelError::new(
        format!("this version cannot {what} yet"),
        "Suppress the feature, or open the file in a newer Supersolid",
    )
}

#[cfg(test)]
mod tests {
    use crate::features::{RegenCache, regenerate};
    use crate::protocol::RegenRequest;
    use glam::{Vec2, Vec3};
    use supersolid_core::{
        CapEnd, ChamferFeature, EdgeRef, ExtrudeExtent, ExtrudeFeature, FeatureKind,
        FeatureOperation, FilletFeature, MirrorFeature, PartData, Placement, PlaneDef,
        PlaneFeature, PlaneRef, PrimitiveFeature, PrimitiveShape, RepeatTarget, ShellFeature,
        Sketch, SketchCurve, SketchPlane,
    };

    /// One of these on a block has to leave the block as it was and say so.
    #[test]
    fn what_the_kernel_cannot_build_is_refused_and_the_body_kept() {
        let edges = vec![EdgeRef::line(
            Vec3::new(-0.5, 0.5, 0.5),
            Vec3::new(0.5, 0.5, 0.5),
        )];
        let cap = PlaneRef::Cap {
            feature: 1,
            end: CapEnd::End,
        };
        let extrude = |extent, on| {
            let circle = SketchCurve::Circle {
                center: Vec2::ZERO,
                radius: 0.1,
            };
            FeatureKind::Extrude(ExtrudeFeature {
                sketch: Sketch::with_entities(SketchPlane::ground(), vec![circle.into()]),
                profiles: Vec::new(),
                distance: 1.0,
                extent,
                flip: false,
                operation: FeatureOperation::Cut,
                on,
            })
        };
        let chamfer = |second_distance, tangent_chain| {
            FeatureKind::Chamfer(ChamferFeature {
                edges: edges.clone(),
                distance: 0.1,
                second_distance,
                tangent_chain,
            })
        };
        let refused = [
            FeatureKind::Fillet(FilletFeature {
                edges: edges.clone(),
                radius: 0.1,
                tangent_chain: true,
            }),
            FeatureKind::Shell(ShellFeature {
                open: Vec::new(),
                thickness: 0.1,
                outward: false,
            }),
            FeatureKind::Mirror(MirrorFeature {
                target: RepeatTarget::Body,
                point: Vec3::X,
                normal: Vec3::X,
                keep_original: true,
            }),
            FeatureKind::Plane(PlaneFeature {
                def: PlaneDef::Offset {
                    from: cap,
                    distance: 0.1,
                },
            }),
            extrude(ExtrudeExtent::ThroughAll, None),
            extrude(ExtrudeExtent::ToPlane { target: cap }, None),
            extrude(ExtrudeExtent::OneSide, Some(cap)),
            chamfer(Some(0.2), false),
            chamfer(None, true),
        ];
        let block = FeatureKind::Primitive(PrimitiveFeature {
            shape: PrimitiveShape::Box { size: Vec3::ONE },
            placement: Placement::default(),
            operation: FeatureOperation::Join,
        });
        for kind in refused {
            let label = kind.label();
            let mut part = PartData::new(1, "Part");
            part.push_feature("Block", block.clone());
            let id = part.push_feature("Step", kind);
            part.validate().unwrap();
            let result = regenerate(
                &RegenRequest {
                    part_id: 1,
                    part,
                    skip: Vec::new(),
                },
                &mut RegenCache::default(),
                &mut |_| {},
            );
            let [issue] = &result.issues[..] else {
                panic!("{label}: {:?}", result.issues);
            };
            assert_eq!(issue.feature, id);
            assert!(!issue.warning);
            assert!(
                issue.message.starts_with("Step: this version cannot"),
                "{}",
                issue.message
            );
            assert_eq!(result.faces.len(), 6, "{label}: the block is still there");
        }
    }
}
