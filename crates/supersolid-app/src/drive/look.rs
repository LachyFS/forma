//! What a person can read in the window, from what was really painted.
//!
//! Nothing here asks the Studio what it holds. The last frame's glyphs are
//! put back together into lines, icons are named after their files, and
//! everything that is cut off, covered or see-through is left out, so a label
//! that is drawn wrongly is reported wrongly.
use gpui::Hsla;
use gpui_platform_apple::metal_renderer::driven::{Ink, Meaning, Painted};
use serde_json::{Value, json};
use std::collections::HashMap;

/// Below this, ink is not seen.
const FAINT: f32 = 0.06;
/// A control that cannot be used is drawn at 0.42 of its strength.
const DIMMED: f32 = 0.6;
/// From this on, a box hides what is under it.
const OPAQUE: f32 = 0.93;
/// From this on, a see-through box dims what is under it, as the shade behind
/// an open dialog does.
const SHADE: f32 = 0.25;
/// The largest box, in points, that is taken for a control.
const CONTROL: (f32, f32) = (640.0, 76.0);

/// Left, top, right and bottom, in points from the top left of the window.
type Area = [f32; 4];

/// The colors that say something by themselves.
#[derive(Clone, Copy)]
pub(super) struct Palette {
    /// Fills and ink of what is chosen or switched on.
    pub chosen: [Hsla; 4],
}

/// One thing a person would name: a label, a button, a value, an icon.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Item {
    pub text: String,
    pub icon: Option<String>,
    /// Where the words and the icon are.
    pub area: Area,
    /// The box drawn around this and nothing else.
    pub control: Option<Area>,
    pub dimmed: bool,
    pub chosen: bool,
    /// Whether a part of it is cut off.
    pub cut: bool,
    /// Whether something in front shades it, such as an open dialog.
    pub shaded: bool,
}

#[derive(Debug, Default)]
pub(super) struct Reading {
    pub items: Vec<Item>,
    pub tooltip: Option<String>,
    /// Whether the pointer is over the 3D view itself.
    pub over_view: bool,
    pointer: (f32, f32),
}

struct Piece {
    text: String,
    icon: Option<String>,
    area: Area,
    alpha: f32,
    color: Hsla,
    cut: bool,
    shaded: bool,
    control: Option<usize>,
}

/// A box as it was asked for. GPUI splits one with a border or round corners
/// into its inside and four strips, each a copy of the whole with a clip.
struct Panel {
    order: u32,
    area: Area,
    /// What fills the middle. `None` for a gradient, or for a mere border.
    color: Option<Hsla>,
    /// How strongly the box stands out by its inside or its border.
    strength: f32,
}

struct Pen {
    right: f32,
    baseline: f32,
    size: f32,
    color: Hsla,
}

