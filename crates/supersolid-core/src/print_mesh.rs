//! Meshes the way a slicer reads them: triangles in millimetres with Z up,
//! joined wherever faces meet. The 3MF writer and the print checks share this,
//! so what was checked is exactly what is written.
//!
//! Positions are whole steps of a grid. Five decimals of a millimetre are what
//! a 3MF file holds, and integers make joining, zero areas and the written text
//! exact, so the same scene gives the same file on every machine.
use crate::mesh::Triangulation;
use crate::scene::MeshInstance;
use crate::topology::FxHashMap;
use crate::{Mesh, Vec3};
use anyhow::{Result, ensure};
use glam::{DMat3, DVec3};

/// Grid steps in a millimetre.
pub(crate) const STEPS_PER_MM: f64 = 1.0e5;
/// Farthest a point may lie from its object's origin, in millimetres.
const MAX_MM: f64 = 1.0e9;
/// Largest number of triangles in one export or check, as for STL.
pub(crate) const MAX_TRIANGLES: usize = 2_000_000;
/// Distances, in grid steps, at which corners are joined. Faces of a part are
/// tessellated one by one, and rounding can put a shared corner on two
/// neighbouring steps, so a wider join is tried when the first leaves gaps.
const JOIN_STEPS: [i64; 3] = [1, 10, 100];

pub(crate) type GridPoint = [i64; 3];

/// App axes (metres, Y up) to print axes (millimetres, Z up). A rotation, so
/// it keeps the direction of every triangle.
pub(crate) fn to_print(p: DVec3) -> DVec3 {
    DVec3::new(p.x, -p.z, p.y) * 1000.0
}

/// The reverse of [`to_print`], for showing where a problem is.
pub(crate) fn to_app(p: DVec3) -> Vec3 {
    (DVec3::new(p.x, p.z, -p.y) / 1000.0).as_vec3()
}

pub(crate) fn to_grid(mm: DVec3) -> GridPoint {
    (mm * STEPS_PER_MM).round().to_array().map(|v| v as i64)
}

pub(crate) fn from_grid(point: GridPoint) -> DVec3 {
    DVec3::from_array(point.map(|v| v as f64)) / STEPS_PER_MM
}

/// An object's own rotation, scale and shear, apart from its position.
pub(crate) fn linear_part(instance: &MeshInstance) -> Result<(DMat3, DVec3)> {
    let matrix = instance.world_transform.as_dmat4();
    let linear = DMat3::from_mat4(matrix);
    let determinant = linear.determinant();
    ensure!(
        matrix.is_finite() && determinant.is_finite() && determinant != 0.0,
        "{} has no thickness along one axis. Give every axis a scale above zero.",
        instance.name
    );
    let origin = to_print(matrix.w_axis.truncate());
    ensure!(
        origin.abs().max_element() <= MAX_MM,
        "{} is too far away to print. Move it closer to the origin.",
        instance.name
    );
    Ok((linear, origin))
}

/// Edges a solid does not have, as pairs of points.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct EdgeFaults {
    /// A face on one side only.
    pub open: Vec<[u32; 2]>,
    /// More than two faces.
    pub crowded: Vec<[u32; 2]>,
    /// Two faces that disagree on which side is out.
    pub twisted: Vec<[u32; 2]>,
}

impl EdgeFaults {
    pub fn is_empty(&self) -> bool {
        self.open.is_empty() && self.crowded.is_empty() && self.twisted.is_empty()
    }

    pub fn len(&self) -> usize {
        self.open.len() + self.crowded.len() + self.twisted.len()
    }
}

/// One object, relative to its origin.
#[derive(Clone, Debug)]
pub(crate) struct PrintMesh {
    pub points: Vec<GridPoint>,
    pub triangles: Vec<[u32; 3]>,
    /// The mesh face each triangle came from.
    pub faces: Vec<u32>,
    pub faults: EdgeFaults,
}

