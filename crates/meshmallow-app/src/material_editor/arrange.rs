//! Arrange: lay a node graph out left to right, in columns by depth.
//!
//! Each node sits one column left of the furthest-left node it feeds, so the
//! output is rightmost and every wire runs forward. Columns are ordered by
//! the heights of the sockets they feed (so wires into one column do not
//! cross), and each node is placed as close to level with those sockets as
//! the column allows without overlaps: a weighted least-squares fit under
//! minimum gaps, solved exactly by pool-adjacent-violators. A plain chain
//! (one node feeding the only linked input of the next) lines up by tops
//! instead, so chains read as rows rather than staircases. A column taller
//! than the tallest node needs moves its lowest leaf nodes one column
//! further left rather than stacking them, and every position lands on the
//! canvas grid.
use meshmallow_core::shader_graph::{GraphKind, GraphNode, NodeGraph};
use std::collections::HashMap;

/// The canvas dot grid nodes snap to, in canvas units.
pub(crate) const GRID: f32 = 20.;
/// Space between columns: room for wires to bend between them.
pub(crate) const COLUMN_GAP: f32 = 80.;
/// Space between nodes in a column.
pub(crate) const NODE_GAP: f32 = 30.;
/// Columns may always grow to at least this height before splitting.
const MIN_COLUMN_LIMIT: f32 = 520.;

/// `value` on the grid.
pub(crate) fn snap(value: f32) -> f32 {
    (value / GRID).round() * GRID
}

fn snap_up(value: f32) -> f32 {
    (value / GRID).ceil() * GRID
}

fn snap_down(value: f32) -> f32 {
    (value / GRID).floor() * GRID
}

/// The tallest a column grows before its leaf nodes move left.
pub(crate) fn column_limit(tallest: f32) -> f32 {
    (tallest * 1.1).max(MIN_COLUMN_LIMIT)
}

/// A link between node indices: `in_y` is the input's height within its
/// node, and `lift` how far the source's top sits below the target's when
/// the two are level (socket to socket, or top to top in a chain).
#[derive(Clone, Copy)]
struct Edge {
    from: usize,
    to: usize,
    in_y: f32,
    lift: f32,
}