/// Reads a frame. `trail` holds the places the pointer has been, the newest
/// last: a tooltip opens beside the place the pointer had at that moment.
pub(super) fn read(
    painted: &Painted,
    scale: f32,
    trail: &[(f32, f32)],
    palette: &Palette,
) -> Reading {
    let points = |area: [f32; 4]| area.map(|edge| edge / scale);
    let covers: Vec<(u32, Area)> = painted
        .fills
        .iter()
        .filter(|fill| fill.color.is_some_and(|color| color.a >= OPAQUE))
        .map(|fill| (fill.order, overlap(fill.bounds, fill.clip)))
        .chain(
            painted
                .pictures
                .iter()
                .map(|picture| (picture.order, overlap(picture.bounds, picture.clip))),
        )
        .map(|(order, area)| (order, points(area)))
        .filter(|(_, area)| !is_empty(*area))
        .collect();
    let covered = |order: u32, at: (f32, f32)| {
        covers
            .iter()
            .any(|(above, area)| *above > order && holds(*area, at))
    };
    let shaded = |order: u32, at: (f32, f32)| {
        painted.fills.iter().any(|fill| {
            fill.order > order
                && fill.color.is_some_and(|color| color.a >= SHADE)
                && holds(points(overlap(fill.bounds, fill.clip)), at)
        })
    };
    let panels: Vec<Panel> = panels(painted, scale)
        .into_iter()
        .filter(|panel| panel.strength > FAINT / 2.0)
        .filter(|panel| {
            // A knob over the middle of a switch hides nothing.
            !covers.iter().any(|(above, cover)| {
                *above > panel.order
                    && holds(*cover, middle(panel.area))
                    && size_of(*cover) >= size_of(panel.area)
            })
        })
        .collect();
    let control_at = |order: u32, area: Area| {
        let at = middle(area);
        // What lies under the nearest opaque box is no part of this.
        let ground = covers
            .iter()
            .filter(|(below, cover)| *below <= order && holds(*cover, at))
            .map(|(below, _)| *below)
            .max()
            .unwrap_or(0);
        panels
            .iter()
            .enumerate()
            .filter(|(_, panel)| {
                let outer = panel.area;
                (ground..=order).contains(&panel.order)
                    && outer[2] - outer[0] <= CONTROL.0
                    && outer[3] - outer[1] <= CONTROL.1
                    && holds(outer, at)
                    && outer[0] <= area[0] + 2.0
                    && outer[2] >= area[2] - 2.0
            })
            .min_by(|(_, a), (_, b)| size_of(a.area).total_cmp(&size_of(b.area)))
            .map(|(index, _)| index)
    };

    let mut seen: Vec<(&Ink, Area, bool)> = painted
        .ink
        .iter()
        .filter(|ink| ink.color.a > FAINT)
        .filter_map(|ink| {
            let whole = points(ink.bounds);
            let shown = points(overlap(ink.bounds, ink.clip));
            if is_empty(shown) || covered(ink.order, middle(shown)) {
                return None;
            }
            let part = size_of(shown) / size_of(whole).max(f32::EPSILON);
            (part > 0.3).then_some((ink, shown, part < 0.8))
        })
        .collect();
    seen.sort_by(|(a, area_a, _), (b, area_b, _)| {
        baseline(a, *area_a, scale)
            .total_cmp(&baseline(b, *area_b, scale))
            .then(area_a[0].total_cmp(&area_b[0]))
    });

    // Glyphs become words: the pen moved on by the glyph's advance, and what
    // is left between it and the next glyph is a space or the end of the text.
    let mut pieces: Vec<Piece> = Vec::new();
    let mut open: Vec<(usize, Pen)> = Vec::new();
    for (ink, area, cut) in seen {
        let control = control_at(ink.order, area);
        let shaded = shaded(ink.order, middle(area));
        match &ink.meaning {
            Meaning::Icon { path } => pieces.push(Piece {
                text: String::new(),
                icon: Some(icon_name(path)),
                area,
                alpha: ink.color.a,
                color: ink.color,
                cut,
                shaded,
                control,
            }),
            Meaning::Text {
                text,
                baseline,
                advance,
                size,
            } => {
                let (x, y) = (baseline[0] / scale, baseline[1] / scale);
                let size = size / scale;
                let right = x + advance / scale;
                open.retain(|(_, pen)| (pen.baseline - y).abs() < 0.75);
                let joined = open.iter_mut().find(|(index, pen)| {
                    let gap = (x - pen.right) / size;
                    let alike = same(pen.color, ink.color);
                    (pen.size - size).abs() < 0.1
                        && pieces[*index].control == control
                        && gap > -0.5
                        && gap < if alike { 0.8 } else { 0.4 }
                });
                match joined {
                    Some((index, pen)) => {
                        let piece = &mut pieces[*index];
                        if (x - pen.right) / size > 0.15 && !piece.text.ends_with(' ') {
                            piece.text.push(' ');
                        }
                        piece.text.push_str(text);
                        piece.area = union(piece.area, area);
                        piece.alpha = piece.alpha.max(ink.color.a);
                        piece.cut |= cut;
                        pen.right = right;
                    }
                    None => {
                        open.push((
                            pieces.len(),
                            Pen {
                                right,
                                baseline: y,
                                size,
                                color: ink.color,
                            },
                        ));
                        pieces.push(Piece {
                            text: text.clone(),
                            icon: None,
                            area,
                            alpha: ink.color.a,
                            color: ink.color,
                            cut,
                            shaded,
                            control,
                        });
                    }
                }
            }
        }
    }
    join_icons(&mut pieces);

    let tooltip_box = panels
        .iter()
        .filter(|panel| {
            panel.color.is_some_and(|color| color.a >= OPAQUE)
                && trail.iter().any(|at| opens_beside(panel.area, *at))
        })
        .map(|panel| panel.area)
        .max_by(|a, b| size_of(*a).total_cmp(&size_of(*b)));
    let mut tooltip = Vec::new();
    if let Some(area) = tooltip_box {
        pieces.retain(|piece| {
            let inside = holds(area, middle(piece.area));
            if inside {
                tooltip.push(piece.text.trim().to_owned());
            }
            !inside
        });
    }

    let mut alone = vec![0_u32; panels.len()];
    for piece in &pieces {
        if let Some(control) = piece.control {
            alone[control] += 1;
        }
    }
    let is_chosen = |color: Hsla| palette.chosen.iter().any(|chosen| same(*chosen, color));
    let mut items: Vec<Item> = pieces
        .into_iter()
        .filter(|piece| !piece.text.trim().is_empty() || piece.icon.is_some())
        .map(|piece| {
            let control = piece.control.filter(|control| alone[*control] == 1);
            let fill = control.and_then(|control| panels[control].color);
            Item {
                text: piece.text.trim().to_owned(),
                icon: piece.icon,
                area: piece.area,
                control: control.map(|control| panels[control].area),
                dimmed: piece.alpha < DIMMED,
                chosen: fill.is_some_and(is_chosen) || is_chosen(piece.color),
                cut: piece.cut,
                shaded: piece.shaded,
            }
        })
        .collect();
    // Swatches, switches and check boxes have neither words nor an icon.
    let mut plain: Vec<Item> = Vec::new();
    for (index, panel) in panels.iter().enumerate() {
        let area = panel.area;
        let (width, height) = (area[2] - area[0], area[3] - area[1]);
        let small = (11.0..=48.0).contains(&width) && (11.0..=32.0).contains(&height);
        if small
            && alone[index] == 0
            && tooltip_box.is_none_or(|tooltip| !holds(tooltip, middle(area)))
            && !items
                .iter()
                .any(|item| holds(grown(area, 1.0), middle(item.area)))
            && !plain.iter().any(|item| holds(item.area, middle(area)))
        {
            plain.push(Item {
                text: String::new(),
                icon: None,
                area,
                control: Some(area),
                dimmed: panel.strength < DIMMED / 2.0,
                chosen: panel.color.is_some_and(is_chosen),
                cut: false,
                shaded: shaded(panel.order, middle(area)),
            });
        }
    }
    items.append(&mut plain);
    items.sort_by(|a, b| {
        let row = |item: &Item| (middle(item.area).1 / 7.0).round();
        row(a)
            .total_cmp(&row(b))
            .then(a.area[0].total_cmp(&b.area[0]))
    });

    let pointer = trail.last().copied().unwrap_or_default();
    let over_view = painted
        .pictures
        .iter()
        .filter(|picture| picture.surface)
        .map(|picture| (picture.order, points(overlap(picture.bounds, picture.clip))))
        .any(|(order, area)| {
            holds(area, pointer) && !covered(order, pointer) && !shaded(order, pointer)
        });
    Reading {
        items,
        tooltip: (!tooltip.is_empty()).then(|| tooltip.join(" ")),
        over_view,
        pointer,
    }
}

