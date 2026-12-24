//! 3MF files for slicers: millimetres, Z up, with names and colours.
//!
//! [`encode`] turns visible objects into the bytes of a file and touches no
//! disk, so the app, the browser and the command line share it. The same scene
//! always gives the same bytes. Each object is written around its own origin
//! with its rotation and scale applied, and placed by a build item, so a slicer
//! moves and copies it as a whole. Linked duplicates share one object, and
//! objects parented to the same empty become the parts of one.
//!
//! Format: 3MF Core Specification 1.3, <https://github.com/3MFConsortium/spec_core>.
use crate::gltf::linear_to_srgb;
use crate::print_mesh::{GridPoint, MAX_TRIANGLES, PrintMesh, STEPS_PER_MM, linear_part, to_grid};
use crate::scene::MeshInstance;
use crate::{Mesh, ObjectData, Scene, Vec3};
use anyhow::{Context, Result, ensure};
use flate2::{Compression, Crc, write::DeflateEncoder};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::io::Write as _;

/// How to write a 3MF file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ThreeMfOptions {
    /// Shown by slicers as the name of the project. Left out when empty.
    pub title: String,
    /// Export only these objects (and only the visible ones among them).
    pub selection: Option<BTreeSet<u64>>,
    /// A PNG picture that file browsers show.
    pub thumbnail: Option<Vec<u8>>,
}

/// A written 3MF file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreeMfExport {
    pub bytes: Vec<u8>,
    /// Names of the exported objects, in scene order.
    pub objects: Vec<String>,
    /// What was left out, and what a slicer may have to repair.
    pub notes: Vec<String>,
}

/// Write visible meshes and parts as a 3MF file. Parts must already be
/// regenerated. The arrangement is kept and stands on the bed: its lowest
/// point is at height zero.
pub fn encode(scene: &Scene, options: &ThreeMfOptions) -> Result<ThreeMfExport> {
    scene
        .validate()
        .context("This scene has a problem, so it cannot be exported")?;
    if let Some(selection) = &options.selection {
        ensure!(
            selection.iter().all(|&id| scene.object(id).is_some()),
            "A selected object no longer exists. Select what to export again."
        );
    }
    let mut package = Package::default();
    let mut objects = Vec::new();
    let mut notes = Vec::new();
    for object in &scene.objects {
        if !scene.is_effectively_visible(object.id)
            || options
                .selection
                .as_ref()
                .is_some_and(|selection| !selection.contains(&object.id))
        {
            continue;
        }
        let Some(instance) = scene.mesh_instance(object.id) else {
            if object.is_part() {
                notes.push(format!(
                    "{} has no shape yet, so it was left out.",
                    object.name
                ));
            }
            continue;
        };
        let (mesh, placed) = package.place(scene, &instance)?;
        let mesh = &package.meshes[mesh].mesh;
        if mesh.triangles.is_empty() {
            notes.push(format!(
                "{} has no shape left, so it was left out.",
                object.name
            ));
            continue;
        }
        if mesh.is_sheet() {
            notes.push(format!(
                "{} is flat, so there is nothing to print. It was left out.",
                object.name
            ));
            continue;
        }
        match mesh.faults.len() {
            0 => {}
            1 => notes.push(format!(
                "{} is not closed at one edge. The slicer may repair it in its own way.",
                object.name
            )),
            count => notes.push(format!(
                "{} is not closed at {count} edges. The slicer may repair them in its own way.",
                object.name
            )),
        }
        objects.push(object.name.clone());
        package.items.push(placed);
    }
    ensure!(
        !objects.is_empty(),
        "There is nothing to print. Show or select at least one solid object."
    );
    let model = package.model(scene, &options.title)?;
    let mut zip = Zip::default();
    zip.add(
        "[Content_Types].xml",
        content_types(options.thumbnail.is_some()).as_bytes(),
    )?;
    zip.add(
        "_rels/.rels",
        relationships(options.thumbnail.is_some()).as_bytes(),
    )?;
    zip.add(MODEL_PATH, model.as_bytes())?;
    if let Some(picture) = &options.thumbnail {
        ensure!(
            picture.starts_with(b"\x89PNG\r\n\x1a\n"),
            "The preview picture is not a PNG image."
        );
        zip.add(THUMBNAIL_PATH, picture)?;
    }
    Ok(ThreeMfExport {
        bytes: zip.finish()?,
        objects,
        notes,
    })
}

