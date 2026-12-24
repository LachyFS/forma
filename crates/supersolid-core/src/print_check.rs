//! Checks before printing: is the solid closed, will it stand, and can the
//! printer make its walls and overhangs.
//!
//! [`check`] reads the same mesh the 3MF writer writes, one object at a time,
//! each standing on its own lowest point as a slicer places it. It is made to
//! run in the background on a copy of the scene. Nothing here stops an export:
//! a finding says what was seen, how much it matters, and where.
use crate::boolean::bvh::Bvh;
use crate::print_mesh::{PrintMesh, linear_part, to_app};
use crate::scene::MeshInstance;
use crate::units::{Role, Units, area, length, length_unit, volume};
use crate::{Scene, Vec3};
use anyhow::{Result, ensure};
use glam::DVec3;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// What the printer can make. Lengths are metres, as everywhere.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Printer {
    /// Largest print: width, depth and height.
    pub size: Vec3,
    /// Width of the nozzle, and so of the thinnest line.
    pub nozzle: f32,
    /// Height of a layer.
    pub layer: f32,
}

impl Default for Printer {
    /// A Bambu Lab P1S with its standard nozzle.
    fn default() -> Self {
        Self {
            size: Vec3::splat(0.256),
            nozzle: 0.000_4,
            layer: 0.000_2,
        }
    }
}

impl Printer {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.size.is_finite() && self.size.min_element() > 0.0,
            "Give the print bed a width, depth and height above zero."
        );
        ensure!(
            self.nozzle.is_finite() && self.nozzle > 0.0,
            "Give the nozzle a width above zero."
        );
        ensure!(
            self.layer.is_finite() && self.layer > 0.0,
            "Give the layers a height above zero."
        );
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PrintCheckOptions {
    pub printer: Printer,
    /// The document unit, for the sizes in messages.
    pub units: Units,
    /// Check only these objects (and only the visible ones among them).
    pub selection: Option<BTreeSet<u64>>,
}

