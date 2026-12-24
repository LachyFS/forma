//! STEP (ISO 10303-21) import and export, and part → mesh baking.
//!
//! The kernel and truck's STEP writer both use millimetres, so exports keep
//! their numbers. truck reads coordinates without units, so imports are scaled
//! from the unit the file declares.
//! Exports bake intersection curves first (truck-stepio 0.3 writes raw
//! boolean results that do not read back) and use a fixed header timestamp
//! so identical parts give identical files.
use crate::KernelError;
use crate::analytic::{evenly_scaled, turned_spline};
use crate::body::{Body, Geometry, guard};
use crate::boolean::bake_intersection_curves;
use crate::features::{RegenCache, evaluate_part};
use crate::geom::matrix_d;
use crate::imported::Imported;
use crate::protocol::{RegenStats, StepPart};
use crate::tessellate::editable_mesh;
use crate::units::{self, KERNEL_PER_METRE};
use supersolid_core::{BaseBody, BaseBodyFeature, FeatureKind, FeatureOperation, Mesh, PartData};
use truck_modeling::{Curve, Point3, Solid, SquareMatrix, Surface, builder};
use truck_stepio::out;
use truck_topology::compress::{CompressedFace, CompressedShell, CompressedSolid};

/// Header timestamp for every export, so output is reproducible.
const STEP_TIMESTAMP: &str = "2000-01-01T00:00:00";

use truck_stepio::r#in::ruststep::ast::{DataSection, EntityInstance, Name, Parameter, Record};

/// Metres per STEP length unit, read from the parsed unit entities: the
/// length unit assigned in a `GLOBAL_UNIT_ASSIGNED_CONTEXT` if there is one,
/// otherwise the first length unit in the file. `SI_UNIT` prefixes and
/// `CONVERSION_BASED_UNIT` factors are evaluated. Text elsewhere in the file
/// (names, descriptions, the header) never affects the result. Files that
/// declare no length unit are assumed to be millimetres.
fn declared_metres_per_unit(data: &DataSection) -> f64 {
    let by_id: std::collections::HashMap<u64, &EntityInstance> = data
        .entities
        .iter()
        .map(|instance| match instance {
            EntityInstance::Simple { id, .. } | EntityInstance::Complex { id, .. } => {
                (*id, instance)
            }
        })
        .collect();
    let lookup = |parameter: &Parameter| match parameter {
        Parameter::Ref(Name::Entity(id)) => by_id.get(id).copied(),
        _ => None,
    };
    // Units the representation context assigns, in order.
    let assigned: Vec<&EntityInstance> = data
        .entities
        .iter()
        .flat_map(records)
        .filter(|record| {
            record
                .name
                .eq_ignore_ascii_case("GLOBAL_UNIT_ASSIGNED_CONTEXT")
        })
        .flat_map(|record| parameters(&record.parameter))
        .flat_map(|parameter| match parameter {
            Parameter::List(units) => units.iter().filter_map(&lookup).collect::<Vec<_>>(),
            other => lookup(other).into_iter().collect(),
        })
        .collect();
    let candidates: Vec<&EntityInstance> = if assigned.is_empty() {
        data.entities.iter().collect()
    } else {
        assigned
    };
    candidates
        .into_iter()
        .filter(|instance| {
            records(instance)
                .iter()
                .any(|record| record.name.eq_ignore_ascii_case("LENGTH_UNIT"))
                || is_metre_si_unit(instance)
        })
        .find_map(|instance| unit_factor(instance, &by_id, 0))
        .unwrap_or(0.001)
}

fn records(instance: &EntityInstance) -> Vec<&Record> {
    match instance {
        EntityInstance::Simple { record, .. } => vec![record],
        EntityInstance::Complex { subsuper, .. } => subsuper.0.iter().collect(),
    }
}

fn parameters(parameter: &Parameter) -> Vec<&Parameter> {
    match parameter {
        Parameter::List(list) => list.iter().collect(),
        other => vec![other],
    }
}

