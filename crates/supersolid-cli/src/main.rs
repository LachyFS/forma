//! `solid`: headless Supersolid. Create and edit `.supersolid` scenes, import
//! and export geometry, render through the Supersolid path tracer, and write
//! Blender/Cycles reference scripts. Every command takes `--json` for
//! machine-readable output and exits non-zero on failure.
mod blender;
mod cad;
mod document;
mod exchange;
mod exec;
mod key;
mod nodes;
mod output;
mod render;
mod schema;
mod sequence;
mod slot;
mod world;

use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand, ValueEnum};
use output::Output;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::ExitCode;
use supersolid_core::ops::{
    self, AddKind, AddOp, DuplicateOp, Extent, LightType, MaterialOp, Op, ParentOp, RemoveOp,
    RenameOp, SetOp, Typed, Values, ViewOp,
};

#[derive(Parser)]
#[command(
    name = "solid",
    version,
    about = "Headless Supersolid: edit .supersolid scenes, render, export and build Blender reference scenes",
    after_help = "Run `solid schema` for the JSON shapes of exec ops and material/light fields."
)]
struct Cli {
    /// Print one JSON object on stdout instead of text.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Create a new scene file.
    New {
        file: PathBuf,
        #[arg(long, value_enum, default_value_t = Template::Empty)]
        template: Template,
        /// Replace an existing file.
        #[arg(long)]
        force: bool,
    },
    /// Describe a scene: objects, hierarchy, materials, lights, cameras, bounds, stats.
    Info { file: PathBuf },
    /// Add an object.
    Add(AddArgs),
    /// Set fields with dotted paths, e.g. material.base_color=[1,0.5,0].
    Set {
        file: PathBuf,
        /// Object name or id, or @scene for world.*, render.* and view.*.
        target: String,
        /// key=value pairs; values are JSON or plain text.
        #[arg(required = true)]
        values: Vec<String>,
    },
    /// Delete an object (and its now unused data).
    Remove {
        file: PathBuf,
        target: String,
        /// Also delete its descendants.
        #[arg(long)]
        children: bool,
    },
    /// Copy an object.
    Duplicate {
        file: PathBuf,
        target: String,
        #[arg(long)]
        name: Option<String>,
        /// Share mesh and material data instead of copying it.
        #[arg(long)]
        linked: bool,
        /// Translation of the copy, x,y,z.
        #[arg(long, value_parser = parse_vec3, allow_hyphen_values = true)]
        at: Option<[f32; 3]>,
    },
    /// Rename an object.
    Rename {
        file: PathBuf,
        target: String,
        name: String,
    },
    /// Parent an object under another, or clear its parent.
    Parent {
        file: PathBuf,
        target: String,
        /// The new parent; omit with --clear.
        parent: Option<String>,
        /// Remove the parent.
        #[arg(long, conflicts_with = "parent")]
        clear: bool,
        /// Keep the local transform instead of the world placement.
        #[arg(long)]
        keep_local: bool,
    },
    /// Edit an object's material with a preset and/or key=value pairs.
    Material {
        file: PathBuf,
        target: String,
        #[arg(long)]
        preset: Option<String>,
        /// Copy a shared material before editing it.
        #[arg(long)]
        single_user: bool,
        /// The material slot to edit (default 0; see `solid slot list`).
        #[arg(long)]
        slot: Option<usize>,
        /// Material fields, e.g. roughness=0.2 base_color=#c0a060.
        values: Vec<String>,
    },
    /// List material presets.
    Presets,
    /// Move the scene's view camera (the default render camera).
    View(ViewArgs),
    /// Import an OBJ, STL, STEP or glTF file as new objects.
    Import {
        file: PathBuf,
        /// The .obj, .stl, .step, .stp, .gltf or .glb file.
        path: PathBuf,
        #[arg(long)]
        name: Option<String>,
        /// STL length unit (STL files carry none).
        #[arg(long, value_enum, default_value_t = exchange::Unit::Mm)]
        unit: exchange::Unit,
    },
    /// Export visible geometry to .3mf, .stl, .step, .obj, .gltf or .glb.
    Export {
        file: PathBuf,
        /// Output path; the extension picks the format.
        out: PathBuf,
        /// Comma-separated object names to export (default: all visible).
        #[arg(long, value_delimiter = ',')]
        selected: Vec<String>,
        /// STL length unit. 3MF is always millimetres.
        #[arg(long, value_enum, default_value_t = exchange::Unit::Mm)]
        unit: exchange::Unit,
    },
    /// Render a PNG headless through the Supersolid renderer, or a frame
    /// sequence of the animation with --frames.
    Render(RenderArgs),
    /// Insert, delete and retime keyframes; move the playhead; set the range.
    Key(key::KeyArgs),
    /// Geometry nodes: add a modifier, add, link and set nodes, expose inputs.
    Nodes(nodes::NodesArgs),
    /// Material slots: list, add, remove, move, set a slot's material,
    /// assign faces, list a slot's faces.
    Slot(slot::SlotArgs),
    /// Apply a JSON batch of ops as one transaction (file path or - for stdin).
    Exec {
        file: PathBuf,
        script: String,
        /// Validate and report without saving or writing outputs.
        #[arg(long)]
        dry_run: bool,
    },
    /// Write a Blender 5 Python script that rebuilds the scene for Cycles.
    Blender(BlenderArgs),
    /// Print JSON schemas of ops and of material, light and other fields.
    Schema {
        #[arg(value_enum, default_value_t = schema::Topic::All)]
        topic: schema::Topic,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum Template {
    Empty,
    Studio,
}

#[derive(Args)]
struct AddArgs {
    file: PathBuf,
    #[arg(value_parser = parse_kind)]
    kind: AddKind,
    #[arg(long)]
    name: Option<String>,
    /// World position x,y,z in metres.
    #[arg(long, value_parser = parse_vec3, allow_hyphen_values = true)]
    at: Option<[f32; 3]>,
    /// XYZ Euler rotation in degrees.
    #[arg(long, value_parser = parse_vec3, allow_hyphen_values = true)]
    rotate: Option<[f32; 3]>,
    /// Object scale: s or x,y,z.
    #[arg(long, value_parser = parse_extent, allow_hyphen_values = true)]
    scale: Option<Extent>,
    /// Bounding size in metres: s (largest dimension) or x,y,z.
    #[arg(long, value_parser = parse_extent)]
    size: Option<Extent>,
    /// Aim a camera or light at x,y,z.
    #[arg(long, value_parser = parse_vec3, allow_hyphen_values = true)]
    look_at: Option<[f32; 3]>,
    #[arg(long)]
    parent: Option<String>,
    /// Light type for `light`.
    #[arg(long, value_enum)]
    light: Option<LightArg>,
    /// Material preset for meshes and parts.
    #[arg(long)]
    preset: Option<String>,
    /// Extra key=value fields applied like `set`.
    values: Vec<String>,
}

#[derive(Clone, Copy, ValueEnum)]
enum LightArg {
    Point,
    Spot,
    Area,
    Sun,
}

#[derive(Args)]
struct ViewArgs {
    file: PathBuf,
    /// Fit the view to visible geometry (or --objects).
    #[arg(long)]
    frame: bool,
    /// Comma-separated objects to frame.
    #[arg(long, value_delimiter = ',')]
    objects: Vec<String>,
    #[arg(long, value_parser = parse_vec3, allow_hyphen_values = true)]
    from: Option<[f32; 3]>,
    #[arg(long, value_parser = parse_vec3, allow_hyphen_values = true)]
    to: Option<[f32; 3]>,
    /// Orbit yaw in degrees.
    #[arg(long, allow_hyphen_values = true)]
    yaw: Option<f32>,
    /// Orbit pitch in degrees (-89 to 89).
    #[arg(long, allow_hyphen_values = true)]
    pitch: Option<f32>,
    /// Vertical field of view in degrees.
    #[arg(long)]
    fov: Option<f32>,
    #[arg(long, conflicts_with = "perspective")]
    ortho: bool,
    #[arg(long)]
    perspective: bool,
    /// Aspect ratio used when framing (default 16:9).
    #[arg(long)]
    aspect: Option<f32>,
}

#[derive(Args)]
pub(crate) struct RenderArgs {
    file: PathBuf,
    /// Output image, .png or .jpg (default: the scene's render output,
    /// render.output.folder, file_name and format).
    #[arg(short, long)]
    out: Option<PathBuf>,
    #[command(flatten)]
    options: render::Options,
    #[command(flatten)]
    frames: sequence::FrameArgs,
}

#[derive(Args)]
pub(crate) struct BlenderArgs {
    file: PathBuf,
    /// Output Python script.
    #[arg(short, long)]
    out: PathBuf,
    #[command(flatten)]
    options: blender::Options,
}

fn parse_kind(value: &str) -> Result<AddKind, String> {
    value
        .parse()
        .map_err(|error: anyhow::Error| error.to_string())
}

pub(crate) fn parse_vec3(value: &str) -> Result<[f32; 3], String> {
    let numbers = parse_numbers(value)?;
    match numbers.as_slice() {
        [x, y, z] => Ok([*x, *y, *z]),
        _ => Err(format!("expected x,y,z, got `{value}`")),
    }
}

fn parse_extent(value: &str) -> Result<Extent, String> {
    let numbers = parse_numbers(value)?;
    match numbers.as_slice() {
        [s] => Ok(Extent::Uniform(*s)),
        [x, y, z] => Ok(Extent::Axes([*x, *y, *z])),
        _ => Err(format!("expected one number or x,y,z, got `{value}`")),
    }
}

fn parse_numbers(value: &str) -> Result<Vec<f32>, String> {
    value
        .trim_matches(|c| c == '[' || c == ']')
        .split(',')
        .map(|part| {
            part.trim()
                .parse::<f32>()
                .ok()
                .filter(|number| number.is_finite())
                .ok_or_else(|| format!("`{}` is not a number", part.trim()))
        })
        .collect()
}

/// `key=value` pairs. Values are JSON when they parse as JSON (numbers,
/// arrays, booleans, quoted strings) and plain text otherwise.
pub(crate) fn parse_assignments(pairs: &[String]) -> Result<Values> {
    Ok(parse_typed(pairs)?.0)
}

/// [`parse_assignments`], with the text of the values that were not text.
fn parse_typed(pairs: &[String]) -> Result<(Values, Typed)> {
    let mut values = Values::new();
    let mut typed = Typed::new();
    for pair in pairs {
        let (key, value) = pair
            .split_once('=')
            .with_context(|| format!("Expected key=value, got `{pair}`"))?;
        let key = key.trim();
        if key.is_empty() {
            bail!("Missing key in `{pair}`");
        }
        let parsed = serde_json::from_str::<Value>(value.trim())
            .unwrap_or_else(|_| Value::String(value.to_owned()));
        if parsed.is_string() {
            typed.remove(key);
        } else {
            typed.insert(key.to_owned(), value.to_owned());
        }
        values.insert(key.to_owned(), parsed);
    }
    Ok((values, typed))
}

fn main() -> ExitCode {
    let json = std::env::args().any(|arg| arg == "--json");
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error) => {
            use clap::error::ErrorKind;
            if json
                && !matches!(
                    error.kind(),
                    ErrorKind::DisplayHelp
                        | ErrorKind::DisplayVersion
                        | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
                )
            {
                let message = error.render().to_string();
                let message = message.trim().trim_start_matches("error: ");
                println!("{}", json!({"ok": false, "error": message, "usage": true}));
                return ExitCode::from(2);
            }
            error.exit();
        }
    };
    let mut out = Output::new(cli.json);
    match run(cli.command, &mut out) {
        Ok(()) => {
            out.finish();
            ExitCode::SUCCESS
        }
        Err(error) => {
            out.fail(&error);
            ExitCode::FAILURE
        }
    }
}