impl Default for PrintCheckOptions {
    fn default() -> Self {
        Self {
            printer: Printer::default(),
            units: Units::new_document(),
            selection: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PrintCheck {
    ClosedSurface,
    SeparatePieces,
    HiddenVoid,
    ThinWall,
    Overhang,
    BedContact,
    Size,
    Units,
}

impl PrintCheck {
    pub fn label(self) -> &'static str {
        match self {
            Self::ClosedSurface => "Closed surface",
            Self::SeparatePieces => "Separate pieces",
            Self::HiddenVoid => "Hidden void",
            Self::ThinWall => "Thin wall",
            Self::Overhang => "Overhang",
            Self::BedContact => "Bed contact",
            Self::Size => "Size",
            Self::Units => "Units",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Severity {
    /// Worth knowing. It prints as it is.
    Note,
    /// It may print badly.
    Warning,
    /// It will not print as drawn.
    Problem,
}

/// Where a finding is, in the scene: metres, Y up.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Spots {
    pub triangles: Vec<[Vec3; 3]>,
    pub edges: Vec<[Vec3; 2]>,
}

impl Spots {
    /// The box around all of it, for framing. `None` when the finding is about
    /// the object as a whole.
    pub fn bounds(&self) -> Option<(Vec3, Vec3)> {
        let points = || {
            self.triangles
                .iter()
                .flatten()
                .chain(self.edges.iter().flatten())
                .copied()
        };
        Some((points().reduce(Vec3::min)?, points().reduce(Vec3::max)?))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Finding {
    pub check: PrintCheck,
    pub severity: Severity,
    pub message: String,
    pub spots: Spots,
}

/// What was found on one object, in the order of [`PrintCheck`].
#[derive(Clone, Debug, PartialEq)]
pub struct ObjectReport {
    pub object: u64,
    pub name: String,
    pub findings: Vec<Finding>,
}

impl ObjectReport {
    pub fn worst(&self) -> Option<Severity> {
        self.findings.iter().map(|finding| finding.severity).max()
    }

    /// One line: the most serious finding, or that there is none.
    pub fn summary(&self) -> &str {
        let worst = self.worst();
        self.findings
            .iter()
            .find(|finding| Some(finding.severity) == worst)
            .map_or("Closed solid, ready to print", |finding| &finding.message)
    }
}

/// Check visible meshes and parts, in scene order. Parts must already be
/// regenerated.
pub fn check(scene: &Scene, options: &PrintCheckOptions) -> Result<Vec<ObjectReport>> {
    options.printer.validate()?;
    let mut reports = Vec::new();
    for object in &scene.objects {
        if !scene.is_effectively_visible(object.id)
            || options
                .selection
                .as_ref()
                .is_some_and(|selection| !selection.contains(&object.id))
        {
            continue;
        }
        if let Some(instance) = scene.mesh_instance(object.id) {
            reports.push(ObjectReport {
                object: object.id,
                name: object.name.clone(),
                findings: check_object(&instance, options)?,
            });
        }
    }
    ensure!(
        !reports.is_empty(),
        "There is nothing to print. Show or select at least one solid object."
    );
    Ok(reports)
}

/// How far off a face a point is taken to lie on one side of it: over the
/// rounding of a corner and under anything a printer can make.
const OFF_SURFACE_MM: f64 = 1.0e-4;

/// One object as the checks look at it. Lengths are millimetres here.
struct Subject<'a> {
    mesh: &'a PrintMesh,
    /// Finds triangles by the place they are in.
    tree: Bvh,
    /// Position of the object, for showing findings in the scene.
    origin: DVec3,
    corners: Vec<[DVec3; 3]>,
    /// Outward, with the length of twice the area.
    normals: Vec<DVec3>,
    low: DVec3,
    high: DVec3,
    units: Units,
}

fn check_object(instance: &MeshInstance, options: &PrintCheckOptions) -> Result<Vec<Finding>> {
    let (linear, origin) = linear_part(instance)?;
    let mesh = PrintMesh::new(instance.mesh, linear, &instance.name)?;
    if mesh.is_sheet() {
        let message = if mesh.triangles.is_empty() {
            "This has no shape left, so there is nothing to print. It is left out."
        } else {
            "This is flat, so there is nothing to print. It is left out."
        };
        return Ok(vec![Finding {
            check: PrintCheck::ClosedSurface,
            severity: Severity::Note,
            message: message.into(),
            spots: Spots::default(),
        }]);
    }
    let corners: Vec<[DVec3; 3]> = mesh.triangles.iter().map(|&t| mesh.corners(t)).collect();
    let normals = corners
        .iter()
        .map(|&[a, b, c]| (b - a).cross(c - a))
        .collect();
    let boxes: Vec<(DVec3, DVec3)> = corners
        .iter()
        .map(|&[a, b, c]| (a.min(b).min(c), a.max(b).max(c)))
        .collect();
    let (low, high) = mesh.bounds();
    let subject = Subject {
        mesh: &mesh,
        tree: Bvh::new(&boxes, (0..boxes.len() as u32).collect()),
        origin,
        corners,
        normals,
        low,
        high,
        units: options.units,
    };
    let printer = &options.printer;
    let shells = subject.shells();
    Ok([
        subject.closed_surface(&shells),
        subject.separate_pieces(&shells),
        subject.hidden_void(&shells),
        subject.thin_wall(printer),
        subject.overhang(printer),
        subject.bed_contact(printer),
        subject.size(printer),
        subject.scale(),
    ]
    .into_iter()
    .flatten()
    .collect())
}

/// Triangles that hang together.
struct Shell {
    triangles: Vec<u32>,
    kind: ShellKind,
    volume: f64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ShellKind {
    Piece,
    /// The wall of a hollow inside another shell.
    Hollow,
    /// Its faces point inwards, but it does not lie in a solid.
    InsideOut,
}

fn mm(value: f32) -> f64 {
    f64::from(value) * 1000.0
}

impl Subject<'_> {
    fn label(&self, mm: f64) -> String {
        length_unit((mm / 1000.0) as f32, self.units, Role::Label)
    }

    /// `300 × 40 × 20 mm`: width, depth and height as printed.
    fn sizes(&self, size: DVec3) -> String {
        let [x, y, z] = size
            .to_array()
            .map(|mm| length((mm / 1000.0) as f32, self.units, Role::Label));
        format!("{x} × {y} × {z} {}", self.units.length.symbol())
    }

    fn place(&self, mm: DVec3) -> Vec3 {
        to_app(mm + self.origin)
    }

    fn triangle_spots(&self, triangles: impl IntoIterator<Item = u32>) -> Spots {
        Spots {
            triangles: triangles
                .into_iter()
                .map(|t| self.corners[t as usize].map(|p| self.place(p)))
                .collect(),
            edges: Vec::new(),
        }
    }

    fn edge_spots(&self, edges: &[[u32; 2]]) -> Spots {
        Spots {
            triangles: Vec::new(),
            edges: edges
                .iter()
                .map(|&[a, b]| {
                    let [a, b, _] = self.mesh.corners([a, b, b]);
                    [self.place(a), self.place(b)]
                })
                .collect(),
        }
    }

    fn shells(&self) -> Vec<Shell> {
        let mut faulty = vec![false; self.mesh.points.len()];
        let faults = &self.mesh.faults;
        for edge in faults
            .open
            .iter()
            .chain(&faults.crowded)
            .chain(&faults.twisted)
        {
            for &point in edge {
                faulty[point as usize] = true;
            }
        }
        let mut shells: Vec<(Shell, DVec3, DVec3)> = self
            .mesh
            .shells()
            .into_iter()
            .map(|triangles| {
                let points = || triangles.iter().flat_map(|&t| self.corners[t as usize]);
                let low = points().fold(DVec3::INFINITY, DVec3::min);
                let high = points().fold(DVec3::NEG_INFINITY, DVec3::max);
                let closed = !triangles
                    .iter()
                    .flat_map(|&t| self.mesh.triangles[t as usize])
                    .any(|point| faulty[point as usize]);
                let volume = self.mesh.signed_volume(triangles.iter().copied());
                let kind = if closed && volume < 0.0 {
                    ShellKind::InsideOut
                } else {
                    ShellKind::Piece
                };
                let shell = Shell {
                    triangles,
                    kind,
                    volume,
                };
                (shell, low, high)
            })
            .collect();
        for i in 0..shells.len() {
            let (ref shell, low, high) = shells[i];
            // Boxes are quick to compare and rule out most, but a peg standing
            // in a bore has its box inside the ring's box too.
            let inside = shell.kind == ShellKind::InsideOut
                && shells.iter().any(|(other, other_low, other_high)| {
                    other.volume > 0.0 && other_low.cmple(low).all() && other_high.cmpge(high).all()
                })
                && self.lies_in_solid(&shell.triangles);
            if inside {
                shells[i].0.kind = ShellKind::Hollow;
            }
        }
        shells.into_iter().map(|(shell, ..)| shell).collect()
    }

    /// Whether an inside-out shell is the wall of a hollow, with material of
    /// other shells all around it.
    fn lies_in_solid(&self, shell: &[u32]) -> bool {
        const SAMPLES: usize = 8;
        let mut near = Vec::new();
        let count = shell.len().min(SAMPLES);
        (0..count).all(|i| {
            let triangle = shell[i * shell.len() / count] as usize;
            let [a, b, c] = self.corners[triangle];
            // The faces of a hollow point into it, away from walls it touches.
            let point =
                (a + b + c) / 3.0 + self.normals[triangle].normalize_or_zero() * OFF_SURFACE_MM;
            // Triangles of a shell are listed in order.
            self.depth(point, |t| shell.binary_search(&t).is_ok(), &mut near) > 0
        })
    }

    /// How many solids a point lies in: 1 in a plain one, 2 where two overlap,
    /// and 0 outside or in a hollow. Counts the faces a ray from the point
    /// leaves through, less those it enters by. Ignores triangles that `skip`
    /// picks. `near` is scratch space.
    fn depth(&self, point: DVec3, skip: impl Fn(u32) -> bool, near: &mut Vec<u32>) -> i32 {
        /// Well off the axes and diagonals that edges of parts run along.
        const DIRECTIONS: [DVec3; 4] = [
            DVec3::new(0.310_6, 0.538_1, 0.783_6),
            DVec3::new(-0.713_9, 0.261_7, 0.649_5),
            DVec3::new(0.476_3, -0.827_9, 0.296_1),
            DVec3::new(-0.187_3, -0.398_7, -0.897_8),
        ];
        let reach = 2.0 * (self.high - self.low).length();
        let mut depth = 0;
        for direction in DIRECTIONS {
            self.tree
                .query_segment(point, point + direction * reach, 0.0, near);
            depth = 0;
            let mut clean = true;
            for &triangle in near.iter().filter(|&&t| !skip(t)) {
                let hit = ray_hits(point, direction, self.corners[triangle as usize]);
                if let Some(hit) = hit.filter(|hit| hit.distance > 0.0) {
                    clean &= !hit.on_edge;
                    depth += if direction.dot(self.normals[triangle as usize]) > 0.0 {
                        1
                    } else {
                        -1
                    };
                }
            }
            // Through an edge a ray meets both faces beside it, or neither.
            // Another direction settles it.
            if clean {
                break;
            }
        }
        depth
    }

    fn closed_surface(&self, shells: &[Shell]) -> Option<Finding> {
        let faults = &self.mesh.faults;
        let inside_out = shells
            .iter()
            .filter(|shell| shell.kind == ShellKind::InsideOut);
        let (message, spots) = if !faults.open.is_empty() {
            (
                match faults.open.len() {
                    1 => "1 edge is open. Fill the hole, or the slicer closes it its own way."
                        .to_owned(),
                    count => format!(
                        "{count} edges are open. Fill the holes, or the slicer closes them \
                         its own way."
                    ),
                },
                self.edge_spots(&faults.open),
            )
        } else if !faults.crowded.is_empty() {
            (
                match faults.crowded.len() {
                    1 => "Solids touch along 1 edge. Join them properly or move them apart."
                        .to_owned(),
                    count => format!(
                        "Solids touch along {count} edges. Join them properly or move them apart."
                    ),
                },
                self.edge_spots(&faults.crowded),
            )
        } else if !faults.twisted.is_empty() {
            (
                "Some faces point inwards. Recalculate the normals so they all point out."
                    .to_owned(),
                self.edge_spots(&faults.twisted),
            )
        } else if inside_out.clone().next().is_some() {
            (
                "A piece is inside out. Recalculate its normals so its faces point out.".to_owned(),
                self.triangle_spots(inside_out.flat_map(|shell| shell.triangles.iter().copied())),
            )
        } else {
            return None;
        };
        Some(Finding {
            check: PrintCheck::ClosedSurface,
            severity: Severity::Problem,
            message,
            spots,
        })
    }

    fn separate_pieces(&self, shells: &[Shell]) -> Option<Finding> {
        let count = shells
            .iter()
            .filter(|shell| shell.kind != ShellKind::Hollow)
            .count();
        (count > 1).then(|| Finding {
            check: PrintCheck::SeparatePieces,
            severity: Severity::Note,
            message: format!("This is {count} separate pieces. Join them if it should be one."),
            spots: Spots::default(),
        })
    }

    fn hidden_void(&self, shells: &[Shell]) -> Option<Finding> {
        let hollows = shells
            .iter()
            .filter(|shell| shell.kind == ShellKind::Hollow);
        let count = hollows.clone().count();
        if count == 0 {
            return None;
        }
        let size: f64 = hollows.clone().map(|shell| -shell.volume).sum();
        let size = volume(size * 1.0e-9, self.units);
        Some(Finding {
            check: PrintCheck::HiddenVoid,
            severity: Severity::Warning,
            message: if count == 1 {
                format!(
                    "There is a sealed hollow of {size} inside. Supports in it cannot come out."
                )
            } else {
                format!(
                    "There are {count} sealed hollows inside, {size} in all. Supports in them \
                     cannot come out."
                )
            },
            spots: self.triangle_spots(hollows.flat_map(|shell| shell.triangles.iter().copied())),
        })
    }

    /// Measure straight in from points all over the surface to the face on the
    /// other side.
    fn thin_wall(&self, printer: &Printer) -> Option<Finding> {
        // Sizes come from `f32` metres, so 0.8 mm may arrive as 0.7999.
        const ROUNDING: f64 = 1.0e-3;
        /// Cosine of 15 degrees. A longer taper than that is a thin wall for
        /// most of its length, sharp or not.
        const SHARP: f64 = 0.965_925_826_289_068_3;
        const NEAR: f64 = 1.0e-3;
        let nozzle = mm(printer.nozzle);
        let limit = 2.0 * nozzle * (1.0 - ROUNDING);
        let tree = &self.tree;
        // What is inside is only known where the surface is whole.
        let faults = &self.mesh.faults;
        let whole = faults.open.is_empty() && faults.twisted.is_empty();
        let mut near = Vec::new();
        let mut hits = Vec::new();
        let mut thinnest = f64::INFINITY;
        let mut thin = BTreeSet::new();
        for (triangle, point) in self.samples() {
            let inward = -self.normals[triangle as usize].normalize_or_zero();
            tree.query_segment(point, point + inward * limit, 0.0, &mut near);
            hits.clear();
            hits.extend(
                near.iter()
                    .filter(|&&other| other != triangle)
                    .filter_map(|&other| {
                        let hit = ray_hits(point, inward, self.corners[other as usize])?;
                        (hit.distance > 0.0 && hit.distance < limit)
                            .then_some((hit.distance, other))
                    }),
            );
            if hits.is_empty() {
                continue;
            }
            hits.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
            // Solids that overlap print as one, so the skin of one inside the
            // other is neither side of a wall. That starts in the open and ends
            // where all material does.
            let mut depth_at =
                |distance| self.depth(point + inward * distance, |_| false, &mut near);
            if whole && depth_at(-OFF_SURFACE_MM) != 0 {
                continue;
            }
            let hit = hits.iter().copied().find(|&(distance, other)| {
                !whole
                    || inward.dot(self.normals[other as usize]) > 0.0
                        && depth_at(distance + OFF_SURFACE_MM) <= 0
            });
            let Some((distance, other)) = hit else {
                continue;
            };
            let across = self.normals[other as usize].normalize_or_zero();
            let facing = inward.dot(across);
            // A face seen from outside belongs to another piece, and one over
            // 60 degrees off is the side of a corner, not a wall.
            if facing <= 0.5 + ROUNDING {
                continue;
            }
            // Every sharp edge gets as thin as one likes at its tip. That is
            // only a wall when it stays thin further in than a wall is wide.
            let closing = across - inward * facing;
            let to_tip = distance * facing / closing.length();
            if to_tip < limit {
                continue;
            }
            // Nor is a ramp a wall when its faces really run out into an edge.
            // Cut short, they leave a face as thin as it looks.
            if facing < SHARP {
                let tip = point + closing.normalize_or_zero() * to_tip * 0.98;
                tree.query_box(tip - NEAR, tip + NEAR, &mut near);
                if near.iter().any(|&t| {
                    ray_hits(tip, inward, self.corners[t as usize])
                        .is_some_and(|hit| hit.distance.abs() <= NEAR)
                }) {
                    continue;
                }
            }
            thinnest = thinnest.min(distance);
            thin.extend([triangle, other]);
        }
        if thin.is_empty() {
            return None;
        }
        Some(Finding {
            check: PrintCheck::ThinWall,
            severity: if thinnest < nozzle * (1.0 - ROUNDING) {
                Severity::Problem
            } else {
                Severity::Warning
            },
            message: format!(
                "Wall is {} at its thinnest. Make it at least {}.",
                self.label(thinnest),
                self.label(2.0 * nozzle)
            ),
            spots: self.triangle_spots(thin),
        })
    }

    /// Points on the surface with the triangle each lies in: one in the middle
    /// of every triangle when there are few, so a small face is never missed,
    /// and the rest spread evenly over the area.
    fn samples(&self) -> Vec<(u32, DVec3)> {
        const COUNT: usize = 4_000;
        let mut samples = Vec::with_capacity(COUNT);
        if self.corners.len() <= COUNT / 2 {
            samples.extend(
                self.corners
                    .iter()
                    .enumerate()
                    .map(|(index, &[a, b, c])| (index as u32, (a + b + c) / 3.0)),
            );
        }
        let mut total = 0.0;
        let areas: Vec<f64> = self
            .normals
            .iter()
            .map(|normal| {
                total += normal.length();
                total
            })
            .collect();
        let count = COUNT - samples.len();
        for i in 0..count {
            let target = (i as f64 + 0.5) / count as f64 * total;
            let index = areas
                .partition_point(|&area| area < target)
                .min(areas.len() - 1);
            // A sequence that fills the triangle evenly and is the same on
            // every run (Martin Roberts, R2).
            let mut u = (i as f64 * 0.754_877_666_246_692_7).fract();
            let mut v = (i as f64 * 0.569_840_290_998_053_2).fract();
            if u + v > 1.0 {
                (u, v) = (1.0 - u, 1.0 - v);
            }
            let [a, b, c] = self.corners[index];
            samples.push((index as u32, a + (b - a) * u + (c - a) * v));
        }
        samples
    }

    fn overhang(&self, printer: &Printer) -> Option<Finding> {
        /// Sine of 45.5 degrees: a chamfer drawn at 45 is not an overhang.
        const STEEP: f64 = 0.713_250_449_154_181_5;
        const LEAST_MM2: f64 = 20.0;
        // The first layer and a half rests on the bed.
        let clear = self.low.z + 1.5 * mm(printer.layer);
        let mut total = 0.0;
        let mut steep = Vec::new();
        for (index, normal) in self.normals.iter().enumerate() {
            let double_area = normal.length();
            if normal.z >= -STEEP * double_area {
                continue;
            }
            let share = share_above(self.corners[index].map(|p| p.z), clear);
            if share > 0.0 {
                total += share * double_area / 2.0;
                steep.push(index as u32);
            }
        }
        (total > LEAST_MM2).then(|| Finding {
            check: PrintCheck::Overhang,
            severity: Severity::Note,
            message: format!(
                "{} hangs over by more than 45°. Turn it over or print it with supports.",
                area(total * 1.0e-6, self.units)
            ),
            spots: self.triangle_spots(steep),
        })
    }

    fn bed_contact(&self, printer: &Printer) -> Option<Finding> {
        const LEAST_MM2: f64 = 50.0;
        const LEAST_SHARE: f64 = 0.05;
        // A quarter of a layer is squeezed flat by the first one.
        let bed = self.low.z + 0.25 * mm(printer.layer);
        let mut total = 0.0;
        let mut touching = Vec::new();
        for (index, normal) in self.normals.iter().enumerate() {
            if normal.z < 0.0 && self.corners[index].iter().all(|p| p.z <= bed) {
                total += -normal.z / 2.0;
                touching.push(index as u32);
            }
        }
        let size = self.high - self.low;
        let least = LEAST_MM2.max(size.x * size.y * LEAST_SHARE);
        (total < least).then(|| Finding {
            check: PrintCheck::BedContact,
            severity: Severity::Warning,
            message: if total > 0.0 {
                format!(
                    "Only {} touches the bed. Lay a flat face down or add a brim.",
                    area(total * 1.0e-6, self.units)
                )
            } else {
                "It touches the bed at a point or an edge. Lay a flat face down or use supports."
                    .into()
            },
            spots: self.triangle_spots(touching),
        })
    }

    fn size(&self, printer: &Printer) -> Option<Finding> {
        const SLACK_MM: f64 = 1.0e-3;
        let size = self.high - self.low;
        let bed = printer.size.as_dvec3() * 1000.0;
        let fits = |x: f64, y: f64| x <= bed.x + SLACK_MM && y <= bed.y + SLACK_MM;
        // A quarter turn on the bed is free.
        if size.z <= bed.z + SLACK_MM && (fits(size.x, size.y) || fits(size.y, size.x)) {
            return None;
        }
        Some(Finding {
            check: PrintCheck::Size,
            severity: Severity::Problem,
            message: format!(
                "It is {} and the printer takes {}. Turn it, or split it into parts.",
                self.sizes(size),
                self.sizes(bed)
            ),
            spots: Spots::default(),
        })
    }

    fn scale(&self) -> Option<Finding> {
        const SMALLEST_MM: f64 = 1.0;
        const LARGEST_MM: f64 = 2_000.0;
        let side = (self.high - self.low).max_element();
        (!(SMALLEST_MM..=LARGEST_MM).contains(&side)).then(|| Finding {
            check: PrintCheck::Units,
            severity: Severity::Warning,
            message: format!(
                "Its longest side is {}. Check that it was made in the right unit.",
                self.label(side)
            ),
            spots: Spots::default(),
        })
    }
}

/// Where a ray meets a triangle.
struct Hit {
    distance: f64,
    /// So close to the rim that the triangle next to it may be met as well.
    on_edge: bool,
}

/// Where a ray meets a triangle, seen from either side. Rays through a shared
/// edge count for both faces, so none slips between them.
fn ray_hits(origin: DVec3, direction: DVec3, [a, b, c]: [DVec3; 3]) -> Option<Hit> {
    const EDGE: f64 = 1.0e-9;
    let (ab, ac) = (b - a, c - a);
    let p = direction.cross(ac);
    let determinant = ab.dot(p);
    if determinant.abs() <= f64::MIN_POSITIVE {
        return None;
    }
    let s = origin - a;
    let u = s.dot(p) / determinant;
    let q = s.cross(ab);
    let v = direction.dot(q) / determinant;
    let inside = u.min(v).min(1.0 - u - v);
    (inside >= -EDGE).then(|| Hit {
        distance: ac.dot(q) / determinant,
        on_edge: inside <= EDGE,
    })
}

/// The share of a triangle's area above `height`, from its corner heights.
fn share_above(mut z: [f64; 3], height: f64) -> f64 {
    z.sort_unstable_by(f64::total_cmp);
    let [low, middle, high] = z;
    if low >= height {
        1.0
    } else if high <= height {
        0.0
    } else if middle <= height {
        // Only the top corner is above.
        (high - height).powi(2) / ((high - low) * (high - middle))
    } else {
        1.0 - (height - low).powi(2) / ((high - low) * (middle - low))
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Finding, ObjectReport, PrintCheck, PrintCheckOptions, Printer, Severity, check, share_above,
    };
    use crate::units::{LengthUnit, Units};
    use crate::{BooleanOperation, Mesh, Primitive, Scene, Vec3};
    use glam::Mat4;

    /// A profile drawn from the front (millimetres, x right and y up, counter
    /// clockwise), `depth` millimetres deep.
    fn prism(profile: &[(f32, f32)], depth: f32) -> Mesh {
        let count = profile.len() as u32;
        let positions = [0.0, depth]
            .into_iter()
            .flat_map(|z| {
                profile
                    .iter()
                    .map(move |&(x, y)| Vec3::new(x, y, z) / 1000.0)
            })
            .collect();
        let mut faces = vec![
            (0..count).rev().collect::<Vec<u32>>(),
            (count..2 * count).collect(),
        ];
        for a in 0..count {
            let b = (a + 1) % count;
            faces.push(vec![a, b, b + count, a + count]);
        }
        Mesh::new(positions, faces)
    }

    fn block(x: f32, y: f32, z: f32) -> Mesh {
        prism(&[(0.0, 0.0), (x, 0.0), (x, y), (0.0, y)], z)
    }

    fn join(mesh: &mut Mesh, other: &Mesh, at: Vec3) {
        mesh.append(other, Mat4::from_translation(at / 1000.0))
            .unwrap();
    }

    fn inside_out(mut mesh: Mesh) -> Mesh {
        mesh.faces.iter_mut().for_each(|face| face.reverse());
        mesh
    }

    fn scene_with(mesh: Mesh) -> (Scene, u64) {
        let mut scene = Scene::empty();
        let id = scene.add(Primitive::Cube);
        *scene.object_mesh_mut(id).unwrap() = mesh;
        (scene, id)
    }

    fn report(mesh: Mesh) -> ObjectReport {
        let (scene, _) = scene_with(mesh);
        check(&scene, &PrintCheckOptions::default())
            .unwrap()
            .remove(0)
    }

    fn found(report: &ObjectReport, kind: PrintCheck) -> Option<&Finding> {
        report.findings.iter().find(|finding| finding.check == kind)
    }

    #[test]
    fn a_plain_block_is_ready() {
        for mesh in [
            block(20.0, 20.0, 20.0),
            block(256.0, 30.0, 256.0),
            block(40.0, 20.0, 1.3),
        ] {
            let report = report(mesh);
            assert_eq!(report.findings, []);
            assert_eq!(report.summary(), "Closed solid, ready to print");
        }
    }

    #[test]
    fn thin_walls_are_measured() {
        let wall = report(block(40.0, 0.6, 20.0));
        let finding = found(&wall, PrintCheck::ThinWall).unwrap();
        assert_eq!(finding.severity, Severity::Warning);
        assert_eq!(
            finding.message,
            "Wall is 0.6 mm at its thinnest. Make it at least 0.8 mm."
        );
        let (low, high) = finding.spots.bounds().unwrap();
        assert!((high - low - Vec3::new(0.040, 0.000_6, 0.020)).length() < 1.0e-6);

        // Three times as thin as a line, on a fin that is a thousandth of the
        // surface of the part it stands on.
        let fin = prism(
            &[
                (0.0, 0.0),
                (100.0, 0.0),
                (100.0, 20.0),
                (50.13, 20.0),
                (50.13, 21.0),
                (50.0, 21.0),
                (50.0, 20.0),
                (0.0, 20.0),
            ],
            100.0,
        );
        let fin = report(fin);
        let finding = found(&fin, PrintCheck::ThinWall).unwrap();
        assert_eq!(finding.severity, Severity::Problem);
        assert!(finding.message.starts_with("Wall is 0.13 mm"));
        assert_eq!(fin.worst(), Some(Severity::Problem));
        assert_eq!(fin.summary(), finding.message);

        // Exactly two lines is enough, and one line only just.
        assert_eq!(
            found(&report(block(40.0, 0.8, 20.0)), PrintCheck::ThinWall),
            None
        );
        let single = report(block(40.0, 0.4, 20.0));
        assert_eq!(
            found(&single, PrintCheck::ThinWall).unwrap().severity,
            Severity::Warning
        );
    }

    #[test]
    fn sharp_edges_are_not_walls_but_thin_wedges_are() {
        let gusset = prism(&[(0.0, 0.0), (20.0, 0.0), (0.0, 20.0)], 10.0);
        assert_eq!(report(gusset).findings, []);
        // Five degrees: under two lines for the last 9 mm.
        let wedge = prism(&[(0.0, 0.0), (40.0, 0.0), (0.0, 3.5)], 10.0);
        assert!(found(&report(wedge), PrintCheck::ThinWall).is_some());
        // A ramp of 30 degrees ends in an edge, unless it is cut short.
        let slope = 1.0 / 3f32.sqrt();
        let ramp = |end: f32| {
            let mut profile = vec![(0.0, 0.0), (20.0 - end, 0.0)];
            if end > 0.0 {
                profile.push((20.0 - end, end * slope));
            }
            profile.push((0.0, 20.0 * slope));
            report(prism(&profile, 30.0))
        };
        assert_eq!(ramp(0.0).findings, []);
        let blunt = ramp(1.0);
        let finding = found(&blunt, PrintCheck::ThinWall).unwrap();
        assert!(
            finding.message.starts_with("Wall is 0.58 mm"),
            "{}",
            finding.message
        );
        // A tube with a 0.5 mm wall.
        let mut tube = Mesh::primitive(Primitive::Cylinder);
        tube.positions.iter_mut().for_each(|p| *p *= 0.01);
        let mut bore = tube.clone();
        bore.positions
            .iter_mut()
            .for_each(|p| *p = Vec3::new(p.x * 0.95, p.y * 1.1, p.z * 0.95));
        let tube = tube
            .boolean(&bore, BooleanOperation::Difference, &Default::default())
            .unwrap();
        let tube = report(tube);
        let finding = found(&tube, PrintCheck::ThinWall).unwrap();
        assert!(
            finding.message.starts_with("Wall is 0.5 mm"),
            "{}",
            finding.message
        );
        assert_eq!(found(&tube, PrintCheck::ClosedSurface), None);
    }

    #[test]
    fn overhangs_count_what_is_off_the_bed() {
        // Sides that lean out by 60 degrees, 20 mm long and 20 mm deep.
        let lean = 10.0 * 3f32.sqrt();
        let funnel = prism(
            &[(0.0, 0.0), (20.0, 0.0), (20.0 + lean, 10.0), (0.0, 10.0)],
            20.0,
        );
        let funnel = report(funnel);
        let finding = found(&funnel, PrintCheck::Overhang).unwrap();
        assert_eq!(finding.severity, Severity::Note);
        // 400 mm² less the lowest 0.3 mm of ten.
        assert_eq!(
            finding.message,
            "388 mm² hangs over by more than 45°. Turn it over or print it with supports."
        );
        assert_eq!(funnel.findings.len(), 1);
        let chamfer = prism(&[(0.0, 0.0), (20.0, 0.0), (30.0, 10.0), (0.0, 10.0)], 20.0);
        assert_eq!(report(chamfer).findings, []);

        assert_eq!(share_above([0.0, 0.0, 10.0], 5.0), 0.25);
        assert_eq!(share_above([10.0, 0.0, 10.0], 5.0), 0.75);
        assert_eq!(share_above([3.0, 0.0, 10.0], 0.0), 1.0);
        assert_eq!(share_above([3.0, 0.0, 10.0], 10.0), 0.0);
        let steps = 100_000;
        let sum: f64 = (0..steps)
            .map(|i| {
                share_above(
                    [3.0, 0.0, 10.0],
                    (f64::from(i) + 0.5) / f64::from(steps) * 10.0,
                )
            })
            .sum::<f64>()
            / f64::from(steps)
            * 10.0;
        // The mean height of a triangle is the mean of its corners.
        assert!((sum - 13.0 / 3.0).abs() < 1.0e-6, "{sum}");
    }

    #[test]
    fn open_and_broken_surfaces_are_problems_with_a_place() {
        let mut open = block(10.0, 20.0, 30.0);
        // The front, whose edges are 10 and 20 mm long.
        open.faces.remove(1);
        let (mut scene, id) = scene_with(open);
        let transform = &mut scene.object_mut(id).unwrap().transform;
        transform.translation = Vec3::new(1.0, 2.0, 3.0);
        transform.scale.x = -1.0;
        let report = check(&scene, &PrintCheckOptions::default())
            .unwrap()
            .remove(0);
        let finding = found(&report, PrintCheck::ClosedSurface).unwrap();
        assert_eq!(finding.severity, Severity::Problem);
        assert!(finding.message.starts_with("4 edges are open."));
        assert_eq!(finding.spots.edges.len(), 4);
        let (low, high) = finding.spots.bounds().unwrap();
        assert!(
            (low - Vec3::new(0.99, 2.0, 3.03)).length() < 1.0e-6,
            "{low}"
        );
        assert!(
            (high - Vec3::new(1.0, 2.02, 3.03)).length() < 1.0e-6,
            "{high}"
        );

        let mut touching = block(10.0, 10.0, 10.0);
        join(
            &mut touching,
            &block(10.0, 10.0, 10.0),
            Vec3::new(10.0, 10.0, 0.0),
        );
        let touching = self::report(touching);
        let finding = found(&touching, PrintCheck::ClosedSurface).unwrap();
        assert!(finding.message.starts_with("Solids touch along 1 edge."));

        let mut twisted = block(10.0, 10.0, 10.0);
        twisted.faces[2].reverse();
        let twisted = self::report(twisted);
        let finding = found(&twisted, PrintCheck::ClosedSurface).unwrap();
        assert!(finding.message.starts_with("Some faces point inwards."));
    }

    #[test]
    fn hollows_and_pieces_are_told_apart() {
        let mut hollow = block(20.0, 20.0, 20.0);
        let inner = inside_out(block(5.0, 5.0, 5.0));
        join(&mut hollow, &inner, Vec3::splat(7.0));
        let hollow = report(hollow);
        assert_eq!(
            found(&hollow, PrintCheck::HiddenVoid).unwrap().message,
            "There is a sealed hollow of 125 mm³ inside. Supports in it cannot come out."
        );
        assert_eq!(found(&hollow, PrintCheck::SeparatePieces), None);
        assert_eq!(found(&hollow, PrintCheck::ClosedSurface), None);

        let mut pair = block(20.0, 20.0, 20.0);
        join(&mut pair, &block(5.0, 20.0, 5.0), Vec3::new(30.0, 0.0, 0.0));
        let pair = report(pair);
        assert_eq!(pair.findings.len(), 1);
        assert_eq!(
            pair.summary(),
            "This is 2 separate pieces. Join them if it should be one."
        );

        let mut wrong = block(20.0, 20.0, 20.0);
        join(&mut wrong, &inner, Vec3::new(30.0, 0.0, 0.0));
        let wrong = report(wrong);
        let finding = found(&wrong, PrintCheck::ClosedSurface).unwrap();
        assert!(finding.message.starts_with("A piece is inside out."));
        assert_eq!(finding.spots.triangles.len(), 12);
        assert_eq!(found(&wrong, PrintCheck::HiddenVoid), None);
    }

    /// A block with a square hole through it, 40 mm across and 10 mm high.
    fn frame(hole: f32) -> Mesh {
        let mut cut = block(hole, 20.0, hole);
        let inset = (40.0 - hole) / 2.0;
        for p in &mut cut.positions {
            *p += Vec3::new(inset, -5.0, inset) / 1000.0;
        }
        block(40.0, 10.0, 40.0)
            .boolean(&cut, BooleanOperation::Difference, &Default::default())
            .unwrap()
    }

    #[test]
    fn a_piece_in_an_open_hole_is_not_a_hollow() {
        let peg = inside_out(block(5.0, 8.0, 5.0));
        // Free in the middle, and flush with the wall on one side.
        for x in [17.5, 8.0] {
            let mut ring = frame(24.0);
            join(&mut ring, &peg, Vec3::new(x, 0.0, 17.5));
            let ring = report(ring);
            let finding = found(&ring, PrintCheck::ClosedSurface).unwrap();
            assert!(finding.message.starts_with("A piece is inside out."));
            assert_eq!(finding.severity, Severity::Problem);
            assert_eq!(found(&ring, PrintCheck::HiddenVoid), None);
        }
        // The same shape in the material beside the hole is one.
        let mut ring = frame(20.0);
        join(&mut ring, &peg, Vec3::new(2.5, 1.0, 17.5));
        let ring = report(ring);
        assert_eq!(found(&ring, PrintCheck::ClosedSurface), None);
        assert!(found(&ring, PrintCheck::HiddenVoid).is_some());

        // Inside out within a hollow, where there is no material around it.
        let mut nested = block(30.0, 30.0, 30.0);
        join(
            &mut nested,
            &inside_out(block(20.0, 20.0, 20.0)),
            Vec3::splat(5.0),
        );
        let mut right = nested.clone();
        join(&mut right, &block(4.0, 4.0, 4.0), Vec3::splat(13.0));
        join(
            &mut nested,
            &inside_out(block(4.0, 4.0, 4.0)),
            Vec3::splat(13.0),
        );
        let nested = report(nested);
        assert!(found(&nested, PrintCheck::ClosedSurface).is_some());
        let hollow =
            "There is a sealed hollow of 8,000 mm³ inside. Supports in it cannot come out.";
        assert_eq!(
            found(&nested, PrintCheck::HiddenVoid).unwrap().message,
            hollow
        );
        let right = report(right);
        assert_eq!(found(&right, PrintCheck::ClosedSurface), None);
        assert_eq!(
            found(&right, PrintCheck::HiddenVoid).unwrap().message,
            hollow
        );
    }

    #[test]
    fn overlapping_solids_are_as_thick_as_both() {
        let pair = |a: Mesh, b: Mesh, at: Vec3| {
            let mut pair = a;
            join(&mut pair, &b, at);
            report(pair)
        };
        let cube = || block(20.0, 20.0, 20.0);
        for at in [
            Vec3::new(19.5, 0.0, 0.0),
            Vec3::new(19.5, 3.0, 4.0),
            Vec3::new(0.0, 0.0, 19.5),
            Vec3::new(19.7, 0.0, 19.7),
        ] {
            let pair = pair(cube(), cube(), at);
            assert_eq!(found(&pair, PrintCheck::ThinWall), None, "{at}");
            assert!(found(&pair, PrintCheck::SeparatePieces).is_some());
        }
        // Two sheets that are thin even together, and two that are not.
        let sheet = || block(40.0, 20.0, 0.4);
        let thin = pair(sheet(), sheet(), Vec3::new(0.0, 0.0, 0.2));
        assert_eq!(
            found(&thin, PrintCheck::ThinWall).unwrap().message,
            "Wall is 0.6 mm at its thinnest. Make it at least 0.8 mm."
        );
        let sheet = || block(40.0, 20.0, 0.6);
        let enough = pair(sheet(), sheet(), Vec3::new(0.0, 0.0, 0.5));
        assert_eq!(found(&enough, PrintCheck::ThinWall), None);
        // A sheet that sticks out of a block is thin where it is on its own.
        let fin = pair(cube(), block(0.5, 40.0, 20.0), Vec3::new(10.0, 0.0, 0.0));
        assert!(
            found(&fin, PrintCheck::ThinWall)
                .unwrap()
                .message
                .starts_with("Wall is 0.5 mm")
        );
        // The skin over a hollow is a wall between two shells.
        let skin = pair(
            cube(),
            inside_out(block(10.0, 10.0, 10.0)),
            Vec3::new(9.5, 5.0, 5.0),
        );
        assert_eq!(
            found(&skin, PrintCheck::ThinWall).unwrap().message,
            "Wall is 0.5 mm at its thinnest. Make it at least 0.8 mm."
        );
    }

    #[test]
    fn standing_and_size_follow_the_printer() {
        let mut ball = Mesh::primitive(Primitive::Sphere);
        ball.positions.iter_mut().for_each(|p| *p *= 0.02);
        let ball = report(ball);
        let finding = found(&ball, PrintCheck::BedContact).unwrap();
        assert!(finding.message.starts_with("It touches the bed at a point"));
        let peg = report(block(5.0, 40.0, 5.0));
        assert_eq!(
            peg.summary(),
            "Only 25 mm² touches the bed. Lay a flat face down or add a brim."
        );

        let long = report(block(300.0, 20.0, 40.0));
        assert_eq!(
            found(&long, PrintCheck::Size).unwrap().message,
            "It is 300 × 40 × 20 mm and the printer takes 256 × 256 × 256 mm. \
             Turn it, or split it into parts."
        );
        // It fits a bed that is long one way or the other.
        for size in [Vec3::new(0.35, 0.1, 0.1), Vec3::new(0.1, 0.35, 0.1)] {
            let (scene, _) = scene_with(block(300.0, 20.0, 40.0));
            let options = PrintCheckOptions {
                printer: Printer {
                    size,
                    ..Default::default()
                },
                ..Default::default()
            };
            assert_eq!(check(&scene, &options).unwrap()[0].findings, []);
        }

        let tiny = report(block(0.02, 0.02, 0.02));
        assert_eq!(
            found(&tiny, PrintCheck::Units).unwrap().message,
            "Its longest side is 0.02 mm. Check that it was made in the right unit."
        );
        // A cube of two metres, as if made in the wrong unit.
        let huge = report(block(2_500.0, 2_500.0, 2_500.0));
        assert!(found(&huge, PrintCheck::Units).is_some());
        assert!(found(&huge, PrintCheck::Size).is_some());
    }

    #[test]
    fn messages_use_the_document_unit_and_options_are_checked() {
        let (mut scene, id) = scene_with(block(40.0, 0.6, 20.0));
        let ground = scene.add(Primitive::Plane);
        scene.object_mut(ground).unwrap().name = "Ground".into();
        let mut options = PrintCheckOptions {
            units: Units::new(LengthUnit::Inch),
            ..Default::default()
        };
        let reports = check(&scene, &options).unwrap();
        assert_eq!(
            found(&reports[0], PrintCheck::ThinWall).unwrap().message,
            "Wall is 0.024 in at its thinnest. Make it at least 0.031 in."
        );
        assert_eq!(reports[1].name, "Ground");
        assert_eq!(reports[1].worst(), Some(Severity::Note));
        assert!(reports[1].summary().starts_with("This is flat"));
        *scene.object_mesh_mut(ground).unwrap() = Mesh::default();
        let reports = check(&scene, &options).unwrap();
        assert!(reports[1].summary().starts_with("This has no shape left"));

        options.selection = Some([id].into());
        assert_eq!(check(&scene, &options).unwrap().len(), 1);
        options.printer.nozzle = 0.0;
        assert_eq!(
            check(&scene, &options).unwrap_err().to_string(),
            "Give the nozzle a width above zero."
        );
        assert!(check(&Scene::empty(), &PrintCheckOptions::default()).is_err());
        let saved = serde_json::to_string(&Printer::default()).unwrap();
        assert_eq!(
            serde_json::from_str::<Printer>(&saved).unwrap(),
            Printer::default()
        );
        assert_eq!(
            serde_json::from_str::<Printer>("{}").unwrap(),
            Printer::default()
        );
    }
}
