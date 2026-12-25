//! `solid nodes`: geometry nodes from the command line. Each editing
//! subcommand runs one of the shared ops (`add_geometry_nodes`, `add_node`,
//! `remove_node`, `link_nodes`, `unlink_nodes`, `set_node`, `expose_input`,
//! `set_modifier_input`), so scripts can use the same ops through
//! `solid exec`.
use crate::output::Output;
use crate::{document, edit, parse_assignments};
use anyhow::{Result, bail};
use clap::{Args, Subcommand, ValueEnum};
use serde_json::json;
use std::path::PathBuf;
use supersolid_core::geometry_nodes::GeometryPreset;
use supersolid_core::ops::{
    self, AddGeometryNodesOp, AddNodeOp, ExposeInputOp, LinkNodesOp, Op, RemoveNodeOp,
    SetModifierInputOp, SetNodeOp, UnlinkNodesOp,
};

#[derive(Args)]
pub struct NodesArgs {
    #[command(subcommand)]
    command: NodesCommand,
}

#[derive(Clone, Copy, ValueEnum)]
enum Preset {
    /// Group Input straight to Group Output.
    Passthrough,
    /// Small ico spheres scattered over the surface (exposes Density, Seed, Size).
    Scatter,
}

/// Options every graph edit shares.
#[derive(Args)]
struct Graph {
    file: PathBuf,
    /// The mesh object (name or #id).
    target: String,
    /// The Geometry Nodes modifier (default: the object's last one).
    #[arg(long)]
    modifier: Option<String>,
}

#[derive(Subcommand)]
enum NodesCommand {
    /// Add a Geometry Nodes modifier to a mesh object.
    Modifier {
        file: PathBuf,
        target: String,
        #[arg(long, value_enum, default_value_t = Preset::Passthrough)]
        preset: Preset,
        /// Modifier name (default "Geometry Nodes").
        #[arg(long)]
        name: Option<String>,
    },
    /// Add a node. key=value pairs set inputs (radius=0.2, offset=[0,1,0])
    /// and settings (operation=multiply, object=Rock).
    Add {
        #[command(flatten)]
        graph: Graph,
        /// Node type id, e.g. uv_sphere or instance_on_points (see `solid nodes kinds`).
        kind: String,
        values: Vec<String>,
        /// A unique node name (default: the type's label).
        #[arg(long)]
        name: Option<String>,
        /// Canvas position x,y in pixels.
        #[arg(long, value_parser = parse_vec2, allow_hyphen_values = true)]
        at: Option<[f32; 2]>,
    },
    /// Remove a node and its links.
    Remove {
        #[command(flatten)]
        graph: Graph,
        /// Node name or #id.
        node: String,
    },
    /// Link FROM[:output] to TO[:input]; omitted sockets pick the first fit.
    Link {
        #[command(flatten)]
        graph: Graph,
        from: String,
        to: String,
    },
    /// Remove the links into TO:input (only those from --from when given).
    Unlink {
        #[command(flatten)]
        graph: Graph,
        /// Node and input as NODE:input.
        to: String,
        #[arg(long)]
        from: Option<String>,
    },
    /// Set a node's inputs and settings with key=value pairs, rename or move it.
    Set {
        #[command(flatten)]
        graph: Graph,
        node: String,
        values: Vec<String>,
        /// New node name.
        #[arg(long)]
        name: Option<String>,
        #[arg(long, value_parser = parse_vec2, allow_hyphen_values = true)]
        at: Option<[f32; 2]>,
    },
    /// Expose NODE:input as a field on the modifier.
    Expose {
        #[command(flatten)]
        graph: Graph,
        /// Node and input as NODE:input.
        socket: String,
        /// The field's name (default: the input's label).
        #[arg(long)]
        name: Option<String>,
    },
    /// Set exposed modifier inputs, e.g. Density=25 Seed=3.
    Input {
        #[command(flatten)]
        graph: Graph,
        #[arg(required = true)]
        values: Vec<String>,
    },
    /// Print a modifier's graph, exposed inputs and evaluation result.
    Show {
        file: PathBuf,
        target: String,
        #[arg(long)]
        modifier: Option<String>,
    },
    /// List node types with their sockets and settings.
    Kinds {
        /// Only this node type.
        kind: Option<String>,
    },
}

