//! Wire routes on the node canvas, in canvas units.
//!
//! A wire leaves its output and enters its input horizontally. When the
//! plain S-curve between them would pass under another node, the wire takes
//! a lane instead: it bends into a horizontal run above or below the nodes
//! in its way just after its source, and back out just before its target,
//! keeping [`CLEARANCE`] from every node body. Reroute points split a wire
//! into legs routed the same way. Routes are polylines, so drawing and hit
//! testing share them.

/// Space a routed wire keeps from node bodies.
pub(crate) const CLEARANCE: f32 = 10.;
/// The straight run out of an output and into an input.
const STUB: f32 = 10.;
/// Samples per curve.
const CURVE_STEPS: usize = 20;
/// Lanes tried per leg before keeping the best so far.
const MAX_LANES: usize = 24;

/// A routed wire: its polyline, and where each reroute point falls on it.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Route {
    pub(crate) points: Vec<[f32; 2]>,
    /// The index in `points` of each reroute point, in order.
    pub(crate) via: Vec<usize>,
}

/// Route a wire from output `a` to input `b` through the reroute points
/// `via`, around `obstacles` (node rectangles as x, y, width, height).
/// `skip` lists obstacles the wire may touch: its own two nodes.
pub(crate) fn route(
    a: [f32; 2],
    b: [f32; 2],
    via: &[[f32; 2]],
    obstacles: &[[f32; 4]],
    skip: &[usize],
) -> Route {
    let mut stops = Vec::with_capacity(via.len() + 2);
    stops.push(a);
    stops.extend_from_slice(via);
    stops.push(b);
    let mut points = vec![a];
    let mut marks = Vec::with_capacity(via.len());
    for (index, pair) in stops.windows(2).enumerate() {
        if index > 0 {
            marks.push(points.len() - 1);
        }
        let leg = route_leg(pair[0], pair[1], obstacles, skip);
        points.extend(leg.into_iter().skip(1));
    }
    Route { points, via: marks }
}

/// One leg between two points the wire passes horizontally.
fn route_leg(a: [f32; 2], b: [f32; 2], obstacles: &[[f32; 4]], skip: &[usize]) -> Vec<[f32; 2]> {
    let direct = s_curve(a, b, bezier_reach(a, b));
    let direct_hits = hits(&direct, obstacles, skip);
    if direct_hits == 0 {
        return direct;
    }
    // Lanes: level with either end, or just clear of a node in the way.
    let (lo, hi) = (a[0].min(b[0]), a[0].max(b[0]));
    let mut lanes = vec![a[1], b[1]];
    for (index, r) in obstacles.iter().enumerate() {
        if skip.contains(&index) || r[0] + r[2] < lo || r[0] > hi {
            continue;
        }
        lanes.push(r[1] - CLEARANCE - 4.);
        lanes.push(r[1] + r[3] + CLEARANCE + 4.);
    }
    let detour = |lane: f32| (lane - a[1]).abs() + (lane - b[1]).abs();
    lanes.sort_by(|x, y| detour(*x).total_cmp(&detour(*y)));
    lanes.dedup_by(|x, y| (*x - *y).abs() < 1.);
    let mut best = (direct_hits, direct);
    for lane in lanes.into_iter().take(MAX_LANES) {
        let Some(path) = lane_path(a, b, lane) else {
            continue;
        };
        let count = hits(&path, obstacles, skip);
        if count < best.0 {
            best = (count, path);
            if count == 0 {
                break;
            }
        }
    }
    best.1
}

/// The plain curve from output `a` to input `b`, as a polyline: the wire
/// being dragged out of a socket.
pub(crate) fn curve(a: [f32; 2], b: [f32; 2]) -> Vec<[f32; 2]> {
    s_curve(a, b, bezier_reach(a, b))
}

/// How far the plain curve's handles reach.
fn bezier_reach(a: [f32; 2], b: [f32; 2]) -> f32 {
    ((b[0] - a[0]).abs() * 0.5).max(40.)
}

/// The run from `a` to `b` through a horizontal lane at height `lane`, or
/// None when the two ends are too close for two bends.
fn lane_path(a: [f32; 2], b: [f32; 2], lane: f32) -> Option<Vec<[f32; 2]>> {
    let bend = |dy: f32| (dy.abs() * 0.5).clamp(18., 60.);
    let (d1, d2) = (bend(lane - a[1]), bend(lane - b[1]));
    let x1 = a[0] + STUB;
    let x2 = b[0] - STUB;
    if x1 + d1 > x2 - d2 {
        return None;
    }
    let mut points = vec![a, [x1, a[1]]];
    let rise = s_curve([x1, a[1]], [x1 + d1, lane], d1 * 0.5);
    points.extend(rise.into_iter().skip(1));
    let fall = s_curve([x2 - d2, lane], [x2, b[1]], d2 * 0.5);
    points.extend(fall);
    points.push(b);
    points.dedup();
    Some(points)
}

/// A cubic from `a` to `b` leaving and arriving horizontally, its handles
/// `reach` long, as a polyline.
fn s_curve(a: [f32; 2], b: [f32; 2], reach: f32) -> Vec<[f32; 2]> {
    let (p1, p2) = ([a[0] + reach, a[1]], [b[0] - reach, b[1]]);
    (0..=CURVE_STEPS)
        .map(|step| {
            let t = step as f32 / CURVE_STEPS as f32;
            let u = 1. - t;
            let (w0, w1, w2, w3) = (u * u * u, 3. * u * u * t, 3. * u * t * t, t * t * t);
            [
                w0 * a[0] + w1 * p1[0] + w2 * p2[0] + w3 * b[0],
                w0 * a[1] + w1 * p1[1] + w2 * p2[1] + w3 * b[1],
            ]
        })
        .collect()
}

