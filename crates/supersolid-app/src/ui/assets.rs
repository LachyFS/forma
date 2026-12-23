//! Embedded icons and fonts. Assets are compiled into the executable so the
//! editor never depends on installed files or the working directory.
//!
//! Icons are Lucide (ISC, `assets/icons/LICENSE-lucide.txt`) plus `supersolid-*`
//! icons drawn on the same 24-unit grid and stroke. Inter is licensed under
//! the SIL Open Font License 1.1 (`assets/fonts/LICENSE-Inter.txt`); the
//! browser build's DejaVu Sans Mono under the Bitstream Vera license
//! (`assets/fonts/LICENSE-DejaVu.txt`).
use gpui::{App, AssetSource, Result, SharedString, Styled, Svg, px, rgb, svg};
use std::borrow::Cow;

macro_rules! icons {
    ($($variant:ident => $file:literal,)*) => {
        /// Every icon the shell can draw. Each variant embeds one SVG.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub(crate) enum Icon { $($variant,)* }

        impl Icon {
            pub(crate) const ALL: &[Icon] = &[$(Icon::$variant,)*];

            pub(crate) fn path(self) -> &'static str {
                match self { $(Icon::$variant => concat!("icons/", $file, ".svg"),)* }
            }

            fn embedded(self) -> &'static [u8] {
                match self {
                    $(Icon::$variant => include_bytes!(
                        concat!("../../../../assets/icons/", $file, ".svg")
                    ),)*
                }
            }

            fn bytes(path: &str) -> Option<&'static [u8]> {
                Icon::ALL
                    .iter()
                    .find(|icon| icon.path() == path)
                    .map(|icon| icon.embedded())
            }
        }
    };
}

icons! {
    // Tools and modes.
    Select => "mouse-pointer-2",
    Move => "move",
    Rotate => "rotate-3d",
    Scale => "supersolid-scale",
    ObjectMode => "box",
    EditMode => "vector-square",
    DrawMode => "pencil-ruler",
    SculptMode => "supersolid-sculpt",
    // Sculpt brushes, as surface cross-sections.
    BrushDraw => "supersolid-brush-draw",
    BrushClayStrips => "supersolid-brush-clay-strips",
    BrushInflate => "supersolid-brush-inflate",
    BrushSmooth => "supersolid-brush-smooth",
    BrushFlatten => "supersolid-brush-flatten",
    BrushCrease => "supersolid-brush-crease",
    BrushGrab => "supersolid-brush-grab",
    BrushPinch => "supersolid-brush-pinch",
    BrushMask => "supersolid-brush-mask",
    Vertex => "supersolid-vertex",
    Edge => "supersolid-edge",
    Face => "supersolid-face",
    // Geometry and object kinds.
    Cube => "box",
    Sphere => "supersolid-sphere",
    Cylinder => "cylinder",
    Torus => "supersolid-torus",
    Plane => "supersolid-plane",
    PlaneGround => "supersolid-plane-ground",
    PlaneFront => "supersolid-plane-front",
    PlaneRight => "supersolid-plane-right",
    Mesh => "supersolid-mesh",
    Part => "cuboid",
    PartBox => "supersolid-part-box",
    PartCylinder => "supersolid-part-cylinder",
    PartSphere => "supersolid-part-sphere",
    Sketch => "spline",
    Cone => "supersolid-cone",
    // CAD features.
    Revolve => "supersolid-revolve",
    Join => "supersolid-join",
    Subtract => "supersolid-subtract",
    Intersect => "supersolid-intersect",
    PushPull => "supersolid-push-pull",
    ExtrudeCut => "supersolid-extrude-cut",
    // Filled operation marks laid over a feature's shape glyph.
    BadgeCut => "supersolid-badge-cut",
    BadgeIntersect => "supersolid-badge-intersect",
    // Draw tools.
    DrawLine => "pen-line",
    DrawRectangle => "square",
    DrawCenterRectangle => "square-dot",
    DrawCircle => "circle",
    DrawArc => "spline",
    DrawPolygon => "hexagon",
    DrawTrim => "scissors",
    DrawConstruction => "square-dashed",
    // Sketch curves as the Draw panel lists them: shapes, not tools.
    CurveLine => "supersolid-curve-line",
    CurveArc => "supersolid-curve-arc",
    CurveCircle => "supersolid-curve-circle",
    // Extrude extents, for the feature panel's narrow segmented control.
    ExtentOneSide => "supersolid-extent-one-side",
    ExtentSymmetric => "supersolid-extent-symmetric",
    ExtentTwoSides => "supersolid-extent-two-sides",
    Minus => "minus",
    Light => "lightbulb",
    LightPoint => "supersolid-light-point",
    LightSpot => "supersolid-light-spot",
    LightSun => "supersolid-light-sun",
    LightArea => "supersolid-light-area",
    Play => "supersolid-play",
    Pause => "supersolid-pause",
    Stop => "supersolid-stop",
    Expand => "supersolid-expand",
    Collapse => "supersolid-collapse",
    Camera => "camera",
    CameraOff => "camera-off",
    Empty => "supersolid-empty",
    Collection => "folder",
    CollectionOpen => "folder-open",
    Scene => "layers",
    // CAD tools.
    Symmetric => "unfold-vertical",
    FlipDirection => "flip-horizontal-2",
    NewPart => "square-plus",
    // Mesh operations.
    Extrude => "arrow-up-from-line",
    Inset => "square-square",
    Bevel => "supersolid-bevel",
    Subdivide => "grid-2x2",
    Triangulate => "triangle",
    FlipNormals => "arrow-down-up",
    NormalsOutside => "arrow-up-from-dot",
    ApplyRotation => "rotate-3d",
    Origin => "locate-fixed",
    Duplicate => "copy",
    Delete => "trash-2",
    // Viewport.
    ShadingWire => "supersolid-shading-wire",
    ShadingSolid => "supersolid-shading-solid",
    ShadingMaterial => "supersolid-shading-material",
    ShadingRendered => "supersolid-shading-rendered",
    Perspective => "supersolid-perspective",
    Orthographic => "supersolid-orthographic",
    Views => "axis-3d",
    FrameSelected => "focus",
    FrameAll => "maximize",
    Grid => "grid-3x3",
    Measure => "ruler",
    Lighting => "sun",
    History => "history",
    // Files and workspace.
    Open => "folder-open",
    Save => "save",
    Export => "share",
    ExportImage => "image-down",
    Import => "import",
    ImportObj => "supersolid-file-obj",
    ImportStl => "supersolid-file-stl",
    ImportStep => "supersolid-file-step",
    Image => "image",
    Search => "search",
    Command => "command",
    Theme => "palette",
    Keyboard => "keyboard",
    Help => "circle-help",
    Undo => "undo-2",
    Redo => "redo-2",
    Reset => "rotate-ccw",
    Denoise => "sparkles",
    Code => "braces",
    Material => "blend",
    Settings => "sliders-horizontal",
    Update => "circle-arrow-up",
    Device => "gpu",
    Timer => "timer",
    Rename => "pencil",
    // Generic.
    Eye => "eye",
    EyeOff => "eye-off",
    Grip => "grip-vertical",
    Monitor => "monitor",
    Power => "power",
    Minimap => "map",
    Zoom => "zoom-in",
    Pin => "pin",
    RotateQuarter => "rotate-ccw-square",
    AverageScale => "scaling",
    Checker => "grid-2x2",
    Link => "link",
    ChevronDown => "chevron-down",
    ChevronRight => "chevron-right",
    ChevronUp => "chevron-up",
    Plus => "plus",
    Close => "x",
    Check => "check",
    More => "ellipsis",
    Info => "info",
    Error => "circle-alert",
    Warning => "triangle-alert",
    Success => "circle-check",
    Logo => "supersolid-mark",
    Lock => "supersolid-lock",
}