fn enumeration(parameter: &Parameter) -> Option<String> {
    match parameter {
        Parameter::Enumeration(value) => Some(value.trim_matches('.').to_ascii_uppercase()),
        _ => None,
    }
}

/// A simple `SI_UNIT(*, prefix, .METRE.)` instance (no LENGTH_UNIT record).
fn is_metre_si_unit(instance: &EntityInstance) -> bool {
    match instance {
        EntityInstance::Simple { record, .. } => {
            record.name.eq_ignore_ascii_case("SI_UNIT")
                && parameters(&record.parameter)
                    .last()
                    .and_then(|p| enumeration(p))
                    .is_some_and(|name| name == "METRE")
        }
        EntityInstance::Complex { .. } => false,
    }
}

/// Metres per unit for an SI or conversion-based length unit entity.
fn unit_factor(
    instance: &EntityInstance,
    by_id: &std::collections::HashMap<u64, &EntityInstance>,
    depth: usize,
) -> Option<f64> {
    if depth > 8 {
        return None;
    }
    for record in records(instance) {
        let params = parameters(&record.parameter);
        if record.name.eq_ignore_ascii_case("SI_UNIT") {
            // (prefix, name) in complex instances; (dimensions, prefix, name) simple.
            let name = params.last().and_then(|p| enumeration(p))?;
            if name != "METRE" {
                return None;
            }
            let prefix = params
                .len()
                .checked_sub(2)
                .and_then(|i| enumeration(params[i]));
            return Some(match prefix.as_deref() {
                None => 1.0,
                Some("EXA") => 1.0e18,
                Some("PETA") => 1.0e15,
                Some("TERA") => 1.0e12,
                Some("GIGA") => 1.0e9,
                Some("MEGA") => 1.0e6,
                Some("KILO") => 1.0e3,
                Some("HECTO") => 1.0e2,
                Some("DECA") => 1.0e1,
                Some("DECI") => 1.0e-1,
                Some("CENTI") => 1.0e-2,
                Some("MILLI") => 1.0e-3,
                Some("MICRO") => 1.0e-6,
                Some("NANO") => 1.0e-9,
                Some("PICO") => 1.0e-12,
                Some(_) => return None,
            });
        }
        if record.name.eq_ignore_ascii_case("CONVERSION_BASED_UNIT") {
            // (name, conversion_factor -> LENGTH_MEASURE_WITH_UNIT(value, unit)).
            let measured = params.get(1).and_then(|p| match p {
                Parameter::Ref(Name::Entity(id)) => by_id.get(id).copied(),
                _ => None,
            });
            let evaluated = measured.and_then(|measure| {
                let EntityInstance::Simple { record, .. } = measure else {
                    return None;
                };
                let inner = parameters(&record.parameter);
                let value = match inner.first()? {
                    Parameter::Typed { parameter, .. } => match parameter.as_ref() {
                        Parameter::Real(value) => *value,
                        Parameter::Integer(value) => *value as f64,
                        _ => return None,
                    },
                    Parameter::Real(value) => *value,
                    Parameter::Integer(value) => *value as f64,
                    _ => return None,
                };
                let base = match inner.get(1)? {
                    Parameter::Ref(Name::Entity(id)) => {
                        unit_factor(by_id.get(id)?, by_id, depth + 1)?
                    }
                    _ => return None,
                };
                let factor = value * base;
                (factor.is_finite() && factor > 0.0).then_some(factor)
            });
            if evaluated.is_some() {
                return evaluated;
            }
            // Fall back to well-known unit names.
            let name = match params.first() {
                Some(Parameter::String(name)) => name.to_ascii_uppercase(),
                _ => return None,
            };
            return match name.trim() {
                "INCH" | "INCHES" => Some(0.0254),
                "FOOT" | "FEET" => Some(0.3048),
                "YARD" => Some(0.9144),
                "MILE" => Some(1609.344),
                "MIL" | "THOU" => Some(0.0000254),
                _ => None,
            };
        }
    }
    None
}