/// What makes two objects the same solid in the same pose: the mesh they
/// share, their rotation and scale, and the materials of its slots.
type MeshKey = (*const Mesh, [u64; 9], Vec<u64>);

struct WrittenMesh {
    name: String,
    mesh: PrintMesh,
    /// The material of each triangle.
    materials: Vec<u64>,
}

/// One object standing somewhere.
struct Placed {
    mesh: usize,
    origin: GridPoint,
    /// The empty it is parented to.
    group: Option<u64>,
}

#[derive(Default)]
struct Package {
    meshes: Vec<WrittenMesh>,
    known: HashMap<MeshKey, usize>,
    items: Vec<Placed>,
    triangles: usize,
}

impl Package {
    fn place(&mut self, scene: &Scene, instance: &MeshInstance) -> Result<(usize, Placed)> {
        let (linear, origin) = linear_part(instance)?;
        let materials = instance.object.data.material_ids();
        let key = (
            std::ptr::from_ref(instance.mesh),
            linear.to_cols_array().map(f64::to_bits),
            materials.to_vec(),
        );
        let mesh = match self.known.get(&key) {
            Some(&index) => index,
            None => {
                let mesh = PrintMesh::new(instance.mesh, linear, &instance.name)?;
                self.triangles += mesh.triangles.len();
                ensure!(
                    self.triangles <= MAX_TRIANGLES,
                    "This is over two million triangles. Export fewer objects at a time."
                );
                let materials = mesh
                    .faces
                    .iter()
                    .map(|&face| {
                        let slot = instance.mesh.face_material(face as usize) as usize;
                        // Past the last slot a face draws with the last one.
                        materials.get(slot).or(materials.last()).copied()
                    })
                    .collect::<Option<_>>()
                    .with_context(|| format!("{} has no material", instance.name))?;
                self.meshes.push(WrittenMesh {
                    name: instance.name.clone(),
                    mesh,
                    materials,
                });
                self.known.insert(key, self.meshes.len() - 1);
                self.meshes.len() - 1
            }
        };
        let group = instance.object.parent.filter(|&parent| {
            scene
                .object(parent)
                .is_some_and(|parent| matches!(parent.data, ObjectData::Empty { .. }))
        });
        Ok((
            mesh,
            Placed {
                mesh,
                origin: to_grid(origin),
                group,
            },
        ))
    }