/// Puts the pieces GPUI made of each box together again.
fn panels(painted: &Painted, scale: f32) -> Vec<Panel> {
    let mut panels: Vec<Panel> = Vec::new();
    let mut known: HashMap<[u32; 8], usize> = HashMap::new();
    for fill in &painted.fills {
        let shown = overlap(fill.bounds, fill.clip);
        if is_empty(shown) {
            continue;
        }
        let shown = shown.map(|edge| edge / scale);
        let border = [fill.border.h, fill.border.s, fill.border.l, fill.border.a];
        let mut key = [0; 8];
        for (key, value) in key.iter_mut().zip(fill.bounds.iter().chain(&border)) {
            *key = value.to_bits();
        }
        let strength = fill
            .color
            .map_or(1.0, |color| color.a)
            .max(if fill.bordered { fill.border.a } else { 0.0 });
        let index = *known.entry(key).or_insert_with(|| {
            panels.push(Panel {
                order: fill.order,
                area: shown,
                color: None,
                strength,
            });
            panels.len() - 1
        });
        let panel = &mut panels[index];
        panel.area = union(panel.area, shown);
        panel.strength = panel.strength.max(strength);
        let center = [
            (fill.bounds[0] + fill.bounds[2]) / 2.0 / scale,
            (fill.bounds[1] + fill.bounds[3]) / 2.0 / scale,
        ];
        // The strips can lie over other things than the inside, and so later.
        if holds(shown, (center[0], center[1])) || panel.color.is_none() {
            panel.order = fill.order;
        }
        if holds(shown, (center[0], center[1])) {
            panel.color = fill.color;
        }
    }
    panels
}