fn parse_data(text: &str) -> Result<DataSection, KernelError> {
    use truck_stepio::r#in::ruststep;
    let exchange =
        ruststep::parser::parse(text).map_err(|error| step_error(format!("{error:?}")))?;
    exchange
        .data
        .into_iter()
        .next()
        .ok_or_else(|| step_error("no DATA section".into()))
}

fn step_error(detail: String) -> KernelError {
    KernelError::new(
        format!("This STEP file could not be read ({detail})"),
        "Export it again as STEP AP203 or AP214 with solid bodies",
    )
}

/// The shells of a file in millimetres, `scale` times as large as in it.
fn parse_shells(data: &DataSection, scale: f64) -> Result<Imported, KernelError> {
    use truck_stepio::r#in::Table;
    let table = Table::from_data_section(data);
    let mut ids: Vec<_> = table.shell.keys().copied().collect();
    ids.sort_unstable();
    if ids.is_empty() {
        return Err(step_error("it contains no shells".into()));
    }
    let mut imported = Imported::default();
    for id in ids {
        let file = &table.shell[&id];
        let shell = table
            .to_compressed_shell(file)
            .map_err(|error| step_error(format!("shell #{id}: {error}")))?;
        // truck leaves out what it does not know without a word.
        imported.missing += file.cfs_faces.len().saturating_sub(shell.faces.len());
        imported.add(&shell, scale);
    }
    Ok(imported)
}

/// The body of an embedded STEP document.
pub(crate) fn step_body(text: &str) -> Result<Body, KernelError> {
    guard(|| {
        let data = parse_data(text)?;
        let scale = declared_metres_per_unit(&data) * KERNEL_PER_METRE;
        Ok(Body::step(parse_shells(&data, scale)?, f64::INFINITY))
    })
}

/// Read a STEP document into a new part with one STEP base body.
pub fn import_step(name: &str, text: &str) -> Result<PartData, KernelError> {
    if text.len() > supersolid_core::MAX_PART_STEP_BYTES {
        return Err(KernelError::new(
            "The STEP file is larger than 32 MiB",
            "Simplify the model or split it into several files",
        ));
    }
    let body = step_body(text)?;
    if body.face_count() == 0 {
        return Err(KernelError::new("The STEP file contains no faces", ""));
    }
    let mut part = PartData::new(0, name);
    part.push_feature(
        "STEP body",
        FeatureKind::BaseBody(BaseBodyFeature {
            body: BaseBody::Step {
                text: text.to_owned(),
            },
            operation: FeatureOperation::Join,
        }),
    );
    Ok(part)
}

#[cfg(test)]
fn evaluated_body(part: &PartData) -> Result<Body, KernelError> {
    evaluated_body_cached(part, &[], &mut RegenCache::default(), &mut |_| {})
}

fn evaluated_body_cached(
    part: &PartData,
    skip: &[supersolid_core::FeatureIssue],
    cache: &mut RegenCache,
    progress: &mut dyn FnMut(u64),
) -> Result<Body, KernelError> {
    let mut stats = RegenStats::default();
    let (body, issues) = evaluate_part(part.id, part, skip, cache, progress, &mut stats);
    match body {
        Some(body) => Ok(body),
        None => Err(issues
            .into_iter()
            .next()
            .map(|issue| KernelError::new(issue.message, issue.suggestion))
            .unwrap_or_else(|| {
                KernelError::new("The part has no body", "Add or unsuppress a feature")
            })),
    }
}

/// Export placed parts as one STEP document (millimetres).
pub fn export_step(parts: &[StepPart]) -> Result<String, KernelError> {
    export_step_cached(parts, &[], &mut RegenCache::default(), &mut |_| {})
}