impl PrintMesh {
    pub fn new(mesh: &Mesh, linear: DMat3, name: &str) -> Result<Self> {
        let grid: Vec<GridPoint> = mesh
            .positions
            .iter()
            .map(|p| {
                let mm = to_print(linear * p.as_dvec3());
                ensure!(
                    mm.is_finite() && mm.abs().max_element() <= MAX_MM,
                    "{name} is too large to print. Check the units it was made in."
                );
                Ok(to_grid(mm))
            })
            .collect::<Result<_>>()?;
        let mirrored = linear.determinant() < 0.0;
        let mut scratch = Triangulation::default();
        let mut corners = Vec::new();
        let mut faces = Vec::new();
        for (index, face) in mesh.faces.iter().enumerate() {
            for &[a, b, c] in mesh.triangulate_face(face, &mut scratch) {
                corners.push(if mirrored { [a, c, b] } else { [a, b, c] });
                faces.push(index as u32);
            }
        }
        let mut best: Option<Self> = None;
        for step in JOIN_STEPS {
            let joined = Self::joined(&grid, &corners, &faces, step);
            let closed = joined.is_closed();
            if best
                .as_ref()
                .is_none_or(|best| joined.faults.len() < best.faults.len())
            {
                best = Some(joined);
            }
            if closed {
                break;
            }
        }
        // JOIN_STEPS is not empty, so there is always a best.
        let mut best = best.unwrap_or_else(|| Self::joined(&grid, &corners, &faces, 1));
        // A solid turned inside out has a negative volume, which a slicer may
        // read as empty.
        if best.is_closed() && best.volume() < 0.0 {
            for triangle in &mut best.triangles {
                triangle.swap(1, 2);
            }
        }
        Ok(best)
    }

    fn joined(grid: &[GridPoint], corners: &[[u32; 3]], faces: &[u32], step: i64) -> Self {
        let (points, map) = join(grid, step);
        let mut mesh = Self {
            points,
            triangles: Vec::with_capacity(corners.len()),
            faces: Vec::with_capacity(corners.len()),
            faults: EdgeFaults::default(),
        };
        for (corner, &face) in corners.iter().zip(faces) {
            let triangle = corner.map(|i| map[i as usize]);
            let [a, b, c] = triangle;
            // Two corners in one point leave a line, whose neighbours meet
            // each other instead.
            if a != b && b != c && c != a {
                mesh.triangles.push(triangle);
                mesh.faces.push(face);
            }
        }
        mesh.turn_flat_triangles();
        mesh.drop_unused_points();
        mesh.faults = mesh.find_faults();
        mesh
    }

    /// Replace triangles whose corners lie on one line. Leaving them out would
    /// open the mesh, as the middle corner belongs to the faces on one side
    /// only. Swapping the diagonal with the face across the long side gives
    /// that face the corner, and both get an area.
    fn turn_flat_triangles(&mut self) {
        let mut flat: Vec<usize> = (0..self.triangles.len())
            .filter(|&t| self.is_flat(self.triangles[t]))
            .collect();
        if flat.is_empty() {
            return;
        }
        let mut owner: FxHashMap<[u32; 2], u32> = FxHashMap::default();
        for (index, &triangle) in self.triangles.iter().enumerate() {
            for edge in sides(triangle) {
                owner.insert(edge, index as u32);
            }
        }
        // Flat triangles may lie side by side, and each pass frees a neighbour.
        while !flat.is_empty() {
            let before = flat.len();
            flat.retain(|&t| !self.turn(t, &mut owner));
            if flat.len() == before {
                break;
            }
        }
        // What is left has no face to swap with. At the rim of an open mesh it
        // encloses nothing; elsewhere it still holds its neighbours together.
        flat.retain(|&t| {
            sides(self.triangles[t])
                .iter()
                .any(|&[u, v]| !owner.contains_key(&[v, u]))
        });
        for &t in flat.iter().rev() {
            self.triangles.swap_remove(t);
            self.faces.swap_remove(t);
        }
    }

    fn turn(&mut self, flat: usize, owner: &mut FxHashMap<[u32; 2], u32>) -> bool {
        let triangle = self.triangles[flat];
        let long = (0..3)
            .max_by_key(|&i| {
                let [a, b] = [triangle[i], triangle[(i + 1) % 3]].map(|p| self.points[p as usize]);
                squared_distance(a, b)
            })
            .unwrap_or(0);
        let [u, v, middle] = [0, 1, 2].map(|i| triangle[(long + i) % 3]);
        let Some(&across) = owner.get(&[v, u]) else {
            return false;
        };
        let across = across as usize;
        let Some(&far) = self.triangles[across].iter().find(|&&p| p != u && p != v) else {
            return false;
        };
        if across == flat
            || far == middle
            || owner.contains_key(&[middle, far])
            || owner.contains_key(&[far, middle])
        {
            return false;
        }
        let (first, second) = ([middle, u, far], [v, middle, far]);
        if self.is_flat(first) || self.is_flat(second) {
            return false;
        }
        for edge in sides(triangle)
            .into_iter()
            .chain(sides(self.triangles[across]))
        {
            owner.remove(&edge);
        }
        for (index, turned) in [(flat, first), (across, second)] {
            self.triangles[index] = turned;
            for edge in sides(turned) {
                owner.insert(edge, index as u32);
            }
        }
        // Both now lie in the plane of the face across.
        self.faces[flat] = self.faces[across];
        true
    }