/// Segments of `path` that cross an obstacle grown by [`CLEARANCE`].
fn hits(path: &[[f32; 2]], obstacles: &[[f32; 4]], skip: &[usize]) -> usize {
    path.windows(2)
        .filter(|pair| {
            obstacles.iter().enumerate().any(|(index, r)| {
                !skip.contains(&index) && segment_hits_rect(pair[0], pair[1], grow(*r, CLEARANCE))
            })
        })
        .count()
}

fn grow(r: [f32; 4], by: f32) -> [f32; 4] {
    [r[0] - by, r[1] - by, r[2] + 2. * by, r[3] + 2. * by]
}

/// Whether segment `p`–`q` touches the inside of rectangle `r`
/// (Liang–Barsky clipping).
pub(crate) fn segment_hits_rect(p: [f32; 2], q: [f32; 2], r: [f32; 4]) -> bool {
    let (dx, dy) = (q[0] - p[0], q[1] - p[1]);
    let mut t0 = 0f32;
    let mut t1 = 1f32;
    for (step, gap) in [
        (-dx, p[0] - r[0]),
        (dx, r[0] + r[2] - p[0]),
        (-dy, p[1] - r[1]),
        (dy, r[1] + r[3] - p[1]),
    ] {
        if step == 0. {
            if gap < 0. {
                return false;
            }
        } else {
            let t = gap / step;
            if step < 0. {
                t0 = t0.max(t);
            } else {
                t1 = t1.min(t);
            }
            if t0 > t1 {
                return false;
            }
        }
    }
    true
}

/// The distance from `point` to the polyline, and the segment it is
/// nearest.
pub(crate) fn distance_to(points: &[[f32; 2]], point: [f32; 2]) -> Option<(f32, usize)> {
    points
        .windows(2)
        .enumerate()
        .map(|(index, pair)| (segment_distance(pair[0], pair[1], point), index))
        .min_by(|a, b| a.0.total_cmp(&b.0))
}

fn segment_distance(a: [f32; 2], b: [f32; 2], p: [f32; 2]) -> f32 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let length = dx * dx + dy * dy;
    let t = if length <= f32::EPSILON {
        0.
    } else {
        (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / length).clamp(0., 1.)
    };
    (p[0] - (a[0] + t * dx)).hypot(p[1] - (a[1] + t * dy))
}

/// Where a reroute point added at segment `segment` of `route` goes in its
/// list of points.
pub(crate) fn insertion_index(route: &Route, segment: usize) -> usize {
    route.via.iter().filter(|at| **at <= segment).count()
}

#[cfg(test)]
mod tests {
    use super::{CLEARANCE, distance_to, grow, insertion_index, route, segment_hits_rect};

    fn clear_of(points: &[[f32; 2]], r: [f32; 4]) -> bool {
        let r = grow(r, CLEARANCE - 0.5);
        points
            .windows(2)
            .all(|pair| !segment_hits_rect(pair[0], pair[1], r))
    }

    #[test]
    fn open_wires_are_plain_curves_between_their_sockets() {
        let r = route([0., 0.], [300., 80.], &[], &[], &[]);
        assert_eq!(r.points.first(), Some(&[0., 0.]));
        assert_eq!(r.points.last(), Some(&[300., 80.]));
        // Monotonic in x: no loops.
        assert!(r.points.windows(2).all(|p| p[1][0] >= p[0][0]));
    }

    #[test]
    fn wires_bend_around_nodes_in_their_way() {
        // A node straddling the straight path between the two sockets.
        let blocker = [120., -60., 120., 160.];
        let source = [-100., -20., 100., 60.];
        let target = [400., 40., 100., 80.];
        let obstacles = [source, blocker, target];
        let r = route([0., 0.], [400., 60.], &[], &obstacles, &[0, 2]);
        assert!(clear_of(&r.points, blocker), "{:?}", r.points);
        assert_eq!(r.points.last(), Some(&[400., 60.]));
        // It runs above or below the blocker, not through it.
        let lane = r.points[r.points.len() / 2][1];
        assert!(lane < -60. || lane > 100., "lane at {lane}");
    }

    #[test]
    fn reroute_points_split_a_wire_into_legs() {
        let r = route([0., 0.], [400., 0.], &[[200., 120.]], &[], &[]);
        assert_eq!(r.via.len(), 1);
        assert_eq!(r.points[r.via[0]], [200., 120.]);
        let (distance, segment) = distance_to(&r.points, [100., 60.]).unwrap();
        assert!(distance < 30.);
        assert_eq!(insertion_index(&r, segment), 0, "before the existing point");
        let (_, after) = distance_to(&r.points, [330., 50.]).unwrap();
        assert_eq!(insertion_index(&r, after), 1);
    }

    #[test]
    fn segments_and_rectangles() {
        let r = [0., 0., 10., 10.];
        assert!(segment_hits_rect([-5., 5.], [15., 5.], r));
        assert!(!segment_hits_rect([-5., 15.], [15., 15.], r));
        assert!(segment_hits_rect([5., 5.], [6., 6.], r));
        assert!(!segment_hits_rect([-5., -5.], [-1., 20.], r));
    }
}