fn parse_vec2(value: &str) -> Result<[f32; 2], String> {
    let numbers: Vec<f32> = value
        .trim_matches(|c| c == '[' || c == ']')
        .split(',')
        .map(|part| {
            part.trim()
                .parse::<f32>()
                .map_err(|_| format!("`{part}` is not a number"))
        })
        .collect::<Result<_, _>>()?;
    match numbers.as_slice() {
        [x, y] if x.is_finite() && y.is_finite() => Ok([*x, *y]),
        _ => Err(format!("expected x,y, got `{value}`")),
    }
}

/// Split `NODE:socket` at the last colon. Node names may contain spaces
/// and dots; socket names are snake_case words.
fn socket(text: &str) -> (String, Option<String>) {
    match text.rsplit_once(':') {
        Some((node, socket))
            if !node.is_empty()
                && !socket.is_empty()
                && socket
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_') =>
        {
            (node.to_owned(), Some(socket.to_owned()))
        }
        _ => (text.to_owned(), None),
    }
}

pub fn run(args: NodesArgs, out: &mut Output) -> Result<()> {
    match args.command {
        NodesCommand::Modifier {
            file,
            target,
            preset,
            name,
        } => edit(
            &file,
            Op::AddGeometryNodes(AddGeometryNodesOp {
                target,
                preset: match preset {
                    Preset::Passthrough => GeometryPreset::Passthrough,
                    Preset::Scatter => GeometryPreset::ScatterOnSurface,
                },
                name,
            }),
            out,
        ),
        NodesCommand::Add {
            graph,
            kind,
            values,
            name,
            at,
        } => edit(
            &graph.file,
            Op::AddNode(AddNodeOp {
                target: graph.target,
                modifier: graph.modifier,
                kind,
                name,
                at,
                settings: Default::default(),
                values: parse_assignments(&values)?,
            }),
            out,
        ),
        NodesCommand::Remove { graph, node } => edit(
            &graph.file,
            Op::RemoveNode(RemoveNodeOp {
                target: graph.target,
                modifier: graph.modifier,
                node,
            }),
            out,
        ),
        NodesCommand::Link { graph, from, to } => {
            let (from, output) = socket(&from);
            let (to, input) = socket(&to);
            edit(
                &graph.file,
                Op::LinkNodes(LinkNodesOp {
                    target: graph.target,
                    modifier: graph.modifier,
                    from,
                    output,
                    to,
                    input,
                }),
                out,
            )
        }
        NodesCommand::Unlink { graph, to, from } => {
            let (to, Some(input)) = socket(&to) else {
                bail!("Name the input as NODE:input");
            };
            edit(
                &graph.file,
                Op::UnlinkNodes(UnlinkNodesOp {
                    target: graph.target,
                    modifier: graph.modifier,
                    to,
                    input,
                    from,
                }),
                out,
            )
        }
        NodesCommand::Set {
            graph,
            node,
            values,
            name,
            at,
        } => edit(
            &graph.file,
            Op::SetNode(SetNodeOp {
                target: graph.target,
                modifier: graph.modifier,
                node,
                values: parse_assignments(&values)?,
                settings: Default::default(),
                name,
                at,
            }),
            out,
        ),
        NodesCommand::Expose {
            graph,
            socket: text,
            name,
        } => {
            let (node, Some(input)) = socket(&text) else {
                bail!("Name the input as NODE:input");
            };
            edit(
                &graph.file,
                Op::ExposeInput(ExposeInputOp {
                    target: graph.target,
                    modifier: graph.modifier,
                    node,
                    input,
                    name,
                }),
                out,
            )
        }
        NodesCommand::Input { graph, values } => edit(
            &graph.file,
            Op::SetModifierInput(SetModifierInputOp {
                target: graph.target,
                modifier: graph.modifier,
                values: parse_assignments(&values)?,
            }),
            out,
        ),
        NodesCommand::Show {
            file,
            target,
            modifier,
        } => show(&file, &target, modifier.as_deref(), out),
        NodesCommand::Kinds { kind } => kinds(kind.as_deref(), out),
    }
}