    /// The `3D/3dmodel.model` document.
    fn model(&self, scene: &Scene, title: &str) -> Result<String> {
        const COLORS_ID: usize = 1;
        let used: BTreeSet<usize> = self.items.iter().map(|item| item.mesh).collect();
        // Resource ids count up from the colours, meshes first and then the
        // groups that refer to them.
        let mesh_id: BTreeMap<usize, usize> = used
            .iter()
            .enumerate()
            .map(|(place, &mesh)| (mesh, COLORS_ID + 1 + place))
            .collect();
        let corners: usize = used
            .iter()
            .map(|&mesh| self.meshes[mesh].mesh.triangles.len())
            .sum();
        let mut out = String::with_capacity(2048 + corners * 70);
        out.push_str(XML_HEADER);
        out.push_str(
            "<model unit=\"millimeter\" xml:lang=\"en-US\" \
             xmlns=\"http://schemas.microsoft.com/3dmanufacturing/core/2015/02\">\n",
        );
        if !title.trim().is_empty() {
            let _ = writeln!(
                out,
                " <metadata name=\"Title\">{}</metadata>",
                escaped(title.trim())
            );
        }
        let _ = writeln!(
            out,
            " <metadata name=\"Application\">Supersolid {}</metadata>",
            env!("CARGO_PKG_VERSION")
        );
        out.push_str(" <resources>\n");
        let mut colors: Vec<u64> = Vec::new();
        for &mesh in &used {
            for &id in &self.meshes[mesh].materials {
                // Runs of one material are long, so look at the last one first.
                if colors.last() != Some(&id) && !colors.contains(&id) {
                    colors.push(id);
                }
            }
        }
        let _ = writeln!(out, "  <basematerials id=\"{COLORS_ID}\">");
        for &id in &colors {
            let material = scene.material(id).context("A material is missing")?;
            let _ = writeln!(
                out,
                "   <base name=\"{}\" displaycolor=\"{}\"/>",
                escaped(&material.name),
                display_color(material.material.base_color)
            );
        }
        out.push_str("  </basematerials>\n");
        for (&mesh, &id) in &mesh_id {
            self.meshes[mesh].write(&mut out, id, COLORS_ID, &colors);
        }

        // Lift or lower everything together, so the arrangement stays.
        let floor = self
            .items
            .iter()
            .map(|item| {
                let points = &self.meshes[item.mesh].mesh.points;
                item.origin[2] + points.iter().map(|p| p[2]).min().unwrap_or(0)
            })
            .min()
            .unwrap_or(0);
        let lifted = |[x, y, z]: GridPoint| [x, y, z - floor];

        let mut members: BTreeMap<u64, Vec<&Placed>> = BTreeMap::new();
        for item in &self.items {
            if let Some(group) = item.group {
                members.entry(group).or_default().push(item);
            }
        }
        // An empty with one object in it is only a handle.
        members.retain(|_, items| items.len() > 1);
        let mut build = String::new();
        let mut written = BTreeSet::new();
        let mut next_id = COLORS_ID + 1 + mesh_id.len();
        for item in &self.items {
            let Some((group, items)) = item
                .group
                .and_then(|group| members.get(&group).map(|items| (group, items)))
            else {
                let _ = writeln!(
                    build,
                    "  <item objectid=\"{}\"{}/>",
                    mesh_id[&item.mesh],
                    Translation(lifted(item.origin))
                );
                continue;
            };
            if !written.insert(group) {
                continue;
            }
            let name = scene.object(group).map_or("Group", |group| &group.name);
            let _ = writeln!(
                out,
                "  <object id=\"{next_id}\" name=\"{}\" type=\"model\">\n   <components>",
                escaped(name)
            );
            for item in items {
                let _ = writeln!(
                    out,
                    "    <component objectid=\"{}\"{}/>",
                    mesh_id[&item.mesh],
                    Translation(lifted(item.origin))
                );
            }
            out.push_str("   </components>\n  </object>\n");
            let _ = writeln!(build, "  <item objectid=\"{next_id}\"/>");
            next_id += 1;
        }
        out.push_str(" </resources>\n <build>\n");
        out.push_str(&build);
        out.push_str(" </build>\n</model>\n");
        Ok(out)
    }
}

impl WrittenMesh {
    fn write(&self, out: &mut String, id: usize, colors_id: usize, colors: &[u64]) {
        let color = |material: u64| colors.iter().position(|&id| id == material).unwrap_or(0);
        // The object takes the colour most triangles have, and the others say
        // which one they use.
        let mut counts: BTreeMap<u64, usize> = BTreeMap::new();
        for &material in &self.materials {
            *counts.entry(material).or_default() += 1;
        }
        let main = counts
            .into_iter()
            .rev()
            .max_by_key(|&(_, count)| count)
            .map_or(0, |(material, _)| material);
        let _ = writeln!(
            out,
            "  <object id=\"{id}\" name=\"{}\" type=\"model\" pid=\"{colors_id}\" pindex=\"{}\">\
             \n   <mesh>\n    <vertices>",
            escaped(&self.name),
            color(main)
        );
        for &[x, y, z] in &self.mesh.points {
            let _ = writeln!(
                out,
                "     <vertex x=\"{}\" y=\"{}\" z=\"{}\"/>",
                Millimetres(x),
                Millimetres(y),
                Millimetres(z)
            );
        }
        out.push_str("    </vertices>\n    <triangles>\n");
        for (&[a, b, c], &material) in self.mesh.triangles.iter().zip(&self.materials) {
            let _ = write!(out, "     <triangle v1=\"{a}\" v2=\"{b}\" v3=\"{c}\"");
            if material != main {
                let _ = write!(out, " pid=\"{colors_id}\" p1=\"{}\"", color(material));
            }
            out.push_str("/>\n");
        }
        out.push_str("    </triangles>\n   </mesh>\n  </object>\n");
    }
}

/// Grid steps written as millimetres, with a point and never an exponent.
struct Millimetres(i64);

impl std::fmt::Display for Millimetres {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        const STEPS: u64 = STEPS_PER_MM as u64;
        if self.0 < 0 {
            f.write_str("-")?;
        }
        let steps = self.0.unsigned_abs();
        write!(f, "{}", steps / STEPS)?;
        let (mut rest, mut digits) = (steps % STEPS, 5);
        if rest == 0 {
            return Ok(());
        }
        while rest.is_multiple_of(10) {
            rest /= 10;
            digits -= 1;
        }
        write!(f, ".{rest:0digits$}")
    }
}