/// An icon at the start of a label belongs to it.
fn join_icons(pieces: &mut Vec<Piece>) {
    let mut index = 0;
    while index < pieces.len() {
        let icon = &pieces[index];
        let label = (icon.icon.is_some() && icon.text.is_empty())
            .then(|| {
                pieces
                    .iter()
                    .enumerate()
                    .filter(|(_, label)| {
                        let gap = label.area[0] - icon.area[2];
                        label.icon.is_none()
                            && label.control == icon.control
                            && (-1.0..=12.0).contains(&gap)
                            && (middle(label.area).1 - middle(icon.area).1).abs() <= 6.0
                    })
                    .min_by(|(_, a), (_, b)| a.area[0].total_cmp(&b.area[0]))
                    .map(|(label, _)| label)
            })
            .flatten();
        let Some(label) = label else {
            index += 1;
            continue;
        };
        let icon = pieces.remove(index);
        let label = &mut pieces[if label > index { label - 1 } else { label }];
        label.icon = icon.icon;
        label.area = union(label.area, icon.area);
        label.cut |= icon.cut;
        label.alpha = label.alpha.max(icon.alpha);
    }
}

impl Item {
    /// The place to click.
    pub(super) fn at(&self) -> (f32, f32) {
        middle(self.control.unwrap_or(self.area))
    }

    fn json(&self) -> Value {
        let area = self.control.unwrap_or(self.area);
        let at = self.at();
        let mut value = json!({
            "x": at.0.round(),
            "y": at.1.round(),
            "w": (area[2] - area[0]).round(),
            "h": (area[3] - area[1]).round(),
        });
        let fields = [
            (!self.text.is_empty()).then(|| ("text", json!(self.text))),
            self.icon.as_ref().map(|icon| ("icon", json!(icon))),
            (self.text.is_empty() && self.icon.is_none()).then(|| ("shape", json!("box"))),
            self.dimmed.then(|| ("enabled", json!(false))),
            self.chosen.then(|| ("highlighted", json!(true))),
            self.cut.then(|| ("cut_off", json!(true))),
            self.shaded.then(|| ("behind", json!(true))),
        ];
        for (name, field) in fields.into_iter().flatten() {
            value[name] = field;
        }
        value
    }
}

impl Reading {
    /// What the pointer is on, the smallest first.
    pub(super) fn under_pointer(&self) -> Vec<&Item> {
        let mut under: Vec<&Item> = self
            .items
            .iter()
            .filter(|item| holds(item.control.unwrap_or(grown(item.area, 2.0)), self.pointer))
            .collect();
        under.sort_by(|a, b| {
            size_of(a.control.unwrap_or(a.area)).total_cmp(&size_of(b.control.unwrap_or(b.area)))
        });
        under
    }

    /// The whole reading, or only what has `find` in its words or its icon.
    pub(super) fn json(&self, find: Option<&str>) -> Value {
        let find = find.map(str::to_lowercase);
        let wanted = |item: &&Item| {
            find.as_ref().is_none_or(|find| {
                item.text.to_lowercase().contains(find)
                    || item.icon.as_ref().is_some_and(|icon| icon.contains(find))
            })
        };
        json!({
            "pointer": {"x": self.pointer.0, "y": self.pointer.1},
            "under_pointer": self
                .under_pointer()
                .into_iter()
                .map(Item::json)
                .collect::<Vec<_>>(),
            "over_3d_view": self.over_view,
            "tooltip": self.tooltip,
            "items": self.items.iter().filter(wanted).map(Item::json).collect::<Vec<_>>(),
        })
    }
}