    fn is_flat(&self, triangle: [u32; 3]) -> bool {
        let [a, b, c] = triangle.map(|i| self.points[i as usize]);
        let ab: [i128; 3] = std::array::from_fn(|i| i128::from(b[i]) - i128::from(a[i]));
        let ac: [i128; 3] = std::array::from_fn(|i| i128::from(c[i]) - i128::from(a[i]));
        (0..3).all(|i| {
            let (j, k) = ((i + 1) % 3, (i + 2) % 3);
            ab[j] * ac[k] == ab[k] * ac[j]
        })
    }

    fn drop_unused_points(&mut self) {
        let mut map = vec![u32::MAX; self.points.len()];
        let mut points = Vec::with_capacity(self.points.len());
        for corner in self.triangles.iter_mut().flatten() {
            let slot = &mut map[*corner as usize];
            if *slot == u32::MAX {
                *slot = points.len() as u32;
                points.push(self.points[*corner as usize]);
            }
            *corner = *slot;
        }
        self.points = points;
    }

    /// Every side of every triangle, lower point first, sorted so the sides
    /// that meet are next to each other.
    fn sorted_sides(&self) -> Vec<Side> {
        let mut all: Vec<Side> = self
            .triangles
            .iter()
            .enumerate()
            .flat_map(|(index, &triangle)| {
                sides(triangle).map(|[a, b]| Side {
                    edge: [a.min(b), a.max(b)],
                    forward: a < b,
                    triangle: index as u32,
                })
            })
            .collect();
        all.sort_unstable();
        all
    }

    fn find_faults(&self) -> EdgeFaults {
        let mut faults = EdgeFaults::default();
        for group in self.sorted_sides().chunk_by(|a, b| a.edge == b.edge) {
            match group {
                [a, b] if a.forward != b.forward => {}
                [_, _] => faults.twisted.push(group[0].edge),
                [_] => faults.open.push(group[0].edge),
                _ => faults.crowded.push(group[0].edge),
            }
        }
        faults
    }

    /// Whether every edge has exactly two faces that agree on what is outside.
    pub fn is_closed(&self) -> bool {
        self.faults.is_empty() && !self.triangles.is_empty()
    }

    /// Whether all of it lies in one plane, so it has nothing to print.
    pub fn is_sheet(&self) -> bool {
        // A micrometre: under any layer, over the rounding of a large sheet.
        const THIN_MM: f64 = 1.0e-3;
        let largest = self
            .triangles
            .iter()
            .map(|&triangle| self.corners(triangle))
            .map(|[a, b, c]| (a, (b - a).cross(c - a)))
            .max_by(|(_, m), (_, n)| m.length_squared().total_cmp(&n.length_squared()));
        let Some((origin, normal)) = largest else {
            return true;
        };
        let normal = normal.normalize_or_zero();
        self.points
            .iter()
            .all(|&p| (from_grid(p) - origin).dot(normal).abs() <= THIN_MM)
    }

    /// Corners in millimetres.
    pub fn corners(&self, triangle: [u32; 3]) -> [DVec3; 3] {
        triangle.map(|i| from_grid(self.points[i as usize]))
    }

    /// Enclosed volume in cubic millimetres; negative when inside out.
    pub fn volume(&self) -> f64 {
        self.signed_volume(0..self.triangles.len() as u32)
    }

    pub fn signed_volume(&self, triangles: impl IntoIterator<Item = u32>) -> f64 {
        // Measured from a point of the mesh, so a part far from its origin
        // does not lose digits.
        let origin = self.points.first().map_or(DVec3::ZERO, |&p| from_grid(p));
        triangles
            .into_iter()
            .map(|t| {
                let [a, b, c] = self.corners(self.triangles[t as usize]).map(|p| p - origin);
                a.dot(b.cross(c)) / 6.0
            })
            .sum()
    }

    /// Lowest and highest corner, in millimetres.
    pub fn bounds(&self) -> (DVec3, DVec3) {
        self.points
            .iter()
            .map(|&p| from_grid(p))
            .fold((DVec3::INFINITY, DVec3::NEG_INFINITY), |(low, high), p| {
                (low.min(p), high.max(p))
            })
    }

