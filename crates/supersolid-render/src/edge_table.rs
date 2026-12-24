//! Numbers for a mesh's polygon edges, so that what is known about an edge
//! lives in plain arrays.
//!
//! A mesh is prepared for display again on every frame of a drag that bends
//! it. Edges are therefore sorted into buckets by their lower vertex, with no
//! hashing and no tree: building is linear in the polygons, and a bucket
//! holds the handful of edges around one vertex.
use supersolid_core::Mesh;

/// Stands for no edge.
pub(crate) const NO_EDGE: u32 = u32::MAX;

pub(crate) struct EdgeTable {
    /// Where each vertex's edges to higher vertices start in `far`.
    first: Vec<u32>,
    /// The higher vertex of every edge, sorted within its bucket. An edge's
    /// number is its place here.
    far: Vec<u32>,
}

/// The edges of a polygon, lower vertex first.
pub(crate) fn polygon_edges(face: &[u32]) -> impl Iterator<Item = (u32, u32)> + '_ {
    let next = face.iter().skip(1).chain(face.first());
    face.iter()
        .zip(next)
        .filter(|(a, b)| a != b)
        .map(|(&a, &b)| (a.min(b), a.max(b)))
}

/// Every polygon with each of its edges, given [`EdgeTable::sides`].
pub(crate) fn polygon_sides<'a>(
    mesh: &'a Mesh,
    sides: &'a [u32],
) -> impl Iterator<Item = (usize, u32)> + 'a {
    let polygons = mesh
        .faces
        .iter()
        .enumerate()
        .flat_map(|(index, face)| std::iter::repeat_n(index, polygon_edges(face).count()));
    polygons.zip(sides.iter().copied())
}

impl EdgeTable {
    pub fn new(mesh: &Mesh) -> Self {
        let vertices = mesh.positions.len();
        let edges = || {
            mesh.faces
                .iter()
                .flat_map(|face| polygon_edges(face))
                .filter(|&(_, high)| (high as usize) < vertices)
        };
        let mut starts = vec![0u32; vertices + 1];
        for (low, _) in edges() {
            starts[low as usize + 1] += 1;
        }
        for vertex in 0..vertices {
            starts[vertex + 1] += starts[vertex];
        }
        let mut next = starts.clone();
        let mut far = vec![0u32; starts[vertices] as usize];
        for (low, high) in edges() {
            let slot = &mut next[low as usize];
            far[*slot as usize] = high;
            *slot += 1;
        }
        // Each edge once: buckets close up as repeats leave.
        let mut first = Vec::with_capacity(vertices + 1);
        let mut end = 0;
        for vertex in 0..vertices {
            let bucket = starts[vertex] as usize..starts[vertex + 1] as usize;
            far[bucket.clone()].sort_unstable();
            let start = end;
            for at in bucket {
                if end == start || far[end - 1] != far[at] {
                    far[end] = far[at];
                    end += 1;
                }
            }
            first.push(start as u32);
        }
        first.push(end as u32);
        far.truncate(end);
        Self { first, far }
    }

    pub fn len(&self) -> usize {
        self.far.len()
    }

    /// The number of the edge between two vertices, if a polygon has it.
    pub fn find(&self, a: u32, b: u32) -> Option<usize> {
        let (low, high) = (a.min(b) as usize, a.max(b));
        let start = *self.first.get(low)? as usize;
        let bucket = &self.far[start..*self.first.get(low + 1)? as usize];
        let at = if bucket.len() <= 16 {
            bucket.iter().position(|&far| far == high)?
        } else {
            bucket.binary_search(&high).ok()?
        };
        Some(start + at)
    }

    /// Every edge as its number and vertices, lower first.
    pub fn iter(&self) -> impl Iterator<Item = (usize, (u32, u32))> + '_ {
        self.first
            .windows(2)
            .enumerate()
            .flat_map(move |(low, range)| {
                (range[0] as usize..range[1] as usize)
                    .map(move |edge| (edge, (low as u32, self.far[edge])))
            })
    }

    /// The numbers of every polygon's edges, one after another in the order of
    /// [`polygon_edges`].
    pub fn sides(&self, mesh: &Mesh) -> Vec<u32> {
        mesh.faces
            .iter()
            .flat_map(|face| polygon_edges(face))
            .map(|(a, b)| self.find(a, b).map_or(NO_EDGE, |edge| edge as u32))
            .collect()
    }

    /// Which edges a wireframe draws, as [`Mesh::display_edges`] says: all of
    /// them, or in a grouped mesh those that are not inside one group.
    pub fn displayed(&self, mesh: &Mesh, sides: &[u32]) -> Vec<bool> {
        if !mesh.has_groups() {
            return vec![true; self.len()];
        }
        // (group of the first polygon, uses, every use in that group)
        let mut uses = vec![(0u32, 0u32, true); self.len()];
        for (face, edge) in polygon_sides(mesh, sides) {
            let group = mesh.groups[face];
            if let Some((first, count, same)) = uses.get_mut(edge as usize) {
                if *count == 0 {
                    *first = group;
                }
                *count += 1;
                *same &= *first == group;
            }
        }
        uses.into_iter()
            .map(|(_, count, same)| count < 2 || !same)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use supersolid_core::Primitive;

    fn shown(mesh: &Mesh) -> Vec<[u32; 2]> {
        let table = EdgeTable::new(mesh);
        let displayed = table.displayed(mesh, &table.sides(mesh));
        for (edge, (a, b)) in table.iter() {
            assert_eq!(table.find(a, b), Some(edge));
            assert_eq!(table.find(b, a), Some(edge));
        }
        table
            .iter()
            .filter(|(edge, _)| displayed[*edge])
            .map(|(_, (a, b))| [a, b])
            .collect()
    }

    #[test]
    fn a_table_shows_the_edges_the_mesh_does() {
        for primitive in [
            Primitive::Cube,
            Primitive::Cylinder,
            Primitive::Sphere,
            Primitive::Plane,
        ] {
            let mut mesh = Mesh::primitive(primitive);
            assert_eq!(shown(&mesh), mesh.edges());
            // Neighbouring polygons in pairs, as a tessellated face is.
            mesh.groups = (0..mesh.faces.len() as u32).map(|face| face / 2).collect();
            assert_eq!(shown(&mesh), mesh.display_edges());
        }
    }

    /// A cap triangulated from one corner has an edge to every other vertex.
    #[test]
    fn a_vertex_may_have_any_number_of_edges() {
        let rim = 5000u32;
        let mesh = Mesh {
            positions: (0..=rim)
                .map(|i| glam::Vec3::new(i as f32, (i * i % 7) as f32, 0.0))
                .collect(),
            faces: (1..rim).map(|i| vec![0, i, i + 1]).collect(),
            ..Default::default()
        };
        let table = EdgeTable::new(&mesh);
        assert_eq!(table.len() as u32, rim + rim - 1);
        assert!((1..=rim).all(|i| table.find(0, i).is_some()));
        assert_eq!(table.find(1, 3), None);
        assert_eq!(table.find(rim, rim + 9), None);
    }
}