/// GPUI opens a tooltip one point from the pointer, on the side with room.
fn opens_beside(area: Area, at: (f32, f32)) -> bool {
    let near = |a: f32, b: f32| (a - b).abs() <= 0.75;
    (near(area[0], at.0 + 1.0) || near(area[2], at.0 - 1.0))
        && (near(area[1], at.1 + 1.0) || near(area[3], at.1 - 1.0))
}

fn icon_name(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.trim_end_matches(".svg").to_owned()
}

fn baseline(ink: &Ink, area: Area, scale: f32) -> f32 {
    match &ink.meaning {
        // Rounded, so that the glyphs of one line sort by where they stand.
        Meaning::Text { baseline, .. } => (baseline[1] / scale * 2.0).round() / 2.0,
        Meaning::Icon { .. } => area[3],
    }
}

fn same(a: Hsla, b: Hsla) -> bool {
    let (a, b) = (gpui::Rgba::from(a), gpui::Rgba::from(b));
    (a.r - b.r).abs() < 0.02
        && (a.g - b.g).abs() < 0.02
        && (a.b - b.b).abs() < 0.02
        && (a.a - b.a).abs() < 0.08
}

fn overlap(a: Area, b: Area) -> Area {
    [
        a[0].max(b[0]),
        a[1].max(b[1]),
        a[2].min(b[2]),
        a[3].min(b[3]),
    ]
}

fn union(a: Area, b: Area) -> Area {
    [
        a[0].min(b[0]),
        a[1].min(b[1]),
        a[2].max(b[2]),
        a[3].max(b[3]),
    ]
}

fn grown(area: Area, by: f32) -> Area {
    [area[0] - by, area[1] - by, area[2] + by, area[3] + by]
}

fn is_empty(area: Area) -> bool {
    area[2] <= area[0] || area[3] <= area[1]
}

fn holds(area: Area, at: (f32, f32)) -> bool {
    at.0 >= area[0] && at.0 < area[2] && at.1 >= area[1] && at.1 < area[3]
}

fn middle(area: Area) -> (f32, f32) {
    ((area[0] + area[2]) / 2.0, (area[1] + area[3]) / 2.0)
}