fn show(file: &PathBuf, target: &str, modifier: Option<&str>, out: &mut Output) -> Result<()> {
    let scene = document::load(file, out)?;
    let graph = ops::node_graph(&scene, target, modifier)?;
    out.line(format!(
        "{} · {}{}",
        graph.object,
        graph.modifier,
        if graph.enabled { "" } else { " (disabled)" }
    ));
    for input in &graph.inputs {
        out.line(format!("  input {} = {}", input.name, input.value));
    }
    for node in &graph.nodes {
        let settings = if node.settings.is_empty() {
            String::new()
        } else {
            format!(" {}", serde_json::Value::Object(node.settings.clone()))
        };
        out.line(format!(
            "  #{} {} ({}){settings}",
            node.id, node.name, node.kind
        ));
        for input in &node.inputs {
            let source = if !input.links.is_empty() {
                format!("<- {}", input.links.join(", "))
            } else if let Some(value) = &input.value {
                format!("= {value}")
            } else if let Some(implicit) = input.implicit {
                format!("({implicit})")
            } else {
                String::new()
            };
            out.line(format!("      {} {source}", input.name));
        }
    }
    match (&graph.error, &graph.result) {
        (Some(error), _) => out.line(format!("  failed: {error}")),
        (None, Some(result)) => out.line(format!(
            "  result: {} vertices, {} faces",
            result["vertices"], result["faces"]
        )),
        _ => {}
    }
    out.set("file", json!(file));
    out.set("graph", serde_json::to_value(&graph)?);
    Ok(())
}

fn kinds(only: Option<&str>, out: &mut Output) -> Result<()> {
    let kinds: Vec<_> = ops::node_kinds()
        .into_iter()
        .filter(|k| only.is_none_or(|id| k.id == id))
        .collect();
    if kinds.is_empty() {
        bail!("Unknown node kind `{}`", only.unwrap_or_default());
    }
    for kind in &kinds {
        out.line(format!("{} ({}, {})", kind.id, kind.label, kind.category));
        for setting in &kind.settings {
            let choices: Vec<String> = setting.choices.iter().map(|c| c.to_string()).collect();
            out.line(format!(
                "    setting {} = {}{}",
                setting.key,
                setting.default,
                if choices.is_empty() {
                    String::new()
                } else {
                    format!(" · {}", choices.join(", "))
                }
            ));
        }
        for input in &kind.inputs {
            let default = match (&input.value, input.implicit) {
                (Some(value), _) => format!(" = {value}"),
                (None, Some(implicit)) => format!(" ({implicit})"),
                _ => String::new(),
            };
            out.line(format!(
                "    in  {} : {}{default}",
                input.name,
                input.ty.label().to_lowercase()
            ));
        }
        for output in &kind.outputs {
            out.line(format!(
                "    out {} : {}",
                output.name,
                output.ty.label().to_lowercase()
            ));
        }
    }
    out.set("kinds", serde_json::to_value(&kinds)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sockets_split_at_the_last_colon() {
        assert_eq!(
            socket("Distribute:points"),
            ("Distribute".into(), Some("points".into()))
        );
        assert_eq!(socket("UV sphere.001"), ("UV sphere.001".into(), None));
        assert_eq!(socket("Time: noon"), ("Time: noon".into(), None));
    }
}