/// A ` transform` attribute that only moves, or nothing when it stays put.
/// Row vectors: three rows of rotation and scale, then the position.
struct Translation(GridPoint);

impl std::fmt::Display for Translation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let [x, y, z] = self.0;
        if self.0 == [0; 3] {
            return Ok(());
        }
        write!(
            f,
            " transform=\"1 0 0 0 1 0 0 0 1 {} {} {}\"",
            Millimetres(x),
            Millimetres(y),
            Millimetres(z)
        )
    }
}

/// `#RRGGBBAA` in sRGB, from a linear colour.
fn display_color(linear: Vec3) -> String {
    let [r, g, b] = linear.to_array().map(|channel| {
        let channel = if channel.is_finite() { channel } else { 0.0 };
        (linear_to_srgb(channel.clamp(0.0, 1.0)) * 255.0).round() as u8
    });
    format!("#{r:02X}{g:02X}{b:02X}FF")
}

/// Text for an XML value. Characters XML cannot hold are left out.
fn escaped(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\u{fffe}' | '\u{ffff}' => {}
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

const XML_HEADER: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n";
const MODEL_PATH: &str = "3D/3dmodel.model";
const THUMBNAIL_PATH: &str = "Metadata/thumbnail.png";

fn content_types(thumbnail: bool) -> String {
    let png = if thumbnail {
        " <Default Extension=\"png\" ContentType=\"image/png\"/>\n"
    } else {
        ""
    };
    format!(
        "{XML_HEADER}\
         <Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\n \
         <Default Extension=\"rels\" \
         ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>\n \
         <Default Extension=\"model\" \
         ContentType=\"application/vnd.ms-package.3dmanufacturing-3dmodel+xml\"/>\n\
         {png}</Types>\n"
    )
}

fn relationships(thumbnail: bool) -> String {
    let picture = if thumbnail {
        format!(
            " <Relationship Id=\"rel-2\" Target=\"/{THUMBNAIL_PATH}\" \
             Type=\"http://schemas.openxmlformats.org/package/2006/relationships/metadata/thumbnail\"/>\n"
        )
    } else {
        String::new()
    };
    format!(
        "{XML_HEADER}\
         <Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\n \
         <Relationship Id=\"rel-1\" Target=\"/{MODEL_PATH}\" \
         Type=\"http://schemas.microsoft.com/3dmanufacturing/2013/01/3dmodel\"/>\n\
         {picture}</Relationships>\n"
    )
}

/// A zip archive in memory. Every entry carries the same date, the earliest a
/// zip can hold, so the archive depends on nothing but its contents.
#[derive(Default)]
struct Zip {
    out: Vec<u8>,
    directory: Vec<u8>,
    count: u16,
}

impl Zip {
    /// The version of the format that deflate needs.
    const VERSION: u16 = 20;
    /// Names are UTF-8.
    const FLAGS: u16 = 1 << 11;
    const DEFLATE: u16 = 8;
    const TIME: u16 = 0;
    /// 1 January 1980.
    const DATE: u16 = 1 << 5 | 1;

    fn add(&mut self, name: &str, content: &[u8]) -> Result<()> {
        const TOO_LARGE: &str = "This is too large for a 3MF file. Export fewer objects at a time.";
        let mut crc = Crc::new();
        crc.update(content);
        let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(content)?;
        let packed = encoder.finish()?;
        let offset = u32::try_from(self.out.len()).context(TOO_LARGE)?;
        let mut entry = Vec::with_capacity(26 + name.len());
        for field in [
            Self::VERSION,
            Self::FLAGS,
            Self::DEFLATE,
            Self::TIME,
            Self::DATE,
        ] {
            entry.extend(field.to_le_bytes());
        }
        entry.extend(crc.sum().to_le_bytes());
        entry.extend(
            u32::try_from(packed.len())
                .context(TOO_LARGE)?
                .to_le_bytes(),
        );
        entry.extend(
            u32::try_from(content.len())
                .context(TOO_LARGE)?
                .to_le_bytes(),
        );
        entry.extend((name.len() as u16).to_le_bytes());
        // No extra field.
        entry.extend(0u16.to_le_bytes());

        self.out.extend(b"PK\x03\x04");
        self.out.extend(&entry);
        self.out.extend(name.as_bytes());
        self.out.extend(&packed);

        self.directory.extend(b"PK\x01\x02");
        self.directory.extend(Self::VERSION.to_le_bytes());
        self.directory.extend(&entry);
        // No comment, first disk, and no attributes.
        self.directory.extend([0; 2 + 2 + 2 + 4]);
        self.directory.extend(offset.to_le_bytes());
        self.directory.extend(name.as_bytes());
        self.count += 1;
        Ok(())
    }

    fn finish(mut self) -> Result<Vec<u8>> {
        let start = u32::try_from(self.out.len())
            .context("This is too large for a 3MF file. Export fewer objects at a time.")?;
        self.out.extend(&self.directory);
        self.out.extend(b"PK\x05\x06");
        self.out.extend([0; 4]);
        self.out.extend(self.count.to_le_bytes());
        self.out.extend(self.count.to_le_bytes());
        self.out.extend((self.directory.len() as u32).to_le_bytes());
        self.out.extend(start.to_le_bytes());
        self.out.extend(0u16.to_le_bytes());
        Ok(self.out)
    }
}

#[cfg(test)]
mod tests {
    use super::{Millimetres, ThreeMfOptions, display_color, encode, escaped};
    use crate::{Mesh, Primitive, Scene, Vec3};
    use flate2::{Crc, read::DeflateDecoder};
    use glam::DVec3;
    use std::collections::BTreeSet;
    use std::io::Read;

    fn u16_at(bytes: &[u8], at: usize) -> usize {
        u16::from_le_bytes([bytes[at], bytes[at + 1]]).into()
    }

    fn u32_at(bytes: &[u8], at: usize) -> usize {
        u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as usize
    }

    /// Read an archive through its directory, checking both records of every
    /// entry against each other and the content against its checksum.
    fn unzip(bytes: &[u8]) -> Vec<(String, Vec<u8>)> {
        let end = bytes.len() - 22;
        assert_eq!(&bytes[end..end + 4], b"PK\x05\x06");
        let count = u16_at(bytes, end + 10);
        let start = u32_at(bytes, end + 16);
        assert_eq!(start + u32_at(bytes, end + 12), end);
        let mut entries = Vec::new();
        let (mut at, mut expected_offset) = (start, 0);
        for _ in 0..count {
            assert_eq!(&bytes[at..at + 4], b"PK\x01\x02");
            let name = u16_at(bytes, at + 28);
            let local = u32_at(bytes, at + 42);
            assert_eq!(local, expected_offset);
            assert_eq!(&bytes[local..local + 4], b"PK\x03\x04");
            assert_eq!(bytes[local + 4..local + 30], bytes[at + 6..at + 32]);
            assert_eq!(u16_at(bytes, local + 6), 0x800, "names are UTF-8");
            assert_eq!(
                [u16_at(bytes, local + 10), u16_at(bytes, local + 12)],
                [0, 33]
            );
            let name = &bytes[local + 30..local + 30 + name];
            assert_eq!(name, &bytes[at + 46..at + 46 + name.len()]);
            let from = local + 30 + name.len();
            let packed = &bytes[from..from + u32_at(bytes, local + 18)];
            let mut content = Vec::new();
            DeflateDecoder::new(packed)
                .read_to_end(&mut content)
                .unwrap();
            assert_eq!(content.len(), u32_at(bytes, local + 22));
            let mut crc = Crc::new();
            crc.update(&content);
            assert_eq!(crc.sum() as usize, u32_at(bytes, local + 14));
            entries.push((String::from_utf8(name.to_vec()).unwrap(), content));
            expected_offset = from + packed.len();
            at += 46 + name.len();
        }
        assert_eq!((at, expected_offset), (end, start));
        entries
    }

    fn attribute<'a>(line: &'a str, name: &str) -> Option<&'a str> {
        let from = line.find(&format!(" {name}=\""))? + name.len() + 3;
        line[from..].split('"').next()
    }

    #[derive(Debug, Default)]
    struct Read3mf {
        id: String,
        name: String,
        color: Option<String>,
        points: Vec<DVec3>,
        triangles: Vec<[usize; 3]>,
        triangle_colors: Vec<Option<String>>,
        components: Vec<(String, DVec3)>,
    }

    impl Read3mf {
        fn size(&self) -> DVec3 {
            let low = self.points.iter().copied().reduce(DVec3::min).unwrap();
            let high = self.points.iter().copied().reduce(DVec3::max).unwrap();
            high - low
        }

        /// Positive only when every edge has two opposite faces and those
        /// face outwards.
        fn closed_volume(&self) -> f64 {
            let mut edges = BTreeSet::new();
            for &[a, b, c] in &self.triangles {
                for edge in [(a, b), (b, c), (c, a)] {
                    assert!(edges.insert(edge), "{edge:?} appears twice");
                }
            }
            assert!(edges.iter().all(|&(a, b)| edges.contains(&(b, a))));
            self.triangles
                .iter()
                .map(|t| {
                    let [a, b, c] = t.map(|i| self.points[i]);
                    a.dot(b.cross(c)) / 6.0
                })
                .sum()
        }
    }

    struct Model {
        text: String,
        colors: Vec<(String, String)>,
        objects: Vec<Read3mf>,
        items: Vec<(String, DVec3)>,
    }

    fn position(line: &str) -> DVec3 {
        let Some(transform) = attribute(line, "transform") else {
            return DVec3::ZERO;
        };
        let values: Vec<f64> = transform.split(' ').map(|v| v.parse().unwrap()).collect();
        assert_eq!(values.len(), 12);
        assert_eq!(values[..9], [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]);
        DVec3::from_slice(&values[9..])
    }

    fn read(bytes: &[u8]) -> Model {
        let entries = unzip(bytes);
        let (_, model) = entries
            .iter()
            .find(|(n, _)| n == "3D/3dmodel.model")
            .unwrap();
        let text = String::from_utf8(model.clone()).unwrap();
        let mut model = Model {
            text: text.clone(),
            colors: Vec::new(),
            objects: Vec::new(),
            items: Vec::new(),
        };
        for line in text.lines().map(str::trim) {
            let owned = |name| attribute(line, name).map(str::to_owned);
            if line.starts_with("<base ") {
                model
                    .colors
                    .push((owned("name").unwrap(), owned("displaycolor").unwrap()));
            } else if line.starts_with("<object ") {
                let id = owned("id").unwrap();
                assert!(model.objects.iter().all(|object| object.id != id));
                model.objects.push(Read3mf {
                    id,
                    name: owned("name").unwrap(),
                    color: owned("pindex"),
                    ..Default::default()
                });
            } else if line.starts_with("<item ") {
                let id = owned("objectid").unwrap();
                assert!(model.objects.iter().any(|object| object.id == id));
                model.items.push((id, position(line)));
            } else if line.starts_with("<component ") {
                let id = owned("objectid").unwrap();
                let (group, before) = model.objects.split_last_mut().unwrap();
                assert!(before.iter().any(|object| object.id == id), "defined first");
                group.components.push((id, position(line)));
            } else if line.starts_with("<vertex ") {
                let [x, y, z] =
                    ["x", "y", "z"].map(|axis| attribute(line, axis).unwrap().parse().unwrap());
                model
                    .objects
                    .last_mut()
                    .unwrap()
                    .points
                    .push(DVec3::new(x, y, z));
            } else if line.starts_with("<triangle ") {
                let object = model.objects.last_mut().unwrap();
                object
                    .triangles
                    .push(["v1", "v2", "v3"].map(|v| attribute(line, v).unwrap().parse().unwrap()));
                object.triangle_colors.push(owned("p1"));
            }
        }
        model
    }

    /// A box of `size` metres (app axes) with its middle at `at`.
    fn add_box(scene: &mut Scene, name: &str, size: Vec3, at: Vec3) -> u64 {
        let id = scene.add(Primitive::Cube);
        let object = scene.object_mut(id).unwrap();
        object.name = name.into();
        object.transform.scale = size / 2.0;
        object.transform.translation = at;
        id
    }

    fn export(scene: &Scene) -> super::ThreeMfExport {
        encode(scene, &ThreeMfOptions::default()).unwrap()
    }

    #[test]
    fn a_box_is_millimetres_with_z_up_and_stands_on_the_bed() {
        let mut scene = Scene::empty();
        // 20 wide, 30 tall, 40 deep, floating above the ground.
        let id = add_box(
            &mut scene,
            "Block",
            Vec3::new(0.020, 0.030, 0.040),
            Vec3::new(0.100, 0.055, 0.010),
        );
        let written = export(&scene);
        assert_eq!(written.objects, ["Block"]);
        assert!(written.notes.is_empty());
        let model = read(&written.bytes);
        assert!(model.text.contains("<model unit=\"millimeter\""));
        let object = &model.objects[0];
        assert!((object.size() - DVec3::new(20.0, 40.0, 30.0)).length() < 1.0e-5);
        assert_eq!((object.points.len(), object.triangles.len()), (8, 12));
        assert!((object.closed_volume() - 24_000.0).abs() < 0.1);
        assert_eq!(
            model.items,
            [(object.id.clone(), DVec3::new(100.0, -10.0, 15.0))]
        );

        // A quarter turn and a mirror are applied to the corners.
        let transform = &mut scene.object_mut(id).unwrap().transform;
        transform.rotation.z = std::f32::consts::FRAC_PI_2;
        transform.scale.x *= -1.0;
        let model = read(&export(&scene).bytes);
        let object = &model.objects[0];
        assert!((object.size() - DVec3::new(30.0, 40.0, 20.0)).length() < 1.0e-4);
        assert!((object.closed_volume() - 24_000.0).abs() < 0.1);
        assert!((model.items[0].1.z - 10.0).abs() < 1.0e-4);
    }

    #[test]
    fn the_package_holds_what_readers_look_for() {
        let mut scene = Scene::empty();
        add_box(&mut scene, "Block", Vec3::splat(0.01), Vec3::ZERO);
        let mut options = ThreeMfOptions {
            title: " Desk <kit> ".into(),
            ..Default::default()
        };
        let plain = encode(&scene, &options).unwrap();
        assert_eq!(plain, encode(&scene, &options).unwrap(), "repeatable");
        let entries = unzip(&plain.bytes);
        let names: Vec<&str> = entries.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(
            names,
            ["[Content_Types].xml", "_rels/.rels", "3D/3dmodel.model"]
        );
        let text = |i: usize| String::from_utf8(entries[i].1.clone()).unwrap();
        assert!(!text(0).contains("png"));
        assert!(text(1).contains("Target=\"/3D/3dmodel.model\"") && !text(1).contains("rel-2"));
        assert!(text(2).contains("<metadata name=\"Title\">Desk &lt;kit&gt;</metadata>"));
        assert!(text(2).contains("<metadata name=\"Application\">Supersolid "));

        let picture = b"\x89PNG\r\n\x1a\npixels".to_vec();
        options.thumbnail = Some(picture.clone());
        let entries = unzip(&encode(&scene, &options).unwrap().bytes);
        assert_eq!(entries[3], ("Metadata/thumbnail.png".into(), picture));
        let types = String::from_utf8(entries[0].1.clone()).unwrap();
        assert!(types.contains("Extension=\"png\""));
        let relationships = String::from_utf8(entries[1].1.clone()).unwrap();
        assert!(relationships.contains("Target=\"/Metadata/thumbnail.png\""));
        options.thumbnail = Some(b"GIF89a".to_vec());
        assert!(encode(&scene, &options).is_err());
    }

    #[test]
    fn colours_go_on_objects_and_on_faces_that_differ() {
        let mut scene = Scene::empty();
        let id = add_box(&mut scene, "Dial", Vec3::splat(0.01), Vec3::ZERO);
        let body = scene.object(id).unwrap().data.material_ids()[0];
        let material = scene.material_mut(body).unwrap();
        material.name = "Mint \"PETG\"".into();
        material.material.base_color = Vec3::new(0.5, 0.0, 1.0);
        let mark = scene
            .create_material_data("Mark", crate::Material::default())
            .unwrap();
        scene.material_mut(mark).unwrap().material.base_color = Vec3::splat(0.214_041_14);
        scene.add_material_slot(id, mark).unwrap();
        scene
            .object_mesh_mut(id)
            .unwrap()
            .assign_material([2], 1)
            .unwrap();
        let model = read(&export(&scene).bytes);
        assert_eq!(
            model.colors,
            [
                ("Mint &quot;PETG&quot;".into(), "#BC00FFFF".into()),
                ("Mark".to_owned(), "#808080FF".to_owned())
            ]
        );
        let object = &model.objects[0];
        assert_eq!(object.color.as_deref(), Some("0"));
        let marked = object.triangle_colors.iter().flatten().collect::<Vec<_>>();
        assert_eq!(marked, ["1", "1"], "one square of six");
    }

    #[test]
    fn linked_copies_share_an_object_and_groups_become_parts_of_one() {
        let mut scene = Scene::empty();
        let clip = add_box(
            &mut scene,
            "Clip",
            Vec3::splat(0.01),
            Vec3::new(0.0, 0.005, 0.0),
        );
        let copy = scene.duplicate_linked(clip).unwrap();
        scene.object_mut(copy).unwrap().transform.translation = Vec3::new(0.05, 0.005, 0.0);
        let turned = scene.duplicate_linked(clip).unwrap();
        let transform = &mut scene.object_mut(turned).unwrap().transform;
        transform.translation = Vec3::new(0.1, 0.005, 0.0);
        transform.rotation.y = 0.5;
        let model = read(&export(&scene).bytes);
        assert_eq!(
            model.objects.len(),
            2,
            "the turned copy has its own corners"
        );
        let ids: Vec<&str> = model.items.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, ["2", "2", "3"]);
        assert_eq!(model.items[1].1, DVec3::new(50.0, 0.0, 5.0));

        let group = scene.add_empty("Kit").unwrap();
        for id in [clip, copy] {
            scene.set_parent(id, Some(group), true).unwrap();
        }
        let lone = scene.add_empty("Handle").unwrap();
        scene.set_parent(turned, Some(lone), true).unwrap();
        let written = export(&scene);
        assert_eq!(written.objects.len(), 3);
        let model = read(&written.bytes);
        let kit = model.objects.last().unwrap();
        assert_eq!((kit.name.as_str(), kit.id.as_str()), ("Kit", "4"));
        assert_eq!(kit.color, None);
        assert_eq!(
            kit.components,
            [
                ("2".to_owned(), DVec3::new(0.0, 0.0, 5.0)),
                ("2".to_owned(), DVec3::new(50.0, 0.0, 5.0))
            ]
        );
        let ids: Vec<&str> = model.items.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, ["4", "3"]);
    }

    #[test]
    fn what_cannot_be_printed_is_left_out_and_named() {
        let mut scene = Scene::empty();
        assert_eq!(
            encode(&scene, &ThreeMfOptions::default())
                .unwrap_err()
                .to_string(),
            "There is nothing to print. Show or select at least one solid object."
        );
        let block = add_box(&mut scene, "Block", Vec3::splat(0.01), Vec3::ZERO);
        let ground = scene.add(Primitive::Plane);
        scene.object_mut(ground).unwrap().name = "Ground".into();
        let hidden = add_box(&mut scene, "Hidden", Vec3::splat(0.01), Vec3::ZERO);
        scene.object_mut(hidden).unwrap().visible = false;
        let cube = Mesh::primitive(Primitive::Cube);
        let lid = Mesh::new(cube.positions, cube.faces[..5].to_vec());
        let open = scene.add(Primitive::Cube);
        scene.object_mut(open).unwrap().name = "Lid".into();
        *scene.object_mesh_mut(open).unwrap() = lid;
        let written = export(&scene);
        assert_eq!(written.objects, ["Block", "Lid"]);
        assert_eq!(
            written.notes,
            [
                "Ground is flat, so there is nothing to print. It was left out.",
                "Lid is not closed at 4 edges. The slicer may repair them in its own way."
            ]
        );
        // The ground's colour is not listed either.
        assert_eq!(read(&written.bytes).colors.len(), 2);

        let only = |id| ThreeMfOptions {
            selection: Some(BTreeSet::from([id])),
            ..Default::default()
        };
        assert_eq!(encode(&scene, &only(block)).unwrap().objects, ["Block"]);
        assert!(encode(&scene, &only(hidden)).is_err());
        assert!(encode(&scene, &only(9999)).is_err());
    }

    #[test]
    fn numbers_names_and_colours_are_plain_text() {
        for (steps, text) in [
            (0, "0"),
            (1, "0.00001"),
            (-1, "-0.00001"),
            (100_000, "1"),
            (-1_250_000, "-12.5"),
            (123_456_789_012, "1234567.89012"),
            (i64::MIN, "-92233720368547.75808"),
        ] {
            assert_eq!(Millimetres(steps).to_string(), text);
        }
        assert_eq!(
            escaped("A&B <\u{7}\u{ffff}\n\"é'>"),
            "A&amp;B &lt;&quot;é&apos;&gt;"
        );
        assert_eq!(display_color(Vec3::new(2.0, -1.0, f32::NAN)), "#FF0000FF");
    }
}