fn size_of(area: Area) -> f32 {
    (area[2] - area[0]).max(0.0) * (area[3] - area[1]).max(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_platform_apple::metal_renderer::driven::{Fill, Picture};

    const WINDOW: Area = [0.0, 0.0, 800.0, 600.0];
    const INK: Hsla = Hsla {
        h: 0.0,
        s: 0.0,
        l: 0.9,
        a: 1.0,
    };
    const PANEL: Hsla = Hsla { l: 0.1, ..INK };
    const ACCENT: Hsla = Hsla {
        h: 0.6,
        s: 0.8,
        l: 0.5,
        a: 1.0,
    };

    fn palette() -> Palette {
        Palette {
            chosen: [ACCENT; 4],
        }
    }

    /// Draws `text` as GPUI does: no glyph for a space, half an em per
    /// character, twice the pixels of the points.
    fn write(painted: &mut Painted, order: u32, text: &str, x: f32, y: f32, color: Hsla) {
        let size = 24.0;
        for (index, character) in text.chars().enumerate() {
            let pen = x * 2.0 + index as f32 * size / 2.0;
            if character != ' ' {
                painted.ink.push(Ink {
                    order,
                    meaning: Meaning::Text {
                        text: character.to_string(),
                        baseline: [pen, y * 2.0],
                        advance: size / 2.0,
                        size,
                    },
                    bounds: [pen + 1.0, y * 2.0 - 16.0, pen + 11.0, y * 2.0],
                    clip: WINDOW.map(|edge| edge * 2.0),
                    color,
                });
            }
        }
    }

    fn fill(painted: &mut Painted, order: u32, area: Area, color: Hsla) {
        painted.fills.push(Fill {
            order,
            bounds: area.map(|edge| edge * 2.0),
            clip: WINDOW.map(|edge| edge * 2.0),
            color: Some(color),
            border: Hsla { a: 0.0, ..INK },
            bordered: false,
        });
    }

    /// A box with round corners, in the pieces GPUI paints it in.
    fn rounded(painted: &mut Painted, order: u32, area: Area, color: Hsla) {
        let [left, top, right, bottom] = area.map(|edge| edge * 2.0);
        for (piece, clip) in [
            [left + 8.0, top + 8.0, right - 8.0, bottom - 8.0],
            [left, top, right, top + 8.0],
            [left, bottom - 8.0, right, bottom],
            [left, top + 8.0, left + 8.0, bottom - 8.0],
            [right - 8.0, top + 8.0, right, bottom - 8.0],
        ]
        .into_iter()
        .enumerate()
        {
            painted.fills.push(Fill {
                order: order + u32::from(piece > 2),
                bounds: [left, top, right, bottom],
                clip,
                color: Some(color),
                border: Hsla { a: 0.1, ..INK },
                bordered: piece > 0,
            });
        }
    }

    fn icon(painted: &mut Painted, order: u32, name: &str, area: Area) {
        painted.ink.push(Ink {
            order,
            meaning: Meaning::Icon {
                path: format!("icons/{name}.svg"),
            },
            bounds: area.map(|edge| edge * 2.0),
            clip: WINDOW.map(|edge| edge * 2.0),
            color: INK,
        });
    }

    fn look(painted: &Painted, pointer: (f32, f32)) -> Reading {
        read(painted, 2.0, &[pointer], &palette())
    }

    fn texts(reading: &Reading) -> Vec<&str> {
        reading
            .items
            .iter()
            .map(|item| item.text.as_str())
            .collect()
    }

    #[test]
    fn glyphs_become_lines_in_reading_order() {
        let mut painted = Painted::default();
        // Sprites arrive sorted by atlas page, not by place.
        write(&mut painted, 2, "second line", 10.0, 60.0, INK);
        write(&mut painted, 2, "Add a hole", 10.0, 30.0, INK);
        write(&mut painted, 2, "far away", 300.0, 30.0, INK);
        painted.ink.reverse();
        assert_eq!(
            texts(&look(&painted, (0.0, 0.0))),
            ["Add a hole", "far away", "second line"]
        );
    }

    #[test]
    fn covered_cut_off_and_faded_text_is_not_reported_as_readable() {
        let mut painted = Painted::default();
        write(&mut painted, 2, "under", 10.0, 30.0, INK);
        write(&mut painted, 9, "over", 10.0, 32.0, INK);
        fill(&mut painted, 5, [0.0, 10.0, 200.0, 50.0], PANEL);
        write(
            &mut painted,
            2,
            "invisible",
            10.0,
            100.0,
            Hsla { a: 0.0, ..INK },
        );
        write(&mut painted, 2, "outside", 900.0, 100.0, INK);
        assert_eq!(texts(&look(&painted, (0.0, 0.0))), ["over"]);

        let mut painted = Painted::default();
        write(&mut painted, 2, "off", 10.0, 30.0, Hsla { a: 0.42, ..INK });
        write(&mut painted, 2, "on", 10.0, 60.0, INK);
        let reading = look(&painted, (0.0, 0.0));
        assert_eq!(
            reading
                .items
                .iter()
                .map(|item| item.dimmed)
                .collect::<Vec<_>>(),
            [true, false]
        );
        assert_eq!(reading.items[0].json()["enabled"], json!(false));
        assert_eq!(reading.items[1].json().get("enabled"), None);
    }

    #[test]
    fn a_button_is_its_box_with_its_icon_and_words() {
        let mut painted = Painted::default();
        fill(&mut painted, 1, [100.0, 20.0, 190.0, 44.0], ACCENT);
        fill(&mut painted, 1, [200.0, 20.0, 290.0, 44.0], PANEL);
        icon(&mut painted, 2, "extrude", [106.0, 25.0, 120.0, 39.0]);
        write(&mut painted, 2, "Extrude", 126.0, 36.0, INK);
        write(&mut painted, 2, "Cancel", 210.0, 36.0, INK);
        let reading = look(&painted, (110.0, 22.0));
        assert_eq!(texts(&reading), ["Extrude", "Cancel"]);
        let extrude = &reading.items[0];
        assert_eq!(extrude.icon.as_deref(), Some("extrude"));
        assert_eq!(extrude.at(), (145.0, 32.0));
        assert!(extrude.chosen && !reading.items[1].chosen);
        let under = reading.under_pointer();
        assert_eq!(under.len(), 1);
        assert_eq!(under[0].text, "Extrude");
    }

    #[test]
    fn neighbours_in_boxes_of_their_own_are_not_one_label() {
        let mut painted = Painted::default();
        fill(&mut painted, 1, [100.0, 20.0, 130.0, 44.0], PANEL);
        fill(&mut painted, 1, [130.0, 20.0, 160.0, 44.0], ACCENT);
        write(&mut painted, 2, "mm", 109.0, 36.0, INK);
        write(&mut painted, 2, "cm", 125.0 + 8.0, 36.0, INK);
        assert_eq!(texts(&look(&painted, (0.0, 0.0))), ["mm", "cm"]);
    }

    #[test]
    fn the_tooltip_is_told_apart_from_the_window() {
        let mut painted = Painted::default();
        write(&mut painted, 2, "Label", 20.0, 90.0, INK);
        // A button of the bar below lies under a part of the words.
        fill(&mut painted, 3, [70.0, 45.0, 120.0, 90.0], ACCENT);
        rounded(&mut painted, 7, [51.0, 41.0, 200.0, 75.0], PANEL);
        write(&mut painted, 9, "Cut a hole", 60.0, 60.0, INK);
        let reading = look(&painted, (50.0, 40.0));
        assert_eq!(reading.tooltip.as_deref(), Some("Cut a hole"));
        assert_eq!(texts(&reading), ["Label"]);
        // Near the right edge it opens to the left of the pointer, and it
        // stays where it opened while the pointer wanders on.
        let reading = read(&painted, 2.0, &[(201.0, 40.0), (204.0, 41.0)], &palette());
        assert_eq!(reading.tooltip.as_deref(), Some("Cut a hole"));
        assert_eq!(look(&painted, (300.0, 300.0)).tooltip, None);
    }

    #[test]
    fn what_a_dialog_shades_is_told_apart_and_words_can_be_searched_for() {
        let mut painted = Painted::default();
        write(&mut painted, 2, "Export", 20.0, 90.0, INK);
        fill(
            &mut painted,
            5,
            WINDOW,
            Hsla {
                l: 0.0,
                a: 0.55,
                ..INK
            },
        );
        rounded(&mut painted, 6, [100.0, 100.0, 700.0, 500.0], PANEL);
        write(&mut painted, 9, "Extrude", 120.0, 140.0, ACCENT);
        write(&mut painted, 9, "sketch", 120.0 + 7.3 * 6.0, 140.0, INK);
        let reading = look(&painted, (300.0, 300.0));
        assert_eq!(texts(&reading), ["Export", "Extrude sketch"]);
        assert!(reading.items[0].shaded && !reading.items[1].shaded);
        let found = reading.json(Some("SKETCH"));
        assert_eq!(found["items"].as_array().unwrap().len(), 1);
        assert_eq!(reading.json(None)["items"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn a_switch_without_words_still_has_a_place() {
        let mut painted = Painted::default();
        fill(&mut painted, 1, [0.0, 0.0, 300.0, 500.0], PANEL);
        fill(&mut painted, 2, [250.0, 20.0, 278.0, 36.0], ACCENT);
        fill(&mut painted, 3, [264.0, 22.0, 276.0, 34.0], INK);
        let reading = look(&painted, (255.0, 25.0));
        assert_eq!(reading.items.len(), 1);
        let switch = &reading.items[0];
        assert!(switch.chosen);
        assert_eq!(switch.json()["shape"], json!("box"));
        assert_eq!(reading.under_pointer().len(), 1);
    }

    #[test]
    fn panels_over_the_3d_view_hide_it() {
        let mut painted = Painted::default();
        painted.pictures.push(Picture {
            order: 1,
            bounds: [0.0, 0.0, 1600.0, 1200.0],
            clip: [0.0, 0.0, 1600.0, 1200.0],
            surface: true,
        });
        fill(&mut painted, 4, [0.0, 0.0, 100.0, 600.0], PANEL);
        assert!(look(&painted, (400.0, 300.0)).over_view);
        assert!(!look(&painted, (50.0, 300.0)).over_view);
    }
}