/// Positions that lay `graph` out left to right. `is_output` marks the
/// graph's output, `size` gives a node's width and height, and `input_y` and
/// `output_y` a socket's height within its node.
pub(crate) fn arrange<K: GraphKind>(
    graph: &NodeGraph<K>,
    is_output: impl Fn(&GraphNode<K>) -> bool,
    size: impl Fn(&GraphNode<K>) -> (f32, f32),
    input_y: impl Fn(&GraphNode<K>, &str) -> Option<f32>,
    output_y: impl Fn(&GraphNode<K>, &str) -> Option<f32>,
) -> Vec<(u32, [f32; 2])> {
    let nodes = &graph.nodes;
    let n = nodes.len();
    let index: HashMap<u32, usize> = nodes.iter().enumerate().map(|(i, n)| (n.id, i)).collect();
    let sizes: Vec<(f32, f32)> = nodes.iter().map(&size).collect();
    let mut edges: Vec<Edge> = graph
        .links
        .iter()
        .filter_map(|link| {
            let from = *index.get(&link.from)?;
            let to = *index.get(&link.to)?;
            let out_y = output_y(&nodes[from], &link.output).unwrap_or(sizes[from].1 / 2.);
            let in_y = input_y(&nodes[to], &link.input).unwrap_or(sizes[to].1 / 2.);
            (from != to).then_some(Edge {
                from,
                to,
                in_y,
                lift: in_y - out_y,
            })
        })
        .collect();
    // A chain link lines up tops: sockets level would step every node in
    // the chain down by its header and outputs.
    let outgoing = |i: usize, edges: &[Edge]| edges.iter().filter(|e| e.from == i).count();
    let incoming = |i: usize, edges: &[Edge]| edges.iter().filter(|e| e.to == i).count();
    let chain: Vec<bool> = edges
        .iter()
        .map(|e| outgoing(e.from, &edges) == 1 && incoming(e.to, &edges) == 1)
        .collect();
    for (e, chain) in edges.iter_mut().zip(chain) {
        if chain {
            e.lift = 0.;
        }
    }
    let output: Vec<bool> = nodes.iter().map(&is_output).collect();
    let feeds: Vec<bool> = (0..n).map(|i| edges.iter().any(|e| e.from == i)).collect();
    let fed: Vec<bool> = (0..n).map(|i| edges.iter().any(|e| e.to == i)).collect();

    // Depth: the longest path to a node that feeds nothing. A loop (which a
    // valid graph never has) stops the relaxation after `n` rounds.
    let mut rank = vec![0usize; n];
    for _ in 0..n {
        let mut changed = false;
        for e in &edges {
            if rank[e.from] < rank[e.to] + 1 {
                rank[e.from] = rank[e.to] + 1;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    // Loose nodes that feed nothing stand beside the output, not on it.
    for i in 0..n {
        if !feeds[i] && !output[i] {
            rank[i] = rank[i].max(1);
        }
    }

    let tallest = sizes.iter().map(|s| s.1).fold(0f32, f32::max);
    let limit = column_limit(tallest);
    let mut y = vec![0f32; n];
    let mut placed = vec![false; n];
    let mut columns: Vec<Vec<usize>> = Vec::new();
    let mut column = 0;
    while column <= rank.iter().copied().max().unwrap_or(0) {
        let mut members: Vec<usize> = (0..n).filter(|&i| rank[i] == column).collect();
        // Order by the mean height of the sockets each node feeds.
        let key = |i: usize, y: &[f32], placed: &[bool]| {
            mean(
                edges
                    .iter()
                    .filter(|e| e.from == i && placed[e.to])
                    .map(|e| y[e.to] + e.in_y),
            )
            .unwrap_or(f32::MAX)
        };
        members.sort_by(|&a, &b| {
            key(a, &y, &placed)
                .total_cmp(&key(b, &y, &placed))
                .then(a.cmp(&b))
        });
        // No tall stacks: the lowest leaves move one column left.
        while members.len() > 1 && stack_height(&members, &sizes) > limit {
            let Some(at) = members.iter().rposition(|&i| !fed[i] && !output[i]) else {
                break;
            };
            let moved = members.remove(at);
            rank[moved] += 1;
        }
        let targets: Vec<Option<f32>> = members
            .iter()
            .map(|&i| toward_consumers(i, &edges, &y, &placed))
            .collect();
        for (i, top) in members.iter().zip(pack(&targets, &members, &sizes)) {
            y[*i] = top;
            placed[*i] = true;
        }
        columns.push(members);
        column += 1;
    }

    // Refine: outputs and loose nodes level with what feeds them, then every
    // other node level with what it feeds again.
    for _ in 0..2 {
        for members in &columns {
            let targets: Vec<Option<f32>> = members
                .iter()
                .map(|&i| {
                    toward_consumers(i, &edges, &y, &placed)
                        .or_else(|| {
                            mean(
                                edges
                                    .iter()
                                    .filter(|e| e.to == i)
                                    .map(|e| y[e.from] - e.lift),
                            )
                        })
                        .or(Some(y[i]))
                })
                .collect();
            for (i, top) in members.iter().zip(pack(&targets, members, &sizes)) {
                y[*i] = top;
            }
        }
    }

    // Columns right to left, each as wide as its widest node, left aligned
    // so a column's inputs line up.
    let mut x = vec![0f32; n];
    let mut right = 0f32;
    let mut first = true;
    for members in &columns {
        if members.is_empty() {
            continue;
        }
        let width = members.iter().map(|&i| sizes[i].0).fold(0f32, f32::max);
        let left = if first {
            0.
        } else {
            snap_down(right - COLUMN_GAP - width)
        };
        first = false;
        for &i in members {
            x[i] = left;
        }
        right = left;
    }
    nodes
        .iter()
        .enumerate()
        .map(|(i, node)| (node.id, [x[i], y[i]]))
        .collect()
}

fn mean(values: impl Iterator<Item = f32>) -> Option<f32> {
    let (sum, count) = values.fold((0f32, 0usize), |(s, c), v| (s + v, c + 1));
    (count > 0).then(|| sum / count as f32)
}

/// The top that puts node `i`'s outputs level with the inputs it feeds.
fn toward_consumers(i: usize, edges: &[Edge], y: &[f32], placed: &[bool]) -> Option<f32> {
    mean(
        edges
            .iter()
            .filter(|e| e.from == i && placed[e.to])
            .map(|e| y[e.to] + e.lift),
    )
}

fn stack_height(members: &[usize], sizes: &[(f32, f32)]) -> f32 {
    members.iter().map(|&i| sizes[i].1).sum::<f32>()
        + NODE_GAP * members.len().saturating_sub(1) as f32
}

/// Tops for a column's nodes, in order: each as near its target as a
/// least-squares fit allows while neighbours keep [`NODE_GAP`] between
/// them, snapped to the grid. Nodes without a target follow their
/// neighbours.
fn pack(targets: &[Option<f32>], members: &[usize], sizes: &[(f32, f32)]) -> Vec<f32> {
    // With z = top - offset, the gaps become z non-decreasing: isotonic
    // regression, solved by merging adjacent blocks that violate it.
    let mut offsets = Vec::with_capacity(members.len());
    let mut offset = 0.;
    for &i in members {
        offsets.push(offset);
        offset += sizes[i].1 + NODE_GAP;
    }
    // (weight, weighted sum, count)
    let mut blocks: Vec<(f32, f32, usize)> = Vec::new();
    for (k, target) in targets.iter().enumerate() {
        let (value, weight) = match target {
            Some(t) => (*t, 1.),
            None => (0., 1e-4),
        };
        blocks.push((weight, weight * (value - offsets[k]), 1));
        while let [.., a, b] = blocks.as_slice()
            && a.1 / a.0 > b.1 / b.0
        {
            let (b, a) = (blocks.pop().unwrap(), blocks.pop().unwrap());
            blocks.push((a.0 + b.0, a.1 + b.1, a.2 + b.2));
        }
    }
    let mut tops = Vec::with_capacity(members.len());
    let mut floor = f32::MIN;
    let mut k = 0;
    for (weight, sum, count) in blocks {
        for _ in 0..count {
            let mut top = snap(sum / weight + offsets[k]);
            if top < floor {
                top = snap_up(floor);
            }
            floor = top + sizes[members[k]].1 + NODE_GAP;
            tops.push(top);
            k += 1;
        }
    }
    tops
}

#[cfg(test)]
mod tests {
    use super::{COLUMN_GAP, GRID, NODE_GAP, arrange, column_limit};
    use meshmallow_core::shader_graph::{
        GraphNode, MathOp, NodeKind, RampInterpolation, ShaderGraph,
    };

    type Placed = Vec<(u32, [f32; 2])>;

    fn rect(positions: &Placed, id: u32, size: (f32, f32)) -> [f32; 4] {
        let p = positions.iter().find(|(n, _)| *n == id).unwrap().1;
        [p[0], p[1], size.0, size.1]
    }

    fn assert_no_overlaps(
        graph: &ShaderGraph,
        positions: &Placed,
        size: impl Fn(u32) -> (f32, f32),
    ) {
        for a in &graph.nodes {
            for b in &graph.nodes {
                if a.id >= b.id {
                    continue;
                }
                let (ra, rb) = (
                    rect(positions, a.id, size(a.id)),
                    rect(positions, b.id, size(b.id)),
                );
                let apart = ra[0] + ra[2] <= rb[0]
                    || rb[0] + rb[2] <= ra[0]
                    || ra[1] + ra[3] + NODE_GAP - GRID <= rb[1]
                    || rb[1] + rb[3] + NODE_GAP - GRID <= ra[1];
                assert!(apart, "nodes {} and {} overlap: {ra:?} {rb:?}", a.id, b.id);
            }
        }
    }

    fn is_output(node: &GraphNode<NodeKind>) -> bool {
        matches!(node.kind, NodeKind::MaterialOutput)
    }

    #[test]
    fn arrange_runs_left_to_right_and_orders_columns_by_their_targets() {
        let mut graph = ShaderGraph::new_default();
        let surface = graph.surface_node().unwrap();
        let output = graph.output_node().unwrap();
        let noise = graph.add_node(NodeKind::Noise, [500., 500.]);
        let bump = graph.add_node(NodeKind::Bump { invert: false }, [0., 0.]);
        let ramp = graph.add_node(
            NodeKind::ColorRamp {
                interpolation: RampInterpolation::Linear,
                stops: Vec::new(),
            },
            [900., 900.],
        );
        for (from, out, to, input) in [
            (noise, "fac", ramp, "fac"),
            (noise, "fac", bump, "height"),
            (ramp, "color", surface, "base_color"),
            (bump, "normal", surface, "normal"),
        ] {
            graph.connect(from, out, to, input).unwrap();
        }
        // Base color sits high on the surface node, the normal low.
        let positions = arrange(
            &graph,
            is_output,
            |_| (100., 120.),
            |_, input| Some(if input == "normal" { 110. } else { 40. }),
            |_, _| Some(40.),
        );
        let at = |id: u32| positions.iter().find(|(n, _)| *n == id).unwrap().1;
        assert!(at(output)[0] > at(surface)[0]);
        assert!(at(surface)[0] > at(ramp)[0]);
        assert_eq!(at(ramp)[0], at(bump)[0]);
        assert!(at(ramp)[1] < at(bump)[1], "the ramp feeds the higher input");
        assert!(at(noise)[0] < at(ramp)[0]);
        // The noise sits between the two nodes it feeds.
        assert!(at(noise)[1] >= at(ramp)[1] && at(noise)[1] <= at(bump)[1]);
        // The output is level with the surface's output socket.
        assert_eq!(at(output)[1], at(surface)[1]);
        assert_no_overlaps(&graph, &positions, |_| (100., 120.));
    }

    /// Many nodes feeding one: Math nodes into a chain of Mix inputs, plus a
    /// node that feeds two columns.
    #[test]
    fn fan_in_graphs_keep_depth_order_without_overlaps_or_tall_stacks() {
        let mut graph = ShaderGraph::new_default();
        let surface = graph.surface_node().unwrap();
        let mix = graph.add_node(
            NodeKind::Mix {
                blend: Default::default(),
                clamp: false,
            },
            [0., 0.],
        );
        graph.connect(mix, "result", surface, "base_color").unwrap();
        let mut leaves = Vec::new();
        let math = |graph: &mut ShaderGraph| {
            graph.add_node(
                NodeKind::Math {
                    op: MathOp::Multiply,
                    clamp: false,
                },
                [0., 0.],
            )
        };
        let a = math(&mut graph);
        let b = math(&mut graph);
        graph.connect(a, "value", mix, "fac").unwrap();
        graph.connect(b, "value", mix, "a").unwrap();
        for input in ["a", "b", "c"] {
            let leaf = math(&mut graph);
            graph.connect(leaf, "value", a, input).unwrap();
            leaves.push(leaf);
        }
        for input in ["a", "b", "c"] {
            let leaf = math(&mut graph);
            graph.connect(leaf, "value", b, input).unwrap();
            leaves.push(leaf);
        }
        // One source feeding both a deep and a shallow node.
        let shared = graph.add_node(NodeKind::Noise, [0., 0.]);
        graph.connect(shared, "fac", leaves[0], "a").unwrap();
        graph
            .connect(shared, "fac", surface, "specular_roughness")
            .unwrap();

        let size = |id: u32| {
            if id == surface {
                (224., 300.)
            } else {
                (170., 140.)
            }
        };
        let sizes = |node: &GraphNode<NodeKind>| size(node.id);
        let positions = arrange(
            &graph,
            is_output,
            sizes,
            |node, input| {
                let index = node.kind.inputs().iter().position(|d| d.name == input)?;
                Some(40. + 22. * index as f32)
            },
            |_, _| Some(40.),
        );
        let at = |id: u32| positions.iter().find(|(n, _)| *n == id).unwrap().1;
        // Depth order: every wire runs forward, past the column gap.
        for link in &graph.links {
            assert!(
                at(link.from)[0] + size(link.from).0 + COLUMN_GAP <= at(link.to)[0] + 0.01,
                "{} should sit left of {}",
                link.from,
                link.to
            );
        }
        // Siblings share a column, in the order of the sockets they feed.
        assert_eq!(at(a)[0], at(b)[0]);
        assert!(at(a)[1] < at(b)[1], "fac sits above a on the mix node");
        assert_no_overlaps(&graph, &positions, size);
        // Everything is on the grid.
        for (_, p) in &positions {
            assert_eq!(p[0] % GRID, 0.);
            assert_eq!(p[1] % GRID, 0.);
        }
        // No column is a tall stack: the six leaves split across columns.
        let mut columns: std::collections::BTreeMap<i64, Vec<u32>> = Default::default();
        for (id, p) in &positions {
            columns.entry(p[0] as i64).or_default().push(*id);
        }
        let limit = column_limit(300.);
        for ids in columns.values() {
            let top = ids.iter().map(|id| at(*id)[1]).fold(f32::MAX, f32::min);
            let bottom = ids
                .iter()
                .map(|id| at(*id)[1] + size(*id).1)
                .fold(f32::MIN, f32::max);
            assert!(
                ids.len() == 1 || bottom - top <= limit + 2. * GRID,
                "column of {} nodes is {} tall",
                ids.len(),
                bottom - top
            );
        }
        assert!(columns.len() >= 5, "{columns:?}");
    }

    /// A chain (texture coordinate, mapping, noise) reads as a row, not a
    /// staircase stepping down by each node's header.
    #[test]
    fn chains_line_up_by_their_tops() {
        let mut graph = ShaderGraph::new_default();
        let surface = graph.surface_node().unwrap();
        let noise = graph.add_node(NodeKind::Noise, [0., 0.]);
        let math = graph.add_node(
            NodeKind::Math {
                op: MathOp::Multiply,
                clamp: false,
            },
            [0., 0.],
        );
        let bump = graph.add_node(NodeKind::Bump { invert: false }, [0., 0.]);
        let ramp = graph.add_node(
            NodeKind::ColorRamp {
                interpolation: RampInterpolation::Linear,
                stops: Vec::new(),
            },
            [0., 0.],
        );
        for (from, out, to, input) in [
            (noise, "fac", math, "b"),
            (math, "value", bump, "height"),
            (bump, "normal", surface, "normal"),
            (ramp, "color", surface, "base_color"),
        ] {
            graph.connect(from, out, to, input).unwrap();
        }
        let positions = arrange(
            &graph,
            is_output,
            |_| (160., 140.),
            |node, input| {
                let index = node.kind.inputs().iter().position(|d| d.name == input)?;
                Some(60. + 22. * index as f32)
            },
            |_, _| Some(40.),
        );
        let at = |id: u32| positions.iter().find(|(n, _)| *n == id).unwrap().1;
        assert_eq!(at(noise)[1], at(math)[1]);
        assert_eq!(at(math)[1], at(bump)[1]);
        assert!(at(noise)[0] < at(math)[0] && at(math)[0] < at(bump)[0]);
        assert_no_overlaps(&graph, &positions, |_| (160., 140.));
    }

    #[test]
    fn loose_nodes_and_loops_still_get_places() {
        let mut graph = ShaderGraph::new_default();
        let loose = graph.add_node(NodeKind::Noise, [0., 0.]);
        let positions = arrange(&graph, is_output, |_| (100., 80.), |_, _| None, |_, _| None);
        assert_eq!(positions.len(), graph.nodes.len());
        let output = graph.output_node().unwrap();
        let at = |id: u32| positions.iter().find(|(n, _)| *n == id).unwrap().1;
        assert!(at(loose)[0] < at(output)[0]);
        // A loop from a hand-edited file must not hang.
        let a = graph.add_node(NodeKind::Noise, [0., 0.]);
        graph.links.push(meshmallow_core::shader_graph::Link {
            from: a,
            output: "fac".into(),
            to: loose,
            input: "scale".into(),
        });
        graph.links.push(meshmallow_core::shader_graph::Link {
            from: loose,
            output: "fac".into(),
            to: a,
            input: "scale".into(),
        });
        let positions = arrange(&graph, is_output, |_| (100., 80.), |_, _| None, |_, _| None);
        assert_eq!(positions.len(), graph.nodes.len());
    }
}