/// Load, apply one op, regenerate parts if needed, and save.
fn edit(file: &PathBuf, op: Op, out: &mut Output) -> Result<()> {
    edit_typed(file, op, &Typed::new(), out)
}

/// [`edit`] for an op with typed `values` (see [`parse_typed`]).
fn edit_typed(file: &PathBuf, op: Op, typed: &Typed, out: &mut Output) -> Result<()> {
    let mut scene = document::load(file, out)?;
    let outcome = ops::apply_typed(&mut scene, &op, typed)?;
    let parts = cad::regenerate_pending(&mut scene)?;
    document::save(&scene, file)?;
    out.outcome(&outcome);
    out.parts(&parts);
    out.set("file", json!(file));
    Ok(())
}

fn run(command: Command, out: &mut Output) -> Result<()> {
    match command {
        Command::New {
            file,
            template,
            force,
        } => {
            if file.exists() && !force {
                bail!(
                    "{} already exists · pass --force to replace it",
                    file.display()
                );
            }
            let mut scene = match template {
                Template::Empty => supersolid_core::Scene::empty(),
                Template::Studio => document::studio(),
            };
            let parts = cad::regenerate_pending(&mut scene)?;
            document::save(&scene, &file)?;
            out.parts(&parts);
            out.set("file", json!(file));
            out.set("objects", json!(scene.objects.len()));
            out.line(format!(
                "Created {} ({} objects)",
                file.display(),
                scene.objects.len()
            ));
            Ok(())
        }
        Command::Info { file } => {
            let mut scene = document::load(&file, out)?;
            // Bounds need tessellated parts; nothing is saved.
            let parts = cad::regenerate_pending(&mut scene)?;
            let info = ops::info(&scene);
            out.parts(&parts);
            out.info(&file, &info);
            Ok(())
        }
        Command::Add(args) => {
            let (values, typed) = parse_typed(&args.values)?;
            let op = Op::Add(AddOp {
                kind: args.kind,
                name: args.name,
                at: args.at,
                rotate: args.rotate,
                scale: args.scale,
                size: args.size,
                look_at: args.look_at,
                parent: args.parent,
                light: args.light.map(|light| match light {
                    LightArg::Point => LightType::Point,
                    LightArg::Spot => LightType::Spot,
                    LightArg::Area => LightType::Area,
                    LightArg::Sun => LightType::Sun,
                }),
                preset: args.preset,
                values,
            });
            edit_typed(&args.file, op, &typed, out)
        }
        Command::Set {
            file,
            target,
            values,
        } => {
            let (values, typed) = parse_typed(&values)?;
            edit_typed(&file, Op::Set(SetOp { target, values }), &typed, out)
        }
        Command::Remove {
            file,
            target,
            children,
        } => edit(&file, Op::Remove(RemoveOp { target, children }), out),
        Command::Duplicate {
            file,
            target,
            name,
            linked,
            at,
        } => edit(
            &file,
            Op::Duplicate(DuplicateOp {
                target,
                name,
                linked,
                at,
            }),
            out,
        ),
        Command::Rename { file, target, name } => {
            edit(&file, Op::Rename(RenameOp { target, name }), out)
        }
        Command::Parent {
            file,
            target,
            parent,
            clear,
            keep_local,
        } => {
            if parent.is_none() && !clear {
                bail!("Name a parent, or pass --clear to remove the parent");
            }
            edit(
                &file,
                Op::Parent(ParentOp {
                    target,
                    parent,
                    keep_transform: !keep_local,
                }),
                out,
            )
        }
        Command::Material {
            file,
            target,
            preset,
            single_user,
            slot,
            values,
        } => {
            let (values, typed) = parse_typed(&values)?;
            let op = Op::Material(MaterialOp {
                target,
                preset,
                values,
                single_user,
                slot,
            });
            edit_typed(&file, op, &typed, out)
        }
        Command::Presets => {
            let presets = ops::material_presets();
            for preset in &presets {
                out.line(format!("{:14} {}", preset.name, preset.description));
            }
            out.set("presets", serde_json::to_value(&presets)?);
            Ok(())
        }
        Command::View(args) => edit(
            &args.file,
            Op::View(ViewOp {
                from: args.from,
                to: args.to,
                yaw: args.yaw,
                pitch: args.pitch,
                fov: args.fov,
                orthographic: if args.ortho {
                    Some(true)
                } else if args.perspective {
                    Some(false)
                } else {
                    None
                },
                frame: args.frame,
                objects: args.objects,
                aspect: args.aspect,
            }),
            out,
        ),
        Command::Import {
            file,
            path,
            name,
            unit,
        } => {
            let mut scene = document::load(&file, out)?;
            let report = exchange::import(&mut scene, &path, name.as_deref(), unit)?;
            document::save(&scene, &file)?;
            if report.objects.len() > 1 {
                out.line(format!(
                    "Imported {} as {} objects, starting with `{}`",
                    path.display(),
                    report.objects.len(),
                    report.name
                ));
            } else {
                out.line(format!("Imported {} as `{}`", path.display(), report.name));
            }
            for note in &report.notes {
                out.note(note);
            }
            out.set("imported", serde_json::to_value(&report)?);
            Ok(())
        }
        Command::Export {
            file,
            out: path,
            selected,
            unit,
        } => {
            let mut scene = document::load(&file, out)?;
            let parts = cad::regenerate_pending(&mut scene)?;
            out.parts(&parts);
            let report = exchange::export(&scene, &path, &selected, unit)?;
            out.line(format!(
                "Exported {} object(s) to {}",
                report.objects.len(),
                path.display()
            ));
            for note in &report.notes {
                out.note(note);
            }
            out.set("exported", serde_json::to_value(&report)?);
            Ok(())
        }
        Command::Render(args) => sequence::run(args, out),
        Command::Key(args) => key::run(args, out),
        Command::Nodes(args) => nodes::run(args, out),
        Command::Slot(args) => slot::run(args, out),
        Command::Exec {
            file,
            script,
            dry_run,
        } => exec::run(&file, &script, dry_run, out),
        Command::Blender(args) => {
            let mut scene = document::load(&args.file, out)?;
            let parts = cad::regenerate_pending(&mut scene)?;
            out.parts(&parts);
            let report = blender::write(&scene, &args.out, &args.options)?;
            out.blender(&args.out, &report);
            Ok(())
        }
        Command::Schema { topic } => {
            out.raw(schema::schema(topic)?);
            Ok(())
        }
    }
}