/// [`export_step`] reusing evaluated feature prefixes from `cache`, skipping
/// `skips[i]` in part `i` and reporting each feature it evaluates.
pub(crate) fn export_step_cached(
    parts: &[StepPart],
    skips: &[Vec<supersolid_core::FeatureIssue>],
    cache: &mut RegenCache,
    progress: &mut dyn FnMut(u64),
) -> Result<String, KernelError> {
    if parts.is_empty() {
        return Err(KernelError::new("Select a part to export", ""));
    }
    let mut solids = Vec::with_capacity(parts.len());
    for (index, placed) in parts.iter().enumerate() {
        let skip = skips.get(index).map(Vec::as_slice).unwrap_or_default();
        let body = evaluated_body_cached(&placed.part, skip, cache, progress)?;
        let Geometry::Solid(solid) = &body.geometry else {
            return Err(KernelError::new(
                format!("{} is an imported STEP body", placed.name),
                "Export the original STEP file, or convert the part to a mesh",
            ));
        };
        let solid = guard(|| {
            let copy = builder::clone(solid);
            let (_, failed) = bake_intersection_curves(&copy, body.tolerance(2.0e-4, 0.05))?;
            if failed > 0 {
                return Err(KernelError::new(
                    format!("{} has curves that could not be exported", placed.name),
                    "Try a slightly different size for the last boolean",
                ));
            }
            let placement = units::transform(placed.transform);
            let mut moved = builder::transformed(&copy, matrix_d(placement));
            if placement.determinant() < 0.0 {
                moved.not();
            }
            Ok(moved)
        })?;
        solids.push(guard(|| with_step_sense(&placed.name, &solid))?);
    }
    guard(|| {
        let models: out::StepModels<_, _, _> = solids.iter().collect();
        let name = parts
            .iter()
            .map(|p| p.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        Ok(out::CompleteStepDisplay::new(
            models,
            out::StepHeaderDescriptor {
                file_name: name,
                time_stamp: STEP_TIMESTAMP.into(),
                authors: Vec::new(),
                organization: Vec::new(),
                organization_system: "Supersolid".into(),
                authorization: String::new(),
            },
        )
        .to_string())
    })
}

/// A surface written to STEP with its real sense.
///
/// A STEP surface of revolution faces the opposite way from truck's, which
/// `truck-stepio` accounts for on the revolved curve itself but not on the
/// surface enum of `truck-modeling`: spheres, cones and tori came out inside
/// out. A mirrored one turns the other way again, because the writer mirrors
/// the axis but not the turn around it.
#[derive(Clone, Debug)]
struct StepSense(Surface);

impl out::DisplayByStep for StepSense {
    fn fmt(&self, idx: usize, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(idx, f)
    }
}

impl out::StepLength for StepSense {
    fn step_length(&self) -> usize {
        self.0.step_length()
    }
}

impl out::StepSurface for StepSense {
    fn same_sense(&self) -> bool {
        match &self.0 {
            Surface::RevolutedCurve(surface) => {
                surface.same_sense() == (surface.transform().determinant() > 0.0)
            }
            Surface::Plane(_) | Surface::BSplineSurface(_) | Surface::NurbsSurface(_) => true,
        }
    }
}

/// The lists the writer takes. Turned surfaces of a part that is stretched or
/// slanted have no axis any more and are written as rational splines, which
/// are exact too.
fn with_step_sense(
    part: &str,
    solid: &Solid,
) -> Result<CompressedSolid<Point3, Curve, StepSense>, KernelError> {
    let written = |surface: Surface| match &surface {
        Surface::RevolutedCurve(turned) if !evenly_scaled(turned.transform()) => {
            turned_spline(turned).ok_or_else(|| {
                KernelError::new(
                    format!("{part} has a round face that is stretched and could not be written"),
                    "Give the part and its tools the same scale along every axis",
                )
            })
        }
        _ => Ok(surface),
    };
    let shell = |shell: CompressedShell<Point3, Curve, Surface>| {
        let faces = shell.faces.into_iter().map(|face| {
            Ok(CompressedFace {
                boundaries: face.boundaries,
                orientation: face.orientation,
                surface: StepSense(written(face.surface)?),
            })
        });
        Ok(CompressedShell {
            vertices: shell.vertices,
            edges: shell.edges,
            faces: faces.collect::<Result<_, KernelError>>()?,
        })
    };
    let shells = solid.compress().boundaries.into_iter().map(shell);
    Ok(CompressedSolid {
        boundaries: shells.collect::<Result<_, KernelError>>()?,
    })
}

/// Bake a part into an editable polygon mesh in part space.
pub fn part_to_mesh(part: &PartData) -> Result<Mesh, KernelError> {
    part_to_mesh_cached(part, &[], &mut RegenCache::default(), &mut |_| {})
}

pub(crate) fn part_to_mesh_cached(
    part: &PartData,
    skip: &[supersolid_core::FeatureIssue],
    cache: &mut RegenCache,
    progress: &mut dyn FnMut(u64),
) -> Result<Mesh, KernelError> {
    let body = evaluated_body_cached(part, skip, cache, progress)?;
    editable_mesh(&body, part.quality)
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::{Mat4, Vec3};
    use supersolid_core::{Placement, PrimitiveFeature, PrimitiveShape};

    fn cylinder_part() -> PartData {
        let mut part = PartData::new(1, "Pin");
        part.push_feature(
            "Cylinder",
            FeatureKind::Primitive(PrimitiveFeature {
                shape: PrimitiveShape::Cylinder {
                    radius: 0.5,
                    height: 2.0,
                },
                placement: Placement::default(),
                operation: FeatureOperation::Join,
            }),
        );
        part
    }

    #[test]
    fn step_round_trips_keep_sizes_and_a_fixed_header() {
        let placed = StepPart {
            name: "Pin".into(),
            part: cylinder_part(),
            transform: Mat4::from_translation(Vec3::new(0.0, 1.0, 0.0)),
        };
        let text = export_step(std::slice::from_ref(&placed)).unwrap();
        assert!(text.contains(STEP_TIMESTAMP));
        assert_eq!(text, export_step(&[placed]).unwrap(), "deterministic");
        let part = import_step("Pin", &text).unwrap();
        let body = evaluated_body(&part).unwrap();
        let mesh = body.trimesh(5.0).unwrap();
        let bounds = mesh.bounds();
        // Placed one metre up; the file and the kernel use millimetres.
        assert!(
            (bounds.min.y - 0.0).abs() < 1.0e-3 && (bounds.max.y - 2000.0).abs() < 1.0e-3,
            "{bounds:?}"
        );
        let expected = std::f64::consts::PI * 0.25 * 2.0;
        let volume = mesh.volume() / KERNEL_PER_METRE.powi(3);
        assert!((volume - expected).abs() < 0.02, "{volume}");
    }

    #[test]
    fn units_come_from_unit_entities_not_from_names() {
        // Review case: Supersolid writes the object name into FILE_NAME, so names
        // like "Foot" or "inch" must not change the import scale.
        for name in ["Bracket", "Foot", "inch", "MILLI METRE"] {
            let mut part = cylinder_part();
            part.name = name.into();
            let text = export_step(&[StepPart {
                name: name.into(),
                part,
                transform: Mat4::IDENTITY,
            }])
            .unwrap();
            assert!(text.contains(&format!("FILE_NAME('{name}'")));
            let back = import_step(name, &text).unwrap();
            let bounds = evaluated_body(&back)
                .unwrap()
                .trimesh(10.0)
                .unwrap()
                .bounds();
            let height = bounds.max.y - bounds.min.y;
            assert!((height - 2000.0).abs() < 1.0e-3, "{name}: height {height}");
        }
        assert!(import_step("Bad", "not a step file").is_err());
    }

    #[test]
    fn declared_units_scale_imports() {
        let exported = export_step(&[StepPart {
            name: "Pin".into(),
            part: cylinder_part(),
            transform: Mat4::IDENTITY,
        }])
        .unwrap();
        let millimetres = "( LENGTH_UNIT() NAMED_UNIT(*) SI_UNIT(.MILLI.,.METRE.) )";
        assert!(exported.contains(millimetres));
        let height = |text: &str| {
            let body = step_body(text).unwrap();
            let bounds = body.trimesh(50.0).unwrap().bounds();
            (bounds.max.y - bounds.min.y) / KERNEL_PER_METRE
        };
        // Conversion-based inches: 2000 file units of 25.4 mm each.
        let inches = exported
            .replace(
                millimetres,
                "( CONVERSION_BASED_UNIT('INCH',#9001) LENGTH_UNIT() NAMED_UNIT(#9002) )",
            )
            .replace(
                "ENDSEC;\nEND-ISO",
                "#9001 = LENGTH_MEASURE_WITH_UNIT(LENGTH_MEASURE(25.4),#9003);\n\
                 #9002 = DIMENSIONAL_EXPONENTS(1.,0.,0.,0.,0.,0.,0.);\n\
                 #9003 = ( LENGTH_UNIT() NAMED_UNIT(*) SI_UNIT(.MILLI.,.METRE.) );\n\
                 ENDSEC;\nEND-ISO",
            );
        assert!(
            (height(&inches) - 2000.0 * 0.0254).abs() < 1.0e-2,
            "{}",
            height(&inches)
        );
        // Plain metres and centimetres.
        let metres = exported.replace(
            millimetres,
            "( LENGTH_UNIT() NAMED_UNIT(*) SI_UNIT($,.METRE.) )",
        );
        assert!((height(&metres) - 2000.0).abs() < 1.0e-3);
        let centimetres = exported.replace(
            millimetres,
            "( LENGTH_UNIT() NAMED_UNIT(*) SI_UNIT(.CENTI.,.METRE.) )",
        );
        assert!((height(&centimetres) - 20.0).abs() < 1.0e-3);
    }

    #[test]
    fn revolved_surfaces_read_back_facing_outward() {
        use std::f64::consts::{PI, TAU};
        use supersolid_core::{RevolveFeature, Sketch, SketchCurve, SketchPlane};
        let primitive = |shape, operation, origin: Vec3| {
            FeatureKind::Primitive(PrimitiveFeature {
                shape,
                placement: Placement {
                    origin,
                    rotation: Vec3::new(0.4, 0.2, -0.7),
                },
                operation,
            })
        };
        let join = |shape| vec![primitive(shape, FeatureOperation::Join, Vec3::ZERO)];
        let mm = 0.001;
        // A ring with a round and a sloped side, a third of a turn.
        let at = |x: f32, y: f32| glam::Vec2::new(x, y) * mm;
        let mut profile = Sketch::new(SketchPlane::front());
        profile.entities = vec![
            SketchCurve::Line {
                start: at(10.0, 0.0),
                end: at(16.0, 0.0),
            }
            .into(),
            SketchCurve::Line {
                start: at(16.0, 0.0),
                end: at(14.0, 6.0),
            }
            .into(),
            SketchCurve::Arc {
                center: at(12.0, 6.0),
                radius: 2.0 * mm,
                start_angle: 0.0,
                sweep: PI as f32,
            }
            .into(),
            SketchCurve::Line {
                start: at(10.0, 6.0),
                end: at(10.0, 0.0),
            }
            .into(),
        ];
        // Pappus, part by part: area times the travel of its centroid.
        let sector = 4.0 * 6.0 * 12.0 + 0.5 * 2.0 * 6.0 * (14.0 + 2.0 / 3.0) + PI * 2.0 * 12.0;
        let revolve = |angle: f64| {
            vec![FeatureKind::Revolve(RevolveFeature {
                sketch: profile.clone(),
                profiles: Vec::new(),
                axis_origin: glam::Vec2::ZERO,
                axis_direction: glam::Vec2::Y,
                angle: angle as f32,
                operation: FeatureOperation::Join,
                on: None,
                axis_entity: None,
            })]
        };
        let cases = [
            (
                "Sphere",
                join(PrimitiveShape::Sphere { radius: 10.0 * mm }),
                4000.0 / 3.0 * PI,
            ),
            (
                "Cone",
                join(PrimitiveShape::Cone {
                    bottom_radius: 10.0 * mm,
                    top_radius: 5.0 * mm,
                    height: 12.0 * mm,
                }),
                PI * 4.0 * 175.0,
            ),
            (
                "Pointed cone",
                join(PrimitiveShape::Cone {
                    bottom_radius: 10.0 * mm,
                    top_radius: 0.0,
                    height: 12.0 * mm,
                }),
                PI * 400.0,
            ),
            (
                "Torus",
                join(PrimitiveShape::Torus {
                    major_radius: 20.0 * mm,
                    minor_radius: 5.0 * mm,
                }),
                2.0 * PI * PI * 20.0 * 25.0,
            ),
            ("Ring", revolve(TAU), sector * TAU),
            ("Part ring", revolve(TAU / 3.0), sector * TAU / 3.0),
        ];
        let beside = Mat4::from_translation(Vec3::new(0.03, -0.01, 0.02));
        let mirror = Mat4::from_scale(Vec3::new(-1.0, 1.0, 1.0));
        let turned = Mat4::from_rotation_y(0.6) * Mat4::from_scale(Vec3::new(1.0, 1.0, -1.0));
        for (name, features, expected) in cases {
            let mut plain = PartData::new(1, name);
            for feature in &features {
                plain.push_feature(name, feature.clone());
            }
            // The same shape as the mirrored tool of another part.
            let tool = supersolid_core::ToolBody {
                name: name.into(),
                transform: turned,
                features: plain.features.clone(),
            };
            let mut combined = PartData::new(1, name);
            combined.push_feature(
                name,
                FeatureKind::Combine(supersolid_core::CombineFeature {
                    operation: FeatureOperation::Join,
                    tools: vec![tool],
                }),
            );
            for (part, transform) in [
                (&plain, beside),
                (&plain, mirror),
                (&plain, beside * turned),
                (&combined, beside),
                (&combined, mirror),
            ] {
                let text = export_step(&[StepPart {
                    name: name.into(),
                    part: part.clone(),
                    transform,
                }])
                .unwrap();
                let body = step_body(&text).unwrap();
                let volume = body.volume(0.01).unwrap();
                assert!(
                    (volume - expected).abs() < expected * 0.01,
                    "{name}, {transform}: {volume} mm³ read back, {expected} expected"
                );
            }
        }
    }

    #[test]
    fn booleans_export_after_baking() {
        let mut part = cylinder_part();
        part.push_feature(
            "Box",
            FeatureKind::Primitive(PrimitiveFeature {
                shape: PrimitiveShape::Box {
                    size: Vec3::new(2.0, 1.0, 2.0),
                },
                placement: Placement::default(),
                operation: FeatureOperation::Cut,
            }),
        );
        let text = export_step(&[StepPart {
            name: "Cut".into(),
            part,
            transform: Mat4::IDENTITY,
        }])
        .unwrap();
        let back = import_step("Cut", &text).unwrap();
        let body = evaluated_body(&back).unwrap();
        let volume = body.trimesh(5.0).unwrap().volume() / KERNEL_PER_METRE.powi(3);
        // Two cylinder stubs of 0.5 m each remain.
        let expected = std::f64::consts::PI * 0.25 * 1.0;
        assert!((volume - expected).abs() < 0.03, "{volume}");
    }
}