/// Draw `icon` at `size` pixels in `color`. SVGs are rasterized once per size
/// by GPUI's sprite atlas, so icons are cheap to repeat.
pub(crate) fn icon(icon: Icon, size: f32, color: u32) -> Svg {
    svg()
        .path(icon.path())
        .size(px(size))
        .flex_shrink_0()
        .text_color(rgb(color))
}

/// The editor's embedded icons. Pass it to `gpui::Application::with_assets`
/// before calling [`crate::run_studio`].
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(Icon::bytes(path).map(Cow::Borrowed))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut paths: Vec<&str> = Icon::ALL
            .iter()
            .map(|icon| icon.path())
            .filter(|candidate| candidate.starts_with(path))
            .collect();
        paths.sort_unstable();
        paths.dedup();
        Ok(paths.into_iter().map(SharedString::from).collect())
    }
}

const INTER: [&[u8]; 3] = [
    include_bytes!("../../../../assets/fonts/Inter-Regular.ttf"),
    include_bytes!("../../../../assets/fonts/Inter-Medium.ttf"),
    include_bytes!("../../../../assets/fonts/Inter-SemiBold.ttf"),
];

/// The code editor's face in the browser, which has no system fonts to fall
/// back on. Menlo, the macOS face, is derived from DejaVu Sans Mono and
/// shares its metrics. Subset to Latin, punctuation, arrows, math operators
/// and box drawing.
#[cfg(target_family = "wasm")]
const MONO: &[u8] = include_bytes!("../../../../assets/fonts/DejaVuSansMono.ttf");

/// Register Inter (and, in the browser, the code editor's monospace face)
/// before the first window opens. If a platform rejects the fonts, GPUI
/// falls back to the system UI face and the editor still works.
pub(crate) fn register_fonts(cx: &mut App) {
    #[cfg_attr(not(target_family = "wasm"), allow(unused_mut))]
    let mut fonts: Vec<_> = INTER.iter().map(|font| Cow::Borrowed(*font)).collect();
    #[cfg(target_family = "wasm")]
    fonts.push(Cow::Borrowed(MONO));
    if let Err(error) = cx.text_system().add_fonts(fonts) {
        eprintln!("Inter could not be registered; using the system font: {error:#}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_icon_is_embedded_and_listed() {
        for icon in Icon::ALL {
            let bytes = Assets.load(icon.path()).unwrap().unwrap();
            let text = std::str::from_utf8(&bytes).unwrap();
            assert!(text.contains("viewBox=\"0 0 24 24\""), "{icon:?}");
        }
        assert!(Assets.load("icons/missing.svg").unwrap().is_none());
        let listed = Assets.list("icons/").unwrap();
        assert!(
            Icon::ALL
                .iter()
                .all(|icon| listed.iter().any(|path| path.as_ref() == icon.path())),
            "list must report every embedded icon"
        );
    }
}