    /// Triangles that hang together through shared edges, as one list each,
    /// in the order of their first triangle.
    pub fn shells(&self) -> Vec<Vec<u32>> {
        let mut parent: Vec<u32> = (0..self.triangles.len() as u32).collect();
        fn root(parent: &mut [u32], mut item: u32) -> u32 {
            while parent[item as usize] != item {
                parent[item as usize] = parent[parent[item as usize] as usize];
                item = parent[item as usize];
            }
            item
        }
        for pair in self.sorted_sides().windows(2) {
            if pair[0].edge == pair[1].edge {
                let a = root(&mut parent, pair[0].triangle);
                let b = root(&mut parent, pair[1].triangle);
                // The lower index stays root, which keeps the order stable.
                parent[a.max(b) as usize] = a.min(b);
            }
        }
        let mut shells: Vec<Vec<u32>> = Vec::new();
        let mut shell_of = vec![u32::MAX; parent.len()];
        for triangle in 0..parent.len() as u32 {
            let root = root(&mut parent, triangle) as usize;
            if shell_of[root] == u32::MAX {
                shell_of[root] = shells.len() as u32;
                shells.push(Vec::new());
            }
            shells[shell_of[root] as usize].push(triangle);
        }
        shells
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Side {
    edge: [u32; 2],
    forward: bool,
    triangle: u32,
}

fn sides([a, b, c]: [u32; 3]) -> [[u32; 2]; 3] {
    [[a, b], [b, c], [c, a]]
}

fn squared_distance(a: GridPoint, b: GridPoint) -> i128 {
    (0..3)
        .map(|i| {
            let d = i128::from(a[i]) - i128::from(b[i]);
            d * d
        })
        .sum()
}

/// Join points closer than `step` grid steps along every axis. Returns the
/// points that are left and where each input point went.
fn join(grid: &[GridPoint], step: i64) -> (Vec<GridPoint>, Vec<u32>) {
    let mut points: Vec<GridPoint> = Vec::with_capacity(grid.len());
    let mut cells: FxHashMap<GridPoint, u32> = FxHashMap::default();
    let map = grid
        .iter()
        .map(|&point| {
            let cell = point.map(|v| v.div_euclid(step));
            // One step means equal points, which share a cell.
            let near = if step == 1 {
                cells.get(&cell).copied()
            } else {
                neighbours(cell)
                    .filter_map(|cell| cells.get(&cell).copied())
                    .find(|&i| {
                        let other = points[i as usize];
                        (0..3).all(|axis| (other[axis] - point[axis]).abs() < step)
                    })
            };
            near.unwrap_or_else(|| {
                let index = points.len() as u32;
                points.push(point);
                // A cell keeps its first point. Another one in the same cell
                // is closer than a step, so it was joined above.
                cells.entry(cell).or_insert(index);
                index
            })
        })
        .collect();
    (points, map)
}

fn neighbours(cell: GridPoint) -> impl Iterator<Item = GridPoint> {
    (0..27).map(move |i| {
        [
            cell[0] + i % 3 - 1,
            cell[1] + i / 3 % 3 - 1,
            cell[2] + i / 9 - 1,
        ]
    })
}

#[cfg(test)]
mod tests {
    use super::{PrintMesh, STEPS_PER_MM, from_grid, join, to_app, to_grid, to_print};
    use crate::{Mesh, Primitive, Vec3};
    use glam::{DMat3, DVec3, Mat4};

    fn print(mesh: &Mesh) -> PrintMesh {
        PrintMesh::new(mesh, DMat3::IDENTITY, "Test").unwrap()
    }

    /// Every face with its own corners, as a part is tessellated.
    fn split_faces(mesh: &Mesh, noise: f32) -> Mesh {
        let mut split = Mesh::default();
        for (index, face) in mesh.faces.iter().enumerate() {
            let start = split.positions.len() as u32;
            let nudge = Vec3::splat(noise * (index % 3) as f32);
            split.positions.extend(
                face.iter()
                    .map(|&i| mesh.positions[i as usize] * 0.01 + nudge),
            );
            split
                .faces
                .push((0..face.len() as u32).map(|i| start + i).collect());
        }
        split
    }

    #[test]
    fn app_axes_turn_into_print_axes_and_back() {
        let p = DVec3::new(0.001, 0.002, 0.003);
        assert_eq!(to_print(p), DVec3::new(1.0, -3.0, 2.0));
        assert_eq!(to_app(to_print(p)), p.as_vec3());
        assert_eq!(to_grid(DVec3::splat(-0.000_016)), [-2; 3]);
        assert_eq!(from_grid([STEPS_PER_MM as i64; 3]), DVec3::ONE);
    }

    #[test]
    fn faces_that_meet_are_joined_into_a_closed_solid() {
        for primitive in [Primitive::Cube, Primitive::Sphere, Primitive::Cylinder] {
            let mesh = Mesh::primitive(primitive);
            // A tenth of a micrometre is the rounding of a part a metre long.
            for noise in [0.0, 1.0e-9, 1.0e-7] {
                let print = print(&split_faces(&mesh, noise));
                assert!(print.is_closed(), "{primitive:?} {noise}");
                assert_eq!(print.points.len(), mesh.positions.len());
                assert!(print.volume() > 0.0 && !print.is_sheet());
                assert_eq!(print.shells().len(), 1);
            }
        }
        let cube = print(&split_faces(&Mesh::primitive(Primitive::Cube), 0.0));
        assert!((cube.volume() - 8000.0).abs() < 1.0e-6);
        assert_eq!(cube.bounds(), (DVec3::splat(-10.0), DVec3::splat(10.0)));
    }

    #[test]
    fn gaps_and_wrong_faces_are_found() {
        let mut open = Mesh::primitive(Primitive::Cube);
        open.faces.pop();
        let print_open = print(&open);
        assert_eq!(print_open.faults.open.len(), 4);
        assert!(!print_open.is_closed());

        let mut twisted = Mesh::primitive(Primitive::Cube);
        twisted.faces[0].reverse();
        assert_eq!(print(&twisted).faults.twisted.len(), 4);

        let mut inside_out = Mesh::primitive(Primitive::Cube);
        inside_out.faces.iter_mut().for_each(|face| face.reverse());
        let print_out = print(&inside_out);
        assert!(print_out.is_closed() && print_out.volume() > 0.0);

        // Two boxes that share one edge.
        let mut touching = Mesh::primitive(Primitive::Cube);
        let beside = Mat4::from_translation(Vec3::new(2.0, 2.0, 0.0));
        touching
            .append(&Mesh::primitive(Primitive::Cube), beside)
            .unwrap();
        let print_touching = print(&touching);
        assert_eq!(print_touching.faults.crowded.len(), 1);
        assert!(print(&Mesh::primitive(Primitive::Plane)).is_sheet());
    }

    #[test]
    fn mirroring_keeps_the_outside_out() {
        let cube = Mesh::primitive(Primitive::Cube);
        let mirrored = PrintMesh::new(
            &cube,
            DMat3::from_diagonal(DVec3::new(-1.0, 1.0, 1.0)),
            "Test",
        )
        .unwrap();
        assert!(mirrored.is_closed());
        let [a, b, c] = mirrored.corners(mirrored.triangles[0]);
        assert!(
            (b - a).cross(c - a).dot(a) > 0.0,
            "faces away from the centre"
        );
    }

    #[test]
    fn triangles_without_area_are_turned_not_dropped() {
        // A box whose top front edge has an extra corner that only the top
        // uses, joined to the front by a triangle on one line.
        let mut mesh = Mesh::primitive(Primitive::Cube);
        let middle = mesh.positions.len() as u32;
        mesh.positions.push(Vec3::new(0.0, 1.0, 1.0));
        let top = mesh.faces.iter().position(|f| *f == [3, 7, 6, 2]).unwrap();
        mesh.faces[top] = vec![3, 7, middle, 6, 2];
        mesh.faces.push(vec![middle, 7, 6]);
        let print = print(&mesh);
        assert!(print.is_closed(), "{:?}", print.faults);
        assert_eq!(print.triangles.len(), 14);
        assert!(!print.triangles.iter().any(|&t| print.is_flat(t)));
        assert!((print.volume() - 8.0e9).abs() < 1.0);
    }

    #[test]
    fn joining_reaches_across_cells_but_not_further() {
        let (points, map) = join(&[[9, 0, 0], [11, 0, 0], [25, 0, 0], [9, 0, 0]], 10);
        assert_eq!(map, [0, 0, 1, 0]);
        assert_eq!(points, [[9, 0, 0], [25, 0, 0]]);
        let (points, _) = join(&[[0, 0, 0], [1, 0, 0]], 1);
        assert_eq!(points.len(), 2);
    }
}
